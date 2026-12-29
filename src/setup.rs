//! The questions: nr's first run, the tunnel, its password, and keys for
//! several devices.

use crate::{
    config::{Config, Model, Server, WireGuard},
    http,
    keys::{Manager, Unlock},
    llm::{Client, Error, Message, Opts, Reply},
    safe, stop,
    ui::{ask, pick, secret, yes, Ui},
    util, wg,
};
use std::{fs, path::Path, time::Duration};

type R<T> = Result<T, String>;

/// Where the usual servers listen: Ollama, LM Studio, llama.cpp.
const LOCAL: [&str; 3] = ["http://127.0.0.1:11434/v1", "http://127.0.0.1:1234/v1", "http://127.0.0.1:8080/v1"];

const MIN_PASSWORD: usize = 8;

/// Adds the scheme and /v1 when they were left off.
pub fn normalize(raw: &str) -> R<String> {
    let s = raw.trim().trim_end_matches('/');
    let s = if s.contains("://") { s.to_string() } else { format!("http://{s}") };
    http::parse_url(&s)?;
    Ok(if s.ends_with("/v1") { s } else { format!("{s}/v1") })
}

/// Asks everything a first run needs and returns the config to save.
pub fn run(ui: &dyn Ui, mgr: &Manager) -> R<Config> {
    let mut cfg = Config { terse: true, ..Default::default() };
    let mut up = false;
    if !mgr.keys().is_empty() {
        match with_key(ui, mgr, &cfg) {
            Ok(Some(s)) => {
                cfg.worker = pick_shared(ui, mgr, &s)?;
                cfg.servers.push(s);
                return Ok(cfg);
            }
            Ok(None) => up = true,
            Err(e) => ui.say(&format!("  {e}")),
        }
    }
    ui.title("nr setup");
    ui.hint("Point it at a model server of your own (OpenAI-compatible): on this machine, your network, or behind WireGuard.");
    if up {
        ui.say("  tunnel up; give the server's tunnel address next, e.g. 10.0.0.1:11434");
    } else if let Some((w, src)) = wireguard(ui, None)? {
        mgr.remember(&w);
        mgr.up_with(&w, "setup").map_err(|e| format!("start WireGuard: {e}"))?;
        protect(ui, mgr, &mut cfg, &w, src.as_deref())?;
        ui.say("  tunnel up; give the server's tunnel address next, e.g. 10.0.0.1:11434");
    }
    let found = running_here();
    if !found.is_empty() {
        ui.say(&format!("Found running here: {}", found.join(", ")));
    }
    cfg.worker = add_server(ui, &mut cfg, mgr, "Model server URL", found.first().unwrap_or(&""), "worker")?;
    if yes(ui, "Add a stronger model to consult when stuck?", false)? {
        let r = if yes(ui, "On the same server?", true)? {
            pick_model(ui, mgr, &cfg.servers[0], "consult")
        } else {
            add_server(ui, &mut cfg, mgr, "Consult server URL", "", "consult")
        };
        match r {
            Ok(m) => cfg.consult = Some(m),
            Err(e) => ui.say(&format!("  consult skipped: {e}")),
        }
    }
    Ok(cfg)
}

/// The usual model servers that answer on this machine.
pub fn running_here() -> Vec<&'static str> {
    let answers = |u: &&str| {
        let s = Server { base_url: u.to_string(), ..Default::default() };
        let r = stop::within(Duration::from_secs(1), || Client { server: &s, tunnel: None }.models());
        matches!(r, Ok(_) | Err(Error::Refused(401 | 403, ..))) // one that wants a key is one too
    };
    LOCAL.into_iter().filter(answers).collect()
}

/// The first run with a key on the drive: opens it and brings its tunnel up.
/// Gives the model server it is for, when it names one.
fn with_key(ui: &dyn Ui, mgr: &Manager, cfg: &Config) -> R<Option<Server>> {
    let names: Vec<String> = mgr.keys().into_iter().map(|k| k.name).collect();
    ui.title(&format!("nr setup: found {} {}", if names.len() == 1 { "a key," } else { "keys," }, names.join(", ")));
    ui.hint("It opens a tunnel to the machine your model runs on. Only nr uses it; the rest of this computer stays as it is.");
    if mgr.locked(cfg) && !unlock(ui, mgr, cfg) {
        return Err("going on without the key".into());
    }
    mgr.up(cfg, &|s| ui.say(s))?;
    let s = mgr.server();
    if let Some(t) = mgr.tunnel() {
        t.wait_handshake(Duration::from_secs(5));
        if t.last_handshake().is_some() {
            ui.say("✓ connected");
        }
    }
    Ok(s)
}

