//! nr relay: a door with a public address, for a model machine that has none.
//!
//! The model machine (nr share) keeps in touch with the relay from inside its
//! own network, so no port is opened there. Laptops send their WireGuard
//! packets to the relay, which passes them on and the answers back. It holds
//! no key to the tunnel: it can't read a packet, only see that there is one.
//!
//! Between relay and model machine there are two kinds of datagram, told apart
//! from WireGuard's by their first bytes:
//!
//!   nrc1 <nonce> <sealed: kind, boot, count, public key>   keeping in touch
//!   nrd1 <client> <a WireGuard packet>                     passed on
//!
//! The first is sealed with the secret in the relay's code. boot is random at
//! each start of the relay and count only goes up, so a recorded hello can't be
//! sent again to steer packets elsewhere. The relay answers nothing that isn't
//! sealed, and lets a laptop in only when its first packet is made for the
//! public key of a machine that is here: to anyone else the port looks closed.

use crate::{
    service::{self, Running},
    stop,
    ui::{ask, Ui},
    util,
    wg::random,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use blake2::{
    digest::{consts::U16, FixedOutput, Update},
    Blake2s256, Blake2sMac, Digest,
};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    net::{IpAddr, SocketAddr, UdpSocket},
    path::Path,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TALK: &[u8; 4] = b"nrc1";
const PASS: &[u8; 4] = b"nrd1";
const NONCE: usize = 24;
const BODY: usize = 1 + 16 + 8 + 32;
pub const PORT: u16 = 51820;

/// How often the model machine says hello: routers forget a UDP path after
/// half a minute or more without traffic.
const HELLO: Duration = Duration::from_secs(15);
/// A machine not heard from in this time is gone.
const GONE: Duration = Duration::from_secs(50);
/// A laptop's nr sends something every 25 seconds.
const IDLE: Duration = Duration::from_secs(180);
const MOST_HOMES: usize = 32;
const MOST_CLIENTS: usize = 1024;

/// What nr relay prints and nr share asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    pub secret: [u8; 16],
    pub host: String,
    pub port: u16,
}

impl Code {
    pub fn text(&self) -> String {
        let mut b = self.secret.to_vec();
        b.extend(self.port.to_be_bytes());
        b.extend(self.host.as_bytes());
        let sum = Blake2s256::digest(&b);
        b.extend(&sum[..3]); // tells a code cut short from one that is wrong
        format!("nr1-{}", URL_SAFE_NO_PAD.encode(b))
    }

    pub fn read(s: &str) -> Result<Code, String> {
        let s: String = s.split_whitespace().collect(); // a terminal may have wrapped it
        let bad = "that is not a whole relay code. It starts with nr1- and nr relay prints it; nr relay code shows it again";
        let b = s.strip_prefix("nr1-").and_then(|s| URL_SAFE_NO_PAD.decode(s).ok()).filter(|b| b.len() > 21).ok_or(bad)?;
        let (b, sum) = b.split_at(b.len() - 3);
        if Blake2s256::digest(b)[..3] != *sum {
            return Err(bad.into());
        }
        Ok(Code {
            secret: b[..16].try_into().unwrap(),
            port: u16::from_be_bytes([b[16], b[17]]),
            host: String::from_utf8(b[18..].to_vec()).map_err(|_| bad)?,
        })
    }

    /// host:port, as an address is written.
    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Hello = 1, // from the model machine
    Here = 2,  // the answer
    Again = 3, // say hello again, with this boot and a count above this
}

struct Talk {
    kind: Kind,
    boot: [u8; 16],
    count: u64,
    public: [u8; 32],
}

struct Seal(XChaCha20Poly1305);

impl Seal {
    fn new(secret: &[u8; 16]) -> Seal {
        let key = Blake2s256::new().chain_update(b"nr relay 1").chain_update(secret).finalize();
        Seal(XChaCha20Poly1305::new(&key))
    }

