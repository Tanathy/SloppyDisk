//! File copies by the system copier.

use super::Progress;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::Ordering;

type Routine = unsafe extern "system" fn(i64, i64, i64, i64, u32, u32, *mut c_void, *mut c_void, *mut c_void) -> u32;

#[link(name = "kernel32")]
extern "system" {
    fn CopyFileExW(existing: *const u16, new: *const u16, progress: Option<Routine>, data: *mut c_void, cancel: *mut i32, flags: u32) -> i32;
    fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
}

#[link(name = "advapi32")]
extern "system" {
    fn GetNamedSecurityInfoW(name: *const u16, kind: u32, info: u32, owner: *mut *mut c_void, group: *mut *mut c_void, dacl: *mut *mut c_void, sacl: *mut *mut c_void, sd: *mut *mut c_void) -> u32;
    fn SetNamedSecurityInfoW(name: *const u16, kind: u32, info: u32, owner: *mut c_void, group: *mut c_void, dacl: *mut c_void, sacl: *mut c_void) -> u32;
}

const PROGRESS_CONTINUE: u32 = 0;
const PROGRESS_CANCEL: u32 = 1;
const COPY_FILE_NO_BUFFERING: u32 = 0x1000;
const ERROR_REQUEST_ABORTED: i32 = 1235;
const SE_FILE_OBJECT: u32 = 1;
const DACL_SECURITY_INFORMATION: u32 = 4;
/// The copy keeps the source's inheritance setting instead of the target's.
const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

/// NUL-terminated; a long path in the form that has no 260 character limit.
pub fn wide(p: &Path) -> Vec<u16> {
    // Folders end at 248.
    const LONG: usize = 248;
    let plain = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().collect() };
    let mut w = plain(p);
    if w.len() >= LONG && !p.as_os_str().to_string_lossy().starts_with(r"\\?\") {
        if let Ok(full) = std::path::absolute(p) {
            let full = plain(&full);
            let unc = full.starts_with(&[b'\\' as u16; 2]);
            let (prefix, rest) = if unc { (r"\\?\UNC\", &full[2..]) } else { (r"\\?\", &full[..]) };
            w = prefix.encode_utf16().chain(rest.iter().copied()).collect();
        }
    }
    w.push(0);
    w
}

struct Ctx<'a> {
    p: &'a Progress,
    last: u64,
    turn: &'a mut Option<crate::cache::Turn>,
}

unsafe extern "system" fn on_progress(_total: i64, _done: i64, _ss: i64, stream_done: i64, stream: u32, _reason: u32, _h1: *mut c_void, _h2: *mut c_void, data: *mut c_void) -> u32 {
    // SAFETY: `data` is the &mut Ctx passed to CopyFileExW, alive for the call.
    let c = unsafe { &mut *(data as *mut Ctx) };
    // Only the main stream (1) counts: the planned size is the file's length,
    // alternate streams come on top of it.
    let n = if stream == 1 {
        let done = stream_done.max(0) as u64;
        let n = done.saturating_sub(c.last);
        c.last = done;
        n
    } else {
        0
    };
    // A copy slowed by its limit lets the others at the drive meanwhile, and so does
    // the second of two streams that were no faster than one.
    let over = c.turn.as_ref().is_some_and(|t| !t.read(n));
    let owed = (over || c.p.engine.limited()) && c.turn.take().is_some();
    super::advance(n, c.p);
    super::wait_with_turn(c.turn, owed, c.p);
    if c.p.cancel.load(Ordering::Relaxed) { PROGRESS_CANCEL } else { PROGRESS_CONTINUE }
}

/// Renames within a volume; an error if `dst` exists.
pub fn rename_new(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(test)]
    if super::tests::FAIL_AFTER_RENAME.get() && src.extension().is_none_or(|e| e != "sc-part") {
        // The test's source is on another volume.
        return Err(io::Error::other("injected"));
    }
    let (a, b) = (wide(src), wide(dst));
    // SAFETY: NUL-terminated paths.
    if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) } != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// `turn`: the job's turn on a shared slow drive, given up while the copy stands.