/// Has a model picked on the server a key is for, which may be off just now.
fn pick_shared(ui: &dyn Ui, mgr: &Manager, s: &Server) -> R<Model> {
    loop {
        match pick_model(ui, mgr, s, "chat") {
            Ok(m) => return Ok(m),
            Err(e) => ui.say(&format!("✗ {e}")),
        }
        ui.hint("On the machine with the model, nr share shows whether it and the relay are running.");
        if !yes(ui, "Try again?", true)? {
            return Err("no model yet; start nr again once it answers".into());
        }
    }
}

fn add_server(ui: &dyn Ui, cfg: &mut Config, mgr: &Manager, q: &str, def: &str, role: &str) -> R<Model> {
    for _ in 0..3 {
        let base_url = match normalize(&ask(ui, q, def)?) {
            Ok(u) => u,
            Err(e) => {
                ui.say(&format!("  {e}"));
                continue;
            }
        };
        let key = secret(ui, "API key (blank for none)")?.trim().to_string();
        let name = ask(ui, "Name for this server", &format!("server{}", cfg.servers.len() + 1))?;
        let s = Server { name, base_url, key };
        match pick_model(ui, mgr, &s, role) {
            Ok(m) => {
                cfg.servers.push(s);
                return Ok(m);
            }
            Err(e) => ui.say(&format!("  {e}")),
        }
    }
    Err(format!("no working {role} server after 3 tries"))
}

fn pick_model(ui: &dyn Ui, mgr: &Manager, s: &Server, role: &str) -> R<Model> {
    let c = Client { server: s, tunnel: mgr.tunnel() };
    let ids = stop::within(Duration::from_secs(15), || c.models()).map_err(|e| format!("could not list models at {}: {e}", s.base_url))?;
    if ids.is_empty() {
        return Err(format!("{} has no models", s.base_url));
    }
    let i = pick(ui, &format!("Model for {role}"), &ids).ok_or("no model picked")?;
    ui.say(&format!("  checking {} (a remote model may take a while to load)…", ids[i]));
    check(ui, &c, &ids[i])
}

/// Proves id answers, finds whether it can call tools, and asks its context
/// window. A model without tools still works, for chat only.
pub fn check(ui: &dyn Ui, c: &Client, id: &str) -> R<Model> {
    let o = Opts { max_tokens: 1, ..Default::default() };
    c.stream(id, &[Message::new("user", "Say ok.")], &o, &mut Reply::default(), |_| {}).map_err(|e| format!("{id} did not answer: {e}"))?;
    let tools = match c.supports_tools(id) {
        Ok(true) => {
            ui.say("  ok, tool calling works");
            true
        }
        Ok(false) => {
            ui.say("  ok, but this model does not call tools: it can chat, not read, edit or run things");
            false
        }
        Err(e) => {
            ui.say(&format!("  could not check tool calling ({e}): chat only"));
            false
        }
    };
    let n = ask(ui, "Context window in tokens", &crate::config::DEFAULT_CONTEXT.to_string())?;
    Ok(Model { server: c.server.name.clone(), id: id.into(), tools, context: n.parse().unwrap_or(0) })
}

/// Asks how this machine reaches the model server through a tunnel: import a
/// client config made at home, or make new keys and show the peer block to
/// add there. None is no tunnel; the text is the .conf it came from, if any.
pub fn wireguard(ui: &dyn Ui, cur: Option<&WireGuard>) -> R<Option<(WireGuard, Option<String>)>> {
    if let Some(c) = cur {
        ui.say(&format!("WireGuard is set: {} → {} ({})", c.address, c.endpoint, c.allowed_ips));
    }
    if !yes(ui, "Reach your model server through WireGuard, from inside nr?", cur.is_some())? {
        return Ok(None);
    }
    if let Some(c) = cur {
        if !yes(ui, "Change it?", false)? {
            return Ok(Some((c.clone(), None)));
        }
    }
    ui.say("nr runs the tunnel itself: no admin rights, no VPN app, only nr's traffic uses it.");
    let path = ask(ui, "Path to a WireGuard client config (.conf) for this machine, or Enter to make new keys", "")?;
    if !path.is_empty() {
        let p = util::expand(&path);
        let c = fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|t| wg::parse_conf(&t)).map_err(|e| format!("{path}: {e}"))?;
        ui.say(&format!("  imported: {} → {}", c.address, c.endpoint));
        return Ok(Some((c, Some(p.display().to_string()))));
    }
    let c = WireGuard {
        private_key: wg::new_key(),
        address: ask(ui, "This machine's tunnel IP (unused in your WireGuard network)", "10.0.0.5")?,
        peer_public_key: ask(ui, "Home machine's public key (wg show <iface> public-key)", "")?,
        endpoint: ask(ui, "Home machine's address and port, as reached from the internet (host:port)", "")?,
        allowed_ips: ask(ui, "Addresses to reach through the tunnel", "10.0.0.0/24")?,
        dns: ask(ui, "DNS server inside the tunnel (blank for none)", "")?,
        ..Default::default()
    };
    if c.peer_public_key.is_empty() || c.endpoint.is_empty() {
        return Err("the home machine's public key and endpoint are needed".into());
    }
    wg::public(&c.peer_public_key).map_err(|e| format!("the home machine's public key: {e}"))?;
    ui.say(&format!(
        "\nThis machine's public key: {}\nAdd this to the home machine's WireGuard config and reload it\n\
         (e.g. wg syncconf wg0 <(wg-quick strip wg0), or restart the WireGuard app):\n\n{}",
        wg::public(&c.private_key)?,
        wg::peer_block(&c)
    ));
    ask(ui, "Press Enter when it is added", "")?;
    Ok(Some((c, None)))
}

