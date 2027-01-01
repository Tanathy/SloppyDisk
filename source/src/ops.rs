//! Background file operations. Each job runs on its own thread and reports
//! progress through atomics, so the UI only polls while a job is alive.

use crate::i18n::{tr, trf};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

#[cfg_attr(windows, path = "trash_windows.rs")]
#[cfg_attr(not(windows), path = "trash_linux.rs")]
mod trash;
pub use trash::trash as trash_item;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
    Delete,
    Extract,
    Pack,
    /// Add to / delete from an existing archive.
    Update,
    Test,
    /// Attributes and dates.
    Attributes,
}

#[derive(Default)]
pub struct Progress {
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub cancel: AtomicBool,
    pub current: Mutex<String>,
    /// Copy/move engine state (conflicts, pause, report); unused by other jobs.
    pub engine: crate::copy::Shared,
}

/// Shift+F8 / Shift+Delete: deletes for good. What cannot be deleted stays and is
/// reported, the rest goes on.
pub fn delete(sources: Vec<PathBuf>) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| {
        let total: u64 = sources.iter().map(|s| measure(s).1).sum();
        p.total.store(total.max(1), Ordering::Relaxed);
        let r = each(&sources, p, remove_tree);
        uncomment(&sources);
        r
    }
}

/// The comments of what is gone go too.
fn uncomment(sources: &[PathBuf]) {
    crate::comments::follow(&sources.iter().map(|s| (s.clone(), None)).collect::<Vec<_>>());
}

/// Runs `f(source, source, p)` on every source.
fn each(sources: &[PathBuf], p: &Progress, f: impl Fn(&Path, &Path, &Progress) -> io::Result<bool>) -> io::Result<()> {
    for (i, s) in sources.iter().enumerate() {
        p.engine.root_now.store(i as u64, Ordering::Relaxed);
        f(s, s, p)?;
    }
    Ok(())
}

/// Reports `path`, a part of `root`, as not deleted: held by a program, else the system's reason.
fn left(path: &Path, root: &Path, e: &io::Error, p: &Progress) {
    let known = p.engine.holders.lock().map(|h| h.clone()).unwrap_or_default();
    let held = crate::locks::programs(path, &known);
    let why = if held.is_empty() { e.to_string() } else { trf("in_use_by", &[&held.iter().map(|h| h.name.as_str()).collect::<Vec<_>>().join(", ")]) };
    p.engine.held_by(held);
    p.engine.problem(path, root, why);
}

/// Shift+F5: copies one file or folder under a new name (same folder or any path).
pub fn copy_as(src: PathBuf, dst: PathBuf) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| {
        let (bytes, _) = measure(&src);
        p.total.store(bytes.max(1), Ordering::Relaxed);
        if dst.exists() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, trf("err_exists", &[&dst.to_string_lossy()])));
        }
        copy_tree(&src, &dst, p)
    }
}

/// F8 / Delete: to the recycle bin.
pub fn trash(sources: Vec<PathBuf>) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| {
        p.total.store(sources.len().max(1) as u64, Ordering::Relaxed);
        let r = each(&sources, p, |s, root, p| split(s, root, p, &trash::trash));
        uncomment(&sources);
        r
    }
}

/// Carries out `Outcome::Sync`.
pub fn sync(copies: Vec<(PathBuf, PathBuf)>, trash: Vec<PathBuf>, prune: Vec<PathBuf>, then: Box<dyn FnOnce() + Send>) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| {
        let r = (|| {
            let bytes: u64 = copies.iter().filter_map(|c| fs::metadata(&c.0).ok()).map(|m| m.len()).sum();
            p.total.store((bytes + trash.len() as u64).max(1), Ordering::Relaxed);
            p.engine.files_total.store(copies.len() as u64, Ordering::Relaxed);
            crate::copy::exactly(&copies, p)?;
            each(&trash, p, |s, root, p| split(s, root, p, &trash::trash))?;
            for d in &prune {
                let _ = fs::remove_dir(d);
            }
            Ok(())
        })();
        then();
        r
    }
}

