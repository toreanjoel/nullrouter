//! The plain interface: a line at a time. It asks setup's questions, and is
//! all of nr with -plain, in a pipe, or on a simple terminal. The line being
//! typed and the history are the full interface's too.

use crate::{
    stop,
    text::{cell, fg, paint, row, wrap, Style, DIM, USER},
    ui::{Gone, Kind, Question, Ui},
};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers as Mod},
    terminal,
};
use std::{
    env,
    io::{self, BufRead, IsTerminal, Write},
    path::PathBuf,
    sync::{atomic::Ordering::SeqCst, Mutex},
    time::Duration,
};

/// Text being typed, and where the cursor is in it.
#[derive(Default)]
pub struct Field {
    pub text: Vec<char>,
    pub at: usize,
}

impl Field {
    pub fn set(&mut self, s: &str) {
        self.text = s.chars().collect();
        self.at = self.text.len();
    }

    pub fn string(&self) -> String {
        self.text.iter().collect()
    }

    pub fn insert(&mut self, s: &str) {
        let new: Vec<char> = s.replace("\r\n", "\n").replace('\r', "\n").chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
        let n = new.len();
        self.text.splice(self.at..self.at, new);
        self.at += n;
    }

    /// The start of the word before the cursor, or the end of the one after.
    fn word(&self, back: bool) -> usize {
        let is = |i: usize| self.text[i].is_alphanumeric();
        let mut i = self.at;
        if back {
            while i > 0 && !is(i - 1) {
                i -= 1;
            }
            while i > 0 && is(i - 1) {
                i -= 1;
            }
        } else {
            while i < self.text.len() && !is(i) {
                i += 1;
            }
            while i < self.text.len() && is(i) {
                i += 1;
            }
        }
        i
    }

    fn cut(&mut self, to: usize) {
        self.text.drain(self.at.min(to)..self.at.max(to));
        self.at = self.at.min(to);
    }

    /// The start and end of the cursor's line.
    fn line(&self) -> (usize, usize) {
        let start = self.text[..self.at].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
        let end = self.text[self.at..].iter().position(|c| *c == '\n').map_or(self.text.len(), |i| self.at + i);
        (start, end)
    }

    /// Types, moves or deletes; false when the key means none of that.
    pub fn key(&mut self, k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let alt = k.modifiers.contains(Mod::ALT);
        let (start, end) = self.line();
        match k.code {
            // Ctrl and Alt together are AltGr, which types.
            KeyCode::Char(c) if ctrl == alt => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Char('a') if ctrl => self.at = start,
            KeyCode::Char('e') if ctrl => self.at = end,
            KeyCode::Char('b') if ctrl => self.at = self.at.saturating_sub(1),
            KeyCode::Char('f') if ctrl => self.at = (self.at + 1).min(self.text.len()),
            KeyCode::Char('u') if ctrl => self.cut(start),
            KeyCode::Char('k') if ctrl => self.cut(end),
            KeyCode::Char('w') if ctrl => self.cut(self.word(true)),
            KeyCode::Char('h') if ctrl => self.cut(self.at.saturating_sub(1)),
            KeyCode::Char('d') if ctrl => self.cut((self.at + 1).min(self.text.len())),
            KeyCode::Char('b') if alt => self.at = self.word(true),
            KeyCode::Char('f') if alt => self.at = self.word(false),
            KeyCode::Char('d') if alt => self.cut(self.word(false)),
            KeyCode::Backspace if alt || ctrl => self.cut(self.word(true)),
            KeyCode::Backspace => self.cut(self.at.saturating_sub(1)),
            KeyCode::Delete => self.cut((self.at + 1).min(self.text.len())),
            KeyCode::Left if alt || ctrl => self.at = self.word(true),
            KeyCode::Right if alt || ctrl => self.at = self.word(false),
            KeyCode::Left => self.at = self.at.saturating_sub(1),
            KeyCode::Right => self.at = (self.at + 1).min(self.text.len()),
            KeyCode::Home => self.at = start,
            KeyCode::End => self.at = end,
            _ => return false,
        }
        true
    }

    /// The text broken at w cells, as ranges of it, and the cursor's row and
    /// cell.
    pub fn rows(&self, w: usize) -> (Vec<(usize, usize)>, (usize, usize)) {
        let (mut rows, mut from, mut len, mut cur) = (vec![], 0, 0, (0, 0));
        for (i, c) in self.text.iter().enumerate() {
            let n = if *c == '\t' { 1 } else { cell(*c) };
            if *c != '\n' && len + n > w {
                rows.push((from, i));
                (from, len) = (i, 0);
            }
            if i == self.at {
                cur = (rows.len(), len);
            }
            if *c == '\n' {
                rows.push((from, i));
                (from, len) = (i + 1, 0);
            } else {
                len += n;
            }
        }
        if self.at == self.text.len() {
            if len >= w {
                rows.push((from, self.at));
                (from, len) = (self.at, 0);
            }
            cur = (rows.len(), len);
        }
        rows.push((from, self.text.len()));
        (rows, cur)
    }
}

