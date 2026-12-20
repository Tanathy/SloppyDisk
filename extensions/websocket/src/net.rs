//! WebSocket connections on threads: a client (ws/wss) and a server (listener with
//! many clients). The UI talks to them through channels; everything that happens
//! goes into a `Log`.

use sc_net::{Dir, Log};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tungstenite::handshake::server::{Request, Response};
use tungstenite::{Message, WebSocket};

/// Short read timeout: the thread looks at its send queue between reads.
const TICK: Duration = Duration::from_millis(40);

pub enum Cmd {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Close,
}

/// Plain TCP or TLS under the WebSocket.
pub enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(b),
            Stream::Tls(s) => s.read(b),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(b),
            Stream::Tls(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(s) => s.get_ref(),
        }
    }
}

fn would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut))
}

/// Logs one received message; returns false when the peer closed.
fn log_msg(log: &Log, peer: &str, m: &Message, hex: bool) -> bool {
    match m {
        Message::Text(t) => log.push(Dir::In, peer, t.as_str()),
        Message::Binary(b) => log.bytes(Dir::In, peer, b, hex),
        Message::Ping(b) => log.push(Dir::Info, peer, format!("ping {}", sc_net::bytes::show(b))),
        Message::Pong(b) => log.push(Dir::Info, peer, format!("pong {}", sc_net::bytes::show(b))),
        Message::Close(c) => {
            log.push(Dir::Info, peer, match c {
                Some(f) => format!("close {} {}", u16::from(f.code), f.reason),
                None => "close".into(),
            });
            return false;
        }
        Message::Frame(_) => {}
    }
    true
}

fn to_msg(c: Cmd) -> Option<Message> {
    match c {
        Cmd::Text(t) => Some(Message::text(t)),
        Cmd::Binary(b) => Some(Message::binary(b)),
        Cmd::Ping(b) => Some(Message::Ping(b.into())),
        Cmd::Close => None,
    }
}

/// Reads and writes until closed; `on_text` sees each text message (Socket.IO answers pings there).
fn pump<S: Read + Write>(ws: &mut WebSocket<S>, rx: &Receiver<Cmd>, log: &Log, peer: &str, hex: &AtomicBool, mut on_text: impl FnMut(&str) -> Option<String>) {
    loop {
        match ws.read() {
            Ok(m) => {
                let reply = if let Message::Text(t) = &m { on_text(t.as_str()) } else { None };
                if !log_msg(log, peer, &m, hex.load(Ordering::Relaxed)) {
                    let _ = ws.flush();
                    return;
                }
                if let Some(r) = reply {
                    if ws.send(Message::text(r.clone())).is_ok() {
                        log.push(Dir::Out, peer, r);
                    }
                }
            }
            Err(e) if would_block(&e) => {}
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                log.push(Dir::Info, peer, sc_api::tr("ws_closed"));
                return;
            }
            Err(e) => {
                log.push(Dir::Error, peer, e.to_string());
                return;
            }
        }
        loop {
            match rx.try_recv() {
                Ok(c) => match to_msg(c) {
                    Some(m) => {
                        let shown = match &m {
                            Message::Text(t) => t.to_string(),
                            Message::Binary(b) => sc_net::bytes::hex_dump(b),
                            Message::Ping(b) => format!("ping {}", sc_net::bytes::show(b)),
                            _ => String::new(),
                        };
                        match ws.send(m) {
                            Ok(()) => log.push(Dir::Out, peer, shown),
                            Err(e) if would_block(&e) => log.push(Dir::Out, peer, shown),
                            Err(e) => {
                                log.push(Dir::Error, peer, e.to_string());
                                return;
                            }
                        }
                    }
                    None => {
                        let _ = ws.close(None);
                        // Wait briefly for the peer's close answer.
                        for _ in 0..25 {
                            match ws.read() {
                                Ok(m) => {
                                    if !log_msg(log, peer, &m, false) {
                                        break;
                                    }
                                }
                                Err(e) if would_block(&e) => {}
                                Err(_) => break,
                            }
                        }
                        log.push(Dir::Info, peer, sc_api::tr("ws_closed"));
                        return;
                    }
                },
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    let _ = ws.close(None);
                    return;
                }
            }
        }
    }
}

