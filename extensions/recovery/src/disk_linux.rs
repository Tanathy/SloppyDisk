//! Disks from /sys and /dev, drives as mount points. A disk's number stands for its name
//! ("sda"), given when the name is first seen.

use super::DiskDesc;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn blank() -> libc::tm {
    // SAFETY: a plain C record of numbers and a pointer that may be null.
    unsafe { std::mem::zeroed() }
}

/// "2024-03-15 14:02" in the computer's time zone.
pub fn local_time(t: SystemTime) -> String {
    let Ok(d) = t.duration_since(UNIX_EPOCH) else { return String::new() };
    let (secs, mut v) = (d.as_secs() as libc::time_t, blank());
    // SAFETY: both live on the stack.
    if unsafe { libc::localtime_r(&secs, &mut v) }.is_null() {
        return String::new();
    }
    format!("{}-{:02}-{:02} {:02}:{:02}", v.tm_year + 1900, v.tm_mon + 1, v.tm_mday, v.tm_hour, v.tm_min)
}

/// [year, month, day, hour, minute, second] in the computer's time zone (EXIF keeps camera time).
pub fn from_local(v: [u16; 6]) -> Option<SystemTime> {
    let n = v.map(i32::from);
    let mut t = libc::tm { tm_year: n[0] - 1900, tm_mon: n[1] - 1, tm_mday: n[2], tm_hour: n[3], tm_min: n[4], tm_sec: n[5], tm_isdst: -1, ..blank() };
    // SAFETY: a live record; it comes back normalised.
    let secs = unsafe { libc::mktime(&mut t) };
    // A 31st of February becomes a day in March: not a date.
    let same = (t.tm_mon, t.tm_mday, t.tm_min, t.tm_sec) == (n[1] - 1, n[2], n[4], n[5]);
    same.then(|| UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64))
}

struct Mount {
    at: PathBuf,
    /// "8:1"; made up for file systems without one device.
    dev: String,
    fs: String,
    source: PathBuf,
    read_only: bool,
}

fn unescape(s: &str) -> PathBuf {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        // Spaces and the like are written as "\040".
        let code = (b[i] == b'\\').then(|| s.get(i + 1..i + 4)).flatten().and_then(|o| u8::from_str_radix(o, 8).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 4 } else { 1 };
    }
    std::ffi::OsString::from_vec(out).into()
}

fn parse(mountinfo: &str) -> Vec<Mount> {
    let line = |l: &str| {
        let (a, b) = l.split_once(" - ")?;
        let (a, b): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), b.split(' ').collect());
        Some(Mount { at: unescape(a.get(4)?), dev: a.get(2)?.to_string(), fs: b.first()?.to_string(), source: unescape(b.get(1)?), read_only: a.get(5)?.split(',').any(|o| o == "ro") })
    };
    mountinfo.lines().filter_map(line).collect()
}

