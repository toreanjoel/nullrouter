//! A WireGuard tunnel inside nr, in user space: no admin rights and no system
//! VPN, and only nr's own connections use it. boringtun does the protocol,
//! smoltcp the TCP/IP inside it.
//!
//! Tunnel is the end nr has on a laptop. Host is the other one, on the machine
//! with the model (nr share): it takes several devices and their connections.

use crate::{
    config::WireGuard,
    relay::{self, Door, Got},
    stop,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use boringtun::{
    noise::{handshake::parse_handshake_anon, Packet, Tunn, TunnResult},
    x25519::{PublicKey, StaticSecret},
};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::{self, DeviceCapabilities, Medium},
    socket::{dns, tcp, Socket},
    time::Instant as Now,
    wire::{DnsQueryType, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Packet, TcpPacket},
};
use std::{
    collections::VecDeque,
    io::{self, ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

/// The largest packet when the config names none. WireGuard's own is 1420, but
/// home is often reached through a second tunnel, by way of a server with a
/// public address, and what doesn't fit in that one is lost without a word.
pub const MTU: u16 = 1360;
const MOST_MTU: u16 = 1420;
const LEAST_MTU: u16 = 576;
const KEEPALIVE: u16 = 25;
/// How often the protocol's own timers run.
const TICK: Duration = Duration::from_millis(250);
/// Bounds a connection through the tunnel: with no handshake it would
/// otherwise hang without saying why.
pub const DIAL_TIMEOUT: Duration = Duration::from_secs(20);
/// With no answer in this time a new handshake is made: a relay that was
/// restarted, or a changed network, no longer knows the way back.
const NUDGE: Duration = Duration::from_secs(3);
/// Sockets a Host has ready for new connections, and most it has at a time.
const READY: usize = 2;
const MOST_CONNS: usize = 128;

/// A new private key, base64 as wg(8) has it.
pub fn new_key() -> String {
    let mut k = random::<32>();
    k[0] &= 248;
    k[31] = k[31] & 127 | 64;
    STANDARD.encode(k)
}

/// The public key of a private one.
pub fn public(private: &str) -> Result<String, String> {
    Ok(STANDARD.encode(PublicKey::from(&StaticSecret::from(key(private)?)).as_bytes()))
}

pub fn public_bytes(private: &str) -> Result<[u8; 32], String> {
    Ok(*PublicKey::from(&StaticSecret::from(key(private)?)).as_bytes())
}

/// c as a WireGuard app reads it.
pub fn conf(c: &WireGuard) -> String {
    format!(
        "[Interface]\nPrivateKey = {}\nAddress = {}\nMTU = {}\n\n\
         [Peer]\nPublicKey = {}\nEndpoint = {}\nAllowedIPs = {}\nPersistentKeepalive = {KEEPALIVE}\n",
        c.private_key, c.address, c.mtu, c.peer_public_key, c.endpoint, c.allowed_ips
    )
}

/// What to add to the home machine's config so it accepts this one.
pub fn peer_block(c: &WireGuard) -> String {
    let k = public(&c.private_key).unwrap_or_default();
    let bits = if c.ip().contains(':') { 128 } else { 32 };
    format!("[Peer]\n# nr\nPublicKey = {k}\nAllowedIPs = {}/{bits}\n", c.ip())
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("no random numbers from the system");
    b
}

fn key(b64: &str) -> Result<[u8; 32], String> {
    let bad = || "not a WireGuard key".to_string(); // not shown: it may be a secret
    STANDARD.decode(b64.trim()).map_err(|_| bad())?.try_into().map_err(|_| bad())
}

/// The ranges that go through the tunnel.
pub fn ranges(list: &str) -> Result<Vec<IpCidr>, String> {
    list.split(',')
        .map(|r| r.trim().parse().map_err(|_| format!("allowed IPs {:?}: not a range such as 10.0.0.0/24", r.trim())))
        .collect()
}

/// Reads a wg-quick client config: [Interface] and its first [Peer].
pub fn parse_conf(text: &str) -> Result<WireGuard, String> {
    let mut c = WireGuard::default();
    let mut section = String::new();
    let first = |v: &str| v.split(',').next().unwrap_or("").trim().to_string();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            section = line.trim_matches(['[', ']']).to_lowercase();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        let once = |s: &mut String| {
            if s.is_empty() {
                *s = v.to_string()
            }
        };
        match (section.as_str(), k.trim().to_lowercase().as_str()) {
            ("interface", "privatekey") => c.private_key = v.to_string(),
            ("interface", "address") => c.address = first(v),
            ("interface", "dns") => c.dns = first(v),
            ("interface", "mtu") => c.mtu = v.parse().map_err(|_| format!("MTU {v:?}: not a number of bytes"))?,
            ("peer", "publickey") => once(&mut c.peer_public_key),
            ("peer", "endpoint") => once(&mut c.endpoint),
            ("peer", "allowedips") => once(&mut c.allowed_ips),
            _ => {}
        }
    }
    if c.private_key.is_empty() || c.peer_public_key.is_empty() || c.endpoint.is_empty() || c.address.is_empty() {
        return Err("config needs PrivateKey, Address, a [Peer] PublicKey and Endpoint".into());
    }
    if c.allowed_ips.is_empty() {
        c.allowed_ips = "0.0.0.0/0".into();
    }
    key(&c.private_key).map_err(|e| format!("private key: {e}"))?;
    key(&c.peer_public_key).map_err(|e| format!("peer public key: {e}"))?;
    ranges(&c.allowed_ips)?;
    Ok(c)
}

/// IP packets between smoltcp and the tunnel.
#[derive(Default)]
struct Queues {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
    mtu: usize,
}
impl Queues {
    fn new(mtu: u16) -> Queues {
        let mtu = if mtu == 0 { MTU } else { mtu.clamp(LEAST_MTU, MOST_MTU) };
        Queues { mtu: mtu.into(), ..Default::default() }
    }
}
struct Rx(Vec<u8>);
struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);