pub struct ClientOpts {
    pub url: String,
    /// "Name: value" lines.
    pub headers: String,
    pub protocols: String,
    pub verify: bool,
}

/// A running client: commands go in through `tx`.
pub struct Client {
    pub tx: Sender<Cmd>,
    pub alive: Arc<AtomicBool>,
}

fn connect_tcp(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::other("no address");
    for a in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, Duration::from_secs(15)) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Opens a client connection on a thread. `on_text` may answer text messages
/// (Socket.IO keeps its session alive that way); `on_open` runs after the handshake.
pub fn client(o: ClientOpts, log: Log, hex: Arc<AtomicBool>, on_open: Vec<String>, on_text: impl FnMut(&str) -> Option<String> + Send + 'static) -> Client {
    let (tx, rx) = channel();
    let alive = Arc::new(AtomicBool::new(true));
    let a2 = alive.clone();
    std::thread::spawn(move || {
        let peer = String::new();
        if let Err(e) = run_client(&o, &log, &rx, &hex, on_open, on_text) {
            log.push(Dir::Error, &peer, e);
        }
        a2.store(false, Ordering::Relaxed);
        (sc_api::host().request_repaint)();
    });
    Client { tx, alive }
}

fn run_client(o: &ClientOpts, log: &Log, rx: &Receiver<Cmd>, hex: &AtomicBool, on_open: Vec<String>, on_text: impl FnMut(&str) -> Option<String>) -> Result<(), String> {
    use tungstenite::client::IntoClientRequest;
    use tungstenite::http::{HeaderName, HeaderValue};
    let mut req = o.url.trim().into_client_request().map_err(|e| e.to_string())?;
    for line in o.headers.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (k, v) = line.split_once(':').ok_or_else(|| format!("header: {line}"))?;
        let k = HeaderName::from_bytes(k.trim().as_bytes()).map_err(|e| e.to_string())?;
        req.headers_mut().append(k, HeaderValue::from_str(v.trim()).map_err(|e| e.to_string())?);
    }
    if !o.protocols.trim().is_empty() {
        req.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_str(o.protocols.trim()).map_err(|e| e.to_string())?);
    }
    let uri = req.uri().clone();
    let tls = uri.scheme_str() == Some("wss");
    let host = uri.host().ok_or("no host")?.to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    log.push(Dir::Info, "", format!("{} {host}:{port}", sc_api::tr("ws_connecting")));
    let tcp = connect_tcp(&host, port).map_err(|e| e.to_string())?;
    let stream = if tls {
        let cfg = sc_net::tls::client_config(o.verify, &[b"http/1.1"]).map_err(|e| e.to_string())?;
        let mut conn = rustls::ClientConnection::new(cfg, sc_net::tls::server_name(&host).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let mut tcp = tcp;
        // Finish the TLS handshake first, to log what was negotiated.
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp).map_err(|e| e.to_string())?;
        }
        log.push(Dir::Info, "", format!("TLS: {}", sc_net::tls::describe(&conn)));
        Stream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp)))
    } else {
        Stream::Plain(tcp)
    };
    stream.tcp().set_read_timeout(Some(Duration::from_secs(15))).map_err(|e| e.to_string())?;
    let (mut ws, resp) = tungstenite::client(req, stream).map_err(|e| e.to_string())?;
    let mut h = format!("HTTP {}", resp.status());
    for (k, v) in resp.headers() {
        h.push_str(&format!("\n{k}: {}", v.to_str().unwrap_or("?")));
    }
    log.push(Dir::Info, "", h);
    ws.get_mut().tcp().set_read_timeout(Some(TICK)).map_err(|e| e.to_string())?;
    for m in on_open {
        ws.send(Message::text(m.clone())).map_err(|e| e.to_string())?;
        log.push(Dir::Out, "", m);
    }
    pump(&mut ws, rx, log, "", hex, on_text);
    Ok(())
}

