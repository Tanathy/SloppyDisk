//! Socket workers: TCP client (plain or TLS), TCP server, UDP, MQTT 3.1.1, DNS.
//! Each runs on its own thread and reports to a `Log`; the UI only sends commands.

use sc_api::tr;
use sc_net::{Dir, Log};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Read timeout: how often a worker looks at its command queue.
const TICK: Duration = Duration::from_millis(40);
const CONNECT: Duration = Duration::from_secs(15);

pub enum Cmd {
    Send(Vec<u8>),
    Close,
}

fn timed_out(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

pub fn resolve(host: &str, port: u16) -> io::Result<SocketAddr> {
    (host.trim(), port).to_socket_addrs()?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, host.to_string()))
}

/// "host:port", "[v6]:port" → (host, port).
pub fn split_host(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    let (h, p) = s.rsplit_once(':')?;
    let h = h.trim_start_matches('[').trim_end_matches(']');
    Some((h.to_string(), p.parse().ok()?))
}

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

/// Connects (and does the TLS handshake), logging what happened.
pub fn connect(host: &str, port: u16, tls: Option<bool>, alpn: &[&[u8]], log: &Log) -> io::Result<Stream> {
    let addr = resolve(host, port)?;
    log.push(Dir::Info, "", format!("{} {addr}", tr("sk_connecting")));
    let tcp = TcpStream::connect_timeout(&addr, CONNECT)?;
    let _ = tcp.set_nodelay(true);
    let Some(verify) = tls else { return Ok(Stream::Plain(tcp)) };
    let cfg = sc_net::tls::client_config(verify, alpn)?;
    let conn = rustls::ClientConnection::new(cfg, sc_net::tls::server_name(host)?).map_err(io::Error::other)?;
    let mut s = rustls::StreamOwned::new(conn, tcp);
    s.sock.set_read_timeout(Some(CONNECT))?;
    while s.conn.is_handshaking() {
        s.conn.complete_io(&mut s.sock)?;
    }
    log.push(Dir::Info, "", sc_net::tls::describe(&s.conn));
    Ok(Stream::Tls(Box::new(s)))
}

fn set_tick(s: &Stream) {
    let t = match s {
        Stream::Plain(t) => t,
        Stream::Tls(t) => &t.sock,
    };
    let _ = t.set_read_timeout(Some(TICK));
}

/// A connection the UI talks to.
pub struct Conn {
    pub tx: Sender<Cmd>,
    pub alive: Arc<AtomicBool>,
}