impl phy::Device for Queues {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: Now) -> Option<(Rx, Tx<'_>)> {
        self.rx.pop_front().map(|p| (Rx(p), Tx(&mut self.tx)))
    }
    fn transmit(&mut self, _: Now) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ip;
        c.max_transmission_unit = self.mtu;
        c
    }
}
impl phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}
impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut b = vec![0; len];
        let r = f(&mut b);
        self.0.push_back(b);
        r
    }
}

/// Where a peer's packets go.
#[derive(Clone, Copy, PartialEq)]
enum At {
    Direct(SocketAddr),
    Relayed(u32), // the number the relay gave it
}

struct Peer {
    name: String,
    public: [u8; 32],
    tunn: Tunn,
    index: u32, // the first 24 bits of the session numbers tunn gives out
    at: Option<At>,
    allowed: Vec<IpCidr>, // the ranges it may send from
}

impl Peer {
    fn new(private: [u8; 32], public: [u8; 32], at: Option<At>, allowed: Vec<IpCidr>) -> Peer {
        let index = u32::from_le_bytes(random()) >> 8;
        let keepalive = at.is_some().then_some(KEEPALIVE);
        let tunn = Tunn::new(StaticSecret::from(private), PublicKey::from(public), None, keepalive, index, None);
        Peer { name: String::new(), public, tunn, index, at, allowed }
    }

    fn has(&self, ip: IpAddr) -> bool {
        self.allowed.iter().any(|r| r.contains_addr(&IpAddress::from(ip)))
    }
}

/// What a Host has and a Tunnel does not.
struct Own {
    private: [u8; 32],
    public: [u8; 32],
    mark: [u8; 32],
    door: Option<Door>, // None: devices reach this machine without a relay
    port: u16,
    waiting: Vec<SocketHandle>, // for a connection, or to be taken with one
}

struct State {
    peers: Vec<Peer>, // a Tunnel has one
    own: Option<Own>,
    udp: UdpSocket,
    iface: Interface,
    sockets: SocketSet<'static>,
    dev: Queues,
    dns: Option<SocketHandle>,
    port: u16,
    buf: Vec<u8>,
    open: usize, // connections in use
    nudged: Option<Instant>,
    closed: bool,
}

fn send(udp: &UdpSocket, own: &Option<Own>, at: Option<At>, p: &[u8]) {
    let _ = match (at, own.as_ref().and_then(|o| o.door.as_ref())) {
        (Some(At::Direct(to)), _) => udp.send_to(p, to),
        (Some(At::Relayed(id)), Some(door)) => udp.send_to(&relay::wrap(id, p), door.at),
        _ => return,
    };
}