/// Deletes `path` whole with `del`. Windows refuses a folder with anything in use inside:
/// then its items go one by one. Elsewhere it goes whole or not at all. False: something stayed (reported).
fn split(path: &Path, root: &Path, p: &Progress, del: &impl Fn(&Path) -> io::Result<()>) -> io::Result<bool> {
    cancelled(p)?;
    set_current(p, path);
    let mut all = true;
    if let Err(mut e) = del(path) {
        let items: Vec<PathBuf> = match fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() && cfg!(windows) => fs::read_dir(path).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default(),
            _ => Vec::new(),
        };
        p.total.fetch_add(items.len() as u64, Ordering::Relaxed);
        for i in &items {
            all &= split(i, root, p, del)?;
        }
        let mut stays = fs::symlink_metadata(path).is_ok();
        if stays && all && !items.is_empty() {
            match del(path) {
                Ok(()) => stays = false,
                Err(again) => e = again,
            }
        }
        // A folder kept by its content alone is not reported.
        if stays && all {
            left(path, root, &e, p);
            all = false;
        }
    }
    p.done.fetch_add(1, Ordering::Relaxed);
    Ok(all)
}

/// Moving out of / into an archive: removes the file system sources afterwards.
pub fn remove_all(sources: &[PathBuf]) -> io::Result<()> {
    let p = Progress::default();
    each(sources, &p, remove_tree)?;
    let report = p.engine.report.lock().unwrap_or_else(|e| e.into_inner());
    report.first().map_or(Ok(()), |(path, why)| Err(io::Error::other(format!("{}: {why}", path.display()))))
}

/// Between two items: waits while the job is paused, stops it when it is cancelled.
pub fn cancelled(p: &Progress) -> io::Result<()> {
    crate::copy::wait_paused(p);
    if p.cancel.load(Ordering::Relaxed) {
        Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")))
    } else {
        Ok(())
    }
}

pub fn set_current(p: &Progress, path: &Path) {
    if let Ok(mut c) = p.current.lock() {
        c.clear();
        c.push_str(&path.to_string_lossy());
    }
}

/// Returns (bytes, item count) of a tree; unreadable parts are skipped.
/// Files and folders in `p`, itself included.
pub fn count(p: &Path) -> u64 {
    measure(p).1
}

fn measure(p: &Path) -> (u64, u64) {
    let Ok(md) = fs::symlink_metadata(p) else { return (0, 0) };
    if !md.is_dir() {
        return (md.len(), 1);
    }
    let mut acc = (0, 1);
    if let Ok(rd) = fs::read_dir(p) {
        for e in rd.flatten() {
            let (b, c) = measure(&e.path());
            acc.0 += b;
            acc.1 += c;
        }
    }
    acc
}

fn copy_tree(src: &Path, dst: &Path, p: &Progress) -> io::Result<()> {
    cancelled(p)?;
    let md = fs::symlink_metadata(src)?;
    if md.is_dir() {
        fs::create_dir(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()), p)?;
        }
        return Ok(());
    }
    set_current(p, src);
    copy_file(src, dst, md.len(), p)
}