/// Moves bytes both ways until either side closes. Returns when done.
fn pump(mut s: Stream, rx: &Receiver<Cmd>, log: &Log, peer: &str, hex: &AtomicBool, stop: &AtomicBool) {
    set_tick(&s);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        loop {
            match rx.try_recv() {
                Ok(Cmd::Send(b)) => {
                    if let Err(e) = s.write_all(&b).and_then(|_| s.flush()) {
                        log.push(Dir::Error, peer, e.to_string());
                        return;
                    }
                    log.bytes(Dir::Out, peer, &b, hex.load(Ordering::Relaxed));
                }
                Ok(Cmd::Close) | Err(TryRecvError::Disconnected) => {
                    if let Stream::Tls(t) = &mut s {
                        t.conn.send_close_notify();
                        let _ = t.flush();
                    }
                    log.push(Dir::Info, peer, tr("sk_closed"));
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        match s.read(&mut buf) {
            Ok(0) => {
                log.push(Dir::Info, peer, tr("sk_closed_remote"));
                return;
            }
            Ok(n) => log.bytes(Dir::In, peer, &buf[..n], hex.load(Ordering::Relaxed)),
            Err(e) if timed_out(&e) => {}
            Err(e) => {
                log.push(Dir::Error, peer, e.to_string());
                return;
            }
        }
    }
}

pub fn tcp_client(host: String, port: u16, tls: Option<bool>, log: Log, hex: Arc<AtomicBool>) -> Conn {
    let (tx, rx) = channel();
    let alive = Arc::new(AtomicBool::new(true));
    let a = alive.clone();
    std::thread::spawn(move || {
        match connect(&host, port, tls, &[], &log) {
            Ok(s) => {
                log.push(Dir::Info, "", tr("sk_connected"));
                pump(s, &rx, &log, "", &hex, &AtomicBool::new(false));
            }
            Err(e) => log.push(Dir::Error, "", e.to_string()),
        }
        a.store(false, Ordering::Relaxed);
    });
    Conn { tx, alive }
}

pub struct Peer {
    pub id: u64,
    pub addr: String,
    tx: Sender<Cmd>,
}

pub struct Server {
    pub stop: Arc<AtomicBool>,
    pub peers: Arc<Mutex<Vec<Peer>>>,
}

impl Server {
    /// To one client, or to all of them.
    pub fn send(&self, to: Option<u64>, make: impl Fn() -> Cmd) {
        for p in self.peers.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if to.is_none_or(|t| t == p.id) {
                let _ = p.tx.send(make());
            }
        }
    }
}

pub fn tcp_server(addr: &str, log: Log, hex: Arc<AtomicBool>) -> io::Result<Server> {
    let l = TcpListener::bind(addr)?;
    l.set_nonblocking(true)?;
    log.push(Dir::Info, "", format!("{} {}", tr("sk_listening"), l.local_addr()?));
    let stop = Arc::new(AtomicBool::new(false));
    let peers: Arc<Mutex<Vec<Peer>>> = Arc::default();
    let (st, ps) = (stop.clone(), peers.clone());
    std::thread::spawn(move || {
        let next = AtomicU64::new(1);
        while !st.load(Ordering::Relaxed) {
            match l.accept() {
                Ok((s, a)) => {
                    let _ = s.set_nonblocking(false);
                    let id = next.fetch_add(1, Ordering::Relaxed);
                    let name = format!("#{id} {a}");
                    let (tx, rx) = channel();
                    ps.lock().unwrap_or_else(|e| e.into_inner()).push(Peer { id, addr: a.to_string(), tx });
                    log.push(Dir::Info, &name, tr("sk_client_joined"));
                    let (log, hex, st, ps) = (log.clone(), hex.clone(), st.clone(), ps.clone());
                    std::thread::spawn(move || {
                        pump(Stream::Plain(s), &rx, &log, &name, &hex, &st);
                        ps.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p.id != id);
                    });
                }
                Err(e) if timed_out(&e) => std::thread::sleep(TICK),
                Err(e) => {
                    log.push(Dir::Error, "", e.to_string());
                    std::thread::sleep(TICK);
                }
            }
        }
        log.push(Dir::Info, "", tr("sk_stopped"));
    });
    Ok(Server { stop, peers })
}

// ---- UDP ----

pub struct Udp {
    pub sock: Arc<UdpSocket>,
    pub stop: Arc<AtomicBool>,
}

impl Udp {
    pub fn send(&self, to: &str, b: &[u8], log: &Log, hex: bool) {
        let r = split_host(to).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, to.to_string())).and_then(|(h, p)| resolve(&h, p)).and_then(|a| self.sock.send_to(b, a).map(|_| a));
        match r {
            Ok(a) => log.bytes(Dir::Out, &a.to_string(), b, hex),
            Err(e) => log.push(Dir::Error, to, e.to_string()),
        }
    }
}

pub fn udp(bind: &str, log: Log, hex: Arc<AtomicBool>) -> io::Result<Udp> {
    let sock = Arc::new(UdpSocket::bind(bind)?);
    sock.set_read_timeout(Some(TICK))?;
    log.push(Dir::Info, "", format!("{} udp://{}", tr("sk_listening"), sock.local_addr()?));
    let stop = Arc::new(AtomicBool::new(false));
    let (s, st) = (sock.clone(), stop.clone());
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 65536];
        while !st.load(Ordering::Relaxed) {
            match s.recv_from(&mut buf) {
                Ok((n, a)) => log.bytes(Dir::In, &a.to_string(), &buf[..n], hex.load(Ordering::Relaxed)),
                Err(e) if timed_out(&e) => {}
                // Windows reports ICMP "port unreachable" from an earlier send here.
                Err(e) => log.push(Dir::Error, "", e.to_string()),
            }
        }
        log.push(Dir::Info, "", tr("sk_stopped"));
    });
    Ok(Udp { sock, stop })
}

