//! The Windows dialogs for a folder and a file (IFileOpenDialog), on a thread of their
//! own: the app keeps drawing while it is open.

use std::ffi::c_void;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const CLSID_FILE_OPEN_DIALOG: Guid = Guid(0xDC1C5A9C, 0xE88A, 0x4DDE, [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7]);
const IID_FILE_OPEN_DIALOG: Guid = Guid(0xD57C7288, 0xD4AD, 0x4768, [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60]);
const IID_SHELL_ITEM: Guid = Guid(0x43826D1E, 0xE718, 0x42EE, [0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE]);

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *const c_void, model: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, ctx: u32, iid: *const Guid, out: *mut *mut c_void) -> i32;
    fn CoTaskMemFree(p: *const c_void);
}
#[link(name = "shell32")]
extern "system" {
    fn SHCreateItemFromParsingName(path: *const u16, ctx: *mut c_void, iid: *const Guid, out: *mut *mut c_void) -> i32;
}

/// Slots of the COM vtables used (IUnknown, IFileDialog, IShellItem).
const RELEASE: usize = 2;
const SHOW: usize = 3;
const SET_OPTIONS: usize = 9;
const SET_FOLDER: usize = 12;
const GET_RESULT: usize = 20;
const GET_DISPLAY_NAME: usize = 5;

const FOS_PICKFOLDERS: u32 = 0x20;
const FOS_FORCEFILESYSTEM: u32 = 0x40;
const FOS_FILEMUSTEXIST: u32 = 0x1000;
const SIGDN_FILESYSPATH: u32 = 0x8005_8000;

/// The function in slot `i` of a COM object's vtable.
///
/// # Safety
/// `obj` is a live COM interface pointer whose vtable has slot `i` with signature `F`.
unsafe fn slot<F: Copy>(obj: *mut c_void, i: usize) -> F {
    let vtable = *(obj as *const *const *const c_void);
    std::mem::transmute_copy(&*vtable.add(i))
}

unsafe fn release(obj: *mut c_void) {
    slot::<unsafe extern "system" fn(*mut c_void) -> u32>(obj, RELEASE)(obj);
}

/// The dialog is part of Windows.
pub fn available() -> bool {
    true
}

/// Opens the dialog at `start`; the chosen folder goes into `answer`, then `done` runs.
pub fn folder(start: &Path, answer: Arc<Mutex<Option<PathBuf>>>, done: fn()) {
    open(start, FOS_PICKFOLDERS, answer, done);
}

/// The same for a file; `start` is the folder it opens in.
pub fn file(start: &Path, answer: Arc<Mutex<Option<PathBuf>>>, done: fn()) {
    open(start, FOS_FILEMUSTEXIST, answer, done);
}

fn open(start: &Path, kind: u32, answer: Arc<Mutex<Option<PathBuf>>>, done: fn()) {
    let start: Vec<u16> = start.as_os_str().encode_wide().chain([0]).collect();
    std::thread::spawn(move || {
        // SAFETY: COM is initialised for this thread, every interface pointer is checked
        // before use and released, and the returned string is freed with CoTaskMemFree.
        let dir = unsafe {
            CoInitializeEx(std::ptr::null(), 2);
            let dir = ask(&start, kind);
            CoUninitialize();
            dir
        };
        if let Some(d) = dir {
            *answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(d);
            done();
        }
    });
}

unsafe fn ask(start: &[u16], kind: u32) -> Option<PathBuf> {
    let mut dlg = std::ptr::null_mut();
    if CoCreateInstance(&CLSID_FILE_OPEN_DIALOG, std::ptr::null_mut(), 1, &IID_FILE_OPEN_DIALOG, &mut dlg) < 0 || dlg.is_null() {
        return None;
    }
    slot::<unsafe extern "system" fn(*mut c_void, u32) -> i32>(dlg, SET_OPTIONS)(dlg, kind | FOS_FORCEFILESYSTEM);
    let mut at = std::ptr::null_mut();
    if SHCreateItemFromParsingName(start.as_ptr(), std::ptr::null_mut(), &IID_SHELL_ITEM, &mut at) >= 0 && !at.is_null() {
        slot::<unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32>(dlg, SET_FOLDER)(dlg, at);
        release(at);
    }
    let mut dir = None;
    // Cancel is an error code: nothing chosen.
    if slot::<unsafe extern "system" fn(*mut c_void, isize) -> i32>(dlg, SHOW)(dlg, 0) >= 0 {
        let mut item = std::ptr::null_mut();
        if slot::<unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32>(dlg, GET_RESULT)(dlg, &mut item) >= 0 && !item.is_null() {
            let mut name: *mut u16 = std::ptr::null_mut();
            if slot::<unsafe extern "system" fn(*mut c_void, u32, *mut *mut u16) -> i32>(item, GET_DISPLAY_NAME)(item, SIGDN_FILESYSPATH, &mut name) >= 0 && !name.is_null() {
                let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                dir = Some(PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(name, len))));
                CoTaskMemFree(name.cast());
            }
            release(item);
        }
    }
    release(dlg);
    dir
}
