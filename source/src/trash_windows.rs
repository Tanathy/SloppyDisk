//! The recycle bin.

use crate::i18n::trf;
use std::io;
use std::path::Path;

pub fn trash(path: &Path) -> io::Result<()> {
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
