use super::{busy, run, run_until, Info, Vol};
use crate::block::{check, Disk};
use crate::used::Fs;
use std::ffi::c_void;
use std::io;
use std::ops::Range;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::time::Duration;

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sec: *mut c_void, disp: u32, flags: u32, tmpl: isize) -> isize;
    fn ReadFile(h: isize, buf: *mut u8, n: u32, read: *mut u32, ov: *mut c_void) -> i32;
    fn WriteFile(h: isize, buf: *const u8, n: u32, written: *mut u32, ov: *mut c_void) -> i32;
    fn FlushFileBuffers(h: isize) -> i32;
    fn SetFilePointerEx(h: isize, dist: i64, new: *mut i64, method: u32) -> i32;
    fn DeviceIoControl(h: isize, code: u32, inb: *const c_void, inn: u32, out: *mut c_void, outn: u32, ret: *mut u32, ov: *mut c_void) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn SetErrorMode(mode: u32) -> u32;
    fn FindFirstVolumeW(name: *mut u16, n: u32) -> isize;
    fn FindNextVolumeW(h: isize, name: *mut u16, n: u32) -> i32;
    fn FindVolumeClose(h: isize) -> i32;
    fn GetVolumePathNamesForVolumeNameW(volume: *const u16, names: *mut u16, n: u32, ret: *mut u32) -> i32;
    fn GetSystemWindowsDirectoryW(buf: *mut u16, n: u32) -> u32;
}

const READ: u32 = 0x8000_0000;
const WRITE: u32 = 0x4000_0000;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_DISK_IS_WRITABLE: u32 = 0x0007_0024;
const IOCTL_DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;
const IOCTL_DISK_GET_DISK_ATTRIBUTES: u32 = 0x0007_00F0;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
const FSCTL_EXTEND_VOLUME: u32 = 0x0009_00F0;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn text(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())])
}

struct Handle(isize);

// SAFETY: a file handle may be used from any thread; only one uses it at a time.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened in `open`, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

impl Handle {
    /// `access` 0: for questions only, which needs no administrator.
    fn open(path: &str, access: u32) -> io::Result<Handle> {
        const SHARE_RW: u32 = 3;
        const OPEN_EXISTING: u32 = 3;
        let w = wide(path);
        // SAFETY: plain Win32 calls with a valid, null-terminated name.
        let h = unsafe {
            SetErrorMode(0x0001 | 0x8000);
            CreateFileW(w.as_ptr(), access, SHARE_RW, std::ptr::null_mut(), OPEN_EXISTING, 0, 0)
        };
        if h == -1 { Err(io::Error::last_os_error()) } else { Ok(Handle(h)) }
    }

    fn ask(&self, code: u32, input: &[u8], out: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        // SAFETY: both buffers are valid for the lengths passed.
        let ok = unsafe { DeviceIoControl(self.0, code, input.as_ptr().cast(), input.len() as u32, out.as_mut_ptr().cast(), out.len() as u32, &mut n, std::ptr::null_mut()) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
    }

    /// (size, logical sector)
    fn geometry(&self) -> io::Result<(u64, u32)> {
        let mut b = [0; 256];
        self.ask(IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut b)?;
        Ok((u64::from_le_bytes(b[24..32].try_into().unwrap()), num(&b, 20)))
    }

    /// (disk, start, length) of each part of a volume.
    fn extents(&self) -> Vec<(u32, u64, u64)> {
        let mut b = vec![0; 8 + 24 * 64];
        let Ok(n) = self.ask(IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut b) else { return Vec::new() };
        let long = |e: &[u8], o: usize| u64::from_le_bytes(e[o..o + 8].try_into().unwrap());
        b[..n].get(8..).unwrap_or(&[]).as_chunks::<24>().0.iter().take(num(&b, 0) as usize).map(|e| (num(e, 0), long(e, 8), long(e, 16))).collect()
    }
}

fn num(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()))
}

struct Volume {
    /// `\\?\Volume{...}`
    path: String,
    at: String,
    extents: Vec<(u32, u64, u64)>,
}

/// Every volume, also those with no letter.
fn volumes() -> Vec<Volume> {
    let (mut v, mut name) = (Vec::new(), [0u16; 64]);
    // SAFETY: the buffers are valid for the lengths passed; the search handle is closed.
    unsafe {
        let h = FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32);
        if h == -1 {
            return v;
        }
        loop {
            let (mut names, mut n) = ([0u16; 1024], 0);
            let at = if GetVolumePathNamesForVolumeNameW(name.as_ptr(), names.as_mut_ptr(), names.len() as u32, &mut n) != 0 { text(&names) } else { String::new() };
            let path = text(&name).trim_end_matches('\\').to_string();
            let extents = Handle::open(&path, 0).map(|h| h.extents()).unwrap_or_default();
            v.push(Volume { path, at: at.trim_end_matches('\\').into(), extents });
            if FindNextVolumeW(h, name.as_mut_ptr(), name.len() as u32) == 0 {
                break;
            }
        }
        FindVolumeClose(h);
    }
    v
}

fn number(path: &str) -> Option<u32> {
    path.strip_prefix(r"\\.\PhysicalDrive")?.parse().ok()
}