    fn seal(&self, t: &Talk) -> Vec<u8> {
        let mut b = vec![t.kind as u8];
        b.extend(t.boot);
        b.extend(t.count.to_le_bytes());
        b.extend(t.public);
        let nonce = random::<NONCE>();
        let sealed = self.0.encrypt(XNonce::from_slice(&nonce), &b[..]).expect("a short text");
        [&TALK[..], &nonce, &sealed].concat()
    }

    fn open(&self, p: &[u8]) -> Option<Talk> {
        let p = p.strip_prefix(TALK)?;
        if p.len() != NONCE + BODY + 16 {
            return None;
        }
        let b = self.0.decrypt(XNonce::from_slice(&p[..NONCE]), &p[NONCE..]).ok()?;
        Some(Talk {
            kind: match b[0] {
                1 => Kind::Hello,
                2 => Kind::Here,
                3 => Kind::Again,
                _ => return None,
            },
            boot: b[1..17].try_into().unwrap(),
            count: u64::from_le_bytes(b[17..25].try_into().unwrap()),
            public: b[25..].try_into().unwrap(),
        })
    }
}

/// A WireGuard packet wrapped for the way between relay and model machine.
pub fn wrap(client: u32, p: &[u8]) -> Vec<u8> {
    [&PASS[..], &client.to_le_bytes(), p].concat()
}

fn unwrap(p: &[u8]) -> Option<(u32, &[u8])> {
    let p = p.strip_prefix(PASS)?;
    let (id, p) = p.split_at_checked(4)?;
    wireguard(p).map(|_| (u32::from_le_bytes(id.try_into().unwrap()), p))
}

/// Which of WireGuard's four packets this looks like.
pub fn wireguard(p: &[u8]) -> Option<u32> {
    let kind = u32::from_le_bytes(p.get(..4)?.try_into().unwrap());
    let fits = match kind {
        1 => p.len() == 148,
        2 => p.len() == 92,
        3 => p.len() == 64,
        4 => p.len() >= 32,
        _ => false,
    };
    fits.then_some(kind)
}

/// The key WireGuard marks first packets to this machine with.
pub fn mark_key(public: &[u8; 32]) -> [u8; 32] {
    Blake2s256::new().chain_update(b"mac1----").chain_update(public).finalize().into()
}

/// Whether a first packet was made by someone who knows that public key.
pub fn marked(p: &[u8], key: &[u8; 32]) -> bool {
    let mut m = Blake2sMac::<U16>::new_from_slice(key).expect("32 bytes");
    Update::update(&mut m, &p[..116]);
    m.finalize_fixed()[..] == p[116..132]
}

/// What is worth a line.
pub enum Event {
    Here,
    Gone(usize), // how many are left
    Device,
}

impl Event {
    fn text(&self) -> &'static str {
        match self {
            Event::Here => "The model machine is connected.",
            Event::Gone(_) => "The model machine is gone: asleep, or nr share was stopped. Waiting for it…",
            Event::Device => "A device is connecting.",
        }
    }
}

/// The model machine's end: keeps the relay's door open.
pub struct Door {
    pub at: SocketAddr,
    seal: Seal,
    public: [u8; 32],
    boot: [u8; 16],
    count: u64,
    asked: Option<Instant>,
    heard: Option<Instant>,
}

pub enum Got<'a> {
    Packet(u32, &'a [u8]),
    Answer(Vec<u8>),
    Nothing,
}

impl Door {
    pub fn new(code: &Code, at: SocketAddr, public: [u8; 32]) -> Door {
        Door { at, seal: Seal::new(&code.secret), public, boot: [0; 16], count: 0, asked: None, heard: None }
    }

    fn hello(&mut self) -> Vec<u8> {
        let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        self.count = ms.max(self.count + 1);
        self.asked = Some(Instant::now());
        self.seal.seal(&Talk { kind: Kind::Hello, boot: self.boot, count: self.count, public: self.public })
    }