impl State {
    fn new(udp: UdpSocket, addr: IpAddr, mtu: u16, peers: Vec<Peer>, own: Option<Own>) -> State {
        let mut dev = Queues::new(mtu);
        let mut conf = Config::new(HardwareAddress::Ip);
        conf.random_seed = u64::from_le_bytes(random());
        let mut iface = Interface::new(conf, &mut dev, Now::now());
        // Everything is on the other end of the tunnel, so all of it is "local".
        iface.update_ip_addrs(|a| {
            let _ = a.push(IpCidr::new(addr.into(), 0));
        });
        let port = 49152 + u16::from_le_bytes(random()) % 16000;
        let buf = vec![0; 65536 + 32];
        State { peers, own, udp, iface, sockets: SocketSet::new(vec![]), dev, dns: None, port, buf, open: 0, nudged: None, closed: false }
    }

    /// A datagram from the network.
    fn incoming(&mut self, data: &[u8], from: SocketAddr) {
        let Some(own) = &mut self.own else {
            self.decrypt(0, data, from.ip()); // a client takes its peer's packets from anywhere
            return;
        };
        let (data, at) = match &mut own.door {
            None => (data, At::Direct(from)),
            Some(d) if (d.at.ip(), d.at.port()) != (from.ip(), from.port()) => return,
            Some(d) => match d.take(data) {
                Got::Packet(id, p) => (p, At::Relayed(id)),
                Got::Answer(p) => {
                    let _ = self.udp.send_to(&p, d.at);
                    return;
                }
                Got::Nothing => return,
            },
        };
        let Some(i) = self.whose(data) else { return };
        let was = self.peers[i].at.replace(at);
        if !self.decrypt(i, data, from.ip()) {
            self.peers[i].at = was; // not from that peer after all
        }
    }

    /// Which peer of a Host a packet is from: a first one names its key, sealed,
    /// and the others a session.
    fn whose(&self, data: &[u8]) -> Option<usize> {
        let own = self.own.as_ref()?;
        let session = |at: usize| {
            let index = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) >> 8;
            self.peers.iter().position(|p| p.index == index)
        };
        match relay::wireguard(data)? {
            1 if relay::marked(data, &own.mark) => {
                let Ok(Packet::HandshakeInit(h)) = Tunn::parse_incoming_packet(data) else { return None };
                let h = parse_handshake_anon(&own.private.into(), &own.public.into(), &h).ok()?;
                self.peers.iter().position(|p| p.public == h.peer_static_public)
            }
            1 => None,
            2 => session(8),
            _ => session(4),
        }
    }

    /// Decrypts a packet of peer i and queues what was inside; false when it
    /// was not made by that peer.
    fn decrypt(&mut self, i: usize, data: &[u8], from: IpAddr) -> bool {
        let (p, mut data, mut good) = (&mut self.peers[i], data, false);
        loop {
            match p.tunn.decapsulate(Some(from), data, &mut self.buf) {
                TunnResult::WriteToNetwork(b) => {
                    send(&self.udp, &self.own, p.at, b);
                    good |= b[0] != 3; // that one only asks to prove the address
                    data = &[]; // asks for packets that waited for the handshake
                    continue;
                }
                // A peer may only send from the ranges it was given.
                TunnResult::WriteToTunnelV4(b, src) if p.has(src.into()) => {
                    if self.own.is_none() || asks_to_connect(b).is_none_or(|from| !known(&self.sockets, from)) {
                        self.dev.rx.push_back(b.to_vec());
                    }
                }
                TunnResult::WriteToTunnelV6(b, src) if p.has(src.into()) => self.dev.rx.push_back(b.to_vec()),
                TunnResult::Err(_) => return good,
                _ => {}
            }
            return true;
        }
    }

    /// The protocol's timers: new handshakes, keepalives, a word to the relay.
    fn tick(&mut self) {
        for p in &mut self.peers {
            if let TunnResult::WriteToNetwork(b) = p.tunn.update_timers(&mut self.buf) {
                send(&self.udp, &self.own, p.at, b);
            }
        }
        if let Some(d) = self.own.as_mut().and_then(|o| o.door.as_mut()) {
            if let Some(b) = d.due() {
                let _ = self.udp.send_to(&b, d.at);
            }
        }
    }

    /// Starts a handshake, also when one is under way.
    fn handshake(&mut self) {
        let p = &mut self.peers[0];
        if let TunnResult::WriteToNetwork(b) = p.tunn.format_handshake_initiation(&mut self.buf, true) {
            send(&self.udp, &self.own, p.at, b);
        }
    }

    /// Has sockets ready for the next connections to a Host, so that not one of
    /// several at once is refused.
    fn listen(&mut self) {
        let Some(own) = &mut self.own else { return };
        let sockets = &mut self.sockets;
        let ready = own.waiting.iter().filter(|h| sockets.get::<tcp::Socket>(**h).state() == tcp::State::Listen).count();
        for _ in ready..READY {
            if self.open + own.waiting.len() < MOST_CONNS {
                let mut s = socket();
                s.listen(own.port).expect("a port that is not 0");
                own.waiting.push(sockets.add(s));
            }
        }
    }

    /// Runs TCP/IP over what came in and sends what it has to say.
    fn pump(&mut self) {
        loop {
            self.listen();
            self.iface.poll(Now::now(), &mut self.dev, &mut self.sockets);
            while let Some(b) = self.dev.tx.pop_front() {
                let to = match &self.own {
                    None => self.peers.first_mut(),
                    Some(_) => Tunn::dst_address(&b).and_then(|ip| self.peers.iter_mut().find(|p| p.has(ip))),
                };
                let Some(p) = to else { continue };
                if let TunnResult::WriteToNetwork(b) = p.tunn.encapsulate(&b, &mut self.buf) {
                    send(&self.udp, &self.own, p.at, b);
                }
            }
            if self.dev.rx.is_empty() {
                return;
            }
        }
    }

    /// How long nothing needs doing, if nothing comes in.
    fn idle(&mut self) -> Duration {
        // A connection may start between two waits: look more often with one open.
        let most = if self.open > 0 { TICK / 10 } else { TICK };
        match self.iface.poll_delay(Now::now(), &self.sockets) {
            Some(d) => Duration::from(d).clamp(Duration::from_millis(1), most),
            None => most,
        }
    }
}

