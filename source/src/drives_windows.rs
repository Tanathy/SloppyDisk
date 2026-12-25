//! Drive letters.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[link(name = "kernel32")]
extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDiskFreeSpaceExW(root: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn SetErrorMode(mode: u32) -> u32;
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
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

/// The drives Windows knows about, by letter, without touching any of them.
pub fn roots() -> Vec<(String, PathBuf)> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i) as char).map(|c| (c.to_string(), format!("{c}:\\").into())).collect()
}

/// The drive a path is on ("c:\x" -> "C:\").
pub fn root_of(p: &Path) -> Option<PathBuf> {
    let mut ch = p.to_str()?.chars();
    let c = ch.next()?.to_ascii_uppercase();
    (c.is_ascii_alphabetic() && ch.next() == Some(':')).then(|| format!("{c}:\\").into())
}

/// The drive can be read. May block for long.
pub fn answers(root: &Path) -> bool {
    // No "insert a disk" system dialog for an empty drive.
    unsafe { SetErrorMode(0x0001 | 0x8000) };
    let root = wide(root);
    let (mut a, mut t, mut f) = (0u64, 0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut a, &mut t, &mut f) != 0 }
}

/// A removable drive without a medium (empty card reader): left off the drive bar.
/// Only local removable drives are asked here; they answer at once.
pub fn no_medium(root: &Path) -> bool {
    const DRIVE_REMOVABLE: u32 = 2;
    unsafe { GetDriveTypeW(wide(root).as_ptr()) == DRIVE_REMOVABLE && !answers(root) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_of_a_path() {
        assert_eq!(root_of(Path::new("q:\\x")), Some("Q:\\".into()));
        assert_eq!(root_of(Path::new("\\\\nas\\x")), None);
    }
}
