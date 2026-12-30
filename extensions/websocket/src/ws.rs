//! The WebSocket protocol (RFC 6455), client and server side: the opening handshake,
//! frames, fragments, and the closing one. No extensions.

use sc_net::http::{find, has_word, read_head, read_lines, write_head, Head, Url};
use std::io::{self, BufReader, Read, Write};

/// A message, all its fragments together.
const MAX: usize = 64 << 20;

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    /// Code and reason, when the peer gave them.
    Close(Option<(u16, String)>),
}

#[derive(Debug)]
pub enum Error {
    /// Nothing complete came within the stream's time limit; read again.
    Waiting,
    Closed,
    /// The peer broke the protocol; it was told why.
    Protocol(&'static str),
    Io(io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Waiting => f.write_str("timed out"),
            Error::Closed => f.write_str("closed"),
            Error::Protocol(s) => write!(f, "protocol error: {s}"),
            Error::Io(e) => e.fmt(f),
        }
    }
}

fn io_err(e: io::Error) -> Error {
    if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) { Error::Waiting } else { Error::Io(e) }
}

/// Unpredictable, as the masks have to be: the hasher's keys come from the system.
fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

fn accept_key(key: &str) -> Result<String, String> {
    let hash = sc_crypt::hash(sc_crypt::Kind::Sha1, format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
    Ok(sc_net::bytes::base64(&hash.map_err(|e| e.to_string())?))
}

pub struct WebSocket<S> {
    s: S,
    /// The client masks what it sends, the server must not.
    client: bool,
    /// Bytes read, not yet whole frames.
    input: Vec<u8>,
    /// The message whose fragments are coming: whether it is text, and its bytes.
    part: Option<(bool, Vec<u8>)>,
    close_sent: bool,
    closed: bool,
}

/// Opens a connection over a stream to `url`'s host. `headers` are added to the
/// request, one with a name of ours takes its place.
pub fn connect<S: Read + Write>(s: S, url: &Url, headers: &[(String, String)]) -> Result<(WebSocket<S>, Head), String> {
    let key = sc_net::bytes::base64(&[random().to_le_bytes(), random().to_le_bytes()].concat());
    let mut all: Vec<(String, String)> = [("Host", url.host_port().as_str()), ("Connection", "Upgrade"), ("Upgrade", "websocket"), ("Sec-WebSocket-Version", "13"), ("Sec-WebSocket-Key", &key)]
        .iter()
        .filter(|h| find(headers, h.0).is_none())
        .map(|h| (h.0.to_string(), h.1.to_string()))
        .collect();
    all.extend(headers.iter().cloned());
    let key = find(&all, "sec-websocket-key").unwrap_or("").to_string();
    let mut r = BufReader::new(s);
    r.get_mut().write_all(write_head("GET", &url.target, &all).map_err(|e| e.to_string())?.as_bytes()).map_err(|e| e.to_string())?;
    let head = read_head(&mut r).map_err(|e| e.to_string())?;
    let h = &head.headers;
    let refused = |why: &str| Err(format!("HTTP {} {}: {why}", head.status, head.reason));
    if head.status != 101 {
        return refused("no WebSocket here");
    }
    if !has_word(h, "upgrade", "websocket") || !has_word(h, "connection", "upgrade") {
        return refused("the answer does not switch to WebSocket");
    }
    if find(h, "sec-websocket-accept") != Some(&accept_key(&key)?) {
        return refused("wrong Sec-WebSocket-Accept");
    }
    if find(h, "sec-websocket-protocol").is_some_and(|p| !has_word(&all, "sec-websocket-protocol", p)) {
        return refused("a subprotocol that was not offered");
    }
    let input = r.buffer().to_vec();
    Ok((WebSocket::new(r.into_inner(), true, input), head))
}

/// Answers a client's opening handshake. `seen` gets the request line and the headers.
pub fn accept<S: Read + Write>(s: S, seen: impl FnOnce(&str, &[(String, String)])) -> Result<WebSocket<S>, String> {
    let mut r = BufReader::new(s);
    let (first, h) = read_lines(&mut r).map_err(|e| e.to_string())?;
    seen(&first, &h);
    let key = find(&h, "sec-websocket-key").filter(|k| k.len() == 24);
    let version = find(&h, "sec-websocket-version") == Some("13");
    let ok = first.starts_with("GET ") && first.ends_with(" HTTP/1.1") && has_word(&h, "upgrade", "websocket") && has_word(&h, "connection", "upgrade");
    let (Some(key), true, true) = (key, version, ok) else {
        let status = if ok && !version { "426 Upgrade Required\r\nSec-WebSocket-Version: 13" } else { "400 Bad Request" };
        let _ = r.get_mut().write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes());
        return Err("not a WebSocket request".into());
    };
    let answer = format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(key)?);
    r.get_mut().write_all(answer.as_bytes()).map_err(|e| e.to_string())?;
    let input = r.buffer().to_vec();
    Ok(WebSocket::new(r.into_inner(), false, input))
}

