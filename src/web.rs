//! nr's interface in a browser, served on this device only. The page shows
//! the state streamed to it and answers what the chat asks. Whoever holds a
//! key to it can run commands through nr, so it listens on loopback alone,
//! and a link works once: it carries a code the page trades for a key it keeps.

use crate::{
    chat::Session,
    code,
    commands::End,
    images::{self, Image},
    llm::Message,
    mark, stop,
    store::Chats,
    tools,
    ui::{Gone, Kind, Question, Stats, Status, Ui},
    util, wg,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::Ordering::SeqCst,
        mpsc::{self, RecvTimeoutError, SyncSender},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::Duration,
};

/// Tried first, so the page's address stays the same.
pub const PORT: u16 = 7117;

const HTML: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/index.html.gz"));
const CSS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.css.gz"));
const JS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.js.gz"));

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src blob:; \
form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

type Reply = (Result<String, Gone>, Vec<Image>);

#[derive(Default)]
struct State {
    entries: Vec<Value>, // {kind: user, reply, line, change or answer, text, …}
    live: String,        // the reply being streamed
    due: bool,           // the pages have not seen all of it
    ask: Option<Value>,  // what the chat waits for
    asks: u64,
    reply: Option<Reply>,
    status: Value,
    ended: String,
    subs: Vec<SyncSender<Arc<String>>>, // the open pages
    change: String,                     // what the next approval is about
    sent: Vec<Image>,                   // came with the last message
    pics: HashMap<String, Image>,       // shown in the chat, by id
    chats: Option<(Chats, PathBuf)>,    // and the folder they are for
}

struct Shared {
    host: String, // 127.0.0.1:port
    st: Mutex<State>,
    answered: Condvar,
    typed: Condvar, // due was set
    keys: Mutex<(String, Vec<String>)>, // the next link's code, and the pages' keys
}

#[derive(Clone)]
pub struct Server(Arc<Shared>);

fn secret() -> String {
    URL_SAFE_NO_PAD.encode(wg::random::<18>())
}

/// Compares without telling by its time how much was right.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (a, b)| d | a ^ b) == 0
}

impl State {
    fn now(&self) -> Value {
        let live = if self.live.is_empty() { String::new() } else { mark::html(&self.live) };
        json!({"type": "now", "live": live, "ask": self.ask, "status": self.status, "ended": self.ended})
    }

    fn all(&self) -> Value {
        let mut e = self.now();
        e["type"] = "all".into();
        e["entries"] = self.entries.clone().into();
        e
    }

    fn send(&mut self, e: Value) {
        let line = Arc::new(e.to_string() + "\n");
        // One too slow is dropped: the page connects again and gets it all.
        self.subs.retain(|s| s.try_send(line.clone()).is_ok());
    }

    fn send_now(&mut self) {
        self.due = false;
        self.send(self.now());
    }

    fn add(&mut self, mut e: Value) {
        e["when"] = util::rfc3339(util::now()).into();
        self.entries.push(e.clone());
        self.send(json!({"type": "entry", "at": self.entries.len() - 1, "entry": e}));
    }

    /// Keeps pics for the page to ask for.
    fn show(&mut self, pics: &[Image]) -> Value {
        let one = |p: &Image| {
            let mut e = json!({"label": p.label()});
            if p.data.is_some() {
                e["id"] = p.id.as_str().into();
                self.pics.insert(p.id.clone(), p.clone());
            }
            e
        };
        pics.iter().map(one).collect()
    }

    fn user(&mut self, text: &str, pics: &[Image]) -> Value {
        let mut e = json!({"kind": "user", "text": text, "when": 0});
        if !pics.is_empty() {
            e["pics"] = self.show(pics);
        }
        e
    }

