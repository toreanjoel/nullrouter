//! Paths, times and text, where the standard library stops short.

use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |s, b| s + &format!("{b:02x}"))
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Year, month, day, hour, minute, second in UTC.
fn utc(t: u64) -> [u64; 6] {
    // Days to a date, by the usual era arithmetic (years start in March).
    let z = t / 86400 + 719468;
    let doe = z % 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + z / 146097 * 400 + (m <= 2) as u64;
    [y, m, doy - (153 * mp + 2) / 5 + 1, t / 3600 % 24, t / 60 % 60, t % 60]
}

/// 2026-12-26T21:04:05Z
pub fn rfc3339(t: u64) -> String {
    let [y, m, d, h, i, s] = utc(t);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{i:02}:{s:02}Z")
}

/// 20261226-210405, as saved chats are named.
pub fn stamp(t: u64) -> String {
    let [y, m, d, h, i, s] = utc(t);
    format!("{y:04}{m:02}{d:02}-{h:02}{i:02}{s:02}")
}

/// The first n bytes of s, or a little less: never part of a character.
pub fn head(s: &str, n: usize) -> &str {
    let mut n = n.min(s.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// The last n bytes of s, or a little less.
pub fn tail(s: &str, n: usize) -> &str {
    let mut at = s.len() - n.min(s.len());
    while !s.is_char_boundary(at) {
        at += 1;
    }
    &s[at..]
}

/// s in one line of at most n characters.
pub fn clip(s: &str, n: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        return one;
    }
    one.chars().take(n - 1).chain(['…']).collect()
}

pub fn user_home() -> Option<PathBuf> {
    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// p with a leading ~ filled in.
pub fn expand(p: &str) -> PathBuf {
    match (p.strip_prefix('~'), user_home()) {
        (Some(""), Some(h)) => h,
        (Some(r), Some(h)) if r.starts_with(['/', '\\']) => h.join(&r[1..]),
        _ => p.into(),
    }
}

/// The user's home written as ~, as shells do.
pub fn short(p: &Path) -> String {
    match user_home().and_then(|h| p.strip_prefix(h).ok()) {
        Some(r) if r.as_os_str().is_empty() => "~".into(),
        Some(r) => format!("~{}{}", std::path::MAIN_SEPARATOR, r.display()),
        None => p.display().to_string(),
    }
}

/// p without . and .., by its text alone.
pub fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            c => out.push(c.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// The way from root to full; None when full is not inside it. fold ignores
/// case, as most drives do.
pub fn rel(root: &Path, full: &Path, fold: bool) -> Option<PathBuf> {
    let mut f = full.components();
    for r in root.components() {
        let c = f.next()?;
        let same = r == c
            || fold && r.as_os_str().to_string_lossy().to_lowercase() == c.as_os_str().to_string_lossy().to_lowercase();
        if !same {
            return None;
        }
    }
    Some(f.as_path().to_path_buf())
}

pub fn slashed(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s.into_owned()
    }
}

pub fn same_place(a: &Path, b: &Path) -> bool {
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// The current folder by the name the shell has for it, so that a chat
/// started through a link is found again there.
pub fn cwd() -> io::Result<PathBuf> {
    let real = env::current_dir()?;
    Ok(match env::var_os("PWD").map(PathBuf::from) {
        Some(p) if p.is_absolute() && same_place(&p, &real) => clean(&p),
        _ => real,
    })
}

/// Writes path whole or not at all, readable by its owner alone.
pub fn write_private(path: &Path, b: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut f = private(fs::OpenOptions::new().write(true).create(true).truncate(true)).open(&tmp)?;
    io::Write::write_all(&mut f, b)?;
    drop(f);
    keep_owner(tmp.as_ref());
    fs::rename(&tmp, path)
}

/// Run with sudo, nr leaves what it writes to the owner of the folder: they,
/// and a service running as them, need it later.
pub fn keep_owner(path: &Path) {
    #[cfg(unix)]
    if unsafe { libc::geteuid() } == 0 {
        use std::os::unix::fs::{chown, MetadataExt};
        if let Some(Ok(m)) = path.parent().map(fs::metadata) {
            let _ = chown(path, Some(m.uid()), Some(m.gid())); // not on every drive
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// o, making files only their owner can read.
pub fn private(o: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(o, 0o600);
    o
}

/// Opens path for this program alone; None while another one has it. The
/// system lets go of it however the program ends. Others can read it.
pub fn lock(path: &Path) -> io::Result<Option<fs::File>> {
    let mut o = fs::OpenOptions::new();
    private(o.read(true).write(true).create(true).truncate(false));
    #[cfg(unix)]
    {
        let f = o.open(path)?;
        keep_owner(path);
        if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&f), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(f));
        }
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::WouldBlock { Ok(None) } else { Err(e) }
    }
    #[cfg(windows)]
    {
        const READ: u32 = 1; // what others may still do
        const IN_USE: i32 = 32;
        match std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, READ).open(path) {
            Err(e) if e.raw_os_error() == Some(IN_USE) => Ok(None),
            r => r.map(Some),
        }
    }
}

#[cfg(test)]
pub fn temp(name: &str) -> PathBuf {
    let d = env::temp_dir().join(format!("nr-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951827696), "2000-02-29T12:34:56Z");
        assert_eq!(stamp(1798318800), "20261226-210000");
    }

    #[test]
    fn paths_and_cuts() {
        assert_eq!(clean(Path::new("/a/./b/../c")), Path::new("/a/c"));
        assert_eq!(clean(Path::new("/../..")), Path::new("/"));
        assert_eq!(rel(Path::new("/a"), Path::new("/ab"), false), None);
        assert_eq!(rel(Path::new("/A/b"), Path::new("/a/B/c"), true), Some("c".into()));
        assert_eq!((head("aé", 2), tail("éa", 2)), ("a", "a"));
        assert_eq!(clip("one  two\nthree", 8), "one two…");
    }
}
