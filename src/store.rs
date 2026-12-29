//! What nr keeps next to itself: saved chats, in sessions, and the usage
//! log, nr.usage.jsonl. Inside the lock (safe) both are as the Go nr wrote
//! them.

use crate::{images::Image, llm::Message, safe, util, wg};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// Saved chats: a JSON file each, named by the folder they ran in and when
/// they started.
#[derive(Clone)]
pub struct Chats {
    pub dir: PathBuf,
    pub work: PathBuf, // chats in here are named by their path from it: a drive's differs per machine
}

/// A saved chat in a list.
pub struct Saved {
    pub id: String,
    pub title: String,
    pub when: String,
}

impl Chats {
    fn key(&self, folder: &Path) -> String {
        let name = match util::rel(&self.work, folder, cfg!(windows)) {
            Some(r) if r.as_os_str().is_empty() => "work:.".into(),
            Some(r) => format!("work:{}", util::slashed(&r)),
            None => folder.to_string_lossy().into_owned(),
        };
        util::hex(&Sha256::digest(name.as_bytes())[..6])
    }

    pub fn new_id(&self, folder: &Path) -> String {
        // random too: another device on this drive may start one this second
        format!("{}-{}-{}", self.key(folder), util::stamp(util::now()), util::hex(&wg::random::<3>()))
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    pub fn save(&self, id: &str, folder: &Path, model: &str, msgs: &[Message]) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        // Images go once each, as their own files: the chat is written again
        // after every message.
        for i in msgs.iter().flat_map(|m| &m.images) {
            let Some(data) = &i.data else { continue };
            let path = self.image(&i.id);
            if fs::metadata(&path).is_ok_and(|m| m.len() == safe::size(&path, data.len())) {
                continue;
            }
            fs::create_dir_all(self.dir.join("images"))?;
            safe::write(&path, data)?;
        }
        let v = json!({"workspace": folder.to_string_lossy(), "model": model, "started": util::rfc3339(util::now()),
            "messages": msgs.iter().map(Message::to_json).collect::<Value>()});
        safe::write(&self.file(id), v.to_string().as_bytes())
    }

    fn image(&self, id: &str) -> PathBuf {
        let safe = id.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
        self.dir.join("images").join(safe)
    }

    /// The saved chats' ids for folder, newest first.
    pub fn list(&self, folder: &Path) -> Vec<String> {
        let start = self.key(folder) + "-";
        let mut ids: Vec<String> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some(e.file_name().to_string_lossy().strip_suffix(".json")?.to_string()))
            .filter(|n| n.starts_with(&start))
            .collect();
        ids.sort_by(|a, b| b.cmp(a));
        ids
    }

    fn read(&self, id: &str) -> Result<Value, String> {
        if id.contains(['/', '\\', ':']) || id.starts_with('.') {
            return Err(format!("no saved chat {id}"));
        }
        let b = safe::read(&self.file(id)).map_err(|e| format!("{id}: {e}"))?;
        serde_json::from_slice(&b).map_err(|e| format!("{id}: {e}"))
    }

    pub fn load(&self, id: &str) -> Result<Vec<Message>, String> {
        let mut msgs = messages(&self.read(id)?);
        for i in msgs.iter_mut().flat_map(|m| &mut m.images) {
            // One that is gone stays without its bytes.
            if let Some(whole) = safe::read(&self.image(&i.id)).ok().and_then(|b| Image::new(&i.name, b).ok()) {
                *i = whole;
            }
        }
        Ok(msgs)
    }

    /// The newest saved chats for folder; unreadable ones are left out.
    pub fn chats(&self, folder: &Path, most: usize) -> Vec<Saved> {
        let read = |id: String| {
            let v = self.read(&id).ok()?;
            Some(Saved { id, title: title(&messages(&v)), when: v["started"].as_str().unwrap_or("").into() })
        };
        self.list(folder).into_iter().filter_map(read).take(most).collect()
    }
}

fn messages(v: &Value) -> Vec<Message> {
    v["messages"].as_array().into_iter().flatten().map(Message::from_json).collect()
}

/// A chat's first message on one line, clipped.
pub fn title(msgs: &[Message]) -> String {
    let Some(m) = msgs.iter().find(|m| m.role == "user") else { return String::new() };
    match (m.content.trim().is_empty(), m.images.first()) {
        (true, Some(i)) => i.name.clone(),
        _ => util::clip(&m.content, 80),
    }
}