/// Who asks for a new connection with this packet, if it does.
fn asks_to_connect(p: &[u8]) -> Option<IpEndpoint> {
    let ip = Ipv4Packet::new_checked(p).ok()?;
    let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
    (tcp.syn() && !tcp.ack()).then(|| IpEndpoint::new(ip.src_addr().into(), tcp.src_port()))
}

/// Whether there is a connection with that end already. A request to connect
/// that arrives twice would otherwise be answered by two sockets, and the
/// other end gives up on both.
fn known(sockets: &SocketSet, from: IpEndpoint) -> bool {
    sockets.iter().any(|(_, s)| matches!(s, Socket::Tcp(s) if s.remote_endpoint() == Some(from)))
}

fn socket() -> tcp::Socket<'static> {
    let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 256 << 10]), tcp::SocketBuffer::new(vec![0; 128 << 10]));
    s.set_nagle_enabled(false);
    s.set_congestion_control(tcp::CongestionControl::Reno);
    // A model can think for minutes without a word: these tell that
    // apart from a machine that is gone.
    s.set_keep_alive(Some(smoltcp::time::Duration::from_secs(15)));
    s.set_timeout(Some(smoltcp::time::Duration::from_secs(90)));
    s
}

struct Shared {
    st: Mutex<State>,
    changed: Condvar,
    stop: AtomicBool,
}

impl Shared {
    fn start(st: State) -> Result<Arc<Shared>, String> {
        let udp = st.udp.try_clone().map_err(|e| e.to_string())?;
        let sh = Arc::new(Shared { st: Mutex::new(st), changed: Condvar::new(), stop: AtomicBool::new(false) });
        let run = sh.clone();
        thread::spawn(move || run.run(udp));
        Ok(sh)
    }