    /// Keeps what was asked and answered in the chat; passwords and keys
    /// only as dots.
    fn note(&mut self, q: &Question, r: &Reply) {
        let text = r.0.as_deref().unwrap_or("").trim();
        let said = match (q.kind, &r.0) {
            (Kind::Chat | Kind::More, _) => {
                let quiet = text == "/clear" || text.starts_with("/resume") || text.starts_with("/folder");
                if (!text.is_empty() || !r.1.is_empty()) && !quiet {
                    let e = self.user(text, &r.1);
                    self.add(e);
                }
                return;
            }
            (Kind::Approve, _) => {
                let diff = std::mem::take(&mut self.change);
                self.add(json!({"kind": "change", "text": q.prompt, "diff": diff, "ok": matches!(text, "y" | "a")}));
                return;
            }
            (_, Err(_)) => "cancelled",
            (Kind::Secret, _) if !text.is_empty() => "••••••",
            (Kind::Choose, _) => text.parse::<usize>().ok().and_then(|n| q.options.get(n.wrapping_sub(1))).map_or(text, |o| o),
            (_, _) if text.is_empty() => &q.default,
            _ => text,
        };
        self.add(json!({"kind": "answer", "text": format!("{}: {said}", q.prompt)}));
    }
}

impl Server {
    /// Serves the page on port, or any free one when it is taken.
    pub fn start(port: u16) -> Result<Server, String> {
        let l = TcpListener::bind(("127.0.0.1", port)).or_else(|_| TcpListener::bind(("127.0.0.1", 0))).map_err(|e| format!("the page: {e}"))?;
        let host = l.local_addr().map_err(|e| e.to_string())?.to_string();
        let s = Server(Arc::new(Shared {
            host,
            st: Mutex::new(State { status: json!({}), ..Default::default() }),
            answered: Condvar::new(),
            typed: Condvar::new(),
            keys: Mutex::new((secret(), vec![])),
        }));
        let me = s.clone();
        thread::spawn(move || {
            for c in l.incoming().flatten() {
                let me = me.clone();
                thread::spawn(move || {
                    let _ = me.serve(c); // the browser went away
                });
            }
        });
        // The reply being written goes out a few times a second.
        let me = s.clone();
        thread::spawn(move || loop {
            let mut st = me.st();
            while !st.due {
                st = me.0.typed.wait(st).unwrap();
            }
            drop(st);
            thread::sleep(Duration::from_millis(120));
            let mut st = me.st();
            if st.due {
                st.send_now();
            }
        });
        println!("nr is at {}\nOpen that link on this device. Ctrl-C here stops nr.", s.link());
        Ok(s)
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.0.st.lock().unwrap()
    }

    /// Opens the page once. The code is after the #, so it is never sent in
    /// a request line.
    pub fn link(&self) -> String {
        format!("http://{}/#{}", self.0.host, self.0.keys.lock().unwrap().0)
    }

    fn login(&self, code: &str) -> Option<String> {
        let mut k = self.0.keys.lock().unwrap();
        if !same(code, &k.0) {
            return None;
        }
        let key = secret();
        k.1.push(key.clone());
        k.0 = secret();
        Some(key)
    }

    fn known(&self, key: Option<&str>) -> bool {
        key.is_some_and(|key| self.0.keys.lock().unwrap().1.iter().any(|k| same(k, key)))
    }

    fn ours(&self, host: &str) -> bool {
        let port = self.0.host.rsplit(':').next().unwrap_or("");
        host == self.0.host || host.strip_prefix("localhost:") == Some(port)
    }

