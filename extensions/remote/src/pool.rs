//! Sessions per connection. Each saved connection has its own pool, so several
//! connections work at once, and one connection serves the panel listing and
//! several transfers side by side (up to `MAX` sessions; a server often limits
//! connections per address).

use crate::store::{Conn, Proto};
use sc_api::{trf, RCaps, RStat, RemoteFs, RemoteWriter, VEntry};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// One item of a remote folder.
pub struct Item {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Unix attributes of a remote item (Properties).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attrs {
    /// Names where the server tells them, else the numeric ids.
    pub owner: String,
    pub group: String,
    /// Permission bits with setuid, setgid and sticky (0o7777).
    pub mode: u32,
    pub size: u64,
    pub is_dir: bool,
}

/// What Properties changes; None = left as it is.
#[derive(Clone, Debug, Default)]
pub struct Change {
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
    pub recursive: bool,
    /// Recursive: folders also get x where they get r (files keep the plain mode).
    pub add_x: bool,
}

/// One logged-in connection of a protocol. Paths are absolute, '/' separated.
pub trait Session: Send {
    fn list(&mut self, dir: &str) -> io::Result<Vec<Item>>;
    fn stat(&mut self, path: &str) -> io::Result<Option<RStat>> {
        let (dir, name) = crate::util::split(path);
        if name.is_empty() {
            return Ok(Some(RStat { is_dir: true, size: 0, modified: None }));
        }
        Ok(self.list(dir)?.into_iter().find(|i| i.name == name).map(|i| RStat { is_dir: i.is_dir, size: i.size, modified: i.modified }))
    }
    fn open(&mut self, path: &str, offset: u64) -> io::Result<Box<dyn Read + Send>>;
    fn create(&mut self, path: &str, offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>>;
    fn mkdir(&mut self, path: &str) -> io::Result<()>;
    fn remove(&mut self, path: &str, is_dir: bool) -> io::Result<()>;
    fn rename(&mut self, from: &str, to: &str) -> io::Result<()>;
    /// The folder the server starts a login in (home); "/" where there is none.
    fn home(&mut self) -> io::Result<String> {
        Ok("/".into())
    }
    fn attrs(&mut self, _path: &str) -> io::Result<Attrs> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    fn set_attrs(&mut self, _path: &str, _ch: &Change) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Bytes of a folder with everything in it.
    fn tree_size(&mut self, _path: &str) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Hex digest computed by the server; `alg`: md5, sha1, sha256, sha512.
    fn checksum(&mut self, _path: &str, _alg: &str) -> io::Result<String> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Still usable after a while idle (FTP NOOP...).
    fn alive(&mut self) -> bool {
        true
    }
}

pub fn caps(p: Proto) -> RCaps {
    match p {
        Proto::Ftp | Proto::Ftps | Proto::FtpsImplicit | Proto::Sftp => RCaps { resume: true, atomic: false },
        Proto::Scp => RCaps { resume: false, atomic: false },
        Proto::S3 | Proto::WebDav | Proto::WebDavs => RCaps { resume: false, atomic: true },
    }
}

fn connect(c: &Conn) -> io::Result<Box<dyn Session>> {
    match c.proto {
        Proto::Ftp | Proto::Ftps | Proto::FtpsImplicit => Ok(Box::new(crate::ftp::Ftp::connect(c)?)),
        Proto::Sftp | Proto::Scp => Ok(Box::new(crate::ssh::Ssh::connect(c)?)),
        Proto::WebDav | Proto::WebDavs => Ok(Box::new(crate::dav::Dav::new(c))),
        Proto::S3 => Ok(Box::new(crate::s3::S3::new(c))),
    }
}

const MAX: usize = 4;
/// An idle session older than this is checked before use.
const CHECK_AFTER: Duration = Duration::from_secs(30);

/// A session waiting in its pool.
struct Idle {
    s: Box<dyn Session>,
    /// Unused since then: closed after the connection's idle limit.
    since: Instant,
    /// Last known to be alive (used, or answered a keepalive).
    alive: Instant,
}

pub struct Pool {
    pub conn: Conn,
    idle: Mutex<Vec<Idle>>,
    busy: Mutex<usize>,
    freed: Condvar,
    /// Of `busy`: leases still connecting.
    dialing: AtomicUsize,
    /// Disconnected by hand: nothing connects through it any more.
    closed: AtomicBool,
}

static POOLS: Mutex<Option<HashMap<String, Arc<Pool>>>> = Mutex::new(None);

/// The pool of a saved connection; a changed connection gets a fresh pool.
pub fn pool(name: &str) -> io::Result<Arc<Pool>> {
    let conn = crate::store::find(name).ok_or_else(|| crate::util::err(io::ErrorKind::NotFound, name))?;
    let mut g = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if let Some(p) = m.get(name) {
        // A learned host key is the same connection; anything else changed means reconnect.
        let bare = |c: &Conn| Conn { host_key: String::new(), ..c.clone() };
        if bare(&p.conn) == bare(&conn) {
            return Ok(p.clone());
        }
    }
    let p = Arc::new(Pool { conn, idle: Mutex::new(Vec::new()), busy: Mutex::new(0), freed: Condvar::new(), dialing: AtomicUsize::new(0), closed: AtomicBool::new(false) });
    m.insert(name.to_string(), p.clone());
    Ok(p)
}

/// Drops a connection's pool (Disconnect); running transfers keep their sessions.
pub fn disconnect(name: &str) -> bool {
    let p = POOLS.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(name));
    if let Some(p) = &p {
        p.closed.store(true, Ordering::Relaxed);
    }
    p.is_some()
}

/// Connections with a live session (idle or at work).
pub fn connected() -> Vec<String> {
    let g = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    g.iter().flatten().filter(|(_, p)| p.sessions() > 0).map(|(n, _)| n.clone()).collect()
}

/// Connections being made that have no session yet.
pub fn dialing() -> Vec<String> {
    let g = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    g.iter().flatten().filter(|(_, p)| p.sessions() == 0 && p.dialing.load(Ordering::Relaxed) > 0).map(|(n, _)| n.clone()).collect()
}

static SWEEPING: AtomicBool = AtomicBool::new(false);
const SWEEP_EVERY: Duration = Duration::from_secs(15);

/// While any connection is open, a thread keeps the idle sessions alive and closes
/// those idle past their connection's limit; it ends with the last session.
fn sweep_while_connected() {
    if SWEEPING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(SWEEP_EVERY);
        let (before, after) = sweep_all();
        if after != before {
            // The panels' server list shows who is connected.
            (sc_api::host().notify)();
        }
        if after == 0 {
            SWEEPING.store(false, Ordering::SeqCst);
            return;
        }
    });
}

