//! The chat: streams replies from the worker model, runs its tool calls
//! (asking before writes, edits and commands), and keeps it within the
//! model's context. The commands are in commands.rs.

use crate::{
    config::{Config, Model},
    images::{self, Image},
    keys::Manager,
    llm::{self, tool, Client, Message, Opts, Reply, ToolCall},
    stop,
    store::{Chats, Usage},
    tasks,
    tools::{self, Workspace},
    ui::{Kind, Question, Stats, Ui},
    util,
};
use serde_json::{json, Value};
use std::{cell::Cell, path::PathBuf, sync::Arc};

/// Said with every message, so it holds deep into a long chat.
const TERSE: &str = "Reply in at most three short lines: the result; add one line on work still left \
only when some is, and never say that nothing is left. \
No preamble, recaps or closing offers. Code is not limited.";

/// The most words a terse reply may have before it is shortened.
const TERSE_WORDS: usize = 60;

/// Shortens one reply that ignored the terse rule. It sees only the reply,
/// so the rule against inventing is what keeps the facts.
const TERSE_FIX: &str = "Compress one assistant reply for a terminal. Keep every fact, number, name, \
path, command and outcome exactly; drop preamble, recaps, offers, apologies and connective \
prose. Add nothing. Reply with the compressed text only, in under 60 words.";

const CONSULT: &str = "You are advising another model that is stuck. Read the conversation, \
then answer the question in a few lines: what to do next and why.";

/// The read-only helper's brief: read what it must, keep the answer short, so
/// the main chat gets the conclusion and not the files.
const EXPLORE: &str = "Answer the question using read_file, list_dir and grep. \
Reply in at most six lines, citing path:line. Do not paste files.";

/// Keeps what a long run tends to lose: the goal, the constraints and the
/// decisions, not the chatter.
const SUMMARY: &str = "Summarise this coding session so the work can carry on from the summary \
alone. Keep: the user's goal; every constraint and preference they stated; decisions made \
and why; files changed; what is done and what is left; any error still open. Exact paths, \
names and numbers. Drop the chatter. Plain text, under 400 words.";

/// Tool rounds one message may take, and one helper's question.
const MAX_STEPS: usize = 40;
const EXPLORE_STEPS: usize = 15;
/// How often the model may ask for advice per message.
const MAX_CONSULTS: usize = 2;

pub struct Session {
    pub ui: Arc<dyn Ui>,
    pub cfg: Config,
    pub cfg_path: PathBuf,
    pub wg: Manager,
    pub log: Option<Usage>,
    pub store: Chats,
    pub space: Option<Workspace>, // None: chat only
    pub work: PathBuf,            // the folder projects go in by default
    pub always: Cell<bool>,       // the user approved everything
    pub in_page: bool,            // /web has nowhere to go
    pub msgs: Vec<Message>,
    pub id: String,         // of the saved chat; "" until its first message
    pub last_in: u64,       // prompt tokens of the latest call, as the server said
    pub consults: usize,    // for this message
    pub blind: Option<Model>, // the worker, once it refused images: they go as notes
}

type R<T> = Result<T, String>;

impl Session {
    pub fn say(&self, text: impl AsRef<str>) {
        self.ui.say(text.as_ref());
    }

    /// Whether this chat can read, edit and run things: it has a folder, and
    /// a worker that passed the tool-calling check.
    pub fn has_tools(&self) -> bool {
        self.space.is_some() && self.cfg.worker.tools
    }

    pub fn folder(&self) -> PathBuf {
        self.space.as_ref().map(|s| s.root.clone()).unwrap_or_default()
    }

    /// One model call, logged. show streams its text to the user; helpers,
    /// summaries and shortening run quietly. What came before an error is in
    /// the reply.
    fn call(&self, role: &str, m: &Model, msgs: &[Message], o: &Opts, show: bool) -> (Reply, Result<(), llm::Error>) {
        let mut r = Reply::default();
        let server = match self.cfg.server(&m.server) {
            Ok(s) => s,
            Err(e) => return (r, Err(e.into())),
        };
        let c = Client { server, tunnel: self.wg.tunnel() };
        let res = c.stream(&m.id, msgs, o, &mut r, |t| {
            if show {
                self.ui.token(t)
            }
        });
        if show {
            self.ui.reply_end(&r.text);
            if res.is_ok() {
                self.ui.stats(Stats { used: r.tokens_in + r.tokens_out, window: m.window(), speed: r.speed() });
            }
        }
        if let Some(l) = &self.log {
            l.log(role, &m.server, &m.id, (r.tokens_in, r.tokens_out), r.took, res.is_ok());
        }
        (r, res)
    }

