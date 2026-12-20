//! Win32 calls (iphlpapi, ws2_32, dnsapi, shell32): adapters, ICMP echo, ARP,
//! reverse names and DNS records. No admin rights needed for any of them.

use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::time::Duration;

#[repr(C)]
struct IpAddrString {
    next: *mut IpAddrString,
    ip: [u8; 16],
    mask: [u8; 16],
    ctx: u32,
}

#[repr(C)]
struct IpAdapterInfo {
    next: *mut IpAdapterInfo,
    combo_index: u32,
    name: [u8; 260],
    description: [u8; 132],
    address_len: u32,
    address: [u8; 8],
    index: u32,
    kind: u32,
    dhcp: u32,
    current: *mut IpAddrString,
    ips: IpAddrString,
    gateways: IpAddrString,
    dhcp_server: IpAddrString,
    have_wins: i32,
    wins1: IpAddrString,
    wins2: IpAddrString,
    lease_obtained: i64,
    lease_expires: i64,
}

#[repr(C)]
struct IpOptions {
    ttl: u8,
    tos: u8,
    flags: u8,
    size: u8,
    data: *mut u8,
}

#[repr(C)]
struct EchoReply {
    address: u32,
    status: u32,
    rtt: u32,
    data_size: u16,
    reserved: u16,
    data: *mut c_void,
    options: IpOptions,
}

#[repr(C)]
struct SockaddrIn {
    family: u16,
    port: u16,
    addr: [u8; 4],
    zero: [u8; 8],
}

/// DNS_RECORDW up to its data union (which starts at offset 32 on x64).
#[repr(C)]
struct DnsRecord {
    next: *mut DnsRecord,
    name: *const u16,
    kind: u16,
    data_len: u16,
    flags: u32,
    ttl: u32,
    reserved: u32,
    data: [u64; 4],
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetAdaptersInfo(info: *mut IpAdapterInfo, len: *mut u32) -> u32;
    fn IcmpCreateFile() -> isize;
    fn IcmpCloseHandle(h: isize) -> i32;
    fn IcmpSendEcho(h: isize, dest: u32, data: *const c_void, size: u16, opts: *const IpOptions, reply: *mut c_void, reply_size: u32, timeout: u32) -> u32;
    fn SendARP(dest: u32, src: u32, mac: *mut u32, len: *mut u32) -> u32;
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(version: u16, data: *mut u8) -> i32;
    fn GetNameInfoW(sa: *const SockaddrIn, salen: i32, host: *mut u16, hostlen: u32, serv: *mut u16, servlen: u32, flags: i32) -> i32;
}

#[link(name = "dnsapi")]
extern "system" {
    fn DnsQuery_W(name: *const u16, kind: u16, options: u32, extra: *mut c_void, results: *mut *mut DnsRecord, reserved: *mut c_void) -> i32;
    fn DnsRecordListFree(list: *mut DnsRecord, free_type: u32);
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(t: *mut [u16; 8]);
}

