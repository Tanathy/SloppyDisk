//! TLS clients over the system's own library: SChannel on Windows, libssl (OpenSSL 3 or 1.1.1) on
//! Linux. TLS 1.2 and 1.3. The certificate is checked by the system, against its own roots, or not
//! at all: test tools have to reach self-signed and expired servers too.

#[cfg_attr(windows, path = "tls_windows.rs")]
#[cfg_attr(not(windows), path = "tls_linux.rs")]
mod sys;
#[cfg(test)]
mod tests;

use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::sync::Arc;

/// The most in one record.
const RECORD: usize = 16 << 10;
const CHUNK: usize = 32 << 10;

/// The settings of the connections to one server; they can resume each other's sessions. (SChannel
/// goes by the name alone, and offers a second server of that name only the first one's version.)
pub struct Config {
    verify: bool,
    sys: sys::Config,
}

/// `verify`: false accepts any certificate. `alpn`: e.g. `[b"http/1.1"]`.
pub fn client_config(verify: bool, alpn: &[&[u8]]) -> io::Result<Arc<Config>> {
    if alpn.iter().any(|a| a.is_empty() || a.len() > 255) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(Arc::new(Config { verify, sys: sys::Config::new(verify, alpn)? }))
}

/// Whom the certificate has to name.
struct Host {
    name: String,
    #[cfg_attr(windows, expect(dead_code, reason = "the system sees it by itself"))]
    ip: bool,
}

fn host(s: &str) -> io::Result<Host> {
    let name = s.trim_start_matches('[').trim_end_matches(']');
    if name.parse::<IpAddr>().is_ok() {
        return Ok(Host { name: name.into(), ip: true });
    }
    let name = name.strip_suffix('.').unwrap_or(name);
    // To OpenSSL a dot in front means any name below.
    if name.len() > 253 || name.split('.').any(str::is_empty) || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid host name: {s}")));
    }
    Ok(Host { name: name.into(), ip: false })
}

/// What was negotiated.
struct Info {
    version: String,
    cipher: String,
    alpn: Vec<u8>,
    /// How many certificates came, and the server's own.
    certs: usize,
    cert: Vec<u8>,
}

/// What `Engine::open` found.
enum Found {
    Data,
    /// It takes more bytes from the server to go on.
    Nothing,
    /// The server said goodbye.
    End,
}

/// One connection's TLS, apart from what carries it.
pub struct Session {
    engine: sys::Engine,
    info: Info,
    /// Encrypted, from the server.
    inbox: Vec<u8>,
    /// Encrypted, for the server; `sent` of it has gone.
    outbox: Vec<u8>,
    sent: usize,
    /// Decrypted; `taken` of it was read.
    plain: Vec<u8>,
    taken: usize,
    ended: bool,
    closed: bool,
}

fn fill(inbox: &mut Vec<u8>, io: &mut impl Read) -> io::Result<()> {
    let had = inbox.len();
    inbox.resize(had + CHUNK, 0);
    let r = io.read(&mut inbox[had..]);
    inbox.truncate(had + *r.as_ref().unwrap_or(&0));
    if r? == 0 { Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the connection ended without a TLS goodbye")) } else { Ok(()) }
}

fn drain(outbox: &mut Vec<u8>, sent: &mut usize, io: &mut impl Write) -> io::Result<()> {
    while *sent < outbox.len() {
        match io.write(&outbox[*sent..]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => *sent += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    outbox.clear();
    *sent = 0;
    io.flush()
}

impl Session {
    /// The whole handshake, the certificate's check included.
    pub fn connect(cfg: &Arc<Config>, to: &str, io: &mut (impl Read + Write)) -> io::Result<Session> {
        let mut engine = sys::Engine::new(cfg.clone(), host(to)?)?;
        let (mut inbox, mut outbox, mut sent) = (Vec::new(), Vec::new(), 0);
        let info = loop {
            let step = engine.handshake(&mut inbox, &mut outbox);
            // After an error too: the server is told why.
            let told = drain(&mut outbox, &mut sent, io);
            let step = step?;
            told?;
            match step {
                Some(info) => break info,
                None => fill(&mut inbox, io)?,
            }
        };
        Ok(Session { engine, info, inbox, outbox, sent, plain: Vec::new(), taken: 0, ended: false, closed: false })
    }

    fn read(&mut self, io: &mut (impl Read + Write), b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        loop {
            // The engine may have answers of its own.
            drain(&mut self.outbox, &mut self.sent, io)?;
            let left = &self.plain[self.taken..];
            if !left.is_empty() {
                let n = left.len().min(b.len());
                b[..n].copy_from_slice(&left[..n]);
                self.taken += n;
                return Ok(n);
            }
            if self.ended {
                return Ok(0);
            }
            self.plain.clear();
            self.taken = 0;
            match self.engine.open(&mut self.inbox, &mut self.plain, &mut self.outbox)? {
                Found::Data => {}
                Found::Nothing => {
                    drain(&mut self.outbox, &mut self.sent, io)?;
                    fill(&mut self.inbox, io)?;
                }
                Found::End => self.ended = true,
            }
        }
    }

    fn write(&mut self, io: &mut impl Write, b: &[u8]) -> io::Result<usize> {
        if self.closed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        drain(&mut self.outbox, &mut self.sent, io)?;
        let b = &b[..b.len().min(RECORD)];
        if !b.is_empty() {
            self.engine.seal(b, &mut self.outbox)?;
            // Sealed is taken: a rest that has to wait goes out with the next call.
            match drain(&mut self.outbox, &mut self.sent, io) {
                Err(e) if !matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Err(e),
                _ => {}
            }
        }
        Ok(b.len())
    }

    fn close(&mut self, io: &mut impl Write) -> io::Result<()> {
        if !self.closed {
            self.closed = true;
            self.engine.close(&mut self.outbox)?;
        }
        drain(&mut self.outbox, &mut self.sent, io)
    }

    /// For the log: version, cipher, ALPN, certificates.
    pub fn describe(&self) -> String {
        let i = &self.info;
        let mut s = format!("{}, {}", i.version, i.cipher);
        if !i.alpn.is_empty() {
            s.push_str(&format!(", ALPN {}", String::from_utf8_lossy(&i.alpn)));
        }
        if i.certs > 0 {
            s.push_str(&format!(", {} cert(s), SHA-256 {}", i.certs, fingerprint(&i.cert)));
        }
        s
    }
}

/// "AB:CD:…" SHA-256 of a certificate.
fn fingerprint(der: &[u8]) -> String {
    crate::hash(crate::Kind::Sha256, der).unwrap_or_default().iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// A session with what carries it. After a time limit of the socket, reading and writing can go on.
pub struct Stream<S> {
    session: Session,
    sock: S,
}

impl<S: Read + Write> Stream<S> {
    pub fn new(session: Session, sock: S) -> Self {
        Stream { session, sock }
    }

    pub fn connect(cfg: &Arc<Config>, to: &str, mut sock: S) -> io::Result<Self> {
        Ok(Stream { session: Session::connect(cfg, to, &mut sock)?, sock })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn sock(&self) -> &S {
        &self.sock
    }

    /// Tells the server that nothing more comes. What it still sends can be read.
    pub fn close(&mut self) -> io::Result<()> {
        self.session.close(&mut self.sock)
    }
}

impl<S: Read + Write> Read for Stream<S> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.session.read(&mut self.sock, b)
    }
}

impl<S: Read + Write> Write for Stream<S> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.session.write(&mut self.sock, b)
    }

    fn flush(&mut self) -> io::Result<()> {
        drain(&mut self.session.outbox, &mut self.session.sent, &mut self.sock)
    }
}