// ---- MQTT 3.1.1 ----

pub enum Mqtt {
    Publish { topic: String, payload: Vec<u8>, qos: u8, retain: bool },
    Subscribe { topic: String, qos: u8 },
    Unsubscribe(String),
    Close,
}

pub struct MqttOpts {
    pub host: String,
    pub port: u16,
    pub tls: Option<bool>,
    pub client_id: String,
    pub user: String,
    pub pass: String,
    pub keep_alive: u16,
    pub clean: bool,
}

fn mqtt_str(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len().min(65535) as u16).to_be_bytes());
    out.extend_from_slice(&s[..s.len().min(65535)]);
}

/// Fixed header + body.
pub fn mqtt_packet(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    let mut n = body.len();
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(body);
    out
}

pub fn mqtt_connect(o: &MqttOpts) -> Vec<u8> {
    let mut b = Vec::new();
    mqtt_str(&mut b, b"MQTT");
    b.push(4);
    let mut flags = if o.clean { 0x02 } else { 0 };
    if !o.user.is_empty() {
        flags |= 0x80;
        if !o.pass.is_empty() {
            flags |= 0x40;
        }
    }
    b.push(flags);
    b.extend_from_slice(&o.keep_alive.to_be_bytes());
    mqtt_str(&mut b, o.client_id.as_bytes());
    if !o.user.is_empty() {
        mqtt_str(&mut b, o.user.as_bytes());
        if !o.pass.is_empty() {
            mqtt_str(&mut b, o.pass.as_bytes());
        }
    }
    mqtt_packet(0x10, &b)
}

/// Splits complete packets off the front of `buf`: (type byte, body).
pub fn mqtt_take(buf: &mut Vec<u8>) -> Option<(u8, Vec<u8>)> {
    let (mut len, mut mul, mut i) = (0usize, 1usize, 1);
    loop {
        let b = *buf.get(i)?;
        len += (b & 0x7f) as usize * mul;
        mul *= 128;
        i += 1;
        if b & 0x80 == 0 {
            break;
        }
        if i > 4 {
            buf.clear(); // malformed: drop it rather than wait forever
            return None;
        }
    }
    if buf.len() < i + len {
        return None;
    }
    let kind = buf[0];
    let body = buf[i..i + len].to_vec();
    buf.drain(..i + len);
    Some((kind, body))
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([b.get(i).copied().unwrap_or(0), b.get(i + 1).copied().unwrap_or(0)])
}

pub struct MqttConn {
    pub tx: Sender<Mqtt>,
    pub alive: Arc<AtomicBool>,
}

pub fn mqtt(o: MqttOpts, log: Log, hex: Arc<AtomicBool>) -> MqttConn {
    let (tx, rx) = channel();
    let alive = Arc::new(AtomicBool::new(true));
    let a = alive.clone();
    std::thread::spawn(move || {
        if let Err(e) = mqtt_run(o, &rx, &log, &hex) {
            log.push(Dir::Error, "", e.to_string());
        }
        a.store(false, Ordering::Relaxed);
    });
    MqttConn { tx, alive }
}

