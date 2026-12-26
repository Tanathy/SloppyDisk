//! Jobs on remote file systems (FTP, SFTP, S3... served by an extension through
//! `RemoteFs`): copy/move between local and remote or remote and remote, delete,
//! mkdir, rename, and fetching a file to a temp folder to open it. Files are written
//! under `name.sc-part` and renamed when complete (except where the target only
//! shows a file once it is complete, S3/WebDAV); a `.sc-part` left by an aborted
//! copy is continued where the protocol can resume. Conflicts use the copy engine's
//! questions (`Progress.engine`), so the same dialog asks.

use crate::copy::{Act, Conflict};
use crate::i18n::{tr, trf};
use crate::ops::Progress;
use sc_api::{RStat, RemoteFs, RemoteWriter};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// A local or remote place.
#[derive(Clone)]
enum End {
    Local,
    Remote(Arc<dyn RemoteFs>),
}

fn end(p: &Path) -> End {
    crate::plugin::remote(p).map_or(End::Local, End::Remote)
}

/// True when a path belongs to an extension's remote file system.
pub fn is_remote(p: &Path) -> bool {
    crate::plugin::remote(p).is_some()
}

/// A child of a folder: remote paths join with '/', local ones with the OS separator.
pub fn child(dir: &Path, name: &str, remote: bool) -> PathBuf {
    if remote {
        let d = dir.to_string_lossy();
        PathBuf::from(format!("{}/{name}", d.trim_end_matches(['/', '\\'])))
    } else {
        dir.join(name)
    }
}