struct Frame {
    fin: bool,
    op: u8,
    data: Vec<u8>,
}

/// Codes a peer may send (RFC 6455, 7.4).
fn valid_code(c: u16) -> bool {
    matches!(c, 1000..=1003 | 1007..=1014 | 3000..=4999)
}

impl<S: Read + Write> WebSocket<S> {
    fn new(s: S, client: bool, input: Vec<u8>) -> Self {
        WebSocket { s, client, input, part: None, close_sent: false, closed: false }
    }

    pub fn stream(&mut self) -> &mut S {
        &mut self.s
    }

    /// The first whole frame of `input`.
    fn frame(&mut self) -> Result<Option<Frame>, (u16, &'static str)> {
        let bad = |s| Err((1002, s));
        let b = &self.input;
        if b.len() < 2 {
            return Ok(None);
        }
        let (fin, op, masked) = (b[0] & 0x80 != 0, b[0] & 15, b[1] & 0x80 != 0);
        if b[0] & 0x70 != 0 {
            return bad("reserved bits");
        }
        if !matches!(op, 0..=2 | 8..=10) {
            return bad("unknown opcode");
        }
        if masked == self.client {
            return bad(if masked { "a masked frame from the server" } else { "an unmasked frame from the client" });
        }
        let short = (b[1] & 0x7F) as usize;
        if op >= 8 && (!fin || short > 125) {
            return bad("a long or fragmented control frame");
        }
        let wide = match short {
            126 => 2,
            127 => 8,
            _ => 0,
        };
        let at = 2 + wide + if masked { 4 } else { 0 };
        if b.len() < at {
            return Ok(None);
        }
        let len = if wide == 0 { short as u64 } else { b[2..2 + wide].iter().fold(0, |n, x| n << 8 | *x as u64) };
        if len > (MAX - self.part.as_ref().map_or(0, |p| p.1.len())) as u64 {
            return Err((1009, "the message is too long"));
        }
        let end = at + len as usize;
        if b.len() < end {
            // The whole frame in one piece of memory.
            self.input.reserve(end - self.input.len());
            return Ok(None);
        }
        let mut data = b[at..end].to_vec();
        if masked {
            let mask = [b[at - 4], b[at - 3], b[at - 2], b[at - 1]];
            data.iter_mut().zip(mask.iter().cycle()).for_each(|(d, m)| *d ^= m);
        }
        self.input.drain(..end);
        Ok(Some(Frame { fin, op, data }))
    }

