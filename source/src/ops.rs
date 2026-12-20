//! Background file operations. Each job runs on its own thread and reports
//! progress through atomics, so the UI only polls while a job is alive.

use crate::i18n::{tr, trf};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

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

/// Job body for copy/move/delete, to be queued in `jobs::Jobs`.
pub fn transfer(kind: JobKind, sources: Vec<PathBuf>, dest: PathBuf) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| run(kind, &sources, &dest, p)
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
        for s in &sources {
            cancelled(p)?;
            set_current(p, s);
            trash_one(s)?;
            p.done.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn trash_one(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[repr(C)]
    struct ShFileOp {
        hwnd: isize,
        func: u32,
        from: *const u16,
        to: *const u16,
        flags: u16,
        aborted: i32,
        mappings: *mut std::ffi::c_void,
        title: *const u16,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHFileOperationW(op: *mut ShFileOp) -> i32;
    }
    const FO_DELETE: u32 = 3;
    // Undo (= recycle bin), no dialogs of its own: the job window shows progress.
    const FLAGS: u16 = 0x40 | 0x10 | 0x4 | 0x400;
    // The source list is double-NUL terminated.
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op = ShFileOp { hwnd: 0, func: FO_DELETE, from: from.as_ptr(), to: std::ptr::null(), flags: FLAGS, aborted: 0, mappings: std::ptr::null_mut(), title: std::ptr::null() };
    // SAFETY: `op` and the buffer it points to live for the whole call.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.aborted != 0 {
        return Err(io::Error::other(trf("err_trash", &[&path.to_string_lossy(), &format!("0x{r:X}")])));
    }
    Ok(())
}

/// Moving out of / into an archive: removes the file system sources afterwards.
pub fn remove_all(sources: &[PathBuf]) -> io::Result<()> {
    let p = Progress::default();
    sources.iter().try_for_each(|s| remove_tree(s, &p))
}

fn run(kind: JobKind, sources: &[PathBuf], dest: &Path, p: &Progress) -> io::Result<()> {
    // Delete counts items, copy/move count bytes.
    let mut total = 0;
    for s in sources {
        let (bytes, count) = measure(s);
        total += if kind == JobKind::Delete { count } else { bytes };
    }
    p.total.store(total.max(1), Ordering::Relaxed);

    for src in sources {
        if kind == JobKind::Delete {
            remove_tree(src, p)?;
            continue;
        }
        let name = src
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid source"))?;
        let dst = dest.join(name);
        if dst == *src {
            return Err(err(trf("err_same", &[&src.to_string_lossy()])));
        }
        if dst.starts_with(src) {
            return Err(err(trf("err_into_self", &[&src.to_string_lossy()])));
        }
        if fs::symlink_metadata(&dst).is_ok() {
            return Err(err(trf("err_exists", &[&dst.to_string_lossy()])));
        }
        if kind == JobKind::Move {
            set_current(p, src);
            // Same volume: a rename is instant. Different volume: copy + delete.
            if fs::rename(src, &dst).is_ok() {
                p.done.fetch_add(measure(&dst).0, Ordering::Relaxed);
                continue;
            }
            copy_tree(src, &dst, p)?;
            remove_tree(src, &Progress::default())?;
        } else {
            copy_tree(src, &dst, p)?;
        }
    }
    Ok(())
}

fn err(msg: String) -> io::Error {
    io::Error::other(msg)
}

fn cancelled(p: &Progress) -> io::Result<()> {
    if p.cancel.load(Ordering::Relaxed) {
        Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")))
    } else {
        Ok(())
    }
}

fn set_current(p: &Progress, path: &Path) {
    if let Ok(mut c) = p.current.lock() {
        c.clear();
        c.push_str(&path.to_string_lossy());
    }
}

/// Returns (bytes, item count) of a tree; unreadable parts are skipped.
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
        fs::set_permissions(dst, md.permissions())
    })();
    if res.is_err() {
        let _ = fs::remove_file(dst);
    }
    res
}

fn remove_tree(path: &Path, p: &Progress) -> io::Result<()> {
    cancelled(p)?;
    let md = fs::symlink_metadata(path)?;
    if md.is_dir() {
        for e in fs::read_dir(path)? {
            remove_tree(&e?.path(), p)?;
        }
        fs::remove_dir(path)?;
    } else {
        set_current(p, path);
        if let Err(e) = fs::remove_file(path) {
            // Windows: read-only files and directory symlinks need extra handling.
            let mut perm = md.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = fs::set_permissions(path, perm);
            fs::remove_file(path)
                .or_else(|_| fs::remove_dir(path))
                .map_err(|_| e)?;
        }
    }
    p.done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Moves a temp file to the real recycle bin / trash: run by hand (`--ignored`).
    #[test]
    #[ignore]
    fn trash_file() {
        let f = std::env::temp_dir().join(format!("sc_trash_test_{}.txt", std::process::id()));
        std::fs::write(&f, "x").unwrap();
        super::trash_one(&f).unwrap();
        assert!(!f.exists());
    }
}