    /// Sends one message to the worker and runs its tool calls until it
    /// answers without one. attached are its images, beside those it names.
    pub fn send(&mut self, text: &str, attached: Vec<Image>) -> R<()> {
        self.consults = 0;
        let asked = !attached.is_empty();
        if asked {
            self.blind = None; // worth another try
        }
        let named = self.named(text, images::MAX_COUNT.saturating_sub(attached.len()));
        let mut m = Message::new("user", text);
        m.images = attached.into_iter().chain(named).collect();
        self.msgs.push(m);
        let r = self.work_on(asked);
        self.save();
        r
    }

    fn work_on(&mut self, asked: bool) -> R<()> {
        let tools = self.has_tools().then(|| self.specs()).unwrap_or_default();
        let o = Opts { tools, ..Default::default() };
        let mut step = 0;
        while step < MAX_STEPS {
            if let Err(e) = self.compact_if_full() {
                self.say(format!("  (could not summarise the chat: {e})"));
            }
            let out = self.outgoing();
            let sends_images = out.iter().any(|m| !m.images.is_empty());
            let (r, res) = self.call("worker", &self.cfg.worker, &out, &o, true);
            if let Err(e) = res {
                if sends_images && e.no_images() {
                    // Left in, they would fail every later message too.
                    let id = &self.cfg.worker.id;
                    if step == 0 && asked {
                        let e = format!("{id} did not take the image, so the message was not sent; /model picks another model ({e})");
                        self.msgs.pop();
                        return Err(e);
                    }
                    self.say(format!("  ({id} does not take images: going on without them)"));
                    self.blind = Some(self.cfg.worker.clone());
                    continue;
                }
                if !r.text.trim().is_empty() {
                    self.msgs.push(Message::new("assistant", r.text)); // cut off, but it was read
                } else if step == 0 {
                    self.msgs.pop(); // unanswered, it would go again with the next one
                }
                return Err(e.to_string());
            }
            self.last_in = r.tokens_in;
            let calls = r.calls;
            self.msgs.push(Message { calls: calls.clone(), ..Message::new("assistant", r.text) });
            if calls.is_empty() || o.tools.is_empty() {
                self.shorten();
                return Ok(());
            }
            for tc in &calls {
                // Every call gets an answer, or servers refuse the chat.
                let content = if stop::stopped() {
                    "error: stopped by the user".into()
                } else {
                    self.say(format!("  · {}", tools::summary(tc)));
                    self.dispatch(tc)
                };
                self.msgs.push(Message { call_id: tc.id.clone(), ..Message::new("tool", content) });
            }
            stop::check().map_err(|e| e.to_string())?;
            step += 1;
        }
        Err(format!("stopped after {MAX_STEPS} tool rounds"))
    }

    pub fn save(&mut self) {
        if self.msgs.is_empty() {
            return;
        }
        if self.id.is_empty() {
            self.id = self.store.new_id(&self.folder());
        }
        if let Err(e) = self.store.save(&self.id, &self.folder(), &self.cfg.worker.id, &self.msgs) {
            self.say(format!("  (chat not saved: {e})"));
        }
    }

    /// The images text names by path, at most max, saying which go.
    fn named(&self, text: &str, max: usize) -> Vec<Image> {
        let (pics, errs) = images::named(text, &self.folder());
        for e in errs {
            self.say(format!("  (image not sent: {e})"));
        }
        let mut out = vec![];
        for p in pics {
            if self.is_blind() {
                self.say(format!("  ({} not sent: {} does not take images)", p.name, self.cfg.worker.id));
            } else if out.len() >= max {
                self.say(format!("  ({} not sent: at most {} images a message)", p.name, images::MAX_COUNT));
            } else {
                self.say(format!("  + image {}", p.label()));
                out.push(p);
            }
        }
        out
    }

    fn is_blind(&self) -> bool {
        self.blind.as_ref() == Some(&self.cfg.worker)
    }

    /// The history as sent: the system prompt first, and the terse rule on
    /// the latest user message only, so the history itself stays clean.
    fn outgoing(&self) -> Vec<Message> {
        let mut out: Vec<Message> = vec![];
        if self.has_tools() {
            out.push(Message::new("system", self.system()));
        }
        let last = self.msgs.iter().rposition(|m| m.role == "user");
        for (i, m) in self.msgs.iter().enumerate() {
            let mut m = m.clone();
            if self.cfg.terse && Some(i) == last {
                m.content += &format!("\n\n({TERSE})");
            }
            out.push(if self.is_blind() { m.into_text() } else { m });
        }
        out
    }