    /// A hello, when it is time for one.
    pub fn due(&mut self) -> Option<Vec<u8>> {
        let every = if self.is_open() { HELLO } else { Duration::from_secs(1) };
        self.asked.is_none_or(|t| t.elapsed() >= every).then(|| self.hello())
    }

    pub fn is_open(&self) -> bool {
        self.heard.is_some_and(|t| t.elapsed() < GONE)
    }

    pub fn take<'a>(&mut self, p: &'a [u8]) -> Got<'a> {
        if let Some((id, p)) = unwrap(p) {
            return Got::Packet(id, p);
        }
        match self.seal.open(p) {
            Some(t) if t.kind == Kind::Here && t.count == self.count && t.boot == self.boot => {
                self.heard = Some(Instant::now());
                Got::Nothing
            }
            Some(t) if t.kind == Kind::Again => {
                self.boot = t.boot;
                self.count = self.count.max(t.count);
                Got::Answer(self.hello())
            }
            _ => Got::Nothing,
        }
    }
}

struct Home {
    public: [u8; 32],
    key: [u8; 32],
    at: SocketAddr,
    count: u64,
    heard: Instant,
}

struct Client {
    id: u32,
    home: [u8; 32],
    heard: Instant,
}

pub struct Relay {
    udp: UdpSocket,
    seal: Seal,
    boot: [u8; 16],
    homes: Vec<Home>,
    clients: HashMap<SocketAddr, Client>,
    at: HashMap<u32, SocketAddr>, // the clients by their number
    next: u32,
}

impl Relay {
    pub fn new(udp: UdpSocket, secret: &[u8; 16]) -> Relay {
        Relay {
            udp,
            seal: Seal::new(secret),
            boot: random(),
            homes: vec![],
            clients: HashMap::new(),
            at: HashMap::new(),
            next: u32::from_le_bytes(random()),
        }
    }

