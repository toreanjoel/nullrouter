//! Brings the tunnel up and down, and borrows its key.
//!
//! A WireGuard key works on one device at a time. When several devices run nr
//! from one shared drive, wg-keys there holds a key for each: NAME.conf, or
//! NAME.key once locked with a password. A device borrows a free one while
//! its tunnel is up.
//!
//! The mark that a key is taken is NAME.inuse: whoever creates it has the
//! key. Its holder changes it every BEAT. One that stays the same was left by
//! a device that is gone, and may be taken over; a holder that was only
//! asleep finds the mark is not its own any more and lets go of the key. The
//! Go nr does the same, so both can share a drive.

use crate::{
    config::{Config, Server, WireGuard},
    stop, util, vault,
    wg::{self, Tunnel},
};
use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, RecvTimeoutError},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

pub const DIR: &str = "wg-keys";
const CONF: &str = "wg.conf";
const BEAT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub name: String,
    pub locked: bool,
    pub by: String, // the device using it now; "" free
}

struct Up {
    tunnel: Arc<Tunnel>,
    conf: WireGuard,
    from: String,
    lease: Option<(Lease, mpsc::Sender<()>)>, // dropping the sender ends its heartbeat
}

#[derive(Default)]
struct State {
    up: Option<Up>,
    pass: String,                // of the keys, once given
    given: String,               // the password last given, for whatever it opened
    unlocked: Option<WireGuard>, // the sealed tunnel in nr.json, once its password was given
    why: String,                 // the tunnel went down by itself: why
}

#[derive(Clone)]
pub struct Manager {
    dir: PathBuf,
    beat: Duration,
    st: Arc<Mutex<State>>,
}

pub enum Unlock {
    Yes,
    WrongPassword,
    Failed(String),
}

impl Unlock {
    fn text(self) -> String {
        match self {
            Unlock::Failed(e) => e,
            _ => "wrong password".into(),
        }
    }
}

