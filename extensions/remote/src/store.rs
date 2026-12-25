//! Saved connections. The whole list (hosts, users, passwords, key paths, S3 keys,
//! host key fingerprints) is this extension's share of the app's encrypted vault.

use std::io;
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Proto {
    Ftp,
    /// AUTH TLS on the normal port.
    Ftps,
    /// TLS from the first byte (port 990).
    FtpsImplicit,
    Sftp,
    Scp,
    S3,
    WebDav,
    WebDavs,
}

impl Proto {
    pub const ALL: [Proto; 8] = [Proto::Ftp, Proto::Ftps, Proto::FtpsImplicit, Proto::Sftp, Proto::Scp, Proto::S3, Proto::WebDav, Proto::WebDavs];

    pub fn key(self) -> &'static str {
        match self {
            Proto::Ftp => "ftp",
            Proto::Ftps => "ftps",
            Proto::FtpsImplicit => "ftps-implicit",
            Proto::Sftp => "sftp",
            Proto::Scp => "scp",
            Proto::S3 => "s3",
            Proto::WebDav => "webdav",
            Proto::WebDavs => "webdavs",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Proto::Ftp => "FTP",
            Proto::Ftps => "FTPS (explicit TLS)",
            Proto::FtpsImplicit => "FTPS (implicit TLS)",
            Proto::Sftp => "SFTP",
            Proto::Scp => "SCP",
            Proto::S3 => "S3",
            Proto::WebDav => "WebDAV (http)",
            Proto::WebDavs => "WebDAV (https)",
        }
    }

    pub fn from_key(s: &str) -> Option<Proto> {
        Proto::ALL.into_iter().find(|p| p.key() == s)
    }

    pub fn default_port(self) -> u16 {
        match self {
            Proto::Ftp | Proto::Ftps => 21,
            Proto::FtpsImplicit => 990,
            Proto::Sftp | Proto::Scp => 22,
            Proto::S3 | Proto::WebDavs => 443,
            Proto::WebDav => 80,
        }
    }

    pub fn is_ssh(self) -> bool {
        matches!(self, Proto::Sftp | Proto::Scp)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conn {
    pub name: String,
    pub proto: Proto,
    /// Host name or address; S3: the endpoint ("s3.amazonaws.com", a MinIO host...).
    pub host: String,
    /// 0 = the protocol's default.
    pub port: u16,
    /// S3: the access key id.
    pub user: String,
    /// S3: the secret key; SSH with a key file: the key's passphrase.
    pub password: String,
    /// Folder opened on connect ("/pub"; S3: "/bucket/prefix").
    pub path: String,
    /// SSH private key file; empty: password, then the SSH agent.
    pub key_file: String,
    /// FTP: passive mode (else active).
    pub passive: bool,
    pub region: String,
    /// S3: https://host/bucket/key instead of https://bucket.host/key (MinIO etc.).
    pub path_style: bool,
    /// SSH host key (SHA-256, hex) seen on the first connect; a different one is refused.
    pub host_key: String,
    /// Seconds a connect or a server's answer may take; 0 = `TIMEOUT`.
    pub timeout: u32,
    /// Seconds between keepalives on an idle connection; 0 = none.
    pub keepalive: u32,
    /// Further tries when connecting fails (not after a refused login), and the
    /// seconds waited before each.
    pub retries: u32,
    pub retry_wait: u32,
    /// Seconds between this connection's start and the next one's when several are connected at once.
    pub next_wait: u32,
    /// Minutes an unused connection stays open; 0 = until disconnected by hand.
    pub idle_close: u32,
    /// SSH: try the keys of the running agent (Pageant, OpenSSH agent).
    pub agent: bool,
    /// SSH: answer keyboard-interactive prompts with the password.
    pub kbd: bool,
    /// SSH: compress the stream (slow links).
    pub compress: bool,
    /// SFTP: a server without the SFTP subsystem is used over SCP and a shell.
    pub scp_fallback: bool,
    /// SSH key exchange algorithms in order of preference, comma separated; empty = the library's order.
    pub kex: String,
}

/// Seconds a connect or an answer may take when the connection sets none.
pub const TIMEOUT: u32 = 15;

impl Conn {
    pub fn new(name: String) -> Self {
        Conn {
            name,
            proto: Proto::Sftp,
            host: String::new(),
            port: 0,
            user: String::new(),
            password: String::new(),
            path: String::new(),
            key_file: String::new(),
            passive: true,
            region: String::new(),
            path_style: false,
            host_key: String::new(),
            timeout: 0,
            keepalive: 30,
            retries: 2,
            retry_wait: 5,
            next_wait: 1,
            idle_close: 10,
            agent: true,
            kbd: true,
            compress: false,
            scp_fallback: true,
            kex: String::new(),
        }
    }

    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(if self.timeout == 0 { TIMEOUT } else { self.timeout } as u64)
    }

    pub fn port(&self) -> u16 {
        if self.port == 0 { self.proto.default_port() } else { self.port }
    }

    /// The folder opened on connect, starting with '/'; "" (no path given): the
    /// server's own start folder, asked on connect.
    pub fn start(&self) -> String {
        let p = self.path.trim().replace('\\', "/");
        if p.is_empty() || p.starts_with('/') { p } else { format!("/{p}") }
    }
}