fn mounts() -> Vec<Mount> {
    parse(&fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
}

/// Somewhere to save to: a disk or a share, not a part of the system.
fn target(m: &Mount) -> bool {
    const SYSTEM: [&str; 8] = ["/boot", "/efi", "/snap", "/usr", "/etc", "/nix", "/sysroot", "/run/credentials"];
    const NETWORK: [&str; 8] = ["nfs", "nfs4", "cifs", "smb3", "9p", "fuse.sshfs", "davfs", "fuse.rclone"];
    let disk = m.source.starts_with("/dev") && !m.source.to_string_lossy().starts_with("/dev/loop");
    // Bound files (a container's /etc/hosts) are no folders.
    !m.read_only && (disk || NETWORK.contains(&m.fs.as_str())) && !SYSTEM.iter().any(|s| m.at.starts_with(s)) && m.at.is_dir()
}

/// The drives there are, by their mount points.
pub fn drives() -> Vec<String> {
    let mut v: Vec<String> = mounts().iter().filter(|m| target(m)).map(|m| m.at.to_string_lossy().into_owned()).collect();
    v.sort();
    v.dedup();
    v
}

/// The block device a mount is on; btrfs and the like only name it as their source.
fn device(m: &Mount) -> Option<PathBuf> {
    fs::canonicalize(format!("/sys/dev/block/{}", m.dev)).ok().or_else(|| {
        let rdev = m.source.starts_with("/dev").then(|| fs::metadata(&m.source).ok()).flatten()?.rdev();
        fs::canonicalize(format!("/sys/dev/block/{}:{}", libc::major(rdev), libc::minor(rdev))).ok()
    })
}

/// The disks below a device of /sys: (name, where it starts there). An unlocked or a
/// logical volume stands on others, and is a disk of its own, too.
fn below(dev: &Path, out: &mut HashSet<(String, u64)>) {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if dev.join("partition").exists() {
        out.insert((dev.parent().map(name).unwrap_or_default(), number(&dev.join("start")) * 512));
    } else {
        out.insert((name(dev), 0));
    }
    for s in fs::read_dir(dev.join("slaves")).into_iter().flatten().flatten() {
        if let Ok(p) = fs::canonicalize(s.path()) {
            below(&p, out);
        }
    }
}

fn on(m: &Mount) -> HashSet<(String, u64)> {
    let mut v = HashSet::new();
    if let Some(d) = device(m) {
        below(&d, &mut v);
    }
    v
}

/// Everything mounted from a disk, by where it starts there: none of it is a target.
pub fn drives_on(disk: u32) -> Vec<(String, u64)> {
    let name = name_of(disk);
    let mut v: Vec<(String, u64)> = mounts().iter().flat_map(|m| on(m).into_iter().filter(|d| d.0 == name).map(|d| (m.at.to_string_lossy().into_owned(), d.1)).collect::<Vec<_>>()).collect();
    v.sort();
    v.dedup();
    v
}

/// The disk a drive is on.
pub fn disk_of(drive: &str) -> Option<u32> {
    let at = Path::new(drive);
    // The last of those mounted over each other is the one seen.
    let m = mounts().into_iter().rfind(|m| m.at == at)?;
    on(&m).into_iter().map(|d| d.0).min().map(|n| number_of(&n))
}

/// The drive of a path, links followed; what is not there yet counts as its nearest folder.
pub fn drive_of(p: &Path) -> Option<String> {
    let real = std::path::absolute(p).ok()?.ancestors().find_map(|a| fs::canonicalize(a).ok())?;
    let m = mounts().into_iter().filter(|m| real.starts_with(&m.at)).max_by_key(|m| m.at.components().count())?;
    Some(m.at.to_string_lossy().into_owned())
}

pub fn is_root(p: &Path) -> bool {
    p.is_absolute() && mounts().iter().any(|m| m.at == p && m.source.starts_with("/dev"))
}

/// Where files saved to a drive go: at home on the one that has it.
pub fn root_dir(drive: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_dir());
    home.filter(|h| drive_of(h).as_deref() == Some(drive)).unwrap_or_else(|| drive.into())
}

/// Access denied on a raw device.
pub fn denied(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
}

static NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn number_of(name: &str) -> u32 {
    let mut v = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let i = v.iter().position(|n| n == name).unwrap_or_else(|| {
        v.push(name.into());
        v.len() - 1
    });
    i as u32
}

fn name_of(n: u32) -> String {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).get(n as usize).cloned().unwrap_or_default()
}

pub fn physical(n: u32) -> String {
    // "cciss!c0d0" is /dev/cciss/c0d0.
    format!("/dev/{}", name_of(n).replace('!', "/"))
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default().trim().to_string()
}

fn number(p: &Path) -> u64 {
    read(p).parse().unwrap_or(0)
}

/// The disks present now, also those nothing is mounted from, and unlocked volumes.
pub fn list_disks() -> Vec<DiskDesc> {
    let mut names: Vec<String> = fs::read_dir("/sys/block").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.retain(|n| !["loop", "ram", "zram", "sr", "fd", "nbd"].iter().any(|p| n.strip_prefix(p).is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))));
    // sda before sdaa.
    names.sort_by_key(|n| (n.len(), n.clone()));
    let mut v = Vec::new();
    for name in names {
        let dir = Path::new("/sys/block").join(&name);
        let size = number(&dir.join("size")) * 512;
        if size == 0 {
            continue;
        }
        let n = number_of(&name);
        let (model, bus) = describe(&name, &dir);
        let mut drives: Vec<String> = drives_on(n).into_iter().map(|x| x.0).collect();
        drives.dedup();
        v.push(DiskDesc { n, size, model, bus, drives, trim: number(&dir.join("queue/discard_max_bytes")) > 0 });
    }
    v
}

