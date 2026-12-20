//! What a device says about itself: mDNS (name, services, model), NetBIOS (Windows
//! name), UPnP (maker, model), web pages (title, server) and service banners.
//! Read-only questions every one of these protocols answers to anyone on the LAN.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mdns {
    pub name: Option<String>,
    /// Service types without "._tcp.local" ("_airplay", "_googlecast"...).
    pub services: Vec<String>,
    /// Friendly names of its service instances ("Living Room TV").
    pub labels: Vec<String>,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Upnp {
    pub friendly: Option<String>,
    pub maker: Option<String>,
    pub model: Option<String>,
    /// "MediaRenderer", "InternetGatewayDevice"...
    pub kind: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Web {
    pub port: u16,
    pub tls: bool,
    pub title: Option<String>,
    pub server: Option<String>,
}

// --- DNS wire format (mDNS) ---

fn qname(out: &mut Vec<u8>, name: &str) {
    for l in name.trim_end_matches('.').split('.') {
        out.push(l.len() as u8);
        out.extend_from_slice(l.as_bytes());
    }
    out.push(0);
}

fn query(name: &str, kind: u16) -> Vec<u8> {
    let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    qname(&mut q, name);
    q.extend_from_slice(&kind.to_be_bytes());
    q.extend_from_slice(&1u16.to_be_bytes());
    q
}

/// A (possibly compressed) name at `at`; the offset after it.
fn read_name(p: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    for _ in 0..64 {
        let n = *p.get(at)? as usize;
        if n == 0 {
            return Some((labels.join("."), end.unwrap_or(at + 1)));
        }
        if n & 0xC0 == 0xC0 {
            end.get_or_insert(at + 2);
            at = ((n & 0x3F) << 8) | *p.get(at + 1)? as usize;
            continue;
        }
        labels.push(String::from_utf8_lossy(p.get(at + 1..at + 1 + n)?).into_owned());
        at += 1 + n;
    }
    None
}

/// Every record of a reply: (owner, type, rdata offset, rdata length).
fn records(p: &[u8]) -> Vec<(String, u16, usize, usize)> {
    let mut out = Vec::new();
    let count = |i: usize| p.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize).unwrap_or(0);
    let (qd, rest) = (count(4), count(6) + count(8) + count(10));
    let mut at = 12;
    for _ in 0..qd {
        let Some((_, e)) = read_name(p, at) else { return out };
        at = e + 4;
    }
    for _ in 0..rest {
        let Some((name, e)) = read_name(p, at) else { break };
        let Some(h) = p.get(e..e + 10) else { break };
        let kind = u16::from_be_bytes([h[0], h[1]]);
        let len = u16::from_be_bytes([h[8], h[9]]) as usize;
        out.push((name, kind, e + 10, len));
        at = e + 10 + len;
    }
    out
}

fn txt(p: &[u8], at: usize, len: usize) -> Vec<String> {
    let mut v = Vec::new();
    let mut i = at;
    while i < at + len {
        let n = p[i] as usize;
        if let Some(s) = p.get(i + 1..i + 1 + n) {
            v.push(String::from_utf8_lossy(s).into_owned());
        }
        i += 1 + n;
    }
    v
}

/// Asks the device itself on port 5353 (a legacy unicast query: it answers to us).
fn ask(sock: &UdpSocket, ip: Ipv4Addr, name: &str, kind: u16) -> Vec<Vec<u8>> {
    if sock.send_to(&query(name, kind), (ip, 5353)).is_err() {
        return Vec::new();
    }
    let mut got = Vec::new();
    let mut buf = [0u8; 9000];
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(500) {
        match sock.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(from))) if *from.ip() == ip => got.push(buf[..n].to_vec()),
            Ok(_) => {}
            Err(_) => break,
        }
        if !got.is_empty() {
            break;
        }
    }
    got
}

/// Keys of TXT records that name a model.
const MODEL_KEYS: [&str; 6] = ["md=", "model=", "ty=", "usb_MDL=", "product=", "am="];

