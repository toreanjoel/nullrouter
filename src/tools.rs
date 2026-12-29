//! What the model can do in its workspace: read, list, grep, write, edit and
//! run commands. Paths stay inside the workspace; writes, edits and commands
//! need the user's OK; long output is cut to its head and tail, with the
//! whole of it saved to a file the model can grep.

use crate::{
    llm::{tool, ToolCall},
    safe, stop, util,
};
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

/// How long one command may run.
const TIMEOUT: Duration = Duration::from_secs(300);
/// Output characters before it is cut.
const LIMIT: usize = 8000;
/// The most of a command's output that is kept at all.
const KEPT: usize = 16 << 20;
/// The most diff lines shown before an approval.
const PREVIEW: usize = 40;
/// The most lines grep gives back.
const HITS: usize = 300;

/// Folders grep never walks into.
const SKIP: [&str; 8] = [".git", "node_modules", ".venv", "__pycache__", "dist", "build", "target", ".idea"];

/// One workspace.
#[derive(Clone)]
pub struct Workspace {
    pub root: PathBuf,    // the folder the model works in
    pub out_dir: PathBuf, // where cut output is saved in full
    pub own: PathBuf,     // nr's folder: its settings, keys and chats are never read or changed
    pub read_only: bool,  // only read, list and grep: for helpers
}

/// Asks the user whether the model may do what the first text says; the
/// second shows the change, "" when there is none.
pub type Approve<'a> = &'a mut dyn FnMut(&str, &str) -> bool;

fn str<'a>(a: &'a Value, k: &str) -> &'a str {
    a[k].as_str().unwrap_or("")
}

/// A number, which some models write as text.
pub fn num(a: &Value, k: &str) -> usize {
    a[k].as_f64().or_else(|| a[k].as_str()?.trim().parse().ok()).unwrap_or(0.0).max(0.0) as usize
}

pub fn args(tc: &ToolCall) -> Value {
    serde_json::from_str(&tc.args).unwrap_or(Value::Null)
}

pub fn param(kind: &str, about: &str) -> Value {
    json!({"type": kind, "description": about})
}

/// One line on a call, for the user.
pub fn describe(name: &str, a: &Value) -> String {
    let dot = |s: &'static str| Some(str(a, s)).filter(|p| !p.is_empty()).unwrap_or(".").to_string();
    match name {
        "write_file" => {
            let n = str(a, "content").lines().count();
            format!("write {} ({n} line{})", str(a, "path"), if n == 1 { "" } else { "s" })
        }
        "edit_file" => format!("edit {}", str(a, "path")),
        "run" => format!("run: {}", str(a, "command")),
        "read_file" if num(a, "start") > 0 => format!("read {}:{}-{}", str(a, "path"), num(a, "start"), num(a, "end")),
        "read_file" => format!("read {}", str(a, "path")),
        "grep" => format!("grep {:?} in {}", str(a, "pattern"), dot("path")),
        "list_dir" => format!("list {}", dot("path")),
        _ => name.into(),
    }
}

pub fn summary(tc: &ToolCall) -> String {
    describe(&tc.name, &args(tc))
}

type R = Result<String, String>;

impl Workspace {
    /// The tools offered to the model; a read-only workspace has only those
    /// that change nothing.
    pub fn specs(&self) -> Vec<Value> {
        let path = || param("string", "path relative to the workspace");
        let mut out = vec![
            tool("read_file", "Read a text file, with line numbers. Give start/end for a range; read big files by range or grep them.",
                json!({"path": path(), "start": param("integer", "first line, from 1"), "end": param("integer", "last line")}), &["path"]),
            tool("list_dir", "List a folder's files and subfolders.",
                json!({"path": param("string", "folder relative to the workspace; . for the root")}), &[]),
            tool("grep", "Search files for a regular expression; prints path:line: text.",
                json!({"pattern": param("string", "regular expression"), "path": param("string", "file or folder; default .")}), &["pattern"]),
        ];
        if !self.read_only {
            out.extend([
                tool("write_file", "Create or overwrite a file with content.",
                    json!({"path": path(), "content": param("string", "the whole file")}), &["path", "content"]),
                tool("edit_file", "Replace one exact, unique piece of text in a file.",
                    json!({"path": path(), "old": param("string", "text to replace, exactly as in the file"), "new": param("string", "replacement")}),
                    &["path", "old", "new"]),
                tool("run", "Run a shell command in the workspace; prints its exit code and output.",
                    json!({"command": param("string", "the command")}), &["command"]),
            ]);
        }
        out
    }

