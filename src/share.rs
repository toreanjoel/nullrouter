//! nr share: lets your devices reach the model on this machine from anywhere.
//!
//! It is the other end of nr's tunnel. Each device has a key of its own, made
//! here and kept only on the device, and reaches one thing with it: the model
//! server set here, at http://10.77.0.1 inside the tunnel. That server may
//! listen on 127.0.0.1 alone. With a relay (see relay.rs) no port is opened
//! on this side.

use crate::{
    config::{Server, WireGuard},
    http, keys,
    llm::{self, Client},
    net,
    relay::{own_address, Code, Door, Got, PORT},
    service::{self, Running},
    setup, stop,
    ui::{ask, secret, yes, Ui},
    util, vault,
    wg::{self, Conn, Device, Host},
};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, ToSocketAddrs, UdpSocket},
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

type R<T> = Result<T, String>;

pub const FILE: &str = "share.json";
/// Where new keys go, until they are copied to a drive.
const KEYS: &str = "keys";
/// The model's address for every device, whatever it is on this side.
const INSIDE: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
const NAME: &str = "rig";

pub const USAGE: &str = "nr share: lets your devices reach the model on this machine from anywhere

  nr share                     start it; the first time it asks what it needs
  nr share key <name>...       make a key for a device or a drive, locked with a password
    -to <folder>                 put it there, such as a flash drive
    -conf                        for the WireGuard app instead of nr; not locked
  nr share keys                list the keys
  nr share remove <name>       a key stops working at once
  nr share model [address]     share another model server
  nr share relay [code]        use another relay
  nr share install             keep it running, after you log out and after a restart
  nr share uninstall           undo that";

#[derive(Clone, PartialEq)]
struct Share {
    private_key: String,
    relay: Option<Code>,
    endpoint: String, // where devices find this machine without a relay
    port: u16,
    model: Server,
    devices: Vec<Device>,
}

impl Share {
    fn load(dir: &Path) -> R<Option<Share>> {
        let path = dir.join(FILE);
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", util::short(&path))),
        };
        Share::read(&text).map(Some).ok_or_else(|| format!("{} is damaged", util::short(&path)))
    }

    fn read(text: &str) -> Option<Share> {
        let v: Value = serde_json::from_str(text).ok()?;
        let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
        let device = |d: &Value| Some(Device { name: s(d, "name"), public_key: s(d, "public_key"), ip: s(d, "address").parse().ok()? });
        Some(Share {
            private_key: Some(s(&v, "private_key")).filter(|k| wg::public(k).is_ok())?,
            relay: match s(&v, "relay").as_str() {
                "" => None,
                c => Some(Code::read(c).ok()?),
            },
            endpoint: s(&v, "endpoint"),
            port: v["port"].as_u64()?.try_into().ok()?,
            model: Server { name: NAME.into(), base_url: s(&v, "model"), key: s(&v, "model_key") },
            devices: v["devices"].as_array()?.iter().map(device).collect::<Option<_>>()?,
        })
    }

    fn save(&self, dir: &Path) -> R<()> {
        let devices: Vec<Value> =
            self.devices.iter().map(|d| json!({"name": d.name, "public_key": d.public_key, "address": d.ip.to_string()})).collect();
        let v = json!({
            "private_key": self.private_key,
            "relay": self.relay.as_ref().map(Code::text).unwrap_or_default(),
            "endpoint": self.endpoint, "port": self.port,
            "model": self.model.base_url, "model_key": self.model.key,
            "devices": devices,
        });
        let path = dir.join(FILE);
        util::write_private(&path, format!("{v:#}\n").as_bytes()).map_err(|e| format!("{}: {e}", util::short(&path)))
    }

    /// Where devices send their packets.
    fn reached_at(&self) -> String {
        self.relay.as_ref().map_or_else(|| self.endpoint.clone(), Code::address)
    }

    /// A key for a new device; this side keeps only the public half.
    fn new_key(&mut self, name: &str) -> R<WireGuard> {
        let ip = (2..=254)
            .map(|n| Ipv4Addr::new(10, 77, 0, n))
            .find(|ip| self.devices.iter().all(|d| d.ip != *ip))
            .ok_or("there are 253 keys already; nr share remove <name> makes room")?;
        let private_key = wg::new_key();
        self.devices.push(Device { name: name.into(), public_key: wg::public(&private_key)?, ip });
        let path = http::parse_url(&self.model.base_url)?.path;
        Ok(WireGuard {
            private_key,
            address: format!("{ip}/32"),
            peer_public_key: wg::public(&self.private_key)?,
            endpoint: self.reached_at(),
            allowed_ips: format!("{INSIDE}/32"),
            dns: String::new(),
            mtu: wg::MTU,
            server: Some(Server { base_url: format!("http://{INSIDE}{path}"), ..self.model.clone() }),
        })
    }
}

