//! Libraries loaded at run time.

use std::ffi::{c_void, CStr, CString, OsStr};

pub struct Library(*mut c_void);

// SAFETY: a module handle may be used from every thread.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

/// The system's file name for a library: `name.dll`, `libname.so`.
pub fn file_name(name: &str) -> String {
    format!("{}{name}{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX)
}

#[cfg(windows)]
mod sys {
    use super::*;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(lib: *mut c_void, name: *const i8) -> *mut c_void;
        fn FreeLibrary(lib: *mut c_void) -> i32;
        fn SetThreadErrorMode(mode: u32, old: *mut u32) -> i32;
    }
    const SEM_FAILCRITICALERRORS: u32 = 1;

    pub unsafe fn open(name: &OsStr) -> Result<*mut c_void, String> {
        let wide = crate::wide(name);
        let mut old = 0;
        // No message box of the system about a library that does not load.
        SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old);
        let h = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0);
        let e = std::io::Error::last_os_error();
        SetThreadErrorMode(old, std::ptr::null_mut());
        if h.is_null() { Err(format!("{}: {e}", name.to_string_lossy())) } else { Ok(h) }
    }

    pub unsafe fn symbol(h: *mut c_void, name: &CStr) -> *mut c_void {
        GetProcAddress(h, name.as_ptr().cast())
    }

    pub unsafe fn close(h: *mut c_void) {
        FreeLibrary(h);
    }
}

#[cfg(not(windows))]
mod sys {
    use super::*;

    pub unsafe fn open(name: &OsStr) -> Result<*mut c_void, String> {
        let path = crate::c_path(name).map_err(|e| e.to_string())?;
        let h = crate::sys::dlopen(path.as_ptr(), crate::sys::RTLD_LAZY | crate::sys::RTLD_LOCAL);
        if !h.is_null() {
            return Ok(h);
        }
        let e = crate::sys::dlerror();
        Err(if e.is_null() { name.to_string_lossy().into_owned() } else { CStr::from_ptr(e).to_string_lossy().into_owned() })
    }

    pub unsafe fn symbol(h: *mut c_void, name: &CStr) -> *mut c_void {
        crate::sys::dlsym(h, name.as_ptr())
    }

    pub unsafe fn close(h: *mut c_void) {
        crate::sys::dlclose(h);
    }
}

impl Library {
    /// By path, or by name from the system's folders.
    ///
    /// # Safety
    /// The library's start-up code runs.
    pub unsafe fn open(name: impl AsRef<OsStr>) -> Result<Library, String> {
        sys::open(name.as_ref()).map(Library)
    }

    /// A function of the library, as the function pointer type `F`.
    ///
    /// # Safety
    /// `F` must be the function's own type, and must not be called once the library is dropped.
    pub unsafe fn get<F: Copy>(&self, name: &str) -> Result<F, String> {
        const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let p = sys::symbol(self.0, &c_name);
        if p.is_null() {
            return Err(format!("{name} not found"));
        }
        Ok(std::mem::transmute_copy(&p))
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: opened once, closed once.
        unsafe { sys::close(self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_a_system_library() {
        let (lib, name) = if cfg!(windows) { ("kernel32.dll", "GetCurrentProcessId") } else { ("libc.so.6", "getpid") };
        // SAFETY: the function's own type, and the library is always loaded.
        unsafe {
            let l = Library::open(lib).unwrap();
            let pid: unsafe extern "C" fn() -> u32 = l.get(name).unwrap();
            assert_eq!(pid(), std::process::id());
            assert!(l.get::<unsafe extern "C" fn()>("no_such_function").is_err());
            assert!(Library::open("no_such_library").is_err());
        }
    }
}