    fn close(&self) {
        self.stop.store(true, SeqCst);
        self.lock().closed = true;
        self.changed.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap()
    }
    /// Waits for something to happen, but not long: Ctrl-C has to be seen too.
    fn wait<'a>(&self, g: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait_timeout(g, Duration::from_millis(100)).unwrap().0
    }

    /// Takes what comes from the network, until the tunnel closes.
    fn run(&self, udp: UdpSocket) {
        let mut buf = vec![0u8; 65536];
        let mut ticked = Instant::now();
        while !self.stop.load(SeqCst) {
            let idle = self.lock().idle();
            let _ = udp.set_read_timeout(Some(idle));
            let got = udp.recv_from(&mut buf);
            let mut st = self.lock();
            match got {
                Ok((n, from)) => st.incoming(&buf[..n], from),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => {
                    // The network went away, or Windows reports an earlier
                    // packet as refused: try again in a moment.
                    drop(st);
                    thread::sleep(Duration::from_millis(20));
                    st = self.lock();
                }
            }
            if ticked.elapsed() >= TICK {
                st.tick();
                ticked = Instant::now();
            }
            st.pump();
            drop(st);
            self.changed.notify_all();
        }
    }
}

/// A running tunnel; closed when the last user of it is gone.
pub struct Tunnel {
    sh: Arc<Shared>,
    pub allowed: Vec<IpCidr>,
    pub has_dns: bool,
}

impl Tunnel {
    pub fn up(c: &WireGuard) -> Result<Tunnel, String> {
        let private = key(&c.private_key).map_err(|e| format!("private key: {e}"))?;
        let public = key(&c.peer_public_key).map_err(|e| format!("peer public key: {e}"))?;
        let allowed = ranges(&c.allowed_ips)?;
        let ip = |what: &str, s: &str| -> Result<IpAddr, String> {
            s.split('/').next().unwrap_or("").trim().parse().map_err(|_| format!("tunnel {what} {s:?}: not an IP address"))
        };
        let addr = ip("address", &c.address)?;
        let peer = c
            .endpoint
            .to_socket_addrs()
            .map_err(|e| format!("endpoint {:?}: {e}", c.endpoint))?
            .next()
            .ok_or_else(|| format!("endpoint {:?}: no address", c.endpoint))?;
        // Not connected to the peer: it goes on working when this device
        // changes networks.
        let udp = UdpSocket::bind(if peer.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).map_err(|e| e.to_string())?;

        let peer = Peer::new(private, public, Some(At::Direct(peer)), allowed.clone());
        let mut st = State::new(udp, addr, c.mtu, vec![peer], None);
        if !c.dns.is_empty() {
            st.dns = Some(st.sockets.add(dns::Socket::new(&[ip("DNS", &c.dns)?.into()], vec![])));
        }
        let has_dns = st.dns.is_some();
        st.handshake(); // at once, so that the status is right before the first message
        Ok(Tunnel { sh: Shared::start(st)?, allowed, has_dns })
    }

    /// How long ago the peer last answered a handshake.
    pub fn last_handshake(&self) -> Option<Duration> {
        self.sh.lock().peers[0].tunn.time_since_last_handshake()
    }

    /// Waits a little for the first handshake, for the status line.
    pub fn wait_handshake(&self, most: Duration) {
        let end = Instant::now() + most;
        let mut st = self.sh.lock();
        while st.peers[0].tunn.time_since_last_handshake().is_none() && Instant::now() < end {
            st = self.sh.wait(st);
        }
    }

    pub fn routes(&self, ip: IpAddr) -> bool {
        self.allowed.iter().any(|r| r.contains_addr(&IpAddress::from(ip)))
    }

    fn no_answer(&self, st: &State, what: &str) -> io::Error {
        let secs = DIAL_TIMEOUT.as_secs();
        io::Error::new(
            ErrorKind::TimedOut,
            match st.peers[0].tunn.time_since_last_handshake() {
                None => format!(
                    "no WireGuard handshake with the home peer after {secs}s: UDP may be blocked on this network, \
                     the model machine or its relay off, or this key in use on another device right now"
                ),
                Some(_) => format!(
                    "the tunnel is up but {what} did not answer within {secs}s: is the machine on and allowed for this peer?"
                ),
            },
        )
    }