/// nr share.
pub fn main(args: &[String], dir: &Path, ui: &dyn Ui) -> R<()> {
    let (mut words, mut to, mut conf) = (vec![], None, false);
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "-to" | "--to" => to = Some(util::expand(args.next().ok_or("-to needs a folder")?)),
            "-conf" | "--conf" => conf = true,
            "-h" | "-help" | "--help" | "help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => words.push(a.trim_start_matches('-')),
        }
    }
    let have = Share::load(dir)?;
    let need = || have.clone().ok_or("nothing is shared yet: run nr share first");
    match words[..] {
        [] => start(dir, have, ui),
        ["key", ref names @ ..] if !names.is_empty() => make_keys(ui, dir, &mut need()?, names, to.as_deref(), conf),
        ["keys"] => {
            let s = need()?;
            if s.devices.is_empty() {
                ui.say("No keys yet: nr share key laptop makes one.");
            }
            for d in &s.devices {
                ui.say(&format!("  {}  {}", d.ip, d.name));
            }
            Ok(())
        }
        ["remove", name] => {
            let mut s = need()?;
            let n = s.devices.len();
            s.devices.retain(|d| d.name != name);
            if s.devices.len() == n {
                return Err(format!("no key named {name}; nr share keys lists them"));
            }
            s.save(dir)?;
            ui.say(&format!("{name} can't connect any more."));
            Ok(())
        }
        ["model", ref url @ ..] if url.len() < 2 => {
            let mut s = need()?;
            s.model = model_server(ui, url.first().copied())?;
            s.save(dir)?;
            ui.say("Saved. The keys you made work with it as they are.");
            Ok(())
        }
        ["relay", ref code @ ..] if code.len() < 2 => {
            let mut s = need()?;
            let was = s.reached_at();
            way_in(ui, &mut s, code.first().copied())?;
            s.save(dir)?;
            ui.say("Saved.");
            if s.reached_at() != was && !s.devices.is_empty() {
                ui.say("The keys made before lead to the old address. Remove them and make new ones: nr share keys lists them.");
            }
            Ok(())
        }
        ["install"] => {
            need()?;
            service::add(ui, "share", dir)
        }
        ["uninstall"] => service::remove(ui, "share"),
        _ => Err(format!("I don't know: nr share {}\n\n{USAGE}", words.join(" "))),
    }
}

fn start(dir: &Path, have: Option<Share>, ui: &dyn Ui) -> R<()> {
    let mark = match Running::start(dir, "share")? {
        Ok(m) => m,
        Err(doing) => {
            ui.say(&format!("nr share is running already.\n{doing}"));
            ui.hint("nr share key <name> makes a key for another device. nr share help lists the rest.");
            return Ok(());
        }
    };
    let mark = match have {
        Some(_) => mark,
        None => {
            first(dir, ui)?;
            match service::offer(ui, "share", dir, mark)? {
                Some(m) => m,
                None => return Ok(()),
            }
        }
    };
    run(dir, mark, ui)
}

