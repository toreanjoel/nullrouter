//! Where a connection goes: through the tunnel, or straight to a machine on
//! this network. Never to the internet: nr has no encryption of its own
//! outside the tunnel.

use crate::{
    stop,
    wg::{Conn, Tunnel, DIAL_TIMEOUT},
};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};

pub enum Stream {
    Tunnel(Conn),
    Direct(TcpStream),
}

/// This computer, the local network, or a private range such as a VPN's.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_loopback() || a.is_private() || a.is_link_local() || (o[0] == 100 && o[1] & 0xc0 == 64)
        }
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(v4) => is_private(v4.into()),
            None => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
        },
    }
}

pub fn dial(tunnel: Option<&Arc<Tunnel>>, host: &str, port: u16) -> io::Result<Stream> {
    let r = connect(tunnel, host, port);
    let here = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    match r {
        Err(e) if e.kind() == ErrorKind::ConnectionRefused && here => Err(io::Error::new(
            ErrorKind::ConnectionRefused,
            format!("nothing listens on port {port} of this machine. Is the model server running?"),
        )),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Err(io::Error::new(
            ErrorKind::ConnectionRefused,
            format!(
                "{host} answered, but nothing accepts connections on port {port} there. Is the model server running, \
                 and does it listen on 0.0.0.0 and not only 127.0.0.1?"
            ),
        )),
        r => r,
    }
}

fn connect(tunnel: Option<&Arc<Tunnel>>, host: &str, port: u16) -> io::Result<Stream> {
    let ips: Vec<IpAddr> = match (host.parse::<IpAddr>(), tunnel) {
        (Ok(ip), _) => vec![ip],
        (Err(_), Some(t)) if t.has_dns && host != "localhost" => vec![t.resolve(host)?],
        _ => (host, port).to_socket_addrs().map_err(|e| io::Error::new(e.kind(), format!("{host}: {e}")))?.map(|a| a.ip()).collect(),
    };
    if let Some(t) = tunnel {
        if let Some(ip) = ips.iter().find(|ip| t.routes(**ip)) {
            return t.connect(SocketAddr::new(*ip, port)).map(Stream::Tunnel);
        }
    }
    let s = direct(host, port, ips)?;
    keep_alive(&s);
    s.set_read_timeout(Some(Duration::from_millis(200)))?; // to see Ctrl-C
    Ok(Stream::Direct(s))
}

/// A connection outside the tunnel, to a private address.
pub fn private(host: &str, port: u16) -> io::Result<TcpStream> {
    direct(host, port, (host, port).to_socket_addrs()?.map(|a| a.ip()).collect())
}

fn direct(host: &str, port: u16, ips: Vec<IpAddr>) -> io::Result<TcpStream> {
    let mut last = io::Error::new(
        ErrorKind::PermissionDenied,
        format!(
            "{host} is on the public internet, and nr does not encrypt outside its tunnel. \
             Reach it through WireGuard instead"
        ),
    );
    for ip in ips.into_iter().filter(|ip| is_private(*ip)) {
        match connect_direct(SocketAddr::new(ip, port)) {
            Ok(s) => {
                s.set_nodelay(true)?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Has the system check that the other end is still there, as often as the
/// tunnel does. A model can think for minutes without a word, and a network
/// that is gone is just as silent.
#[cfg(unix)]
fn keep_alive(s: &TcpStream) {
    #[cfg(target_vendor = "apple")]
    use libc::TCP_KEEPALIVE as IDLE;
    #[cfg(not(target_vendor = "apple"))]
    use libc::TCP_KEEPIDLE as IDLE;
    use libc::{c_int, IPPROTO_TCP, SOL_SOCKET, SO_KEEPALIVE, TCP_KEEPCNT, TCP_KEEPINTVL};
    let fd = std::os::fd::AsRawFd::as_raw_fd(s);
    for (level, name, v) in [(SOL_SOCKET, SO_KEEPALIVE, 1), (IPPROTO_TCP, IDLE, 15), (IPPROTO_TCP, TCP_KEEPINTVL, 15), (IPPROTO_TCP, TCP_KEEPCNT, 5)] {
        let v: c_int = v;
        unsafe { libc::setsockopt(fd, level, name, (&raw const v).cast(), size_of::<c_int>() as libc::socklen_t) };
    }
}

#[cfg(windows)]
fn keep_alive(s: &TcpStream) {
    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(s: usize, level: i32, name: i32, v: *const i32, len: i32) -> i32;
    }
    let s = std::os::windows::io::AsRawSocket::as_raw_socket(s) as usize;
    // SO_KEEPALIVE, then TCP_KEEPIDLE, TCP_KEEPINTVL and TCP_KEEPCNT.
    for (level, name, v) in [(0xffff, 8, 1), (6, 3, 15), (6, 17, 15), (6, 16, 5)] {
        unsafe { setsockopt(s, level, name, &v, 4) };
    }
}

/// Connects in a thread of its own, as nothing can interrupt it.
fn connect_direct(to: SocketAddr) -> io::Result<TcpStream> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || tx.send(TcpStream::connect_timeout(&to, DIAL_TIMEOUT)));
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(r) => return r,
            Err(_) => stop::check()?,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Tunnel(c) => c.read(b),
            Stream::Direct(c) => loop {
                match c.read(b) {
                    // Nothing yet. Elsewhere than on Windows, TimedOut means
                    // that the other end is gone.
                    Err(e) if e.kind() == ErrorKind::WouldBlock || (cfg!(windows) && e.kind() == ErrorKind::TimedOut) => {
                        stop::check()?;
                    }
                    r => return r,
                }
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Tunnel(c) => c.write(b),
            Stream::Direct(c) => c.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_addresses_without_the_tunnel() {
        for ip in ["127.0.0.1", "10.0.0.9", "192.168.1.2", "172.16.0.1", "100.64.0.1", "169.254.1.1", "::1", "fd00::1", "fe80::1", "::ffff:10.0.0.1"] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "0.0.0.0", "2606:4700::1", "::ffff:8.8.8.8"] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
        let e = dial(None, "8.8.8.8", 80).err().unwrap();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    }

    /// Without it a reply over a network that went away would never end.
    #[cfg(unix)]
    #[test]
    fn a_direct_connection_checks_the_other_end() {
        let _g = crate::tests::alone();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let Ok(Stream::Direct(c)) = dial(None, "127.0.0.1", l.local_addr().unwrap().port()) else { panic!("no connection") };
        let get = |level, name| {
            let (mut v, mut n) = (0 as libc::c_int, 4 as libc::socklen_t);
            let r = unsafe { libc::getsockopt(std::os::fd::AsRawFd::as_raw_fd(&c), level, name, (&raw mut v).cast(), &mut n) };
            assert_eq!(r, 0);
            v
        };
        assert_ne!(get(libc::SOL_SOCKET, libc::SO_KEEPALIVE), 0);
        assert_eq!((get(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL), get(libc::IPPROTO_TCP, libc::TCP_KEEPCNT)), (15, 5));
    }
}