/// Earlier messages, for the arrow keys.
#[derive(Default)]
pub struct History {
    items: Vec<String>,
    at: usize,
    draft: String,
    path: PathBuf,
}

impl History {
    pub fn load(path: PathBuf) -> History {
        let items: Vec<String> = String::from_utf8_lossy(&crate::safe::read(&path).unwrap_or_default()).lines().filter(|l| !l.trim().is_empty()).map(String::from).collect();
        History { at: items.len(), items, draft: String::new(), path }
    }

    pub fn push(&mut self, s: &str) {
        if self.items.last().map(String::as_str) != Some(s) {
            self.items.push(s.into());
        }
        self.at = self.items.len();
        self.draft.clear();
    }

    /// Steps to an earlier message or a later one, keeping what was typed.
    pub fn browse(&mut self, f: &mut Field, up: bool) {
        if self.at == self.items.len() {
            self.draft = f.string();
        }
        match up {
            true if self.at > 0 => self.at -= 1,
            false if self.at < self.items.len() => self.at += 1,
            _ => return,
        }
        f.set(self.items.get(self.at).unwrap_or(&self.draft));
    }

    /// Keeps the last 500 messages of one line.
    pub fn save(&self) {
        let keep: Vec<&str> = self.items.iter().map(String::as_str).filter(|l| !l.contains('\n')).collect();
        if !keep.is_empty() {
            let text = keep[keep.len().saturating_sub(500)..].join("\n") + "\n";
            let _ = crate::safe::write(&self.path, text.as_bytes());
        }
    }
}

/// Whether nr has a terminal at both ends that can do more than print.
pub fn terminal() -> bool {
    #[cfg(windows)]
    if !crossterm::ansi_support::supports_ansi() {
        return false;
    }
    io::stdin().is_terminal() && io::stdout().is_terminal() && env::var("TERM").as_deref() != Ok("dumb")
}

pub struct Plain {
    keys: bool, // the terminal can give single keys
    hist: Mutex<History>,
    line: Mutex<bool>, // a reply has begun a line
}

impl Plain {
    pub fn new(hist: History) -> Plain {
        Plain { keys: terminal(), hist: Mutex::new(hist), line: Mutex::new(false) }
    }

    /// The history is locked until the drive's password is given.
    pub fn load_history(&self, h: History) {
        *self.hist.lock().unwrap() = h;
    }

    pub fn save_history(&self) {
        self.hist.lock().unwrap().save();
    }

    /// Reads a line with editing and history.
    fn edit(&self, prompt: &str, q: &Question) -> io::Result<Result<String, Gone>> {
        let mut f = Field::default();
        let mut hist = self.hist.lock().unwrap();
        let mut out = io::stdout();
        let wide = prompt.chars().map(cell).sum::<usize>();
        loop {
            // One row: what does not fit is scrolled past.
            let w = (terminal::size()?.0 as usize).saturating_sub(wide + 1).max(10);
            let shown: Vec<char> = if q.kind == Kind::Secret { vec![] } else { f.text.clone() };
            let at = f.at.min(shown.len());
            let mut from = 0;
            while shown[from..at].iter().map(|c| cell(*c)).sum::<usize>() >= w {
                from += 1;
            }
            let (mut row, mut len) = (String::new(), 0);
            for c in &shown[from..] {
                len += cell(*c);
                if len > w {
                    break;
                }
                row.push(if *c == '\n' || *c == '\t' { ' ' } else { *c });
            }
            let cur = wide + shown[from..at].iter().map(|c| cell(*c)).sum::<usize>();
            write!(out, "\r{prompt}{row}\x1b[K\r\x1b[{cur}C")?;
            out.flush()?;
            while !event::poll(Duration::from_millis(100))? {
                if stop::leaving() {
                    return Ok(Err(Gone::Ended));
                }
            }
            let Event::Key(k) = event::read()? else { continue };
            if k.kind == KeyEventKind::Release {
                continue;
            }
            match k.code {
                KeyCode::Enter => return Ok(Ok(f.string())),
                KeyCode::Char('c') if k.modifiers == Mod::CONTROL && (f.text.is_empty() || !q.is_message()) => {
                    return Ok(Err(if stop::busy() { Gone::Stopped } else { Gone::Ended }));
                }
                KeyCode::Char('c') if k.modifiers == Mod::CONTROL => f.set(""),
                KeyCode::Char('d') if k.modifiers == Mod::CONTROL && f.text.is_empty() => return Ok(Err(Gone::Ended)),
                KeyCode::Up | KeyCode::Down if q.kind == Kind::Chat => hist.browse(&mut f, k.code == KeyCode::Up),
                _ => {
                    f.key(&k);
                }
            }
        }
    }