fn copy_file(src: &Path, dst: &Path, len: u64, p: &Progress) -> io::Result<()> {
    // Small files: fs::copy uses the OS fast path (CopyFileEx / copy_file_range),
    // which beats a userspace loop. Large files: chunked loop for progress + cancel.
    const CHUNKED_FROM: u64 = 16 << 20;
    if len < CHUNKED_FROM {
        fs::copy(src, dst)?;
        p.done.fetch_add(len, Ordering::Relaxed);
        return Ok(());
    }
    let res = (|| -> io::Result<()> {
        // Opening a pipe would wait for its other end.
        if !fs::metadata(src)?.is_file() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut r = fs::File::open(src)?;
        let mut w = fs::File::create(dst)?;
        let mut buf = vec![0u8; 4 << 20];
        loop {
            cancelled(p)?;
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            p.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        let md = r.metadata()?;
        if let Ok(t) = md.modified() {
            let _ = w.set_modified(t);
        }
        drop(w);
        crate::copy::set_mode(dst, &md)
    })();
    if res.is_err() {
        let _ = fs::remove_file(dst);
    }
    res
}

/// Deletes a tree for good; false: something stayed (reported). `Err`: cancelled.
fn remove_tree(path: &Path, root: &Path, p: &Progress) -> io::Result<bool> {
    cancelled(p)?;
    let mut all = true;
    let r = match fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() => match fs::read_dir(path) {
            Ok(rd) => {
                for e in rd.flatten() {
                    all &= remove_tree(&e.path(), root, p)?;
                }
                // A folder kept by its content alone is not reported.
                if all { remove_one(path, &md) } else { Ok(()) }
            }
            Err(e) => Err(e),
        },
        Ok(md) => {
            set_current(p, path);
            remove_one(path, &md)
        }
        Err(e) => Err(e),
    };
    match r {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            left(path, root, &e, p);
            all = false;
        }
        _ => {}
    }
    p.done.fetch_add(1, Ordering::Relaxed);
    Ok(all)
}

/// A file, a link or an empty folder; a read-only one too, which Windows refuses.
fn remove_one(path: &Path, md: &fs::Metadata) -> io::Result<()> {
    // `remove_dir` also takes a link to a folder.
    let remove = || if md.is_dir() { fs::remove_dir(path) } else { fs::remove_file(path).or_else(|e| fs::remove_dir(path).map_err(|_| e)) };
    let r = remove();
    if r.is_ok() || !cfg!(windows) || !md.permissions().readonly() {
        return r;
    }
    let mut perm = md.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    fs::set_permissions(path, perm)?;
    remove().inspect_err(|_| {
        let _ = fs::set_permissions(path, md.permissions());
    })
}

#[cfg(test)]
mod tests {
    #[cfg_attr(not(windows), allow(unused_imports))]
    use super::*;
    #[cfg(windows)]
    use crate::locks::tests::{hold, stay};

    #[test]
    fn two_folders_become_the_same() {
        let base = std::env::temp_dir().join(format!("sc_sync_{}", std::process::id()));
        for d in ["a/deep", "b/empty", "b/kept"] {
            fs::create_dir_all(base.join(d)).unwrap();
        }
        for (f, t) in [("a/one", "new"), ("a/deep/two", "2"), ("b/one", "old one"), ("b/kept/x", "x")] {
            fs::write(base.join(f), t).unwrap();
        }
        let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        fs::File::options().write(true).open(base.join("a/one")).unwrap().set_modified(when).unwrap();
        let p = Progress::default();
        let over = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let told = over.clone();
        let pair = |f: &str| (base.join("a").join(f), base.join("b").join(f));
        sync(vec![pair("one"), pair("gone"), pair("deep/two")], Vec::new(), vec![base.join("b/empty"), base.join("b/kept")], Box::new(move || told.store(true, Ordering::Relaxed)))(&p).unwrap();
        assert_eq!(fs::read(base.join("b/one")).unwrap(), b"new");
        assert_eq!(fs::metadata(base.join("b/one")).unwrap().modified().unwrap(), when);
        assert_eq!(fs::read(base.join("b/deep/two")).unwrap(), b"2");
        assert!(!base.join("b/empty").exists() && base.join("b/kept/x").exists());
        assert_eq!(p.engine.report.lock().unwrap().len(), 1, "the one that is gone");
        assert!(over.load(Ordering::Relaxed));
        // Stopped: nothing is touched, and the one who asked still gets to know.
        over.store(false, Ordering::Relaxed);
        p.cancel.store(true, Ordering::Relaxed);
        fs::write(base.join("a/one"), "third").unwrap();
        let told = over.clone();
        assert!(sync(vec![pair("one")], Vec::new(), Vec::new(), Box::new(move || told.store(true, Ordering::Relaxed)))(&p).is_err());
        assert!(over.load(Ordering::Relaxed) && fs::read(base.join("b/one")).unwrap() == b"new");
        fs::remove_dir_all(base).unwrap();
    }