impl Manager {
    pub fn new(dir: &Path) -> Manager {
        Manager { dir: dir.into(), beat: BEAT, st: Arc::default() }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(DIR).join(name)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Keeps the password the drive was opened with.
    pub fn give(&self, pass: &str) {
        self.st.lock().unwrap().given = pass.into();
    }

    /// The password that opened the drive or the tunnel in this run.
    pub fn given(&self) -> Option<String> {
        Some(self.st.lock().unwrap().given.clone()).filter(|p| !p.is_empty())
    }

    pub fn keys(&self) -> Vec<Key> {
        let mut out: Vec<Key> = Vec::new();
        for e in fs::read_dir(self.dir.join(DIR)).into_iter().flatten().flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            // macOS puts a ._NAME beside each file on some drives.
            if file.starts_with('.') || e.path().is_dir() {
                continue;
            }
            let (name, locked) = match file.rsplit_once('.') {
                Some((n, "conf")) => (n.to_string(), false),
                Some((n, "key")) => (n.to_string(), true),
                _ => continue,
            };
            // Both are there when locking was cut short: the locked one counts.
            if let Some(k) = out.iter_mut().find(|k| k.name == name) {
                k.locked = true;
                continue;
            }
            let by = match fs::read_to_string(self.file(&format!("{name}.inuse"))) {
                Ok(s) => match s.lines().nth(1).map(str::trim) {
                    Some(h) if !h.is_empty() => h.to_string(),
                    _ => "another device".into(),
                },
                Err(_) => String::new(),
            };
            out.push(Key { name, locked, by });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Moves keys that were put next to nr to where it looks for them; their
    /// names, and what went wrong.
    pub fn adopt(&self) -> (Vec<String>, Vec<String>) {
        let (mut names, mut wrong) = (vec![], vec![]);
        for e in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            let Some(name) = file.strip_suffix(".key").filter(|n| !n.starts_with('.')) else { continue };
            if !fs::read_to_string(e.path()).is_ok_and(|t| crate::share::is_key(&t)) {
                continue;
            }
            let to = self.file(&file);
            let r = if to.exists() {
                Err(io::Error::other(format!("there is one with this name in {DIR} already")))
            } else {
                fs::create_dir_all(self.dir.join(DIR)).and_then(|_| fs::rename(e.path(), &to))
            };
            match r {
                Ok(()) => names.push(name.to_string()),
                Err(e) => wrong.push(format!("{file} was not taken: {e}")),
            }
        }
        names.sort();
        (names, wrong)
    }

    /// The model server the key in use is for, if it names one.
    pub fn server(&self) -> Option<Server> {
        self.st.lock().unwrap().up.as_ref()?.conf.server.clone()
    }

    fn open_key(&self, k: &Key, pass: &str) -> Result<WireGuard, Unlock> {
        let file = format!("{}.{}", k.name, if k.locked { "key" } else { "conf" });
        let fail = |e: String| Unlock::Failed(format!("{DIR}/{file}: {e}"));
        let text = fs::read_to_string(self.file(&file)).map_err(|e| fail(e.to_string()))?;
        if k.locked {
            return unseal(text.trim(), pass);
        }
        wg::parse_conf(&text).map_err(fail)
    }

    /// The tunnel needs a password that has not been given yet.
    pub fn locked(&self, cfg: &Config) -> bool {
        let ks = self.keys();
        let st = self.st.lock().unwrap();
        if !ks.is_empty() {
            return ks.iter().all(|k| k.locked) && st.pass.is_empty();
        }
        !cfg.wireguard_sealed.is_empty() && st.unlocked.is_none()
    }

    pub fn unlock(&self, cfg: &Config, pass: &str) -> Unlock {
        // One password should open them all, but keys come from elsewhere too.
        // Each try is slow by design, so not for a drive full of them.
        let mut r = None;
        for k in self.keys().iter().filter(|k| k.locked).take(4) {
            match self.open_key(k, pass) {
                Ok(_) => {
                    let mut st = self.st.lock().unwrap();
                    (st.pass, st.given) = (pass.into(), pass.into());
                    return Unlock::Yes;
                }
                Err(e) => r = r.or(Some(e)),
            }
        }
        if let Some(e) = r {
            return e;
        }
        match unseal(&cfg.wireguard_sealed, pass) {
            Ok(c) => {
                let mut st = self.st.lock().unwrap();
                (st.unlocked, st.given) = (Some(c), pass.into());
                Unlock::Yes
            }
            Err(e) => e,
        }
    }

    /// Keeps c as the unlocked tunnel: setup has it in the clear just before
    /// sealing it, so nr need not ask for the password it was just given.
    pub fn remember(&self, c: &WireGuard) {
        self.st.lock().unwrap().unlocked = Some(c.clone());
    }

    /// One of the keys, to make more like it.
    pub fn open_any(&self) -> Result<WireGuard, String> {
        let pass = self.st.lock().unwrap().pass.clone();
        let ks = self.keys();
        self.open_key(ks.first().ok_or("no keys")?, &pass).map_err(|e| e.text())
    }

    /// Saves c, locked with pass. It never replaces one.
    fn add_key(&self, name: &str, c: &WireGuard, pass: &str) -> Result<(), String> {
        let text = seal(c, pass)? + "\n";
        let path = self.file(&format!("{name}.key"));
        let write = || {
            fs::create_dir_all(self.dir.join(DIR))?;
            let mut f = util::private(OpenOptions::new().write(true).create_new(true)).open(&path)?;
            f.write_all(text.as_bytes()).inspect_err(|_| {
                let _ = fs::remove_file(&path);
            })
        };
        write().map_err(|e| format!("{DIR}/{name}.key: {e}"))?;
        self.st.lock().unwrap().pass = pass.into();
        Ok(())
    }

    /// Encrypts the .conf files with pass and deletes them; how many. All
    /// keys have one password, so pass must open those already locked.
    pub fn lock_keys(&self, pass: &str) -> Result<usize, String> {
        let ks = self.keys();
        let mut seen: Vec<(String, String)> = vec![];
        for k in ks.iter().filter(|k| k.locked) {
            let c = self.open_key(k, pass).map_err(|e| match e {
                Unlock::WrongPassword => "that is not their password".into(),
                e => e.text(),
            })?;
            seen.push((c.private_key, k.name.clone()));
        }
        let mut n = 0;
        for k in &ks {
            let conf = self.file(&format!("{}.conf", k.name));
            if k.locked {
                // Its .conf is still there when an earlier lock was cut short.
                let _ = fs::remove_file(conf);
                continue;
            }
            let c = self.open_key(k, "").map_err(|e| e.text())?;
            if let Some((_, other)) = seen.iter().find(|(p, _)| *p == c.private_key) {
                return Err(format!("{} has the same key as {other}: each needs its own", k.name));
            }
            self.add_key(&k.name, &c, pass)?;
            seen.push((c.private_key, k.name.clone()));
            fs::remove_file(&conf).map_err(|e| format!("{}: {e}", conf.display()))?;
            n += 1;
        }
        Ok(n)
    }

    /// Gives all keys another password, those without one included. Each is
    /// opened before any is written.
    pub fn relock(&self, pass: &str) -> Result<(), String> {
        let old = self.st.lock().unwrap().pass.clone();
        let mut all = vec![];
        for k in self.keys() {
            let c = self.open_key(&k, &old).map_err(|e| match e {
                Unlock::WrongPassword => format!("key {} has another password; nothing changed", k.name),
                e => e.text(),
            })?;
            all.push((k.name, seal(&c, pass)? + "\n"));
        }
        for (name, text) in &all {
            let path = self.file(&format!("{name}.key"));
            util::write_private(&path, text.as_bytes()).map_err(|e| format!("{DIR}/{name}.key: {e}"))?;
            let _ = fs::remove_file(self.file(&format!("{name}.conf")));
        }
        if !all.is_empty() {
            self.st.lock().unwrap().pass = pass.into();
        }
        Ok(())
    }

    /// Makes n keys to the same home as like, their addresses from first on.
    /// What was made before an error is returned with it.
    pub fn new_keys(&self, like: &WireGuard, first: IpAddr, n: usize, pass: &str) -> (Vec<WireGuard>, Result<(), String>) {
        let mut have: Vec<String> = self.keys().into_iter().map(|k| k.name).collect();
        have.push(like.ip().replace(':', "-"));
        let (mut out, mut ip) = (vec![], Some(first));
        while out.len() < n {
            let Some(at) = ip else { return (out, Err("ran out of addresses".into())) };
            ip = match at {
                IpAddr::V4(a) => u32::from(a).checked_add(1).map(|a| IpAddr::V4(a.into())),
                IpAddr::V6(a) => u128::from(a).checked_add(1).map(|a| IpAddr::V6(a.into())),
            };
            let name = at.to_string().replace(':', "-");
            if have.contains(&name) {
                continue;
            }
            let c = WireGuard { private_key: wg::new_key(), address: at.to_string(), ..like.clone() };
            if let Err(e) = self.add_key(&name, &c, pass) {
                return (out, Err(e));
            }
            out.push(c);
        }
        (out, Ok(()))
    }

    /// Whether a tunnel is set at all.
    pub fn is_set(&self, cfg: &Config) -> bool {
        !self.keys().is_empty()
            || !cfg.wireguard_sealed.is_empty()
            || !cfg.wireguard_conf.is_empty()
            || self.dir.join(CONF).is_file()
            || cfg.wireguard.is_some()
    }

    /// Where p is for nr: ~ is home, a relative path is from nr's folder.
    pub fn path(&self, p: &str) -> PathBuf {
        self.dir.join(util::expand(p))
    }

    pub fn read_conf(&self, p: &str) -> Result<WireGuard, String> {
        let text = fs::read_to_string(self.path(p)).map_err(|e| format!("{p}: {e}"))?;
        wg::parse_conf(&text).map_err(|e| format!("{p}: {e}"))
    }

    /// The tunnel used when there are no keys to borrow, and where it is from.
    pub fn source(&self, cfg: &Config) -> Result<Option<(WireGuard, String)>, String> {
        if !cfg.wireguard_sealed.is_empty() {
            let c = self.st.lock().unwrap().unlocked.clone().ok_or(LOCKED)?;
            return Ok(Some((c, "nr.json, sealed".into())));
        }
        let conf = match cfg.wireguard_conf.as_str() {
            "" if self.dir.join(CONF).is_file() => CONF,
            p => p,
        };
        if !conf.is_empty() {
            return Ok(Some((self.read_conf(conf)?, self.path(conf).display().to_string())));
        }
        Ok(cfg.wireguard.clone().map(|c| (c, "nr.json".into())))
    }

    pub fn up(&self, cfg: &Config, say: &dyn Fn(&str)) -> Result<(), String> {
        self.down();
        if !self.keys().is_empty() {
            return self.up_key(say);
        }
        let (c, from) = self.source(cfg)?.ok_or("no tunnel set: put a wg.conf next to nr, or /wg use <file.conf>")?;
        self.start(c, from, None)
    }

    pub fn up_with(&self, c: &WireGuard, from: &str) -> Result<(), String> {
        self.down();
        self.start(c.clone(), from.into(), None)
    }

    /// The tunnel in a word or two, for a status line; "" when none is set.
    pub fn short(&self, cfg: &Config) -> &'static str {
        if self.tunnel().is_some() {
            "WG up"
        } else if self.locked(cfg) {
            "WG locked"
        } else if self.is_set(cfg) {
            "WG down"
        } else {
            ""
        }
    }