    /// Prints text after indent, cut at words to fit when there is a terminal.
    fn styled(&self, indent: &str, text: &str, st: Style) {
        if !self.keys {
            return safe(text).split('\n').for_each(|l| println!("{indent}{l}"));
        }
        let w = terminal::size().map_or(80, |s| s.0 as usize);
        for r in wrap(&row(st, text), w.saturating_sub(indent.len()).min(100)) {
            println!("{indent}{}", paint(&r, None, usize::MAX));
        }
    }

    fn read(&self, prompt: &str) -> Result<String, Gone> {
        print!("{prompt}");
        let _ = io::stdout().flush();
        let mut b = Vec::new();
        stop::AT_STDIN.store(true, SeqCst);
        let r = io::stdin().lock().read_until(b'\n', &mut b);
        stop::AT_STDIN.store(false, SeqCst);
        match r {
            Ok(n) if n > 0 => Ok(String::from_utf8_lossy(&b).trim_end_matches(['\r', '\n']).to_string()),
            _ => Err(Gone::Ended),
        }
    }
}

/// Text without what could steer the terminal.
fn safe(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

impl Ui for Plain {
    fn ask(&self, q: Question) -> Result<String, Gone> {
        for (i, o) in q.options.iter().enumerate() {
            println!("  {}) {}", i + 1, safe(o));
        }
        let line = safe(&q.line());
        // Only the last line of a long question is drawn again at each key.
        let (above, prompt) = line.rsplit_once('\n').map_or(("", line.as_str()), |(a, p)| (a, p));
        if !above.is_empty() {
            println!("{above}");
        }
        if !self.keys {
            return self.read(prompt);
        }
        if terminal::enable_raw_mode().is_err() {
            return self.read(prompt);
        }
        let r = self.edit(prompt, &q);
        let _ = terminal::disable_raw_mode();
        println!();
        let r = r.unwrap_or(Err(Gone::Ended));
        if let (true, Ok(s)) = (q.kind == Kind::Chat, &r) {
            if !s.trim().is_empty() {
                self.hist.lock().unwrap().push(s);
            }
        }
        r
    }

    fn say(&self, text: &str) {
        println!("{}", safe(text));
    }

    fn title(&self, text: &str) {
        self.styled("", text, fg(USER).bold());
    }

    fn hint(&self, text: &str) {
        self.styled("  ", text, fg(DIM));
    }

    fn token(&self, text: &str) {
        *self.line.lock().unwrap() = true;
        print!("{}", safe(text));
        let _ = io::stdout().flush();
    }

    fn reply_end(&self, _: &str) {
        if std::mem::take(&mut *self.line.lock().unwrap()) {
            println!();
        }
    }

    fn replace(&self, text: &str) {
        println!("── short ({} words) ──\n{}", text.split_whitespace().count(), safe(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;
    use std::fs;

    fn press(f: &mut Field, m: Mod, c: KeyCode) {
        f.key(&KeyEvent::new(c, m));
    }

    #[test]
    fn typing() {
        let mut f = Field::default();
        f.insert("one two\r\nthree\x1b\x07");
        assert_eq!(f.string(), "one two\nthree");
        press(&mut f, Mod::CONTROL, KeyCode::Char('w'));
        press(&mut f, Mod::NONE, KeyCode::Char('é'));
        press(&mut f, Mod::NONE, KeyCode::Home);
        press(&mut f, Mod::CONTROL | Mod::ALT, KeyCode::Char('@'));
        assert_eq!(f.string(), "one two\n@é");
        press(&mut f, Mod::ALT, KeyCode::Left);
        press(&mut f, Mod::CONTROL, KeyCode::Char('k'));
        assert_eq!(f.string(), "one \n@é");
        press(&mut f, Mod::NONE, KeyCode::Delete);
        press(&mut f, Mod::NONE, KeyCode::Backspace);
        assert_eq!(f.string(), "one@é");
    }

    #[test]
    fn rows_and_cursor() {
        let mut f = Field::default();
        f.insert("abcdef\ng");
        assert_eq!(f.rows(4), (vec![(0, 4), (4, 6), (7, 8)], (2, 1)));
        f.at = 4;
        assert_eq!(f.rows(4).1, (1, 0));
        f.at = 6;
        assert_eq!(f.rows(4).1, (1, 2));
        f.set("abcd");
        assert_eq!(f.rows(4), (vec![(0, 4), (4, 4)], (1, 0)), "the cursor needs a cell");
    }

    #[test]
    fn history_keeps_the_draft_and_one_line_messages() {
        let p = util::temp("history").join("history");
        let mut h = History::load(p.clone());
        for s in ["one", "two", "two", "a\nb"] {
            h.push(s);
        }
        let mut f = Field::default();
        f.set("draft");
        h.browse(&mut f, true);
        h.browse(&mut f, true);
        assert_eq!(f.string(), "two");
        for _ in 0..3 {
            h.browse(&mut f, false);
        }
        assert_eq!(f.string(), "draft");
        h.save();
        assert_eq!(fs::read_to_string(p).unwrap(), "one\ntwo\n");
    }
}