#[derive(Default)]
pub struct Store {
    pub conns: Vec<Conn>,
    /// The app's vault has a master password not given yet.
    pub locked: bool,
    loaded: bool,
}

static STORE: Mutex<Store> = Mutex::new(Store { conns: Vec::new(), locked: false, loaded: false });

/// The store, read from the app's vault on first use (and while it is locked).
pub fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut s = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if !s.loaded || s.locked {
        s.loaded = true;
        match sc_api::vault().read() {
            Ok(t) => {
                s.conns = t.as_deref().map(parse).unwrap_or_default();
                s.locked = false;
            }
            Err(sc_api::VaultLocked) => s.locked = true,
        }
    }
    f(&mut s)
}

/// A login typed into the prompt and not saved: (connection, user, password), kept
/// while the app runs.
static TYPED: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());

pub fn set_typed(name: &str, user: String, password: String) {
    let mut t = TYPED.lock().unwrap_or_else(|e| e.into_inner());
    t.retain(|x| x.0 != name);
    t.push((name.to_string(), user, password));
}

/// The saved connection, with the login typed for it this run.
pub fn find(name: &str) -> Option<Conn> {
    let mut c = with(|s| s.conns.iter().find(|c| c.name == name).cloned())?;
    if let Some((_, u, p)) = TYPED.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|x| x.0 == name) {
        (c.user, c.password) = (u.clone(), p.clone());
    }
    Some(c)
}

/// Remembers a host key seen on the first connect.
pub fn set_host_key(name: &str, key: &str) -> io::Result<()> {
    with(|s| {
        if let Some(c) = s.conns.iter_mut().find(|c| c.name == name) {
            c.host_key = key.to_string();
        }
        s.save()
    })
}

impl Store {
    /// Encrypted by the app, with the other extensions' secrets but out of their reach.
    pub fn save(&self) -> io::Result<()> {
        if self.locked {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, sc_api::tr("rm_locked")));
        }
        sc_api::vault().write(&serialize(&self.conns))
    }
}

// ---- plain text inside the blob (never written to disk as is) ----

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r")
}

fn unesc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(c) => out.push(c),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn serialize(conns: &[Conn]) -> String {
    let mut s = String::new();
    for c in conns {
        let b = |v: bool| if v { "1" } else { "0" };
        s.push_str(&format!(
            "[{}]\nproto={}\nhost={}\nport={}\nuser={}\npassword={}\npath={}\nkey_file={}\npassive={}\nregion={}\npath_style={}\nhost_key={}\ntimeout={}\nkeepalive={}\nretries={}\nretry_wait={}\nnext_wait={}\nidle_close={}\nagent={}\nkbd={}\ncompress={}\nscp_fallback={}\nkex={}\n\n",
            esc(&c.name),
            c.proto.key(),
            esc(&c.host),
            c.port,
            esc(&c.user),
            esc(&c.password),
            esc(&c.path),
            esc(&c.key_file),
            b(c.passive),
            esc(&c.region),
            b(c.path_style),
            esc(&c.host_key),
            c.timeout,
            c.keepalive,
            c.retries,
            c.retry_wait,
            c.next_wait,
            c.idle_close,
            b(c.agent),
            b(c.kbd),
            b(c.compress),
            b(c.scp_fallback),
            esc(&c.kex)
        ));
    }
    s
}

fn parse(text: &str) -> Vec<Conn> {
    let mut v: Vec<Conn> = Vec::new();
    for line in text.lines() {
        if let Some(n) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            v.push(Conn::new(unesc(n)));
            continue;
        }
        let (Some(c), Some((k, val))) = (v.last_mut(), line.split_once('=')) else { continue };
        let val = unesc(val);
        match k {
            "proto" => c.proto = Proto::from_key(&val).unwrap_or(Proto::Sftp),
            "host" => c.host = val,
            "port" => c.port = val.parse().unwrap_or(0),
            "user" => c.user = val,
            "password" => c.password = val,
            "path" => c.path = val,
            "key_file" => c.key_file = val,
            "passive" => c.passive = val == "1",
            "region" => c.region = val,
            "path_style" => c.path_style = val == "1",
            "host_key" => c.host_key = val,
            "timeout" => c.timeout = val.parse().unwrap_or(0),
            "keepalive" => c.keepalive = val.parse().unwrap_or(30),
            "retries" => c.retries = val.parse().unwrap_or(2),
            "retry_wait" => c.retry_wait = val.parse().unwrap_or(5),
            "next_wait" => c.next_wait = val.parse().unwrap_or(1),
            "idle_close" => c.idle_close = val.parse().unwrap_or(10),
            "agent" => c.agent = val == "1",
            "kbd" => c.kbd = val == "1",
            "compress" => c.compress = val == "1",
            "scp_fallback" => c.scp_fallback = val == "1",
            "kex" => c.kex = val,
            _ => {}
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut c = Conn::new("a [b]\nc".into());
        c.proto = Proto::S3;
        c.password = "p=w\\x".into();
        c.path_style = true;
        (c.timeout, c.next_wait, c.keepalive, c.agent, c.compress, c.kex) = (40, 7, 0, false, true, "curve25519-sha256,ecdh-sha2-nistp256".into());
        assert_eq!(parse(&serialize(std::slice::from_ref(&c))), vec![c]);
    }
}
