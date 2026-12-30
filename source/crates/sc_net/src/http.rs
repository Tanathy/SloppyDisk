//! HTTP/1.1 client: http and https, kept-alive connections, redirects, and the
//! proxy of the environment. Bodies come as they are sent (no content decoding).

use crate::{bytes::base64, tls};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const AGENT: &str = "SloppyDisk";
/// Status line and headers together.
const HEAD_MAX: u64 = 256 * 1024;
/// What `Response::text` takes.
const TEXT_MAX: u64 = 64 << 20;
const IDLE_AGE: Duration = Duration::from_secs(15);
const IDLE_MAX: usize = 10;

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.into())
}

// ---- URLs ----

#[derive(Clone, Debug, PartialEq)]
pub struct Url {
    pub scheme: String,
    /// "user:password" as written.
    pub user: Option<String>,
    /// A name or an address, an IPv6 one in brackets.
    pub host: String,
    pub port: u16,
    /// Path and query, starting with '/'.
    pub target: String,
}

impl Url {
    /// http, https, ws and wss.
    pub fn parse(s: &str) -> io::Result<Url> {
        let s = s.trim();
        let (scheme, rest) = s.split_once("://").ok_or_else(|| invalid(format!("no scheme in the URL: {s}")))?;
        let scheme = scheme.to_ascii_lowercase();
        let default = match scheme.as_str() {
            "http" | "ws" => 80,
            "https" | "wss" => 443,
            _ => return Err(invalid(format!("unknown scheme: {scheme}"))),
        };
        let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
        let (user, at) = authority.rsplit_once('@').map_or((None, authority), |(u, h)| (Some(u.to_string()), h));
        // The colons inside [..] belong to the address.
        let name_end = at.rfind(']').map_or(0, |i| i + 1);
        let (host, port) = match at[name_end..].find(':') {
            Some(i) => (&at[..name_end + i], &at[name_end + i + 1..]),
            None => (at, ""),
        };
        if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control() || "\\\"<>^`{|}%".contains(c)) {
            return Err(invalid(format!("host name in the URL: {s}")));
        }
        let port = if port.is_empty() { default } else { port.parse().map_err(|_| invalid(format!("port in the URL: {s}")))? };
        Ok(Url { scheme, user, host: host.to_ascii_lowercase(), port, target: target(tail) })
    }

    pub fn tls(&self) -> bool {
        matches!(self.scheme.as_str(), "https" | "wss")
    }

    /// The `Host` header: the port only when it is not the scheme's own.
    pub fn host_port(&self) -> String {
        if self.port == if self.tls() { 443 } else { 80 } { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }

    fn same_origin(&self, o: &Url) -> bool {
        (&self.scheme, &self.host, self.port) == (&o.scheme, &o.host, o.port)
    }

    /// Where a `Location` points from here (RFC 3986, 5.2).
    pub fn join(&self, to: &str) -> io::Result<Url> {
        let to = to.trim();
        let head = &to[..to.find(['/', '?', '#']).unwrap_or(to.len())];
        if head.contains(':') {
            return Url::parse(to);
        }
        if to.starts_with("//") {
            return Url::parse(&format!("{}:{to}", self.scheme));
        }
        let path = self.target.split('?').next().unwrap_or("/");
        let new = if to.is_empty() || to.starts_with('#') {
            self.target.clone()
        } else if to.starts_with('?') {
            target(&format!("{path}{to}"))
        } else {
            let full = if to.starts_with('/') { to.to_string() } else { format!("{}{to}", &path[..path.rfind('/').map_or(0, |i| i + 1)]) };
            let t = target(&full);
            let (p, q) = t.split_at(t.find('?').unwrap_or(t.len()));
            format!("{}{q}", no_dots(p))
        };
        Ok(Url { target: new, user: None, ..self.clone() })
    }
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}://{}{}", self.scheme, self.host_port(), self.target)
    }
}

/// Path and query without the fragment; what may not stand in a request line is escaped.
fn target(tail: &str) -> String {
    let t = tail.split('#').next().unwrap_or("");
    let mut out = String::with_capacity(t.len() + 1);
    if !t.starts_with('/') {
        out.push('/');
    }
    for b in t.bytes() {
        match b {
            0..=0x20 | 0x7F.. | b'"' | b'<' | b'>' => out.push_str(&format!("%{b:02X}")),
            _ => out.push(b as char),
        }
    }
    out
}

fn no_dots(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut parts = path.split('/').skip(1).peekable();
    while let Some(p) = parts.next() {
        let last = parts.peek().is_none();
        match p {
            "." | ".." => {
                if p == ".." {
                    out.pop();
                }
                if last {
                    out.push("");
                }
            }
            p => out.push(p),
        }
    }
    format!("/{}", out.join("/"))
}

// ---- the connection ----

/// Ends a request from another thread, a read that waits for data included.
#[derive(Default)]
pub struct Stop {
    set: AtomicBool,
    socket: Mutex<Option<TcpStream>>,
}

