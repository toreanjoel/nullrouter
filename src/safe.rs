//! What nr saves is locked with a password, so that a lost drive tells
//! nothing: settings, chats, images, typed messages, usage and long output.
//! A random key encrypts the files, and nr.safe holds that key, sealed with
//! the password: a new password writes one small file again, not all of them.

use crate::{config, store::Usage, util, vault, wg};
use base64::{engine::general_purpose::STANDARD, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const FILE: &str = "nr.safe";
/// How a locked file starts. Then come the nonce and what is sealed.
const MARK: &[u8] = b"nrs1";
const NONCE: usize = 24;
const TAG: usize = 16;

type Key = [u8; 32];

/// The folders whose password was given, with their keys. What is read and
/// written below them goes through here.
static OPEN: Mutex<Vec<(PathBuf, Key)>> = Mutex::new(Vec::new());

fn key(path: &Path) -> Option<Key> {
    OPEN.lock().unwrap().iter().find(|(d, _)| path.starts_with(d)).map(|(_, k)| *k)
}

fn hold(dir: &Path, k: Key) {
    let mut open = OPEN.lock().unwrap();
    open.retain(|(d, _)| d != dir);
    open.push((dir.into(), k));
}

/// Forgets the key, as a new start has.
#[cfg(test)]
pub fn close(dir: &Path) {
    OPEN.lock().unwrap().retain(|(d, _)| d != dir);
}

/// Whether what nr keeps in dir is locked with a password.
pub fn exists(dir: &Path) -> bool {
    dir.join(FILE).exists()
}

/// Whether that password was given.
pub fn is_open(dir: &Path) -> bool {
    key(dir).is_some()
}

/// Makes the key of dir, sealed with pass. What is there already stays
/// readable until lock_rest.
pub fn create(dir: &Path, pass: &str) -> Result<(), String> {
    let e = |why: String| format!("{FILE}: {why}");
    let (k, path) = (wg::random::<32>(), dir.join(FILE));
    let text = vault::seal(&k, pass).map_err(|x| e(x.to_string()))? + "\n";
    let write = || {
        let mut f = util::private(OpenOptions::new().write(true).create_new(true)).open(&path)?;
        f.write_all(text.as_bytes()).and_then(|_| f.sync_all()).inspect_err(|_| {
            let _ = fs::remove_file(&path);
        })
    };
    match write() {
        Ok(()) => {}
        // Another device on this drive was faster: its key counts.
        Err(x) if x.kind() == ErrorKind::AlreadyExists => {
            return if open(dir, pass)? { Ok(()) } else { Err(e("there is one already, with another password".into())) };
        }
        Err(x) => return Err(e(x.to_string())),
    }
    // Nothing gets locked with a key the drive did not keep.
    if fs::read_to_string(&path).map_err(|x| e(x.to_string()))? != text {
        return Err(e("the drive did not keep it".into()));
    }
    hold(dir, k);
    Ok(())
}

/// Opens dir with pass; false when that is not its password.
pub fn open(dir: &Path, pass: &str) -> Result<bool, String> {
    let e = |why: &str| format!("{FILE}: {why}");
    let text = fs::read_to_string(dir.join(FILE)).map_err(|x| e(&x.to_string()))?;
    match vault::open(text.trim(), pass) {
        Ok(k) => hold(dir, k.try_into().map_err(|_| e("damaged"))?),
        Err(vault::Error::WrongPassword) => return Ok(false),
        Err(x) => return Err(e(&x.to_string())),
    }
    Ok(true)
}

/// Gives dir, which is open, another password.
pub fn change(dir: &Path, pass: &str) -> Result<(), String> {
    let k = key(dir).ok_or("its password was not given")?;
    let text = vault::seal(&k, pass).map_err(|e| e.to_string())? + "\n";
    util::write_private(&dir.join(FILE), text.as_bytes()).map_err(|e| format!("{FILE}: {e}"))
}

/// What a file is sealed for: one can't be passed off as another.
fn label(path: &Path) -> Vec<u8> {
    [MARK, path.file_name().unwrap_or_default().to_string_lossy().as_bytes()].concat()
}

fn lock(k: Key, path: &Path, plain: &[u8]) -> io::Result<Vec<u8>> {
    let nonce = wg::random::<NONCE>();
    let sealed = XChaCha20Poly1305::new(&k.into())
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad: &label(path) })
        .map_err(|_| io::Error::other("could not encrypt it"))?;
    Ok([MARK, &nonce, &sealed].concat())
}

fn unlock(path: &Path, b: Vec<u8>) -> io::Result<Vec<u8>> {
    if !b.starts_with(MARK) {
        return Ok(b); // from before there was a password
    }
    let k = key(path).ok_or_else(|| io::Error::other(format!("it is locked, and {FILE}, which opens it, is missing or was not opened")))?;
    let b = &b[MARK.len()..];
    let bad = || io::Error::other(format!("it is damaged, or was locked with another {FILE}"));
    if b.len() < NONCE + TAG {
        return Err(bad());
    }
    XChaCha20Poly1305::new(&k.into())
        .decrypt(XNonce::from_slice(&b[..NONCE]), Payload { msg: &b[NONCE..], aad: &label(path) })
        .map_err(|_| bad())
}

pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    unlock(path, fs::read(path)?)
}

/// Writes path whole or not at all, locked when its folder is.
pub fn write(path: &Path, plain: &[u8]) -> io::Result<()> {
    match key(path) {
        Some(k) => util::write_private(path, &lock(k, path, plain)?),
        None => util::write_private(path, plain),
    }
}

/// How long a file of n bytes gets.
pub fn size(path: &Path, n: usize) -> u64 {
    (n + if is_open(path) { MARK.len() + NONCE + TAG } else { 0 }) as u64
}

/// A line of a log that only grows: each is locked by itself.
pub fn line(path: &Path, plain: &str) -> io::Result<String> {
    Ok(match key(path) {
        Some(k) => STANDARD.encode(lock(k, path, plain.as_bytes())?),
        None => plain.into(),
    })
}

/// Such a line, read back; None when it can't be.
pub fn read_line(path: &Path, l: &[u8]) -> Option<Vec<u8>> {
    if l.starts_with(b"{") {
        return Some(l.to_vec());
    }
    unlock(path, STANDARD.decode(l).ok()?).ok()
}

/// Locks what was saved in dir without a password: from before there was
/// one. How many files, and what went wrong.
pub fn lock_rest(dir: &Path) -> (usize, Vec<String>) {
    let mut files = vec![dir.join(config::FILE), dir.join("history")];
    for d in ["sessions", "sessions/images", "out"] {
        files.extend(fs::read_dir(dir.join(d)).into_iter().flatten().flatten().map(|e| e.path()));
    }
    // macOS puts a ._NAME beside each file on some drives: nothing of nr's is in it.
    files.retain(|f| f.is_file() && !f.file_name().is_some_and(|n| n.to_string_lossy().starts_with("._")));
    let (mut n, mut wrong) = (0, vec![]);
    let mut did = |f: &Path, r: io::Result<bool>| match r {
        Ok(new) => n += new as usize,
        Err(e) => wrong.push(format!("{} is not locked: {e}", util::short(f))),
    };
    for f in files {
        did(&f, lock_file(&f));
    }
    let log = dir.join(Usage::FILE);
    if log.is_file() {
        did(&log, lock_log(&log));
    }
    (n, wrong)
}

fn lock_file(f: &Path) -> io::Result<bool> {
    let mut start = vec![];
    fs::File::open(f)?.take(MARK.len() as u64).read_to_end(&mut start)?;
    if start == MARK {
        return Ok(false);
    }
    write(f, &fs::read(f)?).map(|_| true)
}

fn lock_log(f: &Path) -> io::Result<bool> {
    let text = String::from_utf8_lossy(&fs::read(f)?).into_owned();
    if !text.lines().any(|l| l.starts_with('{')) {
        return Ok(false);
    }
    let mut out = String::new();
    for l in text.lines().filter(|l| !l.is_empty()) {
        out += &if l.starts_with('{') { line(f, l)? } else { l.into() };
        out.push('\n');
    }
    util::write_private(f, out.as_bytes()).map(|_| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_opened_by_its_password_alone() {
        let d = util::temp("safe");
        let f = d.join("nr.json");
        write(&f, b"from before").unwrap();
        assert!(!exists(&d) && read(&f).unwrap() == b"from before");
        create(&d, "correct horse").unwrap();
        assert!(create(&d, "another one").unwrap_err().contains("another password"));
        assert_eq!(lock_rest(&d), (1, vec![]));
        assert_eq!(lock_rest(&d), (0, vec![]), "once is enough");
        assert_eq!(read(&f).unwrap(), b"from before");
        assert_eq!(fs::metadata(&f).unwrap().len(), size(&f, 11));

        // Another start, or whoever finds it.
        close(&d);
        assert!(!is_open(&d) && read(&f).unwrap_err().to_string().contains("locked"));
        assert!(!open(&d, "wrong horse").unwrap() && read(&f).is_err());
        assert!(open(&d, "correct horse").unwrap());
        change(&d, "battery staple").unwrap();
        close(&d);
        assert!(!open(&d, "correct horse").unwrap() && open(&d, "battery staple").unwrap());
        assert_eq!(read(&f).unwrap(), b"from before");

        // Not changed, cut short, nor passed off as another.
        let b = fs::read(&f).unwrap();
        fs::write(d.join("history"), &b).unwrap();
        assert!(read(&d.join("history")).is_err());
        for bad in [&b[..b.len() - 1], &b[..20], &[&b[..b.len() - 1], b"?"].concat()] {
            fs::write(&f, bad).unwrap();
            assert!(read(&f).unwrap_err().to_string().contains("damaged"));
        }
        fs::write(d.join(FILE), "").unwrap();
        assert!(open(&d, "battery staple").is_err());
    }
}