pub fn mdns(ip: Ipv4Addr) -> Option<Mdns> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(250))).ok()?;
    let mut m = Mdns::default();
    let o = ip.octets();
    let take = |p: &[u8], m: &mut Mdns| {
        for (owner, kind, at, len) in records(p) {
            match kind {
                12 => {
                    let Some((target, _)) = read_name(p, at) else { continue };
                    if owner.ends_with("in-addr.arpa") {
                        m.name.get_or_insert(target);
                    } else if owner == "_services._dns-sd._udp.local" {
                        let s = target.trim_end_matches(".local").trim_end_matches("._tcp").trim_end_matches("._udp").to_string();
                        if !m.services.contains(&s) {
                            m.services.push(s);
                        }
                    } else if let Some(label) = target.split("._").next().filter(|l| !l.is_empty() && *l != target) {
                        if !m.labels.iter().any(|x| x == label) {
                            m.labels.push(label.to_string());
                        }
                    }
                }
                16 => {
                    for t in txt(p, at, len) {
                        if let Some(v) = MODEL_KEYS.iter().find_map(|k| t.strip_prefix(k)).filter(|v| !v.is_empty()) {
                            m.model.get_or_insert(v.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    };
    for p in ask(&sock, ip, &format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0]), 12) {
        take(&p, &mut m);
    }
    for p in ask(&sock, ip, "_services._dns-sd._udp.local", 12) {
        take(&p, &mut m);
    }
    for s in m.services.clone().iter().take(6) {
        let proto = if s == "_sleep-proxy" { "_udp" } else { "_tcp" };
        for p in ask(&sock, ip, &format!("{s}.{proto}.local"), 12) {
            take(&p, &mut m);
        }
    }
    // Apple devices tell their model in _device-info.
    if m.model.is_none() {
        if let Some(host) = m.name.as_deref().map(|n| n.trim_end_matches(".local").to_string()) {
            for p in ask(&sock, ip, &format!("{host}._device-info._tcp.local"), 16) {
                take(&p, &mut m);
            }
        }
    }
    (m != Mdns::default()).then_some(m)
}

// --- NetBIOS ---

/// Windows (and Samba) machine name and workgroup.
pub fn netbios(ip: Ipv4Addr) -> Option<(String, Option<String>)> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(600))).ok()?;
    let mut q = vec![0x13, 0x37, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x20];
    // "*" padded with NULs, half-ASCII encoded.
    let mut raw = [0u8; 16];
    raw[0] = b'*';
    for b in raw {
        q.push(b'A' + (b >> 4));
        q.push(b'A' + (b & 0xF));
    }
    q.extend_from_slice(&[0, 0, 0x21, 0, 1]);
    sock.send_to(&q, (ip, 137)).ok()?;
    let mut buf = [0u8; 1500];
    let (n, _) = sock.recv_from(&mut buf).ok()?;
    let p = &buf[..n];
    let (_, e) = read_name(p, 12)?;
    let count = *p.get(e + 10)? as usize;
    let (mut name, mut group) = (None, None);
    for i in 0..count {
        let r = p.get(e + 11 + i * 18..e + 11 + i * 18 + 18)?;
        let text = String::from_utf8_lossy(&r[..15]).trim().to_string();
        let is_group = r[16] & 0x80 != 0;
        if r[15] == 0 && !text.is_empty() {
            if is_group {
                group.get_or_insert(text);
            } else {
                name.get_or_insert(text);
            }
        }
    }
    name.map(|n| (n, group))
}

// --- UPnP ---

/// Description URL of every device answering an SSDP search on this adapter.
pub fn ssdp(local: Ipv4Addr) -> HashMap<Ipv4Addr, String> {
    let mut found = HashMap::new();
    let Ok(sock) = UdpSocket::bind((local, 0)) else { return found };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(300)));
    let msg = "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: upnp:rootdevice\r\n\r\n";
    for _ in 0..2 {
        let _ = sock.send_to(msg.as_bytes(), ("239.255.255.250", 1900));
    }
    let mut buf = [0u8; 4096];
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(3000) {
        let Ok((n, SocketAddr::V4(from))) = sock.recv_from(&mut buf) else { continue };
        let text = String::from_utf8_lossy(&buf[..n]);
        if let Some(loc) = header(&text, "location") {
            found.entry(*from.ip()).or_insert(loc);
        }
    }
    found
}

fn header(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string()).filter(|v| !v.is_empty())
    })
}

fn tag(xml: &str, name: &str) -> Option<String> {
    let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
    let end = xml[start..].find("</")? + start;
    Some(unescape(xml[start..end].trim())).filter(|s| !s.is_empty())
}

pub fn upnp(location: &str) -> Option<Upnp> {
    let rest = location.strip_prefix("http://")?;
    let (hostport, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, "/".into()));
    let (host, port) = hostport.split_once(':').map(|(h, p)| (h, p.parse().unwrap_or(80))).unwrap_or((hostport, 80));
    let ip: Ipv4Addr = host.parse().ok()?;
    let r = get(ip, port, false, &path)?;
    let kind = tag(&r.body, "deviceType").and_then(|t| t.split(':').nth(3).map(str::to_string));
    let model = match (tag(&r.body, "modelName"), tag(&r.body, "modelNumber")) {
        (Some(a), Some(b)) if !a.contains(&b) => Some(format!("{a} {b}")),
        (a, b) => a.or(b),
    };
    Some(Upnp { friendly: tag(&r.body, "friendlyName"), maker: tag(&r.body, "manufacturer"), model, kind })
}

