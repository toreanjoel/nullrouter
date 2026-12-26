//! The full terminal interface. From the top: the status band, the chat
//! (scrolls), the message box in its own shade, and a row of keys. The chat
//! runs in a thread of its own; this one draws and reads the keyboard.

use crate::{
    chat::Session,
    commands::End,
    llm::Message,
    mark,
    plain::{Field, History},
    stop,
    text::*,
    tools,
    ui::{Gone, Kind, Question, Stats, Status, Ui},
};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers as Mod, MouseEventKind},
    terminal,
};
use std::{
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// Rows the message box grows to before it scrolls.
const MOST_INPUT: usize = 6;
/// A question that comes up while the user is typing a message takes no
/// answer until they paused this long: a stray "y" must not approve anything.
const PAUSE: Duration = Duration::from_millis(700);
const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

type Answer = Sender<Result<String, Gone>>;

enum Msg {
    Ask(Question, Answer),
    Say(String),
    Token(String),
    ReplyEnd(String),
    Replace(String),
    Stats(Stats),
    Status(Status),
    History(Vec<Message>),
}

/// The chat's side: turns its calls into messages for the screen.
struct Bridge(Sender<Msg>);

impl Bridge {
    fn send(&self, m: Msg) {
        let _ = self.0.send(m); // an error: the screen is gone, and the next question says so
    }
}

impl Ui for Bridge {
    fn ask(&self, q: Question) -> Result<String, Gone> {
        let (tx, rx) = mpsc::channel();
        self.send(Msg::Ask(q, tx));
        rx.recv().unwrap_or(Err(Gone::Ended))
    }
    fn say(&self, text: &str) {
        self.send(Msg::Say(text.into()));
    }
    fn token(&self, text: &str) {
        self.send(Msg::Token(text.into()));
    }
    fn reply_end(&self, text: &str) {
        self.send(Msg::ReplyEnd(text.into()));
    }
    fn replace(&self, text: &str) {
        self.send(Msg::Replace(text.into()));
    }
    fn stats(&self, s: Stats) {
        self.send(Msg::Stats(s));
    }
    fn status(&self, s: Status) {
        self.send(Msg::Status(s));
    }
    fn history(&self, msgs: &[Message]) {
        self.send(Msg::History(msgs.to_vec()));
    }
}

/// One thing in the chat, kept as text to be laid out again when the
/// window's width changes.
enum Block {
    User(String),
    Reply(String),
    Line(String),
    Note(String), // dim
    Warn(String),
}

struct Screen {
    w: usize,
    h: usize,
    blocks: Vec<Block>,
    laid: Vec<Row>, // the blocks at this width
    live: String,   // the reply being streamed
    top: usize,     // the first row of the chat in view
    follow: bool,   // stay at its end
    input: Field,
    hist: History,
    ask: Option<(Question, Answer)>, // what the chat waits for; None while it works
    draft: Field,           // a message being typed when a question came up
    held: Option<Instant>,  // keys still go to it: the last one's time
    since: Instant,
    writing: bool,
    status: Status,
    stats: Stats,
}

impl Screen {
    fn new(hist: History) -> Screen {
        Screen {
            w: 80,
            h: 24,
            blocks: vec![],
            laid: vec![],
            live: String::new(),
            top: 0,
            follow: true,
            input: Field::default(),
            hist,
            ask: None,
            draft: Field::default(),
            held: None,
            since: Instant::now(),
            writing: false,
            status: Status::default(),
            stats: Stats::default(),
        }
    }

    fn resize(&mut self, w: u16, h: u16) {
        (self.w, self.h) = ((w as usize).max(20), (h as usize).max(8));
        self.laid = self.blocks.iter().flat_map(|b| lay(b, self.w)).collect();
    }

    fn add(&mut self, b: Block) {
        self.laid.extend(lay(&b, self.w));
        self.blocks.push(b);
    }

    fn kind(&self) -> Option<Kind> {
        self.ask.as_ref().map(|a| a.0.kind)
    }

    /// Something is asked that is not a message.
    fn is_question(&self) -> bool {
        self.ask.as_ref().is_some_and(|a| !a.0.is_message())
    }

    fn take(&mut self, m: Msg) {
        match m {
            Msg::Ask(q, a) => {
                for (i, o) in q.options.iter().enumerate() {
                    self.add(Block::Line(format!("{}) {o}", i + 1)));
                }
                self.follow |= !q.is_message();
                if !q.is_message() && !self.input.text.is_empty() {
                    self.draft = std::mem::take(&mut self.input);
                    self.held = Some(Instant::now());
                } else if q.is_message() && self.input.text.is_empty() {
                    self.input = std::mem::take(&mut self.draft);
                }
                self.ask = Some((q, a));
            }
            Msg::Say(t) => {
                for l in t.split('\n') {
                    self.add(Block::Line(l.into()));
                }
            }
            Msg::Token(t) => {
                self.writing = true;
                self.live += &t;
            }
            Msg::ReplyEnd(t) => {
                self.live.clear();
                self.writing = false;
                if !t.trim().is_empty() {
                    self.add(Block::Reply(t));
                }
            }
            Msg::Replace(t) => {
                self.add(Block::Note("── shortened ──".into()));
                self.add(Block::Reply(t));
            }
            Msg::Stats(s) => self.stats = s,
            Msg::Status(s) => {
                if s.model != self.status.model || s.chat.is_empty() {
                    self.stats = Stats::default();
                }
                self.status = s;
            }
            Msg::History(msgs) => {
                self.blocks.clear();
                self.laid.clear();
                self.follow = true;
                for m in msgs {
                    match m.role.as_str() {
                        "user" => self.add(Block::User(m.into_text().content)),
                        "assistant" => {
                            if !m.content.trim().is_empty() {
                                self.add(Block::Reply(m.content));
                            }
                            for c in &m.calls {
                                self.add(Block::Line(format!("  · {}", tools::summary(c))));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// Answers what the chat asked, and puts that in the chat too.
    fn answer(&mut self, r: Result<String, Gone>) {
        let Some((q, to)) = self.ask.take() else { return };
        self.input.set("");
        if let Ok(t) = &r {
            if q.is_message() {
                let sent = q.kind == Kind::Chat && t.trim() != "\"\"\"";
                if !t.trim().is_empty() {
                    self.add(Block::User(t.clone()));
                    if sent {
                        self.hist.push(t);
                    }
                }
                self.follow = true;
            } else {
                let said = if q.kind == Kind::Secret && !t.is_empty() { "••••••" } else { t };
                self.add(Block::Note(format!("{} {said}", q.line().trim())));
            }
        }
        self.since = Instant::now();
        let _ = to.send(r);
    }

    fn scroll(&mut self, by: isize) {
        let last = self.chat().len().saturating_sub(self.view());
        self.top = self.top.saturating_add_signed(by).min(last);
        self.follow = self.top == last;
    }

    fn paste(&mut self, s: &str) {
        if self.typing_on() { &mut self.draft } else { &mut self.input }.insert(s);
    }

    /// Whether this key still belongs to the message typed before a question
    /// came up.
    fn typing_on(&mut self) -> bool {
        let on = self.held.is_some_and(|t| t.elapsed() < PAUSE);
        self.held = on.then(Instant::now);
        on
    }

    fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let page = self.view().saturating_sub(2).max(1) as isize;
        if !(ctrl || k.code == KeyCode::Esc) && self.typing_on() {
            self.draft.key(&k);
            return;
        }
        match k.code {
            KeyCode::PageUp => self.scroll(-page),
            KeyCode::PageDown => self.scroll(page),
            KeyCode::Esc => self.stop(true),
            KeyCode::Char('c') if ctrl => self.stop(false),
            KeyCode::Char('d') if ctrl && self.input.text.is_empty() && self.ask.is_some() => self.answer(Err(Gone::Ended)),
            KeyCode::Char('j') if ctrl => self.input.insert("\n"),
            KeyCode::Enter if k.modifiers.intersects(Mod::ALT | Mod::SHIFT) => self.input.insert("\n"),
            KeyCode::Enter if self.ask.is_some() => self.answer(Ok(self.input.string())),
            KeyCode::Up | KeyCode::Down => {
                let up = k.code == KeyCode::Up;
                let (rows, (at, cell)) = self.input.rows(self.input_width());
                if rows.len() > 1 && if up { at > 0 } else { at + 1 < rows.len() } {
                    let (from, to) = rows[if up { at - 1 } else { at + 1 }];
                    self.input.at = (from + cell).min(to);
                } else if !self.is_question() {
                    self.hist.browse(&mut self.input, up);
                }
            }
            _ => {
                self.input.key(&k);
            }
        }
    }

    /// Esc and Ctrl-C: stop the reply; else say no to a question; else empty
    /// the message box; else, with Ctrl-C, leave.
    fn stop(&mut self, esc: bool) {
        if self.ask.is_none() {
            if !stop::stopped() && stop::interrupt() {
                self.add(Block::Warn("⏹ stopped".into()));
            }
        } else if self.is_question() {
            if self.kind() == Some(Kind::Approve) {
                self.answer(Ok(String::new()));
            } else {
                self.answer(Err(Gone::Stopped));
            }
        } else if esc || !self.input.text.is_empty() {
            self.input.set("");
        } else {
            self.answer(Err(Gone::Ended));
        }
    }

    fn input_width(&self) -> usize {
        self.w - 7
    }

    /// The message box, and where the cursor goes in it.
    fn deck(&self) -> (Vec<String>, (usize, usize)) {
        let bg = if self.is_question() { DECK_ASK } else { DECK };
        let empty = || paint(&vec![], Some(bg), self.w);
        let mut out = vec![empty()];
        if let Some((q, _)) = self.ask.as_ref().filter(|_| self.is_question()) {
            let mut rows = wrap(&row(fg(WARN).bold(), q.line().trim()), self.w - 4);
            // A long command is in the chat whole; its end says what is asked.
            let more = rows.len().saturating_sub((self.h / 3).max(1));
            rows.drain(..more);
            out.extend(prefix(rows, (fg(FG), "  "), (fg(FG), "  ")).iter().map(|r| paint(r, Some(bg), self.w)));
        }
        let (rows, (at, cell)) = self.input.rows(self.input_width());
        let first = at.saturating_sub(MOST_INPUT - 1).max(rows.len().min(at + 1).saturating_sub(MOST_INPUT));
        let y = out.len() + at - first;
        let mark = fg(if self.ask.is_some() { USER } else { DIM }).bold();
        for (i, (a, b)) in rows.iter().enumerate().skip(first).take(MOST_INPUT) {
            let text: String = match self.kind() {
                Some(Kind::Secret) => "•".repeat(b - a),
                _ => self.input.text[*a..*b].iter().map(|c| if *c == '\t' { ' ' } else { *c }).collect(),
            };
            let mut r = row(mark, if i == 0 { "  ❯  " } else { "     " });
            r.push(if self.input.text.is_empty() && self.kind() == Some(Kind::Chat) { (fg(DIM), "Message nr".into()) } else { (fg(FG), text) });
            out.push(paint(&r, Some(bg), self.w));
        }
        out.push(empty());
        (out, (y, 5 + cell))
    }

    /// Rows the chat has: what the band, the message box and the keys leave.
    fn view(&self) -> usize {
        (self.h - 3).saturating_sub(self.deck().0.len()).max(1)
    }

    /// The whole chat, with what is being written.
    fn chat(&self) -> Vec<Row> {
        let mut out = self.laid.clone();
        if !self.live.trim().is_empty() {
            out.extend(lay(&Block::Reply(self.live.clone()), self.w));
        }
        if self.ask.is_none() {
            let t = self.since.elapsed();
            let spin = SPIN[(t.as_millis() / 90) as usize % SPIN.len()];
            let what = if self.writing { "writing" } else { "thinking" };
            out.push(vec![(fg(LOCAL), format!("  {spin} ")), (fg(DIM), format!("{what} {:.1}s", t.as_secs_f64()))]);
        }
        out
    }

    fn band(&self) -> String {
        let s = &self.status;
        let mut r = row(fg(TOOL).bold(), "  ◆ nr");
        let mut put = |t: String| {
            if !t.is_empty() {
                r.push((fg(DIM), format!("  │  {t}")));
            }
        };
        put(format!("{} @ {}", s.model, s.server));
        if self.stats.used > 0 {
            let of = self.stats.window.max(1);
            put(format!("ctx {}/{} {}%", short(self.stats.used), short(of), self.stats.used * 100 / of));
        }
        if self.stats.speed > 0.0 {
            put(format!("{:.0} tok/s", self.stats.speed));
        }
        put(s.tunnel.into());
        paint(&r, Some(SURFACE), self.w)
    }

    /// Every row of the screen, and the cursor's row and cell.
    fn frame(&mut self) -> (Vec<String>, (usize, usize)) {
        let (deck, (y, x)) = self.deck();
        let view = (self.h - 3).saturating_sub(deck.len()).max(1);
        let chat = self.chat();
        let last = chat.len().saturating_sub(view);
        if self.follow {
            self.top = last;
        }
        self.top = self.top.min(last);
        let mut out = vec![self.band(), String::new()];
        out.extend(chat[self.top..].iter().take(view).map(|r| paint(r, None, self.w)));
        out.resize(2 + view, String::new());
        out.extend(deck);
        let keys = if self.is_question() { "  enter answer · esc no" } else { "  enter send · alt+enter new line · pgup/pgdn scroll · esc stop · /help" };
        out.push(paint(&row(fg(DIM), keys), None, self.w));
        out.truncate(self.h);
        (out, ((2 + view + y).min(self.h - 1), x))
    }
}

/// 950, 12.3k.
fn short(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=99_999 => format!("{:.1}k", n as f64 / 1000.0).replace(".0k", "k"),
        _ => format!("{}k", (n + 500) / 1000),
    }
}

fn lay(b: &Block, w: usize) -> Vec<Row> {
    let rail = |rows, colour| prefix(rows, (fg(colour), "  │ "), (fg(colour), "  │ "));
    let lines = |st: Style, t: &str| {
        let t = t.trim_end();
        let bare = t.trim_start_matches(' ');
        let pad = " ".repeat(2 + (t.len() - bare.len()).min(w / 2));
        prefix(wrap(&row(st, bare), w.saturating_sub(pad.len() + 1)), (st, &pad), (st, &pad))
    };
    match b {
        Block::User(t) => {
            let mut out = vec![vec![]];
            out.extend(rail(wrap(&row(fg(FG), t.trim_end()), w - 6), RAIL_USER));
            out.push(vec![]);
            out
        }
        Block::Reply(t) => rail(mark::rows(t, w - 6), RAIL_REPLY),
        Block::Note(t) => lines(fg(DIM), t),
        Block::Warn(t) => lines(fg(WARN), t),
        Block::Line(t) => {
            // Tool calls, diffs, errors and notes, told by how they start.
            let s = t.trim_start();
            if let Some(rest) = t.strip_prefix("nr · ") {
                let mut r = row(fg(TOOL).bold(), "  ◆ nr");
                r.push((fg(DIM), format!(" · {rest}")));
                return wrap(&r, w);
            }
            let starts = |all: &[&str]| all.iter().any(|p| s.starts_with(p));
            let colour = match () {
                _ if starts(&["· "]) => return lines(fg(TOOL), &t.replacen("· ", "⏺ ", 1)),
                _ if starts(&["@@"]) => LINK,
                _ if starts(&["+", "✓"]) => OK,
                _ if starts(&["-"]) => ERR,
                _ if starts(&["error:"]) => return lines(fg(ERR).bold(), t),
                _ if starts(&["warning", "nr:"]) => WARN,
                _ if starts(&["(", "──"]) => DIM,
                _ => FG,
            };
            lines(fg(colour), t)
        }
    }
}

static ON: AtomicBool = AtomicBool::new(false);

/// Gives the terminal back as it was. Safe to call at any time.
pub fn restore() {
    if !ON.swap(false, SeqCst) {
        return;
    }
    let mut out = io::stdout();
    #[cfg(windows)]
    let _ = crossterm::execute!(out, event::DisableMouseCapture);
    let _ = write!(out, "\x1b[?1000l\x1b[?1006l\x1b[?2004l\x1b[?2026l\x1b[?1049l\x1b[?25h\x1b[0m\x1b]111\x07\x1b]110\x07");
    let _ = out.flush();
    let _ = terminal::disable_raw_mode();
}

/// Full screen, with nr's own page and text colour under everything, so its
/// other colours fit whatever the terminal's are.
fn begin() -> io::Result<()> {
    terminal::enable_raw_mode()?;
    ON.store(true, SeqCst);
    let mut out = io::stdout();
    write!(out, "\x1b[?1049h\x1b]11;#{PAGE:06x}\x07\x1b]10;#{FG:06x}\x07\x1b[2J\x1b[?2004h")?;
    // The wheel, without every movement of the mouse.
    #[cfg(unix)]
    write!(out, "\x1b[?1000h\x1b[?1006h")?;
    #[cfg(windows)]
    crossterm::execute!(out, event::EnableMouseCapture)?;
    out.flush()
}

/// Runs the chat in the full interface until it ends or goes on elsewhere.
pub fn run(mut s: Session, hist: History) -> Result<(Session, End), String> {
    let (tx, rx) = mpsc::channel();
    s.ui = Arc::new(Bridge(tx));
    if !s.msgs.is_empty() {
        s.ui.history(&s.msgs);
    }
    begin().map_err(|e| {
        restore();
        format!("the full interface did not start ({e}); try -plain")
    })?;
    let chat = thread::spawn(move || {
        let end = s.run();
        s.ui = Arc::new(Bridge(mpsc::channel().0)); // the screen sees this one go
        (s, end)
    });
    let mut screen = Screen::new(hist);
    let r = draw(&mut screen, rx);
    restore();
    screen.hist.save();
    drop(screen); // with it goes any question still open
    let (s, end) = chat.join().map_err(|_| "the chat ended unexpectedly")?;
    r.map(|_| (s, end)).map_err(|e| format!("the terminal: {e}"))
}

fn draw(s: &mut Screen, rx: Receiver<Msg>) -> io::Result<()> {
    let mut out = io::stdout();
    let mut was: Vec<String> = vec![];
    let (w, h) = terminal::size()?;
    s.resize(w, h);
    let mut changed = true;
    loop {
        loop {
            match rx.try_recv() {
                Ok(m) => s.take(m),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()), // the chat is over
            }
            changed = true;
        }
        if stop::leaving() {
            return Ok(());
        }
        let working = s.ask.is_none();
        if changed || working {
            let (now, (y, x)) = s.frame();
            let mut b = String::from("\x1b[?2026h\x1b[?25l");
            for (i, r) in now.iter().enumerate().filter(|(i, r)| was.get(*i) != Some(r)) {
                b += &format!("\x1b[{};1H\x1b[0m\x1b[K{r}", i + 1);
            }
            b += &format!("\x1b[{};{}H\x1b[?25h\x1b[?2026l", y + 1, x + 1);
            out.write_all(b.as_bytes())?;
            out.flush()?;
            was = now;
        }
        changed = false;
        // Working, the chat sends more, and the clock runs; else only a key
        // changes anything.
        let mut wait = Duration::from_millis(if working { 40 } else { 150 });
        while event::poll(wait)? {
            changed = true;
            wait = Duration::ZERO;
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => s.key(k),
                Event::Paste(t) => s.paste(&t),
                Event::Mouse(m) => match m.kind {
                    MouseEventKind::ScrollUp => s.scroll(-3),
                    MouseEventKind::ScrollDown => s.scroll(3),
                    _ => {}
                },
                Event::Resize(w, h) => {
                    s.resize(w, h);
                    was.clear();
                    write!(out, "\x1b[0m\x1b[2J")?;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows without their colours.
    fn seen(s: &mut Screen) -> Vec<String> {
        let strip = |r: &String| {
            let mut out = String::new();
            let mut it = r.chars();
            while let Some(c) = it.next() {
                if c == '\x1b' {
                    it.by_ref().find(|c| *c == 'm');
                } else {
                    out.push(c);
                }
            }
            out.trim_end().to_string()
        };
        s.frame().0.iter().map(strip).collect()
    }

    fn screen() -> Screen {
        let mut s = Screen::new(History::default());
        s.resize(60, 20);
        s.take(Msg::Status(Status { model: "tiny".into(), server: "rig".into(), tunnel: "WG up", chat: "c".into(), ..Default::default() }));
        s
    }

    fn ask(s: &mut Screen, q: Question) -> Receiver<Result<String, Gone>> {
        let (tx, rx) = mpsc::channel();
        s.take(Msg::Ask(q, tx));
        rx
    }

    fn typed(s: &mut Screen, t: &str) {
        for c in t.chars() {
            s.key(KeyEvent::new(KeyCode::Char(c), Mod::NONE));
        }
        s.key(KeyEvent::new(KeyCode::Enter, Mod::NONE));
    }

    #[test]
    fn a_message_its_reply_and_the_band() {
        let mut s = screen();
        let rx = ask(&mut s, Question::new(Kind::Chat, ""));
        assert!(seen(&mut s).iter().any(|r| r.contains("Message nr")));
        typed(&mut s, "hello there");
        assert_eq!(rx.recv().unwrap().unwrap(), "hello there");
        s.take(Msg::Token("Hi **y".into()));
        let now = seen(&mut s);
        assert!(now.iter().any(|r| r.contains("writing")) && now.iter().any(|r| r == "  │ hello there"), "{now:#?}");
        s.take(Msg::ReplyEnd("Hi **you**\n\n- a".into()));
        s.take(Msg::Stats(Stats { used: 2048, window: 8192, speed: 31.4 }));
        s.take(Msg::Say("  · read a.txt\nerror: no".into()));
        ask(&mut s, Question::new(Kind::Chat, ""));
        let now = seen(&mut s);
        assert_eq!(now[0], "  ◆ nr  │  tiny @ rig  │  ctx 2k/8.2k 25%  │  31 tok/s  │  W");
        for want in ["  │ Hi you", "  │ • a", "    ⏺ read a.txt", "  error: no"] {
            assert!(now.iter().any(|r| r == want), "{want:?} not in {now:#?}");
        }
        assert_eq!(now.len(), 20);
    }

    #[test]
    fn questions() {
        let mut s = screen();
        let rx = ask(&mut s, Question::new(Kind::Approve, "run: ls"));
        assert!(seen(&mut s).iter().any(|r| r == "  allow run: ls? [y/n/a=always]"));
        s.key(KeyEvent::new(KeyCode::Esc, Mod::NONE));
        assert_eq!(rx.recv().unwrap(), Ok(String::new()), "esc is a no");
        let rx = ask(&mut s, Question::new(Kind::Secret, "Tunnel password"));
        s.paste("hunter22");
        let now = seen(&mut s);
        assert!(now.iter().any(|r| r.contains("••••••••")) && !now.iter().any(|r| r.contains("hunter")));
        s.key(KeyEvent::new(KeyCode::Enter, Mod::NONE));
        assert_eq!(rx.recv().unwrap().unwrap(), "hunter22");
        assert!(!seen(&mut s).iter().any(|r| r.contains("hunter")));
        let rx = ask(&mut s, Question { options: vec!["a".into(), "b".into()], ..Question::new(Kind::Choose, "Model") });
        assert!(seen(&mut s).iter().any(|r| r == "  2) b"));
        s.key(KeyEvent::new(KeyCode::Char('c'), Mod::CONTROL));
        assert_eq!(rx.recv().unwrap(), Err(Gone::Stopped));
    }

    #[test]
    fn a_question_does_not_take_a_message_being_typed() {
        let mut s = screen();
        for c in "all read".chars() {
            s.key(KeyEvent::new(KeyCode::Char(c), Mod::NONE));
        }
        let rx = ask(&mut s, Question::new(Kind::Approve, "run: rm x"));
        typed(&mut s, "y");
        assert!(rx.try_recv().is_err() && s.input.text.is_empty(), "the y was the message's");
        s.held = s.held.map(|t| t - PAUSE);
        typed(&mut s, "n");
        assert_eq!(rx.recv().unwrap().unwrap(), "n");
        let _rx = ask(&mut s, Question::new(Kind::Chat, ""));
        assert_eq!(s.input.string(), "all ready");
        // Nothing typed before: the answer is taken at once.
        s.input.set("");
        let rx = ask(&mut s, Question::new(Kind::Approve, "run: ls"));
        typed(&mut s, "y");
        assert_eq!(rx.recv().unwrap().unwrap(), "y");
    }

    #[test]
    fn scrolling_resizing_and_long_input() {
        let mut s = screen();
        let _rx = ask(&mut s, Question::new(Kind::Chat, ""));
        s.take(Msg::Say((0..100).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")));
        assert!(seen(&mut s).iter().any(|r| r == "  line 99"));
        s.scroll(-30);
        let was = seen(&mut s);
        s.take(Msg::Say("more".into()));
        assert_eq!(seen(&mut s), was, "it stays where the user is reading");
        s.key(KeyEvent::new(KeyCode::PageDown, Mod::NONE));
        s.scroll(99);
        s.take(Msg::Say("and more".into()));
        assert!(seen(&mut s).iter().any(|r| r == "  and more"));
        s.paste(&"word ".repeat(100));
        for (w, h) in [(200, 50), (20, 8), (1, 1), (61, 17)] {
            s.resize(w, h);
            let (rows, (y, x)) = s.frame();
            assert!(rows.len() == s.h && y < s.h && x < s.w, "{w}x{h}: {} rows, cursor {y},{x}", rows.len());
        }
        // Alt+Enter is a new line; Ctrl-C empties the box, then leaves.
        s.input.set("a");
        s.key(KeyEvent::new(KeyCode::Enter, Mod::ALT));
        assert_eq!(s.input.string(), "a\n");
        s.key(KeyEvent::new(KeyCode::Char('c'), Mod::CONTROL));
        assert!(s.input.text.is_empty() && s.ask.is_some());
        s.key(KeyEvent::new(KeyCode::Char('c'), Mod::CONTROL));
        assert_eq!(_rx.recv().unwrap(), Err(Gone::Ended));
    }
}
