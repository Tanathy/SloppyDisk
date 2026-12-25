//! Phones and cameras through GVfs, which holds the device for the whole desktop.

use crate::{join, names, split};
use sc_api::{tr, RStat, RemoteWriter};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[derive(Clone)]
pub struct Obj {
    pub name: String,
    pub stat: RStat,
}

/// Name → root URI of the attached devices.
static DEVICES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

pub fn available() -> bool {
    static A: OnceLock<bool> = OnceLock::new();
    *A.get_or_init(|| sc_gio::supports("mtp"))
}

/// Re-reads the connected devices.
pub fn refresh() -> Vec<String> {
    let found: Vec<(String, String)> = sc_gio::devices(&["mtp", "gphoto2"]).into_iter().map(|(name, uri)| (uri, name)).collect();
    let named = names(&found);
    *DEVICES.lock().unwrap_or_else(|e| e.into_inner()) = Some(named.iter().map(|(uri, n)| (n.clone(), uri.clone())).collect());
    named.into_iter().map(|x| x.1).collect()
}

pub fn watch(on_change: fn()) {
    // The first call waits for the desktop's services.
    std::thread::spawn(move || {
        sc_gio::watch(on_change);
        on_change();
    });
}

fn uri(dev: &str, path: &str) -> io::Result<String> {
    let root = DEVICES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|d| d.get(dev).cloned());
    let mut u = root.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, tr("mtp_gone")))?;
    for part in path.split('/').filter(|p| !p.is_empty()) {
        u = sc_gio::child(&u, part)?;
    }
    Ok(u)
}

/// Runs `f` on the file; a device nobody has mounted yet is mounted first.
fn on<R>(dev: &str, path: &str, f: impl Fn(&str) -> io::Result<R>) -> io::Result<R> {
    let u = uri(dev, path)?;
    match f(&u) {
        Err(e) if e.kind() == io::ErrorKind::NotConnected => {
            sc_gio::mount(&uri(dev, "/")?, None)?;
            f(&u)
        }
        r => r,
    }
}

fn stat_of(i: &sc_gio::Item) -> RStat {
    RStat { is_dir: i.is_dir, size: if i.is_dir { 0 } else { i.size }, modified: i.modified }
}

pub fn list(dev: &str, dir: &str) -> io::Result<Vec<Obj>> {
    // Paths of the panels take a backslash for a separator.
    Ok(on(dev, dir, sc_gio::list)?.into_iter().filter(|i| !i.name.contains('\\')).map(|i| Obj { stat: stat_of(&i), name: i.name }).collect())
}

pub fn stat(dev: &str, path: &str) -> io::Result<Option<RStat>> {
    if path == "/" {
        return Ok(Some(RStat { is_dir: true, size: 0, modified: None }));
    }
    Ok(on(dev, path, sc_gio::stat)?.map(|i| stat_of(&i)))
}

pub fn open(dev: &str, path: &str) -> io::Result<Box<dyn io::Read + Send>> {
    match on(dev, path, sc_gio::open) {
        Ok(r) => Ok(Box::new(r)),
        // Many devices only give whole files.
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            let t = Temp::new()?;
            on(dev, path, |u| sc_gio::copy(u, &sc_gio::local(&t.0)?))?;
            // Read on after its name is gone.
            Ok(Box::new(File::open(&t.0)?))
        }
        Err(e) => Err(e),
    }
}

/// A file beside the system's other temporary ones, but on the disk: a video need not fit in memory.
struct Temp(PathBuf);

impl Temp {
    fn new() -> io::Result<Temp> {
        use std::os::unix::fs::OpenOptionsExt;
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = Path::new("/var/tmp").join(format!("sloppydisk-{}-{n}", std::process::id()));
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p)?;
        Ok(Temp(p))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// MTP takes a file whole: it is gathered here and sent by `finish`.
struct Writer {
    file: File,
    temp: Temp,
    dev: String,
    path: String,
}

pub fn create_file(dev: &str, path: &str, _size: u64) -> io::Result<Box<dyn RemoteWriter>> {
    uri(dev, path)?;
    let temp = Temp::new()?;
    Ok(Box::new(Writer { file: File::options().write(true).open(&temp.0)?, temp, dev: dev.into(), path: path.into() }))
}

impl io::Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl RemoteWriter for Writer {
    fn finish(self: Box<Self>) -> io::Result<()> {
        let from = sc_gio::local(&self.temp.0)?;
        on(&self.dev, &self.path, |u| sc_gio::copy(&from, u))
    }
}

pub fn mkdir(dev: &str, path: &str) -> io::Result<()> {
    on(dev, path, sc_gio::mkdir)
}

/// A folder goes with what is in it.
pub fn remove(dev: &str, path: &str) -> io::Result<()> {
    if stat(dev, path)?.is_some_and(|s| s.is_dir) {
        for o in list(dev, path)? {
            remove(dev, &join(path, &o.name))?;
        }
    }
    on(dev, path, sc_gio::remove)
}

/// Renames in place; MTP has no portable move between folders.
pub fn rename(dev: &str, from: &str, to: &str) -> io::Result<()> {
    let ((a, _), (b, name)) = (split(from), split(to));
    if a != b {
        return Err(io::Error::new(io::ErrorKind::Unsupported, tr("mtp_move")));
    }
    on(dev, from, |u| sc_gio::rename(u, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// A local folder in the place of a device. Passes without GIO, too.
    #[test]
    fn a_device() {
        let dir = std::env::temp_dir().join(format!("sc_mtp_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let Ok(root) = sc_gio::local(&dir) else { return };
        *DEVICES.lock().unwrap() = Some([("Phone".to_string(), root)].into());
        mkdir("Phone", "/DCIM").unwrap();
        let path = "/DCIM/a b#1.jpg";
        // Not finished: nothing arrives.
        let mut w = create_file("Phone", path, 5).unwrap();
        w.write_all(b"ab").unwrap();
        drop(w);
        assert!(stat("Phone", path).unwrap().is_none());
        for text in ["hello", "bye"] {
            let mut w = create_file("Phone", path, 5).unwrap();
            w.write_all(text.as_bytes()).unwrap();
            w.finish().unwrap();
            let mut s = String::new();
            open("Phone", path).unwrap().read_to_string(&mut s).unwrap();
            assert_eq!(s, text);
        }
        rename("Phone", path, "/DCIM/c.jpg").unwrap();
        let v = list("Phone", "/DCIM").unwrap();
        assert_eq!((v.len(), v[0].name.as_str(), v[0].stat.size, v[0].stat.is_dir), (1, "c.jpg", 3, false));
        remove("Phone", "/DCIM").unwrap();
        assert!(list("Phone", "/").unwrap().is_empty());
        std::fs::remove_dir(&dir).unwrap();
        let mine = format!("sloppydisk-{}-", std::process::id());
        assert!(!std::fs::read_dir("/var/tmp").unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(&mine)));
    }
}