    /// Both ways of deleting leave only what is in use, with the program's name, and
    /// finish once it is free.
    #[cfg(windows)]
    #[test]
    fn what_is_in_use_stays_and_is_reported() {
        let base = std::env::temp_dir().join(format!("sc_inuse_{}", std::process::id()));
        // Refuses a folder with anything in use inside as the recycle bin does.
        let whole = |path: &Path| {
            let busy = path.join("sub/locked").exists() || path.ends_with("cwd") || path.join("cwd").exists() || path.join("p/cwd").exists();
            if path.is_dir() && busy { Err(io::Error::other("0x7C")) } else if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
        };
        for trash in [false, true] {
            let top = base.join("p");
            fs::create_dir_all(top.join("sub")).unwrap();
            fs::create_dir_all(top.join("free/deep")).unwrap();
            fs::create_dir_all(top.join("cwd")).unwrap();
            for f in ["a", "sub/locked", "sub/z", "free/deep/b"] {
                fs::write(top.join(f), b"x").unwrap();
            }
            let mut perm = fs::metadata(top.join("a")).unwrap().permissions();
            perm.set_readonly(true);
            fs::set_permissions(top.join("a"), perm).unwrap();
            let run = |p: &Progress| if trash { p.total.store(1, Ordering::Relaxed); each(std::slice::from_ref(&top), p, |s, r, p| split(s, r, p, &whole)) } else { delete(vec![top.clone()])(p) };
            let mut held = [hold(&top.join("sub/locked")), stay(&top.join("cwd"))];
            let p = Progress::default();
            let r = run(&p);
            for c in &mut held {
                c.kill().unwrap();
                c.wait().unwrap();
            }
            r.unwrap();
            assert!(!top.join("a").exists() && !top.join("free").exists() && !top.join("sub/z").exists());
            assert!(top.join("sub/locked").exists() && top.join("cwd").exists());
            let mut report = p.engine.report.lock().unwrap().clone();
            report.sort();
            assert_eq!(report.iter().map(|r| r.0.clone()).collect::<Vec<_>>(), [top.join("cwd"), top.join("sub").join("locked")]);
            let programs = p.engine.holders.lock().unwrap().clone();
            assert_eq!(programs.len(), 1, "{programs:?}");
            assert!(report.iter().all(|r| r.1.contains(&programs[0].name)), "{report:?}");
            assert_eq!(*p.engine.failed.lock().unwrap(), std::slice::from_ref(&top));
            assert_eq!(p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
            if !trash {
                let p = Progress::default();
                run(&p).unwrap();
                assert!(!top.exists() && p.engine.report.lock().unwrap().is_empty());
            }
            let _ = fs::remove_dir_all(&base);
        }
    }

    /// The real recycle bin with a file in use: run by hand (`--ignored`).
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn trash_keeps_what_is_in_use() {
        let top = std::env::temp_dir().join(format!("sc_trash_inuse_{}", std::process::id()));
        fs::create_dir_all(top.join("sub")).unwrap();
        fs::create_dir_all(top.join("free")).unwrap();
        fs::write(top.join("sub/locked"), b"x").unwrap();
        fs::write(top.join("sub/z"), b"x").unwrap();
        let mut c = hold(&top.join("sub/locked"));
        let p = Progress::default();
        let r = trash(vec![top.clone()])(&p);
        c.kill().unwrap();
        c.wait().unwrap();
        r.unwrap();
        assert!(top.join("sub/locked").exists() && !top.join("sub/z").exists() && !top.join("free").exists());
        assert_eq!(p.engine.report.lock().unwrap().len(), 1);
        trash(vec![top.clone()])(&Progress::default()).unwrap();
        assert!(!top.exists());
    }

    /// Moves a temp file to the real recycle bin / trash: run by hand (`--ignored`).
    #[test]
    #[ignore]
    fn trash_file() {
        let f = std::env::temp_dir().join(format!("sc_trash_test_{}.txt", std::process::id()));
        std::fs::write(&f, "x").unwrap();
        super::trash::trash(&f).unwrap();
        assert!(!f.exists());
    }
}