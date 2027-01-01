//! The folder's own change reports. An open folder would keep the ones above it from
//! being renamed, so an oplock is asked for as well: the system then tells before it
//! refuses, waits for the handle to be closed, and the rename goes through.

use super::{pause, End, Stop};
use crate::volume::Kind;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

type Handle = *mut c_void;

const INVALID: Handle = -1isize as Handle;
const LIST: u32 = 1;
const SHARE_ALL: u32 = 7;
const OPEN_EXISTING: u32 = 3;
/// Backup semantics (a folder), overlapped.
const FLAGS: u32 = 0x4200_0000;
/// Names, attributes, sizes and writes.
const WHAT: u32 = 0x1f;
const FSCTL_REQUEST_OPLOCK: u32 = 0x0009_0240;
const IO_PENDING: u32 = 997;
const INFINITE: u32 = u32::MAX;

#[repr(C)]
struct Overlapped {
    internal: [usize; 2],
    offset: [u32; 2],
    event: Handle,
}

/// REQUEST_OPLOCK_INPUT_BUFFER
#[repr(C)]
struct Ask {
    version: u16,
    len: u16,
    level: u32,
    flags: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateEventW(sa: *const c_void, manual: i32, on: i32, name: *const u16) -> Handle;
    fn SetEvent(h: Handle) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *mut c_void, how: u32, flags: u32, template: Handle) -> Handle;
    fn ReadDirectoryChangesW(h: Handle, buf: *mut c_void, len: u32, sub: i32, what: u32, n: *mut u32, o: *mut Overlapped, done: *const c_void) -> i32;
    fn DeviceIoControl(h: Handle, code: u32, i: *const c_void, il: u32, o: *mut c_void, ol: u32, n: *mut u32, ov: *mut c_void) -> i32;
    fn WaitForMultipleObjects(n: u32, h: *const Handle, all: i32, ms: u32) -> u32;
    fn CancelIoEx(h: Handle, o: *const Overlapped) -> i32;
    fn GetOverlappedResult(h: Handle, o: *const Overlapped, n: *mut u32, wait: i32) -> i32;
    fn GetLastError() -> u32;
}

pub struct Event(Handle);

// SAFETY: an event handle may be used from any thread.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    /// Off; stays on once set.
    pub fn new() -> Option<Event> {
        let h = unsafe { CreateEventW(null(), 1, 0, null()) };
        (!h.is_null()).then_some(Event(h))
    }
    pub fn set(&self) {
        unsafe { SetEvent(self.0) };
    }
    fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForMultipleObjects(1, &self.0, 0, ms) == 0 }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// An open handle keeps a stick from being taken out safely, and a share has no oplock
/// for folders.
pub fn reports(k: Kind) -> bool {
    matches!(k, Kind::Nvme | Kind::Ssd | Kind::Hdd | Kind::Ram)
}

pub fn run(dir: &Path, stop: &Stop, tell: &dyn Fn()) -> End {
    let name: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut last = None;
    loop {
        let (Some(change), Some(lock)) = (Event::new(), Event::new()) else { return End::Unable };
        // SAFETY: the buffers live until both requests are over: `finish` waits for that.
        unsafe {
            let h = CreateFileW(name.as_ptr(), LIST, SHARE_ALL, null_mut(), OPEN_EXISTING, FLAGS, null_mut());
            if h == INVALID {
                return End::Gone;
            }
            let (mut buf, mut out) = ([0u64; 128], [0u32; 8]);
            let mut over = [&change, &lock].map(|e| Overlapped { internal: [0; 2], offset: [0; 2], event: e.0 });
            // Read and handle caching.
            let ask = Ask { version: 1, len: 12, level: 1 | 2, flags: 1 };
            let over = over.as_mut_ptr();
            let listens = ReadDirectoryChangesW(h, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32, 0, WHAT, null_mut(), over, null()) != 0;
            let mut n = 0;
            let locks = listens && DeviceIoControl(h, FSCTL_REQUEST_OPLOCK, (&raw const ask).cast(), 12, out.as_mut_ptr().cast(), 24, &mut n, over.add(1).cast()) == 0 && GetLastError() == IO_PENDING;
            let finish = || {
                CancelIoEx(h, null());
                for (i, on) in [listens, locks].into_iter().enumerate() {
                    let mut n = 0;
                    if on {
                        GetOverlappedResult(h, over.add(i), &mut n, 1);
                    }
                }
                CloseHandle(h);
            };
            if !locks {
                finish();
                return End::Unable;
            }
            // Listening again before it is told: what comes during the reading is not lost.
            if last.is_some() {
                tell();
            }
            WaitForMultipleObjects(3, [stop.event.0, change.0, lock.0].as_ptr(), 0, INFINITE);
            finish();
        }
        if stop.event.wait(pause(&mut last).as_millis() as u32) {
            return End::Stopped;
        }
    }
}