/// The questions of the first run.
fn first(dir: &Path, ui: &dyn Ui) -> R<()> {
    ui.title("nr share: use the model on this machine from anywhere");
    ui.hint("Your devices get a key each. A key reaches the model and nothing else here,\nand only your devices and this machine can read what passes between them.");
    let mut s = Share { private_key: wg::new_key(), relay: None, endpoint: String::new(), port: PORT, model: Server::default(), devices: vec![] };
    ui.title("\n1/4  The way in");
    ui.hint("A small server with a public address (a VPS) passes the encrypted traffic on,\nso you open nothing on your router. Run nr relay there: it prints a code to paste here.");
    way_in(ui, &mut s, None)?;
    ui.title("\n2/4  The model server");
    ui.hint("Ollama, LM Studio, llama.cpp, vLLM or any other that is OpenAI-compatible.\nOn this machine it can stay on 127.0.0.1: nr share is the only way in.");
    s.model = model_server(ui, None)?;
    s.save(dir)?;
    ui.title("\n3/4  A key for your laptop or flash drive");
    ui.hint("One key works on one device at a time. The password locks the file, so a lost\ndrive opens nothing. Keys that go on one drive need the same password.");
    let name = ask(ui, "Name for it", "laptop")?;
    if let Err(e) = make_keys(ui, dir, &mut s, &[&name], None, false) {
        ui.say(&format!("  {e}. nr share key <name> makes one later"));
    }
    ui.title("\n4/4  Start");
    Ok(())
}

/// Asks for the relay's code and tries it.
fn way_in(ui: &dyn Ui, s: &mut Share, given: Option<&str>) -> R<()> {
    for _ in 0..5 {
        let code = match given {
            Some(c) => c.to_string(),
            None => ask(ui, "Relay code (Enter for none, to use it on this network only)", "")?,
        };
        if code.is_empty() {
            let own = own_address().map(|a| a.to_string()).unwrap_or_default();
            let host = ask(ui, "This machine's address, as your devices reach it", &own)?;
            (s.relay, s.endpoint) = (None, Code { secret: [0; 16], host: crate::relay::check_host(&host)?, port: s.port }.address());
            ui.hint(&format!("From outside it works once your router forwards UDP port {} to this machine.", s.port));
            return Ok(());
        }
        let code = match Code::read(&code) {
            Ok(c) => c,
            Err(e) if given.is_none() => {
                ui.say(&format!("  {e}"));
                continue;
            }
            Err(e) => return Err(e),
        };
        ui.say("  asking the relay…");
        match try_relay(&code, &s.private_key) {
            Ok(()) => ui.say("✓ the relay answers"),
            Err(e) => {
                ui.say(&format!("✗ {e}"));
                ui.hint(&format!(
                    "Most often the port is closed. On the VPS, check that\n\
                     - nr relay is running, and this is its newest code (nr relay code)\n\
                     - UDP port {} is open in the provider's firewall, on its website: that is\n  \
                       another one than ufw or iptables on the server itself",
                    code.port
                ));
                if !yes(ui, "Use this code anyway? (n tries again)", false)? {
                    if given.is_some() {
                        return Err("nothing changed".into());
                    }
                    continue;
                }
            }
        }
        (s.relay, s.endpoint) = (Some(code), String::new());
        return Ok(());
    }
    Err("no relay after 5 tries".into())
}

fn resolve(code: &Code) -> R<SocketAddr> {
    let e = |why: String| format!("{}: {why}", code.host);
    (code.host.as_str(), code.port).to_socket_addrs().map_err(|x| e(x.to_string()))?.next().ok_or_else(|| e("no address".into()))
}

fn socket_for(to: SocketAddr) -> R<UdpSocket> {
    UdpSocket::bind(if to.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).map_err(|e| e.to_string())
}

/// Says hello to the relay and waits for its answer.
fn try_relay(code: &Code, private: &str) -> R<()> {
    let to = resolve(code)?;
    let udp = socket_for(to)?;
    let _ = udp.set_read_timeout(Some(Duration::from_millis(200)));
    let mut door = Door::new(code, to, wg::public_bytes(private)?);
    let (end, mut buf) = (Instant::now() + Duration::from_secs(6), [0; 2048]);
    while Instant::now() < end && !stop::leaving() {
        if let Some(p) = door.due() {
            udp.send_to(&p, to).map_err(|e| format!("can't send to the relay: {e}"))?;
        }
        if let Ok((n, _)) = udp.recv_from(&mut buf) {
            if let Got::Answer(p) = door.take(&buf[..n]) {
                let _ = udp.send_to(&p, to);
            }
        }
        if door.is_open() {
            return Ok(());
        }
    }
    Err("no answer from the relay".into())
}

