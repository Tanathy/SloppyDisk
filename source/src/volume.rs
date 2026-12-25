//! Where a path really lives: volume, physical disk(s), device kind, file system.
//! Paths are canonicalized first, so subst drives, junctions, mounted folders and
//! symlinks resolve to the volume that holds the data. The copy engine uses it for
//! the route line of the F5/F6 dialog, file system limits (FAT32 4 GB) and, later,
//! for scheduling jobs per device.

use crate::i18n::tr;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Nvme,
    Ssd,
    Hdd,
    /// A whole disk in a USB case (not removable media): NVMe, SSD or HDD inside.
    ExtNvme,
    ExtSsd,
    ExtHdd,
    /// Removable USB media: a pen drive.
    Usb,
    /// SD / MMC card (reader slot).
    Card,
    Floppy,
    Optical,
    /// An optical drive that writes (DVD±RW, DVD-RAM, BD-RE).
    OpticalWriter,
    Tape,
    Ram,
    /// A mounted disk image (VHD, VHDX, ISO).
    Virtual,
    Network,
    Unknown,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Nvme => "NVMe",
            Kind::Ssd => "SSD",
            Kind::Hdd => "HDD",
            Kind::ExtNvme => tr("vol_ext_nvme"),
            Kind::ExtSsd => tr("vol_ext_ssd"),
            Kind::ExtHdd => tr("vol_ext_hdd"),
            Kind::Usb => tr("vol_usb"),
            Kind::Card => tr("vol_card"),
            Kind::Floppy => tr("vol_floppy"),
            Kind::Optical => tr("vol_optical"),
            Kind::OpticalWriter => tr("vol_optical_writer"),
            Kind::Tape => tr("vol_tape"),
            Kind::Ram => tr("vol_ram"),
            Kind::Virtual => tr("vol_virtual"),
            Kind::Network => tr("vol_network"),
            Kind::Unknown => "?",
        }
    }

    /// The drive button's icon (`drive_<name>` in the style's icons).
    pub fn icon(self) -> &'static str {
        match self {
            Kind::Nvme | Kind::ExtNvme => "drive_nvme",
            Kind::Ssd | Kind::ExtSsd => "drive_ssd",
            Kind::Hdd | Kind::ExtHdd | Kind::Unknown => "drive_hdd",
            Kind::Usb => "drive_usb",
            Kind::Card => "drive_card",
            Kind::Floppy => "drive_floppy",
            Kind::Optical => "drive_optical",
            Kind::OpticalWriter => "drive_optical_writer",
            Kind::Tape => "drive_tape",
            Kind::Ram => "drive_ram",
            Kind::Virtual => "drive_virtual",
            Kind::Network => "drive_network",
        }
    }
}

/// What a drive is, from what Windows tells about it: `drive` = GetDriveType,
/// `bus` = STORAGE_BUS_TYPE, `dev` = SCSI device type (5 CD/DVD, 1 tape),
/// `removable` = removable media, `seek` = incurs seek penalty (spinning disk),
/// `product` = vendor and product id, `fs` = file system name.
#[allow(clippy::too_many_arguments)]
pub fn classify(drive: u32, bus: u32, dev: u8, removable: bool, seek: Option<bool>, product: &str, letter: Option<char>, fs: &str) -> Kind {
    let prod = product.to_ascii_uppercase();
    let has = |w: &[&str]| w.iter().any(|x| prod.contains(x));
    match drive {
        4 => return Kind::Network,
        6 => return Kind::Ram,
        _ => {}
    }
    if fs.eq_ignore_ascii_case("LTFS") || dev == 1 {
        return Kind::Tape;
    }
    if drive == 5 || dev == 5 {
        // Writers name it in their model: DVD-RW, DVDRAM, BD-RE, "writer", "burner".
        return if has(&["RW", "RAM", "BD-RE", "WRITER", "BURNER", "RECORDER"]) { Kind::OpticalWriter } else { Kind::Optical };
    }
    if drive == 2 && (has(&["FLOPPY", "FDD", "FDU"]) || matches!(letter, Some('A' | 'B'))) {
        return Kind::Floppy;
    }
    match bus {
        12 | 13 => return Kind::Card,
        14 | 15 => return Kind::Virtual,
        _ => {}
    }
    if bus == 7 {
        // USB: removable media is a pen drive (or a card in a USB reader); a fixed
        // disk is an external case, whose bridge often names an NVMe inside.
        if removable || drive == 2 {
            return if has(&["CARD", "SD/MMC", "READER", "SDXC", "SDHC"]) { Kind::Card } else { Kind::Usb };
        }
        return if has(&["NVME", "RTL9210", "ASM2362", "ASM2364", "JMS583", "JMS581"]) {
            Kind::ExtNvme
        } else if seek == Some(true) {
            Kind::ExtHdd
        } else {
            Kind::ExtSsd
        };
    }
    if bus == 17 {
        return Kind::Nvme;
    }
    match seek {
        Some(true) => Kind::Hdd,
        Some(false) => Kind::Ssd,
        None if drive == 2 => Kind::Usb,
        None => Kind::Unknown,
    }
}