    fn start(&self, conf: WireGuard, from: String, lease: Option<Lease>) -> Result<(), String> {
        let tunnel = match Tunnel::up(&conf) {
            Ok(t) => Arc::new(t),
            Err(e) => {
                if let Some(l) = lease {
                    l.release();
                }
                return Err(e);
            }
        };
        let lease = lease.map(|l| {
            let (tx, rx) = mpsc::channel();
            let (m, held) = (self.clone(), l.clone());
            thread::spawn(move || m.hold(held, rx));
            (l, tx)
        });
        let mut st = self.st.lock().unwrap();
        st.why.clear();
        st.up = Some(Up { tunnel, conf, from, lease });
        Ok(())
    }

    /// Closes the tunnel and gives its key back.
    pub fn down(&self) {
        let up = {
            let mut st = self.st.lock().unwrap();
            st.why.clear();
            st.up.take()
        };
        if let Some(Up { lease: Some((l, stop)), .. }) = up {
            drop(stop);
            l.release();
        }
    }

    /// Why the tunnel went down by itself, if it did; one the user closed
    /// stays closed.
    pub fn fell(&self) -> Option<String> {
        let st = self.st.lock().unwrap();
        (st.up.is_none() && !st.why.is_empty()).then(|| st.why.clone())
    }

