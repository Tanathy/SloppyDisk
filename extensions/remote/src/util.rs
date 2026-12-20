//! Small helpers shared by the protocols: errors, dates, encodings, a minimal XML
//! reader (WebDAV and S3 answers), the HTTP agent and the TLS setup.

use std::io;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn err(kind: io::ErrorKind, msg: impl Into<String>) -> io::Error {
    io::Error::new(kind, msg.into())
}

pub fn other(msg: impl std::fmt::Display) -> io::Error {
    io::Error::other(msg.to_string())
}

/// "/a/b" + "c" → "/a/b/c".
pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

/// "/a/b/c" → ("/a/b", "c").
pub fn split(path: &str) -> (&str, &str) {
    let p = path.trim_end_matches('/');
    match p.rfind('/') {
        Some(0) => ("/", &p[1..]),
        Some(i) => (&p[..i], &p[i + 1..]),
        None => ("/", p),
    }
}

// ---- dates (UTC, proleptic Gregorian) ----

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

pub fn from_unix(secs: i64) -> Option<SystemTime> {
    if secs >= 0 { UNIX_EPOCH.checked_add(Duration::from_secs(secs as u64)) } else { UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs())) }
}

fn at(y: i64, mo: u32, d: u32, h: i64, mi: i64, s: i64) -> Option<SystemTime> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    from_unix(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + s)
}

/// "2009-10-12T17:50:30.000Z" (S3).
pub fn parse_iso(s: &str) -> Option<SystemTime> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    at(n(0..4)?, n(5..7)? as u32, n(8..10)? as u32, n(11..13)?, n(14..16)?, n(17..19)?)
}

/// "Tue, 15 Nov 1994 08:12:31 GMT" (HTTP, WebDAV).
pub fn parse_http_date(s: &str) -> Option<SystemTime> {
    let mut it = s.split_whitespace().skip(1);
    let d: u32 = it.next()?.parse().ok()?;
    let mon = it.next()?;
    let mo = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| m.eq_ignore_ascii_case(mon))? as u32 + 1;
    let y: i64 = it.next()?.parse().ok()?;
    let mut t = it.next()?.split(':').map(|x| x.parse::<i64>().ok());
    at(y, mo, d, t.next()??, t.next()??, t.next()??)
}

/// ("20240101T120000Z", "20240101") for S3 signing.
pub fn amz_dates(t: SystemTime) -> (String, String) {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (y, m, d) = civil_from_days(secs.div_euclid(86400));
    let r = secs.rem_euclid(86400);
    let date = format!("{y:04}{m:02}{d:02}");
    (format!("{date}T{:02}{:02}{:02}Z", r / 3600, r / 60 % 60, r % 60), date)
}

// ---- encodings ----

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// RFC 3986 percent-encoding; '/' kept when `slash`.
pub fn pct(s: &str, slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') || (slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A name a server listed is usable as one path part: not empty, not "." or "..",
/// no separators and no control characters (CR/LF would inject FTP commands). A
/// hostile server could otherwise point a copy outside its target folder.
pub fn safe_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\']) && !n.chars().any(char::is_control)
}

/// A path we send to a server: no control characters (FTP commands end at CR/LF).
pub fn check_path(p: &str) -> std::io::Result<()> {
    if p.chars().any(char::is_control) {
        return Err(err(io::ErrorKind::InvalidInput, "control character in path"));
    }
    Ok(())
}

/// 'single quoted' for a POSIX shell.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

// ---- minimal XML ----

/// One tag found by `tags`: (local name, is closing, is self-closing, byte range of the tag).
struct Tag<'a> {
    local: &'a str,
    close: bool,
    empty: bool,
    start: usize,
    end: usize,
}

fn tags(xml: &str) -> impl Iterator<Item = Tag<'_>> {
    let mut pos = 0;
    std::iter::from_fn(move || loop {
        let lt = pos + xml.get(pos..)?.find('<')?;
        let gt = lt + xml[lt..].find('>')?;
        pos = gt + 1;
        let body = &xml[lt + 1..gt];
        if body.starts_with('?') || body.starts_with('!') {
            continue;
        }
        let close = body.starts_with('/');
        let body = body.trim_start_matches('/');
        let name = body.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        let local = name.rsplit(':').next().unwrap_or(name);
        return Some(Tag { local, close, empty: body.ends_with('/'), start: lt, end: gt + 1 });
    })
}

/// Inner XML of every `<…:local>` element (namespace prefixes ignored), outermost only.
pub fn elements<'a>(xml: &'a str, local: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut from = 0;
    for t in tags(xml) {
        if !t.local.eq_ignore_ascii_case(local) {
            continue;
        }
        if t.close {
            if depth == 1 {
                out.push(&xml[from..t.start]);
            }
            depth = depth.saturating_sub(1);
        } else if t.empty {
            if depth == 0 {
                out.push("");
            }
        } else {
            if depth == 0 {
                from = t.end;
            }
            depth += 1;
        }
    }
    out
}

/// Text of the first `local` element, entities decoded.
pub fn text(xml: &str, local: &str) -> Option<String> {
    elements(xml, local).first().map(|s| unescape(s.trim()))
}

pub fn has(xml: &str, local: &str) -> bool {
    !elements(xml, local).is_empty()
}

pub fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

// ---- TLS / HTTP ----