/// One round over every pool: (sessions before, after). A connection whose last session
/// turned out dead is made again.
pub fn sweep_all() -> (usize, usize) {
    let pools: Vec<Arc<Pool>> = POOLS.lock().unwrap_or_else(|e| e.into_inner()).iter().flatten().map(|(_, p)| p.clone()).collect();
    let count = || pools.iter().map(|p| p.sessions()).sum::<usize>();
    let before = count();
    for p in &pools {
        if p.sweep() && p.sessions() == 0 {
            crate::links::dropped(&p.conn.name);
        }
    }
    (before, count())
}

/// A session taken from a pool; goes back when dropped, unless it failed.
pub struct Lease {
    pool: Arc<Pool>,
    s: Option<Box<dyn Session>>,
    pub ok: bool,
}

impl Lease {
    pub fn get(&mut self) -> &mut dyn Session {
        self.s.as_deref_mut().expect("lease used after drop")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(s) = self.s.take() {
            if self.ok {
                let now = Instant::now();
                self.pool.idle.lock().unwrap_or_else(|e| e.into_inner()).push(Idle { s, since: now, alive: now });
            }
        }
        *self.pool.busy.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.pool.freed.notify_one();
    }
}

impl Pool {
    /// Sessions open to the server: idle and at work.
    pub fn sessions(&self) -> usize {
        let busy = *self.busy.lock().unwrap_or_else(|e| e.into_inner());
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).len() + busy.saturating_sub(self.dialing.load(Ordering::Relaxed))
    }

    /// Closes sessions idle past the connection's limit (or dead), pings the rest. True: one was dead.
    fn sweep(&self) -> bool {
        let mut dead = false;
        let limit = Duration::from_secs(self.conn.idle_close as u64 * 60);
        let ping = Duration::from_secs(self.conn.keepalive as u64);
        // Taken out while pinged: a slow server must not block a lease.
        let taken = std::mem::take(&mut *self.idle.lock().unwrap_or_else(|e| e.into_inner()));
        let mut kept = Vec::new();
        for mut i in taken {
            if self.conn.idle_close > 0 && i.since.elapsed() >= limit {
                continue;
            }
            if self.conn.keepalive > 0 && i.alive.elapsed() >= ping {
                if !i.s.alive() {
                    dead = true;
                    continue;
                }
                i.alive = Instant::now();
            }
            kept.push(i);
        }
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).extend(kept);
        dead
    }

    pub fn lease(self: &Arc<Self>) -> io::Result<Lease> {
        {
            let mut b = self.busy.lock().unwrap_or_else(|e| e.into_inner());
            while *b >= MAX {
                b = self.freed.wait(b).unwrap_or_else(|e| e.into_inner());
            }
            *b += 1;
        }
        let mut lease = Lease { pool: self.clone(), s: None, ok: true };
        loop {
            let idle = self.idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
            match idle {
                Some(mut i) => {
                    if i.alive.elapsed() < CHECK_AFTER || i.s.alive() {
                        lease.s = Some(i.s);
                        return Ok(lease);
                    }
                }
                None => break,
            }
        }
        // `lease` gives the slot back if connecting fails.
        self.dialing.fetch_add(1, Ordering::Relaxed);
        let s = self.dial();
        self.dialing.fetch_sub(1, Ordering::Relaxed);
        lease.s = Some(s?);
        sweep_while_connected();
        Ok(lease)
    }

    /// Connects, with the connection's further tries.
    fn dial(&self) -> io::Result<Box<dyn Session>> {
        let mut tries = 0;
        loop {
            let r = connect(&self.conn);
            if self.closed.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, trf("rm_disconnected", &[&self.conn.name])));
            }
            match r {
                Ok(s) => return Ok(s),
                // Only what waiting can cure: not a refused login, a changed host key
                // or a failed key exchange.
                Err(e) if tries >= self.conn.retries || !network(&e) => return Err(e),
                Err(_) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(self.conn.retry_wait as u64));
                }
            }
        }
    }

    /// Runs one call on a session; an I/O failure drops the session (it may be broken).
    pub fn call<R>(self: &Arc<Self>, f: impl Fn(&mut dyn Session) -> io::Result<R>) -> io::Result<R> {
        let mut l = self.lease()?;
        match f(l.get()) {
            Err(e) if broken(&e) => {
                // A dead idle connection: one retry on a fresh one at once, then the
                // connection's reconnect attempts while the network is the reason.
                l.ok = false;
                drop(l);
                let mut tries = 0;
                loop {
                    let mut l = self.lease()?;
                    let r = f(l.get());
                    l.ok = r.as_ref().err().is_none_or(|e| !broken(e));
                    match r {
                        Err(e) if network(&e) && tries < self.conn.retries && !self.closed.load(Ordering::Relaxed) => {
                            drop(l);
                            tries += 1;
                            std::thread::sleep(Duration::from_secs(self.conn.retry_wait as u64));
                        }
                        r => return r,
                    }
                }
            }
            r => r,
        }
    }
}