impl Stop {
    pub fn cancel(&self) {
        // Under the lock: a socket that is just being handed over sees either the flag or the shutdown.
        let s = self.socket.lock().unwrap_or_else(|e| e.into_inner());
        self.set.store(true, Ordering::SeqCst);
        if let Some(s) = &*s {
            let _ = s.shutdown(Shutdown::Both);
            wake(s);
        }
    }
    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::SeqCst)
    }
    fn watch(&self, s: Option<&TcpStream>) -> io::Result<()> {
        let mut at = self.socket.lock().unwrap_or_else(|e| e.into_inner());
        self.check()?;
        *at = s.map(TcpStream::try_clone).transpose()?;
        Ok(())
    }
    fn check(&self) -> io::Result<()> {
        if self.is_set() { Err(io::Error::new(io::ErrorKind::ConnectionAborted, "cancelled")) } else { Ok(()) }
    }
}

/// Windows leaves a read that already waits asleep after the shutdown.
#[cfg(windows)]
fn wake(s: &TcpStream) {
    use std::os::windows::io::AsRawSocket;
    #[link(name = "kernel32")]
    extern "system" {
        fn CancelIoEx(file: usize, overlapped: *const std::ffi::c_void) -> i32;
    }
    // SAFETY: the socket is open for as long as `s` is borrowed; null means every pending operation on it.
    unsafe { CancelIoEx(s.as_raw_socket() as usize, std::ptr::null()) };
}

#[cfg(not(windows))]
fn wake(_: &TcpStream) {}

enum Io {
    Plain(TcpStream),
    Tls(Box<tls::Stream<TcpStream>>),
}

/// Plain TCP or TLS, with time limits.
pub struct Stream {
    io: Io,
    /// For every single read, and for every write.
    limits: (Option<Duration>, Option<Duration>),
    /// For all of them together.
    until: Option<Instant>,
    stop: Option<Arc<Stop>>,
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "timed out")
}

fn left(until: Instant) -> io::Result<Duration> {
    Some(until.saturating_duration_since(Instant::now())).filter(|d| !d.is_zero()).ok_or_else(timed_out)
}

impl Stream {
    pub fn new(tcp: TcpStream) -> Stream {
        Stream { io: Io::Plain(tcp), limits: (None, None), until: None, stop: None }
    }

    /// Goes on in TLS: the handshake is done when it returns.
    pub fn start_tls(mut self, cfg: &Arc<tls::Config>, host: &str) -> io::Result<Stream> {
        let session = tls::Session::connect(cfg, host, &mut self)?;
        let Io::Plain(tcp) = self.io else { return Err(invalid("TLS inside TLS")) };
        Ok(Stream { io: Io::Tls(Box::new(tls::Stream::new(session, tcp))), ..self })
    }

    /// Tells the peer that everything was sent, and closes once it has hung up.
    pub fn finish(mut self) -> io::Result<()> {
        if let Io::Tls(s) = &mut self.io {
            s.close()?;
        }
        self.flush()?;
        self.tcp().shutdown(Shutdown::Write)?;
        if self.tls().is_some() {
            // Closing over unread bytes (session tickets) would reset the connection and could lose the end.
            self.set_limit(Some(Duration::from_secs(5)));
            let _ = io::copy(&mut self, &mut io::sink());
        }
        Ok(())
    }

    pub fn tcp(&self) -> &TcpStream {
        match &self.io {
            Io::Plain(s) => s,
            Io::Tls(s) => s.sock(),
        }
    }

    /// What TLS negotiated.
    pub fn tls(&self) -> Option<&tls::Session> {
        match &self.io {
            Io::Plain(_) => None,
            Io::Tls(s) => Some(s.session()),
        }
    }

    pub fn set_limit(&mut self, limit: Option<Duration>) {
        (self.limits, self.until) = ((limit, limit), None);
    }

    /// Only the reads; a write takes as long as it needs.
    pub fn set_read_limit(&mut self, limit: Duration) {
        (self.limits, self.until) = ((Some(limit), None), None);
    }

    fn step(&self, limit: Option<Duration>) -> io::Result<Option<Duration>> {
        let left = self.until.map(left).transpose()?;
        Ok(match (left, limit) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }

    fn done<T>(&self, r: io::Result<T>) -> io::Result<T> {
        if let Some(s) = &self.stop {
            s.check()?;
        }
        // A socket time limit is WouldBlock on some systems.
        r.map_err(|e| if e.kind() == io::ErrorKind::WouldBlock { timed_out() } else { e })
    }

    /// Nothing came and nobody hung up since the last answer.
    fn alive(&self) -> bool {
        let s = self.tcp();
        let quiet = s.set_nonblocking(true).is_ok() && matches!(s.peek(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
        s.set_nonblocking(false).is_ok() && quiet
    }
}

impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.tcp().set_read_timeout(self.step(self.limits.0)?)?;
        let r = match &mut self.io {
            Io::Plain(s) => s.read(b),
            Io::Tls(s) => s.read(b),
        };
        self.done(r)
    }
}

impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.tcp().set_write_timeout(self.step(self.limits.1)?)?;
        let r = match &mut self.io {
            Io::Plain(s) => s.write(b),
            Io::Tls(s) => s.write(b),
        };
        self.done(r)
    }
    fn flush(&mut self) -> io::Result<()> {
        let r = match &mut self.io {
            Io::Plain(s) => s.flush(),
            Io::Tls(s) => s.flush(),
        };
        self.done(r)
    }
}

