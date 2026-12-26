//! The pictures sent with a message: attached on the page, or named by path
//! in the text. What a file is comes from its bytes, never its name.

use crate::util;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const MAX_BYTES: usize = 8 << 20;
pub const MAX_COUNT: usize = 6;

/// One picture. Its bytes are saved apart from the chat, as a file named by
/// id, so they are not in its JSON.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Image {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub w: u32, // 0: could not be read
    pub h: u32,
    pub data: Option<Arc<Vec<u8>>>, // None: the saved file is gone
}

impl Image {
    pub fn new(name: &str, data: Vec<u8>) -> Result<Image, String> {
        let name = Path::new(name.trim()).file_name().map_or("image".into(), |n| util::clip(&n.to_string_lossy(), 80));
        if data.len() > MAX_BYTES {
            return Err(too_big(&name, data.len() as u64));
        }
        let kind = sniff(&data).ok_or_else(|| format!("{name} is not a PNG, JPEG, GIF or WebP image"))?;
        let (w, h) = size(kind, &data).unwrap_or((0, 0));
        Ok(Image { id: util::hex(&Sha256::digest(&data)[..16]), name, kind: kind.into(), w, h, data: Some(Arc::new(data)) })
    }

    pub fn from_json(v: &Value) -> Image {
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let n = |k: &str| v[k].as_u64().unwrap_or(0) as u32;
        Image { id: s("id"), name: s("name"), kind: s("type"), w: n("w"), h: n("h"), data: None }
    }

    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "name": self.name, "type": self.kind, "w": self.w, "h": self.h})
    }

    /// The name and, when known, the size.
    pub fn label(&self) -> String {
        if self.w > 0 && self.h > 0 {
            format!("{} · {}×{}", self.name, self.w, self.h)
        } else {
            self.name.clone()
        }
    }

    /// Stands in for the image where only text goes.
    pub fn note(&self) -> String {
        format!("[image: {}]", self.label())
    }

    pub fn url(&self) -> Option<String> {
        self.data.as_ref().map(|d| format!("data:{};base64,{}", self.kind, STANDARD.encode(&**d)))
    }

    /// About what it takes of a model's context.
    pub fn tokens(&self) -> u64 {
        if self.w == 0 || self.h == 0 {
            return 1000;
        }
        (self.w as u64 * self.h as u64 / 750 + 1).min(1600)
    }
}

fn too_big(name: &str, n: u64) -> String {
    format!("{name} is {:.1} MB; the limit is {} MB", n as f64 / (1 << 20) as f64, MAX_BYTES >> 20)
}

fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

/// Width and height, from the header alone.
fn size(kind: &str, b: &[u8]) -> Option<(u32, u32)> {
    let n = |i: usize| b.get(i).map(|b| *b as u32);
    let be = |i: usize| Some((n(i)? << 8) | n(i + 1)?);
    let le = |i: usize| Some(n(i)? | (n(i + 1)? << 8));
    match kind {
        "image/png" => Some(((be(16)? << 16) | be(18)?, (be(20)? << 16) | be(22)?)),
        "image/gif" => Some((le(6)?, le(8)?)),
        "image/jpeg" => {
            let mut i = 2;
            loop {
                while n(i)? == 0xff {
                    i += 1; // padding, too
                }
                // The frame headers, but not the tables numbered among them.
                match n(i)? {
                    0xc0..=0xcf if !matches!(n(i)?, 0xc4 | 0xc8 | 0xcc) => return Some((be(i + 6)?, be(i + 4)?)),
                    0xd9 | 0xda => return None,
                    _ => i += 1 + be(i + 1)?.max(2) as usize,
                }
            }
        }
        "image/webp" => match b.get(12..16)? {
            b"VP8 " => Some((le(26)? & 0x3fff, le(28)? & 0x3fff)),
            b"VP8L" => Some((1 + (n(21)? | ((n(22)? & 0x3f) << 8)), 1 + ((n(22)? >> 6) | (n(23)? << 2) | ((n(24)? & 0x0f) << 10)))),
            b"VP8X" => Some((1 + (le(24)? | (n(26)? << 16)), 1 + (le(27)? | (n(29)? << 16)))),
            _ => None,
        },
        _ => None,
    }
}