fn describe(name: &str, dir: &Path) -> (String, &'static str) {
    let (vendor, product) = (read(&dir.join("device/vendor")), read(&dir.join("device/model")));
    // SATA disks have "ATA" for a vendor; virtio has a number.
    let vendor = if vendor == "ATA" || vendor.starts_with("0x") { "" } else { &vendor };
    let mut model = if vendor.is_empty() || product.starts_with(vendor) { product } else { format!("{vendor} {product}") };
    if model.is_empty() {
        model = [read(&dir.join("dm/name")), read(&dir.join("device/name"))].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    }
    let real = fs::canonicalize(dir).unwrap_or_default().to_string_lossy().into_owned();
    let bus = match name {
        n if n.starts_with("nvme") => "NVMe",
        n if n.starts_with("mmcblk") => "SD",
        n if n.starts_with("dm-") => "Mapper",
        n if n.starts_with("md") => "RAID",
        n if n.starts_with("vd") || n.starts_with("xvd") => "Virtual",
        _ if real.contains("/usb") => "USB",
        _ if real.contains("/ata") => "SATA",
        _ if model.to_lowercase().contains("virtual") => "Virtual",
        _ => "SCSI",
    };
    (format!("{model} ({name})").trim_start().to_string(), bus)
}

pub struct Device {
    file: File,
    /// Its folder in /sys, there as long as the disk is.
    sys: PathBuf,
}

impl Device {
    /// `/dev/sda`.
    pub fn open(path: &str) -> io::Result<Device> {
        let file = File::open(path)?;
        let rdev = file.metadata()?.rdev();
        Ok(Device { file, sys: format!("/sys/dev/block/{}:{}", libc::major(rdev), libc::minor(rdev)).into() })
    }

    pub fn len(&self) -> io::Result<u64> {
        (&self.file).seek(SeekFrom::End(0))
    }
}

impl Read for Device {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // An unplugged disk fails like a bad sector does.
        self.file.read(buf).map_err(|e| if self.sys.exists() { e } else { io::Error::from_raw_os_error(libc::ENODEV) })
    }
}

impl Seek for Device {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

/// Errors of a drive that is gone (unplugged, bus reset), not of a bad sector.
pub fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::TimedOut || matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENXIO | libc::ENODEV | libc::ESHUTDOWN | libc::ENOMEDIUM))
}

/// Files here take room only as they fill.
pub fn set_sparse(_: &File) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_to_save_to() {
        let v = parse("29 1 8:32 / / rw,relatime - ext4 /dev/sdc rw\n30 29 8:33 / /boot rw - ext4 /dev/sdc1 rw\n31 29 0:50 / /tmp rw - tmpfs tmpfs rw\n32 29 8:49 / /my\\040disk ro - vfat /dev/sdd1 ro\n");
        assert_eq!(v.iter().map(|m| (m.at.to_str().unwrap(), target(m))).collect::<Vec<_>>(), [("/", true), ("/boot", false), ("/tmp", false), ("/my disk", false)]);
    }

    /// This system's own: the root folder is on a disk of the list, and that disk has it.
    #[test]
    fn disks_here() {
        let v = list_disks();
        assert!(v.windows(2).all(|w| w[0].n != w[1].n));
        assert_eq!(drive_of(Path::new("/proc/self/no/such")).as_deref(), Some("/proc"));
        if let Some(n) = disk_of("/") {
            assert!(drives_on(n).iter().any(|d| d.0 == "/"), "{v:?}");
        }
        for d in &v {
            println!("{d:?}");
            match Device::open(&physical(d.n)) {
                Ok(dev) => assert_eq!(dev.len().unwrap(), d.size),
                Err(e) => assert!(denied(&e) || gone(&e), "{e}"),
            }
        }
    }

    #[test]
    fn camera_time() {
        let t = from_local([2019, 4, 2, 13, 5, 9]).unwrap();
        assert_eq!(local_time(t), "2019-04-02 13:05");
        assert_eq!(from_local([2019, 2, 31, 13, 5, 9]), None);
        assert_eq!(from_local([2019, 13, 1, 13, 5, 9]), None);
    }
}