#[derive(Clone, Debug)]
pub struct Volume {
    /// Mount point as shown to the user ("C:\", "/home").
    pub root: PathBuf,
    /// Stable id of the volume (volume GUID, device number, UNC share).
    pub id: String,
    /// Physical disks under the volume (several for a spanned/RAID volume).
    pub disks: Vec<String>,
    pub kind: Kind,
    /// "NTFS", "FAT32", "exFAT", "ext4", ...
    pub fs: String,
    /// Model of the disk, or the share's path; empty for a volume over several disks.
    pub name: String,
}

impl Volume {
    /// Its devices as the queue and `speeds.ini` name them.
    pub fn keys(&self) -> Vec<String> {
        if self.disks.is_empty() { vec![self.id.clone()] } else { self.disks.iter().map(|d| format!("disk{d}")).collect() }
    }

    /// Largest file the file system takes, if it has a small limit.
    pub fn max_file(&self) -> Option<u64> {
        let fs = self.fs.to_ascii_lowercase();
        (fs == "fat32" || fs == "fat" || fs == "vfat" || fs == "msdos").then_some(u32::MAX as u64)
    }
}

/// The kind of a drive letter for its button: found on a thread (a slow or dead
/// drive must never hold up the UI), then cached for the session. None until known.
pub fn kind_of_letter(c: char, wake: impl Fn() + Send + 'static) -> Option<Kind> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static CACHE: Mutex<Option<HashMap<char, Option<Kind>>>> = Mutex::new(None);
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    if let Some(k) = map.get(&c) {
        return *k;
    }
    map.insert(c, None);
    drop(g);
    std::thread::spawn(move || {
        let k = of(Path::new(&format!("{c}:\\"))).map(|v| v.kind).unwrap_or(Kind::Unknown);
        CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(c, Some(k));
        wake();
    });
    None
}

/// The volume of an existing path (or of its nearest existing parent).
pub fn of(path: &Path) -> Option<Volume> {
    let mut p = path;
    let real = loop {
        if let Ok(r) = std::fs::canonicalize(p) {
            break r;
        }
        p = p.parent()?;
    };
    imp::of(&real)
}

/// Learned speed of one device, from finished copy jobs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Speed {
    /// Bytes per second on large files.
    pub large: f64,
    /// Files per second on small files.
    pub small: f64,
    /// Samples so far (per kind: the first one is taken as is).
    pub n_large: u32,
    pub n_small: u32,
    /// Bytes per second at which parallel readers began to slow each other; 0: not seen.
    pub read: f64,
    /// The fastest it was seen, over a finished copy or some seconds of running ones. A
    /// copy runs at the pace of its slower end, so this is the best sign of what the
    /// device itself can do.
    pub peak: f64,
    /// Bytes per second at which another writer brought no more; 0: not seen.
    pub write: f64,
}

/// Measurements: `config/speeds.ini` (kept across releases). Deleting it only
/// means the speeds are learned again.
fn speeds_path() -> PathBuf {
    crate::util::config_file("speeds.ini")
}

static SPEEDS: std::sync::Mutex<Option<Vec<(String, Speed)>>> = std::sync::Mutex::new(None);