    /// Runs one call and returns what to tell the model. Errors are told to
    /// the model too, so it can correct itself.
    pub fn call(&self, tc: &ToolCall, approve: Approve) -> String {
        let a: Value = match tc.args.trim() {
            "" => json!({}),
            s => match serde_json::from_str(s) {
                Ok(a) => a,
                Err(e) => return format!("error: arguments are not JSON: {e}"),
            },
        };
        let name = tc.name.as_str();
        let needs: &[&str] = match name {
            "read_file" => &["path"],
            "grep" => &["pattern"],
            "write_file" => &["path", "content"],
            "edit_file" => &["path", "old", "new"],
            "run" => &["command"],
            "list_dir" => &[],
            _ => return format!("error: no tool named {name:?}"),
        };
        if let Some(k) = needs.iter().find(|k| a[**k].is_null()) {
            return format!("error: {name} needs {k:?}");
        }
        if matches!(name, "write_file" | "edit_file" | "run") {
            if self.read_only {
                return "error: this helper may only read, list and grep".into();
            }
            // Checked before the user is asked: a no from nr needs no yes from them.
            if name != "run" {
                if let Err(e) = self.path(str(&a, "path")) {
                    return format!("error: {e}");
                }
            }
            if !approve(&describe(name, &a), &self.preview(name, &a)) {
                return "error: the user declined this; ask them or try another way".into();
            }
        }
        let r = match name {
            "read_file" => self.read(&a),
            "list_dir" => self.list(&a),
            "grep" => self.grep(&a),
            "write_file" => self.write(&a),
            "edit_file" => self.edit(&a),
            _ => self.run(str(&a, "command"), TIMEOUT),
        };
        match r {
            Ok(out) => self.cut(name, out),
            Err(e) => format!("error: {e}"),
        }
    }

    /// Resolves p inside the workspace (or the saved-output folder, so cut
    /// output can be grepped), refusing anything else.
    fn path(&self, p: &str) -> Result<PathBuf, String> {
        let full = util::clean(&self.root.join(p));
        // By its real name too: a link may lead to nr's own files.
        if self.private(&full) || fs::canonicalize(&full).is_ok_and(|f| self.private(&f)) {
            return Err(format!("{p} is nr's own (settings, keys or chats)"));
        }
        if [&self.root, &self.out_dir].iter().any(|r| util::rel(r, &full, cfg!(windows)).is_some()) {
            return Ok(full);
        }
        Err(format!("{p} is outside the workspace {}", self.root.display()))
    }

    /// Whether full is one of nr's own files, which hold keys and other
    /// chats. The rest of its folder may be a project's.
    fn private(&self, full: &Path) -> bool {
        let real = fs::canonicalize(&self.own).unwrap_or_else(|_| self.own.clone());
        let Some(r) = util::rel(&self.own, full, true).or_else(|| util::rel(&real, full, true)) else { return false };
        let Some(first) = r.components().next() else { return false };
        let first = first.as_os_str().to_string_lossy().to_lowercase();
        matches!(first.as_str(), "sessions" | "wg-keys" | "history")
            || ["nr.json", "nr.safe", "nr.db", "nr.usage"].iter().any(|p| first.starts_with(p))
            || first.ends_with(".conf")
    }

