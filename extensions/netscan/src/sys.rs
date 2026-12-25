//! What the scan asks of the system: adapters, ICMP echo, hardware addresses, names and
//! DNS records. No admin rights needed for any of them.

use std::net::Ipv4Addr;

#[cfg_attr(windows, path = "sys_windows.rs")]
#[cfg_attr(not(windows), path = "sys_linux.rs")]
mod imp;

pub use imp::{adapters, arp, clock, dns, open_url, ping, reverse};

#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    pub description: String,
    pub mac: [u8; 6],
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub gateway: Option<Ipv4Addr>,
    pub dhcp: Option<Ipv4Addr>,
}

pub struct Echo {
    pub rtt: u32,
    pub ttl: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rec {
    pub kind: &'static str,
    pub value: String,
    pub ttl: u32,
}

pub const KINDS: [(u16, &str); 7] = [(1, "A"), (28, "AAAA"), (5, "CNAME"), (15, "MX"), (2, "NS"), (16, "TXT"), (12, "PTR")];
