//! Volumes and their disks from the Windows device interfaces.

use super::{Kind, Volume};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

type Handle = *mut c_void;
const INVALID: Handle = -1isize as Handle;

#[link(name = "kernel32")]
extern "system" {
    fn GetVolumePathNameW(file: *const u16, out: *mut u16, len: u32) -> i32;
    fn GetVolumeNameForVolumeMountPointW(mount: *const u16, out: *mut u16, len: u32) -> i32;
    fn GetVolumeInformationW(root: *const u16, name: *mut u16, name_len: u32, serial: *mut u32, max_comp: *mut u32, flags: *mut u32, fs: *mut u16, fs_len: u32) -> i32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn CreateFileW(name: *const u16, access: u32, share: u32, sec: *mut c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
    fn DeviceIoControl(h: Handle, code: u32, inb: *const c_void, inl: u32, outb: *mut c_void, outl: u32, ret: *mut u32, ov: *mut c_void) -> i32;
    fn CloseHandle(h: Handle) -> i32;
}

const DRIVE_REMOTE: u32 = 4;
const FILE_SUPPORTS_REMOTE_STORAGE: u32 = 0x100;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn string(b: &[u16]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..n])
}

/// Opens a device for queries only (no read/write access needed, no admin).
fn open(dev: &str) -> Option<Handle> {
    let w = wide(dev);
    // SAFETY: valid NUL-terminated name; null security/template are allowed.
    let h = unsafe { CreateFileW(w.as_ptr(), 0, 3, std::ptr::null_mut(), 3, 0, std::ptr::null_mut()) };
    (h != INVALID).then_some(h)
}

fn ioctl(h: Handle, code: u32, input: &[u8], out: &mut [u8]) -> bool {
    let mut ret = 0u32;
    // SAFETY: buffers are valid for the given lengths; synchronous call.
    unsafe { DeviceIoControl(h, code, input.as_ptr().cast(), input.len() as u32, out.as_mut_ptr().cast(), out.len() as u32, &mut ret, std::ptr::null_mut()) != 0 }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap_or_default())
}

/// STORAGE_PROPERTY_QUERY { PropertyId, QueryType = standard, pad }.
fn query(h: Handle, property: u32, out: &mut [u8]) -> bool {
    let mut q = [0u8; 12];
    q[..4].copy_from_slice(&property.to_le_bytes());
    ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, &q, out)
}

/// What the device under `dev` (a physical drive or `\\.\X:`) says of itself:
/// (bus type, SCSI device type, removable media, seek penalty, vendor + product).
fn describe(dev: &str) -> Option<(u32, u8, bool, Option<bool>, String)> {
    let h = open(dev)?;
    // STORAGE_DEVICE_DESCRIPTOR: DeviceType @8, RemovableMedia @10, VendorIdOffset
    // @12, ProductIdOffset @16, BusType @28; the strings follow in the buffer.
    let mut d = [0u8; 1024];
    let ok = query(h, 0, &mut d);
    // StorageDeviceSeekPenaltyProperty: IncursSeekPenalty at offset 8.
    let mut sp = [0u8; 12];
    let seek = query(h, 7, &mut sp).then(|| sp[8] != 0);
    // SAFETY: h came from CreateFileW.
    unsafe { CloseHandle(h) };
    if !ok {
        return None;
    }
    let text = |at: usize| {
        let o = u32_at(&d, at) as usize;
        if o == 0 || o >= d.len() {
            return String::new();
        }
        let end = d[o..].iter().position(|&b| b == 0).map_or(d.len(), |n| o + n);
        String::from_utf8_lossy(&d[o..end]).trim().to_string()
    };
    Some((u32_at(&d, 28), d[8], d[10] != 0, seek, format!("{} {}", text(12), text(16))))
}

fn disks(volume_guid: &str) -> Vec<String> {
    let Some(h) = open(volume_guid.trim_end_matches('\\')) else { return Vec::new() };
    // VOLUME_DISK_EXTENTS: count, then 24-byte DISK_EXTENTs from offset 8.
    let mut b = [0u8; 8 + 24 * 16];
    let ok = ioctl(h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut b);
    // SAFETY: h came from CreateFileW.
    unsafe { CloseHandle(h) };
    if !ok {
        return Vec::new();
    }
    let n = (u32_at(&b, 0) as usize).min(16);
    let mut v: Vec<String> = (0..n).map(|i| u32_at(&b, 8 + 24 * i).to_string()).collect();
    v.dedup();
    v
}

pub fn of(real: &Path) -> Option<Volume> {
    // canonicalize gives \\?\C:\... or \\?\UNC\server\share\...
    let s = real.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        let share: Vec<&str> = unc.split('\\').take(2).collect();
        let root = format!(r"\\{}", share.join("\\"));
        return Some(Volume { id: root.to_lowercase(), root: PathBuf::from(&root), disks: Vec::new(), kind: Kind::Network, fs: String::new(), name: root });
    }
    let w = wide(&s);
    let mut root = [0u16; 1024];
    // SAFETY: buffers sized as passed.
    if unsafe { GetVolumePathNameW(w.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return None;
    }
    let root_s = string(&root);
    let rw = wide(&root_s);
    let mut guid = [0u16; 128];
    // SAFETY: as above.
    let id = if unsafe { GetVolumeNameForVolumeMountPointW(rw.as_ptr(), guid.as_mut_ptr(), guid.len() as u32) } != 0 { string(&guid) } else { root_s.clone() };
    let (mut fs, mut flags) = ([0u16; 64], 0u32);
    // SAFETY: as above; unused outputs are null.
    let fs = if unsafe { GetVolumeInformationW(rw.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), &mut flags, fs.as_mut_ptr(), fs.len() as u32) } != 0 {
        string(&fs)
    } else {
        String::new()
    };
    // SAFETY: valid NUL-terminated root.
    let mut drive = unsafe { GetDriveTypeW(rw.as_ptr()) };
    // A cloud drive (Google Drive) claims to be a fixed disk on the first physical one.
    if flags & FILE_SUPPORTS_REMOTE_STORAGE != 0 {
        drive = DRIVE_REMOTE;
    }
    let disks = if drive == DRIVE_REMOTE { Vec::new() } else { disks(&id) };
    let letter = root_s.trim_start_matches(r"\\?\").chars().next().filter(|c| c.is_ascii_alphabetic() && root_s.trim_start_matches(r"\\?\").get(1..2) == Some(":")).map(|c| c.to_ascii_uppercase());
    // The physical disk under it; optical and floppy drives have none: the letter itself.
    let info = if drive == DRIVE_REMOTE {
        None
    } else {
        disks.first().and_then(|d| describe(&format!(r"\\.\PhysicalDrive{d}"))).or_else(|| letter.and_then(|c| describe(&format!(r"\\.\{c}:"))))
    };
    let (bus, dev, removable, seek, product) = info.unwrap_or((0, 0, false, None, String::new()));
    let kind = super::classify(drive, bus, dev, removable, seek, &product, letter, &fs);
    let shown = root_s.strip_prefix(r"\\?\").unwrap_or(&root_s).to_string();
    // An NVMe drive names its bus as the vendor.
    let name = if disks.len() > 1 { String::new() } else { product.trim().trim_start_matches("NVMe ").trim_start().to_string() };
    Some(Volume { root: PathBuf::from(shown), id, disks, kind, fs, name })
}
