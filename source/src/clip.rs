//! Ctrl+C / Ctrl+X / Ctrl+V with files, compatible with Explorer: CF_HDROP plus
//! "Preferred DropEffect".

use std::path::PathBuf;

/// Files on the clipboard and whether they were cut (move on paste).
pub struct Files {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

mod imp {
    use super::Files;
    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: isize) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(fmt: u32, mem: *mut c_void) -> *mut c_void;
        fn GetClipboardData(fmt: u32) -> *mut c_void;
        fn IsClipboardFormatAvailable(fmt: u32) -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "shell32")]
    extern "system" {
        fn DragQueryFileW(drop: *mut c_void, i: u32, buf: *mut u16, len: u32) -> u32;
    }

    const CF_HDROP: u32 = 15;
    const GMEM_MOVEABLE: u32 = 2;
    const DROPEFFECT_COPY: u32 = 1;
    const DROPEFFECT_MOVE: u32 = 2;
    const DROPEFFECT_LINK: u32 = 4;

    fn effect_format() -> u32 {
        let name: Vec<u16> = "Preferred DropEffect".encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated UTF-16 string.
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    }

    /// Copies `bytes` into a movable global block (owned by the clipboard once set).
    unsafe fn global(bytes: &[u8]) -> *mut c_void {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if mem.is_null() {
            return mem;
        }
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            GlobalFree(mem);
            return std::ptr::null_mut();
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        GlobalUnlock(mem);
        mem
    }

    pub fn set(paths: &[PathBuf], cut: bool) -> bool {
        // DROPFILES header (20 bytes): offset of the list, point, non-client flag, wide flag.
        let mut data: Vec<u8> = Vec::new();
        for v in [20u32, 0, 0, 0, 1] {
            data.extend(v.to_le_bytes());
        }
        for p in paths {
            for w in Path::new(p).as_os_str().encode_wide().chain([0]) {
                data.extend(w.to_le_bytes());
            }
        }
        data.extend([0, 0]);
        let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };
        // SAFETY: plain Win32 clipboard calls; blocks passed to SetClipboardData belong to the system.
        unsafe {
            if OpenClipboard(0) == 0 {
                return false;
            }
            EmptyClipboard();
            let drop = global(&data);
            let ok = !drop.is_null() && !SetClipboardData(CF_HDROP, drop).is_null();
            let fx = global(&effect.to_le_bytes());
            if !fx.is_null() {
                SetClipboardData(effect_format(), fx);
            }
            CloseClipboard();
            ok
        }
    }

    pub fn get() -> Option<Files> {
        // SAFETY: the handles are only used between Open/CloseClipboard; buffers are sized by the API.
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP) == 0 || OpenClipboard(0) == 0 {
                return None;
            }
            let drop = GetClipboardData(CF_HDROP);
            let mut paths = Vec::new();
            if !drop.is_null() {
                let n = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
                for i in 0..n {
                    let len = DragQueryFileW(drop, i, std::ptr::null_mut(), 0);
                    let mut buf = vec![0u16; len as usize + 1];
                    DragQueryFileW(drop, i, buf.as_mut_ptr(), len + 1);
                    buf.truncate(len as usize);
                    paths.push(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
                }
            }
            let mut cut = false;
            let fx = GetClipboardData(effect_format());
            if !fx.is_null() {
                let p = GlobalLock(fx) as *const u32;
                if !p.is_null() {
                    let v = p.read_unaligned();
                    cut = v & DROPEFFECT_MOVE != 0 && v & DROPEFFECT_COPY == 0;
                    GlobalUnlock(fx);
                }
            }
            CloseClipboard();
            (!paths.is_empty()).then_some(Files { paths, cut })
        }
    }

    /// After pasting a cut: the files are gone from their place, so the clipboard is cleared.
    pub fn clear() {
        // SAFETY: plain clipboard calls.
        unsafe {
            if OpenClipboard(0) != 0 {
                EmptyClipboard();
                CloseClipboard();
            }
        }
    }
}

/// Puts files on the clipboard.
pub fn set(ui: &mut guirust::ui::Ui, paths: &[PathBuf], cut: bool) -> bool {
    {
        let _ = ui;
        imp::set(paths, cut)
    }
}

pub fn get(ui: &mut guirust::ui::Ui) -> Option<Files> {
    {
        let _ = ui;
        imp::get()
    }
}

pub fn clear(ui: &mut guirust::ui::Ui) {
    {
        let _ = ui;
        imp::clear()
    }
}

#[cfg(test)]
mod tests {
    /// Overwrites the real clipboard: run by hand (`--ignored`).
    #[test]
    #[ignore]
    fn roundtrip() {
        let p = vec![std::env::temp_dir(), std::path::PathBuf::from(r"C:\Windows\notepad.exe")];
        assert!(super::imp::set(&p, true));
        let f = super::imp::get().unwrap();
        assert_eq!(f.paths, p);
        assert!(f.cut);
        assert!(super::imp::set(&p[..1], false));
        assert!(!super::imp::get().unwrap().cut);
        super::imp::clear();
    }
}