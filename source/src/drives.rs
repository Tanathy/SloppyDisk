//! Drive health without blocking the UI: the drive list comes from a bitmask (no IO),
//! each drive is probed on a thread of its own. A probe still running after
//! `SLOW_AFTER` marks the drive slow, a failed one dead; navigation never waits for it.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SLOW_AFTER: Duration = Duration::from_secs(15);
/// A finished probe is trusted this long; a new one runs when the drive bar asks after it.
const FRESH: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Ok,
    Slow,
    Dead,
}

struct Probe {
    started: Instant,
    /// None while running; Some(ok) when finished.
    result: Option<bool>,
    finished: Instant,
}

static PROBES: Mutex<BTreeMap<char, Probe>> = Mutex::new(BTreeMap::new());

#[link(name = "kernel32")]
extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDiskFreeSpaceExW(root: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn SetErrorMode(mode: u32) -> u32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[repr(C)]
struct NotifyFilter {
    size: u32,
    flags: u32,
    kind: i32,
    reserved: u32,
    class: [u8; 16],
    /// The rest of the union (an instance id of 200 UTF-16 units).
    rest: [u8; 384],
}

type NotifyCallback = unsafe extern "system" fn(*mut std::ffi::c_void, *const std::ffi::c_void, i32, *const std::ffi::c_void, u32) -> u32;

#[link(name = "cfgmgr32")]
extern "system" {
    fn CM_Register_Notification(filter: *const NotifyFilter, ctx: *const std::ffi::c_void, cb: NotifyCallback, handle: *mut *mut std::ffi::c_void) -> u32;
}

/// Calls `changed` when a volume comes or goes (USB stick, card, mounted image), so
/// the drive bar follows without polling.
pub fn watch(changed: fn()) {
    static CB: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();
    if CB.set(changed).is_err() {
        return;
    }
    unsafe extern "system" fn cb(_: *mut std::ffi::c_void, _: *const std::ffi::c_void, _: i32, _: *const std::ffi::c_void, _: u32) -> u32 {
        // The letter is assigned a moment after the volume arrives: wait for the mask to change.
        let before = unsafe { GetLogicalDrives() };
        std::thread::spawn(move || {
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(150));
                if unsafe { GetLogicalDrives() } != before {
                    break;
                }
            }
            if let Some(f) = CB.get() {
                f();
            }
        });
        0
    }
    // GUID_DEVINTERFACE_VOLUME {53F5630D-B6BF-11D0-94F2-00A0C91EFB8B}, in memory order.
    let class = [0x0d, 0x63, 0xf5, 0x53, 0xbf, 0xb6, 0xd0, 0x11, 0x94, 0xf2, 0x00, 0xa0, 0xc9, 0x1e, 0xfb, 0x8b];
    let filter = NotifyFilter { size: std::mem::size_of::<NotifyFilter>() as u32, flags: 0, kind: 0, reserved: 0, class, rest: [0; 384] };
    let mut h = std::ptr::null_mut();
    // SAFETY: the filter is read during the call; the registration lives as long as the process.
    unsafe { CM_Register_Notification(&filter, std::ptr::null(), cb, &mut h) };
}

/// Drive letters Windows knows about, without touching any drive.
pub fn letters() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i) as char).collect()
}

/// A removable drive without a medium (empty card reader): left off the drive bar.
/// Only local removable drives are asked here; they answer at once.
pub fn no_medium(c: char) -> bool {
    const DRIVE_REMOVABLE: u32 = 2;
    let root = wide(&format!("{c}:\\"));
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_REMOVABLE {
        return false;
    }
    unsafe { SetErrorMode(0x0001 | 0x8000) };
    let (mut a, mut t, mut f) = (0u64, 0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut a, &mut t, &mut f) == 0 }
}

/// The drive's state; starts a probe when none is fresh. `wake` runs when the state
/// may have changed (the probe finished, or it just became slow).
pub fn state_or_probe(c: char, wake: impl Fn() + Send + Clone + 'static) -> State {
    let mut g = PROBES.lock().unwrap_or_else(|e| e.into_inner());
    let stale = g.get(&c).is_none_or(|p| p.result.is_some() && p.finished.elapsed() > FRESH);
    if stale {
        g.insert(c, Probe { started: Instant::now(), result: None, finished: Instant::now() });
        let w = wake.clone();
        std::thread::spawn(move || {
            // No "insert a disk" system dialog for an empty drive.
            unsafe { SetErrorMode(0x0001 | 0x8000) };
            let root = wide(&format!("{c}:\\"));
            let (mut a, mut t, mut f) = (0u64, 0u64, 0u64);
            let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut a, &mut t, &mut f) } != 0;
            report(c, ok);
            w();
        });
        // Wakes the idle UI once the probe would count as slow.
        std::thread::spawn(move || {
            std::thread::sleep(SLOW_AFTER + Duration::from_millis(50));
            if state(c) == State::Slow {
                wake();
            }
        });
    }
    state_of(g.get(&c))
}

fn state_of(p: Option<&Probe>) -> State {
    match p {
        Some(Probe { result: Some(false), .. }) => State::Dead,
        Some(Probe { result: None, started, .. }) if started.elapsed() >= SLOW_AFTER => State::Slow,
        _ => State::Ok,
    }
}

/// The last known state, without probing.
pub fn state(c: char) -> State {
    state_of(PROBES.lock().unwrap_or_else(|e| e.into_inner()).get(&c))
}

/// A result seen elsewhere (a folder of the drive was read, or failed to be).
pub fn report(c: char, ok: bool) {
    let mut g = PROBES.lock().unwrap_or_else(|e| e.into_inner());
    let p = g.entry(c).or_insert(Probe { started: Instant::now(), result: None, finished: Instant::now() });
    p.result = Some(ok);
    p.finished = Instant::now();
}

/// Drive letter of a path ("C:\..." -> 'C').
pub fn letter(p: &Path) -> Option<char> {
    let s = p.to_str()?;
    let mut ch = s.chars();
    let c = ch.next()?.to_ascii_uppercase();
    (c.is_ascii_alphabetic() && ch.next() == Some(':')).then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states() {
        assert_eq!(letter(Path::new("q:\\x")), Some('Q'));
        assert_eq!(letter(Path::new("net:")), None);
        report('Y', false);
        assert_eq!(state('Y'), State::Dead);
        report('Y', true);
        assert_eq!(state('Y'), State::Ok);
        PROBES.lock().unwrap().insert('X', Probe { started: Instant::now() - SLOW_AFTER, result: None, finished: Instant::now() });
        assert_eq!(state('X'), State::Slow);
    }
}
