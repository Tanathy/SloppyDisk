//! Subnet sweep: every address gets an ARP request (answers through most firewalls)
//! and an ICMP echo; the ones that answer are asked what they are (names, services,
//! maker, web pages, banners, well-known TCP ports).

use crate::probe::{self, Mdns, Upnp, Web};
use crate::win;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Port, service name.
pub const PORTS: [(u16, &str); 27] = [
    (21, "FTP"),
    (22, "SSH"),
    (23, "Telnet"),
    (53, "DNS"),
    (80, "HTTP"),
    (139, "NetBIOS"),
    (443, "HTTPS"),
    (445, "SMB"),
    (548, "AFP"),
    (554, "RTSP"),
    (631, "IPP"),
    (1883, "MQTT"),
    (3000, "HTTP"),
    (3389, "RDP"),
    (5000, "UPnP/NAS"),
    (5555, "ADB"),
    (5900, "VNC"),
    (7000, "AirPlay"),
    (8008, "HTTP"),
    (8009, "Cast"),
    (8080, "HTTP"),
    (8123, "Home Assistant"),
    (8443, "HTTPS"),
    (9100, "JetDirect"),
    (32400, "Plex"),
    (49152, "UPnP"),
    (62078, "iOS sync"),
];

/// Ports whose front page is read: (port, TLS).
const WEB: [(u16, bool); 9] = [(80, false), (443, true), (3000, false), (5000, false), (8008, false), (8080, false), (8123, false), (8443, true), (32400, false)];
/// Ports that greet first with a version line.
const BANNERS: [u16; 2] = [21, 22];

/// Largest sweep: a /22.
pub const MAX_HOSTS: u32 = 1022;
/// Each host opens a connection to every port at once: more would flood a WiFi link.
const THREADS: usize = 24;

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub ip: Ipv4Addr,
    pub mac: Option<[u8; 6]>,
    pub name: Option<String>,
    pub vendor: Option<(String, String)>,
    pub rtt: Option<u32>,
    pub ttl: Option<u8>,
    pub ports: Vec<u16>,
    pub gateway: bool,
    pub this: bool,
    pub mdns: Option<Mdns>,
    /// Windows name, workgroup.
    pub netbios: Option<(String, Option<String>)>,
    pub upnp: Option<Upnp>,
    pub web: Vec<Web>,
    pub banners: Vec<(u16, String)>,
    /// Unreachable since this local time (the watch).
    pub down_since: Option<String>,
}

impl Node {
    pub fn new(ip: Ipv4Addr) -> Node {
        Node { ip, mac: None, name: None, vendor: None, rtt: None, ttl: None, ports: Vec::new(), gateway: false, this: false, mdns: None, netbios: None, upnp: None, web: Vec::new(), banners: Vec::new(), down_since: None }
    }

    fn svc(&self, names: &[&str]) -> bool {
        self.mdns.as_ref().is_some_and(|m| m.services.iter().any(|s| names.contains(&s.as_str())))
    }

    fn model_starts(&self, prefixes: &[&str]) -> bool {
        self.model().is_some_and(|m| prefixes.iter().any(|p| m.starts_with(p)))
    }

    fn upnp_kind(&self, names: &[&str]) -> bool {
        self.upnp.as_ref().and_then(|u| u.kind.as_deref()).is_some_and(|k| names.iter().any(|n| k.contains(n)))
    }