/// The usage log: a line of JSON per model call.
pub struct Usage(PathBuf);

impl Usage {
    pub const FILE: &'static str = "nr.usage.jsonl";

    /// Makes sure the log can be written, creating it.
    pub fn open(path: PathBuf) -> io::Result<Usage> {
        let u = Usage(path);
        u.append(b"")?;
        Ok(u)
    }

    fn append(&self, b: &[u8]) -> io::Result<()> {
        util::private(fs::OpenOptions::new().append(true).create(true)).open(&self.0)?.write_all(b)
    }

    /// In one write, so two nrs can share the file. A failure must not stop
    /// the chat.
    pub fn log(&self, role: &str, server: &str, model: &str, tokens: (u64, u64), took: Duration, ok: bool) {
        let v = json!({"at": util::rfc3339(util::now()), "role": role, "server": server, "model": model,
            "tokens_in": tokens.0, "tokens_out": tokens.1, "ms": took.as_millis() as u64, "ok": ok});
        let _ = safe::line(&self.0, &v.to_string()).and_then(|l| self.append((l + "\n").as_bytes()));
    }

    /// Calls and tokens per model, busiest first. A line cut short, by a
    /// drive pulled out, is left out.
    pub fn summary(&self) -> io::Result<Vec<String>> {
        let mut sums: BTreeMap<String, [u64; 4]> = BTreeMap::new();
        for l in io::BufReader::new(fs::File::open(&self.0)?).split(b'\n') {
            let Some(l) = safe::read_line(&self.0, &l?) else { continue };
            let Ok(v) = serde_json::from_slice::<Value>(&l) else { continue };
            let s = sums.entry(v["model"].as_str().unwrap_or("").into()).or_default();
            s[0] += 1;
            for (i, k) in ["tokens_in", "tokens_out", "ms"].iter().enumerate() {
                s[i + 1] += v[*k].as_u64().unwrap_or(0);
            }
        }
        let mut rows: Vec<_> = sums.into_iter().collect();
        rows.sort_by(|a, b| b.1[0].cmp(&a.1[0]));
        Ok(rows
            .into_iter()
            .map(|(m, [n, i, o, ms])| format!("{m:<30} {n:>5} calls  {i:>8} in  {o:>8} out  {:>6} ms avg", ms / n))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn chats_are_found_again_by_folder() {
        let d = crate::util::temp("chats");
        let c = Chats { dir: d.join("sessions"), work: "/drive/work".into() };
        // The Go nr's names for these folders.
        assert_eq!(c.key(Path::new("/drive/work/site")), util::hex(&Sha256::digest(b"work:site")[..6]));
        assert_ne!(c.key(Path::new("/drive/workshop")), c.key(Path::new("/drive/work")));
        let at = Path::new("/drive/work/site");
        let gif = base64::engine::general_purpose::STANDARD.decode(crate::images::GIF).unwrap();
        let mut m = Message::new("user", "  look at\nthis ");
        m.images.push(Image::new("dot.gif", gif).unwrap());
        let mut a = Message::new("assistant", "");
        a.calls.push(crate::llm::ToolCall { id: "1".into(), name: "read_file".into(), args: "{}".into() });
        let msgs = [m, a];
        let id = c.new_id(at);
        c.save(&id, at, "tiny", &msgs).unwrap();
        assert_eq!(c.load(&id).unwrap(), msgs);
        // The drive has another name on the next machine.
        let there = Chats { dir: c.dir.clone(), work: "/Volumes/X/work".into() };
        let l = there.chats(Path::new("/Volumes/X/work/site"), 9);
        assert_eq!((l.len(), l[0].title.as_str()), (1, "look at this"));
        assert!(c.list(Path::new("/drive/work")).is_empty());
        assert!(c.load("../nr").is_err());
    }

    #[test]
    fn usage_adds_up() {
        let u = Usage::open(crate::util::temp("usage").join(Usage::FILE)).unwrap();
        u.log("worker", "s", "a", (1, 2), Duration::from_millis(10), true);
        u.log("worker", "s", "b", (5, 5), Duration::from_millis(10), true);
        u.log("terse", "s", "b", (5, 6), Duration::from_millis(20), false);
        u.append(b"{\"model\":\"b\",\"tok").unwrap();
        let s = u.summary().unwrap();
        assert!(s.len() == 2 && s[0].starts_with("b ") && s[0].contains(" 2 calls") && s[0].contains("11 out"), "{s:?}");
    }
}
