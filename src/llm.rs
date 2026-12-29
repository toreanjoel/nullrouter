//! Talks to any OpenAI-compatible server: lists its models and streams a reply.

use crate::{config::Server, http, images::Image, wg::Tunnel};
use serde_json::{json, Value};
use std::{
    fmt,
    io::{self, BufRead, ErrorKind, Read},
    sync::Arc,
    time::{Duration, Instant},
};

/// The model asking to run one tool. args is JSON text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: String,
}

/// One chat turn. An assistant's may carry tool calls; a "tool" one answers
/// one of them by call_id; images go with a user's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub role: String,
    pub content: String,
    pub calls: Vec<ToolCall>,
    pub call_id: String,
    pub images: Vec<Image>,
}

impl Message {
    pub fn new(role: &str, content: impl Into<String>) -> Message {
        Message { role: role.into(), content: content.into(), ..Default::default() }
    }

    fn add_note(&mut self, i: &Image) {
        self.content = format!("{}\n{}", self.content, i.note()).trim().to_string();
    }

    /// The images as notes in the text, for a model that can't see them.
    pub fn into_text(mut self) -> Message {
        for i in std::mem::take(&mut self.images) {
            self.add_note(&i);
        }
        self
    }

    /// As it is saved.
    pub fn to_json(&self) -> Value {
        let mut v = json!({"role": self.role, "content": self.content});
        if !self.calls.is_empty() {
            v["tool_calls"] = self
                .calls
                .iter()
                .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.args}}))
                .collect();
        }
        if !self.call_id.is_empty() {
            v["tool_call_id"] = self.call_id.as_str().into();
        }
        if !self.images.is_empty() {
            v["images"] = self.images.iter().map(Image::to_json).collect();
        }
        v
    }

    pub fn from_json(v: &Value) -> Message {
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        let a = |k: &str| v[k].as_array().cloned().unwrap_or_default();
        Message {
            role: s(&v["role"]),
            content: s(&v["content"]),
            calls: a("tool_calls")
                .iter()
                .map(|c| ToolCall { id: s(&c["id"]), name: s(&c["function"]["name"]), args: s(&c["function"]["arguments"]) })
                .collect(),
            call_id: s(&v["tool_call_id"]),
            images: a("images").iter().map(Image::from_json).collect(),
        }
    }

    /// As the API takes it: with images, the content is a list of parts.
    fn wire(&self) -> Value {
        if self.images.is_empty() {
            return self.to_json();
        }
        let mut m = self.clone();
        let mut parts = vec![];
        for i in std::mem::take(&mut m.images) {
            match i.url() {
                Some(u) => parts.push(json!({"type": "image_url", "image_url": {"url": u}})),
                None => m.add_note(&i),
            }
        }
        if parts.is_empty() {
            return m.to_json();
        }
        if !m.content.is_empty() {
            parts.insert(0, json!({"type": "text", "text": m.content}));
        }
        json!({"role": m.role, "content": parts})
    }
}

#[derive(Debug)]
pub enum Error {
    /// The server's refusal: its status and what it said.
    Refused(u16, String, String),
    /// No connection to it could be made.
    Unreachable(String),
    /// The connection was lost, before the reply or in the middle of it.
    Lost(String),
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Refused(_, status, said) => write!(f, "{status}: {said}"),
            Error::Unreachable(e) | Error::Lost(e) | Error::Other(e) => f.write_str(e),
        }
    }
}

impl From<String> for Error {
    fn from(e: String) -> Error {
        Error::Other(e)
    }
}

impl From<http::Fail> for Error {
    fn from(e: http::Fail) -> Error {
        // The rest is the network: gone, reset, silent, or a name not found.
        // Stopped by the user is an Other too.
        let network = |e: &io::Error| {
            !matches!(e.kind(), ErrorKind::Other | ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::PermissionDenied)
        };
        match e {
            http::Fail::Dial(e) if network(&e) => Error::Unreachable(e.to_string()),
            http::Fail::Talk(e) if network(&e) => Error::Lost(e.to_string()),
            http::Fail::Dial(e) | http::Fail::Talk(e) => Error::Other(e.to_string()),
            http::Fail::Bad(e) => Error::Other(e),
        }
    }
}