    /// Brings a tunnel that went down by itself up again, with another key if
    /// need be.
    pub fn revive(&self, cfg: &Config) -> Result<(), String> {
        let Some(why) = self.fell() else { return Ok(()) };
        self.up(cfg, &|_| {}).inspect_err(|_| self.st.lock().unwrap().why = why)
    }

    pub fn tunnel(&self) -> Option<Arc<Tunnel>> {
        self.st.lock().unwrap().up.as_ref().map(|u| u.tunnel.clone())
    }

    pub fn status(&self) -> String {
        let st = self.st.lock().unwrap();
        let Some(u) = &st.up else {
            return if st.why.is_empty() { "WireGuard down".into() } else { format!("WireGuard down: {}", st.why) };
        };
        let hs = match u.tunnel.last_handshake() {
            Some(d) => format!("last handshake {}s ago", d.as_secs()),
            None => "no handshake yet".into(),
        };
        format!(
            "WireGuard up: {} → {} (routes {}; from {}; {hs})",
            u.conf.address, u.conf.endpoint, u.conf.allowed_ips, util::short(u.from.as_ref())
        )
    }

    /// Borrows a free key and starts its tunnel.
    fn up_key(&self, say: &dyn Fn(&str)) -> Result<(), String> {
        let pass = self.st.lock().unwrap().pass.clone();
        let mut ks = self.keys();
        ks.retain(|k| !k.locked || !pass.is_empty());
        if ks.is_empty() {
            return Err(LOCKED.into());
        }
        let mut problem = None;
        if self.try_keys(&ks, &pass, &mut problem) {
            return Ok(());
        }
        if let Some(p) = problem {
            return Err(p);
        }
        say("All keys are in use. Checking whether a device left one behind; this takes a moment…");
        if self.try_keys(&self.abandoned(&ks), &pass, &mut problem) {
            return Ok(());
        }
        let by: Vec<String> = self.keys().into_iter().map(|k| k.by).filter(|b| !b.is_empty()).collect();
        Err(problem.unwrap_or_else(|| {
            format!("all {} keys are in use ({}): stop nr on one, or add keys with /wg keys new", ks.len(), by.join(", "))
        }))
    }

    fn try_keys(&self, ks: &[Key], pass: &str, problem: &mut Option<String>) -> bool {
        for k in ks {
            let lease = match Lease::take(self.file(&format!("{}.inuse", k.name))) {
                Ok(l) => l,
                Err(e) => {
                    if e.kind() != ErrorKind::AlreadyExists {
                        *problem = Some(format!("could not mark key {} as in use: {e}", k.name));
                    }
                    continue;
                }
            };
            let conf = match self.open_key(k, pass) {
                Ok(c) => c,
                Err(e) => {
                    lease.release();
                    *problem = Some(match e {
                        Unlock::Failed(e) => e,
                        _ => format!("key {} has another password", k.name),
                    });
                    continue;
                }
            };
            match self.start(conf, format!("{DIR}, key {}", k.name), Some(lease)) {
                Ok(()) => return true,
                Err(e) => *problem = Some(e),
            }
        }
        false
    }

