use super::{busy, run, run_until, Info, Vol};
use crate::block::{check, Disk};
use crate::used::Fs;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default().trim().to_string()
}

fn number(p: &Path) -> u64 {
    read(p).parse().unwrap_or(0)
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

/// (device "8:1", mount point), as they were mounted.
fn mounts() -> Vec<(String, PathBuf)> {
    let line = |l: &str| {
        let (a, b) = l.split_once(" - ")?;
        let a: Vec<&str> = a.split(' ').collect();
        let source = unescape(b.split(' ').nth(1)?);
        // Btrfs has made-up numbers, and names its device as the source.
        let dev = match source.starts_with("/dev").then(|| fs::metadata(&source).ok()).flatten() {
            Some(m) if a.get(2)?.starts_with("0:") => numbers(m.rdev()),
            _ => a.get(2)?.to_string(),
        };
        Some((dev, unescape(a.get(4)?)))
    };
    fs::read_to_string("/proc/self/mountinfo").unwrap_or_default().lines().filter_map(line).collect()
}

fn numbers(dev: u64) -> String {
    { let (major, minor) = sc_base::sys::device(dev); format!("{major}:{minor}") }
}

pub fn list() -> Vec<Info> {
    let mut names: Vec<String> = fs::read_dir("/sys/block").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.retain(|n| !["loop", "ram", "zram", "sr", "fd", "nbd", "dm-"].iter().any(|p| n.strip_prefix(p).is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))));
    // sda before sdaa.
    names.sort_by_key(|n| (n.len(), n.clone()));
    names.iter().filter_map(|n| info(&node(n))).collect()
}

/// "cciss!c0d0" is /dev/cciss/c0d0.
fn node(name: &str) -> String {
    format!("/dev/{}", name.replace('!', "/"))
}

fn sys(path: &str) -> PathBuf {
    Path::new("/sys/block").join(path.trim_start_matches("/dev/").replace('/', "!"))
}

/// The partitions the system knows: (folder in /sys, start, length).
fn partitions(dir: &Path) -> Vec<(PathBuf, u64, u64)> {
    fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("partition").exists()).map(|p| (p.clone(), number(&p.join("start")) * 512, number(&p.join("size")) * 512)).collect()
}

/// Whether the running system stands on a device, also through others (a logical volume).
fn carries_system(dir: &Path, mounts: &[(String, PathBuf)], swaps: &str) -> bool {
    const SYSTEM: [&str; 4] = ["/", "/usr", "/boot", "/boot/efi"];
    let dev = read(&dir.join("dev"));
    let name = dir.file_name().map(|n| node(&n.to_string_lossy())).unwrap_or_default();
    mounts.iter().any(|m| m.0 == dev && SYSTEM.iter().any(|s| m.1 == Path::new(s)))
        || swaps.lines().any(|l| l.split_whitespace().next() == Some(&name))
        || fs::read_dir(dir.join("holders")).into_iter().flatten().flatten().any(|h| fs::canonicalize(h.path()).is_ok_and(|h| carries_system(&h, mounts, swaps)))
}

