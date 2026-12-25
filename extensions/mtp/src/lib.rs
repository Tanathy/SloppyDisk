//! Extension: phones, cameras and players over MTP (Windows Portable Devices, GVfs).
//! Each device is a drive bar button, `mtp:<name>/`; its files are `mtp:<name>/path`.
//! Listings come from a cache filled on a thread (the panel never waits on USB),
//! and the device list follows plugging and unplugging.

#[cfg_attr(windows, path = "wpd.rs")]
#[cfg_attr(not(windows), path = "gvfs.rs")]
mod device;

use sc_api::{tr, Plugin, RCaps, RStat, RemoteFs, RemoteWriter, VEntry};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A listing older than this is fetched again when shown.
const FRESH: Duration = Duration::from_secs(3);

const SCHEME: &str = "mtp:";

pub struct Mtp;

sc_api::export!(Mtp);

static DEVICES: Mutex<Option<Vec<String>>> = Mutex::new(None);

fn rescan() {
    std::thread::spawn(|| {
        let names = device::refresh();
        let changed = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).replace(names.clone()).as_ref() != Some(&names);
        if changed {
            CACHE.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| names.contains(&k.0));
            (sc_api::host().notify)();
        }
    });
}

/// `mtp:dev/a/b` → ("dev", "/a/b").
fn parse(path: &Path) -> Option<(String, String)> {
    let s = path.to_string_lossy().replace('\\', "/");
    let rest = s.strip_prefix(SCHEME)?.trim_start_matches('/');
    let (name, p) = rest.split_once('/').unwrap_or((rest, ""));
    if name.is_empty() {
        return None;
    }
    let mut clean = String::from("/");
    for part in p.split('/').filter(|x| !x.is_empty() && *x != ".") {
        if part == ".." {
            clean = split(&clean).0.to_string();
        } else {
            clean = join(&clean, part);
        }
    }
    Some((name.to_string(), clean))
}

fn path_of(dev: &str, dir: &str) -> PathBuf {
    PathBuf::from(format!("{SCHEME}{dev}{dir}"))
}

/// A name usable as one path segment; device names may hold anything.
fn clean(name: &str) -> String {
    let s: String = name.trim().chars().map(|c| if matches!(c, '/' | '\\' | ':') || c.is_control() { '_' } else { c }).collect();
    if s.is_empty() || s == "." || s == ".." {
        "_".into()
    } else {
        s
    }
}

/// Unique, path-safe names for (id, friendly name) pairs, in order.
fn names(list: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (id, friendly) in list {
        let base = clean(friendly);
        let mut name = base.clone();
        let mut n = 2;
        while out.iter().any(|(_, x)| x.eq_ignore_ascii_case(&name)) {
            name = format!("{base} ({n})");
            n += 1;
        }
        out.push((id.clone(), name));
    }
    out
}

fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(0) => ("/", &path[1..]),
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("/", path),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn entries(dev: &str, dir: &str, v: Vec<device::Obj>) -> Vec<VEntry> {
    v.into_iter()
        .map(|o| VEntry { path: path_of(dev, &join(dir, &o.name)), name: o.name, is_dir: o.stat.is_dir, note: String::new(), size: o.stat.size, modified: o.stat.modified })
        .collect()
}

// ---- panel listing cache ----

#[derive(Default)]
struct Listing {
    entries: Option<Vec<VEntry>>,
    running: bool,
    at: Option<Instant>,
    error: Option<String>,
}

type Key = (String, String);

static CACHE: std::sync::LazyLock<Mutex<HashMap<Key, Listing>>> = std::sync::LazyLock::new(Default::default);

fn sig(v: &[VEntry]) -> Vec<(&str, bool, u64, Option<std::time::SystemTime>)> {
    v.iter().map(|e| (e.name.as_str(), e.is_dir, e.size, e.modified)).collect()
}