    /// Waits a few beats and clears the marks that did not change.
    fn abandoned(&self, ks: &[Key]) -> Vec<Key> {
        let mark = |k: &Key| fs::read(self.file(&format!("{}.inuse", k.name)));
        let was: Vec<_> = ks.iter().map(|k| mark(k).ok()).collect();
        if stop::sleep(self.beat * 4).is_err() {
            return vec![];
        }
        ks.iter()
            .zip(was)
            .filter(|(k, was)| match mark(k) {
                Err(e) => e.kind() == ErrorKind::NotFound,
                Ok(now) => Some(now) == *was && fs::remove_file(self.file(&format!("{}.inuse", k.name))).is_ok(),
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Changes the mark every beat, until the key is given back or lost.
    fn hold(&self, mut l: Lease, stop: mpsc::Receiver<()>) {
        while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(self.beat) {
            match l.mine() {
                Err(_) => {} // the share is away for a moment
                Ok(true) => {
                    l.n += 1;
                    // Not created: it may just have been taken.
                    if let Ok(mut f) = OpenOptions::new().write(true).open(&l.path) {
                        let _ = f.write_all(l.text().as_bytes());
                    }
                }
                Ok(false) => {
                    let mut st = self.st.lock().unwrap();
                    if st.up.as_ref().is_some_and(|u| u.lease.as_ref().is_some_and(|(have, _)| have.id == l.id)) {
                        st.up = None;
                        st.why = "another device took its key while this one was away; /wg up borrows another".into();
                    }
                    return;
                }
            }
        }
    }
}

const LOCKED: &str = "the tunnel is locked: give its password (/wg up)";

/// Encrypts a tunnel with pass.
pub fn seal(c: &WireGuard, pass: &str) -> Result<String, String> {
    vault::seal(c.to_json().to_string().as_bytes(), pass).map_err(|e| e.to_string())
}

fn unseal(sealed: &str, pass: &str) -> Result<WireGuard, Unlock> {
    let b = vault::open(sealed, pass).map_err(|e| match e {
        vault::Error::WrongPassword => Unlock::WrongPassword,
        e => Unlock::Failed(e.to_string()),
    })?;
    serde_json::from_slice(&b).map(|v| WireGuard::from_json(&v)).map_err(|e| Unlock::Failed(e.to_string()))
}

fn hostname() -> String {
    #[cfg(unix)]
    let h = {
        let mut b = [0u8; 256];
        unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len() - 1) };
        String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(&[])).into_owned()
    };
    #[cfg(windows)]
    let h = std::env::var("COMPUTERNAME").unwrap_or_default();
    h.trim_end_matches(".local").to_string()
}

/// A key this device has borrowed.
#[derive(Clone)]
struct Lease {
    path: PathBuf,
    id: String,
    host: String,
    n: u64,
}

impl Lease {
    fn take(path: PathBuf) -> io::Result<Lease> {
        let id = util::hex(&wg::random::<8>());
        let l = Lease { path, id, host: hostname(), n: 0 };
        let r = util::private(OpenOptions::new().write(true).create_new(true)).open(&l.path)?.write_all(l.text().as_bytes());
        if r.is_err() {
            let _ = fs::remove_file(&l.path);
        }
        r.map(|_| l)
    }

    /// Always as long as before, so a reader never sees half of it.
    fn text(&self) -> String {
        format!("{} {:010}\n{}\n", self.id, self.n, self.host)
    }