pub fn info(path: &str) -> Option<Info> {
    let dir = sys(path);
    let size = number(&dir.join("size")) * 512;
    let sector = number(&dir.join("queue/logical_block_size")) as u32;
    if size == 0 || !sector.is_power_of_two() {
        return None;
    }
    let name = path.trim_start_matches("/dev/");
    let (vendor, product) = (read(&dir.join("device/vendor")), read(&dir.join("device/model")));
    // SATA disks have "ATA" for a vendor; virtio has a number.
    let vendor = if vendor == "ATA" || vendor.starts_with("0x") { "" } else { &vendor };
    let model = if vendor.is_empty() || product.starts_with(vendor) { product } else { format!("{vendor} {product}") };
    let real = fs::canonicalize(&dir).unwrap_or_default().to_string_lossy().into_owned();
    let bus = match name {
        n if n.starts_with("nvme") => "NVMe",
        n if n.starts_with("mmcblk") => "SD",
        n if n.starts_with("md") => "RAID",
        n if n.starts_with("vd") || n.starts_with("xvd") => "Virtual",
        _ if real.contains("/usb") => "USB",
        _ if real.contains("/ata") => "SATA",
        _ if model.to_lowercase().contains("virtual") => "Virtual",
        _ => "SCSI",
    };
    let mounts = mounts();
    let swaps = fs::read_to_string("/proc/swaps").unwrap_or_default();
    let parts = partitions(&dir);
    let system = carries_system(&dir, &mounts, &swaps) || parts.iter().any(|p| carries_system(&p.0, &mounts, &swaps));
    let mut vols = Vec::new();
    for (p, start, len) in parts.iter().map(|p| (&p.0, p.1, p.2)).chain([(&dir, 0, size)]) {
        let dev = read(&p.join("dev"));
        vols.extend(mounts.iter().filter(|m| m.0 == dev).map(|m| Vol { start, len, at: m.1.to_string_lossy().into_owned() }));
    }
    vols.sort_by_key(|v| v.start);
    // udev keeps the serial number of what has no file for it.
    let serial = [read(&dir.join("device/serial")), read(&dir.join("serial")), udev_serial(&read(&dir.join("dev")))].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    let physical = (number(&dir.join("queue/physical_block_size")) as u32).max(sector);
    let spins = read(&dir.join("queue/rotational")).parse::<u8>().ok().map(|r| r != 0);
    Some(Info { path: path.into(), model, serial, bus, size, sector, physical, spins, read_only: number(&dir.join("ro")) != 0, system, vols })
}

fn udev_serial(dev: &str) -> String {
    let db = read(&Path::new("/run/udev/data").join(format!("b{dev}")));
    db.lines().find_map(|l| l.strip_prefix("E:ID_SERIAL_SHORT=")).unwrap_or_default().to_string()
}

/// O_DIRECT, past the system's cache: what is read back comes from the disk, and a bad
/// sector takes no page of good ones with it.
pub struct Device {
    file: File,
    size: u64,
    sector: u32,
    physical: u32,
    /// Its folder in /sys, there as long as the disk is.
    sys: PathBuf,
    /// Direct reads and writes need a place in memory on a page.
    pages: Vec<Page>,
}

#[derive(Clone, Copy)]
#[repr(C, align(4096))]
struct Page([u8; 4096]);

fn bytes(p: &mut [Page]) -> &mut [u8] {
    // SAFETY: pages are plain bytes with nothing between them.
    unsafe { std::slice::from_raw_parts_mut(p.as_mut_ptr().cast(), std::mem::size_of_val(p)) }
}

pub fn open(i: &Info, write: bool) -> io::Result<Device> {
    let file = OpenOptions::new().read(true).write(write).custom_flags(sc_base::sys::O_DIRECT).open(&i.path)?;
    Ok(Device { file, size: i.size, sector: i.sector, physical: i.physical, sys: sys(&i.path), pages: Vec::new() })
}

impl Device {
    fn fault(&self, e: io::Error) -> io::Error {
        if self.sys.exists() && number(&self.sys.join("size")) > 0 { e } else { io::Error::new(io::ErrorKind::NotConnected, e) }
    }

    fn room(&mut self, len: usize) {
        if self.pages.len() * 4096 < len {
            self.pages.resize(len.div_ceil(4096), Page([0; 4096]));
        }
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
        self.room(buf.len());
        let b = &mut bytes(&mut self.pages)[..buf.len()];
        let r = self.file.seek(SeekFrom::Start(at)).and_then(|_| self.file.read_exact(b));
        buf.copy_from_slice(b);
        r.map_err(|e| self.fault(e))
    }
    fn write(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        self.room(buf.len());
        let b = &mut bytes(&mut self.pages)[..buf.len()];
        b.copy_from_slice(buf);
        let r = self.file.seek(SeekFrom::Start(at)).and_then(|_| self.file.write_all(b));
        r.map_err(|e| self.fault(e))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.sync_all().map_err(|e| self.fault(e))
    }
}