    /// Passes packets on until nr is stopped.
    pub fn run(&mut self, say: &dyn Fn(&Event)) {
        let _ = self.udp.set_read_timeout(Some(Duration::from_millis(250)));
        let (mut buf, mut swept) = (vec![0; 65536], Instant::now());
        while !stop::leaving() {
            match self.udp.recv_from(&mut buf) {
                Ok((n, from)) => self.take(&buf[..n], from, say),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                // Windows reports an earlier packet as refused.
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
            if swept.elapsed() > Duration::from_secs(5) {
                swept = Instant::now();
                self.sweep(say);
            }
        }
    }

    fn take(&mut self, p: &[u8], from: SocketAddr, say: &dyn Fn(&Event)) {
        match wireguard(p) {
            Some(kind) => self.pass_on(kind, p, from, say),
            None if p.starts_with(PASS) => self.to_client(p, from),
            None => self.hello(p, from, say),
        }
    }

    fn hello(&mut self, p: &[u8], from: SocketAddr, say: &dyn Fn(&Event)) {
        let Some(t) = self.seal.open(p).filter(|t| t.kind == Kind::Hello) else { return };
        let last = self.homes.iter().find(|h| h.public == t.public).map_or(0, |h| h.count);
        let fresh = t.boot == self.boot && t.count > last;
        let kind = if fresh { Kind::Here } else { Kind::Again };
        let count = if fresh { t.count } else { last };
        let answer = self.seal.seal(&Talk { kind, boot: self.boot, count, public: t.public });
        if fresh {
            let now = Instant::now();
            let room = self.homes.len() < MOST_HOMES;
            match self.homes.iter_mut().find(|h| h.public == t.public) {
                Some(h) => (h.at, h.count, h.heard) = (from, t.count, now),
                None if room => {
                    self.homes.push(Home { public: t.public, key: mark_key(&t.public), at: from, count: t.count, heard: now });
                    say(&Event::Here);
                }
                None => return,
            }
        }
        let _ = self.udp.send_to(&answer, from);
    }

    fn pass_on(&mut self, kind: u32, p: &[u8], from: SocketAddr, say: &dyn Fn(&Event)) {
        if kind == 1 {
            // For which machine is it? A laptop may also have changed homes.
            let Some(home) = self.homes.iter().find(|h| marked(p, &h.key)).map(|h| h.public) else { return };
            if self.clients.get(&from).is_none_or(|c| c.home != home) {
                if self.clients.len() >= MOST_CLIENTS {
                    return;
                }
                self.next = self.next.wrapping_add(1);
                if let Some(old) = self.clients.insert(from, Client { id: self.next, home, heard: Instant::now() }) {
                    self.at.remove(&old.id);
                }
                self.at.insert(self.next, from);
                say(&Event::Device);
            }
        }
        let Some(c) = self.clients.get_mut(&from) else { return };
        c.heard = Instant::now();
        if let Some(h) = self.homes.iter().find(|h| h.public == c.home) {
            let _ = self.udp.send_to(&wrap(c.id, p), h.at);
        }
    }

    fn to_client(&self, p: &[u8], from: SocketAddr) {
        let Some((id, p)) = unwrap(p) else { return };
        let Some((at, c)) = self.at.get(&id).and_then(|a| Some((a, self.clients.get(a)?))) else { return };
        if self.homes.iter().any(|h| h.at == from && h.public == c.home) {
            let _ = self.udp.send_to(p, at);
        }
    }

    fn sweep(&mut self, say: &dyn Fn(&Event)) {
        let had = self.homes.len();
        self.homes.retain(|h| h.heard.elapsed() < GONE);
        if self.homes.len() < had {
            say(&Event::Gone(self.homes.len()));
        }
        self.clients.retain(|_, c| c.heard.elapsed() < IDLE);
        let clients = &self.clients;
        self.at.retain(|_, a| clients.contains_key(a));
    }
}

pub const FILE: &str = "relay.json";

pub const USAGE: &str = "nr relay: a door with a public address, for a model machine that has none

Run it on a small server (VPS). It passes on encrypted packets it can't read.

  nr relay              start it; the first time it prints the code for nr share
  nr relay code         show the code again
  nr relay new-code     make a new code; the old one stops working
  nr relay install      keep it running, after you log out and after a restart
  nr relay uninstall    undo that

  -address <address>    this server's public address, when nr can't tell
  -port <n>             the UDP port to open (default 51820)";

fn load(dir: &Path) -> Result<Option<Code>, String> {
    let path = dir.join(FILE);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", util::short(&path))),
    };
    let bad = || format!("{} is damaged; delete it to start again, with a new code", util::short(&path));
    let v: Value = serde_json::from_str(&text).map_err(|_| bad())?;
    let secret = v["secret"].as_str().and_then(|s| STANDARD.decode(s).ok()).and_then(|b| b.try_into().ok()).ok_or_else(bad)?;
    let port = v["port"].as_u64().and_then(|p| p.try_into().ok()).ok_or_else(bad)?;
    Ok(Some(Code { secret, port, host: v["address"].as_str().ok_or_else(bad)?.into() }))
}

fn save(dir: &Path, c: &Code) -> Result<(), String> {
    let v = json!({"address": c.host, "port": c.port, "secret": STANDARD.encode(c.secret)});
    let path = dir.join(FILE);
    util::write_private(&path, format!("{v:#}\n").as_bytes()).map_err(|e| format!("{}: {e}", util::short(&path)))
}

/// The address this machine has on the way out. Nothing is sent to find it.
pub fn own_address() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

pub fn check_host(h: &str) -> Result<String, String> {
    let h = h.trim().trim_matches(['[', ']']);
    if h.parse::<IpAddr>().is_ok() || (h.contains('.') && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')) {
        return Ok(h.into());
    }
    Err(format!("{h:?} is not an address: it looks like 203.0.113.7 or relay.example.com, without http:// or a port"))
}