/// Local wall-clock time: "19:52:10".
pub fn clock() -> String {
    let mut t = [0u16; 8];
    // SAFETY: SYSTEMTIME is eight WORDs.
    unsafe { GetLocalTime(&mut t) };
    format!("{:02}:{:02}:{:02}", t[4], t[5], t[6])
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(hwnd: isize, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn from_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: the API hands out NUL-terminated strings that live as long as the record list.
    unsafe {
        let n = (0..).take_while(|&i| *p.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

fn cstr(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

/// In network byte order, as the IP helper API takes it.
fn raw(ip: Ipv4Addr) -> u32 {
    u32::from_ne_bytes(ip.octets())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    pub description: String,
    pub mac: [u8; 6],
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub gateway: Option<Ipv4Addr>,
    pub dhcp: Option<Ipv4Addr>,
}

/// IPv4 adapters with an address.
pub fn adapters() -> Vec<Adapter> {
    let mut len = 0u32;
    // SAFETY: the first call only reports the size needed.
    unsafe { GetAdaptersInfo(std::ptr::null_mut(), &mut len) };
    if len == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    let head = buf.as_mut_ptr() as *mut IpAdapterInfo;
    // SAFETY: `buf` is `len` bytes, 8-aligned.
    if unsafe { GetAdaptersInfo(head, &mut len) } != 0 {
        return Vec::new();
    }
    let ip = |s: &IpAddrString| cstr(&s.ip).parse::<Ipv4Addr>().ok().filter(|a| !a.is_unspecified());
    let mut out = Vec::new();
    let mut p = head as *const IpAdapterInfo;
    while !p.is_null() {
        // SAFETY: a list the call filled in, inside `buf`.
        let a = unsafe { &*p };
        if let Some(addr) = ip(&a.ips) {
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&a.address[..6]);
            out.push(Adapter {
                description: cstr(&a.description),
                mac,
                ip: addr,
                mask: cstr(&a.ips.mask).parse().unwrap_or(Ipv4Addr::new(255, 255, 255, 0)),
                gateway: ip(&a.gateways),
                dhcp: if a.dhcp != 0 { ip(&a.dhcp_server) } else { None },
            });
        }
        p = a.next;
    }
    out
}

pub struct Echo {
    pub rtt: u32,
    pub ttl: u8,
}

/// One ICMP echo; None: no answer in time (or unreachable).
pub fn ping(ip: Ipv4Addr, timeout: Duration) -> Option<Echo> {
    // SAFETY: plain handle calls; the reply buffer outlives the call.
    unsafe {
        let h = IcmpCreateFile();
        if h == -1 {
            return None;
        }
        let data = *b"Sloppy Disk ping 0123456789abcde";
        let mut reply = vec![0u64; (std::mem::size_of::<EchoReply>() + data.len() + 64).div_ceil(8)];
        let n = IcmpSendEcho(h, raw(ip), data.as_ptr() as *const c_void, data.len() as u16, std::ptr::null(), reply.as_mut_ptr() as *mut c_void, (reply.len() * 8) as u32, timeout.as_millis() as u32);
        IcmpCloseHandle(h);
        let r = &*(reply.as_ptr() as *const EchoReply);
        (n > 0 && r.status == 0).then_some(Echo { rtt: r.rtt, ttl: r.options.ttl })
    }
}

/// Hardware address of a host on a local subnet (answers even with ICMP blocked).
pub fn arp(ip: Ipv4Addr) -> Option<[u8; 6]> {
    let mut mac = [0u32; 2];
    let mut len = 8u32;
    // SAFETY: `mac` holds the 8 bytes `len` says.
    let r = unsafe { SendARP(raw(ip), 0, mac.as_mut_ptr(), &mut len) };
    if r != 0 || len < 6 {
        return None;
    }
    let (a, b) = (mac[0].to_ne_bytes(), mac[1].to_ne_bytes());
    let m = [a[0], a[1], a[2], a[3], b[0], b[1]];
    (m != [0; 6]).then_some(m)
}

fn wsa() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut data = [0u8; 512];
        // SAFETY: WSADATA is 408 bytes on x64.
        unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
    });
}

/// Name of an address (DNS, LLMNR, NetBIOS: whatever Windows resolves it with).
pub fn reverse(ip: Ipv4Addr) -> Option<String> {
    wsa();
    let sa = SockaddrIn { family: 2, port: 0, addr: ip.octets(), zero: [0; 8] };
    let mut host = [0u16; 1025];
    const NI_NAMEREQD: i32 = 4;
    // SAFETY: buffers sized as passed.
    let r = unsafe { GetNameInfoW(&sa, std::mem::size_of::<SockaddrIn>() as i32, host.as_mut_ptr(), host.len() as u32, std::ptr::null_mut(), 0, NI_NAMEREQD) };
    (r == 0).then(|| from_wide(host.as_ptr())).filter(|s| !s.is_empty() && s.parse::<Ipv4Addr>().is_err())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rec {
    pub kind: &'static str,
    pub value: String,
    pub ttl: u32,
}

pub const KINDS: [(u16, &str); 7] = [(1, "A"), (28, "AAAA"), (5, "CNAME"), (15, "MX"), (2, "NS"), (16, "TXT"), (12, "PTR")];

/// The answer records of one query; Err: the DNS error code.
pub fn dns(name: &str, kind: u16) -> Result<Vec<Rec>, i32> {
    let w = wide(name);
    let mut list: *mut DnsRecord = std::ptr::null_mut();
    // SAFETY: `list` is freed below with the matching call.
    let r = unsafe { DnsQuery_W(w.as_ptr(), kind, 0, std::ptr::null_mut(), &mut list, std::ptr::null_mut()) };
    if r != 0 {
        return Err(r);
    }
    let mut out = Vec::new();
    let mut p = list;
    while !p.is_null() {
        // SAFETY: records of the list the call returned.
        let rec = unsafe { &*p };
        let answer = rec.flags & 3 == 1;
        let d = rec.data.as_ptr() as *const u8;
        let kind = KINDS.iter().find(|k| k.0 == rec.kind).map(|k| k.1);
        if let (true, Some(k)) = (answer, kind) {
            // SAFETY: the union is read as the member its record type says.
            let value = unsafe {
                match rec.kind {
                    1 => Ipv4Addr::from(*(d as *const [u8; 4])).to_string(),
                    28 => std::net::Ipv6Addr::from(*(d as *const [u8; 16])).to_string(),
                    15 => format!("{} {}", *(d.add(8) as *const u16), from_wide(*(d as *const *const u16))),
                    16 => {
                        let n = *(d as *const u32) as usize;
                        let arr = d.add(8) as *const *const u16;
                        (0..n).map(|i| from_wide(*arr.add(i))).collect::<Vec<_>>().join("")
                    }
                    _ => from_wide(*(d as *const *const u16)),
                }
            };
            out.push(Rec { kind: k, value, ttl: rec.ttl });
        }
        p = rec.next;
    }
    // SAFETY: the list DnsQuery_W allocated; 1 = DnsFreeRecordList.
    unsafe { DnsRecordListFree(list, 1) };
    Ok(out)
}

/// Opens a URL with the default browser.
pub fn open_url(url: &str) {
    let (op, f) = (wide("open"), wide(url));
    // SAFETY: NUL-terminated strings that outlive the call; 1 = SW_SHOWNORMAL.
    unsafe { ShellExecuteW(0, op.as_ptr(), f.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
}