pub fn list() -> Vec<Info> {
    let vols = volumes();
    let (mut v, mut misses) = (Vec::new(), 0);
    for n in 0..64 {
        match query(n, &vols) {
            Some(i) => {
                misses = 0;
                v.push(i);
            }
            None => misses += 1,
        }
        // Numbers can have holes (an unplugged disk), but not long ones.
        if misses > 16 {
            break;
        }
    }
    v
}

pub fn info(path: &str) -> Option<Info> {
    query(number(path)?, &volumes())
}

fn query(n: u32, vols: &[Volume]) -> Option<Info> {
    let path = format!(r"\\.\PhysicalDrive{n}");
    let d = Handle::open(&path, 0).ok()?;
    let (size, sector) = d.geometry().ok().filter(|g| g.0 > 0 && g.1.is_power_of_two())?;
    let mut b = vec![0; 1024];
    // StorageDeviceProperty
    let got = d.ask(IOCTL_STORAGE_QUERY_PROPERTY, &[0; 12], &mut b).unwrap_or(0);
    let b = &b[..got];
    let words = |o: usize| match num(b, o) as usize {
        0 => String::new(),
        o => b.get(o..).map(|t| String::from_utf8_lossy(t.split(|c| *c == 0).next().unwrap_or(&[])).trim().to_string()).unwrap_or_default(),
    };
    let (vendor, product) = (words(12), words(16));
    let model = if vendor.is_empty() || product.starts_with(&vendor) { product } else { format!("{vendor} {product}") };
    let bus = match num(b, 28) {
        1 => "SCSI",
        3 => "ATA",
        7 => "USB",
        8 => "RAID",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        14 | 15 => "Virtual",
        17 => "NVMe",
        _ => "",
    };
    // StorageAccessAlignmentProperty
    let (mut q, mut a) = ([0; 12], [0; 28]);
    q[0] = 6;
    let physical = d.ask(IOCTL_STORAGE_QUERY_PROPERTY, &q, &mut a).ok().map(|_| num(&a, 20)).filter(|p| p.is_power_of_two()).unwrap_or(sector).max(sector);
    // StorageDeviceSeekPenaltyProperty
    let mut s = [0; 12];
    q[0] = 7;
    let spins = d.ask(IOCTL_STORAGE_QUERY_PROPERTY, &q, &mut s).ok().filter(|n| *n > 8).map(|_| s[8] != 0);
    let read_only = matches!(d.ask(IOCTL_DISK_IS_WRITABLE, &[], &mut []), Err(e) if e.raw_os_error() == Some(19));
    let mut dir = [0u16; 260];
    // SAFETY: a buffer of the length passed.
    unsafe { GetSystemWindowsDirectoryW(dir.as_mut_ptr(), 260) };
    let home = text(&dir[..2]);
    let mine = |v: &&Volume| v.extents.iter().any(|e| e.0 == n);
    let system = vols.iter().filter(mine).any(|v| v.at.eq_ignore_ascii_case(&home));
    let mut on: Vec<Vol> = vols.iter().flat_map(|v| v.extents.iter().filter(|e| e.0 == n && e.2 > 0).map(|e| Vol { start: e.1, len: e.2, at: v.at.clone() })).collect();
    on.sort_by_key(|v| v.start);
    Some(Info { path, model, serial: words(24), bus, size, sector, physical, spins, read_only, system, vols: on })
}

pub struct Device {
    h: Handle,
    size: u64,
    sector: u32,
    physical: u32,
}

pub fn open(i: &Info, write: bool) -> io::Result<Device> {
    let h = Handle::open(&i.path, if write { READ | WRITE } else { READ })?;
    Ok(Device { h, size: i.size, sector: i.sector, physical: i.physical })
}

impl Device {
    fn seek(&self, at: u64) -> io::Result<()> {
        // SAFETY: a plain call on an open handle.
        if unsafe { SetFilePointerEx(self.h.0, at as i64, std::ptr::null_mut(), 0) } == 0 { Err(self.fault()) } else { Ok(()) }
    }

    /// An unplugged disk fails like a bad sector does, but answers no question either.
    fn fault(&self) -> io::Error {
        let e = io::Error::last_os_error();
        if self.h.geometry().is_err() { io::Error::new(io::ErrorKind::NotConnected, e) } else { e }
    }
}

impl Disk for Device {
    fn size(&self) -> u64 {
        self.size
    }
    fn sector(&self) -> u32 {
        self.sector
    }
    fn physical(&self) -> u32 {
        self.physical
    }
    fn read(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        self.seek(at)?;
        let mut done = 0;
        while done < buf.len() {
            let mut n = 0;
            // SAFETY: the rest of `buf`.
            if unsafe { ReadFile(self.h.0, buf[done..].as_mut_ptr(), (buf.len() - done) as u32, &mut n, std::ptr::null_mut()) } == 0 {
                return Err(self.fault());
            }
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            done += n as usize;
        }
        Ok(())
    }
    fn write(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        self.seek(at)?;
        let mut done = 0;
        while done < buf.len() {
            let mut n = 0;
            // SAFETY: the rest of `buf`.
            if unsafe { WriteFile(self.h.0, buf[done..].as_ptr(), (buf.len() - done) as u32, &mut n, std::ptr::null_mut()) } == 0 {
                return Err(self.fault());
            }
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            done += n as usize;
        }
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: a plain call on an open handle.
        if unsafe { FlushFileBuffers(self.h.0) } == 0 { Err(self.fault()) } else { Ok(()) }
    }
}