fn mqtt_run(o: MqttOpts, rx: &Receiver<Mqtt>, log: &Log, hex: &AtomicBool) -> io::Result<()> {
    let alpn: &[&[u8]] = if o.port == 443 { &[b"mqtt"] } else { &[] };
    let mut s = connect(&o.host, o.port, o.tls, alpn, log)?;
    s.write_all(&mqtt_connect(&o))?;
    log.push(Dir::Out, "", format!("CONNECT client_id={} clean={} keep_alive={}", o.client_id, o.clean, o.keep_alive));
    set_tick(&s);
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut next_id: u16 = 1;
    let mut last = Instant::now();
    let ka = Duration::from_secs(o.keep_alive.max(1) as u64);
    loop {
        loop {
            let cmd = match rx.try_recv() {
                Ok(c) => c,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => Mqtt::Close,
            };
            let id = next_id;
            let (pkt, text) = match cmd {
                Mqtt::Publish { topic, payload, qos, retain } => {
                    let mut b = Vec::new();
                    mqtt_str(&mut b, topic.as_bytes());
                    if qos > 0 {
                        b.extend_from_slice(&id.to_be_bytes());
                        next_id = next_id.wrapping_add(1).max(1);
                    }
                    b.extend_from_slice(&payload);
                    let shown = if hex.load(Ordering::Relaxed) { sc_net::bytes::hex_dump(&payload) } else { sc_net::bytes::show(&payload) };
                    (mqtt_packet(0x30 | (qos.min(2) << 1) | retain as u8, &b), format!("PUBLISH {topic} qos={qos}{}\n{shown}", if retain { " retain" } else { "" }))
                }
                Mqtt::Subscribe { topic, qos } => {
                    let mut b = id.to_be_bytes().to_vec();
                    mqtt_str(&mut b, topic.as_bytes());
                    b.push(qos.min(2));
                    next_id = next_id.wrapping_add(1).max(1);
                    (mqtt_packet(0x82, &b), format!("SUBSCRIBE {topic} qos={qos}"))
                }
                Mqtt::Unsubscribe(topic) => {
                    let mut b = id.to_be_bytes().to_vec();
                    mqtt_str(&mut b, topic.as_bytes());
                    next_id = next_id.wrapping_add(1).max(1);
                    (mqtt_packet(0xa2, &b), format!("UNSUBSCRIBE {topic}"))
                }
                Mqtt::Close => {
                    let _ = s.write_all(&[0xe0, 0]);
                    log.push(Dir::Out, "", "DISCONNECT");
                    return Ok(());
                }
            };
            s.write_all(&pkt)?;
            log.push(Dir::Out, "", text);
            last = Instant::now();
        }
        if last.elapsed() >= ka {
            s.write_all(&[0xc0, 0])?;
            last = Instant::now();
        }
        match s.read(&mut chunk) {
            Ok(0) => {
                log.push(Dir::Info, "", tr("sk_closed_remote"));
                return Ok(());
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if timed_out(&e) => {}
            Err(e) => return Err(e),
        }
        while let Some((kind, body)) = mqtt_take(&mut buf) {
            match kind >> 4 {
                2 => {
                    let rc = body.get(1).copied().unwrap_or(255);
                    let what = match rc {
                        0 => "accepted",
                        1 => "unacceptable protocol version",
                        2 => "identifier rejected",
                        3 => "server unavailable",
                        4 => "bad user name or password",
                        5 => "not authorized",
                        _ => "?",
                    };
                    log.push(if rc == 0 { Dir::In } else { Dir::Error }, "", format!("CONNACK {rc} ({what}) session_present={}", body.first().copied().unwrap_or(0) & 1));
                    if rc != 0 {
                        return Ok(());
                    }
                }
                3 => {
                    let qos = (kind >> 1) & 3;
                    let tl = u16_at(&body, 0) as usize;
                    let topic = String::from_utf8_lossy(body.get(2..2 + tl).unwrap_or_default()).into_owned();
                    let mut at = 2 + tl;
                    let pid = if qos > 0 {
                        at += 2;
                        Some(u16_at(&body, at - 2))
                    } else {
                        None
                    };
                    let payload = body.get(at..).unwrap_or_default();
                    let shown = if hex.load(Ordering::Relaxed) { sc_net::bytes::hex_dump(payload) } else { sc_net::bytes::show(payload) };
                    log.push(Dir::In, "", format!("PUBLISH {topic} qos={qos}{}\n{shown}", if kind & 1 == 1 { " retain" } else { "" }));
                    // Acknowledge, so the broker does not resend.
                    if let Some(p) = pid {
                        let ack = if qos == 1 { 0x40 } else { 0x50 };
                        s.write_all(&mqtt_packet(ack, &p.to_be_bytes()))?;
                    }
                }
                4 => log.push(Dir::In, "", format!("PUBACK {}", u16_at(&body, 0))),
                5 => {
                    let p = u16_at(&body, 0);
                    s.write_all(&mqtt_packet(0x62, &p.to_be_bytes()))?;
                    log.push(Dir::In, "", format!("PUBREC {p}"));
                }
                6 => {
                    let p = u16_at(&body, 0);
                    s.write_all(&mqtt_packet(0x70, &p.to_be_bytes()))?;
                    log.push(Dir::In, "", format!("PUBREL {p}"));
                }
                7 => log.push(Dir::In, "", format!("PUBCOMP {}", u16_at(&body, 0))),
                9 => {
                    let codes: Vec<String> = body.get(2..).unwrap_or_default().iter().map(|c| if *c == 0x80 { "failure".into() } else { format!("qos {c}") }).collect();
                    log.push(Dir::In, "", format!("SUBACK {} [{}]", u16_at(&body, 0), codes.join(", ")));
                }
                11 => log.push(Dir::In, "", format!("UNSUBACK {}", u16_at(&body, 0))),
                13 => {} // PINGRESP: not worth a log line every keep-alive
                k => log.push(Dir::In, "", format!("packet type {k}, {} bytes", body.len())),
            }
        }
    }
}

// ---- DNS ----

pub const TYPES: [(&str, u16); 11] = [("A", 1), ("AAAA", 28), ("CNAME", 5), ("MX", 15), ("TXT", 16), ("NS", 2), ("SOA", 6), ("PTR", 12), ("SRV", 33), ("CAA", 257), ("ANY", 255)];

fn type_name(t: u16) -> String {
    TYPES.iter().find(|x| x.1 == t).map(|x| x.0.to_string()).unwrap_or_else(|| format!("TYPE{t}"))
}

/// A query packet; `id` is random so stray answers are recognised.
pub fn dns_query(id: u16, name: &str, qtype: u16) -> io::Result<Vec<u8>> {
    let mut p = Vec::with_capacity(64);
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // RD, 1 question
    for label in name.trim().trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, name.to_string()));
        }
        p.push(label.len() as u8);
        p.extend_from_slice(label.as_bytes());
    }
    p.push(0);
    p.extend_from_slice(&qtype.to_be_bytes());
    p.extend_from_slice(&[0, 1]);
    Ok(p)
}

