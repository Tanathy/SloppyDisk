//! Extension: remote file systems in the panels — FTP, FTPS, SFTP, SCP, S3 and
//! WebDAV — and URL download. `remote:` lists the saved connections; a connection's
//! files are `remote:<name>/path`. Listings come from a cache and are fetched on a
//! thread (the panel never waits on the network); the panels re-list when they
//! arrive. Copy, move, delete, mkdir and rename run as the app's jobs through
//! `RemoteFs`. Connections, passwords included, are stored encrypted (store.rs).

mod dav;
mod ftp;
mod links;
mod pool;
mod props;
mod s3;
mod ssh;
mod store;
mod ui;
mod util;

use sc_api::{tr, Command, Ctx, Outcome, Plugin, RemoteFs, VEntry};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const ROOT: &str = "remote:";

pub struct Remote;

sc_api::export!(Remote);

static STATUS: Mutex<String> = Mutex::new(String::new());

/// Last problem worth showing in the connection manager.
pub fn set_status(s: String) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = s;
    (sc_api::host().request_repaint)();
}

pub fn status() -> String {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// `remote:name/a/b` → ("name", "/a/b"); None for the root and foreign paths.
pub fn parse(path: &Path) -> Option<(String, String)> {
    let s = path.to_string_lossy().replace('\\', "/");
    let rest = s.strip_prefix(ROOT)?;
    if rest.trim_matches('/').is_empty() {
        return None;
    }
    let rest = rest.trim_start_matches('/');
    // "remote:name" (no folder): the server's start folder, see `resolve`.
    let Some((name, p)) = rest.split_once('/') else { return Some((rest.to_string(), String::new())) };
    let mut clean = String::from("/");
    for part in p.split('/').filter(|x| !x.is_empty() && *x != ".") {
        if part == ".." {
            let (parent, _) = util::split(&clean);
            clean = parent.to_string();
        } else {
            clean = util::join(&clean, part);
        }
    }
    Some((name.to_string(), clean))
}

/// A parsed folder made absolute: "" is the connection's start folder, else the server's
/// (asked once per run).
pub fn resolve(name: &str, dir: &str) -> std::io::Result<String> {
    static HOME: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
    if !dir.is_empty() {
        return Ok(dir.to_string());
    }
    if let Some(start) = store::find(name).map(|c| c.start()).filter(|s| !s.is_empty()) {
        return Ok(start);
    }
    if let Some(h) = HOME.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(name) {
        return Ok(h.clone());
    }
    let h = pool::pool(name)?.call(|s| s.home())?;
    HOME.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(name.to_string(), h.clone());
    Ok(h)
}

/// (connection, server paths) when all `targets` are items of one SFTP/SCP connection.
fn ssh_targets(targets: &[PathBuf]) -> Option<(String, Vec<String>)> {
    let parsed: Vec<(String, String)> = targets.iter().map(|t| parse(t).filter(|(_, d)| !d.is_empty() && d != "/")).collect::<Option<_>>()?;
    let name = parsed.first()?.0.clone();
    let ssh = store::find(&name).is_some_and(|c| c.proto.is_ssh());
    (ssh && parsed.iter().all(|p| p.0 == name)).then(|| (name, parsed.into_iter().map(|p| p.1).collect()))
}

/// The saved connections among `targets`, when nothing else is there (the list's own
/// "New connection" row does not count).
fn servers(targets: &[PathBuf]) -> Vec<String> {
    let own = targets.iter().filter(|t| !t.to_string_lossy().starts_with("command:"));
    own.map(|t| parse(t).filter(|(_, d)| d.is_empty()).map(|(n, _)| n)).collect::<Option<_>>().unwrap_or_default()
}

fn is_root(path: &Path) -> bool {
    let s = path.to_string_lossy().replace('\\', "/");
    s.strip_prefix(ROOT).is_some_and(|r| r.trim_matches('/').is_empty())
}

pub fn to_entries(name: &str, dir: &str, items: Vec<pool::Item>) -> Vec<VEntry> {
    items
        .into_iter()
        // Names a server sends are untrusted: one that is not a plain name is dropped.
        .filter(|i| util::safe_name(&i.name))
        .map(|i| VEntry { path: pool::path_of(name, &util::join(dir, &i.name)), name: i.name, is_dir: i.is_dir, note: String::new(), size: i.size, modified: i.modified })
        .collect()
}

// ---- panel listing cache ----

struct Listing {
    entries: Option<Vec<VEntry>>,
    at: Instant,
    running: bool,
    error: Option<String>,
}

type Key = (String, String);

static CACHE: Mutex<Option<HashMap<Key, Listing>>> = Mutex::new(None);

/// A listing older than this is fetched again (in the background) when shown.
const FRESH: Duration = Duration::from_secs(3);

/// A folder changed (our own job wrote there): the next look fetches it again.
pub fn invalidate(name: &str, dir: &str) {
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    // The start folder is also listed under no name.
    for d in [dir, ""] {
        if let Some(l) = m.get_mut(&(name.to_string(), d.to_string())) {
            l.at = Instant::now() - FRESH * 2;
        }
    }
}

fn forget(name: &str) {
    if let Some(m) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.retain(|k, _| k.0 != name);
    }
}

