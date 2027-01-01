//! Attributes by their Windows bits.

use crate::i18n::tr;
use std::fs::{FileTimes, Metadata, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::SystemTime;

const HIDDEN: u32 = 0x2;
/// Translation key and bit.
pub const BITS: &[(&str, u32)] = &[("attr_archive", 0x20), ("find_readonly", 0x1), ("find_hidden", HIDDEN), ("find_system", 0x4)];

#[link(name = "kernel32")]
extern "system" {
    fn SetFileAttributesW(path: *const u16, attrs: u32) -> i32;
}

pub fn label(i: usize) -> String {
    tr(BITS[i].0).into()
}

pub fn set(path: &Path, md: &Metadata, on: u32, off: u32) -> io::Result<()> {
    const NORMAL: u32 = 0x80;
    // What can be set this way; the others tell how the file is stored.
    const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000;
    let now = md.file_attributes() & SETTABLE;
    let new = (now | on) & !off;
    if new == now {
        return Ok(());
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated path.
    if unsafe { SetFileAttributesW(wide.as_ptr(), if new == 0 { NORMAL } else { new }) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Read-only files and folders too: only the right to their attributes is asked for.
pub fn set_time(path: &Path, t: SystemTime) -> io::Result<()> {
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)?.set_times(FileTimes::new().set_modified(t))
}

pub fn mark_hidden(path: &Path) {
    // Only how it is listed hangs on it.
    let _ = std::fs::symlink_metadata(path).and_then(|md| set(path, &md, HIDDEN, 0));
}