    /// Looks name up with the DNS server inside the tunnel.
    pub fn resolve(&self, name: &str) -> io::Result<IpAddr> {
        let end = Instant::now() + DIAL_TIMEOUT;
        let mut st = self.sh.lock();
        let s = &mut *st;
        let h = s.dns.ok_or_else(|| io::Error::other("the tunnel has no DNS server"))?;
        let q = s
            .sockets
            .get_mut::<dns::Socket>(h)
            .start_query(s.iface.context(), name, DnsQueryType::A)
            .map_err(|e| io::Error::other(format!("{name}: {e}")))?;
        s.pump();
        loop {
            let sock = st.sockets.get_mut::<dns::Socket>(h);
            match sock.get_query_result(q) {
                Ok(ips) => {
                    return ips.first().map(|i| (*i).into()).ok_or_else(|| io::Error::other(format!("{name}: no address")))
                }
                Err(dns::GetQueryResultError::Failed) => {
                    return Err(io::Error::new(ErrorKind::NotFound, format!("{name}: not found by the tunnel's DNS server")))
                }
                Err(dns::GetQueryResultError::Pending) => {}
            }
            if st.closed || stop::check().is_err() || Instant::now() >= end {
                st.sockets.get_mut::<dns::Socket>(h).cancel_query(q);
                return Err(ended(&st).unwrap_or_else(|| self.no_answer(&st, "its DNS server")));
            }
            st = self.sh.wait(st);
        }
    }

    pub fn connect(&self, to: SocketAddr) -> io::Result<Conn> {
        let end = Instant::now() + DIAL_TIMEOUT;
        let nudge = Instant::now() + NUDGE;
        let mut sock = socket();
        let mut st = self.sh.lock();
        if st.closed {
            return Err(ended(&st).unwrap());
        }
        let s = &mut *st;
        s.port = if s.port == u16::MAX { 49152 } else { s.port + 1 };
        sock.connect(s.iface.context(), to, s.port).map_err(|e| io::Error::other(format!("{to}: {e}")))?;
        let h = s.sockets.add(sock);
        s.open += 1;
        s.pump();
        let conn = Conn { sh: self.sh.clone(), h };
        loop {
            let err = match st.sockets.get::<tcp::Socket>(h).state() {
                tcp::State::SynSent | tcp::State::SynReceived => {
                    if st.closed || stop::check().is_err() || Instant::now() >= end {
                        Some(ended(&st).unwrap_or_else(|| self.no_answer(&st, &to.to_string())))
                    } else {
                        if Instant::now() >= nudge && st.nudged.is_none_or(|t| t.elapsed() > DIAL_TIMEOUT) {
                            st.nudged = Some(Instant::now()); // once for all that wait
                            st.handshake();
                        }
                        None
                    }
                }
                tcp::State::Closed => Some(ErrorKind::ConnectionRefused.into()),
                _ => {
                    drop(st);
                    return Ok(conn);
                }
            };
            if let Some(e) = err {
                drop(st); // conn locks it again to clean up
                return Err(e);
            }
            st = self.sh.wait(st);
        }
    }
}

/// Why a wait should end early.
fn ended(st: &State) -> Option<io::Error> {
    if let Err(e) = stop::check() {
        return Some(e);
    }
    st.closed.then(|| io::Error::new(ErrorKind::ConnectionAborted, "the tunnel was closed"))
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.sh.close();
    }
}

/// A device that may connect to a Host.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
    pub public_key: String,
    pub ip: Ipv4Addr,
}

/// The machine with the model, for the devices it knows. They reach one port
/// at one address inside the tunnel, and nothing else.
pub struct Host {
    sh: Arc<Shared>,
}

impl Host {
    pub fn up(private: &str, ip: Ipv4Addr, port: u16, udp: UdpSocket, door: Option<Door>) -> Result<Host, String> {
        let private = key(private)?;
        let public = *PublicKey::from(&StaticSecret::from(private)).as_bytes();
        let own = Own { private, public, mark: relay::mark_key(&public), door, port, waiting: vec![] };
        let mut st = State::new(udp, ip.into(), MTU, vec![], Some(own));
        st.tick(); // the relay hears from this machine at once
        st.pump();
        Ok(Host { sh: Shared::start(st)? })
    }