    /// What the device probably is (i18n key), from what it said and its open ports.
    pub fn kind(&self) -> &'static str {
        let has = |p| self.ports.contains(&p);
        if self.this {
            "ns_kind_this"
        } else if self.gateway || self.upnp_kind(&["InternetGatewayDevice", "WLANAccessPoint"]) {
            "ns_kind_router"
        } else if has(9100) || has(631) || self.svc(&["_ipp", "_ipps", "_printer", "_pdl-datastream"]) || self.upnp_kind(&["Printer"]) {
            "ns_kind_printer"
        } else if self.model_starts(&["iPhone", "iPad"]) || has(62078) {
            "ns_kind_phone"
        } else if self.svc(&["_googlecast", "_airplay", "_raop", "_spotify-connect", "_androidtvremote2"]) || has(8009) || self.upnp_kind(&["MediaRenderer"]) {
            "ns_kind_media"
        } else if has(554) {
            "ns_kind_camera"
        } else if self.svc(&["_hap", "_hue", "_matter", "_matterc", "_homekit", "_esphomelib", "_shelly"]) || has(1883) || has(8123) {
            "ns_kind_iot"
        } else if has(3389) || self.netbios.is_some() || self.model_starts(&["Mac", "iMac"]) || self.svc(&["_workstation", "_companion-link"]) {
            "ns_kind_pc"
        } else if has(445) || has(548) || has(5000) || self.svc(&["_smb", "_afpovertcp", "_adisk"]) || self.upnp_kind(&["MediaServer"]) {
            "ns_kind_nas"
        } else if has(5555) {
            "ns_kind_phone"
        } else if has(22) {
            "ns_kind_server"
        } else if !self.web.is_empty() {
            "ns_kind_web"
        } else {
            "ns_kind_device"
        }
    }

    /// Operating system family by the TTL its echo came with (i18n key).
    pub fn os(&self) -> Option<&'static str> {
        match self.ttl? {
            0..=64 => Some("ns_os_unix"),
            65..=128 => Some("ns_os_windows"),
            _ => Some("ns_os_net"),
        }
    }

    /// The best name it has: DNS, mDNS, NetBIOS, UPnP, a service instance.
    pub fn best_name(&self) -> Option<String> {
        self.name
            .clone()
            .or_else(|| self.mdns.as_ref().and_then(|m| m.name.clone()))
            .or_else(|| self.netbios.as_ref().map(|n| n.0.clone()))
            .or_else(|| self.upnp.as_ref().and_then(|u| u.friendly.clone()))
            .or_else(|| self.mdns.as_ref().and_then(|m| m.labels.first().cloned()))
    }

    pub fn model(&self) -> Option<String> {
        self.upnp.as_ref().and_then(|u| u.model.clone()).or_else(|| self.mdns.as_ref().and_then(|m| m.model.clone()))
    }

    /// A maker the device names itself (UPnP), or Apple by its model.
    pub fn told_maker(&self) -> Option<String> {
        self.upnp.as_ref().and_then(|u| u.maker.clone()).or_else(|| {
            self.model_starts(&["iPhone", "iPad", "Mac", "iMac", "AppleTV", "AudioAccessory", "Watch"]).then(|| "Apple".to_string())
        })
    }

    /// The page a browser opens for it; None: no web port answered.
    pub fn url(&self) -> Option<String> {
        let ip = self.ip;
        let w = self.web.iter().find(|w| w.title.is_some()).or(self.web.first())?;
        let scheme = if w.tls { "https" } else { "http" };
        Some(match (w.port, w.tls) {
            (80, false) | (443, true) => format!("{scheme}://{ip}/"),
            (p, _) => format!("{scheme}://{ip}:{p}/"),
        })
    }

    pub fn mac_text(&self) -> Option<String> {
        self.mac.map(|m| fmt_mac(&m))
    }
}

pub fn fmt_mac(m: &[u8; 6]) -> String {
    m.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// The addresses of an adapter's subnet without network and broadcast, capped
/// at `MAX_HOSTS` around the adapter's own address.
pub fn hosts(ip: Ipv4Addr, mask: Ipv4Addr) -> Vec<Ipv4Addr> {
    let (ip, mask) = (u32::from(ip), u32::from(mask).max(!(MAX_HOSTS + 1)));
    let net = ip & mask;
    (net + 1..net | !mask).map(Ipv4Addr::from).collect()
}

#[derive(Default)]
pub struct State {
    pub nodes: Mutex<Vec<Node>>,
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
}

pub fn run(a: win::Adapter, st: Arc<State>) {
    let list = hosts(a.ip, a.mask);
    st.total.store(list.len(), Ordering::Relaxed);
    let next = AtomicUsize::new(0);
    let upnp: Mutex<Option<HashMap<Ipv4Addr, String>>> = Mutex::new(None);
    std::thread::scope(|s| {
        // UPnP devices answer one search; the sweep meanwhile finds who is there.
        s.spawn(|| *upnp.lock().unwrap_or_else(|e| e.into_inner()) = Some(probe::ssdp(a.ip)));
        let workers: Vec<_> = (0..THREADS)
            .map(|_| {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&ip) = list.get(i) else { break };
                    if st.cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Some(n) = probe(ip, &a) {
                        let mut v = st.nodes.lock().unwrap_or_else(|e| e.into_inner());
                        v.push(n);
                        v.sort_by_key(|n| n.ip);
                    }
                    st.done.fetch_add(1, Ordering::Relaxed);
                    (sc_api::host().request_repaint)();
                })
            })
            .collect();
        for w in workers {
            let _ = w.join();
        }
        // The SSDP search runs for a few seconds; its answers go to the nodes found.
        while upnp.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let locs = upnp.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let descs: Vec<(Ipv4Addr, Upnp)> = std::thread::scope(|s2| {
            let hs: Vec<_> = locs.iter().map(|(ip, loc)| s2.spawn(move || probe::upnp(loc).map(|u| (*ip, u)))).collect();
            hs.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
        });
        let mut v = st.nodes.lock().unwrap_or_else(|e| e.into_inner());
        for (ip, u) in descs {
            if let Some(n) = v.iter_mut().find(|n| n.ip == ip) {
                n.upnp = Some(u);
            }
        }
    });
    st.finished.store(true, Ordering::Relaxed);
    (sc_api::host().request_repaint)();
}