/// Volumes locked and off their file systems, as long as this lives.
pub struct Hold(#[allow(dead_code)] Vec<Handle>);

/// Takes every volume of a stretch away from everyone else. ResourceBusy: one is in use.
pub fn hold(i: &Info, r: &Range<u64>) -> io::Result<Hold> {
    let n = number(&i.path);
    let mut held = Vec::new();
    for v in volumes() {
        if !v.extents.iter().any(|e| Some(e.0) == n && e.1 < r.end && e.1 + e.2 > r.start) {
            continue;
        }
        let name = if v.at.is_empty() { &v.path } else { &v.at };
        let h = Handle::open(&v.path, READ | WRITE)?;
        let mut left = 10;
        // Indexers and scanners come and go.
        while let Err(e) = h.ask(FSCTL_LOCK_VOLUME, &[], &mut []) {
            if e.raw_os_error() != Some(5) {
                return Err(e);
            }
            if left == 0 {
                return Err(busy(name));
            }
            left -= 1;
            std::thread::sleep(Duration::from_millis(200));
        }
        h.ask(FSCTL_DISMOUNT_VOLUME, &[], &mut [])?;
        held.push(h);
    }
    Ok(Hold(held))
}

/// Has the system read the partition table again.
pub fn refresh(i: &Info) -> io::Result<()> {
    Handle::open(&i.path, READ | WRITE)?.ask(IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []).map(|_| ())
}

/// Kept from use by the system: another disk has the same identifiers.
pub fn offline(i: &Info) -> bool {
    let mut b = [0; 16];
    Handle::open(&i.path, 0).and_then(|h| h.ask(IOCTL_DISK_GET_DISK_ATTRIBUTES, &[], &mut b)).is_ok() && b[8] & 1 != 0
}

/// What the system can do of a file system: (make it smaller, larger).
pub fn resizes(fs: Fs) -> (bool, bool) {
    (fs == Fs::Ntfs, fs == Fs::Ntfs)
}

/// File systems whose files `tidy` can put in one piece each.
pub fn tidies(fs: Fs) -> bool {
    matches!(fs, Fs::Ntfs | Fs::Fat)
}

fn partition(i: &Info, start: u64, then: &str) -> io::Result<String> {
    let n = number(&i.path).ok_or(io::ErrorKind::InvalidInput)?;
    let script = format!("$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'; try {{ $p = Get-Partition -DiskNumber {n} | Where-Object Offset -eq {start}; {then} }} catch {{ [Console]::Error.Write($_.Exception.Message); exit 1 }}");
    run(Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).creation_flags(CREATE_NO_WINDOW), &[0])
}

/// The smallest size the partition at `start` can get.
pub fn least(i: &Info, start: u64, _: Fs) -> io::Result<u64> {
    let said = partition(i, start, "($p | Get-PartitionSupportedSize).SizeMin")?;
    said.trim().parse().map_err(|_| io::Error::other(said))
}

/// Makes the partition at `start` and its file system smaller, its files moved out of the way.
pub fn shrink(i: &Info, start: u64, _: Fs, len: u64) -> io::Result<()> {
    partition(i, start, &format!("$p | Resize-Partition -Size {len}")).map(|_| ())
}

/// The volume at `start`; a new partition's turns up after a while.
fn volume_at(i: &Info, start: u64) -> io::Result<Volume> {
    let n = number(&i.path);
    let mut left = 50;
    loop {
        match volumes().into_iter().find(|v| v.extents.iter().any(|e| (Some(e.0), e.1) == (n, start))) {
            Some(v) => return Ok(v),
            None if left == 0 => return Err(io::ErrorKind::NotFound.into()),
            None => {}
        }
        left -= 1;
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Puts each file of the volume at `start` in one piece.
pub fn tidy(i: &Info, start: u64, _: Fs, stopped: &dyn Fn() -> bool) -> io::Result<()> {
    let v = volume_at(i, start)?;
    run_until(Command::new("defrag").args([&v.path, "/D", "/H"]).creation_flags(CREATE_NO_WINDOW), stopped)
}

/// Spreads the file system over the `len` bytes its partition has by now.
pub fn grow(i: &Info, start: u64, _: Fs, len: u64) -> io::Result<()> {
    let v = volume_at(i, start)?;
    let sectors = (len / i.sector as u64) as i64;
    Handle::open(&v.path, READ | WRITE)?.ask(FSCTL_EXTEND_VOLUME, &sectors.to_le_bytes(), &mut []).map(|_| ())
}

pub fn is_root(p: &std::path::Path) -> bool {
    p.parent().is_none() && p.to_str().is_some_and(|s| s.as_bytes().get(1) == Some(&b':'))
}