fn ask_host(ui: &dyn Ui) -> Result<String, String> {
    let public = own_address().filter(|a| !crate::net::is_private(*a) && !a.is_unspecified());
    if public.is_none() {
        ui.hint("This server sees only a private address, as is usual at AWS, Google and Oracle.\nIts public one is on its page in the provider's console.");
    }
    let def = public.map(|a| a.to_string()).unwrap_or_default();
    for _ in 0..3 {
        match check_host(&ask(ui, "Public address of this server", &def).unwrap_or_default()) {
            Ok(h) => return Ok(h),
            Err(e) => ui.say(&format!("  {e}")),
        }
    }
    Err("this server's public address is needed: nr relay -address <address>".into())
}

/// nr relay.
pub fn main(args: &[String], dir: &Path, ui: &dyn Ui) -> Result<(), String> {
    let (mut host, mut port, mut word) = (None, None, "");
    let mut args = args.iter();
    while let Some(a) = args.next() {
        let mut need = || args.next().ok_or(format!("{a} needs a value"));
        match a.trim_start_matches('-') {
            "address" => host = Some(check_host(need()?)?),
            "port" => port = Some(need()?.parse().ok().filter(|p| *p > 0).ok_or("-port needs a number from 1 to 65535")?),
            w @ ("code" | "new-code" | "install" | "uninstall") if word.is_empty() => word = w,
            "h" | "help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("I don't know: nr relay {a}\n\n{USAGE}")),
        }
    }
    if word == "uninstall" {
        return service::remove(ui, "relay");
    }
    let have = load(dir)?;
    if word == "code" {
        println!("{}", have.ok_or("there is no code yet: run nr relay first")?.text()); // alone, so a script can take it
        return Ok(());
    }
    let first = have.is_none();
    if first {
        ui.title("nr relay: a door with a public address, for the machine your model runs on");
        ui.hint("It passes encrypted packets on and can't read them. No key to your model is kept here.");
    }
    let was = have.clone();
    let c = match have {
        Some(c) => Code {
            host: host.unwrap_or(c.host),
            port: port.unwrap_or(c.port),
            secret: if word == "new-code" { random() } else { c.secret },
        },
        None => Code { secret: random(), port: port.unwrap_or(PORT), host: host.map_or_else(|| ask_host(ui), Ok)? },
    };
    let changed = was.as_ref() != Some(&c);
    if changed {
        save(dir, &c)?;
        show(ui, &c);
    }
    if word == "install" {
        return service::add(ui, "relay", dir);
    }
    let mark = match Running::start(dir, "relay")? {
        Ok(m) => m,
        Err(_) if changed => {
            ui.say("The relay that is running uses this only once it is started again: stop it, or nr relay install if it runs by itself.");
            return Ok(());
        }
        Err(doing) => {
            ui.say(&format!("nr relay is running already on UDP port {}.\n  {doing}", c.port));
            ui.hint("nr relay code shows the code for nr share. nr relay help lists the rest.");
            return Ok(());
        }
    };
    let mut mark = if !first {
        mark
    } else if let Some(m) = service::offer(ui, "relay", dir, mark)? {
        m
    } else {
        return Ok(());
    };
    let udp = UdpSocket::bind((if c.host.contains(':') { "::" } else { "0.0.0.0" }, c.port)).map_err(|e| match e.kind() {
        ErrorKind::AddrInUse => {
            format!("UDP port {} is in use here, maybe by a WireGuard server. nr relay -port <n> takes another", c.port)
        }
        ErrorKind::PermissionDenied => format!("not allowed to use port {}: nr relay -port <n> takes one above 1023", c.port),
        _ => format!("UDP port {}: {e}", c.port),
    })?;
    ui.say(&format!("nr relay is waiting on UDP port {} for the model machine. Ctrl-C stops it.", c.port));
    mark.note("No model machine is connected.");
    let mark = Mutex::new(mark);
    Relay::new(udp, &c.secret).run(&|e| {
        match e {
            Event::Here => mark.lock().unwrap().note("The model machine is connected."),
            Event::Gone(0) => mark.lock().unwrap().note("No model machine is connected."),
            _ => {}
        }
        ui.say(e.text());
    });
    Ok(())
}