/// The last listing at once; a fresh one is fetched behind it and the panels
/// re-list when it differs.
fn cached_list(dev: &str, dir: &str) -> io::Result<Vec<VEntry>> {
    let key = (dev.to_string(), dir.to_string());
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let l = g.entry(key.clone()).or_default();
    if let Some(e) = l.error.take() {
        return Err(io::Error::other(e));
    }
    if !l.running && l.at.is_none_or(|t| t.elapsed() > FRESH) {
        l.running = true;
        std::thread::spawn(move || {
            let r = device::list(&key.0, &key.1).map(|v| entries(&key.0, &key.1, v));
            let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let Some(l) = g.get_mut(&key) else { return };
            l.running = false;
            l.at = Some(Instant::now());
            let changed = match r {
                Ok(v) => {
                    let ch = l.entries.as_ref().is_none_or(|old| sig(old) != sig(&v));
                    l.entries = Some(v);
                    ch
                }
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

// ---- file system for jobs ----

struct Fs;

fn target(path: &Path) -> io::Result<(String, String)> {
    parse(path).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, tr("mtp_gone")))
}

fn touched(dev: &str, dir: &str) {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| !(k.0 == dev && (k.1 == dir || k.1.starts_with(&join(dir, "")))));
}

impl RemoteFs for Fs {
    fn caps(&self) -> RCaps {
        // An object appears on the device only when its upload is committed.
        RCaps { resume: false, atomic: true }
    }
    fn stat(&self, path: &Path) -> io::Result<Option<RStat>> {
        let (dev, p) = target(path)?;
        device::stat(&dev, &p)
    }
    fn list(&self, path: &Path) -> io::Result<Vec<VEntry>> {
        let (dev, dir) = target(path)?;
        device::list(&dev, &dir).map(|v| entries(&dev, &dir, v))
    }
    fn open(&self, path: &Path, offset: u64) -> io::Result<Box<dyn io::Read + Send>> {
        let (dev, p) = target(path)?;
        let mut r = device::open(&dev, &p)?;
        // The streams need not seek: skip by reading.
        io::copy(&mut io::Read::take(&mut r, offset), &mut io::sink())?;
        Ok(r)
    }
    fn create(&self, path: &Path, _offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>> {
        let (dev, p) = target(path)?;
        let w = device::create_file(&dev, &p, size)?;
        touched(&dev, split(&p).0);
        Ok(w)
    }
    fn mkdir(&self, path: &Path) -> io::Result<()> {
        let (dev, p) = target(path)?;
        device::mkdir(&dev, &p)?;
        touched(&dev, split(&p).0);
        Ok(())
    }
    fn remove(&self, path: &Path, _is_dir: bool) -> io::Result<()> {
        let (dev, p) = target(path)?;
        device::remove(&dev, &p)?;
        touched(&dev, split(&p).0);
        Ok(())
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let ((dev, a), (dev2, b)) = (target(from)?, target(to)?);
        if dev != dev2 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, tr("mtp_move")));
        }
        device::rename(&dev, &a, &b)?;
        touched(&dev, split(&a).0);
        Ok(())
    }
}

impl Plugin for Mtp {
    fn id(&self) -> &'static str {
        "mtp"
    }
    fn name(&self) -> String {
        tr("mtp_name").into()
    }
    fn description(&self) -> String {
        tr(if device::available() { "mtp_desc" } else { "mtp_no_gvfs" }).into()
    }
    fn roots(&self) -> Vec<(String, PathBuf)> {
        let mut g = DEVICES.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some(v) => v.iter().map(|n| (n.clone(), path_of(n, "/"))).collect(),
            None => {
                *g = Some(Vec::new());
                drop(g);
                device::watch(rescan);
                rescan();
                Vec::new()
            }
        }
    }
    fn list(&self, path: &Path) -> Option<io::Result<Vec<VEntry>>> {
        let (dev, dir) = parse(path)?;
        Some(cached_list(&dev, &dir))
    }
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        let (dev, dir) = parse(path)?;
        (dir != "/").then(|| path_of(&dev, split(&dir).0))
    }
    fn remote(&self, path: &Path) -> Option<Arc<dyn RemoteFs>> {
        parse(path)?;
        Some(Arc::new(Fs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names() {
        let n = names(&[("a".into(), "Pixel 8".into()), ("b".into(), "pixel 8".into()), ("c".into(), "A/B: C".into()), ("d".into(), " ".into())]);
        let n: Vec<_> = n.into_iter().map(|x| x.1).collect();
        assert_eq!(n, ["Pixel 8", "pixel 8 (2)", "A_B_ C", "_"]);
    }

    #[test]
    fn device_paths() {
        assert_eq!(split("/"), ("/", ""));
        assert_eq!(split("/a"), ("/", "a"));
        assert_eq!(split("/a/b"), ("/a", "b"));
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/a", "b"), "/a/b");
    }

    #[test]
    fn paths() {
        assert_eq!(parse(Path::new("mtp:Pixel 8/DCIM/Camera")), Some(("Pixel 8".into(), "/DCIM/Camera".into())));
        assert_eq!(parse(Path::new(r"mtp:Pixel 8\a\..\b")), Some(("Pixel 8".into(), "/b".into())));
        assert_eq!(parse(Path::new("mtp:Pixel 8/")), Some(("Pixel 8".into(), "/".into())));
        assert_eq!(parse(Path::new("mtp:")), None);
        assert_eq!(parse(Path::new("C:/x")), None);
        assert_eq!(Mtp.parent(Path::new("mtp:P/a/b")), Some(PathBuf::from("mtp:P/a")));
        assert_eq!(Mtp.parent(Path::new("mtp:P/a")), Some(PathBuf::from("mtp:P/")));
        assert_eq!(Mtp.parent(Path::new("mtp:P/")), None);
    }
}
