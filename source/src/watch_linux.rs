//! inotify: holds nothing, the folder can be moved and its disk unmounted.

use super::{pause, End, Stop};
use crate::volume::Kind;
use std::ffi::{c_char, c_int, c_void, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    got: i16,
}

extern "C" {
    fn eventfd(n: u32, flags: c_int) -> c_int;
    fn inotify_init1(flags: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, path: *const c_char, mask: u32) -> c_int;
    fn poll(fds: *mut PollFd, n: std::ffi::c_ulong, ms: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
}

const CLOEXEC: c_int = 0o2000000;
const NONBLOCK: c_int = 0o4000;
const POLLIN: i16 = 1;
/// Written, attributes, moved from and to, created, deleted.
const WHAT: u32 = 0x2 | 0x4 | 0x40 | 0x80 | 0x100 | 0x200;
/// The folder itself deleted or moved; only if it is a folder.
const SELF: u32 = 0x400 | 0x800 | 0x0100_0000;

pub struct Event(OwnedFd);

fn owned(fd: c_int) -> Option<OwnedFd> {
    // SAFETY: a new descriptor of nobody else's.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

impl Event {
    /// Off; stays on once set.
    pub fn new() -> Option<Event> {
        owned(unsafe { eventfd(0, CLOEXEC | NONBLOCK) }).map(Event)
    }
    pub fn set(&self) {
        let one = 1u64;
        unsafe { write(self.0.as_raw_fd(), (&raw const one).cast(), 8) };
    }
}

/// Changes made by other machines are not reported.
pub fn reports(k: Kind) -> bool {
    k != Kind::Network
}

/// Waits for the stop or for `fd`; true: stop.
fn wait(stop: &Stop, fd: Option<&OwnedFd>, ms: c_int) -> bool {
    let mut f = [PollFd { fd: stop.event.0.as_raw_fd(), events: POLLIN, got: 0 }, PollFd { fd: fd.map_or(-1, AsRawFd::as_raw_fd), events: POLLIN, got: 0 }];
    unsafe { poll(f.as_mut_ptr(), 2, ms) };
    stop.is_set()
}

pub fn run(dir: &Path, stop: &Stop, tell: &dyn Fn()) -> End {
    let (Some(fd), Ok(name)) = (owned(unsafe { inotify_init1(CLOEXEC | NONBLOCK) }), CString::new(dir.as_os_str().as_bytes())) else { return End::Unable };
    if unsafe { inotify_add_watch(fd.as_raw_fd(), name.as_ptr(), WHAT | SELF) } < 0 {
        return if dir.is_dir() { End::Unable } else { End::Gone };
    }
    // A folder is not told when one above it moves.
    for up in dir.ancestors().skip(1).filter_map(|d| CString::new(d.as_os_str().as_bytes()).ok()) {
        unsafe { inotify_add_watch(fd.as_raw_fd(), up.as_ptr(), SELF) };
    }
    let mut last = None;
    loop {
        if wait(stop, Some(&fd), -1) || wait(stop, None, pause(&mut last).as_millis() as c_int) {
            return End::Stopped;
        }
        let mut buf = [0u64; 1024];
        while unsafe { read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), size_of_val(&buf)) } > 0 {}
        if !dir.is_dir() {
            return End::Gone;
        }
        tell();
    }
}