/// What to do with a new code.
fn show(ui: &dyn Ui, c: &Code) {
    ui.title(&format!("\n1/2  Open UDP port {}", c.port));
    ui.hint(&format!(
        "In the provider's firewall, on its website: allow inbound UDP port {} from anywhere\n\
         (0.0.0.0/0). AWS and Oracle call it a security group or list, Google a VPC firewall rule.\n\
         If this server has a firewall of its own too: sudo ufw allow {}/udp",
        c.port, c.port
    ));
    ui.title("\n2/2  On the machine with the model, run nr share and paste this code");
    ui.say(&format!("\n{}\n", c.text()));
    ui.hint("Keep it to yourself: whoever has it can use this relay. It opens no model.");
    ui.say("");
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: &str = "127.0.0.1:0";

    fn udp() -> UdpSocket {
        let u = UdpSocket::bind(LOCAL).unwrap();
        u.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        u
    }

    fn got(u: &UdpSocket) -> Option<Vec<u8>> {
        let mut b = vec![0; 2048];
        u.recv_from(&mut b).ok().map(|(n, _)| b[..n].to_vec())
    }

    /// A first packet as WireGuard marks it for that public key.
    fn first(public: &[u8; 32]) -> Vec<u8> {
        let mut p = vec![7; 148];
        p[..4].copy_from_slice(&[1, 0, 0, 0]);
        let mut m = Blake2sMac::<U16>::new_from_slice(&mark_key(public)).unwrap();
        Update::update(&mut m, &p[..116]);
        p[116..132].copy_from_slice(&m.finalize_fixed());
        p
    }

    /// Gives the relay what is waiting for it.
    fn turn(r: &mut Relay) {
        r.udp.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let mut b = vec![0; 2048];
        while let Ok((n, from)) = r.udp.recv_from(&mut b) {
            r.take(&b[..n], from, &|_| {});
        }
    }

    #[test]
    fn codes() {
        for host in ["203.0.113.7", "relay.example.com", "2001:db8::1"] {
            let c = Code { secret: random(), host: host.into(), port: 51820 };
            let t = c.text();
            assert_eq!(Code::read(&t).unwrap(), c);
            assert_eq!(Code::read(&format!(" {}\n  {} ", &t[..20], &t[20..])).unwrap(), c, "wrapped by a terminal");
            assert!(Code::read(&t[..t.len() - 2]).is_err() && Code::read("nr1-").is_err() && Code::read("hello").is_err());
        }
        assert_eq!(Code { secret: [0; 16], host: "2001:db8::1".into(), port: 1 }.address(), "[2001:db8::1]:1");
        assert!(check_host("http://a.b").is_err() && check_host("").is_err() && check_host("localhost").is_err());
        assert_eq!(check_host(" [2001:db8::1] ").unwrap(), "2001:db8::1");
    }

    #[test]
    fn passes_packets_both_ways_and_answers_no_one_else() {
        let secret = random();
        let mut r = Relay::new(udp(), &secret);
        let at = r.udp.local_addr().unwrap();
        let (home, laptop, stranger) = (udp(), udp(), udp());
        let public = random();
        let code = Code { secret, host: "127.0.0.1".into(), port: at.port() };
        let mut door = Door::new(&code, at, public);

        // No machine is here yet: nothing is answered or kept.
        laptop.send_to(&first(&public), at).unwrap();
        turn(&mut r);
        assert!(r.clients.is_empty());

        // The first hello has no boot yet: the relay asks again, then knows it.
        home.send_to(&door.due().unwrap(), at).unwrap();
        turn(&mut r);
        let Got::Answer(again) = door.take(&got(&home).unwrap()) else { panic!("asked again") };
        assert!(r.homes.is_empty());
        home.send_to(&again, at).unwrap();
        turn(&mut r);
        assert!(matches!(door.take(&got(&home).unwrap()), Got::Nothing) && door.is_open() && door.due().is_none());

        // The same hello from elsewhere moves nothing.
        stranger.send_to(&again, at).unwrap();
        turn(&mut r);
        assert_eq!(r.homes[0].at, home.local_addr().unwrap());
        assert!(matches!(Seal::new(&secret).open(&got(&stranger).unwrap()), Some(t) if t.kind == Kind::Again));

        // Sealed with another secret, or no hello at all: silence.
        let mut other = Door::new(&Code { secret: random(), ..code.clone() }, at, random());
        for p in [other.due().unwrap(), b"hello?".to_vec(), vec![], first(&random()), wrap(1, &first(&public)), vec![4; 64]] {
            stranger.send_to(&p, at).unwrap();
        }
        turn(&mut r);
        assert!(got(&stranger).is_none() && got(&home).is_none() && r.clients.is_empty() && r.homes.len() == 1);

        // A laptop with a key for that machine.
        laptop.send_to(&first(&public), at).unwrap();
        turn(&mut r);
        let p = got(&home).unwrap();
        let Got::Packet(id, inner) = door.take(&p) else { panic!("a packet") };
        assert_eq!(inner, first(&public));
        let answer = [&[2, 0, 0, 0][..], &[9; 88]].concat();
        home.send_to(&wrap(id, &answer), at).unwrap();
        stranger.send_to(&wrap(id, &answer), at).unwrap(); // not from the machine: dropped
        home.send_to(&wrap(id + 1, &answer), at).unwrap(); // to no one
        home.send_to(&wrap(id, b"not WireGuard"), at).unwrap();
        turn(&mut r);
        assert_eq!(got(&laptop).unwrap(), answer);
        assert!(got(&laptop).is_none());
    }

    #[test]
    fn a_restarted_machine_with_a_slow_clock_gets_back_in() {
        let secret = random();
        let mut r = Relay::new(udp(), &secret);
        let at = r.udp.local_addr().unwrap();
        let (home, public) = (udp(), random());
        let code = Code { secret, host: "127.0.0.1".into(), port: at.port() };
        let enter = |r: &mut Relay, d: &mut Door| {
            home.send_to(&d.due().unwrap(), at).unwrap();
            for _ in 0..3 {
                turn(r);
                if let Got::Answer(a) = d.take(&got(&home).unwrap()) {
                    home.send_to(&a, at).unwrap();
                }
                if d.is_open() {
                    return;
                }
            }
            panic!("not let in");
        };
        enter(&mut r, &mut Door::new(&code, at, public));
        r.homes[0].count = u64::MAX / 2; // as if its clock had been far ahead
        enter(&mut r, &mut Door::new(&code, at, public));
        assert_eq!(r.homes.len(), 1);
        // The relay restarted: another boot.
        r.boot = random();
        r.homes.clear();
        enter(&mut r, &mut Door::new(&code, at, public));
    }

    #[test]
    fn what_is_gone_is_forgotten() {
        let mut r = Relay::new(udp(), &random());
        let at: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let Some(long) = Instant::now().checked_sub(IDLE) else { return }; // just started up
        r.homes.push(Home { public: [1; 32], key: [1; 32], at, count: 1, heard: long });
        r.clients.insert(at, Client { id: 5, home: [1; 32], heard: long });
        r.at.insert(5, at);
        r.sweep(&|_| {});
        assert!(r.homes.is_empty() && r.clients.is_empty() && r.at.is_empty());
    }
}
