//! What the cache asks of Windows.

use super::FileId;
use std::fs;
use std::io;
use std::path::Path;

pub fn free_memory() -> u64 {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        load: u32,
        total_phys: u64,
        avail_phys: u64,
        rest: [u64; 5],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(s: *mut MemoryStatusEx) -> i32;
    }
    let mut s = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, avail_phys: 0, rest: [0; 5] };
    // SAFETY: `s` has the documented layout and its length is set.
    if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 { 0 } else { s.avail_phys }
}

/// The file's id and the time of its last change of any kind (NTFS ChangeTime: also
/// set by renames and by writes that put the date back). None: the volume has none.
pub fn mark(f: &fs::File) -> Option<(FileId, i64)> {
    #[repr(C)]
    #[derive(Default)]
    struct BasicInfo {
        created: i64,
        accessed: i64,
        written: i64,
        changed: i64,
        attributes: u32,
    }
    const FILE_BASIC_INFO: i32 = 0;
    let mut b = BasicInfo::default();
    let id = file_id(f)?;
    (info(f, FILE_BASIC_INFO, &mut b) && b.changed != 0).then_some((id, b.changed))
}

pub fn file_id(f: &fs::File) -> Option<FileId> {
    #[repr(C)]
    #[derive(Default)]
    struct IdInfo {
        volume: u64,
        id: [u8; 16],
    }
    const FILE_ID_INFO: i32 = 18;
    let mut i = IdInfo::default();
    info(f, FILE_ID_INFO, &mut i).then_some(FileId { volume: i.volume, id: i.id })
}

/// `T` is the structure of information class `class`.
fn info<T>(f: &fs::File, class: i32, out: &mut T) -> bool {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandleEx(h: *mut c_void, class: i32, out: *mut c_void, size: u32) -> i32;
    }
    // SAFETY: an open handle and a buffer of the given size.
    unsafe { GetFileInformationByHandleEx(f.as_raw_handle(), class, (out as *mut T).cast(), std::mem::size_of::<T>() as u32) != 0 }
}

/// More than its bytes would be lost: alternate streams, encryption.
pub fn special(path: &Path, md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const ENCRYPTED: u32 = 0x4000;
    md.file_attributes() & ENCRYPTED != 0 || has_streams(path)
}

/// Opens a file so that nobody can change it meanwhile.
pub fn hold(path: &Path) -> Option<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).ok()
}

pub fn mark_of(path: &Path) -> Option<(FileId, i64)> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    mark(&fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).open(path).ok()?)
}

/// Also true if it cannot be told.
pub fn has_streams(path: &Path) -> bool {
    use std::ffi::c_void;
    const ERROR_HANDLE_EOF: i32 = 38;
    /// The file system has no streams (FAT).
    const ERROR_INVALID_PARAMETER: i32 = 87;
    #[repr(C)]
    struct FindStreamData {
        size: i64,
        name: [u16; 296],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn FindFirstStreamW(name: *const u16, level: i32, data: *mut FindStreamData, flags: u32) -> *mut c_void;
        fn FindNextStreamW(h: *mut c_void, data: *mut FindStreamData) -> i32;
        fn FindClose(h: *mut c_void) -> i32;
    }
    let name = crate::copy::wide(path);
    let mut data = FindStreamData { size: 0, name: [0; 296] };
    // SAFETY: a NUL-terminated name and a buffer of the documented layout; the
    // handle is closed.
    unsafe {
        let h = FindFirstStreamW(name.as_ptr(), 0, &mut data, 0);
        if h as isize == -1 {
            return !matches!(io::Error::last_os_error().raw_os_error(), Some(ERROR_HANDLE_EOF | ERROR_INVALID_PARAMETER));
        }
        let more = FindNextStreamW(h, &mut data) != 0 || io::Error::last_os_error().raw_os_error() != Some(ERROR_HANDLE_EOF);
        FindClose(h);
        more
    }
}