    fn serve(&self, c: TcpStream) -> io::Result<()> {
        c.set_read_timeout(Some(Duration::from_secs(10)))?;
        c.set_nodelay(true)?;
        let mut r = BufReader::new(c);
        let mut head = Vec::new();
        let mut lines = r.by_ref().take(32 << 10);
        while !head.ends_with(b"\r\n\r\n") {
            if lines.read_until(b'\n', &mut head)? == 0 {
                return Ok(());
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap_or("").split(' ');
        let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
        let field = |name: &str| lines.clone().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim());
        // A site whose name was pointed at 127.0.0.1, or a page elsewhere
        // posting here, is turned away.
        let from = field("origin").unwrap_or("");
        if !self.ours(field("host").unwrap_or("")) || !(from.is_empty() || from.strip_prefix("http://").is_some_and(|o| self.ours(o))) {
            return refuse(&mut r, 403, "wrong host");
        }
        let packed = |r: &mut BufReader<TcpStream>, kind: &str, b: &[u8]| send(r, 200, &format!("{kind}; charset=utf-8\r\nContent-Encoding: gzip"), b);
        match (method, path) {
            ("GET", "/") => return packed(&mut r, "text/html", HTML),
            ("GET", "/page.css") => return packed(&mut r, "text/css", CSS),
            ("GET", "/page.js") => return packed(&mut r, "text/javascript", JS),
            ("GET", "/code.css") => return send(&mut r, 200, "text/css; charset=utf-8", code::css().as_bytes()),
            _ => {}
        }
        let size: usize = field("content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
        if path != "/login" && !self.known(field("authorization").and_then(|a| a.strip_prefix("Bearer "))) {
            return refuse(&mut r, 401, "not signed in");
        }
        let most = if path == "/answer" { (4 << 20) + images::MAX_COUNT * images::MAX_BYTES * 4 / 3 } else { 1 << 16 };
        if size > most {
            return refuse(&mut r, 400, "too big");
        }
        let mut body = vec![0; size];
        r.read_exact(&mut body)?;
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        match (method, path) {
            ("POST", "/login") => match self.login(body["code"].as_str().unwrap_or("")) {
                Some(k) => {
                    println!("Opened. For another browser on this device: {}", self.link());
                    json(&mut r, json!({"key": k}))
                }
                None => refuse(&mut r, 403, "that link was already used, or is from an earlier start"),
            },
            ("GET", "/events") => self.events(r),
            ("GET", "/chats") => {
                let from = self.st().chats.clone();
                let list = from.map(|(c, at)| c.chats(&at, 100)).unwrap_or_default();
                json(&mut r, list.iter().map(|c| json!({"id": c.id, "title": c.title, "when": c.when})).collect())
            }
            ("POST", "/answer") => {
                let sent = body["images"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                if sent.len() > images::MAX_COUNT {
                    return refuse(&mut r, 400, &format!("at most {} images a message", images::MAX_COUNT));
                }
                let one = |v: &Value| {
                    let data = STANDARD.decode(v["data"].as_str().unwrap_or("")).unwrap_or_default();
                    Image::new(v["name"].as_str().unwrap_or(""), data)
                };
                let pics = match sent.iter().map(one).collect::<Result<Vec<_>, _>>() {
                    Ok(p) => p,
                    Err(e) => return refuse(&mut r, 400, &e),
                };
                if self.answer(body["id"].as_u64(), body["text"].as_str().unwrap_or(""), pics) {
                    json(&mut r, true.into())
                } else {
                    refuse(&mut r, 409, "nr is no longer waiting for that")
                }
            }
            ("POST", "/stop") => {
                self.interrupt();
                json(&mut r, true.into())
            }
            ("GET", p) if p.starts_with("/image/") => {
                let pic = self.st().pics.get(&p[7..]).cloned();
                match pic.and_then(|p| Some((p.kind, p.data?))) {
                    Some((kind, data)) => send(&mut r, 200, &kind, &data),
                    None => refuse(&mut r, 404, "no such image"),
                }
            }
            _ => refuse(&mut r, 404, "nothing here"),
        }
    }

    /// Streams the state: all of it first, then changes, a line each. An
    /// empty line every few seconds shows the page nr is still there.
    fn events(&self, mut r: BufReader<TcpStream>) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(256);
        {
            let mut st = self.st();
            let _ = tx.send(Arc::new(st.all().to_string() + "\n"));
            st.subs.push(tx);
        }
        let c = r.get_mut();
        c.set_write_timeout(Some(Duration::from_secs(20)))?;
        c.write_all(header(200, "application/x-ndjson", None).as_bytes())?;
        loop {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(e) => c.write_all(e.as_bytes())?,
                Err(RecvTimeoutError::Timeout) => c.write_all(b"\n")?,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    }

    /// The page's answer to question id; false when it is no longer the one
    /// being asked, as another tab was first.
    fn answer(&self, id: Option<u64>, text: &str, pics: Vec<Image>) -> bool {
        let mut st = self.st();
        let Some(a) = st.ask.take_if(|a| a["id"].as_u64() == id) else { return false };
        let pics = if a["kind"] == "chat" { pics } else { vec![] };
        st.reply = Some((Ok(text.into()), pics));
        self.0.answered.notify_all();
        true
    }

    /// Stops the running turn, and says no to a question it is on.
    fn interrupt(&self) {
        if stop::interrupt() {
            let mut st = self.st();
            if st.ask.take().is_some() {
                st.reply = Some((Err(Gone::Stopped), vec![]));
                self.0.answered.notify_all();
            }
        }
    }

    /// Runs the chat in the page until it ends.
    pub fn run(&self, s: &mut Session) -> End {
        {
            let mut st = self.st();
            st.chats = Some((s.store.clone(), s.folder()));
            // Setup's questions are done with; its warnings are not.
            st.entries.retain(|e| e["kind"] == "line" && e["text"].as_str().is_some_and(|t| t.starts_with("nr: ")));
            let all = st.all();
            st.send(all);
        }
        s.ui = Arc::new(self.clone());
        s.in_page = true;
        if !s.msgs.is_empty() {
            s.ui.history(&s.msgs);
        }
        s.run()
    }

    /// Tells the pages nr is gone, and why.
    pub fn close(&self, why: &str) {
        {
            let mut st = self.st();
            st.ended = why.into();
            st.ask = None;
            st.send_now();
        }
        thread::sleep(Duration::from_millis(200)); // let them hear it
    }

    /// Shows the page in the default browser when there is a way to; the
    /// terminal has the link too, so failing is quiet.
    pub fn open(&self) {
        let mut c = if cfg!(target_os = "macos") {
            Command::new("open")
        } else if cfg!(windows) {
            let mut c = Command::new("rundll32");
            c.arg("url.dll,FileProtocolHandler");
            c
        } else {
            Command::new("xdg-open")
        };
        c.arg(self.link()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut c, 0); // Ctrl-C here is not for it
        if let Ok(mut p) = c.spawn() {
            thread::spawn(move || p.wait());
        }
    }
}

fn header(status: u16, kind: &str, size: Option<usize>) -> String {
    let word = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Conflict",
    };
    let size = size.map_or(String::new(), |n| format!("Content-Length: {n}\r\n"));
    format!(
        "HTTP/1.1 {status} {word}\r\nContent-Type: {kind}\r\n{size}Connection: close\r\nCache-Control: no-store\r\n\
         Content-Security-Policy: {POLICY}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\r\n"
    )
}

fn send(r: &mut BufReader<TcpStream>, status: u16, kind: &str, body: &[u8]) -> io::Result<()> {
    let c = r.get_mut();
    c.write_all(&[header(status, kind, Some(body.len())).as_bytes(), body].concat())?;
    // Closed with some of the request unread, the connection is reset, and
    // the browser may lose the answer: read what is left first.
    c.shutdown(Shutdown::Write)?;
    io::copy(&mut r.take(128 << 20), &mut io::sink()).map(|_| ())
}

fn refuse(r: &mut BufReader<TcpStream>, status: u16, why: &str) -> io::Result<()> {
    send(r, status, "text/plain; charset=utf-8", why.as_bytes())
}

fn json(r: &mut BufReader<TcpStream>, v: Value) -> io::Result<()> {
    send(r, 200, "application/json", v.to_string().as_bytes())
}

impl Ui for Server {
    fn ask(&self, q: Question) -> Result<String, Gone> {
        let kind = match q.kind {
            Kind::Chat | Kind::More => "chat",
            Kind::Approve => "approve",
            Kind::Choose => "choose",
            Kind::YesNo => "yesno",
            Kind::Secret => "secret",
            Kind::Text => "text",
        };
        let mut st = self.st();
        st.asks += 1;
        let mut a = json!({"id": st.asks, "kind": kind, "prompt": q.prompt, "default": q.default,
            "options": q.options, "cancel": stop::busy()});
        if q.kind == Kind::Approve && !st.change.is_empty() {
            a["diff"] = st.change.as_str().into();
        }
        (st.ask, st.reply) = (Some(a), None);
        st.send_now();
        let r = loop {
            if let Some(r) = st.reply.take() {
                break r;
            }
            if stop::leaving() {
                return Err(Gone::Ended);
            }
            st = self.0.answered.wait_timeout(st, Duration::from_millis(200)).unwrap().0;
        };
        st.note(&q, &r);
        st.sent = r.1;
        st.send_now();
        r.0
    }

    fn say(&self, text: &str) {
        let mut st = self.st();
        for l in text.split('\n') {
            st.add(json!({"kind": "line", "text": l}));
        }
    }

    fn token(&self, text: &str) {
        let mut st = self.st();
        st.live += text;
        st.due = true;
        self.0.typed.notify_one();
    }

    fn reply_end(&self, text: &str) {
        let mut st = self.st();
        st.live.clear();
        if !text.trim().is_empty() {
            st.add(json!({"kind": "reply", "text": text, "html": mark::html(text)}));
        }
        st.send_now();
    }

    fn replace(&self, text: &str) {
        let mut st = self.st();
        if let Some(at) = st.entries.iter().rposition(|e| e["kind"] == "reply") {
            st.entries[at]["text"] = text.into();
            st.entries[at]["html"] = mark::html(text).into();
            let e = json!({"type": "entry", "at": at, "entry": st.entries[at]});
            st.send(e);
        }
    }

    fn stats(&self, s: Stats) {
        let mut st = self.st();
        for (k, v) in [("used", json!(s.used)), ("window", json!(s.window)), ("speed", json!(s.speed))] {
            st.status[k] = v;
        }
    }

    fn status(&self, s: Status) {
        let mut st = self.st();
        let keep = st.status["model"] == s.model.as_str() && !s.chat.is_empty();
        let old = |k: &str| if keep { st.status[k].clone() } else { json!(0) };
        let (used, speed) = (old("used"), old("speed"));
        st.status = json!({"model": s.model, "server": s.server, "window": s.window, "terse": s.terse, "tunnel": s.tunnel,
            "chat": s.chat, "title": s.title, "used": used, "speed": speed,
            "folder": s.folder.as_ref().map_or(String::new(), |f| util::short(f))});
        if let (Some(c), Some(f)) = (&mut st.chats, s.folder) {
            c.1 = f;
        }
    }

    fn change(&self, preview: &str) {
        self.st().change = preview.into();
    }

    fn history(&self, msgs: &[Message]) {
        let mut st = self.st();
        st.entries.clear();
        st.pics.clear();
        for m in msgs {
            match m.role.as_str() {
                "user" => {
                    let e = st.user(&m.content, &m.images);
                    st.entries.push(e);
                }
                "assistant" => {
                    if !m.content.trim().is_empty() {
                        st.entries.push(json!({"kind": "reply", "text": m.content, "html": mark::html(&m.content), "when": 0}));
                    }
                    for c in &m.calls {
                        st.entries.push(json!({"kind": "line", "text": format!("  · {}", tools::summary(c)), "when": 0}));
                    }
                }
                _ => {}
            }
        }
        let all = st.all();
        st.send(all);
    }

    fn attached(&self) -> Vec<Image> {
        std::mem::take(&mut self.st().sent)
    }
}

/// Ctrl-C in the terminal ends nr while the page has the chat.
pub fn ctrl_c_leaves() {
    stop::CTRL_C_LEAVES.store(true, SeqCst);
}
