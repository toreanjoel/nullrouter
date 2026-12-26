//! Styled text for the terminal: colours, wrapping, and rows of cells.

use std::{env, sync::OnceLock};
use unicode_width::UnicodeWidthChar;

// nullrouter's dark palette.
pub const PAGE: u32 = 0x262a3a;
pub const SURFACE: u32 = 0x323650; // the status band
pub const DECK: u32 = 0x2d3044; // the message box
pub const DECK_ASK: u32 = 0x383c54; // the same, while a question waits
pub const FG: u32 = 0xe8ebf3;
pub const DIM: u32 = 0xb4bbd2;
pub const USER: u32 = 0x9fc0f2;
pub const LOCAL: u32 = 0x86d69a;
pub const TOOL: u32 = 0xbdb4f5;
pub const WARN: u32 = 0xffd479;
pub const ERR: u32 = 0xf4999f;
pub const OK: u32 = 0x6fd49c;
pub const LINK: u32 = 0x8fd0e8;
pub const RAIL_USER: u32 = 0x7187ac;
pub const RAIL_REPLY: u32 = 0x619575;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style {
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub under: bool,
    pub strike: bool,
}

pub const fn fg(c: u32) -> Style {
    Style { fg: Some(c), bg: None, bold: false, italic: false, under: false, strike: false }
}

impl Style {
    pub const fn bold(self) -> Style {
        Style { bold: true, ..self }
    }
}

/// Pieces of one line, each with its style.
pub type Row = Vec<(Style, String)>;

pub fn row(st: Style, s: impl Into<String>) -> Row {
    vec![(st, s.into())]
}

pub fn width(r: &Row) -> usize {
    r.iter().flat_map(|(_, s)| s.chars()).map(cell).sum()
}