    fn load(&self, p: &str) -> Result<(PathBuf, Vec<u8>), String> {
        let path = self.path(p)?;
        let b = self.bytes(&path).map_err(|e| format!("{p}: {e}"))?;
        Ok((path, b))
    }

    /// Saved output may be locked; a project's files never are.
    fn bytes(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        if util::rel(&self.out_dir, path, cfg!(windows)).is_some() {
            return safe::read(path);
        }
        fs::read(path)
    }

    fn read(&self, a: &Value) -> R {
        let (_, b) = self.load(str(a, "path"))?;
        if binary(&b) {
            return Err(format!("{} is a binary file", str(a, "path")));
        }
        let text = String::from_utf8_lossy(&b);
        let lines: Vec<&str> = text.split('\n').collect();
        let start = num(a, "start").max(1);
        let end = Some(num(a, "end")).filter(|e| (1..=lines.len()).contains(e)).unwrap_or(lines.len());
        if start > end {
            return Err(format!("start {start} is past the end ({} lines)", lines.len()));
        }
        Ok((start..=end).fold(String::new(), |s, i| s + &format!("{i}\t{}\n", lines[i - 1])))
    }

    fn list(&self, a: &Value) -> R {
        let mut out: Vec<String> = entries(&self.path(str(a, "path"))?)
            .map_err(|e| e.to_string())?
            .iter()
            .filter_map(|p| {
                let name = p.file_name()?.to_string_lossy();
                let m = fs::symlink_metadata(p).ok()?;
                Some(if m.is_dir() { format!("{name}/\n") } else { format!("{name}\t{} bytes\n", m.len()) })
            })
            .collect();
        if out.is_empty() {
            out.push("(empty)".into());
        }
        Ok(out.concat())
    }

    fn grep(&self, a: &Value) -> R {
        let re = regex_lite::Regex::new(str(a, "pattern")).map_err(|e| format!("bad pattern: {e}"))?;
        let mut hits = vec![];
        self.walk(&self.path(str(a, "path"))?, true, &re, &mut hits)?;
        if hits.is_empty() {
            return Ok("no matches".into());
        }
        let full = hits.len() >= HITS;
        hits.sort();
        if full {
            hits.push(format!("(stopped at {HITS} matches: narrow the pattern or path)"));
        }
        Ok(hits.join("\n"))
    }

    fn walk(&self, p: &Path, top: bool, re: &regex_lite::Regex, hits: &mut Vec<String>) -> Result<(), String> {
        stop::check().map_err(|e| e.to_string())?;
        let Ok(m) = (if top { fs::metadata(p) } else { fs::symlink_metadata(p) }) else { return Ok(()) };
        if self.private(p) || hits.len() >= HITS {
            return Ok(());
        }
        if m.is_dir() {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            if top || !SKIP.contains(&&*name) {
                for e in entries(p).unwrap_or_default() {
                    self.walk(&e, false, re, hits)?;
                }
            }
            return Ok(());
        }
        // Not into links, nor into files no one greps.
        if !m.is_file() || m.len() > 64 << 20 {
            return Ok(());
        }
        let Ok(b) = self.bytes(p) else { return Ok(()) };
        if binary(&b) {
            return Ok(());
        }
        let name = util::slashed(&util::rel(&self.root, p, cfg!(windows)).unwrap_or_else(|| p.into()));
        for (n, l) in String::from_utf8_lossy(&b).lines().enumerate() {
            if re.is_match(l) {
                hits.push(format!("{name}:{}: {l}", n + 1));
                if hits.len() >= HITS {
                    break;
                }
            }
        }
        Ok(())
    }

