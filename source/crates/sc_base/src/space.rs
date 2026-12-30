//! Size and free space of a volume.

use std::io;
use std::path::Path;

pub struct Space {
    /// What this user may still write.
    pub free: u64,
    pub total: u64,
}

/// Of the volume holding `p`, a file or a folder. May block on a sleeping or lost drive.
#[cfg(windows)]
pub fn of(p: &Path) -> io::Result<Space> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetVolumePathNameW(file: *const u16, root: *mut u16, len: u32) -> i32;
        fn GetDiskFreeSpaceExW(dir: *const u16, free: *mut u64, total: *mut u64, all_free: *mut u64) -> i32;
    }
    let path = crate::wide(p.as_os_str());
    // The root is never longer than the path, but for a relative one.
    let mut root = vec![0u16; path.len().max(260) + 1];
    let mut s = Space { free: 0, total: 0 };
    // SAFETY: both strings end in zero, `root` is as long as said, the out-pointers are valid.
    let ok = unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0 && GetDiskFreeSpaceExW(root.as_ptr(), &mut s.free, &mut s.total, std::ptr::null_mut()) != 0 };
    if ok { Ok(s) } else { Err(io::Error::last_os_error()) }
}

/// Of the volume holding `p`, a file or a folder. May block on a lost network drive.
#[cfg(not(windows))]
#[allow(clippy::unnecessary_cast)] // The field types differ between targets.
pub fn of(p: &Path) -> io::Result<Space> {
    let path = crate::c_path(p.as_os_str())?;
    // SAFETY: a plain structure of numbers, filled by the call.
    let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path ends in zero, the out-pointer is valid.
    if unsafe { libc::statvfs(path.as_ptr(), &mut v) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let block = v.f_frsize as u64;
    Ok(Space { free: block * v.f_bavail as u64, total: block * v.f_blocks as u64 })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_file_and_its_folder_are_on_one_volume() {
        let exe = std::env::current_exe().unwrap();
        let (f, d) = (super::of(&exe).unwrap(), super::of(exe.parent().unwrap()).unwrap());
        assert!(f.total > 0 && f.free <= f.total);
        assert_eq!(f.total, d.total);
        assert!(super::of(&exe.join("no such")).is_err() || cfg!(windows));
    }
}