/// Asks for a password twice; None when the user gives up, by Enter for
/// what none says.
pub fn new_password(ui: &dyn Ui, none: &str) -> R<Option<String>> {
    for _ in 0..3 {
        let p = secret(ui, &format!("New password ({MIN_PASSWORD}+ characters; Enter {none})"))?;
        if p.is_empty() {
            return Ok(None);
        }
        if p.len() < MIN_PASSWORD {
            ui.say(&format!("  too short: at least {MIN_PASSWORD} characters"));
        } else if secret(ui, "Same password again")? != p {
            ui.say("  they differ; again");
        } else {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

/// Asks for the password of what nr keeps in dir, and opens it.
pub fn open_safe(ui: &dyn Ui, dir: &Path) -> R<String> {
    for left in (0..3).rev() {
        let p = secret(ui, "Password")?;
        if p.is_empty() {
            return Err("the settings and chats here are locked: nr needs their password".into());
        }
        if safe::open(dir, &p)? {
            lock_files(ui, dir);
            return Ok(p);
        }
        if left > 0 {
            ui.say("  wrong password");
        }
    }
    Err("wrong password three times. A lost one can't be recovered: nr in a new folder starts afresh".into())
}

/// Locks what is still readable in dir, which is open, and says so.
fn lock_files(ui: &dyn Ui, dir: &Path) {
    let (n, wrong) = safe::lock_rest(dir);
    if n > 0 {
        ui.say(&format!("  {n} file{} from before locked too", if n == 1 { "" } else { "s" }));
    }
    wrong.iter().for_each(|e| ui.say(&format!("nr: {e}")));
}

/// Locks everything nr keeps next to itself with pass, or gives it that as
/// another password.
pub fn set_password(ui: &dyn Ui, mgr: &Manager, pass: &str) -> R<()> {
    let dir = mgr.dir();
    if safe::exists(dir) {
        safe::change(dir, pass)?;
    } else {
        safe::create(dir, pass)?;
    }
    mgr.give(pass);
    ui.say("✓ Locked: settings, chats and keys here open with this password only. A lost one can't be recovered.");
    lock_files(ui, dir);
    Ok(())
}

/// A first run with nothing locked yet: offers a password for all of it.
pub fn first_password(ui: &dyn Ui, mgr: &Manager) -> R<()> {
    ui.title("A password for what nr saves here");
    ui.hint("It locks your settings, chats and keys, so that no one who finds this drive can read them.\nnr asks for it at each start.");
    match new_password(ui, "for none")? {
        Some(p) => set_password(ui, mgr, &p),
        None => {
            ui.say("  not locked; /lock does it later");
            Ok(())
        }
    }
}

/// The password that opened the tunnel locks the rest too, if nothing does.
pub fn lock_rest(ui: &dyn Ui, mgr: &Manager) {
    let Some(p) = mgr.given().filter(|_| !safe::exists(mgr.dir())) else { return };
    if let Err(e) = set_password(ui, mgr, &p) {
        ui.say(&format!("nr: settings and chats are not locked: {e}"));
    }
}

/// Asks for the tunnel's password, three times at most. An empty one skips
/// it, and the tunnel stays down.
pub fn unlock(ui: &dyn Ui, mgr: &Manager, cfg: &Config) -> bool {
    for left in (0..3).rev() {
        let p = secret(ui, "Tunnel password (Enter to go without the tunnel)").unwrap_or_default();
        if p.is_empty() {
            return false;
        }
        match mgr.unlock(cfg, &p) {
            Unlock::Yes => return true,
            Unlock::WrongPassword if left > 0 => ui.say("  wrong password"),
            Unlock::WrongPassword => ui.say("  wrong password three times"),
            Unlock::Failed(e) => {
                ui.say(&format!("  {e}"));
                return false;
            }
        }
    }
    false
}

/// Puts tunnel w in cfg, which is locked with everything else once there is
/// a password: offers one if not. The plain .conf at src can go then.
pub fn protect(ui: &dyn Ui, mgr: &Manager, cfg: &mut Config, w: &WireGuard, src: Option<&str>) -> R<()> {
    (cfg.wireguard, cfg.wireguard_sealed, cfg.wireguard_conf) = (Some(w.clone()), String::new(), String::new());
    if !safe::exists(mgr.dir()) {
        ui.say("The tunnel's private key lets anyone holding it into your network.");
        if yes(ui, "Lock it, and all else nr saves here, with a password asked at each start?", true)? {
            match new_password(ui, "to cancel")? {
                Some(p) => set_password(ui, mgr, &p)?,
                None => ui.say("  no password set; the key stays readable in nr.json"),
            }
        }
    }
    if safe::exists(mgr.dir()) {
        delete_plain(ui, src)?;
    }
    Ok(())
}

/// Offers to delete the plain .conf of a tunnel that is locked now.
pub fn delete_plain(ui: &dyn Ui, src: Option<&str>) -> R<()> {
    if let Some(src) = src.filter(|s| Path::new(s).is_file()) {
        if yes(ui, &format!("The tunnel is locked now. Delete the plain copy {src}?"), true)? {
            match fs::remove_file(src) {
                Ok(()) => ui.say("  deleted"),
                Err(e) => ui.say(&format!("  could not delete it: {e}")),
            }
        }
    }
    Ok(())
}

/// The one password all keys have: asked for when some are locked already,
/// else the one everything here has, or chosen now.
fn keys_password(ui: &dyn Ui, mgr: &Manager) -> R<Option<String>> {
    if mgr.keys().iter().any(|k| k.locked) {
        return Ok(Some(secret(ui, "Password of the keys already there")?).filter(|p| !p.is_empty()));
    }
    match mgr.given() {
        Some(p) => Ok(Some(p)),
        None => new_password(ui, "to cancel"),
    }
}

/// Shows the keys devices borrow, and offers to lock those that are not.
pub fn list_keys(ui: &dyn Ui, mgr: &Manager) -> R<()> {
    let ks = mgr.keys();
    if ks.is_empty() {
        ui.say(&format!(
            "No keys to borrow yet. /wg keys new <how many> makes them, or put a .conf for each device, every one \
             with its own key and address, in {} next to nr.",
            crate::keys::DIR
        ));
        return Ok(());
    }
    for k in &ks {
        let by = if k.by.is_empty() { "free".into() } else { format!("in use by {}", k.by) };
        ui.say(&format!("  {}: {by}{}", k.name, if k.locked { "" } else { ", not locked" }));
    }
    let open = ks.iter().filter(|k| !k.locked).count();
    if open == 0 {
        return Ok(());
    }
    ui.say(&format!("{open} can be read by anyone who opens this folder. A password locks them."));
    let pass = keys_password(ui, mgr)?.ok_or("not locked")?;
    let n = mgr.lock_keys(&pass)?;
    ui.say(&format!("  {n} locked, the plain files deleted"));
    Ok(())
}

/// Makes count keys to the same home as like, and shows what to add there.
pub fn more_keys(ui: &dyn Ui, mgr: &Manager, like: &WireGuard, count: &str) -> R<()> {
    if like.server.is_some() {
        return Err("these keys come from nr share: make more on the machine with the model, with nr share key <name>".into());
    }
    let n = count.parse().ok().filter(|n| (1..=50).contains(n)).ok_or("usage: /wg keys new <how many, up to 50>")?;
    let q = format!("First tunnel IP for them; the next ones follow. None may be used at home already ({} is)", like.ip());
    let first = ask(ui, &q, "")?;
    let first = first.parse().map_err(|_| format!("{first:?} is not an IP address; nothing made"))?;
    let pass = keys_password(ui, mgr)?.ok_or("no password; nothing made")?;
    mgr.lock_keys(&pass).map_err(|e| format!("{e}; nothing made"))?; // one password for all: checked on what is there
    let (made, r) = mgr.new_keys(like, first, n, &pass);
    if !made.is_empty() {
        let blocks: Vec<String> = made.iter().map(wg::peer_block).collect();
        ui.say(&format!(
            "{} made and locked. Add this to the home machine's WireGuard config, keeping what is there, and reload it:\n\n{}",
            made.len(),
            blocks.join("\n")
        ));
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_as_people_type_them() {
        assert_eq!(normalize(" 10.0.0.1:11434/ ").unwrap(), "http://10.0.0.1:11434/v1");
        assert_eq!(normalize("http://rig:8080/v1").unwrap(), "http://rig:8080/v1");
        assert_eq!(normalize("http://rig/api").unwrap(), "http://rig/api/v1");
        assert!(normalize("").is_err());
        assert!(normalize("https://api.example.com").unwrap_err().contains("no HTTPS"));
    }
}