/// "1.2.3.4" → "4.3.2.1.in-addr.arpa" (for PTR); other names stay.
pub fn ptr_name(s: &str) -> String {
    match s.trim().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(a)) => {
            let o = a.octets();
            format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0])
        }
        Ok(std::net::IpAddr::V6(a)) => {
            let mut s: String = a.octets().iter().rev().flat_map(|b| [b & 15, b >> 4]).map(|n| format!("{n:x}.")).collect();
            s.push_str("ip6.arpa");
            s
        }
        Err(_) => s.trim().to_string(),
    }
}

fn read_name(p: &[u8], mut i: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut end = None;
    for _ in 0..128 {
        let l = *p.get(i)? as usize;
        if l == 0 {
            return Some((if out.is_empty() { ".".into() } else { out }, end.unwrap_or(i + 1)));
        }
        if l & 0xc0 == 0xc0 {
            end.get_or_insert(i + 2);
            i = ((l & 0x3f) << 8) | *p.get(i + 1)? as usize;
            continue;
        }
        let label = p.get(i + 1..i + 1 + l)?;
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&String::from_utf8_lossy(label));
        i += 1 + l;
    }
    None // pointer loop
}

fn rdata(p: &[u8], t: u16, at: usize, d: &[u8]) -> String {
    let name = |i: usize| read_name(p, i).map(|x| x.0).unwrap_or_else(|| "?".into());
    match t {
        1 if d.len() == 4 => std::net::Ipv4Addr::new(d[0], d[1], d[2], d[3]).to_string(),
        28 if d.len() == 16 => {
            let mut o = [0u8; 16];
            o.copy_from_slice(d);
            std::net::Ipv6Addr::from(o).to_string()
        }
        2 | 5 | 12 => name(at),
        15 => format!("{} {}", u16_at(d, 0), name(at + 2)),
        33 => format!("{} {} {} {}", u16_at(d, 0), u16_at(d, 2), u16_at(d, 4), name(at + 6)),
        16 => {
            let mut v = Vec::new();
            let mut i = 0;
            while i < d.len() {
                let l = d[i] as usize;
                v.push(format!("\"{}\"", String::from_utf8_lossy(d.get(i + 1..(i + 1 + l).min(d.len())).unwrap_or_default())));
                i += 1 + l;
            }
            v.join(" ")
        }
        6 => {
            let (m, i) = read_name(p, at).unwrap_or_default();
            let (r, j) = read_name(p, i).unwrap_or_default();
            let n = |k: usize| u32::from_be_bytes([p.get(j + k).copied().unwrap_or(0), p.get(j + k + 1).copied().unwrap_or(0), p.get(j + k + 2).copied().unwrap_or(0), p.get(j + k + 3).copied().unwrap_or(0)]);
            format!("{m} {r} serial={} refresh={} retry={} expire={} min={}", n(0), n(4), n(8), n(12), n(16))
        }
        257 if d.len() >= 2 => {
            let tl = d[1] as usize;
            let tag = String::from_utf8_lossy(d.get(2..2 + tl).unwrap_or_default()).into_owned();
            format!("{} {tag} \"{}\"", d[0], String::from_utf8_lossy(d.get(2 + tl..).unwrap_or_default()))
        }
        _ => sc_net::bytes::hex_dump(d),
    }
}