fn name_of(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

fn parent_of(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    let t = s.trim_end_matches(['/', '\\']);
    match t.rfind(['/', '\\']) {
        Some(i) => PathBuf::from(&t[..i]),
        None => PathBuf::from(t),
    }
}

fn stat(e: &End, p: &Path) -> io::Result<Option<RStat>> {
    match e {
        End::Remote(r) => r.stat(p),
        End::Local => match fs::metadata(p) {
            Ok(m) => Ok(Some(RStat { is_dir: m.is_dir(), size: m.len(), modified: m.modified().ok() })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        },
    }
}

/// A name from a remote listing that can be one part of a local path. Checked here
/// as well as in the extension: a hostile server must not steer a copy outside its
/// target folder ("..", separators) or into a Windows stream ("a:b").
fn plain_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', ':']) && !n.chars().any(char::is_control)
}

/// (name, path, stat) of a folder's children.
fn children(e: &End, dir: &Path) -> io::Result<Vec<(String, PathBuf, RStat)>> {
    match e {
        End::Remote(r) => Ok(r.list(dir)?.into_iter().map(|v| (v.name, v.path, RStat { is_dir: v.is_dir, size: v.size, modified: v.modified })).collect()),
        End::Local => {
            let mut v = Vec::new();
            for d in fs::read_dir(dir)? {
                let d = d?;
                let m = d.metadata()?;
                v.push((d.file_name().to_string_lossy().into_owned(), d.path(), RStat { is_dir: m.is_dir(), size: m.len(), modified: m.modified().ok() }));
            }
            Ok(v)
        }
    }
}

fn mkdir(e: &End, p: &Path) -> io::Result<()> {
    match e {
        End::Remote(r) => match r.stat(p)? {
            Some(s) if s.is_dir => Ok(()),
            _ => r.mkdir(p),
        },
        End::Local => fs::create_dir_all(p),
    }
}

fn remove(e: &End, p: &Path, is_dir: bool) -> io::Result<()> {
    match e {
        End::Remote(r) => r.remove(p, is_dir),
        End::Local if is_dir => fs::remove_dir(p),
        End::Local => fs::remove_file(p),
    }
}

fn rename(e: &End, from: &Path, to: &Path) -> io::Result<()> {
    match e {
        End::Remote(r) => r.rename(from, to),
        End::Local => fs::rename(from, to),
    }
}

fn open(e: &End, p: &Path, offset: u64) -> io::Result<Box<dyn Read + Send>> {
    match e {
        End::Remote(r) => r.open(p, offset),
        End::Local => {
            let mut f = fs::File::open(p)?;
            if offset > 0 {
                io::Seek::seek(&mut f, io::SeekFrom::Start(offset))?;
            }
            Ok(Box::new(f))
        }
    }
}

struct LocalW(fs::File);

impl Write for LocalW {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl RemoteWriter for LocalW {
    fn finish(self: Box<Self>) -> io::Result<()> {
        self.0.sync_all()
    }
}

fn create(e: &End, p: &Path, offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>> {
    match e {
        End::Remote(r) => r.create(p, offset, size),
        End::Local => {
            let f = if offset > 0 { fs::OpenOptions::new().append(true).open(p)? } else { fs::File::create(p)? };
            Ok(Box::new(LocalW(f)))
        }
    }
}

/// Both ends on the same remote connection (a server-side rename can move).
fn same_remote(a: &Path, b: &Path) -> bool {
    let conn = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        s.split_once(':').map(|(sch, rest)| format!("{sch}:{}", rest.trim_start_matches('/').split('/').next().unwrap_or("")))
    };
    is_remote(a) && is_remote(b) && conn(a) == conn(b)
}

struct Item {
    src: PathBuf,
    dst: PathBuf,
    dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    root: usize,
}

fn cancelled(p: &Progress) -> bool {
    p.cancel.load(Ordering::Relaxed)
}

fn problem(p: &Progress, path: &Path, root: &Path, why: String) {
    let s = &p.engine;
    s.report.lock().unwrap_or_else(|e| e.into_inner()).push((path.to_path_buf(), why));
    let mut f = s.failed.lock().unwrap_or_else(|e| e.into_inner());
    if !f.iter().any(|r| r == root) {
        f.push(root.to_path_buf());
    }
}

fn set_current(p: &Progress, path: &Path) {
    if let Ok(mut c) = p.current.lock() {
        c.clear();
        c.push_str(&path.to_string_lossy());
    }
}

/// Walks a source into items (folders before their contents).
fn plan(se: &End, src: &Path, dst: PathBuf, de_remote: bool, root: usize, p: &Progress, out: &mut Vec<Item>) {
    if cancelled(p) {
        return;
    }
    set_current(p, src);
    let st = match stat(se, src) {
        Ok(Some(s)) => s,
        Ok(None) => return problem(p, src, src, tr("err_not_found").into()),
        Err(e) => return problem(p, src, src, e.to_string()),
    };
    if !st.is_dir {
        p.total.fetch_add(st.size, Ordering::Relaxed);
        p.engine.files_total.fetch_add(1, Ordering::Relaxed);
        out.push(Item { src: src.to_path_buf(), dst, dir: false, size: st.size, modified: st.modified, root });
        return;
    }
    out.push(Item { src: src.to_path_buf(), dst: dst.clone(), dir: true, size: 0, modified: st.modified, root });
    match children(se, src) {
        Ok(kids) => {
            for (name, path, _) in kids {
                if !de_remote && !plain_name(&name) {
                    problem(p, &path, src, trf("err_bad_name", &[&name]));
                    continue;
                }
                plan(se, &path, child(&dst, &name, de_remote), de_remote, root, p, out);
            }
        }
        Err(e) => problem(p, src, src, e.to_string()),
    }
}

/// Waits for the user's answer to a conflict (the job window asks).
fn ask(p: &Progress, id: u64, it: &Item, old: RStat) -> Option<Act> {
    let s = &p.engine;
    if let Some(a) = *s.policy.lock().unwrap_or_else(|e| e.into_inner()) {
        return Some(a);
    }
    s.conflicts.lock().unwrap_or_else(|e| e.into_inner()).push(Conflict { id, src: it.src.clone(), dst: it.dst.clone(), new: (it.size, it.modified), old: (old.size, old.modified) });
    crate::plugin::request_repaint();
    loop {
        if cancelled(p) {
            s.conflicts.lock().unwrap_or_else(|e| e.into_inner()).retain(|c| c.id != id);
            return None;
        }
        let a = {
            let mut ans = s.answers.lock().unwrap_or_else(|e| e.into_inner());
            ans.iter().position(|a| a.0 == id).map(|i| ans.remove(i).1)
        };
        if let Some(a) = a.or(*s.policy.lock().unwrap_or_else(|e| e.into_inner())) {
            s.conflicts.lock().unwrap_or_else(|e| e.into_inner()).retain(|c| c.id != id);
            return Some(a);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// "name (2).ext" next to `dst` that does not exist yet.
fn free_name(de: &End, dst: &Path, remote: bool) -> PathBuf {
    let name = name_of(dst);
    let dir = parent_of(dst);
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    for i in 2.. {
        let c = child(&dir, &format!("{stem} ({i}){ext}"), remote);
        if !matches!(stat(de, &c), Ok(Some(_))) {
            return c;
        }
    }
    unreachable!()
}

const BUF: usize = 256 * 1024;

/// Copies one file; a `.sc-part` from an earlier try is continued when possible.
fn copy_one(se: &End, de: &End, it: &Item, dst: &Path, de_remote: bool, p: &Progress) -> io::Result<()> {
    let s = &p.engine;
    let caps = match de {
        End::Remote(r) => r.caps(),
        End::Local => sc_api::RCaps { resume: true, atomic: false },
    };
    let tmp = if caps.atomic { dst.to_path_buf() } else { child(&parent_of(dst), &format!("{}.sc-part", name_of(dst)), de_remote) };
    let mut offset = 0;
    if !caps.atomic && caps.resume {
        if let Ok(Some(t)) = stat(de, &tmp) {
            if !t.is_dir && t.size < it.size {
                offset = t.size;
            }
        }
    }
    s.file_total.store(it.size, Ordering::Relaxed);
    s.file_done.store(offset, Ordering::Relaxed);
    let mut r = open(se, &it.src, offset)?;
    let mut w = create(de, &tmp, offset, it.size)?;
    p.done.fetch_add(offset, Ordering::Relaxed);
    let mut buf = vec![0u8; BUF];
    loop {
        while s.paused.load(Ordering::Relaxed) && !cancelled(p) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if cancelled(p) {
            // The partial file stays as .sc-part: the same copy later continues it.
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")));
        }
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n])?;
        p.done.fetch_add(n as u64, Ordering::Relaxed);
        s.file_done.fetch_add(n as u64, Ordering::Relaxed);
    }
    drop(r);
    w.finish()?;
    if tmp != dst {
        // Some servers refuse renaming onto an existing file.
        if matches!(stat(de, dst), Ok(Some(_))) {
            remove(de, dst, false)?;
        }
        rename(de, &tmp, dst)?;
    }
    if let (End::Local, Some(t)) = (de, it.modified) {
        if let Ok(f) = fs::OpenOptions::new().write(true).open(dst) {
            let _ = f.set_modified(t);
        }
    }
    Ok(())
}

/// Job body: copy (or move) `sources` into the folder `dest`; `rename` renames a single source.
pub fn transfer(sources: Vec<PathBuf>, dest: PathBuf, mv: bool, rename_to: Option<String>) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| {
        let de = end(&dest);
        let de_remote = matches!(de, End::Remote(_));
        let s = &p.engine;
        s.planning.store(true, Ordering::Relaxed);
        let mut items = Vec::new();
        for (i, src) in sources.iter().enumerate() {
            let name = match (&rename_to, sources.len()) {
                (Some(n), 1) => n.clone(),
                _ => name_of(src),
            };
            if !de_remote && (!plain_name(&name) || crate::copy::bad_name(&child(&dest, &name, false)).is_some()) {
                problem(p, src, src, trf("err_bad_name", &[&name]));
                continue;
            }
            let dst = child(&dest, &name, de_remote);
            // Move on one server: rename there, nothing goes over the wire.
            if mv && same_remote(src, &dest) && !matches!(stat(&de, &dst), Ok(Some(_))) {
                if let End::Remote(r) = &de {
                    if r.rename(src, &dst).is_ok() {
                        continue;
                    }
                }
            }
            plan(&end(src), src, dst, de_remote, i, p, &mut items);
        }
        s.planning.store(false, Ordering::Relaxed);
        p.total.fetch_max(1, Ordering::Relaxed);
        let mut dead: Vec<PathBuf> = Vec::new();
        let mut ok_dirs: Vec<usize> = Vec::new();
        for (id, it) in items.iter().enumerate() {
            if cancelled(p) {
                break;
            }
            let root = &sources[it.root];
            if dead.iter().any(|d| it.dst.starts_with(d)) {
                continue;
            }
            let se = end(&it.src);
            set_current(p, &it.src);
            if it.dir {
                if let Err(e) = mkdir(&de, &it.dst) {
                    problem(p, &it.src, root, e.to_string());
                    dead.push(it.dst.clone());
                } else {
                    ok_dirs.push(id);
                }
                continue;
            }
            if !de_remote {
                if let Some(why) = crate::copy::bad_name(&it.dst) {
                    problem(p, &it.src, root, why);
                    continue;
                }
            }
            let mut dst = it.dst.clone();
            match stat(&de, &dst) {
                Ok(Some(old)) => {
                    let act = ask(p, id as u64, it, old);
                    let newer = matches!((it.modified, old.modified), (Some(a), Some(b)) if a > b + Duration::from_secs(2));
                    match act {
                        None => break,
                        Some(Act::Overwrite) => {}
                        Some(Act::OverwriteOlder) if newer => {}
                        Some(Act::Rename) => dst = free_name(&de, &dst, de_remote),
                        Some(Act::Skip | Act::OverwriteOlder) => {
                            problem(p, &it.src, root, tr("skipped").into());
                            p.done.fetch_add(it.size, Ordering::Relaxed);
                            s.files_done.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    problem(p, &it.src, root, e.to_string());
                    continue;
                }
            }
            let before = p.done.load(Ordering::Relaxed);
            let mut r = copy_one(&se, &de, it, &dst, de_remote, p);
            if r.is_err() && !cancelled(p) {
                // One more try (a dropped connection gets a fresh one).
                let now = p.done.load(Ordering::Relaxed);
                p.done.fetch_sub(now.saturating_sub(before), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(400));
                r = copy_one(&se, &de, it, &dst, de_remote, p);
            }
            match r {
                Ok(()) => {
                    s.files_done.fetch_add(1, Ordering::Relaxed);
                    if mv {
                        if let Err(e) = remove(&se, &it.src, false) {
                            problem(p, &it.src, root, e.to_string());
                        }
                    }
                }
                Err(_) if cancelled(p) => break,
                Err(e) => {
                    problem(p, &it.src, root, e.to_string());
                    s.files_done.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        // Moved folders go when everything in them went.
        if mv && !cancelled(p) {
            let failed = s.failed.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for &id in ok_dirs.iter().rev() {
                let it = &items[id];
                if !failed.contains(&sources[it.root]) {
                    let _ = remove(&end(&it.src), &it.src, true);
                }
            }
        }
        if cancelled(p) && s.report.lock().map(|r| r.is_empty()).unwrap_or(true) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")));
        }
        Ok(())
    }
}

/// Removes a file or a whole folder tree.
fn remove_tree(e: &End, path: &Path, p: &Progress) -> io::Result<()> {
    if cancelled(p) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")));
    }
    set_current(p, path);
    let st = stat(e, path)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, trf("err_open", &[&path.to_string_lossy()])))?;
    if st.is_dir {
        for (_, c, _) in children(e, path)? {
            remove_tree(e, &c, p)?;
        }
    }
    remove(e, path, st.is_dir)?;
    p.done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

pub fn delete(sources: Vec<PathBuf>) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| {
        p.total.store(sources.len().max(1) as u64, Ordering::Relaxed);
        for s in &sources {
            remove_tree(&end(s), s, p)?;
        }
        Ok(())
    }
}

pub fn make_dir(path: PathBuf) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |_| mkdir(&end(&path), &path)
}

pub fn rename_job(from: PathBuf, to: PathBuf) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |_| {
        let e = end(&from);
        if matches!(stat(&e, &to), Ok(Some(_))) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, trf("err_exists", &[&name_of(&to)])));
        }
        rename(&e, &from, &to)
    }
}