fn with_speeds<R>(f: impl FnOnce(&mut Vec<(String, Speed)>) -> R) -> R {
    let mut g = SPEEDS.lock().unwrap_or_else(|e| e.into_inner());
    let v = g.get_or_insert_with(|| {
        let text = if cfg!(test) { String::new() } else { std::fs::read_to_string(speeds_path()).unwrap_or_default() };
        text.lines()
            .filter_map(|l| {
                let mut f = l.split('|');
                let key = f.next()?.to_string();
                let mut n = || f.next().and_then(|x| x.parse::<f64>().ok());
                Some((key, Speed { large: n()?, small: n()?, n_large: n()? as u32, n_small: n()? as u32, read: n().unwrap_or(0.0), peak: n().unwrap_or(0.0), write: n().unwrap_or(0.0) }))
            })
            .collect()
    });
    f(v)
}

/// The learned speed of a device key (see `jobs`), if any.
pub fn speed(key: &str) -> Option<Speed> {
    with_speeds(|v| v.iter().find(|x| x.0 == key).map(|x| x.1))
}

/// Folds one finished job into the device's estimate: newer samples weigh more;
/// a sample far off the estimate (a busy disk, a cache hit) weighs little.
fn fold(old: f64, n: u32, sample: f64) -> f64 {
    if n == 0 || old <= 0.0 {
        return sample;
    }
    let ratio = sample / old;
    let w = if (1.0 / 3.0..=3.0).contains(&ratio) { 0.3 } else { 0.05 };
    old + (sample - old) * w
}

/// Records a finished copy on device `key`: `bytes` and `files` in `secs` of work.
/// Jobs of mostly large files teach the byte rate, of small files the file rate.
pub fn learn(key: &str, kind: Kind, bytes: u64, files: u64, secs: f64) {
    // Too short to tell anything.
    if secs < 2.0 || files == 0 {
        return;
    }
    let avg = bytes as f64 / files as f64;
    with_speeds(|v| {
        let i = v.iter().position(|x| x.0 == key).unwrap_or_else(|| {
            v.push((key.to_string(), Speed::default()));
            v.len() - 1
        });
        let s = &mut v[i].1;
        // The speed of a network depends on the moment: only the best counts.
        if kind == Kind::Network {
            if avg >= 1_000_000.0 {
                s.peak = s.peak.max(bytes as f64 / secs);
            }
        } else if avg >= 1_000_000.0 {
            s.large = fold(s.large, s.n_large, bytes as f64 / secs);
            s.n_large += 1;
            s.peak = s.peak.max(bytes as f64 / secs);
        } else {
            s.small = fold(s.small, s.n_small, files as f64 / secs);
            s.n_small += 1;
        }
        save_speeds(v);
    });
}

fn save_speeds(v: &[(String, Speed)]) {
    // What a test teaches must not reach the next run.
    if cfg!(test) {
        return;
    }
    let text: String = v.iter().map(|(k, s)| format!("{k}|{}|{}|{}|{}|{}|{}|{}\n", s.large, s.small, s.n_large, s.n_small, s.read, s.peak, s.write)).collect();
    let _ = std::fs::write(speeds_path(), text);
}

/// Records the most a device can read, seen when parallel readers slowed each other.
/// A higher rate replaces the old one, a lower one moves it.
pub fn learn_read(key: &str, rate: f64) {
    with_speeds(|v| {
        let i = v.iter().position(|x| x.0 == key).unwrap_or_else(|| {
            v.push((key.to_string(), Speed::default()));
            v.len() - 1
        });
        let s = &mut v[i].1;
        s.read = if rate > s.read { rate } else { fold(s.read, 1, rate) };
        save_speeds(v);
    });
}

/// The rate of a device over some seconds of copying: kept if it is the best so far.
pub fn learn_peak(key: &str, rate: f64) {
    with_speeds(|v| {
        let i = v.iter().position(|x| x.0 == key).unwrap_or_else(|| {
            v.push((key.to_string(), Speed::default()));
            v.len() - 1
        });
        let s = &mut v[i].1;
        // Not written out for every little step up.
        if rate > s.peak * 1.05 {
            s.peak = rate;
            save_speeds(v);
        }
    });
}