pub fn copy(src: &Path, dst: &Path, unbuffered: bool, p: &Progress, turn: &mut Option<crate::cache::Turn>) -> io::Result<()> {
    super::wait_with_turn(turn, false, p);
    let (a, b) = (wide(src), wide(dst));
    let mut c = Ctx { p, last: 0, turn };
    // SAFETY: NUL-terminated paths; the callback only touches `c`, which
    // outlives the synchronous call.
    let ok = unsafe { CopyFileExW(a.as_ptr(), b.as_ptr(), Some(on_progress), (&mut c as *mut Ctx).cast(), std::ptr::null_mut(), if unbuffered { COPY_FILE_NO_BUFFERING } else { 0 }) };
    if ok != 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    // The partial progress of a failed copy is taken back by the caller's retry.
    if e.raw_os_error() == Some(ERROR_REQUEST_ABORTED) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, crate::i18n::tr("err_cancelled")));
    }
    Err(e)
}

/// Access rights: the DACL. Owner and audit entries need privileges a normal user lacks.
pub fn copy_rights(src: &Path, dst: &Path) -> io::Result<()> {
    let (a, b) = (wide(src), wide(dst));
    let (mut dacl, mut sd) = (std::ptr::null_mut(), std::ptr::null_mut());
    let none = std::ptr::null_mut();
    // SAFETY: out-pointers are valid; `sd` owns `dacl` and is freed below.
    let r = unsafe { GetNamedSecurityInfoW(a.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, none, none, &mut dacl, none, &mut sd) };
    if r != 0 {
        return Err(io::Error::from_raw_os_error(r as i32));
    }
    // SAFETY: `dacl` points into `sd`, still alive.
    let null = std::ptr::null_mut();
    let w = unsafe { SetNamedSecurityInfoW(b.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, null, null, dacl, null) };
    // SAFETY: allocated by GetNamedSecurityInfoW.
    unsafe { LocalFree(sd) };
    if w != 0 {
        return Err(io::Error::from_raw_os_error(w as i32));
    }
    Ok(())
}

pub const ALREADY_EXISTS: i32 = 183;

/// A new file to write and read back.
pub fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path)
}

/// Opens a file for reading past the system's cache; the buffer must be aligned to 4 KB.
pub fn open_from_disk(path: &Path) -> io::Result<File> {
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path)
}

/// Opens a file to set its times; a read-only file gives that too.
pub fn open_attributes(path: &Path) -> io::Result<File> {
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES).open(path)
}

pub fn open_dir(path: &Path) -> io::Result<File> {
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)
}

/// Waits until the file is on the disk.
pub fn sync(path: &Path) -> io::Result<()> {
    // A read-only file does not open for writing; the target gets the flag at the end.
    clear_readonly(path)?;
    OpenOptions::new().write(true).open(path)?.sync_all()
}

fn clear_readonly(path: &Path) -> io::Result<()> {
    let mut perm = std::fs::metadata(path)?.permissions();
    if perm.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(path, perm)?;
    }
    Ok(())
}

/// Renames over an existing file.
pub fn replace(src: &Path, dst: &Path) -> io::Result<()> {
    // A read-only target cannot be replaced until the flag is off.
    let _ = clear_readonly(dst);
    std::fs::rename(src, dst)
}

/// The attributes of a copy.
pub fn set_mode(dst: &Path, md: &std::fs::Metadata) -> io::Result<()> {
    std::fs::set_permissions(dst, md.permissions())
}

pub fn symlink(target: &Path, link: &Path, dir: bool) -> io::Result<()> {
    if dir { std::os::windows::fs::symlink_dir(target, link) } else { std::os::windows::fs::symlink_file(target, link) }
}