/// Where `fetch` puts a remote file to open it.
pub fn temp_path(src: &Path) -> PathBuf {
    let s = src.to_string_lossy().replace(['\\', ':'], "/");
    let mut dir = crate::util::temp_root().join("remote");
    // Only plain parts: the temp copy stays inside its folder.
    for part in s.split('/').filter(|x| plain_name(x)) {
        dir.push(part);
    }
    dir
}

/// F4 on a remote file: the fetched copy is uploaded again each time it is saved
/// (checked every 2 s on a thread of its own; ends after a day, or when the copy is gone).
/// What goes wrong is put into `msg`.
pub fn watch_upload(src: PathBuf, msg: Arc<Mutex<Option<String>>>) {
    let tmp = temp_path(&src);
    std::thread::spawn(move || {
        let stamp = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
        let start = std::time::Instant::now();
        // The fetch replaces any older copy: wait for the new one to settle.
        std::thread::sleep(Duration::from_secs(2));
        let mut seen = loop {
            if let Some(t) = stamp(&tmp) {
                break t;
            }
            if start.elapsed() > Duration::from_secs(600) {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        };
        while start.elapsed() < Duration::from_secs(24 * 3600) {
            std::thread::sleep(Duration::from_secs(2));
            let Some(now) = stamp(&tmp) else { return };
            if now == seen {
                continue;
            }
            seen = now;
            let Some(r) = crate::plugin::remote(&src) else { return };
            let res = (|| -> io::Result<()> {
                let data = fs::read(&tmp)?;
                let mut w = r.create(&src, 0, data.len() as u64)?;
                w.write_all(&data)?;
                w.finish()
            })();
            if let Err(e) = res {
                *msg.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{}: {e}", src.display()));
            }
            crate::plugin::notify();
        }
    });
}

/// Job body: downloads a remote file to `temp_path` (the job opens it when done).
pub fn fetch(src: PathBuf) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| {
        let dst = temp_path(&src);
        let dir = parent_of(&dst);
        fs::create_dir_all(&dir)?;
        let se = end(&src);
        let st = stat(&se, &src)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, src.to_string_lossy()))?;
        p.total.store(st.size.max(1), Ordering::Relaxed);
        let it = Item { src: src.clone(), dst: dst.clone(), dir: false, size: st.size, modified: st.modified, root: 0 };
        copy_one(&se, &End::Local, &it, &dst, false, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_children() {
        assert_eq!(name_of(Path::new("remote:srv/a/b.txt")), "b.txt");
        assert_eq!(parent_of(Path::new("remote:srv/a/b.txt")), PathBuf::from("remote:srv/a"));
        assert_eq!(child(Path::new("remote:srv/a/"), "x", true), PathBuf::from("remote:srv/a/x"));
        for bad in ["", ".", "..", "a/b", r"a\b", "a:b", "x\r\ny"] {
            assert!(!plain_name(bad), "{bad:?}");
        }
        assert!(temp_path(Path::new("remote:srv/../../x/./y")).starts_with(crate::util::temp_root().join("remote")));
    }
}