    /// Lets these devices in and no others; one that is gone from the list is
    /// cut off at once.
    pub fn allow(&self, devices: &[Device]) -> Result<(), String> {
        let mut st = self.sh.lock();
        let st = &mut *st;
        let own = st.own.as_ref().expect("a host");
        let mut peers = vec![];
        for d in devices {
            let public = key(&d.public_key).map_err(|e| format!("{}: {e}", d.name))?;
            let allowed = vec![IpCidr::new(IpAddr::V4(d.ip).into(), 32)];
            let same = |p: &Peer| p.public == public && p.allowed == allowed;
            let mut peer = match st.peers.iter().position(same) {
                Some(i) => st.peers.swap_remove(i),
                None => loop {
                    let p = Peer::new(own.private, public, None, allowed.clone());
                    if !peers.iter().chain(&st.peers).any(|o: &Peer| o.index == p.index) {
                        break p;
                    }
                },
            };
            peer.name = d.name.clone();
            peers.push(peer);
        }
        let gone = std::mem::replace(&mut st.peers, peers);
        for (_, s) in st.sockets.iter_mut() {
            if let Socket::Tcp(s) = s {
                if s.remote_endpoint().is_some_and(|r| gone.iter().any(|p| p.has(r.addr.into()))) {
                    s.abort();
                }
            }
        }
        Ok(())
    }

    /// The next connection of a device, if one comes within a moment.
    pub fn accept(&self) -> Option<Conn> {
        let mut st = self.sh.lock();
        for wait in [true, false] {
            let s = &mut *st;
            let own = s.own.as_mut().expect("a host");
            let mut taken = None;
            own.waiting.retain(|h| {
                let sock = s.sockets.get::<tcp::Socket>(*h);
                match sock.state() {
                    tcp::State::Listen | tcp::State::SynReceived => true,
                    tcp::State::Closed => {
                        s.sockets.remove(*h);
                        false
                    }
                    _ if taken.is_none() => {
                        taken = Some(*h);
                        false
                    }
                    _ => true,
                }
            });
            if let Some(h) = taken {
                s.open += 1;
                return Some(Conn { sh: self.sh.clone(), h });
            }
            if wait {
                st = self.sh.wait(st);
            }
        }
        None
    }

    /// Whether the relay answers; None without one.
    pub fn relayed(&self) -> Option<bool> {
        self.sh.lock().own.as_ref()?.door.as_ref().map(Door::is_open)
    }

    /// The relay's name leads elsewhere now.
    pub fn moved(&self, to: SocketAddr) {
        if let Some(d) = self.sh.lock().own.as_mut().and_then(|o| o.door.as_mut()) {
            d.at = to;
        }
    }

    /// The devices whose tunnel is up. nr makes a new handshake every two
    /// minutes while it is used.
    pub fn connected(&self) -> Vec<String> {
        let st = self.sh.lock();
        let up = |p: &&Peer| p.tunn.time_since_last_handshake().is_some_and(|t| t < Duration::from_secs(180));
        st.peers.iter().filter(up).map(|p| p.name.clone()).collect()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.sh.close();
    }
}

/// A TCP connection through the tunnel.
pub struct Conn {
    sh: Arc<Shared>,
    h: SocketHandle,
}

impl Conn {
    pub fn recv(&self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let mut st = self.sh.lock();
        loop {
            match st.sockets.get_mut::<tcp::Socket>(self.h).recv_slice(b) {
                Ok(0) => {}
                Ok(n) => {
                    st.pump(); // there is room again: tell the other end
                    return Ok(n);
                }
                Err(tcp::RecvError::Finished) => return Ok(0),
                Err(tcp::RecvError::InvalidState) => {
                    return Err(ended(&st).unwrap_or_else(|| io::Error::new(ErrorKind::ConnectionReset, "the connection was lost")))
                }
            }
            if let Some(e) = ended(&st) {
                return Err(e);
            }
            st = self.sh.wait(st);
        }
    }

    pub fn send(&self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let mut st = self.sh.lock();
        loop {
            match st.sockets.get_mut::<tcp::Socket>(self.h).send_slice(b) {
                Ok(0) => {}
                Ok(n) => {
                    st.pump();
                    return Ok(n);
                }
                Err(_) => {
                    return Err(ended(&st).unwrap_or_else(|| io::Error::new(ErrorKind::BrokenPipe, "the connection was lost")))
                }
            }
            if let Some(e) = ended(&st) {
                return Err(e);
            }
            st = self.sh.wait(st);
        }
    }

