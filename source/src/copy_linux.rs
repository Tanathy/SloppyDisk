//! File copies: blocks are cloned where the file system can (btrfs, XFS), copied inside
//! the kernel elsewhere, and through memory as the last resort.

use super::Progress;
use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::Ordering;

/// One step of a copy: progress, pause, Abort and the speed limit come between two.
const STEP: usize = 4 << 20;

fn c_path(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other)
}

/// Renames within a volume; an error if `dst` exists.
pub fn rename_new(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(test)]
    if super::tests::FAIL_AFTER_RENAME.get() && src.extension().is_none_or(|e| e != "sc-part") {
        // The test's source is on another volume.
        return Err(io::Error::other("injected"));
    }
    let (a, b) = (c_path(src)?, c_path(dst)?);
    // SAFETY: NUL-terminated paths. By number: the call is newer than the oldest C library supported.
    if unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    // File systems without the flag (NFS, some FUSE ones).
    if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) {
        return Err(e);
    }
    if dst.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(src, dst)
}

/// `turn`: the job's turn on a shared slow drive, given up while the copy stands.
pub fn copy(src: &Path, dst: &Path, unbuffered: bool, p: &Progress, turn: &mut Option<crate::cache::Turn>) -> io::Result<()> {
    super::wait_with_turn(turn, false, p);
    // Opening a pipe would wait for its other end.
    if !std::fs::metadata(src)?.is_file() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut from = File::open(src)?;
    let mut to = create(dst)?;
    let md = from.metadata()?;
    // SAFETY: two open files.
    if unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE as _, from.as_raw_fd()) } == 0 {
        super::advance(md.len(), p);
    } else {
        stream(&mut from, &mut to, unbuffered, p, turn)?;
    }
    copy_attributes(src, dst);
    set_mode(dst, &md)
}

fn stream(from: &mut File, to: &mut File, unbuffered: bool, p: &Progress, turn: &mut Option<crate::cache::Turn>) -> io::Result<()> {
    let (mut in_kernel, mut buf, mut at) = (true, Vec::new(), 0i64);
    loop {
        let n = if in_kernel {
            // SAFETY: two open files, their own positions.
            let n = unsafe { libc::syscall(libc::SYS_copy_file_range, from.as_raw_fd(), std::ptr::null_mut::<i64>(), to.as_raw_fd(), std::ptr::null_mut::<i64>(), STEP, 0u32) };
            // Refused between these file systems, or a file of /proc that has no length.
            if n < 0 || n == 0 && at == 0 {
                in_kernel = false;
                continue;
            }
            n as usize
        } else {
            buf.resize(STEP, 0);
            let n = from.read(&mut buf)?;
            to.write_all(&buf[..n])?;
            n
        };
        if n == 0 {
            return Ok(());
        }
        if unbuffered {
            // Written out and dropped from the page cache, which all drives share.
            const OUT: libc::c_uint = libc::SYNC_FILE_RANGE_WAIT_BEFORE | libc::SYNC_FILE_RANGE_WRITE | libc::SYNC_FILE_RANGE_WAIT_AFTER;
            // SAFETY: advice about ranges of open files.
            unsafe {
                libc::sync_file_range(to.as_raw_fd(), at, n as i64, OUT);
                libc::posix_fadvise(to.as_raw_fd(), at, n as i64, libc::POSIX_FADV_DONTNEED);
                libc::posix_fadvise(from.as_raw_fd(), at, n as i64, libc::POSIX_FADV_DONTNEED);
            }
        }
        at += n as i64;
        // A copy slowed by its limit lets the others at the drive meanwhile, and so does
        // the second of two streams that were no faster than one.
        let over = turn.as_ref().is_some_and(|t| !t.read(n as u64));
        let owed = (over || p.engine.limited()) && turn.take().is_some();
        super::advance(n as u64, p);
        super::wait_with_turn(turn, owed, p);
        if p.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, crate::i18n::tr("err_cancelled")));
        }
    }
}

/// Names of the extended attributes of a file; empty where there are none.
pub fn attributes(path: &Path) -> Vec<CString> {
    let Ok(c) = c_path(path) else { return Vec::new() };
    // SAFETY: a NUL-terminated path; the first call asks for the length only.
    let n = unsafe { libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0) };
    let mut buf = vec![0u8; n.max(0) as usize];
    // SAFETY: a buffer of the length passed.
    let n = unsafe { libc::listxattr(c.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    buf.truncate(n.max(0) as usize);
    buf.split(|b| *b == 0).filter(|s| !s.is_empty()).filter_map(|s| CString::new(s).ok()).collect()
}

fn copy_attribute(src: &Path, dst: &Path, name: &CString) -> io::Result<()> {
    let (a, b) = (c_path(src)?, c_path(dst)?);
    // SAFETY: NUL-terminated names, buffers of the lengths passed.
    unsafe {
        let n = libc::getxattr(a.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0);
        let mut v = vec![0u8; n.max(0) as usize];
        let n = libc::getxattr(a.as_ptr(), name.as_ptr(), v.as_mut_ptr().cast(), v.len());
        if n < 0 || libc::setxattr(b.as_ptr(), name.as_ptr(), v.as_ptr().cast(), n as usize, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The user's own attributes. A target without them (FAT) loses them, as with `cp`.
fn copy_attributes(src: &Path, dst: &Path) {
    for n in attributes(src).iter().filter(|n| n.to_bytes().starts_with(b"user.")) {
        let _ = copy_attribute(src, dst, n);
    }
}

/// Access rights: the mode, the POSIX access lists, and for root the owner.
pub fn copy_rights(src: &Path, dst: &Path) -> io::Result<()> {
    let md = std::fs::metadata(src)?;
    let _ = std::os::unix::fs::chown(dst, Some(md.uid()), Some(md.gid()));
    let own = std::fs::metadata(dst)?;
    // A program running as its owner must not become one that runs as somebody else.
    let mask = if (own.uid(), own.gid()) == (md.uid(), md.gid()) { 0o7777 } else { 0o777 };
    std::fs::set_permissions(dst, Permissions::from_mode(md.mode() & mask))?;
    for n in attributes(src).iter().filter(|n| n.to_bytes().starts_with(b"system.posix_acl_")) {
        copy_attribute(src, dst, n)?;
    }
    Ok(())
}

pub const ALREADY_EXISTS: i32 = libc::EEXIST;

/// A new file to write and read back; nobody else's until it gets its own rights.
pub fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(true).mode(0o600).open(path)
}

/// Opens a file for reading, with nothing of it left in the page cache.
pub fn open_from_disk(path: &Path) -> io::Result<File> {
    let f = File::open(path)?;
    // Only pages that are written out can be dropped.
    f.sync_data()?;
    // SAFETY: advice about an open file.
    unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    Ok(f)
}

/// Opens a file to set its times.
pub fn open_attributes(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub fn open_dir(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Waits until the file is on the disk.
pub fn sync(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Renames over an existing file.
pub fn replace(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::rename(src, dst)
}

/// The mode of a copy. File systems without one (FAT) refuse it.
pub fn set_mode(dst: &Path, md: &Metadata) -> io::Result<()> {
    match std::fs::set_permissions(dst, Permissions::from_mode(md.mode() & 0o777)) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP)) => Ok(()),
        r => r,
    }
}

pub fn symlink(target: &Path, link: &Path, _dir: bool) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
