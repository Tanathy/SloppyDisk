//! Attributes as permission bits.

use crate::i18n::tr;
use std::fs::{File, FileTimes, Metadata};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::SystemTime;

/// Translation key and bit: the owner's, the group's, the others'.
pub const BITS: &[(&str, u32)] = &[("attr_read", 0o400), ("attr_write", 0o200), ("attr_run", 0o100), ("attr_read", 0o40), ("attr_write", 0o20), ("attr_run", 0o10), ("attr_read", 0o4), ("attr_write", 0o2), ("attr_run", 0o1)];

pub fn label(i: usize) -> String {
    format!("{}: {}", tr(["attr_owner", "attr_group", "attr_others"][i / 3]), tr(BITS[i].0))
}

pub fn set(path: &Path, md: &Metadata, on: u32, off: u32) -> io::Result<()> {
    let now = md.permissions().mode();
    let new = (now | on) & !off;
    if new == now { Ok(()) } else { std::fs::set_permissions(path, std::fs::Permissions::from_mode(new)) }
}

pub fn set_time(path: &Path, t: SystemTime) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    if let Ok(f) = File::open(path) {
        return f.set_times(FileTimes::new().set_modified(t));
    }
    // Not readable: by its path, which only needs its owner.
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    extern "C" {
        fn utimensat(dir: i32, path: *const std::ffi::c_char, times: *const Timespec, flags: i32) -> i32;
    }
    const AT_FDCWD: i32 = -100;
    const UTIME_OMIT: i64 = 0x3fff_fffe;
    let c = CString::new(path.as_os_str().as_bytes())?;
    let (sec, nsec) = match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos() as i64),
        Err(e) => (-(e.duration().as_secs() as i64), 0),
    };
    let times = [Timespec { sec: 0, nsec: UTIME_OMIT }, Timespec { sec, nsec }];
    // SAFETY: a NUL-terminated path and two times, as the call asks.
    if unsafe { utimensat(AT_FDCWD, c.as_ptr(), times.as_ptr(), 0) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The name decides here.
pub fn mark_hidden(_path: &Path) {}