/// The answer as text, one record per line, like dig.
pub fn dns_parse(p: &[u8]) -> Result<String, String> {
    if p.len() < 12 {
        return Err("short answer".into());
    }
    let rcode = p[3] & 15;
    let rname = ["NOERROR", "FORMERR", "SERVFAIL", "NXDOMAIN", "NOTIMP", "REFUSED"].get(rcode as usize).copied().unwrap_or("?");
    let counts = [u16_at(p, 4), u16_at(p, 6), u16_at(p, 8), u16_at(p, 10)];
    let mut out = format!("status: {rname}, flags:{}{}{}{}\n", if p[2] & 4 != 0 { " aa" } else { "" }, if p[2] & 2 != 0 { " tc" } else { "" }, if p[2] & 1 != 0 { " rd" } else { "" }, if p[3] & 0x80 != 0 { " ra" } else { "" });
    let mut i = 12;
    for _ in 0..counts[0] {
        let (_, j) = read_name(p, i).ok_or("bad question")?;
        i = j + 4;
    }
    for (sec, n) in [("ANSWER", counts[1]), ("AUTHORITY", counts[2]), ("ADDITIONAL", counts[3])] {
        if n == 0 {
            continue;
        }
        out.push_str(&format!(";; {sec}\n"));
        for _ in 0..n {
            let (name, j) = read_name(p, i).ok_or("bad record")?;
            let t = u16_at(p, j);
            let ttl = u32::from_be_bytes([p.get(j + 4).copied().unwrap_or(0), p.get(j + 5).copied().unwrap_or(0), p.get(j + 6).copied().unwrap_or(0), p.get(j + 7).copied().unwrap_or(0)]);
            let l = u16_at(p, j + 8) as usize;
            let at = j + 10;
            let d = p.get(at..at + l).ok_or("bad record")?;
            if t != 41 {
                // OPT pseudo-records are not data
                out.push_str(&format!("{name}\t{ttl}\t{}\t{}\n", type_name(t), rdata(p, t, at, d)));
            }
            i = at + l;
        }
    }
    Ok(out)
}