    fn message(&mut self, f: Frame) -> Result<Option<Message>, (u16, &'static str)> {
        let text = |b: Vec<u8>| String::from_utf8(b).map_err(|_| (1007, "text that is not UTF-8"));
        match f.op {
            8 => {
                let m = match f.data.len() {
                    0 => None,
                    1 => return Err((1002, "a close code of one byte")),
                    _ => {
                        let code = u16::from_be_bytes([f.data[0], f.data[1]]);
                        if !valid_code(code) {
                            return Err((1002, "an invalid close code"));
                        }
                        Some((code, text(f.data[2..].to_vec())?))
                    }
                };
                Ok(Some(Message::Close(m)))
            }
            9 => Ok(Some(Message::Ping(f.data))),
            10 => Ok(Some(Message::Pong(f.data))),
            op => {
                let (is_text, data) = match (op, self.part.take()) {
                    (0, Some((t, mut have))) => {
                        have.extend_from_slice(&f.data);
                        (t, have)
                    }
                    (0, None) => return Err((1002, "a continuation of nothing")),
                    (_, Some(_)) => return Err((1002, "a new message inside another")),
                    (op, None) => (op == 1, f.data),
                };
                if !f.fin {
                    self.part = Some((is_text, data));
                    return Ok(None);
                }
                Ok(Some(if is_text { Message::Text(text(data)?) } else { Message::Binary(data) }))
            }
        }
    }