/// Errors after which a session is not reused.
fn broken(e: &io::Error) -> bool {
    !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists | io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput)
}

/// The network's fault (a drop, a timeout, an unreachable host): worth another try.
fn network(e: &io::Error) -> bool {
    use io::ErrorKind as K;
    matches!(e.kind(), K::ConnectionReset | K::ConnectionAborted | K::ConnectionRefused | K::NotConnected | K::TimedOut | K::BrokenPipe | K::UnexpectedEof | K::HostUnreachable | K::NetworkUnreachable | K::WouldBlock)
}

/// A reader or writer that keeps its session until it is done.
struct Held<T> {
    inner: Option<T>,
    lease: Option<Lease>,
}

impl<T> Held<T> {
    fn fail<E>(&mut self, r: io::Result<E>) -> io::Result<E> {
        if r.is_err() {
            if let Some(l) = &mut self.lease {
                l.ok = false;
            }
        }
        r
    }
}

impl<T> Drop for Held<T> {
    fn drop(&mut self) {
        // The stream first (it finishes the transfer), then the session goes back.
        self.inner = None;
        let Some(l) = self.lease.take() else { return };
        let (pool, ok) = (l.pool.clone(), l.ok);
        drop(l);
        if !ok && pool.sessions() == 0 {
            crate::links::dropped(&pool.conn.name);
        }
    }
}

