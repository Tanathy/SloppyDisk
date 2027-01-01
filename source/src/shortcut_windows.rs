//! .lnk files, written by the shell itself (IShellLinkW, IPersistFile).

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const OLE: [u8; 8] = [0xC0, 0, 0, 0, 0, 0, 0, 0x46];
const CLSID_SHELL_LINK: Guid = Guid(0x0002_1401, 0, 0, OLE);
const IID_SHELL_LINK: Guid = Guid(0x0002_14F9, 0, 0, OLE);
const IID_PERSIST_FILE: Guid = Guid(0x0000_010B, 0, 0, OLE);

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, model: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, ctx: u32, iid: *const Guid, out: *mut *mut c_void) -> i32;
}

/// Slots of the COM vtables used (IUnknown, IShellLinkW, IPersistFile).
const QUERY_INTERFACE: usize = 0;
const RELEASE: usize = 2;
const SET_WORKING_DIRECTORY: usize = 9;
const SET_PATH: usize = 20;
const SAVE: usize = 6;

/// A COM object, released when it goes.
struct Com(*mut c_void);

impl Com {
    /// The function in slot `i` of the vtable.
    ///
    /// # Safety
    /// The interface has slot `i` with signature `F`.
    unsafe fn slot<F: Copy>(&self, i: usize) -> F {
        let vtable = *(self.0 as *const *const *const c_void);
        std::mem::transmute_copy(&*vtable.add(i))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: made from a live interface pointer.
        unsafe { self.slot::<unsafe extern "system" fn(*mut c_void) -> u32>(RELEASE)(self.0) };
    }
}

fn ok(hr: i32) -> io::Result<()> {
    if hr < 0 { Err(io::Error::from_raw_os_error(hr)) } else { Ok(()) }
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

/// A shell link and its file interface.
///
/// # Safety
/// COM is initialised on this thread until both are gone.
unsafe fn link() -> io::Result<(Com, Com)> {
    let mut l = std::ptr::null_mut();
    ok(CoCreateInstance(&CLSID_SHELL_LINK, std::ptr::null_mut(), 1, &IID_SHELL_LINK, &mut l))?;
    let l = Com(l);
    let mut f = std::ptr::null_mut();
    ok(l.slot::<unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32>(QUERY_INTERFACE)(l.0, &IID_PERSIST_FILE, &mut f))?;
    Ok((l, Com(f)))
}

/// On a thread of its own, where COM has no other mode yet.
fn with_com<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| {
        s.spawn(|| {
            // SAFETY: undone on the same thread, after everything made in between is gone.
            unsafe { CoInitializeEx(std::ptr::null_mut(), 2) };
            let r = f();
            unsafe { CoUninitialize() };
            r
        })
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

pub fn name(target: &str, n: usize) -> String {
    match n {
        1 => format!("{target}.lnk"),
        _ => format!("{target} ({n}).lnk"),
    }
}

pub fn create(target: &Path, at: &Path) -> io::Result<()> {
    type SetText = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
    with_com(|| {
        // SAFETY: checked interface pointers and NUL-terminated strings that outlive the calls.
        unsafe {
            let (l, f) = link()?;
            ok(l.slot::<SetText>(SET_PATH)(l.0, wide(target).as_ptr()))?;
            if let Some(dir) = target.parent().filter(|_| !target.is_dir()) {
                ok(l.slot::<SetText>(SET_WORKING_DIRECTORY)(l.0, wide(dir).as_ptr()))?;
            }
            ok(f.slot::<unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32>(SAVE)(f.0, wide(at).as_ptr(), 1))
        }
    })
}

#[cfg(test)]
pub fn target(p: &Path) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    const GET_PATH: usize = 3;
    const LOAD: usize = 5;
    with_com(|| {
        // SAFETY: as in `create`; the buffer is as long as said.
        unsafe {
            let (l, f) = link().ok()?;
            ok(f.slot::<unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32>(LOAD)(f.0, wide(p).as_ptr(), 0)).ok()?;
            let mut b = [0u16; 1024];
            ok(l.slot::<unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> i32>(GET_PATH)(l.0, b.as_mut_ptr(), b.len() as i32, std::ptr::null_mut(), 0)).ok()?;
            Some(std::ffi::OsString::from_wide(&b[..b.iter().position(|c| *c == 0)?]).into())
        }
    })
}