/// Tries every address of the host until the time is up.
pub fn dial_tcp(host: &str, port: u16, until: Instant) -> io::Result<TcpStream> {
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let all: Vec<_> = (name, port).to_socket_addrs()?.collect();
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("no address for {host}"));
    for (i, a) in all.iter().enumerate() {
        // A dead address must not use up the time of the next one.
        match TcpStream::connect_timeout(a, left(until)? / (all.len() - i) as u32) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Connects (through `proxy`, when there is one) and finishes the TLS handshake.
pub fn dial(url: &Url, proxy: Option<&Proxy>, tls: Option<Arc<tls::Config>>, limit: Duration, stop: Option<Arc<Stop>>) -> io::Result<Stream> {
    let until = Instant::now() + limit;
    let (host, port) = proxy.map_or((&url.host, url.port), |p| (&p.host, p.port));
    let tcp = dial_tcp(host, port, until)?;
    tcp.set_nodelay(true)?;
    if let Some(s) = &stop {
        s.watch(Some(&tcp))?;
    }
    let mut s = Stream { until: Some(until), stop, ..Stream::new(tcp) };
    if let Some(p) = proxy {
        let to = format!("{}:{}", url.host, url.port);
        let mut head = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n");
        if let Some(u) = &p.user {
            head.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64(u)));
        }
        s.write_all(format!("{head}\r\n").as_bytes())?;
        // Byte by byte: what follows the answer belongs to the target.
        let h = read_head(&mut BufReader::with_capacity(1, &mut s))?;
        if !(200..300).contains(&h.status) {
            return Err(io::Error::new(io::ErrorKind::ConnectionRefused, format!("proxy: HTTP {} {}", h.status, h.reason).trim_end().to_string()));
        }
    }
    match tls {
        Some(cfg) => s.start_tls(&cfg, &url.host),
        None => Ok(s),
    }
}

// ---- the environment's proxy ----

pub struct Proxy {
    host: String,
    port: u16,
    user: Option<Vec<u8>>,
}

fn env(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()))
}

/// The proxy of `ALL_PROXY`, `HTTPS_PROXY` or `HTTP_PROXY` for a host `NO_PROXY` does not list.
fn env_proxy(host: &str) -> io::Result<Option<Proxy>> {
    let Some(p) = env(&["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]) else { return Ok(None) };
    if env(&["NO_PROXY", "no_proxy"]).is_some_and(|n| no_proxy(&n, host)) {
        return Ok(None);
    }
    parse_proxy(&p).map(Some)
}

fn parse_proxy(p: &str) -> io::Result<Proxy> {
    let u = Url::parse(&if p.contains("://") { p.to_string() } else { format!("http://{p}") }).ok().filter(|u| u.scheme == "http").ok_or_else(|| invalid(format!("proxy: only http:// is supported ({})", p.rsplit('@').next().unwrap_or(p))))?;
    Ok(Proxy { host: u.host, port: u.port, user: u.user.map(|u| unescape(&u)) })
}

fn no_proxy(list: &str, host: &str) -> bool {
    list.split(',').map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty()).any(|e| {
        let name = e.trim_start_matches('*').trim_start_matches('.');
        e == "*" || host == name || (e.ends_with(['*', '.']) && host.starts_with(e.trim_end_matches('*'))) || (!name.is_empty() && host.strip_suffix(name).is_some_and(|h| h.ends_with('.')))
    })
}

fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).filter(|h| b[i] == b'%' && h.iter().all(u8::is_ascii_hexdigit)).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    out
}

// ---- messages ----

/// Status line and headers of an answer; `reason` and the names are as the server wrote them.
#[derive(Clone, Debug)]
pub struct Head {
    pub version: String,
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
}

pub fn find<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.as_str())
}

/// One of the comma-separated words of a header.
pub fn has_word(headers: &[(String, String)], name: &str, word: &str) -> bool {
    headers.iter().filter(|h| h.0.eq_ignore_ascii_case(name)).flat_map(|h| h.1.split(',')).any(|w| w.trim().eq_ignore_ascii_case(word))
}