/// Finds the model server and proves it answers.
fn model_server(ui: &dyn Ui, given: Option<&str>) -> R<Server> {
    let found = if given.is_none() { setup::running_here() } else { vec![] };
    if !found.is_empty() {
        ui.say(&format!("Found running here: {}", found.join(", ")));
    }
    let mut key = String::new();
    let mut last = given.map(String::from).or(found.first().map(|f| f.to_string())).unwrap_or_default();
    let mut asked = given.is_some();
    for _ in 0..6 {
        let url = if asked {
            last.clone()
        } else {
            ask(ui, if last.is_empty() { "Model server address, such as 127.0.0.1:8080" } else { "Model server address" }, &last)?
        };
        asked = false;
        let base_url = match setup::normalize(&url) {
            Ok(u) => {
                last = url;
                u
            }
            Err(e) => {
                ui.say(&format!("  {e}"));
                continue;
            }
        };
        let s = Server { name: NAME.into(), base_url, key: key.clone() };
        match stop::within(Duration::from_secs(10), || Client { server: &s, tunnel: None }.models()) {
            Ok(m) => {
                let some = m.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
                ui.say(&format!("✓ it answers: {} model{} ({some}{})", m.len(), if m.len() == 1 { "" } else { "s" }, if m.len() > 4 { ", …" } else { "" }));
                return Ok(s);
            }
            Err(llm::Error::Refused(401 | 403, ..)) => {
                ui.say("  it wants an API key; your devices get it with their own key");
                key = secret(ui, "API key of the model server")?.trim().into();
                asked = true;
            }
            Err(e) => {
                ui.say(&format!("✗ {e}"));
                if yes(ui, "Use it anyway? (n tries again)", false)? {
                    return Ok(s);
                }
            }
        }
    }
    Err("no model server after 6 tries".into())
}

fn make_keys(ui: &dyn Ui, dir: &Path, s: &mut Share, names: &[&str], to: Option<&Path>, conf: bool) -> R<()> {
    for (i, n) in names.iter().enumerate() {
        if n.is_empty() || n.len() > 40 || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("{n:?}: a name has letters, digits, - and _"));
        }
        if s.devices.iter().any(|d| d.name.eq_ignore_ascii_case(n)) || names[..i].contains(n) {
            return Err(format!("there is a key named {n} already: take another name, or nr share remove {n} first"));
        }
    }
    let folder = match to {
        Some(t) if !t.is_dir() => return Err(format!("{} is not a folder", util::short(t))),
        Some(t) => t.to_path_buf(),
        None => dir.join(KEYS),
    };
    let pass = if conf { None } else { Some(setup::new_password(ui, "to cancel")?.ok_or("no password, so no key")?) };
    let mut files = vec![];
    let r = (|| {
        fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", util::short(&folder)))?;
        if to.is_none() {
            util::keep_owner(&folder);
        }
        for n in names {
            let c = s.new_key(n)?;
            let (text, end) = match &pass {
                Some(p) => (keys::seal(&c, p)? + "\n", "key"),
                None => (wg::conf(&c), "conf"),
            };
            let path = folder.join(format!("{n}.{end}"));
            let mut f = util::private(OpenOptions::new().write(true).create_new(true))
                .open(&path)
                .map_err(|e| format!("{}: {e}", util::short(&path)))?;
            util::keep_owner(&path);
            files.push(path);
            f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        }
        s.save(dir)
    })();
    if let Err(e) = r {
        for f in files {
            let _ = fs::remove_file(f);
        }
        return Err(e);
    }
    for f in &files {
        ui.say(&format!("✓ {}", util::short(f)));
    }
    if conf {
        let path = http::parse_url(&s.model.base_url)?.path;
        ui.hint(&format!(
            "Import it in the WireGuard app; the model server is then http://{INSIDE}{path}\n\
             The file is not locked: whoever has it can use your model. Delete it once imported."
        ));
    } else {
        ui.hint(&format!(
            "{}Start nr there: it asks for the password and lists your models.{}",
            if to.is_some() { "Keep it next to nr on that drive. " } else { "Copy it to your flash drive, next to nr. " },
            if to.is_some() { "" } else { "\nThen delete it here. (nr share key <name> -to <folder> puts one there directly.)" }
        ));
    }
    Ok(())
}