impl From<Error> for String {
    fn from(e: Error) -> String {
        e.to_string()
    }
}

impl Error {
    /// Whether, after a request with images, this is the server refusing them.
    pub fn no_images(&self) -> bool {
        let Error::Refused(code, _, said) = self else { return false };
        let said = said.to_lowercase();
        *code == 413
            || ["image", "vision", "multimodal", "multi-modal", "modalit", "mmproj", "expected a string", "be a string", "be a valid string", "of type string"]
                .iter()
                .any(|w| said.contains(w))
    }
}

#[derive(Default)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub first: Duration, // until the first token, thinking included
    pub took: Duration,
}

impl Reply {
    /// Tokens a second once the reply has started; 0 when not known.
    pub fn speed(&self) -> f64 {
        let s = self.took.saturating_sub(self.first).as_secs_f64();
        if self.tokens_out < 2 || self.first.is_zero() || s < 0.001 {
            return 0.0;
        }
        self.tokens_out as f64 / s
    }
}

#[derive(Default)]
pub struct Opts {
    pub max_tokens: u64, // 0: the server's own limit
    pub tools: Vec<Value>,
}

/// One tool offered to the model, as a JSON-schema function.
pub fn tool(name: &str, about: &str, params: Value, required: &[&str]) -> Value {
    json!({"type": "function", "function": {"name": name, "description": about,
        "parameters": {"type": "object", "properties": params, "required": required}}})
}

/// A server, and the tunnel to reach it through when one is up.
pub struct Client<'a> {
    pub server: &'a Server,
    pub tunnel: Option<Arc<Tunnel>>,
}