/// One client of the server.
pub struct Peer {
    pub id: u64,
    pub addr: String,
    pub tx: Sender<Cmd>,
}

/// A listening server and its clients.
pub struct Server {
    pub stop: Arc<AtomicBool>,
    pub peers: Arc<Mutex<Vec<Peer>>>,
    pub echo: Arc<AtomicBool>,
}

impl Server {
    pub fn send(&self, to: Option<u64>, make: impl Fn() -> Cmd) {
        for p in self.peers.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if to.is_none_or(|t| t == p.id) {
                let _ = p.tx.send(make());
            }
        }
    }
}

pub fn listen(addr: &str, log: Log, hex: Arc<AtomicBool>) -> io::Result<Server> {
    let l = TcpListener::bind(addr)?;
    l.set_nonblocking(true)?;
    let local = l.local_addr()?;
    log.push(Dir::Info, "", format!("{} ws://{local}/", sc_api::tr("ws_listening")));
    let stop = Arc::new(AtomicBool::new(false));
    let peers: Arc<Mutex<Vec<Peer>>> = Arc::default();
    let echo = Arc::new(AtomicBool::new(false));
    let (s2, p2, e2) = (stop.clone(), peers.clone(), echo.clone());
    std::thread::spawn(move || {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        while !s2.load(Ordering::Relaxed) {
            match l.accept() {
                Ok((tcp, from)) => {
                    let id = NEXT.fetch_add(1, Ordering::Relaxed);
                    let (log, hex, peers, echo, stop) = (log.clone(), hex.clone(), p2.clone(), e2.clone(), s2.clone());
                    std::thread::spawn(move || serve(tcp, from.to_string(), id, log, hex, peers, echo, stop));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    log.push(Dir::Error, "", e.to_string());
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
        // Stop: every client gets a close.
        for p in p2.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let _ = p.tx.send(Cmd::Close);
        }
        log.push(Dir::Info, "", sc_api::tr("ws_stopped"));
    });
    Ok(Server { stop, peers, echo })
}

#[allow(clippy::too_many_arguments)]
fn serve(tcp: TcpStream, addr: String, id: u64, log: Log, hex: Arc<AtomicBool>, peers: Arc<Mutex<Vec<Peer>>>, echo: Arc<AtomicBool>, stop: Arc<AtomicBool>) {
    let peer = format!("#{id} {addr}");
    let _ = tcp.set_nonblocking(false);
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
    let lg = log.clone();
    let pr = peer.clone();
    let cb = move |req: &Request, resp: Response| {
        let mut s = format!("{} {}", req.method(), req.uri());
        for (k, v) in req.headers() {
            s.push_str(&format!("\n{k}: {}", v.to_str().unwrap_or("?")));
        }
        lg.push(Dir::Info, &pr, s);
        Ok(resp)
    };
    let mut ws = match tungstenite::accept_hdr(tcp, cb) {
        Ok(ws) => ws,
        Err(e) => {
            log.push(Dir::Error, &peer, e.to_string());
            return;
        }
    };
    let _ = ws.get_mut().set_read_timeout(Some(TICK));
    let (tx, rx) = channel();
    peers.lock().unwrap_or_else(|e| e.into_inner()).push(Peer { id, addr: addr.clone(), tx: tx.clone() });
    log.push(Dir::Info, &peer, sc_api::tr("ws_client_joined"));
    let _ = stop;
    pump(&mut ws, &rx, &log, &peer, &hex, |t| echo.load(Ordering::Relaxed).then(|| t.to_string()));
    peers.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p.id != id);
    (sc_api::host().request_repaint)();
}
