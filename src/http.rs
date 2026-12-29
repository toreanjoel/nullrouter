//! The little of HTTP/1.1 nr needs: one request per connection, and a reply
//! read as it comes.

use crate::{net, wg::Tunnel};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    sync::Arc,
};

pub struct Url {
    pub host: String,
    pub port: u16,
    pub path: String,
    authority: String,
}

pub fn parse_url(raw: &str) -> Result<Url, String> {
    let bad = || format!("not an address nr can use: {raw:?}");
    if raw.starts_with("https://") {
        return Err(format!(
            "{raw}: nr has no HTTPS. It is for models on your own hardware: use http:// with an address on your network or behind the tunnel"
        ));
    }
    let rest = raw.strip_prefix("http://").unwrap_or(raw);
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if raw.bytes().any(|b| b <= b' ' || b == 127) || authority.contains('@') {
        return Err(bad());
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, p) = v6.split_once(']').ok_or_else(bad)?;
        (h, p.strip_prefix(':'))
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return Err(bad());
    }
    let port = port.map_or(Ok(80), |p| p.parse()).map_err(|_| bad())?;
    Ok(Url { host: host.into(), port, path: path.into(), authority: authority.into() })
}

/// Why there is no reply.
#[derive(Debug)]
pub enum Fail {
    Bad(String),     // the request itself: nothing was sent
    Dial(io::Error), // no connection could be made
    Talk(io::Error), // there was one
}

impl From<String> for Fail {
    fn from(e: String) -> Fail {
        Fail::Bad(e)
    }
}

pub struct Response {
    pub status: u16,
    pub reason: String,
    pub body: BufReader<Body<BufReader<net::Stream>>>,
}

pub fn request(tunnel: Option<&Arc<Tunnel>>, method: &str, url: &str, key: &str, body: &[u8]) -> Result<Response, Fail> {
    let u = parse_url(url)?;
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: nr\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        u.path, u.authority, body.len()
    );
    if !key.is_empty() {
        if key.bytes().any(|b| b < b' ' || b == 127) {
            return Err(Fail::Bad("the server's key has characters a key can't have".into()));
        }
        head += &format!("Authorization: Bearer {key}\r\n");
    }
    head += "\r\n";
    let mut c = net::dial(tunnel, &u.host, u.port).map_err(Fail::Dial)?;
    let mut all = head.into_bytes();
    all.extend_from_slice(body);
    c.write_all(&all).map_err(Fail::Talk)?;
    read_response(BufReader::new(c)).map_err(Fail::Talk)
        .map(|(status, reason, body)| Response { status, reason, body: BufReader::new(body) })
}

fn invalid(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not a reply nr understands: {why}"))
}

/// One line of at most 16 KB, without its end.
fn line(r: &mut impl BufRead) -> io::Result<String> {
    let mut b = Vec::new();
    r.by_ref().take(16 << 10).read_until(b'\n', &mut b)?;
    if b.last() != Some(&b'\n') {
        return Err(if b.len() < 16 << 10 { io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection") } else { invalid("a line too long") });
    }
    Ok(String::from_utf8_lossy(&b).trim_end().to_string())
}

fn read_response<R: BufRead>(mut r: R) -> io::Result<(u16, String, Body<R>)> {
    loop {
        let first = line(&mut r)?;
        let rest = first.strip_prefix("HTTP/1.").and_then(|s| s.split_once(' ')).ok_or_else(|| invalid("no HTTP status"))?.1;
        let status: u16 = rest.get(..3).and_then(|s| s.parse().ok()).ok_or_else(|| invalid("no HTTP status"))?;
        let mut size = Size::ToEnd;
        for n in 0.. {
            let h = line(&mut r)?;
            if h.is_empty() {
                break;
            }
            if n > 200 {
                return Err(invalid("too many headers"));
            }
            let Some((k, v)) = h.split_once(':') else { continue };
            let v = v.trim();
            if k.eq_ignore_ascii_case("transfer-encoding") && v.to_lowercase().contains("chunked") {
                size = Size::Chunk { left: 0, first: true };
            } else if k.eq_ignore_ascii_case("content-length") && matches!(size, Size::ToEnd) {
                size = Size::Left(v.parse().map_err(|_| invalid("a bad length"))?);
            }
        }
        if status >= 200 {
            return Ok((status, rest.to_string(), Body { r, size }));
        }
    }
}

enum Size {
    ToEnd,
    Left(u64),
    Chunk { left: u64, first: bool },
    Done,
}

/// A reply's body, with any chunking taken off.
pub struct Body<R> {
    r: R,
    size: Size,
}

impl<R> Body<R> {
    /// Whether the server marks where the reply ends. Without that, the end
    /// looks the same as a connection that was closed too early.
    pub fn is_marked(&self) -> bool {
        !matches!(self.size, Size::ToEnd)
    }
}

impl<R: BufRead> Read for Body<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        if let Size::Chunk { left: 0, first } = self.size {
            if !first {
                line(&mut self.r)?; // the end of the chunk before
            }
            let l = line(&mut self.r)?;
            let n = u64::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).map_err(|_| invalid("a bad chunk"))?;
            self.size = if n == 0 { Size::Done } else { Size::Chunk { left: n, first: false } };
        }
        let left = match &mut self.size {
            Size::ToEnd => return self.r.read(b),
            Size::Done | Size::Left(0) => return Ok(0),
            Size::Left(n) => n,
            Size::Chunk { left, .. } => left,
        };
        let most = b.len().min((*left).min(usize::MAX as u64) as usize);
        let n = self.r.read(&mut b[..most])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the reply was cut off"));
        }
        *left -= n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(raw: &str) -> io::Result<String> {
        // One byte at a time: nothing may depend on how the network cuts it.
        let r = BufReader::with_capacity(1, raw.as_bytes());
        let (_, _, mut b) = read_response(r)?;
        let mut s = String::new();
        b.read_to_string(&mut s)?;
        Ok(s)
    }

    #[test]
    fn bodies() {
        assert_eq!(body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n1;x=y\r\n!\r\n0\r\n\r\n").unwrap(), "hello!");
        assert_eq!(body("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nokXX").unwrap(), "ok");
        assert_eq!(body("HTTP/1.0 200 OK\r\n\r\nto the end").unwrap(), "to the end");
        assert_eq!(body("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\na").unwrap(), "a");
    }

    #[test]
    fn a_cut_off_reply_is_an_error() {
        assert!(body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel").is_err());
        assert!(body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n").is_err());
        assert!(body("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort").is_err());
        assert!(body("SSH-2.0-OpenSSH\r\n").is_err());
    }

    #[test]
    fn urls() {
        let u = parse_url("http://10.0.0.9:8080/v1/models").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("10.0.0.9", 8080, "/v1/models"));
        let u = parse_url("http://[fd00::1]:81/v1").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("fd00::1", 81));
        assert_eq!(parse_url("http://rig/v1").unwrap().port, 80);
        for bad in ["https://api.example.com/v1", "http://", "http://a b/", "http://a:b/", "http://x/\r\nHost: y"] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }
}