    /// Tells the worker where it is and how to use its tools cheaply.
    fn system(&self) -> String {
        let root = self.folder();
        let os = std::env::consts::OS;
        let mut p = format!(
            "You are a coding agent working in the folder {} on {os}. Use the tools to read, \
             search, edit and run things there; do not guess at file contents. Read big files by line \
             range or grep them. To learn something that needs many reads, ask explore and get a short \
             answer back. Change a file with edit_file; write_file is for new files. When output is cut, \
             grep the saved file rather than running the command again. Stop when the task is done.",
            root.display()
        );
        if root == self.work {
            p += " This is the user's work folder: each project has its own subfolder. Work in the \
                  one the user means, and start a new project in a new subfolder.";
        }
        p
    }

    /// The workspace's tools, and those the chat itself answers.
    fn specs(&self) -> Vec<Value> {
        let q = json!({"question": tools::param("string", "what you need to know")});
        let mut out = self.space.as_ref().map(Workspace::specs).unwrap_or_default();
        out.extend([
            tool("explore", "Hand a question that needs many reads to a helper; get back a short answer with path:line refs.", q.clone(), &["question"]),
            tool("task_list", "List the user's open tasks (.nr/tasks.md).", json!({}), &[]),
            tool("task_done", "Tick an open task you have finished, all of it. Never for a partial start.",
                json!({"number": tools::param("integer", "the task's number from task_list")}), &["number"]),
        ]);
        if self.cfg.consult.is_some() {
            out.push(tool("consult", "Ask a stronger model for advice when stuck or unsure: give the goal, what you tried and the error.", q, &["question"]));
        }
        out
    }

    fn dispatch(&mut self, tc: &ToolCall) -> String {
        let Some(space) = &self.space else { return "error: this chat has no folder".into() };
        let a = tools::args(tc);
        let q = a["question"].as_str().unwrap_or("");
        let r = match tc.name.as_str() {
            "explore" => self.explore(space, q),
            "consult" if self.consults >= MAX_CONSULTS => {
                Err(format!("already consulted {MAX_CONSULTS} times for this message; carry on yourself"))
            }
            "consult" => {
                self.consults += 1;
                self.advise(q, false)
            }
            "task_list" => tasks::open(&self.task_path()).map(|t| tasks::format(&t)),
            "task_done" => tasks::tick(&self.task_path(), tools::num(&a, "number")).map(|t| {
                self.say(format!("  ✓ ticked: {t}"));
                format!("ticked: {t}")
            }),
            _ => Ok(space.call(tc, &mut |what, change| self.approve(what, change))),
        };
        r.unwrap_or_else(|e| format!("error: {e}"))
    }

    pub fn task_path(&self) -> PathBuf {
        self.folder().join(".nr").join("tasks.md")
    }

    /// Shows the change and asks before a write, edit or command.
    fn approve(&self, what: &str, change: &str) -> bool {
        if self.always.get() {
            return true;
        }
        self.ui.change(change);
        match self.ui.ask(Question::new(Kind::Approve, what)).unwrap_or_default().trim().to_lowercase().as_str() {
            "y" | "yes" => true,
            "a" | "always" => {
                self.always.set(true);
                true
            }
            _ => false,
        }
    }

    /// Runs a read-only helper on the worker model in a fresh context.
    fn explore(&self, space: &Workspace, q: &str) -> R<String> {
        let helper = Workspace { read_only: true, ..space.clone() };
        let brief = format!("You are a read-only helper in the folder {}. {EXPLORE}", space.root.display());
        let mut msgs = vec![Message::new("system", brief), Message::new("user", q)];
        let o = Opts { tools: helper.specs(), ..Default::default() };
        for _ in 0..EXPLORE_STEPS {
            let (r, res) = self.call("explore", &self.cfg.worker, &msgs, &o, false);
            res?;
            if r.calls.is_empty() {
                return Ok(r.text);
            }
            msgs.push(Message { calls: r.calls.clone(), ..Message::new("assistant", r.text) });
            for tc in &r.calls {
                self.say(format!("    · {}", tools::summary(tc)));
                let content = helper.call(tc, &mut |_, _| false);
                msgs.push(Message { call_id: tc.id.clone(), ..Message::new("tool", content) });
            }
        }
        Err(format!("helper gave no answer in {EXPLORE_STEPS} rounds"))
    }