/// The connections waiting for the login prompt, and why (the server's refusal).
static ASK: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Connections whose prompt is open: one prompt each.
static ASKING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Asks the app for the login prompt of `name` when it has no saved password (a saved
/// one that the server refuses is an error to show). True: the prompt is on its way.
fn ask_login(name: &str, why: &str) -> bool {
    let saved = store::with(|s| s.conns.iter().any(|c| c.name == name && !c.password.is_empty() && !c.user.trim().is_empty()));
    if saved {
        return false;
    }
    let mut asking = ASKING.lock().unwrap_or_else(|e| e.into_inner());
    if !asking.iter().any(|n| n == name) {
        asking.push(name.to_string());
        ASK.lock().unwrap_or_else(|e| e.into_inner()).push((name.to_string(), why.to_string()));
        (sc_api::host().notify)();
    }
    true
}

/// The login prompt of `name` closed (answered or not).
pub fn login_done(name: &str) {
    ASKING.lock().unwrap_or_else(|e| e.into_inner()).retain(|n| n != name);
}

fn sig(v: &[VEntry]) -> Vec<(String, bool, u64, Option<std::time::SystemTime>)> {
    v.iter().map(|e| (e.name.clone(), e.is_dir, e.size, e.modified)).collect()
}

fn cached_list(name: &str, dir: &str) -> std::io::Result<Vec<VEntry>> {
    let key = (name.to_string(), dir.to_string());
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let l = g.get_or_insert_with(HashMap::new).entry(key.clone()).or_insert(Listing { entries: None, at: Instant::now(), running: false, error: None });
    if let Some(e) = l.error.take() {
        return Err(std::io::Error::other(e));
    }
    let stale = l.entries.is_none() || l.at.elapsed() > FRESH;
    if stale && !l.running {
        l.running = true;
        std::thread::spawn(move || {
            let r = resolve(&key.0, &key.1).and_then(|dir| pool::pool(&key.0).and_then(|p| p.call(|s| s.list(&dir))).map(|items| to_entries(&key.0, &dir, items)));
            let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let Some(l) = g.get_or_insert_with(HashMap::new).get_mut(&key) else { return };
            l.running = false;
            l.at = Instant::now();
            let changed = match r {
                Ok(v) => {
                    let ch = l.entries.as_ref().is_none_or(|old| sig(old) != sig(&v));
                    l.entries = Some(v);
                    ch
                }
                // A refused login without a saved password: the prompt, not an error.
                Err(e) if util::is_auth(&e) && ask_login(&key.0, &e.to_string()) => false,
                Err(e) => {
                    l.error = Some(e.to_string());
                    true
                }
            };
            drop(g);
            if changed {
                (sc_api::host().notify)();
            }
        });
    }
    Ok(l.entries.clone().unwrap_or_default())
}

fn root_entries() -> std::io::Result<Vec<VEntry>> {
    if store::with(|s| s.locked) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, tr("rm_locked")));
    }
    let (on, dialing) = (pool::connected(), links::connecting());
    let mut v: Vec<VEntry> = store::with(|s| {
        s.conns
            .iter()
            .map(|c| {
                let note = if on.contains(&c.name) {
                    tr("rm_online").to_string()
                } else if dialing.contains(&c.name) {
                    tr("rm_connecting").to_string()
                } else {
                    c.proto.key().to_uppercase()
                };
                // Without the start folder: a path into the server would be deleted there, not the entry here.
                VEntry::folder(c.name.clone(), pool::path_of(&c.name, ""), &format!("<{note}>"))
            })
            .collect()
    });
    // The list itself offers adding a server: Enter opens the connection form.
    v.push(VEntry { name: tr("rm_cmd_new").into(), path: PathBuf::from("command:remote.new"), is_dir: false, note: " ".into(), size: 0, modified: None });
    Ok(v)
}

