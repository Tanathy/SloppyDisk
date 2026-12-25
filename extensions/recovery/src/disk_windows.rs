//! Disks and drive letters through Win32.

use super::DiskDesc;
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sec: *mut c_void, disp: u32, flags: u32, tmpl: isize) -> isize;
    fn ReadFile(h: isize, buf: *mut u8, n: u32, read: *mut u32, ov: *mut c_void) -> i32;
    fn SetFilePointerEx(h: isize, dist: i64, new: *mut i64, method: u32) -> i32;
    fn DeviceIoControl(h: isize, code: u32, inb: *const c_void, inn: u32, out: *mut c_void, outn: u32, ret: *mut u32, ov: *mut c_void) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn SetErrorMode(mode: u32) -> u32;
    fn GetLogicalDrives() -> u32;
    fn FileTimeToLocalFileTime(ft: *const u64, local: *mut u64) -> i32;
    fn FileTimeToSystemTime(ft: *const u64, st: *mut [u16; 8]) -> i32;
    fn SystemTimeToFileTime(st: *const [u16; 8], ft: *mut u64) -> i32;
    fn LocalFileTimeToFileTime(local: *const u64, ft: *mut u64) -> i32;
}

/// "2024-03-15 14:02" in the computer's time zone.
pub fn local_time(t: std::time::SystemTime) -> String {
    let Ok(d) = t.duration_since(std::time::UNIX_EPOCH) else { return String::new() };
    let ft = (d.as_secs() + 11_644_473_600) * 10_000_000;
    let (mut local, mut st) = (0u64, [0u16; 8]);
    // SAFETY: plain conversions between values on the stack.
    if unsafe { FileTimeToLocalFileTime(&ft, &mut local) == 0 || FileTimeToSystemTime(&local, &mut st) == 0 } {
        return String::new();
    }
    format!("{}-{:02}-{:02} {:02}:{:02}", st[0], st[1], st[3], st[4], st[5])
}

/// [year, month, day, hour, minute, second] in the computer's time zone (EXIF keeps camera time).
pub fn from_local(v: [u16; 6]) -> Option<std::time::SystemTime> {
    let st = [v[0], v[1], 0, v[2], v[3], v[4], v[5], 0];
    let (mut l, mut ft) = (0u64, 0u64);
    // SAFETY: plain conversions between values on the stack; Windows checks the fields.
    if unsafe { SystemTimeToFileTime(&st, &mut l) == 0 || LocalFileTimeToFileTime(&l, &mut ft) == 0 } {
        return None;
    }
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs((ft / 10_000_000).checked_sub(11_644_473_600)?))
}

/// The drives there are: "C:".
pub fn drives() -> Vec<String> {
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| format!("{}:", (b'A' + i) as char)).collect()
}

/// The drives on a disk, by where they start on it.
pub fn drives_on(disk: u32) -> Vec<(String, u64)> {
    drives().into_iter().filter_map(|c| Device::open(&format!("\\\\.\\{c}")).ok()?.extent().ok().filter(|e| e.0 == disk).map(|e| (c, e.1))).collect()
}

/// The disk a drive is on.
pub fn disk_of(drive: &str) -> Option<u32> {
    Device::open(&format!("\\\\.\\{drive}")).ok()?.extent().ok().map(|e| e.0)
}

/// The drive of a path: "C:\x" → "C:".
pub fn drive_of(p: &Path) -> Option<String> {
    let mut ch = p.to_str()?.chars();
    let c = ch.next()?.to_ascii_uppercase();
    (c.is_ascii_alphabetic() && ch.next() == Some(':')).then(|| format!("{c}:"))
}

pub fn is_root(p: &Path) -> bool {
    drive_of(p).is_some() && p.to_str().is_some_and(|s| s.len() <= 3)
}

/// Where files saved to a drive go.
pub fn root_dir(drive: &str) -> PathBuf {
    format!("{drive}\\").into()
}

/// Access denied on a raw device.
pub fn denied(e: &io::Error) -> bool {
    e.raw_os_error() == Some(5)
}

/// The physical disks present now, also those with no drive letter.
pub fn list_disks() -> Vec<DiskDesc> {
    let mut v = Vec::new();
    let mut misses = 0;
    for n in 0..64 {
        let Ok(d) = Device::query(&physical(n)) else {
            misses += 1;
            // Numbers can have holes (an unplugged disk), but not long ones.
            if misses > 16 {
                break;
            }
            continue;
        };
        misses = 0;
        let (model, bus) = d.describe();
        let size = d.geometry_size();
        if size == 0 {
            continue;
        }
        let mut drives: Vec<String> = drives_on(n).into_iter().map(|x| x.0).collect();
        drives.sort();
        v.push(DiskDesc { n, size, model, bus, drives, trim: d.trim() });
    }
    v
}

pub struct Device(isize);

// SAFETY: a file handle may be used from any thread; only one thread uses it at a time.
unsafe impl Send for Device {}

impl Device {
    /// `\\.\C:` or `\\.\PhysicalDrive0`.
    pub fn open(path: &str) -> io::Result<Device> {
        Device::open_as(path, 0x8000_0000)
    }

    /// Opened for questions only (size, model): works without administrator rights.
    fn query(path: &str) -> io::Result<Device> {
        Device::open_as(path, 0)
    }