pub fn cell(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// Breaks text at w cells, at a space where there is one, and at its own
/// line ends. Control characters are left out: a file or a model must not
/// steer the terminal.
pub fn wrap(r: &Row, w: usize) -> Vec<Row> {
    let w = w.max(2);
    let mut out = vec![];
    let mut line: Vec<(Style, char)> = vec![];
    let (mut len, mut space, mut word) = (0, None, false); // space: after the last one that follows a word
    let mut push = |l: &[(Style, char)]| {
        let mut r: Row = vec![];
        for (st, c) in l {
            match r.last_mut() {
                Some((s, t)) if s == st => t.push(*c),
                _ => r.push((*st, c.to_string())),
            }
        }
        out.push(r);
    };
    for (st, c) in r.iter().flat_map(|(st, s)| s.chars().map(move |c| (*st, c))) {
        if c == '\n' {
            push(&line);
            line.clear();
            (len, space, word) = (0, None, false);
            continue;
        }
        let n = if c == '\t' { 4 } else { 1 };
        let c = if c == '\t' { ' ' } else { c };
        if c.is_control() {
            continue;
        }
        for _ in 0..n {
            if len + cell(c) > w {
                if c == ' ' {
                    push(&line);
                    line.clear();
                    (len, space, word) = (0, None, false);
                    continue;
                }
                let cut = space.unwrap_or(line.len());
                let rest = line.split_off(cut);
                while space.is_some() && line.last().is_some_and(|l| l.1 == ' ') {
                    line.pop();
                }
                push(&line);
                line = rest;
                len = line.iter().map(|l| cell(l.1)).sum();
                (space, word) = (None, !line.is_empty());
            }
            line.push((st, c));
            len += cell(c);
            if c != ' ' {
                word = true;
            } else if word {
                space = Some(line.len());
            }
        }
    }
    push(&line);
    out
}

/// Puts first before the first row and rest before the others.
pub fn prefix(rows: Vec<Row>, first: (Style, &str), rest: (Style, &str)) -> Vec<Row> {
    let put = |(i, mut r): (usize, Row)| {
        let (st, s) = if i == 0 { first } else { rest };
        r.insert(0, (st, s.into()));
        r
    };
    rows.into_iter().enumerate().map(put).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Depth {
    None,
    C256,
    Full,
}

fn depth() -> Depth {
    static D: OnceLock<Depth> = OnceLock::new();
    *D.get_or_init(|| {
        let v = |k: &str| env::var(k).unwrap_or_default();
        if !v("NO_COLOR").is_empty() {
            Depth::None
        } else if cfg!(windows) || matches!(v("COLORTERM").as_str(), "truecolor" | "24bit") {
            Depth::Full
        } else {
            Depth::C256
        }
    })
}

/// The nearest of the 256 colours: the cube's or a grey.
fn to_256(c: u32) -> u32 {
    let rgb = [(c >> 16) & 255, (c >> 8) & 255, c & 255];
    let level = |i: u32| if i == 0 { 0 } else { 55 + 40 * i };
    let near = |v: u32| (0..6).min_by_key(|i| level(*i).abs_diff(v)).unwrap_or(0);
    let far = |a: [u32; 3]| a.iter().zip(rgb).map(|(a, b)| a.abs_diff(b).pow(2)).sum::<u32>();
    let q = rgb.map(near);
    let g = ((rgb.iter().sum::<u32>() / 3).saturating_sub(3) / 10).min(23);
    if far([8 + 10 * g; 3]) < far(q.map(level)) {
        232 + g
    } else {
        16 + 36 * q[0] + 6 * q[1] + q[2]
    }
}

/// r as the terminal takes it, on bg when given, filled up to w cells then
/// and cut there in any case.
pub fn paint(r: &Row, bg: Option<u32>, w: usize) -> String {
    let mut out = String::new();
    let mut left = w;
    let mut put = |st: &Style, s: &str| {
        out += "\x1b[0";
        for (on, code) in [(st.bold, ";1"), (st.italic, ";3"), (st.under, ";4"), (st.strike, ";9")] {
            if on {
                out += code;
            }
        }
        for (c, code) in [(st.fg, 38), (st.bg.or(bg), 48)] {
            match (c, depth()) {
                (None, _) | (_, Depth::None) => {}
                (Some(c), Depth::Full) => out += &format!(";{code};2;{};{};{}", (c >> 16) & 255, (c >> 8) & 255, c & 255),
                (Some(c), Depth::C256) => out += &format!(";{code};5;{}", to_256(c)),
            }
        }
        out.push('m');
        out += s;
    };
    for (st, s) in r {
        let mut end = s.len();
        for (i, c) in s.char_indices() {
            if cell(c) > left {
                end = i;
                break;
            }
            left -= cell(c);
        }
        put(st, &s[..end]);
        if end < s.len() {
            break;
        }
    }
    if bg.is_some() {
        put(&Style::default(), &" ".repeat(left));
    }
    out + "\x1b[0m"
}

#[cfg(test)]
pub fn plain(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|r| r.iter().map(|(_, s)| s.as_str()).collect()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_at_words() {
        let w = |s: &str, n| plain(&wrap(&row(Style::default(), s), n));
        assert_eq!(w("one two three", 8), ["one two", "three"]);
        assert_eq!(w("one two three", 7), ["one two", "three"]);
        assert_eq!(w("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(w("    indented", 8), ["    inde", "nted"]);
        assert_eq!(w("a\n\nb\tc", 9), ["a", "", "b    c"]);
        assert_eq!(w("日本語", 4), ["日本", "語"]);
        assert_eq!(w("a\x1b[2Jb\rc\x07", 20), ["a[2Jbc"], "no control characters");
        assert_eq!(w("", 5), [""]);
        // A style runs on into the next line.
        let r = wrap(&vec![(fg(1), "ab ".into()), (fg(2), "cd ef".into())], 5);
        assert_eq!(r, [vec![(fg(1), "ab ".to_string()), (fg(2), "cd".into())], vec![(fg(2), "ef".into())]]);
    }

    #[test]
    fn colours_and_width() {
        assert_eq!((to_256(0xffffff), to_256(0), to_256(0x808080), to_256(0xff0000)), (231, 16, 244, 196));
        let s = paint(&row(fg(FG), "日本語"), Some(1), 5);
        assert!(s.contains("日本") && !s.contains("語") && s.ends_with(" \x1b[0m"));
    }
}