    fn write(&self, a: &Value) -> R {
        let (p, text) = (str(a, "path"), str(a, "content"));
        let path = self.path(p)?;
        if let Some(d) = path.parent() {
            fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        fs::write(&path, text).map_err(|e| format!("{p}: {e}"))?;
        Ok(format!("wrote {p} ({} bytes)", text.len()))
    }

    fn edit(&self, a: &Value) -> R {
        let (p, old) = (str(a, "path"), str(a, "old"));
        let (path, b) = self.load(p)?;
        if old.is_empty() {
            return Err("old is empty".into());
        }
        let text = String::from_utf8(b).map_err(|_| format!("{p} is not UTF-8 text; change it with a command"))?;
        match text.matches(old).count() {
            0 => Err(format!("old text not found in {p}; read the file and copy it exactly")),
            1 => {
                fs::write(&path, text.replacen(old, str(a, "new"), 1)).map_err(|e| format!("{p}: {e}"))?;
                Ok(format!("edited {p}"))
            }
            n => Err(format!("old text is in {p} {n} times; include more lines so it is unique")),
        }
    }

    fn run(&self, cmd: &str, most: Duration) -> R {
        let mut c = shell(cmd);
        c.current_dir(&self.root).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| e.to_string())?;
        let out = Arc::new(Mutex::new(Vec::new()));
        let pipes: [Option<Box<dyn Read + Send>>; 2] =
            [child.stdout.take().map(|p| Box::new(p) as _), child.stderr.take().map(|p| Box::new(p) as _)];
        let readers: Vec<_> = pipes
            .into_iter()
            .flatten()
            .map(|mut p| {
                let out = out.clone();
                thread::spawn(move || {
                    let mut b = [0u8; 8192];
                    while let Ok(n @ 1..) = p.read(&mut b) {
                        let mut out = out.lock().unwrap();
                        if out.len() < KEPT {
                            out.extend_from_slice(&b[..n]);
                        }
                    }
                })
            })
            .collect();
        let end = Instant::now() + most;
        let (mut nap, mut code) = (1, None);
        let status = loop {
            if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                code = s.code();
                break match code {
                    Some(n) => format!("exit {n}"),
                    None => "ended by a signal".into(),
                };
            }
            if stop::stopped() || Instant::now() >= end {
                kill(&mut child);
                break if stop::stopped() { "stopped by the user".into() } else { format!("timed out after {}s", most.as_secs()) };
            }
            thread::sleep(Duration::from_millis(nap));
            nap = (nap * 2).min(50);
        };
        // A program left running in the background keeps the pipes open: what
        // it said by now is enough.
        let end = Instant::now() + Duration::from_millis(if code.is_some() { 1000 } else { 200 });
        while readers.iter().any(|r| !r.is_finished()) && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        let out = out.lock().unwrap();
        Ok(format!("{status}\n{}", String::from_utf8_lossy(&out)))
    }

    /// Keeps output under the limit: its head and tail, with the whole of it
    /// saved, so a long log does not fill the context.
    fn cut(&self, name: &str, out: String) -> String {
        if out.len() <= LIMIT {
            return out;
        }
        let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let file = self.out_dir.join(format!("{name}-{t}.txt"));
        let saved = match fs::create_dir_all(&self.out_dir).and_then(|_| safe::write(&file, out.as_bytes())) {
            Ok(()) => file.display().to_string(),
            Err(_) => "(not saved)".into(),
        };
        format!(
            "{}\n… {} characters cut; the whole output is in {saved}: use grep or read_file on it rather than run this again …\n{}",
            util::head(&out, LIMIT / 2),
            out.len() - LIMIT,
            util::tail(&out, LIMIT / 2).trim_start_matches('\n')
        )
    }

    /// What the user sees before approving a change: removed lines with -,
    /// added with +, and the line an edit starts at.
    fn preview(&self, name: &str, a: &Value) -> String {
        let was = self.load(str(a, "path")).ok().map(|(_, b)| String::from_utf8_lossy(&b).into_owned());
        match (name, was) {
            ("edit_file", Some(was)) => match was.find(str(a, "old")) {
                Some(at) => format!("@@ line {}\n{}", was[..at].matches('\n').count() + 1, diff(str(a, "old"), str(a, "new"))),
                None => String::new(),
            },
            ("write_file", Some(was)) => format!("@@ replaces {} lines\n{}", was.lines().count(), diff(&was, str(a, "content"))),
            ("write_file", None) => clip(str(a, "content").lines().map(|l| format!("+{l}\n")).collect()),
            _ => String::new(),
        }
    }
}

