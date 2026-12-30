//! Sockets, /proc and the name server itself.

use super::{Adapter, Echo, Rec, KINDS};
use sc_base::sys;
use sc_base::time::Local;
use std::ffi::{c_char, CStr};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

/// Local wall-clock time: "19:52:10".
pub fn clock() -> String {
    let t = Local::now();
    format!("{:02}:{:02}:{:02}", t.hour, t.min, t.sec)
}

/// IPv4 adapters with an address, without the loopback.
pub fn adapters() -> Vec<Adapter> {
    let mut list = std::ptr::null_mut();
    // SAFETY: the list is freed below.
    if unsafe { sys::getifaddrs(&mut list) } != 0 {
        return Vec::new();
    }
    let (mut macs, mut out) = (Vec::new(), Vec::new());
    let mut p = list;
    while !p.is_null() {
        // SAFETY: entries of the list; an address is read as its family says.
        unsafe {
            let a = &*p;
            p = a.ifa_next;
            if a.ifa_addr.is_null() || a.ifa_flags & sys::IFF_LOOPBACK != 0 || a.ifa_flags & sys::IFF_UP == 0 {
                continue;
            }
            let name = CStr::from_ptr(a.ifa_name).to_string_lossy().into_owned();
            let ip = |s: *const sys::sockaddr| Ipv4Addr::from((*s.cast::<sys::sockaddr_in>()).sin_addr.to_ne_bytes());
            match i32::from((*a.ifa_addr).sa_family) {
                sys::AF_PACKET => {
                    let ll = &*a.ifa_addr.cast::<sys::sockaddr_ll>();
                    let mut mac = [0; 6];
                    mac.copy_from_slice(&ll.sll_addr[..6]);
                    macs.push((name, mac, ll.sll_ifindex));
                }
                sys::AF_INET => {
                    let mask = if a.ifa_netmask.is_null() { Ipv4Addr::new(255, 255, 255, 0) } else { ip(a.ifa_netmask) };
                    out.push(Adapter { gateway: gateway(&name), description: name, mac: [0; 6], ip: ip(a.ifa_addr), mask, dhcp: None });
                }
                _ => {}
            }
        }
    }
    // SAFETY: allocated by getifaddrs.
    unsafe { sys::freeifaddrs(list) };
    for a in &mut out {
        if let Some((_, mac, index)) = macs.iter().find(|m| m.0 == a.description) {
            a.mac = *mac;
            a.dhcp = dhcp(*index);
        }
    }
    out
}

/// The router of an adapter: its default route.
fn gateway(name: &str) -> Option<Ipv4Addr> {
    routed(&std::fs::read_to_string("/proc/net/route").ok()?, name)
}

fn routed(table: &str, name: &str) -> Option<Ipv4Addr> {
    table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let ip = |s: &str| u32::from_str_radix(s, 16).ok().map(|n| Ipv4Addr::from(n.to_ne_bytes()));
        (f.len() > 7 && f[0] == name && f[1] == "00000000" && f[7] == "00000000").then(|| ip(f[2])).flatten().filter(|a| !a.is_unspecified())
    })
}

/// Known where systemd-networkd got the address.
fn dhcp(index: i32) -> Option<Ipv4Addr> {
    let lease = std::fs::read_to_string(format!("/run/systemd/netif/leases/{index}")).ok()?;
    lease.lines().find_map(|l| l.strip_prefix("SERVER_ADDRESS="))?.parse().ok()
}

fn address(ip: Ipv4Addr) -> sys::sockaddr_in {
    sys::sockaddr_in { sin_family: sys::AF_INET as u16, sin_addr: u32::from_ne_bytes(ip.octets()), ..sys::sockaddr_in::zeroed() }
}

/// By the system's `ping`, which has the right this program lacks.
fn ping_program(ip: Ipv4Addr, timeout: Duration) -> Option<Echo> {
    let wait = timeout.as_secs_f32().ceil().to_string();
    let out = std::process::Command::new("ping").args(["-n", "-c", "1", "-W", &wait, &ip.to_string()]).env("LC_ALL", "C").output().ok()?;
    pinged(&String::from_utf8_lossy(&out.stdout))
}

/// "64 bytes from 10.0.0.1: icmp_seq=1 ttl=64 time=0.052 ms".
fn pinged(text: &str) -> Option<Echo> {
    let field = |k: &str| text.split_once(k)?.1.split_whitespace().next()?.parse::<f32>().ok();
    Some(Echo { ttl: field(" ttl=")? as u8, rtt: field(" time=")? as u32 })
}