/// Shares until nr is stopped. What the other commands change in share.json
/// counts at once.
fn run(dir: &Path, mut mark: Running, ui: &dyn Ui) -> R<()> {
    let path = dir.join(FILE);
    let mut text = String::new();
    while !stop::leaving() {
        let s = Share::load(dir)?.ok_or("share.json is gone")?;
        let Some(host) = bring_up(&s, &mut mark, ui)? else { break };
        serve(&host, s, &path, &mut text, &mut mark, ui);
    }
    Ok(())
}

/// Starts the tunnel's end here; None when nr is stopped meanwhile.
fn bring_up(s: &Share, mark: &mut Running, ui: &dyn Ui) -> R<Option<Host>> {
    let Some(code) = &s.relay else {
        let udp = UdpSocket::bind(("0.0.0.0", s.port)).map_err(|e| format!("UDP port {}: {e}", s.port))?;
        return Host::up(&s.private_key, INSIDE, 80, udp, None).map(Some);
    };
    let mut told = false;
    while !stop::leaving() {
        // Right after a start the network may not be there yet.
        match resolve(code) {
            Ok(to) => {
                let door = Door::new(code, to, wg::public_bytes(&s.private_key)?);
                return Host::up(&s.private_key, INSIDE, 80, socket_for(to)?, Some(door)).map(Some);
            }
            Err(e) if !told => {
                told = true;
                let t = format!("Can't find the relay ({e}). Trying on…");
                mark.note(&t);
                ui.say(&t);
            }
            Err(_) => {}
        }
        for _ in 0..50 {
            if !stop::leaving() {
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Ok(None)
}

/// Takes connections until nr is stopped or the tunnel has to be made anew.
fn serve(host: &Host, mut s: Share, path: &Path, text: &mut String, mark: &mut Running, ui: &dyn Ui) {
    let mut target = Arc::new(s.model.clone());
    let (mut looked, mut open, mut there, mut since) = (None::<Instant>, None, vec![], Instant::now());
    let (mut noted, mut told) = (String::new(), false);
    if let Err(e) = host.allow(&s.devices) {
        ui.say(&e);
    }
    if s.devices.is_empty() {
        ui.say("No device has a key yet: nr share key laptop, in another window, makes one.");
    }
    while !stop::leaving() {
        if let Some(c) = host.accept() {
            let to = target.clone();
            thread::spawn(move || pass(c, &to));
        }
        if looked.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            continue;
        }
        looked = Some(Instant::now());
        // The settings, when another nr share command changed them.
        if let Ok(now) = fs::read_to_string(path) {
            if now != *text {
                *text = now;
                if let Some(new) = Share::read(text) {
                    if (&new.relay, new.port, &new.private_key) != (&s.relay, s.port, &s.private_key) {
                        return;
                    }
                    if let Err(e) = host.allow(&new.devices) {
                        ui.say(&e);
                    }
                    target = Arc::new(new.model.clone());
                    s = new;
                }
            }
        }
        // The relay.
        let now = host.relayed();
        if now != open || since.elapsed() > Duration::from_secs(30) {
            if now == Some(false) && open.is_some() {
                if let Some(Ok(to)) = s.relay.as_ref().map(resolve) {
                    host.moved(to); // its name may lead elsewhere by now
                }
            }
            if now != open {
                match now {
                    Some(true) => ui.say("✓ Ready: your devices can connect through the relay. Ctrl-C stops it."),
                    Some(false) if open.is_some() => {
                        told = true;
                        ui.say("The relay doesn't answer any more. Trying on…");
                    }
                    Some(false) => {}
                    None => ui.say(&format!("✓ Ready: devices reach this machine at {}. Ctrl-C stops it.", s.endpoint)),
                }
            }
            if now == Some(false) && open == Some(false) && !told {
                ui.say("No answer from the relay yet. Is nr relay running there, and its UDP port open? Trying on…");
                told = true; // once: this may go to a log for days
            }
            told &= now == Some(false);
            (open, since) = (now, Instant::now());
        }
        // The devices.
        let now = host.connected();
        for d in now.iter().filter(|d| !there.contains(*d)) {
            ui.say(&format!("{d} is connected."));
        }
        there = now;
        let note = format!(
            "  relay:  {}\n  model:  {}\n  keys:   {}\n  active: {}",
            match open {
                Some(true) => "connected",
                Some(false) => "no answer",
                None => "none",
            },
            s.model.base_url,
            s.devices.len(),
            if there.is_empty() { "no device just now".into() } else { there.join(", ") }
        );
        if note != noted {
            mark.note(&note);
            noted = note;
        }
    }
}

/// Carries one connection of a device to the model server and back.
fn pass(c: Conn, to: &Server) {
    let dial = http::parse_url(&to.base_url).map_err(|_| ()).and_then(|u| net::private(&u.host, u.port).map_err(|_| ()));
    let c = Arc::new(c);
    let Ok(mut model) = dial else {
        let said = "nr share answers, but the model server on that machine does not. Is it running?";
        let _ = send_all(&c, format!("HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{said}", said.len()).as_bytes());
        // Taking the rest of the request lets the answer arrive before the end.
        let (end, mut b) = (Instant::now() + Duration::from_secs(5), [0; 4096]);
        while Instant::now() < end && matches!(c.recv(&mut b), Ok(1..)) {}
        c.finish();
        return;
    };
    let Ok(mut there) = model.try_clone() else { return };
    let from = c.clone();
    let up = thread::spawn(move || {
        let mut b = vec![0; 32 << 10];
        loop {
            match from.recv(&mut b) {
                Ok(0) => {
                    let _ = there.shutdown(Shutdown::Write);
                    return;
                }
                Ok(n) if there.write_all(&b[..n]).is_ok() => {}
                // The device is gone or stopped the reply: the model stops too.
                _ => {
                    let _ = there.shutdown(Shutdown::Both);
                    return;
                }
            }
        }
    });
    let mut b = vec![0; 32 << 10];
    while let Ok(n @ 1..) = model.read(&mut b) {
        if send_all(&c, &b[..n]).is_err() {
            break;
        }
    }
    c.finish();
    let _ = model.shutdown(Shutdown::Both);
    c.abort();
    let _ = up.join();
}

fn send_all(c: &Conn, mut b: &[u8]) -> std::io::Result<()> {
    while !b.is_empty() {
        b = &b[c.send(b)?..];
    }
    Ok(())
}

/// Whether text is a key made by nr share, or here by /wg keys.
pub fn is_key(text: &str) -> bool {
    text.starts_with(vault::PREFIX)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::{relay::Relay, wg::Tunnel};

    /// nr share for a model server at url, by way of a relay on this machine;
    /// both run until the tests end.
    pub fn shared(name: &str, url: &str, secret: &str) -> (std::path::PathBuf, Code) {
        let dir = util::temp(name);
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let code = Code { secret: wg::random(), host: "127.0.0.1".into(), port: udp.local_addr().unwrap().port() };
        let mut relay = Relay::new(udp, &code.secret);
        thread::spawn(move || relay.run(&|_| {}));
        let model = Server { name: NAME.into(), base_url: url.into(), key: secret.into() };
        let s = Share { private_key: wg::new_key(), relay: Some(code.clone()), endpoint: String::new(), port: PORT, model, devices: vec![] };
        s.save(&dir).unwrap();
        let (d, mark) = (dir.clone(), Running::start(&dir, "share").unwrap().ok().unwrap());
        thread::spawn(move || run(&d, mark, &Quiet).unwrap());
        (dir, code)
    }

    struct Quiet;
    impl Ui for Quiet {
        fn ask(&self, _: crate::ui::Question) -> Result<String, crate::ui::Gone> {
            Err(crate::ui::Gone::Ended)
        }
        fn say(&self, _: &str) {}
        fn token(&self, _: &str) {}
        fn reply_end(&self, _: &str) {}
        fn replace(&self, _: &str) {}
    }

    /// A key as a device gets it.
    pub fn key(dir: &Path, name: &str) -> WireGuard {
        let mut s = Share::load(dir).unwrap().unwrap();
        let c = s.new_key(name).unwrap();
        change(dir, &s);
        c
    }

    /// Saves s and gives the running share the time to see it.
    fn change(dir: &Path, s: &Share) {
        s.save(dir).unwrap();
        thread::sleep(Duration::from_millis(1200));
    }

    fn get(t: &Arc<Tunnel>, s: &Server) -> Result<Vec<String>, String> {
        stop::within(Duration::from_secs(90), || Client { server: s, tunnel: Some(t.clone()) }.models()).map_err(|e| e.to_string())
    }

    /// Answers every request with this, after reading its head.
    fn model(answer: Vec<u8>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let answer = answer.clone();
                thread::spawn(move || {
                    let _ = c.read(&mut [0; 4096]);
                    let _ = c.write_all(&answer);
                });
            }
        });
        url
    }

    fn reply(body: &str) -> Vec<u8> {
        format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}").into_bytes()
    }

    #[test]
    fn devices_reach_the_model_through_the_relay_until_removed() {
        let _g = crate::tests::alone();
        let url = model(reply(r#"{"data":[{"id":"tiny"}]}"#));
        let (dir, _) = shared("share-e2e", &url, "");
        let (a, b) = (key(&dir, "laptop"), key(&dir, "phone"));
        assert_eq!((a.ip(), b.ip()), ("10.77.0.2", "10.77.0.3"));
        let (ta, tb) = (Arc::new(Tunnel::up(&a).unwrap()), Arc::new(Tunnel::up(&b).unwrap()));
        // Two at once, several times.
        let both: Vec<_> = [(&a, &ta), (&b, &tb)]
            .into_iter()
            .cycle()
            .take(24)
            .map(|(c, t)| {
                let (s, t) = (c.server.clone().unwrap(), t.clone());
                thread::spawn(move || get(&t, &s))
            })
            .collect();
        for r in both {
            assert_eq!(r.join().unwrap().unwrap(), ["tiny"]);
        }
        // Nothing but the model's port, and no other device.
        for to in ["10.77.0.1:22", "10.77.0.3:80"] {
            let r = stop::within(Duration::from_secs(1), || ta.connect(to.parse().unwrap()).map(|_| ()));
            assert!(r.is_err(), "{to}");
        }
        // The key is taken back while its tunnel is up.
        let mut s = Share::load(&dir).unwrap().unwrap();
        s.devices.retain(|d| d.name != "laptop");
        change(&dir, &s);
        let r = stop::within(Duration::from_secs(1), || Client { server: a.server.as_ref().unwrap(), tunnel: Some(ta.clone()) }.models());
        assert!(r.is_err());
        assert_eq!(get(&tb, b.server.as_ref().unwrap()).unwrap(), ["tiny"], "the other goes on");
        // Another model server: the same key.
        s.model.base_url = model(reply(r#"{"data":[{"id":"big"}]}"#));
        change(&dir, &s);
        assert_eq!(get(&tb, b.server.as_ref().unwrap()).unwrap(), ["big"]);
        // And one that is off.
        s.model.base_url = "http://127.0.0.1:1/v1".into();
        change(&dir, &s);
        let e = get(&tb, b.server.as_ref().unwrap()).unwrap_err();
        assert!(e.contains("502") && e.contains("Is it running?"), "{e}");
        let doing = Running::start(&dir, "share").unwrap().err().unwrap();
        assert!(doing.contains("relay:  connected") && doing.contains("phone"), "{doing}");
    }

    #[test]
    fn a_long_reply_arrives_whole_and_a_stopped_one_stops_the_model() {
        let _g = crate::tests::alone();
        let big = (0..400_000).fold(String::new(), |s, i| s + &format!("{i:>9} ")); // 4 MB
        let url = model(reply(&big));
        let (dir, _) = shared("share-big", &url, "");
        let c = key(&dir, "laptop");
        let t = Arc::new(Tunnel::up(&c).unwrap());
        let u = c.server.unwrap().base_url + "/x";
        let mut got = String::new();
        http::request(Some(&t), "GET", &u, "", b"").unwrap().body.read_to_string(&mut got).unwrap();
        assert!(got == big, "{} of {}", got.len(), big.len());

        // A model that would write for ever.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = Share::load(&dir).unwrap().unwrap();
        s.model.base_url = format!("http://{}/v1", l.local_addr().unwrap());
        change(&dir, &s);
        let writes = thread::spawn(move || {
            let mut m = l.accept().unwrap().0;
            m.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            let end = Instant::now() + Duration::from_secs(20);
            while m.write_all(b"word ").is_ok() {
                assert!(Instant::now() < end, "it was never stopped");
                thread::sleep(Duration::from_millis(5));
            }
        });
        let mut r = http::request(Some(&t), "GET", &u, "", b"").unwrap();
        r.body.read_exact(&mut [0; 50]).unwrap();
        drop(r);
        writes.join().unwrap();
    }

    /// A network that loses, repeats and holds back some of the packets to to.
    fn bad_network(to: SocketAddr) -> SocketAddr {
        let (front, back) = (UdpSocket::bind("127.0.0.1:0").unwrap(), UdpSocket::bind("127.0.0.1:0").unwrap());
        let at = front.local_addr().unwrap();
        let laptop = Arc::new(std::sync::Mutex::new(None));
        for up in [true, false] {
            let (from, out, laptop) = (if up { &front } else { &back }.try_clone().unwrap(), if up { &back } else { &front }.try_clone().unwrap(), laptop.clone());
            thread::spawn(move || {
                let (mut b, mut n, mut held) = ([0; 2048], 0u32, None::<Vec<u8>>);
                while let Ok((len, who)) = from.recv_from(&mut b) {
                    if up {
                        *laptop.lock().unwrap() = Some(who);
                    }
                    let Some(to) = (if up { Some(to) } else { *laptop.lock().unwrap() }) else { continue };
                    n += 1;
                    let p = &b[..len];
                    match n % 23 {
                        5 => continue,                       // lost
                        9 => held = Some(p.to_vec()),        // late
                        14 => drop(out.send_to(p, to)),      // twice
                        _ => {}
                    }
                    if n % 23 != 9 {
                        let _ = out.send_to(p, to);
                    }
                    if n % 23 == 12 {
                        held.take().map(|p| out.send_to(&p, to));
                    }
                }
            });
        }
        at
    }

    #[test]
    fn a_bad_network_only_slows_it_down() {
        let _g = crate::tests::alone();
        let body = r#"{"data":[{"id":"tiny"}]}"#.to_string() + &" ".repeat(60_000);
        let (dir, code) = shared("share-bad", &model(reply(&body)), "");
        let mut c = key(&dir, "laptop");
        c.endpoint = bad_network(resolve(&code).unwrap()).to_string();
        let t = Arc::new(Tunnel::up(&c).unwrap());
        let all: Vec<_> = (0..16)
            .map(|_| {
                let (s, t) = (c.server.clone().unwrap(), t.clone());
                thread::spawn(move || get(&t, &s))
            })
            .collect();
        for r in all {
            assert_eq!(r.join().unwrap().unwrap(), ["tiny"]);
        }
    }

    #[test]
    fn settings_come_back_as_saved() {
        let dir = util::temp("share-file");
        assert!(Share::load(&dir).unwrap().is_none());
        let code = Code { secret: wg::random(), host: "relay.example.com".into(), port: 443 };
        let model = Server { name: NAME.into(), base_url: "http://127.0.0.1:8080/v1".into(), key: "k".into() };
        let mut s = Share { private_key: wg::new_key(), relay: Some(code), endpoint: String::new(), port: PORT, model, devices: vec![] };
        let c = s.new_key("laptop").unwrap();
        assert_eq!((c.endpoint.as_str(), c.allowed_ips.as_str()), ("relay.example.com:443", "10.77.0.1/32"));
        assert_eq!(c.server.clone().unwrap(), Server { name: "rig".into(), base_url: "http://10.77.0.1/v1".into(), key: "k".into() });
        s.save(&dir).unwrap();
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!text.contains(&c.private_key), "a device's key stays on the device");
        assert!(Share::load(&dir).unwrap().unwrap() == s);
        // The WireGuard app's file says the same.
        let conf = wg::parse_conf(&wg::conf(&c)).unwrap();
        assert!(conf == WireGuard { server: None, ..c });
        fs::write(dir.join(FILE), &text[..text.len() / 2]).unwrap();
        assert!(Share::load(&dir).is_err());
    }
}