/// Which of the found devices are still there: one try each every `EVERY`.
#[derive(Default)]
pub struct Watch {
    pub stop: AtomicBool,
    /// Unreachable devices, since when.
    pub down: Mutex<HashMap<Ipv4Addr, String>>,
}

const EVERY: Duration = Duration::from_secs(5);
/// Tries missed in a row before a device counts as gone (one lost packet is not).
const MISSES: u32 = 2;

/// `hosts`: (address, answers ICMP); a device that does not gets an ARP request instead.
pub fn watch(hosts: Vec<(Ipv4Addr, bool)>, w: Arc<Watch>) {
    let mut missed: HashMap<Ipv4Addr, u32> = HashMap::new();
    loop {
        let t0 = std::time::Instant::now();
        while t0.elapsed() < EVERY {
            if w.stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let up: Vec<(Ipv4Addr, bool)> = std::thread::scope(|s| {
            let hs: Vec<_> = hosts.iter().map(|&(ip, icmp)| s.spawn(move || (ip, if icmp { win::ping(ip, Duration::from_secs(1)).is_some() } else { win::arp(ip).is_some() }))).collect();
            hs.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        let mut down = w.down.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = false;
        for (ip, ok) in up {
            let m = missed.entry(ip).or_default();
            *m = if ok { 0 } else { *m + 1 };
            if ok {
                changed |= down.remove(&ip).is_some();
            } else if *m >= MISSES && !down.contains_key(&ip) {
                down.insert(ip, win::clock());
                changed = true;
            }
        }
        if changed {
            (sc_api::host().request_repaint)();
        }
    }
}

/// One address; None: nothing answered.
pub fn probe(ip: Ipv4Addr, a: &win::Adapter) -> Option<Node> {
    let this = ip == a.ip;
    let mac = if this { Some(a.mac) } else { win::arp(ip) };
    let echo = if this { None } else { win::ping(ip, Duration::from_millis(700)) };
    if !this && mac.is_none() && echo.is_none() {
        return None;
    }
    let mut n = inspect(ip, echo);
    n.vendor = mac.and_then(|m| vendor_of(&m));
    n.mac = mac;
    n.gateway = a.gateway == Some(ip);
    n.this = this;
    Some(n)
}

/// Everything but the hardware address: names, services, ports, pages, banners.
pub fn inspect(ip: Ipv4Addr, echo: Option<win::Echo>) -> Node {
    let (ports, name, mdns, netbios) = std::thread::scope(|s| {
        let p = s.spawn(|| open_ports(ip, Duration::from_millis(900)));
        let n = s.spawn(|| win::reverse(ip));
        let m = s.spawn(|| probe::mdns(ip));
        let b = s.spawn(|| probe::netbios(ip));
        (p.join().unwrap_or_default(), n.join().ok().flatten(), m.join().ok().flatten(), b.join().ok().flatten())
    });
    let (web, banners) = std::thread::scope(|s| {
        let w: Vec<_> = WEB.iter().filter(|w| ports.contains(&w.0)).map(|&(p, tls)| s.spawn(move || probe::web(ip, p, tls))).collect();
        let b: Vec<_> = BANNERS.iter().filter(|p| ports.contains(p)).map(|&p| s.spawn(move || probe::banner(ip, p).map(|t| (p, t)))).collect();
        (w.into_iter().filter_map(|h| h.join().ok().flatten()).collect(), b.into_iter().filter_map(|h| h.join().ok().flatten()).collect())
    });
    Node { ip, name, rtt: echo.as_ref().map(|e| e.rtt), ttl: echo.map(|e| e.ttl), ports, mdns, netbios, web, banners, ..Node::new(ip) }
}
/// Locally administered prefixes that virtual machines and containers use by default.
const VIRTUAL: [(&[u8], &str); 2] = [(&[0x52, 0x54, 0x00], "QEMU/KVM virtual NIC"), (&[0x02, 0x42], "Docker")];

/// (maker, country); another locally administered address (phones make one up per
/// network for privacy) has no maker.
pub fn vendor_of(mac: &[u8; 6]) -> Option<(String, String)> {
    if let Some(v) = VIRTUAL.iter().find(|v| mac.starts_with(v.0)) {
        return Some((v.1.into(), String::new()));
    }
    if mac[0] & 2 != 0 {
        return Some((sc_api::tr("ns_private_mac").into(), String::new()));
    }
    crate::oui::find(mac).map(|(o, c)| (o.to_string(), c.to_string()))
}

/// The `PORTS` that accept a TCP connection, all tried at once.
pub fn open_ports(ip: Ipv4Addr, timeout: Duration) -> Vec<u16> {
    std::thread::scope(|s| {
        let hs: Vec<_> = PORTS.iter().map(|&(p, _)| s.spawn(move || TcpStream::connect_timeout(&SocketAddr::from((ip, p)), timeout).is_ok().then_some(p))).collect();
        hs.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
    })
}

pub fn service(port: u16) -> &'static str {
    PORTS.iter().find(|p| p.0 == port).map(|p| p.1).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnet_hosts() {
        let h = hosts(Ipv4Addr::new(192, 168, 1, 77), Ipv4Addr::new(255, 255, 255, 0));
        assert_eq!((h.len(), h[0], h[253]), (254, Ipv4Addr::new(192, 168, 1, 1), Ipv4Addr::new(192, 168, 1, 254)));
        // A /16 is cut to the /22 around the adapter.
        let h = hosts(Ipv4Addr::new(10, 0, 6, 9), Ipv4Addr::new(255, 255, 0, 0));
        assert_eq!((h.len(), h[0], *h.last().unwrap()), (1022, Ipv4Addr::new(10, 0, 4, 1), Ipv4Addr::new(10, 0, 7, 254)));
    }

    #[test]
    fn kinds_and_urls() {
        let mut n = Node { ports: vec![22, 9100], ..Node::new(Ipv4Addr::new(10, 0, 0, 5)) };
        assert_eq!((n.kind(), n.url()), ("ns_kind_printer", None));
        n.ports = vec![443, 8080];
        n.web = vec![Web { port: 8080, tls: false, title: None, server: None }, Web { port: 443, tls: true, title: Some("Login".into()), server: None }];
        assert_eq!(n.url().as_deref(), Some("https://10.0.0.5/"));
        assert_eq!(n.kind(), "ns_kind_web");
        // A private address that tells its model over mDNS.
        n.mdns = Some(Mdns { name: Some("Anna-iPhone.local".into()), services: vec!["_companion-link".into()], labels: Vec::new(), model: Some("iPhone15,2".into()) });
        assert_eq!((n.kind(), n.told_maker().as_deref(), n.best_name().as_deref()), ("ns_kind_phone", Some("Apple"), Some("Anna-iPhone.local")));
        n.gateway = true;
        assert_eq!(n.kind(), "ns_kind_router");
        n.ttl = Some(127);
        assert_eq!(n.os(), Some("ns_os_windows"));
    }

    /// Two misses in a row mark a device gone; one that answers stays.
    #[test]
    fn watch_marks_the_gone() {
        sc_net::testing::host();
        let w = Arc::new(Watch::default());
        let (up, gone) = (Ipv4Addr::LOCALHOST, Ipv4Addr::new(192, 0, 2, 1));
        let w2 = w.clone();
        let t = std::thread::spawn(move || watch(vec![(up, true), (gone, true)], w2));
        // Each round takes the wait and up to a second of ping, more on a busy machine.
        let end = std::time::Instant::now() + EVERY * MISSES + Duration::from_secs(20);
        while w.down.lock().unwrap().is_empty() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        let down = w.down.lock().unwrap().clone();
        w.stop.store(true, Ordering::Relaxed);
        t.join().unwrap();
        assert!(down.contains_key(&gone) && !down.contains_key(&up), "{down:?}");
    }

    #[test]
    fn this_computer_is_found() {
        let Some(a) = win::adapters().into_iter().find(|a| a.gateway.is_some()) else { return };
        let n = probe(a.ip, &a).unwrap();
        assert!(n.this && n.mac == Some(a.mac));
        assert!(win::ping(Ipv4Addr::LOCALHOST, Duration::from_secs(1)).is_some());
    }
}