/// Opened so that nobody can mount it, as long as this lives.
pub struct Hold(#[allow(dead_code)] Vec<File>);

fn unmount(i: &Info, r: &Range<u64>) -> io::Result<()> {
    let mut at: Vec<&str> = i.vols.iter().filter(|v| v.start < r.end && v.start + v.len > r.start).map(|v| v.at.as_str()).collect();
    // What is mounted inside another goes first.
    at.sort_by_key(|a| std::cmp::Reverse(a.len()));
    for a in at {
        let c = std::ffi::CString::new(a)?;
        // SAFETY: a null-terminated path.
        if unsafe { sc_base::sys::umount2(c.as_ptr(), sc_base::sys::UMOUNT_NOFOLLOW) } != 0 {
            let e = io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(sc_base::sys::EBUSY) { busy(a) } else { e });
        }
    }
    Ok(())
}

/// Unmounts every volume of a stretch and keeps them so. ResourceBusy: one is in use.
pub fn hold(i: &Info, r: &Range<u64>) -> io::Result<Hold> {
    unmount(i, r)?;
    let whole = *r == (0..i.size);
    let mut nodes = vec![i.path.clone()];
    if !whole {
        nodes = partitions(&sys(&i.path)).iter().filter(|p| p.1 < r.end && p.1 + p.2 > r.start).filter_map(|p| Some(node(&p.0.file_name()?.to_string_lossy()))).collect();
    }
    let take = |n: &String| {
        OpenOptions::new().read(true).custom_flags(sc_base::sys::O_EXCL).open(n).map_err(|e| if e.raw_os_error() == Some(sc_base::sys::EBUSY) { busy(n) } else { e })
    };
    Ok(Hold(nodes.iter().map(take).collect::<io::Result<_>>()?))
}

/// Has the system read the partition table again, and forget what it had cached.
pub fn refresh(i: &Info) -> io::Result<()> {
    use sc_base::sys::{ioctl, BLKFLSBUF, BLKRRPART};
    use std::os::fd::AsRawFd;
    let mut last = Ok(());
    for p in partitions(&sys(&i.path)) {
        if let Some(f) = p.0.file_name().and_then(|n| File::open(node(&n.to_string_lossy())).ok()) {
            // SAFETY: takes no argument.
            unsafe { ioctl(f.as_raw_fd(), BLKFLSBUF, 0) };
        }
    }
    let f = File::open(&i.path)?;
    // udev looks into a disk just closed, and is in the way for a moment.
    for _ in 0..25 {
        // SAFETY: takes no argument.
        if unsafe { ioctl(f.as_raw_fd(), BLKRRPART, 0) } == 0 {
            return Ok(());
        }
        last = Err(io::Error::last_os_error());
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    last
}

pub fn offline(_: &Info) -> bool {
    false
}

fn tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    // Not everyone's PATH has the administrator's tools.
    std::env::split_paths(&path).chain(["/usr/sbin".into(), "/sbin".into()]).map(|d| d.join(name)).find(|p| p.is_file())
}

/// What the system can do of a file system: (make it smaller, larger).
pub fn resizes(fs: Fs) -> (bool, bool) {
    let has = |n| tool(n).is_some();
    match fs {
        Fs::Ext => (has("resize2fs") && has("e2fsck"), has("resize2fs") && has("e2fsck")),
        // Btrfs grows only mounted, and two of the same identifier must never be at once.
        Fs::Btrfs => (has("btrfs"), false),
        Fs::Ntfs => (false, has("ntfsresize")),
        Fs::Xfs => (false, has("xfs_growfs")),
        _ => (false, false),
    }
}

/// File systems whose files `tidy` can put in one piece each. Not Btrfs: what its snapshots
/// share would be there twice.
pub fn tidies(fs: Fs) -> bool {
    match fs {
        Fs::Ext => tool("e4defrag").is_some(),
        Fs::Xfs => tool("xfs_fsr").is_some(),
        _ => false,
    }
}

/// Puts each file of the volume at `start` in one piece.
pub fn tidy(i: &Info, start: u64, fs: Fs, stopped: &dyn Fn() -> bool) -> io::Result<()> {
    let (name, options) = if fs == Fs::Xfs { ("xfs_fsr", "rw,nouuid") } else { ("e4defrag", "rw") };
    mounted(&device_at(i, start)?, options, |d| run_until(command(name)?.arg(d), stopped))
}