/// Stores what a speed test measured, in place of what was learned of the device.
pub fn set_tested(key: &str, read: f64, write: f64) {
    with_speeds(|v| {
        let i = v.iter().position(|x| x.0 == key).unwrap_or_else(|| {
            v.push((key.to_string(), Speed::default()));
            v.len() - 1
        });
        let s = &mut v[i].1;
        // A copy within the device goes at the pace of its slower direction.
        *s = Speed { large: read.min(write), n_large: 1, read, write, peak: read.max(write), ..*s };
        save_speeds(v);
    });
}

/// Records the most a device can write; None: it wrote more than that, so the limit
/// is not known.
pub fn learn_write(key: &str, rate: Option<f64>) {
    with_speeds(|v| {
        let i = v.iter().position(|x| x.0 == key).unwrap_or_else(|| {
            v.push((key.to_string(), Speed::default()));
            v.len() - 1
        });
        let s = &mut v[i].1;
        // A lower one moves it: a speed test sees the drive's fast cache only.
        s.write = rate.map_or(0.0, |r| if r > s.write { r } else { fold(s.write, 1, r) });
        save_speeds(v);
    });
}

/// One job at a time, never more: one head (HDD) or one slow bridge (pen drive).
pub fn fixed(kind: Kind) -> bool {
    matches!(kind, Kind::Hdd | Kind::ExtHdd | Kind::Usb)
}

/// Flash on a fast bus: parallel reads do not slow each other until its line is full.
pub fn flash(kind: Kind) -> bool {
    matches!(kind, Kind::Nvme | Kind::Ssd | Kind::ExtNvme | Kind::ExtSsd | Kind::Ram)
}

/// Job counts set by hand, per device key: `config/queue.ini` (`key|count`). A
/// device not listed is on Auto.
static MANUAL: std::sync::Mutex<Option<Vec<(String, usize)>>> = std::sync::Mutex::new(None);

fn parse_manual(text: &str) -> Vec<(String, usize)> {
    text.lines().filter_map(|l| l.split_once('|')).filter_map(|(k, n)| Some((k.to_string(), n.trim().parse::<usize>().ok().filter(|n| *n > 0)?))).collect()
}

fn with_manual<R>(f: impl FnOnce(&mut Vec<(String, usize)>) -> R) -> R {
    let mut g = MANUAL.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| parse_manual(&std::fs::read_to_string(crate::util::config_file("queue.ini")).unwrap_or_default())))
}

/// The job count set by hand for a device key; None: Auto.
pub fn manual(key: &str) -> Option<usize> {
    with_manual(|v| v.iter().find(|x| x.0 == key).map(|x| x.1))
}

/// Sets (or with None clears) the hand-set job count of a device key.
pub fn set_manual(key: &str, n: Option<usize>) {
    with_manual(|v| {
        v.retain(|x| x.0 != key);
        if let Some(n) = n {
            v.push((key.to_string(), n.max(1)));
        }
        let text: String = v.iter().map(|(k, n)| format!("{k}|{n}\n")).collect();
        let _ = std::fs::write(crate::util::config_file("queue.ini"), text);
    });
}

