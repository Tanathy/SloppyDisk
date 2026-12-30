//! WebSocket connections on threads: a client (ws/wss) and a server (listener with
//! many clients). The UI talks to them through channels; everything that happens
//! goes into a `Log`.

use crate::ws::{self, Error, Message, WebSocket};
use sc_net::http::{self, Url};
use sc_net::{Dir, Log};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Short read timeout: the thread looks at its send queue between reads.
const TICK: Duration = Duration::from_millis(40);
const HANDSHAKE: Duration = Duration::from_secs(15);

pub enum Cmd {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Close,
}

fn lines(headers: &[(String, String)]) -> String {
    headers.iter().map(|(k, v)| format!("\n{k}: {v}")).collect()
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
                Some((code, why)) => format!("close {code} {why}"),
                None => "close".into(),
            });
            return false;
        }
    }
    true
}

fn to_msg(c: Cmd) -> Option<Message> {
    match c {
        Cmd::Text(t) => Some(Message::Text(t)),
        Cmd::Binary(b) => Some(Message::Binary(b)),
        Cmd::Ping(b) => Some(Message::Ping(b)),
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
                    return;
                }
                if let Some(r) = reply {
                    if ws.send(&Message::Text(r.clone())).is_ok() {
                        log.push(Dir::Out, peer, r);
                    }
                }
            }
            Err(Error::Waiting) => {}
            Err(Error::Closed) => {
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
                        match ws.send(&m) {
                            Ok(()) => log.push(Dir::Out, peer, shown),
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
                                Err(Error::Waiting) => {}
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
    let url = Url::parse(&o.url).map_err(|e| e.to_string())?;
    let mut headers = Vec::new();
    for line in o.headers.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (k, v) = line.split_once(':').ok_or_else(|| format!("header: {line}"))?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    if !o.protocols.trim().is_empty() {
        headers.push(("Sec-WebSocket-Protocol".into(), o.protocols.trim().to_string()));
    }
    log.push(Dir::Info, "", format!("{} {}:{}", sc_api::tr("ws_connecting"), url.host, url.port));
    let tls = if url.tls() { Some(sc_net::tls::client_config(o.verify, &[b"http/1.1"]).map_err(|e| e.to_string())?) } else { None };
    let mut stream = http::dial(&url, None, tls, HANDSHAKE, None).map_err(|e| e.to_string())?;
    if let Some(t) = stream.tls() {
        log.push(Dir::Info, "", format!("TLS: {}", sc_net::tls::describe(t)));
    }
    stream.set_limit(Some(HANDSHAKE));
    let (mut ws, head) = ws::connect(stream, &url, &headers)?;
    log.push(Dir::Info, "", format!("HTTP {} {}{}", head.status, head.reason, lines(&head.headers)));
    ws.stream().set_read_limit(TICK);
    for m in on_open {
        ws.send(&Message::Text(m.clone())).map_err(|e| e.to_string())?;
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
    let mut ws = match ws::accept(tcp, |first, h| log.push(Dir::Info, &peer, format!("{}{}", first.trim_end_matches(" HTTP/1.1"), lines(h)))) {
        Ok(ws) => ws,
        Err(e) => {
            log.push(Dir::Error, &peer, e);
            return;
        }
    };
    let _ = ws.stream().set_read_timeout(Some(TICK));
    let (tx, rx) = channel();
    peers.lock().unwrap_or_else(|e| e.into_inner()).push(Peer { id, addr: addr.clone(), tx: tx.clone() });
    log.push(Dir::Info, &peer, sc_api::tr("ws_client_joined"));
    let _ = stop;
    pump(&mut ws, &rx, &log, &peer, &hex, |t| echo.load(Ordering::Relaxed).then(|| t.to_string()));
    peers.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p.id != id);
    (sc_api::host().request_repaint)();
}
