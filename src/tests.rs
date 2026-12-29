//! The chat from end to end: a stand-in model on this machine, and a front
//! end that answers from a list, or the real page.

use crate::{
    chat::Session,
    commands::{self, End},
    config::{Config, Model, Server},
    images,
    keys::Manager,
    llm::Message,
    stop,
    store::{Chats, Usage},
    tools::Workspace,
    ui::{Gone, Kind, Question, Stats, Ui},
    util, web,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    cell::Cell,
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

/// Turns share one stop flag, as nr has one chat.
static ONE: Mutex<()> = Mutex::new(());

pub fn alone() -> MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A model server that gives these replies in turn: text, a tool call
/// ("name {json}"), "!400 why" for a refusal, "hang" to stop after a word.
/// After "cut " the connection ends with the reply half done; "gone " also
/// takes the server away, until off is cleared.
struct Fake {
    url: String,
    asked: Arc<Mutex<Vec<Value>>>,
    off: Arc<AtomicBool>,
}

fn fake(replies: &[&str]) -> Fake {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
    let replies: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(replies.iter().map(|s| s.to_string()).collect()));
    let log = asked.clone();
    let off: Arc<AtomicBool> = Arc::default();
    let is_off = off.clone();
    thread::spawn(move || {
        for c in l.incoming().flatten() {
            if is_off.load(SeqCst) {
                continue; // closed at once
            }
            let (log, replies, off) = (log.clone(), replies.clone(), is_off.clone());
            thread::spawn(move || {
                let (head, body) = request(&c);
                let mut c = c;
                if head.contains("/models ") {
                    let b = r#"{"data":[{"id":"tiny"},{"id":"big"}]}"#;
                    write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{b}", b.len()).unwrap();
                    return;
                }
                log.lock().unwrap().push(serde_json::from_slice(&body).unwrap());
                let r = replies.lock().unwrap().pop_front().unwrap_or("(no more replies)".into());
                if let Some(e) = r.strip_prefix('!') {
                    let _ = write!(c, "HTTP/1.1 {} Refused\r\nContent-Length: {}\r\n\r\n{}", &e[..3], e.len() - 4, &e[4..]);
                    return;
                }
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
                let mut send = |v: Value| write!(c, "data: {v}\n\n").and_then(|_| c.flush());
                if r == "hang" {
                    let _ = send(json!({"choices": [{"delta": {"content": "partial"}}]}));
                    thread::sleep(Duration::from_secs(10));
                    return;
                }
                let gone = r.strip_prefix("gone ");
                off.fetch_or(gone.is_some(), SeqCst);
                let cut = gone.or(r.strip_prefix("cut "));
                let r = cut.unwrap_or(&r);
                if let Some((name, args)) = r.split_once(" {").filter(|(n, _)| !n.contains(' ')) {
                    // In pieces, as servers send them.
                    let args = format!("{{{args}");
                    let (a, b) = args.split_at(args.len() / 2);
                    let _ = send(json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": name, "arguments": a}}]}}]}));
                    let _ = send(json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": b}}]}}]}));
                } else {
                    let _ = send(json!({"choices": [{"delta": {"content": r}}]}));
                }
                if cut.is_some() {
                    return;
                }
                let _ = send(json!({"choices": [], "usage": {"prompt_tokens": 100, "completion_tokens": 5}}));
                let _ = write!(c, "data: [DONE]\n\n");
            });
        }
    });
    Fake { url, asked, off }
}

fn request(c: &TcpStream) -> (String, Vec<u8>) {
    let mut r = BufReader::new(c);
    let (mut head, mut size) = (String::new(), 0);
    loop {
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        if let Some(n) = l.to_lowercase().strip_prefix("content-length:") {
            size = n.trim().parse().unwrap();
        }
        if l.trim().is_empty() {
            break;
        }
        head += &l;
    }
    let mut b = vec![0; size];
    r.read_exact(&mut b).unwrap();
    (head, b)
}

/// Answers questions from a list and keeps what was shown.
#[derive(Default)]
struct Script {
    answers: Mutex<VecDeque<String>>,
    seen: Mutex<Vec<String>>,
}

impl Script {
    fn new(a: &[&str]) -> Arc<Script> {
        Arc::new(Script { answers: Mutex::new(a.iter().map(|s| s.to_string()).collect()), seen: Mutex::default() })
    }
    fn put(&self, s: String) {
        self.seen.lock().unwrap().push(s);
    }
    fn text(&self) -> String {
        self.seen.lock().unwrap().join("\n")
    }
}

impl Ui for Script {
    fn ask(&self, q: Question) -> Result<String, Gone> {
        for (i, o) in q.options.iter().enumerate() {
            self.put(format!("{}) {o}", i + 1));
        }
        self.put(q.line());
        match self.answers.lock().unwrap().pop_front() {
            None => Err(Gone::Ended),
            // By name, as the numbers depend on the machine.
            Some(a) => Ok(q.options.iter().position(|o| *o == a).map_or(a, |i| (i + 1).to_string())),
        }
    }
    fn say(&self, t: &str) {
        self.put(t.into());
    }
    fn token(&self, _: &str) {}
    fn reply_end(&self, t: &str) {
        self.put(format!("reply: {t}"));
    }
    fn replace(&self, t: &str) {
        self.put(format!("short: {t}"));
    }
    fn stats(&self, s: Stats) {
        self.put(format!("used {} of {}", s.used, s.window));
    }
}

fn session(name: &str, f: &Fake, ui: Arc<dyn Ui>) -> Session {
    let dir = fs::canonicalize(util::temp(name)).unwrap();
    let work = dir.join("work");
    let root = work.join("site");
    fs::create_dir_all(&root).unwrap();
    let own = dir.join("nr");
    fs::create_dir_all(&own).unwrap();
    let m = |id: &str| Model { server: "rig".into(), id: id.into(), tools: true, context: 8192 };
    Session {
        ui,
        cfg: Config {
            servers: vec![Server { name: "rig".into(), base_url: f.url.clone(), key: "k".into() }],
            worker: m("tiny"),
            known: vec![m("big")],
            ..Default::default()
        },
        cfg_path: own.join("nr.json"),
        wg: Manager::new(&own),
        log: Usage::open(own.join(Usage::FILE)).ok(),
        store: Chats { dir: own.join("sessions"), work: work.clone() },
        space: Some(Workspace { root, out_dir: own.join("out"), own, read_only: false }),
        work,
        always: Cell::new(false),
        in_page: false,
        msgs: vec![],
        id: String::new(),
        last_in: 0,
        consults: 0,
        blind: None,
        link: Default::default(),
    }
}

fn last_text(v: &Value) -> String {
    let m = v["messages"].as_array().unwrap().last().unwrap();
    m["content"].as_str().map_or(m["content"].to_string(), String::from)
}

#[test]
fn tools_run_when_allowed_and_the_chat_is_kept() {
    let _g = alone();
    let f = fake(&[
        r#"write_file {"path":"a.txt","content":"one\n"}"#,
        r#"run {"command":"echo no > b.txt"}"#,
        r#"read_file {"path":"a.txt"}"#,
        "Made **it**.",
    ]);
    let ui = Script::new(&["make a file", "y", "n", "/usage", "/sessions", "/clear", "/resume", "/nope", "/quit"]);
    let mut s = session("tools", &f, ui.clone());
    assert_eq!(s.run(), End::Quit);
    let t = ui.text();
    for want in ["    +one", "  allow write a.txt (1 line)? [y/n/a=always] ", "  · read a.txt", "reply: Made **it**.", "used 105 of 8192",
        " 4 calls", "make a file", "(8 messages)", "error: no command /nope"] {
        assert!(t.contains(want), "{want:?} not in:\n{t}");
    }
    let root = s.folder();
    assert!(fs::read_to_string(root.join("a.txt")).unwrap() == "one\n" && !root.join("b.txt").exists());
    let asked = f.asked.lock().unwrap();
    assert!(last_text(&asked[2]).contains("declined") && last_text(&asked[3]).contains("1\tone"));
    let sys = asked[0]["messages"][0]["content"].as_str().unwrap();
    assert!(sys.contains(&root.display().to_string()) && !sys.contains("user's work folder"));
    let names: Vec<_> = asked[0]["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["read_file", "list_dir", "grep", "write_file", "edit_file", "run", "explore", "task_list", "task_done"]);
    assert_eq!(s.msgs.len(), 8);
}

#[test]
fn helpers_tasks_and_advice() {
    let _g = alone();
    let f = fake(&[
        r#"explore {"question":"where is x?"}"#,
        r#"write_file {"path":"bad","content":""}"#, // the helper tries to write
        "x is at a.rs:1",
        r#"task_list {}"#,
        r#"task_done {"number":1}"#,
        r#"consult {"question":"how?"}"#,
        "Try this.",
        "Done.",
    ]);
    let ui = Script::new(&["go"]);
    let mut s = session("helpers", &f, ui.clone());
    s.cfg.consult = s.cfg.known.first().cloned();
    fs::create_dir_all(s.folder().join(".nr")).unwrap();
    fs::write(s.task_path(), "- [ ] ship it\n").unwrap();
    s.run();
    let asked = f.asked.lock().unwrap();
    let said: Vec<String> = asked.iter().map(last_text).collect();
    assert!(said[1] == "where is x?" && said[2].contains("may only read") && said[3] == "x is at a.rs:1");
    assert!(said[4] == "1. ship it" && said[5] == "ticked: ship it" && said[7] == "Try this.", "{said:?}");
    assert_eq!(asked[6]["model"], "big");
    assert!(said[6].contains("[called explore]") && said[6].ends_with("Question: how?"));
    assert_eq!(fs::read_to_string(s.task_path()).unwrap(), "- [x] ship it\n");
    assert!(!s.folder().join("bad").exists() && ui.text().contains("reply: Done."));
}

#[test]
fn terse_replies_and_long_chats() {
    let _g = alone();
    let long = "word ".repeat(80);
    let f = fake(&[&long, "Short.", "It was about words.", "ok"]);
    let ui = Script::new(&["hi", "next"]);
    let mut s = session("terse", &f, ui.clone());
    s.cfg.terse = true;
    s.cfg.worker.context = 300; // the system prompt alone nearly fills it
    s.msgs = vec![Message::new("user", "old ".repeat(200)), Message::new("assistant", "yes")];
    s.space = None;
    s.cfg.worker.context = 1200;
    s.run();
    let t = ui.text();
    assert!(t.contains("short: Short.") && !t.contains("summarising"), "{t}");
    let asked = f.asked.lock().unwrap();
    assert!(last_text(&asked[0]).starts_with("hi\n\n(Reply in at most three short lines"));
    assert_eq!(asked[2]["messages"][3]["content"], "Short.", "the short version is what is kept");
    assert!(asked[0]["tools"].is_null());
    drop(asked);

    let f = fake(&["SUMMARY", "ok"]);
    let ui = Script::new(&["and now?"]);
    let mut s = session("long", &f, ui.clone());
    s.space = None;
    s.msgs = vec![Message::new("user", "é".repeat(20000)), Message::new("assistant", "yes")];
    s.run();
    assert!(ui.text().contains("summarising"));
    let asked = f.asked.lock().unwrap();
    assert!(last_text(&asked[0]).len() < 4000 && asked[0]["max_tokens"] == 2048);
    let kept: Vec<_> = s.msgs.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(kept, ["Summary of the session so far:\n\nSUMMARY", "Understood; carrying on from the summary.", "and now?", "ok"]);
}

#[test]
fn images_and_models_that_refuse_them() {
    let _g = alone();
    let f = fake(&["a dot", "!400 this model has no vision", "text only", "still text"]);
    let ui = Script::new(&["see dot.gif", "again dot.gif", "and dot.gif"]);
    let mut s = session("images", &f, ui.clone());
    fs::write(s.folder().join("dot.gif"), STANDARD.decode(images::GIF).unwrap()).unwrap();
    s.run();
    let asked = f.asked.lock().unwrap();
    let parts = &asked[0]["messages"][1]["content"];
    assert_eq!((&parts[0]["text"], &parts[1]["image_url"]["url"]), (&json!("see dot.gif"), &json!(format!("data:image/gif;base64,{}", images::GIF))));
    assert_eq!(asked[2]["messages"][1]["content"], "see dot.gif\n[image: dot.gif · 1×1]");
    let t = ui.text();
    assert!(t.contains("tiny does not take images: going on without them") && t.contains("dot.gif not sent: tiny does not take images"), "{t}");
    assert_eq!(s.store.load(&s.id).unwrap()[0].images.len(), 1, "the image is saved with the chat");
}

#[test]
fn failures_do_not_spoil_the_chat() {
    let _g = alone();
    let f = fake(&["!500 broken", "fine", "!400 too long"]);
    let ui = Script::new(&["one", "two", "three"]);
    let mut s = session("fail", &f, ui.clone());
    s.run();
    assert!(ui.text().contains("error: 500 Refused: broken"));
    assert_eq!(s.msgs.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), ["two", "fine"]);
}

const LOST: &str = "  connection lost, waiting...";
const BACK: &str = "  back, carrying on";

/// Waits for something another thread does.
fn soon(what: &str, ok: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < end, "never: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn contents(ms: &[Message]) -> Vec<&str> {
    ms.iter().map(|m| m.content.as_str()).collect()
}

#[test]
fn a_reply_cut_off_is_asked_for_again() {
    let _g = alone();
    let f = fake(&["cut Half of the ans", "cut Half ag", "The whole answer.", "Two."]);
    let ui = Script::new(&["one", "two"]);
    let mut s = session("cut", &f, ui.clone());
    s.run();
    let seen: Vec<String> = ui.seen.lock().unwrap().iter().skip(2).cloned().collect();
    assert_eq!(seen[..8], ["reply: ", LOST, BACK, "reply: ", LOST, BACK, "reply: The whole answer.", "used 105 of 8192"]);
    assert_eq!(contents(&s.msgs), ["one", "The whole answer.", "two", "Two."], "nothing of the halves is kept");
    let asked = f.asked.lock().unwrap();
    assert!(asked.len() == 4 && asked[0] == asked[1] && asked[1] == asked[2], "the same call each time");
}

#[test]
fn a_finished_tool_call_is_not_run_again() {
    let _g = alone();
    // The second reply is a whole tool call, but nothing says that it is.
    let f = fake(&[
        r#"run {"command":"echo x >> first.txt"}"#,
        r#"cut run {"command":"echo x >> second.txt"}"#,
        r#"run {"command":"echo x >> second.txt"}"#,
        r#"explore {"question":"what is there?"}"#,
        r#"list_dir {"path":"."}"#,
        "cut two fi",
        "two files",
        "Done.",
    ]);
    let ui = Script::new(&["go"]);
    let mut s = session("once", &f, ui.clone());
    s.always.set(true);
    s.run();
    let t = ui.text();
    assert!(t.ends_with("reply: Done.\nused 105 of 8192\n> ") && t.matches(LOST).count() == 2 && t.matches(BACK).count() == 2, "{t}");
    for name in ["first.txt", "second.txt"] {
        let b = fs::read_to_string(s.folder().join(name)).unwrap();
        assert_eq!(b.lines().count(), 1, "{name} was written more than once");
    }
    assert_eq!(t.matches("    · list").count(), 1, "a helper goes on where it was too: {t}");
    assert!(s.msgs.iter().any(|m| m.content == "two files"));
}

#[test]
fn a_connection_that_stays_away_ends_the_run() {
    let _g = alone();
    let f = fake(&[r#"run {"command":"echo x >> a.txt"}"#, "gone Half of the ans", "Going on."]);
    let ui = Script::new(&[]);
    let mut s = session("away", &f, ui.clone());
    s.always.set(true);
    s.link.most = Duration::from_millis(3500);
    let (store, folder) = (s.store.clone(), s.folder());
    let t = Instant::now();
    let run = thread::spawn(move || {
        let r = s.send("go", vec![]);
        (s, r)
    });
    // What is finished is saved before the end.
    soon("waiting", || ui.text().contains(LOST));
    let saved = store.load(&store.list(&folder)[0]).unwrap();
    assert!(saved.len() == 3 && saved[2].role == "tool", "{saved:?}");
    let (mut s, r) = run.join().unwrap();
    let e = r.unwrap_err();
    assert!(e.starts_with("the connection did not come back in 0 minutes: "), "{e}");
    assert!(t.elapsed() > Duration::from_millis(3500) && t.elapsed() < Duration::from_secs(7), "{:?}", t.elapsed());
    let text = ui.text();
    assert!(text.ends_with("reply: Half of the ans") && text.matches(LOST).count() == 1 && !text.contains(BACK), "{text}");
    // As it was before: what was read stays, and it goes on from there.
    assert_eq!(s.msgs.last().unwrap().content, "Half of the ans");
    assert_eq!(store.load(&s.id).unwrap(), s.msgs);
    f.off.store(false, SeqCst);
    s.send("continue", vec![]).unwrap();
    assert_eq!(s.msgs.last().unwrap().content, "Going on.");
    assert_eq!(fs::read_to_string(folder.join("a.txt")).unwrap().lines().count(), 1);

    // A helper that gave up is not followed by another ten minutes.
    let f = fake(&[r#"explore {"question":"what?"}"#, "gone Half"]);
    let ui = Script::new(&[]);
    let mut s = session("away-helper", &f, ui.clone());
    s.link.most = Duration::from_millis(1200);
    s.send("go", vec![]).unwrap_err();
    assert_eq!(ui.text().matches(LOST).count(), 1, "{}", ui.text());
}

#[test]
fn waiting_can_be_stopped() {
    let _g = alone();
    // Ctrl-C, in the terminal and with -plain.
    let f = fake(&["gone Half of the ans"]);
    let ui = Script::new(&["go"]);
    let mut s = session("stop-waiting", &f, ui.clone());
    let run = thread::spawn(move || {
        s.run();
        s
    });
    soon("waiting", || ui.text().contains(LOST));
    thread::sleep(Duration::from_millis(1500)); // into a longer wait
    let t = Instant::now();
    assert!(stop::interrupt());
    let s = run.join().unwrap();
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert!(ui.text().contains("reply: Half of the ans\nerror: stopped\n"), "{}", ui.text());
    assert_eq!(contents(&s.msgs), ["go", "Half of the ans"]);
    assert_eq!(s.store.load(&s.id).unwrap(), s.msgs);

    // The page's stop button.
    let f = fake(&["gone Half of the ans", "Back."]);
    let srv = web::Server::start(0).unwrap();
    let mut s = session("stop-waiting-page", &f, Arc::new(srv.clone()));
    let mut p = Page::open(&srv);
    let run = thread::spawn(move || srv.run(&mut s));
    let a = p.asks("chat");
    p.answer(&a, "go");
    p.says(LOST);
    assert!(!p.has("reply", "Half"), "the half is taken off the page while it waits");
    thread::sleep(Duration::from_millis(1500));
    let t = Instant::now();
    p.call("POST", "/stop", "{}");
    let a = p.asks("chat");
    assert!(t.elapsed() < Duration::from_secs(1) && p.has("line", LOST) && p.has("line", "error: stopped"));
    assert_eq!(p.all.iter().filter(|e| e["kind"] == "reply").count(), 1, "what was read is shown once");
    // And it goes on when the server is back.
    f.off.store(false, SeqCst);
    p.answer(&a, "again");
    let a = p.asks("chat");
    assert!(p.has("reply", "Back."));
    p.answer(&a, "/quit");
    run.join().unwrap();
}

#[test]
fn some_failures_are_not_waited_for() {
    let _g = alone();
    // A refusal, also when it comes after a connection that was lost.
    let f = fake(&["fine", "!503 busy", "cut Half", "!500 broken"]);
    let ui = Script::new(&["one", "two", "three"]);
    session("refused", &f, ui.clone()).run();
    let t = ui.text();
    assert!(t.contains("error: 503 Refused: busy") && t.contains("reply: Half\nerror: 500 Refused: broken") && t.matches(LOST).count() == 1, "{t}");

    // A server that never answered: what is wrong is said at once.
    let f = fake(&[]);
    f.off.store(true, SeqCst);
    let ui = Script::new(&[]);
    let mut s = session("never", &f, ui.clone());
    s.cfg.servers[0].base_url = "http://127.0.0.1:1/v1".into();
    assert!(s.send("hi", vec![]).unwrap_err().contains("Is the model server running?"));
    assert!(!ui.text().contains(LOST) && s.msgs.is_empty());
}

#[test]
fn through_the_tunnel_it_waits_unless_that_was_turned_off() {
    let _g = alone();
    let f = fake(&["Hello.", r#"cut run {"command":"echo x > never.txt"}"#, "Hello again.", "gone Half"]);
    let (share, _) = crate::share::tests::shared("share-waits", &f.url, "k");
    let key = crate::share::tests::key(&share, "laptop");
    let ui = Script::new(&[]);
    let mut s = session("tunnel-waits", &f, ui.clone());
    s.always.set(true);
    s.cfg.servers[0].base_url = key.server.clone().unwrap().base_url;
    s.wg.up_with(&key, "a test").unwrap();
    s.send("hi", vec![]).unwrap();
    // nr share ends the connection as if the reply were complete.
    s.send("and", vec![]).unwrap();
    assert!(ui.text().contains(&format!("{LOST}\n{BACK}\nreply: Hello again.")) && !s.folder().join("never.txt").exists(), "{}", ui.text());

    // Turned off while it waits: no more waiting.
    let wg = s.wg.clone();
    let run = thread::spawn(move || {
        let r = s.send("more", vec![]);
        (s, r)
    });
    soon("waiting again", || ui.text().matches(LOST).count() == 2);
    wg.down();
    let t = Instant::now();
    let (mut s, r) = run.join().unwrap();
    assert!(r.as_ref().is_err_and(|e| e == "the tunnel was turned off") && t.elapsed() < Duration::from_secs(5), "{:?} {r:?}", t.elapsed());
    // And turned off before the message: no waiting at all.
    s.cfg.servers[0].base_url = "http://127.0.0.1:1/v1".into(); // answers at once that nothing is there
    s.send("hm", vec![]).unwrap_err();
    assert_eq!(ui.text().matches(LOST).count(), 2, "{}", ui.text());
}

#[test]
fn models_and_folders() {
    let _g = alone();
    let f = fake(&["ok", r#"ping {}"#]);
    let ui = Script::new(&["/model", "rig/big", "/folder", "Up to X", "Go to the work folder", "New folder here…", "../x", "New folder here…", "shop",
        "/folder other", "n", "/folder other", "y", "/folder", "Use this folder", "/model", "rig/tiny  (chat only)", "4096"]);
    let mut s = session("models", &f, ui.clone());
    s.cfg.worker.tools = false;
    let up = format!("Up to {}", util::short(&s.work));
    ui.answers.lock().unwrap().iter_mut().filter(|a| *a == "Up to X").for_each(|a| *a = up.clone());
    s.run();
    let t = ui.text();
    for want in ["worker is now big", "one name, without slashes", "new chat in", "does not exist. Create it?", "error: still in", "(chat only)"] {
        assert!(t.contains(want), "{want:?} not in:\n{t}");
    }
    // Back at the work folder it is no longer offered.
    assert!(s.work.join("shop").is_dir() && s.folder() == s.work.join("other"), "{}\n{t}", s.folder().display());
    let saved = Config::load(&s.cfg_path).unwrap().unwrap();
    assert!(saved.worker.id == "tiny" && saved.find("rig", "big").is_some());
    assert_eq!(commands::start_folder(&s.wg.path("."), &s.work, s.folder()), s.folder());
    assert_eq!(commands::start_folder(&s.wg.path("."), &s.work, "/".into()), s.work);
}

/// A browser with nr's page open.
struct Page {
    host: String,
    key: String,
    events: BufReader<TcpStream>,
    all: Vec<Value>,
}

fn call(host: &str, method: &str, path: &str, headers: &str, body: &str) -> (u16, Vec<u8>) {
    let mut c = TcpStream::connect(host).unwrap();
    write!(c, "{method} {path} HTTP/1.1\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut b = Vec::new();
    c.read_to_end(&mut b).unwrap();
    let at = b.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (String::from_utf8_lossy(&b[9..12]).parse().unwrap(), b[at + 4..].to_vec())
}

impl Page {
    fn open(s: &web::Server) -> Page {
        let link = s.link();
        let (host, code) = link.strip_prefix("http://").unwrap().split_once("/#").unwrap();
        let h = format!("Host: {host}\r\n");
        let body = json!({"code": code}).to_string();
        let (st, b) = call(host, "POST", "/login", &h, &body);
        assert_eq!(st, 200);
        assert_eq!(call(host, "POST", "/login", &h, &body).0, 403, "a used link works no more");
        let key = serde_json::from_slice::<Value>(&b).unwrap()["key"].as_str().unwrap().to_string();
        let mut c = TcpStream::connect(host).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        write!(c, "GET /events HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {key}\r\n\r\n").unwrap();
        let mut events = BufReader::new(c);
        while { let mut l = String::new(); events.read_line(&mut l).unwrap(); !l.trim().is_empty() } {}
        Page { host: host.into(), key, events, all: vec![] }
    }

    fn call(&self, method: &str, path: &str, body: &str) -> (u16, Vec<u8>) {
        call(&self.host, method, path, &format!("Host: {}\r\nAuthorization: Bearer {}\r\n", self.host, self.key), body)
    }

    /// Reads the stream until ok; the question it has then.
    fn until(&mut self, ok: impl Fn(&Value) -> bool) -> Value {
        self.read_until(|e, _| e["type"] != "entry" && ok(e))["ask"].clone()
    }

    /// Reads the stream until this line is in the chat.
    fn says(&mut self, text: &str) {
        self.read_until(|_, all| all.iter().any(|e| e["kind"] == "line" && e["text"] == text));
    }

    fn read_until(&mut self, ok: impl Fn(&Value, &[Value]) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < end, "never came; have {:#?}", self.all);
            let mut l = String::new();
            self.events.read_line(&mut l).unwrap_or_else(|e| panic!("{e}; have {:#?}", self.all));
            let Ok(e) = serde_json::from_str::<Value>(&l) else { continue };
            match e["type"].as_str().unwrap() {
                "all" => self.all = e["entries"].as_array().unwrap().clone(),
                "entry" => {
                    let at = e["at"].as_u64().unwrap() as usize;
                    self.all.resize(self.all.len().max(at + 1), Value::Null);
                    self.all[at] = e["entry"].clone();
                }
                _ => {}
            }
            if ok(&e, &self.all) {
                return e;
            }
        }
    }

    fn asks(&mut self, kind: &str) -> Value {
        self.until(|e| e["ask"]["kind"] == kind)
    }

    fn answer(&self, a: &Value, text: &str) -> u16 {
        self.call("POST", "/answer", &json!({"id": a["id"], "text": text}).to_string()).0
    }

    fn has(&self, kind: &str, text: &str) -> bool {
        self.all.iter().any(|e| e["kind"] == kind && e["text"].as_str().unwrap().contains(text))
    }
}

#[test]
fn the_page_chats_edits_stops_and_reopens() {
    let _g = alone();
    let f = fake(&[r#"write_file {"path":"a.txt","content":"one"}"#, "Made **it**.", r#"run {"command":"echo no > b.txt"}"#, "hang", "a dot"]);
    let srv = web::Server::start(0).unwrap();
    let mut s = session("page", &f, Arc::new(srv.clone()));
    let root = s.folder();
    let mut p = Page::open(&srv);
    let run = thread::spawn(move || srv.run(&mut s));

    let a = p.asks("chat");
    p.answer(&a, "make a file");
    let a = p.asks("approve");
    assert_eq!((&a["diff"], &a["prompt"]), (&json!("+one\n"), &json!("write a.txt (1 line)")));
    assert_eq!((p.answer(&a, "y"), p.answer(&a, "y")), (200, 409), "a second tap answers nothing");
    let a = p.asks("chat");
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one");
    assert!(p.has("reply", "Made") && p.has("change", "write a.txt") && p.all.iter().any(|e| e["html"] == "<p>Made <strong>it</strong>.</p>\n"));

    // Stopping on a question is a no.
    p.answer(&a, "run it");
    p.asks("approve");
    p.call("POST", "/stop", "{}");
    let a = p.asks("chat");
    assert!(!root.join("b.txt").exists() && p.has("line", "error: stopped"));

    // Stopping a reply keeps what was read of it.
    p.answer(&a, "again");
    p.until(|e| e["live"].as_str().is_some_and(|l| l.contains("partial")));
    let t = Instant::now();
    p.call("POST", "/stop", "{}");
    let a = p.asks("chat");
    assert!(t.elapsed() < Duration::from_secs(2) && p.has("reply", "partial"));

    // A cancelled list keeps the model; a pick switches it.
    p.answer(&a, "/model");
    let a = p.asks("choose");
    assert!(a["options"].as_array().unwrap().len() == 2 && a["cancel"] == true);
    p.call("POST", "/stop", "{}");
    let a = p.asks("chat");
    assert!(p.has("line", "error: no model picked"));

    // An image alone is a message, and can be fetched with the key only.
    let img = |n: usize, data: &str| json!({"id": a["id"], "text": "", "images": vec![json!({"name": "dot.gif", "data": data}); n]}).to_string();
    let (st, why) = p.call("POST", "/answer", &img(1, "PGh0bWw+"));
    assert!(st == 400 && String::from_utf8_lossy(&why).contains("dot.gif is not a PNG"));
    assert_eq!(p.call("POST", "/answer", &img(7, images::GIF)).0, 400);
    assert_eq!(p.call("POST", "/answer", &img(1, images::GIF)).0, 200);
    let a = p.asks("chat");
    let pic = p.all.iter().find(|e| e["pics"].is_array()).unwrap()["pics"][0].clone();
    assert_eq!(pic["label"], "dot.gif · 1×1");
    let path = format!("/image/{}", pic["id"].as_str().unwrap());
    assert!(p.call("GET", &path, "").1.starts_with(b"GIF89a"));
    assert_eq!(call(&p.host, "GET", &path, &format!("Host: {}\r\n", p.host), "").0, 401);
    assert!(f.asked.lock().unwrap().last().unwrap().to_string().contains(images::GIF));

    // A new chat is empty, and the old one opens again from the list.
    p.answer(&a, "/clear");
    p.until(|e| e["type"] == "all");
    assert!(p.all.is_empty());
    let a = p.asks("chat");
    let list: Value = serde_json::from_slice(&p.call("GET", "/chats", "").1).unwrap();
    assert!(list.as_array().unwrap().len() == 1 && list[0]["title"] == "make a file");
    p.answer(&a, &format!("/resume {}", list[0]["id"].as_str().unwrap()));
    p.until(|e| e["type"] == "all");
    let a = p.asks("chat");
    assert!(p.has("user", "make a file") && p.has("reply", "Made"));
    p.answer(&a, "/quit");
    assert_eq!(run.join().unwrap(), End::Quit);
}

#[test]
fn only_the_opened_page_gets_in() {
    let _g = alone();
    let srv = web::Server::start(0).unwrap();
    let p = Page::open(&srv);
    let (host, key) = (p.host.as_str(), p.key.as_str());
    let port = host.split_once(':').unwrap().1;
    assert!(host.starts_with("127.0.0.1:"));
    let good = format!("Authorization: Bearer {key}\r\n");
    for (name, headers, want) in [
        ("key", format!("Host: {host}\r\n{good}"), 200),
        ("by name", format!("Host: localhost:{port}\r\n{good}Origin: http://localhost:{port}\r\n"), 200),
        ("no key", format!("Host: {host}\r\n"), 401),
        ("wrong key", format!("Host: {host}\r\nAuthorization: Bearer x\r\n"), 401),
        ("empty key", format!("Host: {host}\r\nAuthorization: Bearer \r\n"), 401),
        ("rebound name", format!("Host: evil.example:{port}\r\n{good}"), 403),
        ("another site", format!("Host: {host}\r\n{good}Origin: https://evil.example\r\n"), 403),
        ("sandboxed page", format!("Host: {host}\r\n{good}Origin: null\r\n"), 403),
        ("no host", good.clone(), 403),
    ] {
        assert_eq!(call(host, "POST", "/stop", &headers, "{}").0, want, "{name}");
    }
    let (st, page) = call(host, "GET", "/", &format!("Host: {host}\r\n"), "");
    assert!(st == 200 && page.starts_with(&[0x1f, 0x8b]), "the page is sent packed");
    assert_eq!(call(host, "GET", "/nr.json", &format!("Host: {host}\r\n{good}"), "").0, 404);
}

#[test]
fn setup_on_the_page_hides_keys() {
    let _g = alone();
    let f = fake(&["ok", r#"ping {}"#]);
    let srv = web::Server::start(0).unwrap();
    let mut p = Page::open(&srv);
    let dir: PathBuf = util::temp("setup");
    let ui = srv.clone();
    let run = thread::spawn(move || crate::setup::run(&ui, &Manager::new(&dir)));
    let steps = [("yesno", "n"), ("text", f.url.trim_end_matches("/v1")), ("secret", "sk-hidden"), ("text", "rig"), ("choose", "2"), ("text", "32768"), ("yesno", "")];
    for (kind, text) in steps {
        let a = p.asks(kind);
        assert_eq!(p.answer(&a, text), 200);
    }
    let cfg = run.join().unwrap().unwrap();
    assert_eq!(cfg.worker, Model { server: "rig".into(), id: "big".into(), tools: true, context: 32768 });
    assert_eq!(cfg.servers[0], Server { name: "rig".into(), base_url: f.url.clone(), key: "sk-hidden".into() });
    p.events.get_ref().set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    assert!(!format!("{:?}", p.all).contains("hidden"));
}

#[test]
fn a_time_limit_ends_a_call() {
    let _g = alone();
    let l = TcpListener::bind("127.0.0.1:0").unwrap(); // never answers
    let s = Server { base_url: format!("http://{}/v1", l.local_addr().unwrap()), ..Default::default() };
    let t = Instant::now();
    let r = stop::within(Duration::from_millis(400), || crate::llm::Client { server: &s, tunnel: None }.models());
    assert!(r.unwrap_err().to_string().contains("no answer in time") && t.elapsed() < Duration::from_secs(2));
    assert!(Kind::Chat != Kind::More);
}

#[test]
fn a_key_from_nr_share_is_all_a_drive_needs() {
    let _g = alone();
    let f = fake(&["ok", r#"ping {}"#, "Hello from the rig."]);
    let (share, _) = crate::share::tests::shared("share-first-run", &f.url, "sk-rig");
    let key = crate::share::tests::key(&share, "laptop");
    let own = util::temp("drive");
    let sealed = crate::keys::seal(&key, "correct horse").unwrap();
    fs::write(own.join("laptop.key"), &sealed).unwrap();
    fs::write(own.join("notes.key"), "not one of nr's").unwrap();

    // The first start: the key is found, opened, and leads to the model.
    let wg = Manager::new(&own);
    assert_eq!(wg.adopt(), (vec!["laptop".into()], vec![]));
    assert!(own.join("wg-keys/laptop.key").is_file() && !own.join("laptop.key").exists() && own.join("notes.key").is_file());
    let ui = Script::new(&["wrong", "correct horse", "big", "32768"]);
    let cfg = crate::setup::run(&*ui, &wg).unwrap_or_else(|e| panic!("{e}\n{}", ui.text()));
    assert_eq!(cfg.worker, Model { server: "rig".into(), id: "big".into(), tools: true, context: 32768 });
    assert_eq!(cfg.servers, [Server { name: "rig".into(), base_url: "http://10.77.0.1/v1".into(), key: "sk-rig".into() }]);
    let seen = ui.text();
    assert!(seen.contains("found a key, laptop") && seen.contains("wrong password") && seen.contains("✓ connected"), "{seen}");
    assert!(ui.answers.lock().unwrap().is_empty(), "nothing else is asked");

    // A chat goes through the same tunnel.
    let ui = Script::new(&[]);
    let mut s = session("drive-chat", &f, ui.clone());
    (s.cfg, s.wg) = (cfg.clone(), wg.clone());
    s.send("hi", vec![]).unwrap();
    assert!(ui.text().contains("reply: Hello from the rig."));

    // On a drive that is set up already, the server is added once.
    s.cfg.servers = vec![Server { name: "rig".into(), base_url: "http://127.0.0.1:1/v1".into(), key: String::new() }];
    s.tunnel_up().unwrap();
    s.tunnel_up().unwrap();
    let have: Vec<_> = s.cfg.servers.iter().map(|s| (s.name.as_str(), s.base_url.as_str())).collect();
    assert_eq!(have, [("rig", "http://127.0.0.1:1/v1"), ("rig2", "http://10.77.0.1/v1")]);
    assert!(ui.text().contains("added as rig2"));
    wg.down();

    // The same key again is not put over the one there.
    fs::write(own.join("laptop.key"), &sealed).unwrap();
    let (none, wrong) = wg.adopt();
    assert!(none.is_empty() && wrong[0].contains("already"), "{wrong:?}");
}

/// Every file of nr's own below d that has one of words in it.
fn readable(d: &std::path::Path, words: &[&str]) -> Vec<String> {
    let mut found = vec![];
    for e in fs::read_dir(d).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().unwrap() != "work" {
                found.extend(readable(&p, words));
            }
            continue;
        }
        let b = fs::read(&p).unwrap();
        let has = |w: &&&str| b.windows(w.len()).any(|x| x == w.as_bytes());
        found.extend(words.iter().filter(has).map(|w| format!("{}: {w}", p.display())));
    }
    found
}

#[test]
fn a_lost_drive_tells_nothing() {
    let _g = alone();
    let long = format!("{}the budget is 700\n", "a line of the log\n".repeat(900));
    let f = fake(&["ok", r#"ping {}"#, r#"read_file {"path": "log.txt"}"#, "The answer is fortytwo.", "Again."]);
    let (share, _) = crate::share::tests::shared("share-lost-drive", &f.url, "sk-rig");
    let key = crate::share::tests::key(&share, "laptop");
    let dir = fs::canonicalize(util::temp("lost-drive")).unwrap();
    fs::write(dir.join("laptop.key"), crate::keys::seal(&key, "correct horse").unwrap()).unwrap();
    let site = dir.join("work/site");
    fs::create_dir_all(&site).unwrap();
    fs::write(site.join("log.txt"), &long).unwrap();
    let start = |answers: &[&str], resume: bool| {
        crate::safe::close(&dir);
        let ui = Script::new(answers);
        let flags = crate::Flags { work: Some(site.clone()), resume, ..Default::default() };
        let s = crate::start(&flags, &dir, Manager::new(&dir), ui.clone());
        assert!(ui.answers.lock().unwrap().is_empty(), "not all was asked: {}", ui.text());
        (s, ui)
    };

    // The first start asks for the tunnel's password, and that locks it all.
    let (s, ui) = start(&["correct horse", "big", "32768"], false);
    let mut s = s.unwrap_or_else(|e| panic!("{e}\n{}", ui.text()));
    assert!(ui.text().contains("✓ Locked"), "{}", ui.text());
    let gif = STANDARD.decode(images::GIF).unwrap();
    s.send("where is the treasure", vec![images::Image::new("map.gif", gif.clone()).unwrap()]).unwrap();
    let mut h = crate::plain::History::load(dir.join("history"));
    h.push("where is the treasure");
    h.save();
    s.wg.down();
    let id = s.id.clone();
    for part in ["nr.json", "nr.safe", "history", "nr.usage.jsonl", "sessions/images", "out", "wg-keys/laptop.key"] {
        assert!(dir.join(part).exists(), "{part} was not made");
    }
    let words = ["treasure", "fortytwo", "budget", "line of the log", "rig", "sk-", "big", "10.77", "map.gif", "GIF8", "worker", "correct", "log.txt"];
    assert_eq!(readable(&dir, &words), [""; 0]);

    // Without the password there is nothing; with it, all of it.
    assert!(start(&["wrong", "wronger", "wrongest"], true).0.is_err_and(|e| e.contains("wrong password three times")));
    assert!(start(&[""], true).0.is_err_and(|e| e.contains("needs their password")));
    let (s, ui) = start(&["wrong", "correct horse"], true);
    let mut s = s.unwrap_or_else(|e| panic!("{e}\n{}", ui.text()));
    assert_eq!((s.id.as_str(), s.msgs[0].content.as_str(), s.msgs[0].images[0].data.as_deref()), (id.as_str(), "where is the treasure", Some(&gif)));
    assert!(s.log.as_ref().unwrap().summary().unwrap()[0].contains("calls"));
    let mut h = crate::plain::History::load(dir.join("history"));
    let mut field = crate::plain::Field::default();
    h.browse(&mut field, true);
    assert_eq!(field.string(), "where is the treasure");
    let out = fs::read_dir(dir.join("out")).unwrap().flatten().next().unwrap().path();
    let grep = crate::llm::ToolCall { name: "grep".into(), args: json!({"pattern": "budget", "path": out}).to_string(), ..Default::default() };
    assert!(s.space.as_ref().unwrap().call(&grep, &mut |_, _| false).contains("the budget is 700"));

    // Another password, for the tunnel's key too, and what an older nr left.
    fs::write(dir.join("sessions/old.json"), r#"{"messages": [{"role": "user", "content": "old treasure"}]}"#).unwrap();
    s.ui = Script::new(&["/lock", "battery staple", "battery staple", "and now", "/quit"]);
    assert_eq!(s.run(), End::Quit);
    s.wg.down();
    assert_eq!(readable(&dir, &words), [""; 0]);
    let (s, ui) = start(&["correct horse", "battery staple"], true);
    let s = s.unwrap_or_else(|e| panic!("{e}\n{}", ui.text()));
    assert!(s.wg.tunnel().is_some() && s.msgs.last().unwrap().content == "Again.", "{}", ui.text());
    assert_eq!(s.store.load("old").unwrap()[0].content, "old treasure");
    s.wg.down();
    crate::safe::close(&dir);
}

#[test]
fn a_password_without_a_tunnel_and_an_older_drive() {
    let _g = alone();
    let f = fake(&["ok", r#"ping {}"#]);
    let dir = fs::canonicalize(util::temp("own-password")).unwrap();
    let flags = || crate::Flags { chat: true, ..Default::default() };
    let host = f.url.trim_end_matches("/v1");
    let ui = Script::new(&["short", "correct horse", "correct hose", "correct horse", "correct horse", "n", host, "sk-1", "rig", "big", "4096", "n"]);
    let s = crate::start(&flags(), &dir, Manager::new(&dir), ui.clone()).unwrap_or_else(|e| panic!("{e}\n{}", ui.text()));
    assert!(s.cfg.worker.id == "big" && readable(&dir, &["sk-1", "big"]).is_empty());

    // Enter for none: all stays as it was before there was a lock.
    let open = fs::canonicalize(util::temp("no-password")).unwrap();
    let f = fake(&["ok", r#"ping {}"#]);
    let ui = Script::new(&["", "n", f.url.trim_end_matches("/v1"), "sk-1", "rig", "big", "4096", "n"]);
    let s = crate::start(&flags(), &open, Manager::new(&open), ui.clone()).unwrap_or_else(|e| panic!("{e}\n{}", ui.text()));
    assert!(!open.join("nr.safe").exists() && readable(&open, &["sk-1"]).len() == 1);
    s.log.as_ref().unwrap().log("worker", "rig", "big", (1, 2), Duration::from_millis(5), true);

    // Such a drive with its tunnel locked, as an older nr left it: the
    // tunnel's password locks the rest, and is asked for once from then on.
    let mut cfg = Config::load(&open.join("nr.json")).unwrap().unwrap();
    let (share, _) = crate::share::tests::shared("share-older-drive", &f.url, "");
    cfg.wireguard_sealed = crate::keys::seal(&crate::share::tests::key(&share, "old"), "correct horse").unwrap();
    cfg.save(&open.join("nr.json")).unwrap();
    for (answers, says) in [(["correct horse"], "✓ Locked"), (["correct horse"], "WireGuard up")] {
        crate::safe::close(&open);
        let ui = Script::new(&answers);
        let s = crate::start(&flags(), &open, Manager::new(&open), ui.clone()).unwrap_or_else(|e| panic!("{e}\n{}", ui.text()));
        assert!(ui.text().contains(says) && s.wg.tunnel().is_some() && ui.answers.lock().unwrap().is_empty(), "{}", ui.text());
        assert!(s.cfg.wireguard.is_some() && s.cfg.wireguard_sealed.is_empty());
        assert!(s.log.as_ref().unwrap().summary().unwrap()[0].contains("1 calls"));
        assert_eq!(readable(&open, &["sk-1", "rig", "nrv1$", "10.77", "tokens"]), [format!("{}: nrv1$", open.join("nr.safe").display())]);
        s.wg.down();
    }
    crate::safe::close(&dir);
    crate::safe::close(&open);
}