/// One line without its end; `room` is what may still come, line ends included.
pub fn read_line(r: &mut impl BufRead, room: &mut u64) -> io::Result<String> {
    let mut b = Vec::new();
    let n = r.take(*room).read_until(b'\n', &mut b)? as u64;
    *room -= n;
    if b.pop() != Some(b'\n') {
        return Err(if *room == 0 { bad("line too long") } else { io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection") });
    }
    if b.last() == Some(&b'\r') {
        b.pop();
    }
    Ok(String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// The lines up to the empty one: the first, then "name: value" pairs.
pub fn read_lines(r: &mut impl BufRead) -> io::Result<(String, Vec<(String, String)>)> {
    let mut room = HEAD_MAX;
    let first = read_line(r, &mut room)?;
    Ok((first, fields(r, &mut room)?))
}

fn fields(r: &mut impl BufRead, room: &mut u64) -> io::Result<Vec<(String, String)>> {
    let mut v: Vec<(String, String)> = Vec::new();
    loop {
        let l = read_line(r, room)?;
        if l.is_empty() {
            return Ok(v);
        }
        match (l.starts_with([' ', '\t']), v.last_mut(), l.split_once(':')) {
            // Folded over two lines.
            (true, Some(h), _) => h.1 = format!("{} {}", h.1, l.trim()).trim().to_string(),
            (false, _, Some((k, t))) => v.push((k.trim_end().to_string(), t.trim().to_string())),
            _ => return Err(bad(format!("not a header: {l}"))),
        }
    }
}

pub fn read_head(r: &mut impl BufRead) -> io::Result<Head> {
    loop {
        let (first, headers) = read_lines(r)?;
        let mut w = first.splitn(3, ' ');
        let version = w.next().filter(|v| v.starts_with("HTTP/")).ok_or_else(|| bad("not an HTTP answer"))?.to_string();
        let status = w.next().filter(|s| s.len() == 3).and_then(|s| s.parse().ok()).ok_or_else(|| bad(format!("status line: {first}")))?;
        // 100 Continue, 103 Early Hints: the answer itself follows.
        if status == 101 || status >= 200 {
            return Ok(Head { version, status, reason: w.next().unwrap_or("").trim().to_string(), headers });
        }
    }
}

/// Request line and headers. Refuses what would break out of its line.
pub fn write_head(method: &str, target: &str, headers: &[(String, String)]) -> io::Result<String> {
    let token = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    if !token(method) {
        return Err(invalid(format!("method: {method}")));
    }
    let mut out = format!("{method} {target} HTTP/1.1\r\n");
    for (k, v) in headers {
        if !token(k) || v.chars().any(|c| c.is_control() && c != '\t') {
            return Err(invalid(format!("header: {k}")));
        }
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    Ok(out)
}

// ---- requests ----

pub enum Payload<'a> {
    None,
    Bytes(&'a [u8]),
    /// Exactly this many bytes; the request fails when fewer come.
    Reader(Box<dyn Read + Send + 'a>, u64),
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub connect: Duration,
    /// From the end of the request to the end of the answer's headers.
    pub answer: Duration,
    /// Each read and write of the bodies.
    pub step: Option<Duration>,
}

pub struct Request<'a> {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Payload<'a>,
    limits: Limits,
    redirects: u32,
    stop: Option<Arc<Stop>>,
}

impl<'a> Request<'a> {
    pub fn new(method: &str, url: impl Into<String>) -> Request<'a> {
        let m = Duration::from_secs(60);
        Request { method: method.into(), url: url.into(), headers: Vec::new(), body: Payload::None, limits: Limits { connect: m / 3, answer: m, step: Some(m) }, redirects: 10, stop: None }
    }
    pub fn header(mut self, k: &str, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
    pub fn body(self, body: Payload<'a>) -> Self {
        Request { body, ..self }
    }
    pub fn limits(self, limits: Limits) -> Self {
        Request { limits, ..self }
    }
    /// How many redirects are followed; the one after them is the answer.
    pub fn redirects(self, redirects: u32) -> Self {
        Request { redirects, ..self }
    }
    pub fn stop(self, stop: Arc<Stop>) -> Self {
        Request { stop: Some(stop), ..self }
    }
}

pub struct Response {
    pub head: Head,
    /// Every address asked, the one that answered last.
    pub urls: Vec<String>,
    pub body: Body,
}

impl Response {
    pub fn status(&self) -> u16 {
        self.head.status
    }
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.head.status)
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        find(&self.head.headers, name)
    }
    /// The whole body as text.
    pub fn text(&mut self) -> io::Result<String> {
        let mut b = Vec::new();
        if (&mut self.body).take(TEXT_MAX + 1).read_to_end(&mut b)? as u64 > TEXT_MAX {
            return Err(bad("answer too long"));
        }
        Ok(String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
}

/// Scheme, host and port.
type Origin = (String, String, u16);
type Pool = Arc<Mutex<Vec<Idle>>>;

struct Idle {
    to: Origin,
    since: Instant,
    conn: BufReader<Stream>,
}

/// Connections kept for the next request, shared by the threads that use it.
pub struct Client {
    verify: bool,
    /// By host and port.
    tls: Mutex<HashMap<(String, u16), Arc<tls::Config>>>,
    idle: Pool,
}

impl Client {
    /// `verify`: false accepts any certificate.
    pub fn new(verify: bool) -> Client {
        Client { verify, tls: Mutex::default(), idle: Pool::default() }
    }

    fn tls(&self, url: &Url) -> io::Result<Arc<tls::Config>> {
        const MOST: usize = 64;
        let mut all = self.tls.lock().unwrap_or_else(|e| e.into_inner());
        let to = (url.host.clone(), url.port);
        if let Some(c) = all.get(&to) {
            return Ok(c.clone());
        }
        if all.len() >= MOST {
            all.clear();
        }
        let c = tls::client_config(self.verify, &[b"http/1.1"])?;
        all.insert(to, c.clone());
        Ok(c)
    }

    fn kept(&self, url: &Url) -> Option<BufReader<Stream>> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        idle.retain(|i| i.since.elapsed() < IDLE_AGE);
        while let Some(i) = idle.iter().rposition(|i| (&i.to.0, &i.to.1, i.to.2) == (&url.scheme, &url.host, url.port)) {
            let c = idle.remove(i).conn;
            if c.buffer().is_empty() && c.get_ref().alive() {
                return Some(c);
            }
        }
        None
    }

    pub fn run(&self, mut r: Request) -> io::Result<Response> {
        let mut url = Url::parse(&r.url)?;
        write_head(&r.method, "/", &r.headers)?;
        let mut urls = Vec::new();
        loop {
            urls.push(url.to_string());
            let (head, body) = self.once(&url, &mut r)?;
            let to = find(&head.headers, "location").filter(|_| matches!(head.status, 301 | 302 | 303 | 307 | 308) && urls.len() <= r.redirects as usize);
            let to_get = (head.status == 303 && !matches!(r.method.as_str(), "GET" | "HEAD")) || (matches!(head.status, 301 | 302) && r.method == "POST");
            // A body that was read from a stream cannot be sent again.
            let (Some(to), true) = (to, to_get || !matches!(r.body, Payload::Reader(..))) else { return Ok(Response { head, urls, body }) };
            let next = url.join(to)?;
            // A short body is read to its end, to keep the connection.
            let _ = io::copy(&mut body.take(64 * 1024), &mut io::sink());
            let mut drop = vec!["host"];
            if to_get {
                (r.method, r.body) = ("GET".into(), Payload::None);
                drop.extend(["content-length", "content-type", "transfer-encoding", "content-encoding"]);
            }
            if !next.same_origin(&url) {
                drop.extend(["authorization", "cookie", "proxy-authorization"]);
            } else {
                drop.remove(0);
            }
            r.headers.retain(|h| !drop.iter().any(|d| h.0.eq_ignore_ascii_case(d)));
            url = next;
        }
    }

    fn once(&self, url: &Url, r: &mut Request) -> io::Result<(Head, Body)> {
        let kept = self.kept(url);
        let reused = kept.is_some();
        let again = reused && !matches!(r.body, Payload::Reader(..)) && !matches!(r.method.as_str(), "POST" | "PATCH");
        let mut conn = match kept {
            Some(c) => c,
            None => self.dial(url, r)?,
        };
        let e = match self.exchange(&mut conn, url, r) {
            Ok(head) => return self.answer(conn, url, r, head),
            Err(e) => e,
        };
        // The server let go of the kept connection just as it was used.
        if !again || !matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe) || r.stop.as_ref().is_some_and(|s| s.is_set()) {
            return Err(e);
        }
        let mut conn = self.dial(url, r)?;
        let head = self.exchange(&mut conn, url, r)?;
        self.answer(conn, url, r, head)
    }

    fn dial(&self, url: &Url, r: &Request) -> io::Result<BufReader<Stream>> {
        let tls = if url.tls() { Some(self.tls(url)?) } else { None };
        Ok(BufReader::with_capacity(64 * 1024, dial(url, env_proxy(&url.host)?.as_ref(), tls, r.limits.connect, r.stop.clone())?))
    }

    fn exchange(&self, conn: &mut BufReader<Stream>, url: &Url, r: &mut Request) -> io::Result<Head> {
        let s = conn.get_mut();
        if let Some(stop) = &r.stop {
            stop.watch(Some(s.tcp()))?;
        }
        s.stop = r.stop.clone();
        s.set_limit(r.limits.step);
        let sent = send(s, url, r);
        // A server may refuse an upload while it is still coming, and say why.
        s.set_limit(None);
        s.until = Some(Instant::now() + r.limits.answer);
        if let Err(e) = sent {
            let early = matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe);
            let mut h = if early { read_head(conn).map_err(|_| e)? } else { return Err(e) };
            h.headers.push(("Connection".into(), "close".into()));
            return Ok(h);
        }
        read_head(conn)
    }

    fn answer(&self, mut conn: BufReader<Stream>, url: &Url, r: &Request, head: Head) -> io::Result<(Head, Body)> {
        conn.get_mut().set_limit(r.limits.step);
        let h = &head.headers;
        let chunked = has_word(h, "transfer-encoding", "chunked");
        let mut lengths = h.iter().filter(|h| h.0.eq_ignore_ascii_case("content-length")).flat_map(|h| h.1.split(',')).map(|v| v.trim().parse::<u64>().map_err(|_| bad(format!("Content-Length: {v}"))));
        let left = if r.method == "HEAD" || matches!(head.status, 204 | 304) {
            Left::Length(0)
        } else if chunked {
            Left::Chunks
        } else {
            match lengths.next().transpose()? {
                Some(n) => {
                    if lengths.any(|m| m.ok() != Some(n)) {
                        return Err(bad("two different Content-Length headers"));
                    }
                    Left::Length(n)
                }
                None => Left::Close,
            }
        };
        let keep = head.version == "HTTP/1.1" && !has_word(h, "connection", "close") && !matches!(left, Left::Close) && head.status != 101 && !(chunked && find(h, "content-length").is_some());
        let keep = keep.then(|| (self.idle.clone(), (url.scheme.clone(), url.host.clone(), url.port)));
        let mut body = Body { conn: Some(conn), length: if let Left::Length(n) = left { Some(n) } else { None }, left, keep };
        if let Left::Length(0) = body.left {
            body.end();
        }
        Ok((head, body))
    }
}

fn send(s: &mut Stream, url: &Url, r: &mut Request) -> io::Result<()> {
    let has = |k: &str| find(&r.headers, k).is_some();
    let mut headers = Vec::with_capacity(r.headers.len() + 5);
    let mut add = |k: &str, v: String| headers.push((k.to_string(), v));
    if !has("host") {
        add("Host", url.host_port());
    }
    if !has("user-agent") {
        add("User-Agent", AGENT.into());
    }
    if !has("accept") {
        add("Accept", "*/*".into());
    }
    if let (Some(u), false) = (&url.user, has("authorization")) {
        add("Authorization", format!("Basic {}", base64(&unescape(u))));
    }
    let chunked = has_word(&r.headers, "transfer-encoding", "chunked");
    if !has("content-length") && !chunked {
        match &r.body {
            Payload::Bytes(b) => add("Content-Length", b.len().to_string()),
            Payload::Reader(_, n) => add("Content-Length", n.to_string()),
            Payload::None if matches!(r.method.as_str(), "POST" | "PUT" | "PATCH") => add("Content-Length", "0".into()),
            Payload::None => {}
        }
    }
    headers.extend(r.headers.iter().cloned());
    let mut out = write_head(&r.method, &url.target, &headers)?.into_bytes();
    match &mut r.body {
        Payload::Bytes(b) if chunked => {
            if !b.is_empty() {
                out.extend_from_slice(format!("{:x}\r\n", b.len()).as_bytes());
                out.extend_from_slice(b);
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(b"0\r\n\r\n");
            s.write_all(&out)?;
        }
        Payload::None if chunked => {
            out.extend_from_slice(b"0\r\n\r\n");
            s.write_all(&out)?;
        }
        // One packet for a small request.
        Payload::Bytes(b) if b.len() <= 16 * 1024 => {
            out.extend_from_slice(b);
            s.write_all(&out)?;
        }
        Payload::Bytes(b) => {
            s.write_all(&out)?;
            s.write_all(b)?;
        }
        Payload::None => s.write_all(&out)?,
        Payload::Reader(from, n) => {
            if chunked {
                return Err(invalid("a stream is not sent in chunks"));
            }
            s.write_all(&out)?;
            let mut buf = vec![0u8; 256 * 1024];
            let mut left = *n;
            while left > 0 {
                let most = buf.len().min(left.try_into().unwrap_or(usize::MAX));
                let got = match from.read(&mut buf[..most]) {
                    Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the upload ended early")),
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    // Another kind than the socket's own errors: this one is no answer from the server.
                    Err(e) => return Err(io::Error::other(e)),
                };
                s.write_all(&buf[..got])?;
                left -= got as u64;
            }
        }
    }
    s.flush()
}

enum Left {
    Length(u64),
    /// The next chunk's size comes first.
    Chunks,
    Chunk(u64),
    Close,
}

/// The body of an answer. Read to its end it gives the connection back.
pub struct Body {
    conn: Option<BufReader<Stream>>,
    length: Option<u64>,
    left: Left,
    keep: Option<(Pool, Origin)>,
}

impl Body {
    /// The announced length, when the server gave one.
    pub fn length(&self) -> Option<u64> {
        self.length
    }

    fn end(&mut self) {
        let (Some(mut conn), keep) = (self.conn.take(), self.keep.take()) else { return };
        if let Some(stop) = conn.get_mut().stop.take() {
            // The stop of this request must not end the next one.
            if stop.watch(None).is_err() {
                return;
            }
        }
        if let Some((idle, to)) = keep {
            let mut idle = idle.lock().unwrap_or_else(|e| e.into_inner());
            if idle.len() >= IDLE_MAX {
                idle.remove(0);
            }
            idle.push(Idle { to, since: Instant::now(), conn });
        }
    }
}

impl Read for Body {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        loop {
            let Some(conn) = &mut self.conn else { return Ok(0) };
            let n = match &mut self.left {
                Left::Close => conn.read(b)?,
                Left::Length(0) => 0,
                Left::Chunks => {
                    let mut room = HEAD_MAX;
                    let l = read_line(conn, &mut room)?;
                    let size = l.split(';').next().unwrap_or("").trim();
                    let n = Some(size).filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())).and_then(|s| u64::from_str_radix(s, 16).ok()).ok_or_else(|| bad(format!("chunk size: {l}")))?;
                    if n > 0 {
                        self.left = Left::Chunk(n);
                        continue;
                    }
                    fields(conn, &mut room)?;
                    self.left = Left::Length(0);
                    0
                }
                Left::Length(left) | Left::Chunk(left) => {
                    let most = b.len().min((*left).try_into().unwrap_or(usize::MAX));
                    let n = conn.read(&mut b[..most])?;
                    if n == 0 {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection before the end"));
                    }
                    *left -= n as u64;
                    if matches!(self.left, Left::Chunk(0)) {
                        if !read_line(conn, &mut 2)?.is_empty() {
                            return Err(bad("chunk longer than its size"));
                        }
                        self.left = Left::Chunks;
                    }
                    n
                }
            };
            // The connection is free as soon as the last byte is out, not at the next read.
            if n == 0 || matches!(self.left, Left::Length(0)) {
                self.end();
            }
            return Ok(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::server;
    use std::net::TcpListener;

    #[test]
    fn urls() {
        let u = Url::parse(" HTTPS://us%40er:p@Example.com/a b/é?q=\"x\"#frag ").unwrap();
        assert_eq!((u.to_string().as_str(), u.user.as_deref()), ("https://example.com/a%20b/%C3%A9?q=%22x%22", Some("us%40er:p")));
        assert_eq!(Url::parse("http://[::1]:8080?x").unwrap().to_string(), "http://[::1]:8080/?x");
        assert_eq!(Url::parse("wss://h:443").unwrap().to_string(), "wss://h/");
        for s in ["", "example.com", "ftp://x/", "http:///a", "http://a:99999/", "http://a:b/", "http://a b/", "http://a\r\nX: y/"] {
            assert!(Url::parse(s).is_err(), "{s:?}");
        }
        // RFC 3986, 5.4.
        let base = Url::parse("http://a/b/c/d;p?q").unwrap();
        for (to, want) in [
            ("g", "/b/c/g"), ("./g", "/b/c/g"), ("g/", "/b/c/g/"), ("/g", "/g"), ("?y", "/b/c/d;p?y"), ("g?y", "/b/c/g?y"), ("#s", "/b/c/d;p?q"), ("g#s", "/b/c/g"), (";x", "/b/c/;x"),
            ("", "/b/c/d;p?q"), (".", "/b/c/"), ("./", "/b/c/"), ("..", "/b/"), ("../", "/b/"), ("../g", "/b/g"), ("../..", "/"), ("../../g", "/g"), ("../../../g", "/g"), ("/./g", "/g"),
            ("/../g", "/g"), ("g.", "/b/c/g."), ("..g", "/b/c/..g"), ("./g/.", "/b/c/g/"), ("g/../h", "/b/c/h"), ("g?y/../x", "/b/c/g?y/../x"),
        ] {
            assert_eq!(base.join(to).unwrap().to_string(), format!("http://a{want}"), "{to}");
        }
        assert_eq!(base.join("//g").unwrap().to_string(), "http://g/");
        assert_eq!(base.join("https://x:1/y").unwrap().to_string(), "https://x:1/y");
        assert!(base.join("mailto:x").is_err());
    }

    #[test]
    fn answers_and_kept_connections() {
        let (at, t) = server(vec![vec![
            "HTTP/1.1 200 Fine\r\nContent-Length: 5\r\nX-A: 1\r\n folded\r\n\r\nhello",
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n3;ext=1\r\nabc\r\nA\r\n0123456789\r\n0\r\nTrailer: x\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n",
            "HTTP/1.1 204 No Content\r\n\r\n",
            "HTTP/1.1 200\r\nConnection: close\r\n\r\nto the end",
        ]]);
        let c = Client::new(true);
        let mut r = c.run(Request::new("GET", format!("{at}/a?b"))).unwrap();
        assert_eq!((r.status(), r.head.reason.as_str(), r.header("x-a"), r.body.length()), (200, "Fine", Some("1 folded"), Some(5)));
        assert_eq!(r.text().unwrap(), "hello");
        let mut r = c.run(Request::new("POST", format!("{at}/")).header("X-Y", "é").body(Payload::Bytes(b"data"))).unwrap();
        assert_eq!((r.status(), r.text().unwrap().as_str()), (201, "abc0123456789"));
        assert_eq!(c.run(Request::new("HEAD", format!("{at}/"))).unwrap().text().unwrap(), "");
        assert_eq!(c.run(Request::new("PUT", format!("{at}/")).body(Payload::Reader(Box::new(&b"12345"[..]), 5))).unwrap().status(), 204);
        assert_eq!(c.run(Request::new("POST", format!("{at}/"))).unwrap().text().unwrap(), "to the end");
        let seen = t.join().unwrap();
        let host = &at[7..];
        assert_eq!(seen[0].1, format!("GET /a?b HTTP/1.1\nHost: {host}\nUser-Agent: SloppyDisk\nAccept: */*\n\n"));
        assert_eq!(seen[1].1, format!("POST / HTTP/1.1\nHost: {host}\nUser-Agent: SloppyDisk\nAccept: */*\nContent-Length: 4\nX-Y: é\n\ndata"));
        assert!(seen[3].1.ends_with("Content-Length: 5\n\n12345") && seen[4].1.contains("Content-Length: 0\n"));
    }

    #[test]
    fn redirects() {
        let (other, t2) = server(vec![vec!["HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"]]);
        let away: &'static str = format!("HTTP/1.1 302 Found\r\nLocation: {other}/z\r\nContent-Length: 0\r\n\r\n").leak();
        let (at, t) = server(vec![vec!["HTTP/1.1 307 T\r\nLocation: b\r\nContent-Length: 3\r\n\r\nxxx", "HTTP/1.1 302 F\r\nLocation: /c\r\nContent-Length: 0\r\n\r\n", away]]);
        let c = Client::new(true);
        let mut r = c.run(Request::new("POST", format!("{at}/d/a")).header("Authorization", "s").header("Content-Type", "t").body(Payload::Bytes(b"B"))).unwrap();
        assert_eq!((r.text().unwrap(), r.urls.clone()), ("ok".into(), vec![format!("{at}/d/a"), format!("{at}/d/b"), format!("{at}/c"), format!("{other}/z")]));
        let s = t.join().unwrap();
        assert!(s[1].1.starts_with("POST /d/b ") && s[1].1.ends_with("\n\nB") && s[1].1.contains("Authorization: s"));
        assert!(s[2].1.starts_with("GET /c ") && s[2].1.contains("Authorization: s") && !s[2].1.contains("Content-"));
        let s = t2.join().unwrap();
        assert!(!s[0].1.contains("Authorization") && s[0].1.contains(&format!("Host: {}\n", &other[7..])));
        let (at, _t) = server(vec![vec!["HTTP/1.1 301 M\r\nLocation: /b\r\nContent-Length: 0\r\n\r\n"; 2]]);
        assert_eq!(c.run(Request::new("GET", at).redirects(1)).unwrap().status(), 301);
    }

    #[test]
    fn a_connection_the_server_dropped_is_replaced() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n1";
        let (at, t) = server(vec![vec![ok], vec![ok]]);
        let c = Client::new(true);
        for _ in 0..2 {
            assert_eq!(c.run(Request::new("GET", at.as_str())).unwrap().text().unwrap(), "1");
        }
        assert_eq!(t.join().unwrap().iter().map(|s| s.0).collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn broken_answers_are_errors() {
        for r in [
            "", "nonsense\r\n\r\n", "HTTP/1.1 2 OK\r\n\r\n", "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabc", "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n+5\r\nabcde\r\n0\r\n\r\n", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabcd\r\n0\r\n\r\n", "HTTP/1.1 200 OK\r\nno header\r\n\r\n",
        ] {
            let (at, _t) = server(vec![vec![r]]);
            assert!(Client::new(true).run(Request::new("GET", at)).and_then(|mut r| r.text()).is_err(), "{r:?}");
        }
        let c = Client::new(true);
        for r in [Request::new("GET", "http://127.0.0.1:1/").header("A", "b\r\nC: d"), Request::new("GET", "http://127.0.0.1:1/").header("A b", ""), Request::new("GE T", "http://127.0.0.1:1/")] {
            assert_eq!(c.run(r).err().unwrap().kind(), io::ErrorKind::InvalidInput);
        }
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        assert_eq!(c.run(Request::new("PUT", at).body(Payload::Reader(Box::new(&b"12"[..]), 5))).err().unwrap().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn silence_ends_by_time_or_by_stop() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let s = Duration::from_secs(9);
        let short = Limits { connect: s, answer: Duration::from_millis(50), step: None };
        let c = Client::new(true);
        assert_eq!(c.run(Request::new("GET", at.as_str()).limits(short)).err().unwrap().kind(), io::ErrorKind::TimedOut);
        let stop = Arc::new(Stop::default());
        let s2 = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            s2.cancel();
        });
        let t = Instant::now();
        let e = c.run(Request::new("GET", at.as_str()).limits(Limits { answer: s, ..short }).stop(stop.clone())).err().unwrap();
        assert_eq!((e.to_string().as_str(), t.elapsed() < s / 3), ("cancelled", true));
        assert!(c.run(Request::new("GET", at.as_str()).stop(stop)).is_err());
    }

    #[test]
    fn through_a_proxy() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = parse_proxy(&format!("us%3Aer:pw@{}", l.local_addr().unwrap())).unwrap();
        let t = std::thread::spawn(move || {
            let mut c = BufReader::new(l.accept().unwrap().0);
            let (first, h) = read_lines(&mut c).unwrap();
            c.get_mut().write_all(b"HTTP/1.1 200 Connection established\r\n\r\nafter").unwrap();
            (first, find(&h, "proxy-authorization").map(str::to_string))
        });
        let mut s = dial(&Url::parse("http://far.example/").unwrap(), Some(&p), None, Duration::from_secs(10), None).unwrap();
        assert_eq!(t.join().unwrap(), ("CONNECT far.example:80 HTTP/1.1".into(), Some(format!("Basic {}", base64(b"us:er:pw")))));
        let mut rest = String::new();
        s.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "after");
        assert!(parse_proxy("socks5://x:1").is_err());
        for (list, host, hit) in [("*", "a", true), ("a.b, c.d", "c.d", true), (".c.d", "x.c.d", true), ("c.d", "x.c.d", true), ("c.d", "xc.d", false), ("*.c.d", "x.c.d", true), ("192.168.*", "192.168.1.2", true), ("10.", "10.0.0.1", true), ("", "a", false), ("a.b", "b", false)] {
            assert_eq!(no_proxy(list, host), hit, "{list} {host}");
        }
    }
}