    /// Whether the mark is still this device's; an error when it can't be
    /// read just now.
    fn mine(&self) -> io::Result<bool> {
        match fs::read_to_string(&self.path) {
            Ok(s) => Ok(s.starts_with(&format!("{} ", self.id))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn release(&self) {
        if let Ok(true) = self.mine() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> Manager {
        let d = std::env::temp_dir().join(format!("nr-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join(DIR)).unwrap();
        let mut m = Manager::new(&d);
        m.beat = Duration::from_millis(250); // a slow machine must keep up with it
        for (n, fill) in [("a", "A"), ("b", "B")] {
            let k = |c: &str| c.repeat(42) + "A=";
            let conf = format!(
                "[Interface]\nPrivateKey = {}\nAddress = 10.9.0.2\n[Peer]\nPublicKey = {}\nEndpoint = 127.0.0.1:9\nAllowedIPs = 10.9.0.0/24\n",
                k(fill), k("C")
            );
            fs::write(m.file(&format!("{n}.conf")), conf).unwrap();
        }
        m
    }

    fn up(m: &Manager) -> Result<(), String> {
        m.up(&Config::default(), &|_| {})
    }

    #[test]
    fn each_device_borrows_its_own_key_and_gives_it_back() {
        let one = folder("share");
        let mut two = Manager::new(&one.dir);
        two.beat = one.beat;
        up(&one).unwrap();
        up(&two).unwrap();
        assert!(one.status().contains("key a") && two.status().contains("key b"));
        assert!(one.keys().iter().all(|k| !k.by.is_empty()));
        let mut three = Manager::new(&one.dir);
        three.beat = one.beat;
        assert!(up(&three).unwrap_err().contains("all 2 keys are in use"), "both are still held");
        one.down();
        up(&three).unwrap();
        two.down();
        three.down();
        assert!(one.keys().iter().all(|k| k.by.is_empty()));
    }

    #[test]
    fn locking_and_making_keys() {
        let m = folder("lock");
        assert_eq!(m.lock_keys("correct horse"), Ok(2));
        let left: Vec<_> = fs::read_dir(m.dir.join(DIR)).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.len() == 2 && left.iter().all(|f| f.to_string_lossy().ends_with(".key")), "{left:?}");
        assert!(m.lock_keys("wrong").unwrap_err().contains("not their password"));
        let like = m.open_any().unwrap();
        let (made, r) = m.new_keys(&like, "10.9.0.1".parse().unwrap(), 2, "correct horse");
        r.unwrap();
        assert_eq!(made.iter().map(|c| c.ip()).collect::<Vec<_>>(), ["10.9.0.1", "10.9.0.3"], "10.9.0.2 is taken");
        // Another device: locked until the password is given.
        let two = Manager::new(&m.dir);
        assert!(two.locked(&Config::default()) && up(&two).is_err());
        assert!(matches!(two.unlock(&Config::default(), "wrong"), Unlock::WrongPassword));
        assert!(matches!(two.unlock(&Config::default(), "correct horse"), Unlock::Yes));
        up(&two).unwrap();
        two.down();
        // The same key twice would cut two devices off each other.
        let c = |k: &WireGuard| format!("[Interface]\nPrivateKey={}\nAddress=10.9.0.8\n[Peer]\nPublicKey={}\nEndpoint=h:1\nAllowedIPs=10.9.0.0/24\n", k.private_key, k.peer_public_key);
        fs::write(m.file("copy.conf"), c(&made[0])).unwrap();
        assert!(m.lock_keys("correct horse").unwrap_err().contains("same key"));
    }

    #[test]
    fn a_mark_left_behind_is_taken_over() {
        let _g = crate::tests::alone(); // a stopped turn ends the wait for it
        let m = folder("left");
        for n in ["a", "b"] {
            fs::write(m.file(&format!("{n}.inuse")), "0011223344556677 0000000003\nold-laptop\n").unwrap();
        }
        up(&m).unwrap();
        m.down();
    }

    #[test]
    fn a_key_taken_by_another_device_is_let_go() {
        let _g = crate::tests::alone();
        let m = folder("lost");
        up(&m).unwrap();
        let mark = "ffffffffffffffff 0000000001\nother\n";
        fs::write(m.file("a.inuse"), mark).unwrap();
        for _ in 0..200 {
            if m.tunnel().is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(m.tunnel().is_none() && m.status().contains("another device took its key"));
        assert_eq!(fs::read_to_string(m.file("a.inuse")).unwrap(), mark, "the other device's mark stays");
        // A run that waits for the tunnel gets it back with another key.
        assert!(m.fell().is_some_and(|why| why.contains("took its key")));
        m.revive(&Config::default()).unwrap();
        assert!(m.status().contains("key b") && m.fell().is_none(), "{}", m.status());
        // One turned off by the user stays off.
        m.down();
        m.revive(&Config::default()).unwrap();
        assert!(m.tunnel().is_none() && m.fell().is_none());
    }
}