/// One query over UDP (TCP when the answer was truncated).
pub fn dns(server: &str, name: &str, qtype: u16) -> io::Result<String> {
    let (h, port) = split_host(server).unwrap_or((server.trim().to_string(), 53));
    let addr = resolve(&h, port)?;
    let mut idb = [0u8; 2];
    let id = {
        // Time-derived id: good enough for a test tool, no extra dependency.
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_nanos();
        idb.copy_from_slice(&n.to_be_bytes()[2..]);
        u16::from_be_bytes(idb)
    };
    let q = dns_query(id, name, qtype)?;
    let bind = if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let s = UdpSocket::bind(bind)?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.send_to(&q, addr)?;
    let mut buf = vec![0u8; 65536];
    let n = loop {
        let (n, from) = s.recv_from(&mut buf)?;
        if from == addr && n >= 2 && u16_at(&buf, 0) == id {
            break n;
        }
    };
    let mut p = buf[..n].to_vec();
    if p.len() > 2 && p[2] & 2 != 0 {
        let mut t = TcpStream::connect_timeout(&addr, CONNECT)?;
        t.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut m = (q.len() as u16).to_be_bytes().to_vec();
        m.extend_from_slice(&q);
        t.write_all(&m)?;
        let mut l = [0u8; 2];
        t.read_exact(&mut l)?;
        p = vec![0u8; u16::from_be_bytes(l) as usize];
        t.read_exact(&mut p)?;
    }
    dns_parse(&p).map_err(io::Error::other)
}

/// What the OS resolver says (hosts file, system DNS).
pub fn system_resolve(name: &str) -> io::Result<String> {
    let v: Vec<String> = (name.trim(), 0).to_socket_addrs()?.map(|a| a.ip().to_string()).collect();
    Ok(v.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mqtt_framing() {
        let p = mqtt_packet(0x30, &[7u8; 200]);
        assert_eq!(&p[..3], &[0x30, 0xc8, 0x01]);
        let mut b = p.clone();
        b.extend_from_slice(&[0xd0, 0]);
        let (k, body) = mqtt_take(&mut b).unwrap();
        assert_eq!((k, body.len()), (0x30, 200));
        assert_eq!(mqtt_take(&mut b), Some((0xd0, vec![])));
        assert_eq!(mqtt_take(&mut b), None);
        let o = MqttOpts { host: String::new(), port: 1883, tls: None, client_id: "c".into(), user: "u".into(), pass: "p".into(), keep_alive: 60, clean: true };
        assert_eq!(mqtt_connect(&o), vec![0x10, 19, 0, 4, b'M', b'Q', b'T', b'T', 4, 0xc2, 0, 60, 0, 1, b'c', 0, 1, b'u', 0, 1, b'p']);
    }

    #[test]
    fn dns_packets() {
        let q = dns_query(0x1234, "example.com", 1).unwrap();
        assert_eq!(&q[..4], &[0x12, 0x34, 1, 0]);
        // Answer: the question, then example.com A 1.2.3.4 with a name pointer.
        let mut a = q.clone();
        a[2] = 0x81;
        a[3] = 0x80;
        a[7] = 1;
        a.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 1, 0, 0, 4, 1, 2, 3, 4]);
        let t = dns_parse(&a).unwrap();
        assert!(t.contains("NOERROR") && t.contains("example.com\t256\tA\t1.2.3.4"), "{t}");
        assert_eq!(ptr_name("1.2.3.4"), "4.3.2.1.in-addr.arpa");
        assert!(dns_query(1, "a..b", 1).is_err());
        // A pointer loop must not hang.
        let mut l = a.clone();
        let n = l.len();
        l[n - 16] = 0xc0;
        l[n - 15] = (n - 16) as u8;
        assert!(dns_parse(&l).is_err());
    }

    /// Real resolvers: `cargo test -p ext_sockets -- --ignored`.
    #[test]
    #[ignore]
    fn live_dns() {
        let a = dns("1.1.1.1", "example.com", 1).unwrap();
        assert!(a.contains("NOERROR") && a.contains("\tA\t"), "{a}");
        let mx = dns("8.8.8.8:53", "gmail.com", 15).unwrap();
        assert!(mx.contains("\tMX\t"), "{mx}");
        assert!(!system_resolve("localhost").unwrap().is_empty());
    }
}