mod imp {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_kinds() {
        // (GetDriveType, bus, device type, removable, seek penalty, product, letter, fs)
        assert_eq!(classify(3, 17, 0, false, Some(false), "Samsung SSD 990", Some('C'), "NTFS"), Kind::Nvme);
        assert_eq!(classify(3, 11, 0, false, Some(false), "CT1000MX500", Some('D'), "NTFS"), Kind::Ssd);
        assert_eq!(classify(3, 11, 0, false, Some(true), "ST4000DM004", Some('E'), "NTFS"), Kind::Hdd);
        assert_eq!(classify(2, 7, 0, true, None, "SanDisk Ultra", Some('F'), "FAT32"), Kind::Usb);
        assert_eq!(classify(3, 7, 0, false, Some(false), "Realtek RTL9210 NVME", Some('G'), "exFAT"), Kind::ExtNvme);
        assert_eq!(classify(3, 7, 0, false, Some(false), "Samsung PSSD T7", Some('G'), "exFAT"), Kind::ExtSsd);
        assert_eq!(classify(3, 7, 0, false, Some(true), "WD Elements 25A3", Some('H'), "NTFS"), Kind::ExtHdd);
        assert_eq!(classify(2, 12, 0, true, None, "SD Card", Some('I'), "FAT32"), Kind::Card);
        assert_eq!(classify(2, 7, 0, true, None, "Generic USB SD/MMC Reader", Some('I'), "FAT32"), Kind::Card);
        assert_eq!(classify(2, 7, 0, true, None, "TEAC USB-FDU", Some('A'), "FAT"), Kind::Floppy);
        assert_eq!(classify(5, 3, 5, true, None, "HL-DT-ST DVDRAM GH24NSD1", Some('K'), ""), Kind::OpticalWriter);
        assert_eq!(classify(5, 3, 5, true, None, "TSSTcorp DVD-ROM SH-118", Some('K'), ""), Kind::Optical);
        assert_eq!(classify(3, 1, 1, true, None, "IBM ULTRIUM-HH8", Some('T'), "LTFS"), Kind::Tape);
        assert_eq!(classify(6, 0, 0, false, None, "", Some('R'), "NTFS"), Kind::Ram);
        assert_eq!(classify(3, 15, 0, false, None, "Msft Virtual Disk", Some('V'), "NTFS"), Kind::Virtual);
        assert_eq!(classify(4, 0, 0, false, None, "", Some('Z'), "NTFS"), Kind::Network);
    }

    /// The drive button's lookup: the system drive's kind arrives from the thread.
    #[test]
    fn system_drive_kind_arrives() {
        let c = std::env::var("SystemDrive").ok().and_then(|s| s.chars().next()).unwrap_or('C');
        let mut k = kind_of_letter(c, || {});
        for _ in 0..100 {
            if k.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            k = kind_of_letter(c, || {});
        }
        let k = k.expect("no kind within 5 s");
        assert!(matches!(k, Kind::Nvme | Kind::Ssd | Kind::Hdd | Kind::Virtual), "system drive classified as {k:?}");
    }

    #[test]
    fn a_test_fills_in_the_speeds() {
        let key = "test-tested";
        learn_peak(key, 900e6);
        set_tested(key, 500e6, 400e6);
        assert_eq!(speed(key), Some(Speed { large: 400e6, n_large: 1, read: 500e6, write: 400e6, peak: 500e6, ..Speed::default() }));
        // Copies that reach less in the long run move the limit down.
        learn_write(key, Some(200e6));
        assert!((200e6..400e6).contains(&speed(key).unwrap().write));
    }

    #[test]
    fn temp_dir_has_a_volume() {
        let v = of(&std::env::temp_dir()).expect("volume of the temp dir");
        assert!(!v.id.is_empty());
    }

    /// Prints what every drive looks like: `cargo test volume -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn show_drives() {
        for d in b'A'..=b'Z' {
            let root = PathBuf::from(format!("{}:\\", d as char));
            if root.exists() {
                eprintln!("{root:?} -> {:?}", of(&root));
            }
        }
    }

    #[test]
    fn manual_job_counts() {
        assert_eq!(parse_manual("disk1|3\nbad\ndisk2|0\ndisk3|x\n"), vec![("disk1".to_string(), 3)]);
        assert!(fixed(Kind::Hdd) && fixed(Kind::ExtHdd) && fixed(Kind::Usb));
        assert!(!fixed(Kind::Ssd) && !fixed(Kind::Nvme) && !fixed(Kind::Network));
    }

    #[test]
    fn fold_weighs_outliers_less() {
        assert_eq!(fold(0.0, 0, 100.0), 100.0);
        assert!((fold(100.0, 1, 200.0) - 130.0).abs() < 1e-9);
        assert!((fold(100.0, 1, 1000.0) - 145.0).abs() < 1e-9);
    }

    #[test]
    fn missing_path_uses_nearest_parent() {
        let p = std::env::temp_dir().join("sc_no_such_dir").join("x");
        assert!(of(&p).is_some());
    }
}