// --- HTTP ---

struct Reply {
    status: u16,
    head: String,
    body: String,
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// One HTTP/1.0 GET (no chunked bodies), at most 256 KB read.
fn get(ip: Ipv4Addr, port: u16, tls: bool, path: &str) -> Option<Reply> {
    let tcp = TcpStream::connect_timeout(&SocketAddr::from((ip, port)), Duration::from_millis(800)).ok()?;
    tcp.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    tcp.set_write_timeout(Some(Duration::from_millis(1500))).ok()?;
    let mut s: Box<dyn Stream> = if tls {
        let cfg = sc_net::tls::client_config(false, &[b"http/1.1"]).ok()?;
        let conn = rustls::ClientConnection::new(cfg, sc_net::tls::server_name(&ip.to_string()).ok()?).ok()?;
        Box::new(rustls::StreamOwned::new(conn, tcp))
    } else {
        Box::new(tcp)
    };
    let req = format!("GET {path} HTTP/1.0\r\nHost: {ip}\r\nUser-Agent: Mozilla/5.0\r\nAccept: text/html,*/*\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).ok()?;
    let mut data = Vec::new();
    let mut buf = [0u8; 16384];
    while data.len() < 256 << 10 {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&data);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.split_whitespace().nth(1)?.parse().ok()?;
    Some(Reply { status, head: head.to_string(), body: body.to_string() })
}

fn unescape(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ")
}

fn title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let start = start + lower[start..].find('>')? + 1;
    let end = start + lower[start..].find("</title")?;
    Some(unescape(&html[start..end])).filter(|t| !t.is_empty())
}

/// The front page of a web port: its title (after one redirect on the same device) and server.
pub fn web(ip: Ipv4Addr, port: u16, tls: bool) -> Option<Web> {
    let mut r = get(ip, port, tls, "/")?;
    if (300..400).contains(&r.status) {
        if let Some(loc) = header(&r.head, "location") {
            let path = loc.find("://").map(|i| loc[i + 3..].find('/').map(|j| loc[i + 3 + j..].to_string()).unwrap_or("/".into())).unwrap_or(loc.clone());
            let same = !loc.contains("://") || loc.contains(&ip.to_string());
            if same {
                let tls = tls || loc.starts_with("https://");
                if let Some(n) = get(ip, port, tls, &path) {
                    r = n;
                }
            }
        }
    }
    Some(Web { port, tls, title: title(&r.body), server: header(&r.head, "server") })
}

// --- Banners ---

/// The first line a service sends on its own (SSH version, FTP greeting).
pub fn banner(ip: Ipv4Addr, port: u16) -> Option<String> {
    let mut s = TcpStream::connect_timeout(&SocketAddr::from((ip, port)), Duration::from_millis(800)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    let mut buf = [0u8; 512];
    let n = s.read(&mut buf).ok()?;
    let line = String::from_utf8_lossy(&buf[..n]).lines().next()?.trim().to_string();
    let line = line.strip_prefix("220").map(|l| l.trim_start_matches(['-', ' ']).to_string()).unwrap_or(line);
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_names_with_compression() {
        // Answer: <rev> PTR "box.local", the target pointing back into the question.
        let mut p = query("box.local", 1);
        let q_name_at = 12;
        p[7] = 1;
        p.extend_from_slice(&[0xC0, q_name_at as u8, 0, 12, 0, 1, 0, 0, 0, 120, 0, 2, 0xC0, q_name_at as u8]);
        let r = records(&p);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].0.as_str(), r[0].1), ("box.local", 12));
        assert_eq!(read_name(&p, r[0].2).unwrap().0, "box.local");
    }

    #[test]
    fn titles_and_xml() {
        assert_eq!(title("<html><head><TITLE>\n  Pi-hole &amp; Admin </TITLE>").as_deref(), Some("Pi-hole & Admin"));
        assert_eq!(title("<p>none</p>"), None);
        let x = "<root><device><deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType><friendlyName>Living Room</friendlyName><manufacturer>Samsung</manufacturer></device></root>";
        assert_eq!(tag(x, "friendlyName").as_deref(), Some("Living Room"));
        assert_eq!(tag(x, "deviceType").and_then(|t| t.split(':').nth(3).map(str::to_string)).as_deref(), Some("MediaRenderer"));
        assert_eq!(header("HTTP/1.1 200 OK\r\nSERVER: lighttpd/1.4\r\n", "server").as_deref(), Some("lighttpd/1.4"));
    }
}