    /// Says that nothing more follows, and waits until all of it has arrived
    /// and, for a moment, until the other end is done too.
    pub fn finish(&self) {
        let mut st = self.sh.lock();
        st.sockets.get_mut::<tcp::Socket>(self.h).close();
        st.pump();
        let mut arrived = None;
        while ended(&st).is_none() {
            match st.sockets.get::<tcp::Socket>(self.h).state() {
                tcp::State::Closed | tcp::State::TimeWait => return,
                tcp::State::FinWait2 if arrived.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(10) => return,
                _ => {}
            }
            st = self.sh.wait(st);
        }
    }

    /// Ends it now, unless both ends are done.
    pub fn abort(&self) {
        let mut st = self.sh.lock();
        let s = st.sockets.get_mut::<tcp::Socket>(self.h);
        if s.state() != tcp::State::TimeWait {
            s.abort();
        }
        st.pump();
        drop(st);
        self.sh.changed.notify_all();
    }
}

impl Read for Conn {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.recv(b)
    }
}

impl Write for Conn {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.send(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Conn {
    /// Resets rather than closes: a stopped reply should stop on the server too.
    fn drop(&mut self) {
        self.abort();
        let mut st = self.sh.lock();
        st.sockets.remove(self.h);
        st.open -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_wg_quick_conf() {
        let (a, b) = (new_key(), new_key());
        let conf = |b: &str| format!(
            "[Interface]\nPrivateKey = {a}\nAddress = 10.7.0.3/24, fd00::3/64\nDNS = 10.7.0.1\n\n\
             [Peer] # home\nPublicKey = {b}\nEndpoint = 127.0.0.1:51820\nAllowedIPs = 10.7.0.0/24, 10.8.0.0/24\n\
             [Peer]\nPublicKey = other=\n",
        );
        let c = parse_conf(&conf(&b)).unwrap();
        assert_eq!((c.private_key.as_str(), c.address.as_str(), c.dns.as_str()), (a.as_str(), "10.7.0.3/24", "10.7.0.1"));
        assert_eq!((c.peer_public_key.as_str(), c.allowed_ips.as_str()), (b.as_str(), "10.7.0.0/24, 10.8.0.0/24"));
        assert!(peer_block(&c).contains("AllowedIPs = 10.7.0.3/32"));
        assert!(parse_conf(&conf("short")).is_err());
        assert!(parse_conf("[Interface]\nPrivateKey = x\n").is_err());
        assert!(ranges("10.0.0.0").is_err());
    }

    #[test]
    fn packets_are_as_small_as_the_conf_says() {
        // What the first packet of a connection tells the server to send at most.
        let segment = |c: &WireGuard| {
            let mut dev = Queues::new(c.mtu);
            let mut iface = Interface::new(Config::new(HardwareAddress::Ip), &mut dev, Now::now());
            iface.update_ip_addrs(|a| a.push(IpCidr::new("10.7.0.3".parse().unwrap(), 0)).unwrap());
            let mut sock = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 9000]), tcp::SocketBuffer::new(vec![0; 9000]));
            sock.connect(iface.context(), SocketAddr::from(([10, 7, 0, 1], 8080)), 50000).unwrap();
            let mut sockets = SocketSet::new(vec![]);
            sockets.add(sock);
            iface.poll(Now::now(), &mut dev, &mut sockets);
            let p = dev.tx.pop_front().unwrap();
            assert_eq!(p[40..42], [2, 4], "the option for it comes first");
            u16::from_be_bytes([p[42], p[43]])
        };
        let (a, b) = (new_key(), new_key());
        let conf = |mtu: &str| parse_conf(&format!(
            "[Interface]\nPrivateKey = {a}\nAddress = 10.7.0.3/32\n{mtu}\n[Peer]\nPublicKey = {b}\nEndpoint = 127.0.0.1:1\n"
        ));
        for (line, want) in [("", 1360), ("MTU = 1280", 1280), ("MTU = 9000", 1420), ("mtu=1", 576)] {
            let c = conf(line).unwrap();
            assert_eq!(segment(&c), want - 40, "{line}");
            assert_eq!(segment(&WireGuard::from_json(&c.to_json())), want - 40, "{line}, saved and read again");
        }
        assert!(conf("MTU = big").is_err());
    }

    #[test]
    fn a_bad_key_is_not_shown() {
        let c = WireGuard { private_key: "secret-typo".into(), ..Default::default() };
        let e = Tunnel::up(&c).err().unwrap();
        assert!(!e.contains("secret"), "{e}");
    }
}