/// The images whose paths are in text, as typed or as a drop on the terminal
/// types them (quoted, escaped, file://). Relative paths are from root. Only
/// an existing file named like an image counts. The second list says which of
/// those could not be used.
pub fn named(text: &str, root: &Path) -> (Vec<Image>, Vec<String>) {
    let (mut out, mut errs, mut seen) = (vec![], vec![], vec![]);
    for w in words(text) {
        let Some(path) = find(&w, root) else { continue };
        if seen.contains(&path) {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let len = fs::metadata(&path).map_or(0, |m| m.len());
        seen.push(path.clone());
        if out.len() == MAX_COUNT {
            errs.push(format!("{name}: at most {MAX_COUNT} images a message"));
        } else if len > MAX_BYTES as u64 {
            errs.push(too_big(&name, len)); // before reading it
        } else {
            match fs::read(&path).map_err(|e| format!("{name}: {e}")).and_then(|b| Image::new(&name, b)) {
                Ok(i) => out.push(i),
                Err(e) => errs.push(e),
            }
        }
    }
    (out, errs)
}

fn find(w: &str, root: &Path) -> Option<PathBuf> {
    let around: &[char] = &['`', '(', ')', '[', ']', '<', '>', ',', ';', ':', '!', '?', '.'];
    let after: &[char] = &[',', ';', ':', '!', '?', '.', ')'];
    for p in [w, w.trim_matches(around), w.trim_end_matches(after)] {
        let p = match p.strip_prefix("file://") {
            Some(u) => {
                let u = unescape(&u[u.find('/').unwrap_or(0)..]);
                if cfg!(windows) { u.trim_start_matches('/').to_string() } else { u }
            }
            None => p.to_string(),
        };
        let ext = Path::new(&p).extension().map(|e| e.to_string_lossy().to_lowercase());
        if !matches!(ext.as_deref(), Some("png" | "jpg" | "jpeg" | "gif" | "webp")) {
            continue;
        }
        let p = util::clean(&root.join(util::expand(&p)));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// %20 and the like.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match (b[i], s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(c)) => {
                out.push(c);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Splits text as a shell would, but a quote only opens at the start of a
/// word, so the one in "what's" does not. Only plain spaces split: macOS puts
/// a narrow no-break space in its screenshots' names.
fn words(text: &str) -> Vec<String> {
    let space: &[char] = &[' ', '\t', '\r', '\n'];
    let (mut out, mut rest) = (vec![], text.trim_start_matches(space));
    while let Some(q) = rest.chars().next() {
        if matches!(q, '\'' | '"') {
            if let Some(i) = rest[1..].find(q) {
                out.push(rest[1..1 + i].to_string());
                rest = rest[i + 2..].trim_start_matches(space);
                continue;
            }
        }
        let (mut w, mut end, mut esc) = (String::new(), rest.len(), false);
        for (i, c) in rest.char_indices() {
            if !esc && space.contains(&c) {
                end = i;
                break;
            }
            esc = !esc && c == '\\' && !cfg!(windows);
            if !esc {
                w.push(c);
            }
        }
        out.push(w);
        rest = rest[end..].trim_start_matches(space);
    }
    out
}

#[cfg(test)]
pub const GIF: &str = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_come_from_the_bytes() {
        let gif = STANDARD.decode(GIF).unwrap();
        assert_eq!(Image::new("/x/dot.gif", gif.clone()).unwrap().label(), "dot.gif · 1×1");
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x02\x80\0\0\x01\xe0";
        assert_eq!(size("image/png", png), Some((640, 480)));
        let jpg = b"\xff\xd8\xff\xe0\0\x04ab\xff\xc4\0\x03x\xff\xc0\0\x11\x08\x01\xe0\x02\x80";
        assert_eq!(size("image/jpeg", jpg), Some((640, 480)));
        for n in 0..jpg.len() {
            size("image/jpeg", &jpg[..n]); // cut short: no panic
        }
        assert!(Image::new("x.png", b"<html>".to_vec()).is_err());
    }

    #[test]
    fn paths_in_a_message() {
        let d = util::temp("images");
        let gif = STANDARD.decode(GIF).unwrap();
        for n in ["a.gif", "my shot.gif", "it's.gif"] {
            fs::write(d.join(n), &gif).unwrap();
        }
        let names = |t: &str| named(t, &d).0.into_iter().map(|i| i.name).collect::<Vec<_>>();
        assert_eq!(names("what's in a.gif, and (a.gif)?"), ["a.gif"]);
        assert_eq!(names("'my shot.gif' \"it's.gif\""), ["my shot.gif", "it's.gif"]);
        #[cfg(unix)]
        assert_eq!(names(r"look: my\ shot.gif"), ["my shot.gif"]);
        #[cfg(unix)]
        assert_eq!(names(&format!("file://{}/my%20shot.gif", d.display())), ["my shot.gif"]);
        assert!(names("nothing.gif here é ✓").is_empty());
        fs::write(d.join("fake.png"), "text").unwrap();
        assert_eq!(named("fake.png", &d).1.len(), 1);
    }
}