/// A folder's entries, by name.
fn entries(p: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = fs::read_dir(p)?.flatten().map(|e| e.path()).collect();
    v.sort();
    Ok(v)
}

/// A NUL early on.
fn binary(b: &[u8]) -> bool {
    b[..b.len().min(8000)].contains(&0)
}

/// A plain line diff: the common head and tail are dropped, the middle shown
/// as removed then added.
fn diff(old: &str, new: &str) -> String {
    let (o, n): (Vec<_>, Vec<_>) = (old.split('\n').collect(), new.split('\n').collect());
    let head = o.iter().zip(&n).take_while(|(a, b)| a == b).count();
    let tail = o[head..].iter().rev().zip(n[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let gone = o[head..o.len() - tail].iter().map(|l| format!("-{l}\n"));
    let out: Vec<String> = gone.chain(n[head..n.len() - tail].iter().map(|l| format!("+{l}\n"))).collect();
    if out.is_empty() {
        return "(no change)\n".into();
    }
    clip(out)
}

fn clip(mut lines: Vec<String>) -> String {
    if lines.len() > PREVIEW {
        let more = lines.len() - PREVIEW;
        lines.truncate(PREVIEW);
        lines.push(format!("… {more} more lines\n"));
    }
    lines.concat()
}

#[cfg(unix)]
fn shell(cmd: &str) -> Command {
    let mut c = Command::new("sh");
    // One pipe for both, so errors stand where they happened.
    c.arg("-c").arg(format!("exec 2>&1\n{cmd}"));
    // Its own group: ended whole, and Ctrl-C reaches nr alone.
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    c
}

#[cfg(unix)]
fn kill(c: &mut std::process::Child) {
    unsafe { libc::kill(-(c.id() as i32), libc::SIGKILL) };
    let _ = c.wait();
}

#[cfg(windows)]
fn shell(cmd: &str) -> Command {
    let mut c = Command::new("cmd");
    // As typed: cmd has its own idea of quotes.
    std::os::windows::process::CommandExt::raw_arg(&mut c, format!("/D /S /C \"{cmd}\""));
    c
}

#[cfg(windows)]
fn kill(c: &mut std::process::Child) {
    let id = c.id().to_string();
    let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &id]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let _ = c.kill();
    let _ = c.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space(name: &str) -> Workspace {
        let root = fs::canonicalize(util::temp(name)).unwrap();
        Workspace { out_dir: root.join("nr/out"), own: root.join("nr"), root, read_only: false }
    }

    fn call(w: &Workspace, name: &str, a: Value) -> String {
        w.call(&ToolCall { name: name.into(), args: a.to_string(), ..Default::default() }, &mut |_, _| true)
    }

    #[test]
    fn files() {
        let w = space("files");
        assert_eq!(call(&w, "write_file", json!({"path": "a/b.txt", "content": "one\ntwo\ntwo\n"})), "wrote a/b.txt (12 bytes)");
        assert_eq!(call(&w, "read_file", json!({"path": "a/b.txt", "start": 2, "end": "2"})), "2\ttwo\n");
        assert!(call(&w, "edit_file", json!({"path": "a/b.txt", "old": "two", "new": "x"})).contains("2 times"));
        assert_eq!(call(&w, "edit_file", json!({"path": "a/b.txt", "old": "one\ntwo", "new": "1"})), "edited a/b.txt");
        assert_eq!(call(&w, "grep", json!({"pattern": "^t.o$"})), "a/b.txt:2: two");
        assert_eq!(call(&w, "list_dir", json!({})), "a/\n");
        assert!(call(&w, "read_file", json!({})).contains("needs \"path\""));
        fs::write(w.root.join("bin"), b"a\0b").unwrap();
        assert!(call(&w, "read_file", json!({"path": "bin"})).contains("binary"));
    }

    #[test]
    fn stays_inside_and_off_nrs_own_files() {
        let w = space("inside");
        fs::create_dir_all(w.root.join("nr/wg-keys")).unwrap();
        for f in ["nr/nr.json", "nr/wg-keys/k.conf", "nr/wg.conf", "nr/mine.txt"] {
            fs::write(w.root.join(f), "secret").unwrap();
        }
        for p in ["../x", "/etc/passwd", "a/../../x", "nr/nr.json", "NR/NR.JSON", "nr/wg-keys/k.conf", "nr/wg.conf"] {
            assert!(call(&w, "read_file", json!({"path": p})).starts_with("error"), "{p}");
            let mut asked = false;
            let tc = ToolCall { name: "write_file".into(), args: json!({"path": p, "content": "x"}).to_string(), ..Default::default() };
            assert!(w.call(&tc, &mut |_, _| { asked = true; true }).starts_with("error") && !asked, "{p}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(w.root.join("nr/nr.json"), w.root.join("link")).unwrap();
            assert!(call(&w, "read_file", json!({"path": "link"})).contains("nr's own"));
        }
        assert_eq!(call(&w, "grep", json!({"pattern": "secret"})), "nr/mine.txt:1: secret");
    }

    #[test]
    fn a_no_changes_nothing() {
        let w = space("no");
        let mut seen = vec![];
        let tc = |n: &str, a: Value| ToolCall { name: n.into(), args: a.to_string(), ..Default::default() };
        let mut no = |d: &str, p: &str| { seen.push(format!("{d}|{p}")); false };
        assert!(w.call(&tc("write_file", json!({"path": "a", "content": "x"})), &mut no).contains("declined"));
        assert!(w.call(&tc("run", json!({"command": "echo > b"})), &mut no).contains("declined"));
        assert_eq!(seen, ["write a (1 line)|+x\n", "run: echo > b|"]);
        assert_eq!(fs::read_dir(&w.root).unwrap().count(), 0);
        let helper = Workspace { read_only: true, ..w };
        assert!(helper.specs().len() == 3 && call(&helper, "run", json!({"command": "x"})).contains("only read"));
    }

    #[test]
    fn previews() {
        assert_eq!(diff("a\nb\nc", "a\nx\nc"), "-b\n+x\n");
        assert_eq!(diff("a", "a"), "(no change)\n");
        assert_eq!(diff("a\na", "a"), "-a\n");
        assert!(diff("", &"x\n".repeat(99)).ends_with("more lines\n"));
    }

    #[cfg(unix)]
    #[test]
    fn commands() {
        let _g = crate::tests::alone(); // a stopped turn stops commands too
        let w = space("commands");
        assert_eq!(call(&w, "run", json!({"command": "echo a; echo b >&2; echo c; exit 3"})), "exit 3\na\nb\nc\n");
        let t = Instant::now();
        assert_eq!(call(&w, "run", json!({"command": "sleep 20 & echo started"})), "exit 0\nstarted\n");
        let out = w.run("echo x; sleep 20; echo y", Duration::from_millis(300)).unwrap();
        assert!(out.starts_with("timed out") && out.ends_with("\nx\n"), "{out}");
        assert!(t.elapsed() < Duration::from_secs(8));
        let long = call(&w, "run", json!({"command": "seq 1 5000; echo é"}));
        assert!(long.len() < 8400 && long.contains("characters cut") && long.ends_with("5000\né\n"));
        let saved = long.split("output is in ").nth(1).unwrap().split(": use grep").next().unwrap();
        assert!(call(&w, "grep", json!({"pattern": "^2500$", "path": saved})).ends_with(": 2500"));
    }
}