/// ring, as decided for the project (no C/asm toolchain needs beyond it, no aws-lc).
#[allow(deprecated)] // only post-quantum key exchange is missing from ring
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// TLS for FTPS: certificates checked by the system's verifier (company CAs work).
pub fn tls_config() -> io::Result<Arc<rustls::ClientConfig>> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let c = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(other)?
        .with_platform_verifier()
        .map_err(other)?
        .with_no_client_auth();
    Ok(Arc::new(c))
}

/// One agent for WebDAV, S3 and downloads: keeps connections alive between requests.
pub fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(provider())
            .build();
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            .timeout_connect(Some(Duration::from_secs(20)))
            // A server that stops answering fails the job instead of hanging it.
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .timeout_per_write(Some(Duration::from_secs(60)))
            .tls_config(tls)
            .build()
            .new_agent()
    })
}

/// Maps a ureq error to io.
/// Runs a request with the connection's own time limit for connecting and for
/// every answer, read and write.
pub fn run_timed(req: ureq::http::Request<impl ureq::AsSendBody>, limit: Duration) -> io::Result<ureq::http::Response<ureq::Body>> {
    let l = Some(limit);
    let req = agent().configure_request(req).timeout_connect(l).timeout_recv_response(l).timeout_per_read(l).timeout_per_write(l).build();
    agent().run(req).map_err(http_err)
}

/// The server refused the login (not a file's permissions): the login prompt's cue.
#[derive(Debug)]
pub struct AuthError(pub String);

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AuthError {}

pub fn auth_err(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, AuthError(msg))
}

pub fn is_auth(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|x| x.is::<AuthError>())
}

pub fn http_err(e: ureq::Error) -> io::Error {
    match e {
        ureq::Error::Io(e) => e,
        e => other(e),
    }
}

/// An error for an HTTP status that is not success; body text (S3 `<Message>`) included.
pub fn status_err(code: u16, body: &str) -> io::Error {
    let msg = text(body, "Message").unwrap_or_default();
    let kind = match code {
        401 | 403 => io::ErrorKind::PermissionDenied,
        404 => io::ErrorKind::NotFound,
        _ => io::ErrorKind::Other,
    };
    err(kind, format!("HTTP {code} {msg}").trim().to_string())
}

/// A writer whose bytes feed a request body on another thread (uploads over HTTP).
pub struct Pipe {
    tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    buf: Vec<u8>,
    done: Option<std::thread::JoinHandle<io::Result<()>>>,
}

struct PipeRead {
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    cur: Vec<u8>,
    at: usize,
}

impl io::Read for PipeRead {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at >= self.cur.len() {
            match self.rx.recv() {
                Ok(v) => {
                    self.cur = v;
                    self.at = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.cur.len() - self.at);
        out[..n].copy_from_slice(&self.cur[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

const CHUNK: usize = 256 * 1024;

impl Pipe {
    /// `send` runs the request with the reader as its body.
    pub fn start(send: impl FnOnce(Box<dyn io::Read + Send>) -> io::Result<()> + Send + 'static) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
        let done = std::thread::spawn(move || send(Box::new(PipeRead { rx, cur: Vec::new(), at: 0 })));
        Pipe { tx: Some(tx), buf: Vec::with_capacity(CHUNK), done: Some(done) }
    }

    fn push(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let b = std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK));
        match self.tx.as_ref().map(|t| t.send(b)) {
            Some(Ok(())) => Ok(()),
            // The request ended early: its error says why.
            _ => Err(self.join().err().unwrap_or_else(|| other("upload closed"))),
        }
    }

    fn join(&mut self) -> io::Result<()> {
        self.tx = None;
        match self.done.take() {
            Some(h) => h.join().unwrap_or_else(|_| Err(other("upload thread failed"))),
            None => Ok(()),
        }
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.push()?;
        self.join()
    }
}

impl io::Write for Pipe {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(b);
        if self.buf.len() >= CHUNK {
            self.push()?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // Not finished: the body ends short and the server drops the upload.
        self.tx = None;
    }
}

impl sc_api::RemoteWriter for Pipe {
    fn finish(self: Box<Self>) -> io::Result<()> {
        Pipe::finish(*self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let t = parse_iso("2009-10-12T17:50:30.000Z").unwrap();
        assert_eq!(t.duration_since(UNIX_EPOCH).unwrap().as_secs(), 1255369830);
        let h = parse_http_date("Tue, 15 Nov 1994 08:12:31 GMT").unwrap();
        assert_eq!(h.duration_since(UNIX_EPOCH).unwrap().as_secs(), 784887151);
        assert_eq!(amz_dates(t).0, "20091012T175030Z");
    }

    #[test]
    fn xml_and_encodings() {
        let x = r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:"><d:response><d:href>/a%20b/</d:href><d:resourcetype><d:collection/></d:resourcetype></d:response><d:response><d:href>/c</d:href></d:response></d:multistatus>"#;
        let r = elements(x, "response");
        assert_eq!(r.len(), 2);
        assert_eq!(pct_decode(&text(r[0], "href").unwrap()), "/a b/");
        assert!(has(r[0], "collection") && !has(r[1], "collection"));
        assert_eq!(base64(b"user:pw"), "dXNlcjpwdw==");
        assert_eq!(pct("a b/ő", true), "a%20b/%C5%91");
        assert_eq!(split("/a/b"), ("/a", "b"));
        assert_eq!(split("/a"), ("/", "a"));
        for bad in ["", ".", "..", "a/b", r"..\x", "a\r\nDELE b", "x\0"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
        assert!(safe_name("a b:c.txt") && safe_name("..x"));
    }
}