impl Client<'_> {
    fn call(&self, method: &str, path: &str, body: &[u8]) -> Result<http::Response, Error> {
        let url = format!("{}{path}", self.server.base_url.trim_end_matches('/'));
        let mut r = http::request(self.tunnel.as_ref(), method, &url, &self.server.key, body)?;
        if r.status >= 300 {
            let mut b = Vec::new();
            let _ = r.body.by_ref().take(500).read_to_end(&mut b);
            return Err(Error::Refused(r.status, r.reason, String::from_utf8_lossy(&b).trim().into()));
        }
        Ok(r)
    }

    pub fn models(&self) -> Result<Vec<String>, Error> {
        let r = self.call("GET", "/models", b"")?;
        let v: Value = serde_json::from_reader(r.body.take(4 << 20)).map_err(|e| format!("models: {e}"))?;
        let list = v["data"].as_array().ok_or_else(|| "models: not a list".to_string())?;
        Ok(list.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect())
    }

    /// Whether the server is there and answers. nr share, or a proxy, answers
    /// for a model server that is off with a gateway error.
    pub fn answers(&self) -> Result<(), Error> {
        match self.models() {
            Err(e @ Error::Refused(502..=504, ..)) => Err(e),
            Ok(_) | Err(Error::Refused(..)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Whether it is reached through a tunnel with these ranges.
    pub fn is_behind(&self, t: &Tunnel) -> bool {
        http::parse_url(&self.server.base_url).is_ok_and(|u| match u.host.parse() {
            Ok(ip) => t.routes(ip),
            Err(_) => t.has_dns && u.host != "localhost",
        })
    }

    /// Sends the chat and calls on_text with each piece of the answer. What
    /// came before an error is in reply too.
    pub fn stream(&self, model: &str, chat: &[Message], o: &Opts, reply: &mut Reply, mut on_text: impl FnMut(&str)) -> Result<(), Error> {
        let mut body = json!({
            "model": model, "messages": chat.iter().map(Message::wire).collect::<Value>(), "stream": true,
            "stream_options": {"include_usage": true},
        });
        if o.max_tokens > 0 {
            body["max_tokens"] = o.max_tokens.into();
        }
        if !o.tools.is_empty() {
            body["tools"] = o.tools.clone().into();
        }
        let t0 = Instant::now();
        let mut r = self.call("POST", "/chat/completions", body.to_string().as_bytes())?;
        let mut calls: Vec<(u64, ToolCall)> = vec![];
        let mut line = Vec::new();
        let mut finished = false; // the model said so
        let result = loop {
            line.clear();
            match r.body.by_ref().take(4 << 20).read_until(b'\n', &mut line) {
                // A tool call runs only when it is sure to be whole.
                Ok(0) if finished || (calls.is_empty() && r.body.get_ref().is_marked()) => break Ok(()),
                Ok(0) => break Err(Error::Lost("the reply was cut off".into())),
                Ok(_) => {}
                Err(e) => break Err(http::Fail::Talk(e).into()),
            }
            let Some(data) = line.strip_prefix(b"data:") else { continue };
            let data = data.trim_ascii();
            if data == b"[DONE]" {
                break Ok(());
            }
            let Ok(ev) = serde_json::from_slice::<Value>(data) else { continue };
            if !ev["error"].is_null() {
                let e = &ev["error"];
                break Err(Error::Other(e["message"].as_str().map_or_else(|| e.to_string(), String::from)));
            }
            if let Some(n) = ev["usage"]["prompt_tokens"].as_u64() {
                reply.tokens_in = n;
                reply.tokens_out = ev["usage"]["completion_tokens"].as_u64().unwrap_or(0);
            }
            for c in ev["choices"].as_array().into_iter().flatten() {
                finished |= c["finish_reason"].is_string();
                let d = &c["delta"];
                let text = d["content"].as_str().unwrap_or("");
                let part = d["tool_calls"].as_array().map(|a| a.as_slice()).unwrap_or(&[]);
                let thinking = ["reasoning_content", "reasoning"].iter().any(|k| d[*k].as_str().is_some_and(|s| !s.is_empty()));
                if reply.first.is_zero() && (thinking || !text.is_empty() || !part.is_empty()) {
                    reply.first = t0.elapsed();
                }
                if !text.is_empty() {
                    reply.text += text;
                    on_text(text);
                }
                // Tool calls come in pieces too, joined by their index.
                for p in part {
                    let n = p["index"].as_u64().unwrap_or(0);
                    let at = calls.iter().position(|(i, _)| *i == n).unwrap_or_else(|| {
                        calls.push((n, ToolCall::default()));
                        calls.len() - 1
                    });
                    let tc = &mut calls[at].1;
                    if let Some(id) = p["id"].as_str().filter(|s| !s.is_empty()) {
                        tc.id = id.into();
                    }
                    tc.name += p["function"]["name"].as_str().unwrap_or("");
                    tc.args += p["function"]["arguments"].as_str().unwrap_or("");
                }
            }
        };
        reply.took = t0.elapsed();
        if result.is_ok() {
            calls.sort_by_key(|(n, _)| *n);
            reply.calls = calls.into_iter().map(|(_, c)| c).collect();
            for (n, c) in reply.calls.iter_mut().enumerate().filter(|(_, c)| c.id.is_empty()) {
                c.id = format!("call_{n}");
            }
        }
        result
    }

    /// Asks model to call a dummy tool. A call back means it can; plain text,
    /// or the server refusing tools, means it cannot.
    pub fn supports_tools(&self, model: &str) -> Result<bool, Error> {
        let o = Opts { max_tokens: 200, tools: vec![tool("ping", "Answers pong. Call it when asked to ping.", json!({}), &[])] };
        let mut r = Reply::default();
        match self.stream(model, &[Message::new("user", "Call the ping tool now.")], &o, &mut r, |_| {}) {
            Err(e) if e.to_string().to_lowercase().contains("tool") => Ok(false),
            Err(e) => Err(e),
            Ok(()) => Ok(!r.calls.is_empty()),
        }
    }
}