    /// The chat as plain text, each turn clipped, for a model that reads it
    /// from outside.
    fn transcript(&self, clip: usize) -> String {
        let mut out = String::new();
        for m in &self.msgs {
            let mut body = m.clone().into_text().content;
            for tc in &m.calls {
                body += &format!("\n[called {}]", tools::summary(tc));
            }
            if body.len() > clip {
                body = format!("{}\n…\n{}", util::head(&body, clip / 2), util::tail(&body, clip / 2));
            }
            out += &format!("{}: {body}\n\n", m.role);
        }
        out
    }

    /// Asks the consult model q, with the chat so far.
    fn advise(&self, q: &str, show: bool) -> R<String> {
        let m = self.cfg.consult.as_ref().ok_or("no consult model set: /model consult picks one")?;
        let msgs = [Message::new("system", CONSULT), Message::new("user", format!("{}Question: {q}", self.transcript(2000)))];
        self.say(format!("  [consult {}]", m.id));
        let (r, res) = self.call("consult", m, &msgs, &Opts::default(), show);
        res?;
        Ok(r.text)
    }

    /// /consult: the user asks, and the advice goes into the chat.
    pub fn consult(&mut self, q: &str) -> R<()> {
        if q.is_empty() {
            return Err("usage: /consult <question>".into());
        }
        let advice = self.advise(q, true)?;
        self.msgs.push(Message::new("user", format!("Advice from the consult model on: {q}\n\n{advice}")));
        self.msgs.push(Message::new("assistant", "Noted."));
        self.save();
        Ok(())
    }

    /// The history's size: the server's last count, or about four characters
    /// a token when that is more.
    fn tokens(&self) -> u64 {
        (size(&self.outgoing()) / 4).max(self.last_in)
    }

    /// Summarises the chat and goes on from the summary when it nears the
    /// worker's window. The latest user message stays as it is.
    fn compact_if_full(&mut self) -> R<()> {
        let window = self.cfg.worker.window();
        let now = self.tokens();
        if now * 4 < window * 3 || self.msgs.len() < 3 {
            return Ok(());
        }
        self.say(format!("  (chat near {now} tokens of {window}: summarising)"));
        let msgs = [Message::new("system", SUMMARY), Message::new("user", self.transcript(1500))];
        // A reasoning model's thinking counts towards the limit too, so it is
        // well over the summary's own length where the window has room.
        let o = Opts { max_tokens: (window / 4).clamp(800, 8000), ..Default::default() };
        let (r, res) = self.call("summary", &self.cfg.worker, &msgs, &o, false);
        res?;
        if r.text.trim().is_empty() {
            return Err("the model gave no summary".into());
        }
        let mut kept = vec![
            Message::new("user", format!("Summary of the session so far:\n\n{}", r.text)),
            Message::new("assistant", "Understood; carrying on from the summary."),
        ];
        if let Some(last) = self.msgs.iter().rposition(|m| m.role == "user") {
            // The request, and the work done on it since, stay whole unless
            // they alone are what fills the window.
            let mut tail = self.msgs.split_off(last);
            if size(&tail) / 4 > window / 2 {
                tail.truncate(1);
            }
            kept.extend(tail);
        }
        self.msgs = kept;
        self.last_in = 0;
        Ok(())
    }

    /// Compresses the last reply when terse mode is on and it ran long. The
    /// short version replaces it in the history, so later turns do not pay
    /// for it again. Code is left alone.
    fn shorten(&mut self) {
        let Some(text) = self.msgs.last().map(|m| m.content.clone()) else { return };
        let words = |s: &str| s.split_whitespace().count();
        if !self.cfg.terse || words(&text) <= TERSE_WORDS || text.contains("```") {
            return;
        }
        let msgs = [Message::new("system", TERSE_FIX), Message::new("user", text.as_str())];
        let o = Opts { max_tokens: 300, ..Default::default() };
        let (r, res) = self.call("terse", &self.cfg.worker, &msgs, &o, false);
        let short = r.text.trim();
        if res.is_err() || short.is_empty() || short.contains("```") || words(short) >= words(&text) {
            return;
        }
        self.ui.replace(short);
        if let Some(m) = self.msgs.last_mut() {
            m.content = short.into();
        }
    }
}

fn size(ms: &[Message]) -> u64 {
    ms.iter()
        .map(|m| {
            let calls: usize = m.calls.iter().map(|c| c.args.len()).sum();
            (m.content.len() + calls) as u64 + m.images.iter().map(|i| 4 * i.tokens()).sum::<u64>()
        })
        .sum()
}