fn command(name: &str) -> io::Result<Command> {
    let mut c = Command::new(tool(name).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, name.to_string()))?);
    c.env("LC_ALL", "C");
    Ok(c)
}

/// The device of the partition at `start`; 0 can be a disk with no table.
fn device_at(i: &Info, start: u64) -> io::Result<String> {
    let p = partitions(&sys(&i.path)).into_iter().find(|p| p.1 == start);
    match p.and_then(|p| Some(node(&p.0.file_name()?.to_string_lossy()))) {
        Some(n) => Ok(n),
        None if start == 0 => Ok(i.path.clone()),
        None => Err(io::ErrorKind::NotFound.into()),
    }
}

/// Mounted in a folder of its own while `f` works on it.
fn mounted<T>(dev: &str, options: &str, f: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let dir = std::env::temp_dir().join(format!("sloppydisk-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let r = run(command("mount")?.args(["-o", options]).arg(dev).arg(&dir), &[0]).and_then(|_| {
        let r = f(&dir);
        run(command("umount")?.arg(&dir), &[0])?;
        r
    });
    fs::remove_dir(&dir)?;
    r
}

fn checked(dev: &str) -> io::Result<()> {
    // 1: mended.
    run(command("e2fsck")?.args(["-f", "-p", dev]), &[0, 1]).map(|_| ())
}

fn first_number(s: &str) -> io::Result<u64> {
    s.split(|c: char| !c.is_ascii_digit()).find(|w| !w.is_empty()).and_then(|w| w.parse().ok()).ok_or_else(|| io::Error::other(s.to_string()))
}

/// The smallest size the file system at `start` can get; it is unmounted for it.
pub fn least(i: &Info, start: u64, fs: Fs) -> io::Result<u64> {
    let dev = device_at(i, start)?;
    unmount(i, &(start..start + 1))?;
    if fs == Fs::Btrfs {
        // The kernel makes none smaller than 256 MB.
        return mounted(&dev, "ro", |d| Ok(first_number(&run(command("btrfs")?.args(["inspect-internal", "min-dev-size"]).arg(d), &[0])?)?.max(256 << 20)));
    }
    checked(&dev)?;
    let said = run(command("resize2fs")?.args(["-P", &dev]), &[0])?;
    let blocks = first_number(said.rsplit(':').next().unwrap_or_default())?;
    let mut b = [0; 4];
    let mut f = File::open(&dev)?;
    f.seek(SeekFrom::Start(1024 + 24))?;
    f.read_exact(&mut b)?;
    Ok(blocks << (10 + u32::from_le_bytes(b).min(6)))
}

/// Makes the file system at `start` smaller; its partition stays as it is.
pub fn shrink(i: &Info, start: u64, fs: Fs, len: u64) -> io::Result<()> {
    let dev = device_at(i, start)?;
    unmount(i, &(start..start + 1))?;
    if fs == Fs::Btrfs {
        return mounted(&dev, "rw", |d| run(command("btrfs")?.args(["filesystem", "resize", &len.to_string()]).arg(d), &[0]).map(|_| ()));
    }
    checked(&dev)?;
    run(command("resize2fs")?.args([&dev, &format!("{}K", len >> 10)]), &[0]).map(|_| ())
}

/// Spreads the file system over all of its partition.
pub fn grow(i: &Info, start: u64, fs: Fs, _len: u64) -> io::Result<()> {
    let dev = device_at(i, start)?;
    match fs {
        Fs::Ext => {
            checked(&dev)?;
            run(command("resize2fs")?.arg(&dev), &[0]).map(|_| ())
        }
        Fs::Ntfs => run(command("ntfsresize")?.args(["-f", "-f", &dev]), &[0]).map(|_| ()),
        // The source may be there with the same identifier.
        Fs::Xfs => mounted(&dev, "rw,nouuid", |d| run(command("xfs_growfs")?.arg(d), &[0]).map(|_| ())),
        _ => Err(io::ErrorKind::Unsupported.into()),
    }
}

pub fn is_root(p: &Path) -> bool {
    p.is_absolute() && mounts().iter().any(|m| m.1 == p)
}
