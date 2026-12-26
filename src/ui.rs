//! What the chat needs of a front end. There are three: plain lines, the
//! full terminal interface (tui) and the page (web).

use crate::{images::Image, llm::Message};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Chat,    // the next message
    More,    // another line of one between two """
    Approve, // a write, edit or command: y, n or a
    Choose,  // a number from options
    YesNo,
    Secret, // not shown while typed
    Text,
}

#[derive(Clone, Debug)]
pub struct Question {
    pub kind: Kind,
    pub prompt: String,
    pub default: String,
    pub options: Vec<String>,
}

impl Question {
    pub fn new(kind: Kind, prompt: &str) -> Question {
        Question { kind, prompt: prompt.into(), default: String::new(), options: vec![] }
    }

    /// The question as a terminal shows it, before the answer.
    pub fn line(&self) -> String {
        let p = &self.prompt;
        match self.kind {
            Kind::Chat => "> ".into(),
            Kind::More => "… ".into(),
            Kind::Approve => format!("  allow {p}? [y/n/a=always] "),
            Kind::Choose => format!("{p} [1]: "),
            Kind::YesNo => format!("{p} (y/n) [{}]: ", self.default),
            _ if self.default.is_empty() => format!("{p}: "),
            _ => format!("{p} [{}]: ", self.default),
        }
    }

    pub fn is_message(&self) -> bool {
        matches!(self.kind, Kind::Chat | Kind::More)
    }
}

/// Why a question got no answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gone {
    Stopped, // this turn was
    Ended,   // nr is
}

/// What a status line shows, as of the last prompt.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub model: String,
    pub server: String,
    pub window: u64,
    pub folder: Option<PathBuf>,
    pub terse: bool,
    pub tunnel: &'static str,
    pub chat: String,
    pub title: String,
}

/// One worker call. speed is in tokens a second, 0 when not known.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub used: u64,
    pub window: u64,
    pub speed: f64,
}

pub trait Ui: Send + Sync {
    fn ask(&self, q: Question) -> Result<String, Gone>;
    /// Shows one or more whole lines.
    fn say(&self, text: &str);
    /// A heading over the lines that follow.
    fn title(&self, text: &str) {
        self.say(text);
    }
    /// Why something is asked, or what comes next.
    fn hint(&self, text: &str) {
        let lines: Vec<String> = text.lines().map(|l| format!("  {l}")).collect();
        self.say(&lines.join("\n"));
    }
    /// A piece of the reply being streamed.
    fn token(&self, text: &str);
    /// The reply is over; text is all of it.
    fn reply_end(&self, text: &str);
    /// Terse mode shortened the reply just shown.
    fn replace(&self, text: &str);
    fn stats(&self, _: Stats) {}
    fn status(&self, _: Status) {}
    /// The change the next question is about.
    fn change(&self, preview: &str) {
        if !preview.is_empty() {
            let lines: Vec<String> = preview.trim_end_matches('\n').split('\n').map(|l| format!("    {l}")).collect();
            self.say(&lines.join("\n"));
        }
    }
    /// Another chat was opened, or a new one (none) started.
    fn history(&self, _: &[Message]) {}
    /// The images that came with the message just read.
    fn attached(&self) -> Vec<Image> {
        vec![]
    }
}

type R<T> = Result<T, String>;

fn put(ui: &dyn Ui, q: Question) -> R<String> {
    ui.ask(q).map_err(|_| crate::stop::STOPPED_TEXT.into())
}

/// Asks for a line; an empty answer is def.
pub fn ask(ui: &dyn Ui, q: &str, def: &str) -> R<String> {
    let a = put(ui, Question { default: def.into(), ..Question::new(Kind::Text, q) })?;
    Ok(Some(a.trim()).filter(|a| !a.is_empty()).unwrap_or(def).to_string())
}

pub fn yes(ui: &dyn Ui, q: &str, def: bool) -> R<bool> {
    let d = if def { "y" } else { "n" };
    let a = put(ui, Question { default: d.into(), ..Question::new(Kind::YesNo, q) })?;
    Ok(Some(a.trim()).filter(|a| !a.is_empty()).unwrap_or(d).to_lowercase().starts_with('y'))
}

pub fn secret(ui: &dyn Ui, q: &str) -> R<String> {
    put(ui, Question::new(Kind::Secret, q))
}

/// Has one of options picked; its place in the list, or None when cancelled.
pub fn pick(ui: &dyn Ui, q: &str, options: &[String]) -> Option<usize> {
    loop {
        let a = ui.ask(Question { options: options.to_vec(), ..Question::new(Kind::Choose, q) }).ok()?;
        let a = a.trim();
        let n = if a.is_empty() { Some(1) } else { a.parse().ok() };
        if let Some(i) = n.and_then(|n: usize| n.checked_sub(1)).filter(|i| *i < options.len()).or_else(|| options.iter().position(|o| o == a)) {
            return Some(i);
        }
        ui.say("  pick a number from the list");
    }
}