    /// The next message. Pings and a close are answered here.
    pub fn read(&mut self) -> Result<Message, Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        loop {
            let got = match self.frame() {
                Ok(Some(f)) => self.message(f),
                Ok(None) => {
                    let mut buf = [0u8; 64 * 1024];
                    match self.s.read(&mut buf).map_err(io_err)? {
                        0 => {
                            self.closed = true;
                            return Err(if self.close_sent { Error::Closed } else { Error::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "the connection ended without a close")) });
                        }
                        n => self.input.extend_from_slice(&buf[..n]),
                    }
                    continue;
                }
                Err(e) => Err(e),
            };
            match got {
                Ok(None) => {}
                Ok(Some(m)) => {
                    match &m {
                        Message::Ping(b) if !self.close_sent => self.put(10, b)?,
                        Message::Close(c) => {
                            self.close(c.as_ref().map(|c| c.0))?;
                            self.closed = true;
                        }
                        _ => {}
                    }
                    return Ok(m);
                }
                Err((code, what)) => {
                    let _ = self.close(Some(code));
                    self.closed = true;
                    return Err(Error::Protocol(what));
                }
            }
        }
    }

    fn put(&mut self, op: u8, data: &[u8]) -> Result<(), Error> {
        let mut out = Vec::with_capacity(data.len() + 14);
        out.push(0x80 | op);
        let mask_bit = if self.client { 0x80 } else { 0 };
        match data.len() {
            n @ 0..=125 => out.push(mask_bit | n as u8),
            n @ 126..=0xFFFF => {
                out.push(mask_bit | 126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                out.push(mask_bit | 127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        if self.client {
            let mask = (random() as u32).to_le_bytes();
            out.extend_from_slice(&mask);
            out.extend(data.iter().zip(mask.iter().cycle()).map(|(d, m)| d ^ m));
        } else {
            out.extend_from_slice(data);
        }
        self.s.write_all(&out).and_then(|_| self.s.flush()).map_err(Error::Io)
    }

    pub fn send(&mut self, m: &Message) -> Result<(), Error> {
        if self.close_sent {
            return Err(Error::Closed);
        }
        match m {
            Message::Text(t) => self.put(1, t.as_bytes()),
            Message::Binary(b) => self.put(2, b),
            Message::Ping(b) | Message::Pong(b) if b.len() > 125 => Err(Error::Io(io::Error::new(io::ErrorKind::InvalidInput, "a ping holds at most 125 bytes"))),
            Message::Ping(b) => self.put(9, b),
            Message::Pong(b) => self.put(10, b),
            Message::Close(c) => self.close(c.as_ref().map(|c| c.0)),
        }
    }

    /// Asks for the end; the peer's answer comes from `read`.
    pub fn close(&mut self, code: Option<u16>) -> Result<(), Error> {
        if std::mem::replace(&mut self.close_sent, true) {
            return Ok(());
        }
        self.put(8, &code.map_or(Vec::new(), |c| c.to_be_bytes().to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads from a script, a time limit after each piece, and keeps what is written.
    struct Fake(Vec<Vec<u8>>, Vec<u8>);
    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let p = self.0.remove(0);
            if p.is_empty() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            b[..p.len()].copy_from_slice(&p);
            Ok(p.len())
        }
    }
    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.1.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn client(parts: &[&[u8]]) -> WebSocket<Fake> {
        WebSocket::new(Fake(parts.iter().map(|p| p.to_vec()).collect(), Vec::new()), true, Vec::new())
    }

    #[test]
    fn the_key_of_the_rfc() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ==").unwrap(), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn fragments_and_pieces() {
        let mut w = client(&[&[0x01], &[], &[3, b'H', b'e'], b"l", &[0x89, 2, b'h', b'i', 0x80, 2, b'l'], &[], b"o", &[0x82, 126, 1, 0], &[7; 256], &[0x88, 2, 3, 232]]);
        assert!(matches!(w.read(), Err(Error::Waiting)));
        assert_eq!(w.read().unwrap(), Message::Ping(b"hi".to_vec()));
        assert!(matches!(w.read(), Err(Error::Waiting)));
        assert_eq!(w.read().unwrap(), Message::Text("Hello".into()));
        assert_eq!(w.read().unwrap(), Message::Binary(vec![7; 256]));
        assert_eq!(w.read().unwrap(), Message::Close(Some((1000, String::new()))));
        assert!(matches!(w.read(), Err(Error::Closed)) && matches!(w.send(&Message::Text("x".into())), Err(Error::Closed)));
        // The pong and the close went out, masked.
        let out = &w.s.1;
        assert_eq!((out[0], out[1], out[2] ^ out[6], out[3] ^ out[7], out[8], out[9]), (0x8A, 0x82, b'h', b'i', 0x88, 0x82));
        assert_eq!([out[10] ^ out[14], out[11] ^ out[15]], [3, 232]);
    }

    #[test]
    fn what_breaks_the_protocol() {
        for (bytes, code) in [
            (&[0xC1, 0][..], 1002), (&[0x83, 0], 1002), (&[0x81, 0x80, 0, 0, 0, 0], 1002), (&[0x09, 0], 1002), (&[0x89, 126, 0, 126], 1002), (&[0x80, 0], 1002), (&[0x01, 0, 0x81, 0], 1002),
            (&[0x88, 1, 3], 1002), (&[0x88, 2, 3, 237], 1002), (&[0x81, 1, 0xFF], 1007), (&[0x88, 3, 3, 232, 0xFF], 1007), (&[0x82, 127, 0, 0, 0, 0, 255, 0, 0, 0], 1009), (&[0x82, 127, 255, 0, 0, 0, 0, 0, 0, 0], 1009),
        ] {
            let mut w = client(&[bytes]);
            assert!(matches!(w.read(), Err(Error::Protocol(_))), "{bytes:?}");
            let out = &w.s.1;
            assert_eq!((out[0], u16::from_be_bytes([out[2] ^ out[6], out[3] ^ out[7]])), (0x88, code), "{bytes:?}");
        }
        assert!(matches!(client(&[&[0x81]]).read(), Err(Error::Io(_))));
    }

    #[test]
    fn handshakes_that_do_not_fit() {
        let u = Url::parse("ws://h/").unwrap();
        let go = |r: &str| connect(Fake(vec![r.as_bytes().to_vec()], Vec::new()), &u, &[("Sec-WebSocket-Key".into(), "dGhlIHNhbXBsZSBub25jZQ==".into())]).map(|w| w.0.input).err();
        let ok = "HTTP/1.1 101 X\r\nUpgrade: WebSocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\nrest";
        assert_eq!(go(ok), None);
        for (a, b) in [("101", "200"), ("WebSocket", "h2c"), (", Upgrade", ""), ("s3p", "S3p"), ("\r\n\r\n", "\r\nSec-WebSocket-Protocol: x\r\n\r\n")] {
            assert!(go(&ok.replace(a, b)).is_some(), "{b}");
        }
        for (r, status) in [("GET / HTTP/1.1\r\n\r\n", "400"), ("GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 8\r\n\r\n", "426")] {
            let mut f = Fake(vec![r.as_bytes().to_vec()], Vec::new());
            assert!(accept(&mut f, |_, _| {}).is_err());
            assert!(String::from_utf8_lossy(&f.1).starts_with(&format!("HTTP/1.1 {status}")));
        }
    }
}