impl Plugin for Remote {
    fn id(&self) -> &'static str {
        "remote"
    }
    fn name(&self) -> String {
        tr("rm_name").into()
    }
    fn description(&self) -> String {
        tr("rm_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![
            Command { id: "connect", label: "rm_cmd_connect", keys: "Ctrl+F" },
            Command { id: "new", label: "rm_cmd_new", keys: "Ctrl+N" },
            Command { id: "disconnect", label: "rm_cmd_disconnect", keys: "Ctrl+Shift+F" },
            Command { id: "download", label: "rm_cmd_download", keys: "" },
            Command { id: "props", label: "rm_props", keys: "" },
            Command { id: "link", label: "rm_connect", keys: "" },
        ]
    }
    /// Saved connections: connect, disconnect. Properties: for items on one SSH
    /// connection (owner, permissions, checksum).
    fn context_items(&self, targets: &[PathBuf]) -> Vec<usize> {
        let names = servers(targets);
        if !names.is_empty() {
            let (on, dialing) = (pool::connected(), links::connecting());
            let up = |n: &String| on.contains(n) || dialing.contains(n);
            return [(5, names.iter().any(|n| !up(n))), (2, names.iter().any(up))].into_iter().filter(|x| x.1).map(|x| x.0).collect();
        }
        if ssh_targets(targets).is_some() { vec![4] } else { Vec::new() }
    }
    fn run(&self, cmd: &str, ctx: &Ctx) -> Outcome {
        match cmd {
            "connect" => Outcome::Pane(Box::new(ui::Manager::new(false))),
            "new" => Outcome::Pane(Box::new(ui::Manager::new(true))),
            "link" => {
                links::connect(servers(ctx.selected));
                Outcome::None
            }
            // The marked connections in the list, or the one the panel is on.
            "disconnect" => match (servers(ctx.selected), parse(ctx.dir)) {
                (names, None) if !names.is_empty() => {
                    names.iter().for_each(|n| links::disconnect(n));
                    (sc_api::host().notify)();
                    Outcome::None
                }
                (_, Some((name, _))) => {
                    links::disconnect(&name);
                    Outcome::Navigate(PathBuf::from(ROOT))
                }
                _ => Outcome::Message(tr("rm_not_remote").into()),
            },
            "props" => match ssh_targets(ctx.selected) {
                Some((name, paths)) => Outcome::Window(Box::new(props::Props::new(name, paths))),
                None => Outcome::Message(tr("rm_props_ssh_only").into()),
            },
            "download" => {
                // Into the active panel's folder, or the other's when the active one is remote.
                let dest = if parse(ctx.dir).is_none() && !is_root(ctx.dir) { ctx.dir } else { ctx.other };
                Outcome::Pane(Box::new(ui::Download::new(dest)))
            }
            _ => Outcome::None,
        }
    }
    fn roots(&self) -> Vec<(String, PathBuf)> {
        vec![(tr("rm_root_label").into(), PathBuf::from(ROOT))]
    }
    fn list(&self, path: &Path) -> Option<std::io::Result<Vec<VEntry>>> {
        if is_root(path) {
            return Some(root_entries());
        }
        let (name, dir) = parse(path)?;
        if store::with(|s| s.locked) {
            return Some(Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, tr("rm_locked"))));
        }
        // Disconnected by hand while a panel shows it: a re-listing does not connect again.
        if links::is_off(&name) {
            return Some(Ok(Vec::new()));
        }
        // SSH has no anonymous login: without a user the prompt comes before connecting.
        if store::find(&name).is_some_and(|c| c.proto.is_ssh() && c.user.trim().is_empty()) {
            ask_login(&name, "");
            return Some(Ok(Vec::new()));
        }
        Some(cached_list(&name, &dir))
    }
    fn enter(&self, path: &Path) {
        if let Some((name, _)) = parse(path) {
            links::set_on(&name);
        }
    }
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        if is_root(path) {
            return None;
        }
        let (name, dir) = parse(path)?;
        Some(if dir == "/" || dir.is_empty() { PathBuf::from(ROOT) } else { pool::path_of(&name, util::split(&dir).0) })
    }
    /// Saved connections (the entries of `remote:`): removed from the vault.
    fn delete(&self, items: &[PathBuf]) -> Option<std::io::Result<()>> {
        let names: Vec<String> = items.iter().map(|p| parse(p).filter(|(_, d)| d.is_empty()).map(|(n, _)| n)).collect::<Option<_>>()?;
        for n in &names {
            links::disconnect(n);
        }
        Some(store::with(|s| {
            s.conns.retain(|c| !names.contains(&c.name));
            s.save()
        }))
    }
    fn take_outcome(&self) -> Option<Outcome> {
        if let Some(m) = links::take_message() {
            return Some(Outcome::Message(m));
        }
        let (name, why) = {
            let mut ask = ASK.lock().unwrap_or_else(|e| e.into_inner());
            if ask.is_empty() {
                return None;
            }
            ask.remove(0)
        };
        let c = store::find(&name)?;
        Some(Outcome::Window(Box::new(ui::Login::new(c, why))))
    }
    fn remote(&self, path: &Path) -> Option<Arc<dyn RemoteFs>> {
        let (name, _) = parse(path)?;
        Some(pool::fs(&name))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(parse(Path::new("remote:srv/a/b")), Some(("srv".into(), "/a/b".into())));
        assert_eq!(parse(Path::new(r"remote:srv/a\b\..\c")), Some(("srv".into(), "/a/c".into())));
        assert_eq!(parse(Path::new("remote:srv")), Some(("srv".into(), String::new())), "no folder: the server's start folder");
        assert_eq!(parse(Path::new("remote:srv/")), Some(("srv".into(), "/".into())));
        assert_eq!(parse(Path::new("remote:")), None);
        assert!(is_root(Path::new("remote:")));
        assert_eq!(Remote.parent(Path::new("remote:srv/a")), Some(PathBuf::from("remote:srv/")));
        assert_eq!(Remote.parent(Path::new("remote:srv/")), Some(PathBuf::from(ROOT)));
    }

    /// The extension's state is one per process: tests that use it take turns.
    pub fn test_host() -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        static HOST: sc_api::Host = sc_api::Host {
            tr: |k| k,
            palette: || unreachable!(),
            layout: || unreachable!(),
            fmt_size: |n| n.to_string(),
            notify: || {},
            request_repaint: || {},
            mapped_drives: Vec::new,
            trash: |_| Ok(()),
            config_file: |n| std::env::temp_dir().join(format!("sc-remote-test-{n}")),
            players: |_| Vec::new(),
        };
        sc_api::set_host(&HOST);
        sc_api::set_vault(Box::new(MemVault(std::sync::Mutex::new(None))));
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The app's vault, in memory.
    struct MemVault(std::sync::Mutex<Option<String>>);
    impl sc_api::Vault for MemVault {
        fn read(&self) -> Result<Option<String>, sc_api::VaultLocked> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn write(&self, text: &str) -> std::io::Result<()> {
            *self.0.lock().unwrap() = Some(text.to_string());
            Ok(())
        }
        fn ask_unlock(&self) {}
    }

    /// A refused login asks with a window only when no password is saved; an SSH
    /// connection without a user asks before connecting.
    #[test]
    fn login_prompt_when_nothing_is_saved() {
        let _turn = test_host();
        let mut a = store::Conn::new("nopass".into());
        a.user = "me".into();
        let mut b = store::Conn::new("saved".into());
        (b.user, b.password) = ("me".into(), "pw".into());
        let c = store::Conn::new("nouser".into());
        store::with(|s| s.conns.extend([a, b, c]));
        assert!(!ask_login("saved", "refused"), "a saved password that fails is an error to show");
        assert!(Remote.take_outcome().is_none());
        assert!(ask_login("nopass", "refused"));
        let window = Remote.take_outcome();
        assert!(matches!(window, Some(Outcome::Window(_))));
        assert!(ask_login("nopass", "refused") && Remote.take_outcome().is_none(), "one prompt per connection");
        // The window closed: the next refusal asks again.
        drop(window);
        assert!(ask_login("nopass", "refused") && Remote.take_outcome().is_some());
        // No user: listing asks first and shows an empty folder meanwhile.
        assert!(matches!(Remote.list(Path::new("remote:nouser")), Some(Ok(v)) if v.is_empty()));
        assert!(matches!(Remote.take_outcome(), Some(Outcome::Window(_))));
        // What the prompt took is used for this run without being saved.
        store::set_typed("nopass", "me".into(), "typed".into());
        assert_eq!(store::find("nopass").map(|c| c.password), Some("typed".into()));
        assert!(store::with(|s| s.conns.iter().all(|c| c.password != "typed")));
    }

    /// Live check against Rebex's public test server (read-only demo account).
    /// `cargo test -p ext_remote -- --ignored live`
    #[test]
    #[ignore]
    fn live_rebex() {
        use crate::pool::Session;
        use std::io::Read;
        let _turn = test_host();
        for proto in [store::Proto::Ftp, store::Proto::Ftps, store::Proto::FtpsImplicit, store::Proto::Sftp, store::Proto::Scp] {
            let mut c = store::Conn::new(format!("rebex-{}", proto.key()));
            c.proto = proto;
            c.host = "test.rebex.net".into();
            c.user = "demo".into();
            c.password = "password".into();
            store::with(|s| s.conns.push(c.clone()));
            let mut s: Box<dyn Session> = if proto.is_ssh() { Box::new(ssh::Ssh::connect(&c).unwrap()) } else { Box::new(ftp::Ftp::connect(&c).unwrap()) };
            let items = s.list("/").unwrap();
            assert!(items.iter().any(|i| i.name == "readme.txt" && !i.is_dir && i.size > 0), "{proto:?}: {:?}", items.iter().map(|i| &i.name).collect::<Vec<_>>());
            assert!(items.iter().any(|i| i.name == "pub" && i.is_dir), "{proto:?}");
            let st = s.stat("/readme.txt").unwrap().unwrap();
            let mut text = String::new();
            s.open("/readme.txt", 0).unwrap().read_to_string(&mut text).unwrap();
            assert_eq!(text.len() as u64, st.size, "{proto:?}");
            assert!(s.stat("/no-such-file").unwrap().is_none(), "{proto:?}");
            println!("{proto:?}: {} items, readme {} bytes", items.len(), text.len());
        }
    }

    /// A whole round against a server of one's own, in the empty folder given:
    /// `SC_SERVER="webdav 127.0.0.1 8080 user password /folder"`.
    #[test]
    #[ignore]
    fn live_round() {
        use crate::pool::Session;
        use std::io::{Read, Write};
        let _turn = test_host();
        let at = std::env::var("SC_SERVER").unwrap();
        let a: Vec<&str> = at.split(' ').collect();
        let mut c = store::Conn::new("round".into());
        c.proto = store::Proto::ALL.into_iter().find(|p| p.key() == a[0]).unwrap();
        (c.host, c.port, c.user, c.password, c.path_style) = (a[1].into(), a[2].parse().unwrap(), a[3].into(), a[4].into(), true);
        c.passive = std::env::var("SC_ACTIVE").is_err();
        let mut s: Box<dyn Session> = match c.proto {
            store::Proto::S3 => Box::new(s3::S3::new(&c)),
            store::Proto::WebDav | store::Proto::WebDavs => Box::new(dav::Dav::new(&c)),
            p if p.is_ssh() => Box::new(ssh::Ssh::connect(&c).unwrap()),
            _ => Box::new(ftp::Ftp::connect(&c).unwrap()),
        };
        let dir = format!("{}/á b", a[5]);
        s.mkdir(&dir).unwrap();
        for (name, size) in [("empty", 0usize), ("small é#%+&.txt", 1000), ("big", 70 << 20)] {
            let data: Vec<u8> = (0..size).map(|i| ((i * 31) >> 7) as u8).collect();
            let path = format!("{dir}/{name}");
            let t = std::time::Instant::now();
            let mut w = s.create(&path, 0, size as u64).unwrap();
            data.chunks(100_000).for_each(|b| w.write_all(b).unwrap());
            w.finish().unwrap();
            let up = t.elapsed();
            let i = s.list(&dir).unwrap().into_iter().find(|i| i.name == name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!((i.is_dir, i.size), (false, size as u64), "{name}");
            assert_eq!(s.stat(&path).unwrap().unwrap().size, size as u64);
            for from in [0, size / 3] {
                let mut got = Vec::new();
                s.open(&path, from as u64).unwrap().read_to_end(&mut got).unwrap();
                assert!(got == data[from..], "{name} from {from}");
            }
            println!("{name}: up {up:?}, all {:?}", t.elapsed());
        }
        s.rename(&format!("{dir}/empty"), &format!("{dir}/moved")).unwrap();
        assert!(s.stat(&format!("{dir}/empty")).unwrap().is_none());
        assert!(s.open(&format!("{dir}/none"), 0).is_err());
        // Reading may be given up in the middle.
        s.open(&format!("{dir}/big"), 0).unwrap().read_exact(&mut [0; 1000]).unwrap();
        for i in s.list(&dir).unwrap() {
            s.remove(&format!("{dir}/{}", i.name), false).unwrap();
        }
        s.remove(&dir, true).unwrap();
        println!("{} ok", c.proto.key());
    }
}