/// One ICMP echo; None: no answer in time (or unreachable). By the ping socket, which
/// needs no rights where `net.ipv4.ping_group_range` covers the user (the usual setting).
pub fn ping(ip: Ipv4Addr, timeout: Duration) -> Option<Echo> {
    const ECHO: u8 = 8;
    const REPLY: u8 = 0;
    // SAFETY: plain socket calls with buffers of the lengths passed; the socket closes itself.
    unsafe {
        let fd = sys::socket(sys::AF_INET, sys::SOCK_DGRAM | sys::SOCK_CLOEXEC, sys::IPPROTO_ICMP);
        if fd < 0 {
            return ping_program(ip, timeout);
        }
        let s = OwnedFd::from_raw_fd(fd);
        let on = 1i32;
        sys::setsockopt(fd, sys::IPPROTO_IP, sys::IP_RECVTTL, (&raw const on).cast(), 4);
        let sa = address(ip);
        if sys::connect(fd, (&raw const sa).cast(), size_of_val(&sa) as u32) != 0 {
            return None;
        }
        // Id and checksum are the kernel's; the sequence number tells the answer from others.
        let mut msg = [0u8; 40];
        msg[0] = ECHO;
        msg[7] = 1;
        msg[8..].copy_from_slice(b"Sloppy Disk ping 0123456789abcde");
        let start = Instant::now();
        if sys::send(fd, msg.as_ptr().cast(), msg.len(), 0) < 0 {
            return None;
        }
        loop {
            let left = timeout.checked_sub(start.elapsed())?;
            let mut poll = sys::pollfd { fd: s.as_raw_fd(), events: sys::POLLIN, revents: 0 };
            if sys::poll(&mut poll, 1, left.as_millis().max(1) as i32) <= 0 {
                return None;
            }
            let (mut buf, mut ctl) = ([0u8; 128], [0u64; 8]);
            let mut iov = sys::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
            let mut m = sys::msghdr::zeroed();
            m.msg_iov = &mut iov;
            m.msg_iovlen = 1;
            m.msg_control = ctl.as_mut_ptr().cast();
            m.msg_controllen = size_of_val(&ctl);
            let n = sys::recvmsg(fd, &mut m, 0);
            if n < 0 {
                return None;
            }
            if n >= 8 && buf[0] == REPLY && buf[6..8] == [0, 1] {
                let rtt = start.elapsed().as_millis() as u32;
                let ttl = sys::controls(&m).iter().find(|c| (c.0, c.1) == (sys::IPPROTO_IP, sys::IP_TTL)).map_or(0, |c| c.2.cast::<i32>().read_unaligned() as u8);
                return Some(Echo { rtt, ttl });
            }
        }
    }
}

/// Hardware address of a host on a local subnet (answers even with ICMP blocked): a packet
/// makes the kernel ask for it, and its table has the answer.
pub fn arp(ip: Ipv4Addr) -> Option<[u8; 6]> {
    const DISCARD: u16 = 9;
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.send_to(&[0], (ip, DISCARD)).ok()?;
    // The kernel gives up after three tries, a second apart.
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        match neighbour(&std::fs::read_to_string("/proc/net/arp").ok()?, ip) {
            Neighbour::Known(mac) => return Some(mac),
            Neighbour::Missing => return None,
            Neighbour::Asking if Instant::now() > end => return None,
            Neighbour::Asking => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Neighbour {
    Known([u8; 6]),
    Asking,
    /// Not on a local subnet.
    Missing,
}

fn neighbour(table: &str, ip: Ipv4Addr) -> Neighbour {
    const COMPLETE: u32 = 2;
    for l in table.lines().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 4 || f[0].parse() != Ok(ip) {
            continue;
        }
        let flags = u32::from_str_radix(f[2].trim_start_matches("0x"), 16).unwrap_or(0);
        let mac: Vec<u8> = f[3].split(':').filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
        return match <[u8; 6]>::try_from(mac) {
            Ok(m) if flags & COMPLETE != 0 && m != [0; 6] => Neighbour::Known(m),
            _ => Neighbour::Asking,
        };
    }
    Neighbour::Missing
}

/// Name of an address, by whatever the system resolves it with.
pub fn reverse(ip: Ipv4Addr) -> Option<String> {
    let sa = address(ip);
    let mut host = [0 as c_char; 1025];
    // SAFETY: buffers sized as passed; the name is NUL-terminated.
    let name = unsafe {
        let r = sys::getnameinfo((&raw const sa).cast(), size_of_val(&sa) as u32, host.as_mut_ptr(), host.len() as u32, std::ptr::null_mut(), 0, sys::NI_NAMEREQD);
        (r == 0).then(|| CStr::from_ptr(host.as_ptr()).to_string_lossy().into_owned())
    };
    name.filter(|s| !s.is_empty() && s.parse::<Ipv4Addr>().is_err())
}

/// The answer records of one query; Err: 9000 + the DNS response code, as Windows numbers them.
pub fn dns(name: &str, kind: u16) -> Result<Vec<Rec>, i32> {
    const SERVER_FAILURE: i32 = 9002;
    let q = question(name, kind).ok_or(9003)?;
    let mut last = Err(SERVER_FAILURE);
    for s in servers(&std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default()) {
        if let Ok(a) = ask(s, &q) {
            last = answers(&a).unwrap_or(Err(SERVER_FAILURE));
            // Another server may still know what this one failed at.
            if last != Err(SERVER_FAILURE) {
                break;
            }
        }
    }
    last
}

fn servers(conf: &str) -> Vec<SocketAddr> {
    let v: Vec<_> = conf.lines().filter_map(|l| l.trim().strip_prefix("nameserver")?.trim().parse::<IpAddr>().ok()).map(|ip| (ip, 53).into()).collect();
    if v.is_empty() { vec![(Ipv4Addr::LOCALHOST, 53).into()] } else { v }
}

/// None: no name DNS could carry.
fn question(name: &str, kind: u16) -> Option<Vec<u8>> {
    // Recursion desired, one question.
    let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as u16);
    let mut q = id.to_be_bytes().to_vec();
    q.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for part in name.trim_end_matches('.').split('.') {
        if part.is_empty() || part.len() > 63 {
            return None;
        }
        q.push(part.len() as u8);
        q.extend(part.as_bytes());
    }
    q.push(0);
    q.extend(kind.to_be_bytes());
    q.extend([0, 1]);
    (q.len() <= 12 + 255 + 4).then_some(q)
}