    fn open_as(path: &str, access: u32) -> io::Result<Device> {
        const SHARE_RW: u32 = 3;
        const OPEN_EXISTING: u32 = 3;
        let w: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: plain Win32 calls with a valid, null-terminated name.
        let h = unsafe {
            SetErrorMode(0x0001 | 0x8000);
            CreateFileW(w.as_ptr(), access, SHARE_RW, std::ptr::null_mut(), OPEN_EXISTING, 0, 0)
        };
        if h == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Device(h))
    }

    fn ioctl<T: Default>(&self, code: u32) -> io::Result<T> {
        let mut out = T::default();
        let mut ret = 0;
        // SAFETY: `out` is a plain repr(C) value of the size passed.
        let ok = unsafe { DeviceIoControl(self.0, code, std::ptr::null(), 0, &mut out as *mut T as *mut c_void, std::mem::size_of::<T>() as u32, &mut ret, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(out)
    }

    fn ioctl_in(&self, code: u32, input: &[u8], out: &mut [u8]) -> io::Result<usize> {
        let mut ret = 0;
        // SAFETY: both buffers are valid for the lengths passed.
        let ok = unsafe { DeviceIoControl(self.0, code, input.as_ptr() as *const c_void, input.len() as u32, out.as_mut_ptr() as *mut c_void, out.len() as u32, &mut ret, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ret as usize)
    }

    /// Whether the drive takes TRIM (StorageDeviceTrimProperty).
    fn trim(&self) -> bool {
        const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
        let mut q = [0u8; 12];
        q[0] = 8;
        let mut out = [0u8; 16];
        matches!(self.ioctl_in(IOCTL_STORAGE_QUERY_PROPERTY, &q, &mut out), Ok(n) if n >= 9 && out[8] != 0)
    }

    /// Model and bus of a physical disk.
    fn describe(&self) -> (String, &'static str) {
        const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
        let mut out = vec![0u8; 1024];
        // StorageDeviceProperty, PropertyStandardQuery.
        let Ok(n) = self.ioctl_in(IOCTL_STORAGE_QUERY_PROPERTY, &[0u8; 12], &mut out) else { return (String::new(), "") };
        let b = &out[..n];
        let at = |o: usize| b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()) as usize);
        let text = |o: usize| -> String {
            if o == 0 || o >= b.len() {
                return String::new();
            }
            let end = b[o..].iter().position(|&c| c == 0).map_or(b.len(), |p| o + p);
            String::from_utf8_lossy(&b[o..end]).trim().to_string()
        };
        let (vendor, product) = (text(at(12)), text(at(16)));
        let model = if vendor.is_empty() || product.starts_with(&vendor) { product } else { format!("{vendor} {product}") };
        let bus = match at(28) {
            1 => "SCSI",
            3 => "ATA",
            7 => "USB",
            8 => "RAID",
            10 => "SAS",
            11 => "SATA",
            12 => "SD",
            13 => "MMC",
            15 => "Virtual",
            17 => "NVMe",
            _ => "",
        };
        (model, bus)
    }

    /// Disk size from its geometry (asked without read access).
    fn geometry_size(&self) -> u64 {
        const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
        let mut out = [0u8; 256];
        match self.ioctl_in(IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut out) {
            Ok(n) if n >= 32 => u64::from_le_bytes(out[24..32].try_into().unwrap()),
            _ => 0,
        }
    }

    pub fn len(&self) -> io::Result<u64> {
        const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
        self.ioctl::<i64>(IOCTL_DISK_GET_LENGTH_INFO).map(|n| n as u64)
    }

    /// The physical disk of a volume and where the volume starts on it (first extent).
    pub fn extent(&self) -> io::Result<(u32, u64)> {
        const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
        #[repr(C)]
        #[derive(Default)]
        struct Extents {
            count: u32,
            _pad: u32,
            disk: u32,
            _pad2: u32,
            start: i64,
            len: i64,
        }
        self.ioctl::<Extents>(IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS).map(|e| (e.disk, e.start as u64))
    }
}

impl Read for Device {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        // SAFETY: `buf` is valid for its length.
        if unsafe { ReadFile(self.0, buf.as_mut_ptr(), buf.len() as u32, &mut n, std::ptr::null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }
}

impl Seek for Device {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let (d, m) = match pos {
            SeekFrom::Start(n) => (n as i64, 0),
            SeekFrom::Current(n) => (n, 1),
            SeekFrom::End(n) => (n, 2),
        };
        let mut new = 0i64;
        // SAFETY: plain Win32 call on an open handle.
        if unsafe { SetFilePointerEx(self.0, d, &mut new, m) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(new as u64)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the handle was opened in `open` and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

pub fn physical(n: u32) -> String {
    format!("\\\\.\\PhysicalDrive{n}")
}

/// Errors of a drive that is gone (unplugged, bus reset), not of a bad sector.
pub fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::TimedOut || matches!(e.raw_os_error(), Some(2 | 3 | 6 | 21 | 433 | 1167))
}

/// Room for the whole disk, taken as it fills.
pub fn set_sparse(f: &File) {
    use std::os::windows::io::AsRawHandle;
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    let mut ret = 0u32;
    // SAFETY: a valid file handle, no buffers.
    unsafe { DeviceIoControl(f.as_raw_handle() as isize, FSCTL_SET_SPARSE, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut ret, std::ptr::null_mut()) };
}