impl Read for Held<Box<dyn Read + Send>> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let r = self.inner.as_mut().map_or(Ok(0), |i| i.read(b));
        self.fail(r)
    }
}

impl Write for Held<Box<dyn RemoteWriter>> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let r = self.inner.as_mut().map_or(Ok(0), |i| i.write(b));
        self.fail(r)
    }
    fn flush(&mut self) -> io::Result<()> {
        let r = self.inner.as_mut().map_or(Ok(()), |i| i.flush());
        self.fail(r)
    }
}

impl RemoteWriter for Held<Box<dyn RemoteWriter>> {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        let r = match self.inner.take() {
            Some(w) => w.finish(),
            None => Ok(()),
        };
        self.fail(r)
    }
}

/// The app's view of one connection: virtual paths in, protocol paths out.
pub struct Fs {
    pub name: String,
}

impl Fs {
    fn pool(&self) -> io::Result<Arc<Pool>> {
        pool(&self.name)
    }

    fn rp(&self, path: &Path) -> io::Result<String> {
        match crate::parse(path) {
            Some((n, p)) if n == self.name => {
                let p = crate::resolve(&n, &p)?;
                crate::util::check_path(&p)?;
                Ok(p)
            }
            _ => Err(crate::util::err(io::ErrorKind::InvalidInput, path.to_string_lossy())),
        }
    }
}

impl RemoteFs for Fs {
    fn caps(&self) -> RCaps {
        crate::store::find(&self.name).map_or(RCaps { resume: false, atomic: false }, |c| caps(c.proto))
    }

    fn stat(&self, path: &Path) -> io::Result<Option<RStat>> {
        let p = self.rp(path)?;
        self.pool()?.call(|s| s.stat(&p))
    }

    fn list(&self, path: &Path) -> io::Result<Vec<VEntry>> {
        let p = self.rp(path)?;
        let items = self.pool()?.call(|s| s.list(&p))?;
        Ok(crate::to_entries(&self.name, &p, items))
    }

    fn open(&self, path: &Path, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        let p = self.rp(path)?;
        let mut l = self.pool()?.lease()?;
        let r = l.get().open(&p, offset);
        l.ok = r.is_ok();
        Ok(Box::new(Held { inner: Some(r?), lease: Some(l) }))
    }

    fn create(&self, path: &Path, offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>> {
        let p = self.rp(path)?;
        crate::invalidate(&self.name, crate::util::split(&p).0);
        let mut l = self.pool()?.lease()?;
        let r = l.get().create(&p, offset, size);
        l.ok = r.is_ok();
        Ok(Box::new(Held { inner: Some(r?), lease: Some(l) }))
    }

    fn mkdir(&self, path: &Path) -> io::Result<()> {
        let p = self.rp(path)?;
        crate::invalidate(&self.name, crate::util::split(&p).0);
        self.pool()?.call(|s| s.mkdir(&p))
    }

    fn remove(&self, path: &Path, is_dir: bool) -> io::Result<()> {
        let p = self.rp(path)?;
        crate::invalidate(&self.name, crate::util::split(&p).0);
        self.pool()?.call(|s| s.remove(&p, is_dir))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (a, b) = (self.rp(from)?, self.rp(to)?);
        crate::invalidate(&self.name, crate::util::split(&a).0);
        crate::invalidate(&self.name, crate::util::split(&b).0);
        self.pool()?.call(|s| s.rename(&a, &b))
    }
}

pub fn fs(name: &str) -> Arc<dyn RemoteFs> {
    Arc::new(Fs { name: name.to_string() })
}

pub fn path_of(name: &str, p: &str) -> PathBuf {
    PathBuf::from(format!("{}{name}{p}", crate::ROOT))
}