/// Over UDP; over TCP when the answer is too long for that.
fn ask(server: SocketAddr, q: &[u8]) -> io::Result<Vec<u8>> {
    const WAIT: Duration = Duration::from_secs(3);
    const TRUNCATED: u8 = 2;
    let s = UdpSocket::bind(if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    s.connect(server)?;
    s.set_read_timeout(Some(WAIT))?;
    s.send(q)?;
    let mut buf = vec![0; 4096];
    let n = loop {
        let n = s.recv(&mut buf)?;
        if n >= 12 && buf[..2] == q[..2] {
            break n;
        }
    };
    buf.truncate(n);
    if buf[2] & TRUNCATED == 0 {
        return Ok(buf);
    }
    let mut t = TcpStream::connect_timeout(&server, WAIT)?;
    t.set_read_timeout(Some(WAIT))?;
    t.write_all(&[&(q.len() as u16).to_be_bytes(), q].concat())?;
    let mut len = [0; 2];
    t.read_exact(&mut len)?;
    let mut buf = vec![0; u16::from_be_bytes(len) as usize];
    t.read_exact(&mut buf)?;
    Ok(buf)
}

/// None: damaged.
fn answers(m: &[u8]) -> Option<Result<Vec<Rec>, i32>> {
    let u16_at = |i: usize| Some(u16::from_be_bytes([*m.get(i)?, *m.get(i + 1)?]));
    let code = m.get(3)? & 15;
    if code != 0 {
        return Some(Err(9000 + i32::from(code)));
    }
    let mut at = 12;
    for _ in 0..u16_at(4)? {
        at = name_at(m, at)?.1 + 4;
    }
    let mut out = Vec::new();
    for _ in 0..u16_at(6)? {
        at = name_at(m, at)?.1;
        let (kind, len) = (u16_at(at)?, u16_at(at + 8)? as usize);
        let ttl = u32::from(u16_at(at + 4)?) << 16 | u32::from(u16_at(at + 6)?);
        at += 10;
        let d = m.get(at..at + len)?;
        if let Some((_, k)) = KINDS.iter().find(|k| k.0 == kind) {
            let value = match kind {
                1 => Ipv4Addr::from(<[u8; 4]>::try_from(d).ok()?).to_string(),
                28 => Ipv6Addr::from(<[u8; 16]>::try_from(d).ok()?).to_string(),
                15 => format!("{} {}", u16_at(at)?, name_at(m, at + 2)?.0),
                16 => {
                    let (mut text, mut rest) = (Vec::new(), d);
                    while let Some((&n, r)) = rest.split_first() {
                        text.extend(r.get(..n as usize)?);
                        rest = &r[n as usize..];
                    }
                    String::from_utf8_lossy(&text).into_owned()
                }
                _ => name_at(m, at)?.0,
            };
            out.push(Rec { kind: k, value, ttl });
        }
        at += len;
    }
    Some(Ok(out))
}

/// A name, which may go on elsewhere in the message, and where the next field starts.
fn name_at(m: &[u8], mut at: usize) -> Option<(String, usize)> {
    let (mut parts, mut end) = (Vec::new(), None);
    // More jumps than a message can hold names: a loop.
    for _ in 0..256 {
        let n = *m.get(at)? as usize;
        match n {
            0 => return Some((parts.join("."), end.unwrap_or(at + 1))),
            1..=63 => {
                parts.push(String::from_utf8_lossy(m.get(at + 1..at + 1 + n)?).into_owned());
                at += 1 + n;
            }
            0xc0.. => {
                end.get_or_insert(at + 2);
                at = (n & 0x3f) << 8 | *m.get(at + 1)? as usize;
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_of_the_kernel() {
        let routes = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\nwlan0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\neth0\t00000000\t0101A8C0\t0003\t0\t0\t0\t00000000\n";
        if cfg!(target_endian = "little") {
            assert_eq!(routed(routes, "eth0"), Some(Ipv4Addr::new(192, 168, 1, 1)));
        }
        assert_eq!(routed(routes, "wlan0"), None);
        let arp = "IP address       HW type     Flags       HW address            Mask     Device\n10.0.0.1   0x1   0x2   02:00:5e:00:00:01   *   eth0\n10.0.0.2   0x1   0x0   00:00:00:00:00:00   *   eth0\n";
        let at = |n| neighbour(arp, Ipv4Addr::new(10, 0, 0, n));
        assert_eq!([at(1), at(2), at(3)], [Neighbour::Known([2, 0, 0x5e, 0, 0, 1]), Neighbour::Asking, Neighbour::Missing]);
    }

    #[test]
    fn adapters_are_those_of_the_kernel() {
        for a in adapters() {
            assert!(UdpSocket::bind((a.ip, 0)).is_ok(), "an address of this machine: {}", a.ip);
            assert_eq!(u32::from(a.mask).leading_ones(), u32::from(a.mask).count_ones(), "{}", a.mask);
            let mac = std::fs::read_to_string(format!("/sys/class/net/{}/address", a.description)).unwrap();
            // A tunnel has none, or a longer one.
            if mac.trim().len() == 17 {
                assert_eq!(a.mac.map(|b| format!("{b:02x}")).join(":"), mac.trim());
            }
        }
    }

    #[test]
    fn this_machine_answers_with_its_own_ttl() {
        let ttl = std::fs::read_to_string("/proc/sys/net/ipv4/ip_default_ttl").unwrap().trim().parse().unwrap();
        // None: neither the socket nor the program is allowed here.
        if let Some(e) = ping(Ipv4Addr::LOCALHOST, Duration::from_secs(1)) {
            assert_eq!(e.ttl, ttl);
        }
        assert!(reverse(Ipv4Addr::LOCALHOST).is_none_or(|n| !n.is_empty()));
    }

    #[test]
    fn output_of_the_ping_program() {
        let e = pinged("PING 10.0.0.1 (10.0.0.1) 56(84) bytes of data.\n64 bytes from 10.0.0.1: icmp_seq=1 ttl=63 time=12.7 ms\n").unwrap();
        assert_eq!((e.ttl, e.rtt), (63, 12));
        assert!(pinged("1 packets transmitted, 0 received, 100% packet loss, time 0ms\n").is_none());
    }

    #[test]
    fn records_of_an_answer() {
        assert!(question("a..b", 1).is_none() && question(&"x".repeat(64), 1).is_none());
        let mut m = question("example.org.", 15).unwrap();
        // A question's own bytes, an answer flag, two answers: MX with a name that jumps back, TXT in two pieces.
        (m[2], m[7]) = (0x81, 2);
        m.extend([0xc0, 12, 0, 15, 0, 1, 0, 0, 1, 0, 0, 7, 0, 10, 2, b'm', b'x', 0xc0, 12]);
        m.extend([0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 60, 0, 5, 1, b'a', 2, b'b', b'c']);
        let rec = |kind, value: &str, ttl| Rec { kind, value: value.into(), ttl };
        assert_eq!(answers(&m), Some(Ok(vec![rec("MX", "10 mx.example.org", 256), rec("TXT", "abc", 60)])));
        assert_eq!(answers(&m[..m.len() - 1]), None, "cut short");
        m[3] = 3;
        assert_eq!(answers(&m), Some(Err(9003)));
        // A name that points at itself.
        assert_eq!(name_at(&[0xc0, 0], 0), None);
        assert_eq!(servers("# x\nnameserver 10.0.0.1\nsearch lan\nnameserver ::1\n").len(), 2);
    }
}
