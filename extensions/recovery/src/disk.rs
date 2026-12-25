//! Raw access to a disk (needs administrator rights), and the partition table
//! (MBR / GPT) read from the disk's first sectors.

#[cfg_attr(windows, path = "disk_windows.rs")]
#[cfg_attr(not(windows), path = "disk_linux.rs")]
mod system;

pub use system::{denied, disk_of, drive_of, drives, drives_on, from_local, is_root, list_disks, local_time, root_dir};

use crate::map::{Map, St};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use system::{gone, physical, set_sparse, Device};

/// One round of waiting for a read; after `ROUNDS` of them the drive is not answering.
pub const READ_TIMEOUT: Duration = if cfg!(test) { Duration::from_secs(1) } else { Duration::from_secs(15) };

/// A physical disk present now.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskDesc {
    pub n: u32,
    pub size: u64,
    pub model: String,
    pub bus: &'static str,
    /// What of it is mounted: "C:", "/home".
    pub drives: Vec<String>,
    /// The drive takes TRIM: deleted files on it are usually zeroed already.
    pub trim: bool,
}

/// Random access to a disk: unreadable sectors and the part past the end read as
/// zeros, so a scan goes on; the unreadable ones are kept for `take_bad`.
pub trait ReadAt {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Unreadable regions met since the last call: (offset, length).
    fn take_bad(&mut self) -> Vec<(u64, u64)> {
        Vec::new()
    }
    /// Leave stretches after errors and slow reads for later (`guard::Guard`).
    fn jumping(&mut self, _on: bool) {}
    /// What was left for later since the last call.
    fn take_skipped(&mut self) -> Skipped {
        Skipped::default()
    }
}

#[derive(Default, Debug)]
pub struct Skipped {
    pub ranges: Vec<(u64, u64)>,
    /// The period of errors repeating like a failing head's.
    pub head: Option<u64>,
    pub slow: u64,
}

pub struct Src<R> {
    r: R,
    bad: Vec<(u64, u64)>,
}

impl<R: Read + Seek> Src<R> {
    pub fn new(r: R) -> Self {
        Src { r, bad: Vec::new() }
    }

    fn fill(&mut self, at: u64, buf: &mut [u8]) -> io::Result<bool> {
        self.r.seek(SeekFrom::Start(at))?;
        let mut n = 0;
        while n < buf.len() {
            match self.r.read(&mut buf[n..]) {
                Ok(0) => {
                    buf[n..].fill(0);
                    break;
                }
                Ok(k) => n += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(e),
                Err(_) => return Ok(false),
            }
        }
        Ok(true)
    }
}

/// A raw disk reads whole sectors only: a read that is not aligned goes through
/// the sectors around it.
pub fn aligned(at: u64, buf: &mut [u8], read: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>) -> io::Result<()> {
    let end = at + buf.len() as u64;
    let (a0, a1) = (at / 512 * 512, end.div_ceil(512) * 512);
    if a0 == at && a1 == end {
        return read(at, buf);
    }
    let mut t = vec![0u8; (a1 - a0) as usize];
    read(a0, &mut t)?;
    buf.copy_from_slice(&t[(at - a0) as usize..(end - a0) as usize]);
    Ok(())
}

impl<R: Read + Seek> ReadAt for Src<R> {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        aligned(at, buf, &mut |at, buf| self.read_sectors(at, buf))
    }
    fn take_bad(&mut self) -> Vec<(u64, u64)> {
        std::mem::take(&mut self.bad)
    }
}

impl<R: Read + Seek> Src<R> {
    fn read_sectors(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        if self.fill(at, buf)? {
            return Ok(());
        }
        // One bad sector fails the whole read: sector by sector, only the bad ones are lost.
        for (i, s) in buf.chunks_mut(512).enumerate() {
            let o = at + i as u64 * 512;
            if !self.fill(o, s)? {
                s.fill(0);
                match self.bad.last_mut() {
                    Some(l) if l.0 + l.1 == o => l.1 += s.len() as u64,
                    _ => self.bad.push((o, s.len() as u64)),
                }
            }
        }
        Ok(())
    }
}

/// A disk image that reads like a raw disk: whole, aligned sectors only (a
/// smaller read fails, as Windows fails it).
#[cfg(test)]
pub fn sectors(d: Vec<u8>) -> Src<Sectors> {
    Src::new(Sectors(io::Cursor::new(d)))
}

#[cfg(test)]
pub struct Sectors(io::Cursor<Vec<u8>>);

#[cfg(test)]
impl Read for Sectors {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.0.position().is_multiple_of(512) || !buf.len().is_multiple_of(512) {
            return Err(io::Error::from_raw_os_error(87));
        }
        // The image as if padded to whole sectors.
        let n = self.0.read(buf)?;
        if n == 0 {
            return Ok(0);
        }
        buf[n..].fill(0);
        self.0.set_position(self.0.position() + (buf.len() - n) as u64);
        Ok(buf.len())
    }
}

#[cfg(test)]
impl Seek for Sectors {
    fn seek(&mut self, s: SeekFrom) -> io::Result<u64> {
        self.0.seek(s)
    }
}

pub const ENCRYPTED: [&str; 2] = ["BitLocker", "LUKS"];

/// An encrypted volume's first sector: BitLocker (its size in bytes when the
/// header gives it, else 0) or LUKS (0: the header does not give it).
pub fn encrypted(b: &[u8]) -> Option<(&'static str, u64)> {
    if b.len() >= 512 && &b[3..11] == b"-FVE-FS-" && b[510..512] == [0x55, 0xAA] {
        let bps = u16::from_le_bytes([b[0x0B], b[0x0C]]) as u64;
        let n = (u32::from_le_bytes(b[0x20..0x24].try_into().unwrap()) as u64).max(u64::from_le_bytes(b[0x28..0x30].try_into().unwrap()));
        return Some(("BitLocker", if matches!(bps, 512 | 1024 | 2048 | 4096) { n.saturating_mul(bps) } else { 0 }));
    }
    (b.len() >= 8 && &b[..6] == b"LUKS\xBA\xBE" && matches!(b[6..8], [0, 1] | [0, 2])).then_some(("LUKS", 0))
}

/// An XFS superblock (an allocation group's first sector): volume size in bytes.
pub fn xfs_header(b: &[u8]) -> Option<u64> {
    let be = |o: usize| b.get(o..o + 8).map(|x| u64::from_be_bytes(x.try_into().unwrap()));
    let bs = u32::from_be_bytes(b.get(4..8)?.try_into().ok()?) as u64;
    (b.starts_with(b"XFSB") && bs.is_power_of_two() && (512..=65536).contains(&bs)).then_some(())?;
    be(8)?.checked_mul(bs)
}

/// A Btrfs superblock (magic 64 bytes in): its own place in the volume (64 KiB,
/// or a mirror's 64 MiB or 256 GiB) and the volume size in bytes.
pub fn btrfs_header(b: &[u8]) -> Option<(u64, u64)> {
    let le = |o: usize| b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap()));
    (b.get(0x40..0x48)? == b"_BHRfS_M").then_some(())?;
    let own = le(0x30)?;
    [0x10000, 0x400_0000, 0x40_0000_0000].contains(&own).then_some((own, le(0x70)?))
}

/// A file system's boot sector: (name, volume size in bytes).
pub fn boot_sector(b: &[u8]) -> Option<(&'static str, u64)> {
    if b.len() < 512 || b[510..512] != [0x55, 0xAA] {
        return None;
    }
    let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
    let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
    let le64 = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let bps = le16(0x0B);
    let sane = matches!(bps, 512 | 1024 | 2048 | 4096);
    if &b[3..11] == b"NTFS    " && sane {
        return Some(("NTFS", (le64(0x28) + 1) * bps));
    }
    if &b[3..11] == b"EXFAT   " {
        let shift = b[0x6C] as u32;
        return (9..=12).contains(&shift).then(|| ("exFAT", le64(0x48) << shift));
    }
    if &b[0x52..0x5A] == b"FAT32   " && sane {
        return Some(("FAT32", le32(0x20) * bps));
    }
    if (&b[0x36..0x3E] == b"FAT16   " || &b[0x36..0x3E] == b"FAT12   ") && sane {
        let n = if le16(0x13) != 0 { le16(0x13) } else { le32(0x20) };
        return Some((if b[0x3A] == b'2' { "FAT12" } else { "FAT16" }, n * bps));
    }
    None
}

/// Reads on a thread of their own: a read hanging on a failing drive returns
/// `TimedOut` instead of blocking the job forever. A slow drive gets several
/// rounds of waiting; an answer that comes after its read gave up is dropped,
/// not taken for the next one's.
pub struct Timed {
    tx: mpsc::Sender<(u64, u64, usize)>,
    rx: mpsc::Receiver<(u64, io::Result<Vec<u8>>)>,
    pos: u64,
    /// Number of the last read asked.
    asked: u64,
}

/// Rounds of `READ_TIMEOUT` one read may take before it counts as hung.
const ROUNDS: u32 = 4;

impl Timed {
    pub fn new<R: Read + Seek + Send + 'static>(mut src: R) -> Timed {
        let (tx, req) = mpsc::channel::<(u64, u64, usize)>();
        let (out, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (id, at, n) in req {
                let mut b = vec![0u8; n];
                let r = src.seek(SeekFrom::Start(at)).and_then(|_| src.read(&mut b)).map(|k| {
                    b.truncate(k);
                    b
                });
                if out.send((id, r)).is_err() {
                    break;
                }
            }
        });
        Timed { tx, rx, pos: 0, asked: 0 }
    }
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.asked += 1;
        self.tx.send((self.asked, self.pos, buf.len())).map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?;
        let mut rounds = 0;
        loop {
            match self.rx.recv_timeout(READ_TIMEOUT) {
                Ok((id, _)) if id != self.asked => {}
                Ok((_, Ok(b))) => {
                    buf[..b.len()].copy_from_slice(&b);
                    self.pos += b.len() as u64;
                    return Ok(b.len());
                }
                Ok((_, Err(e))) => return Err(e),
                Err(_) => {
                    rounds += 1;
                    if rounds >= ROUNDS {
                        return Err(io::Error::from(io::ErrorKind::TimedOut));
                    }
                }
            }
        }
    }
}

impl Seek for Timed {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match pos {
            SeekFrom::Start(n) => self.pos = n,
            SeekFrom::Current(n) => self.pos = self.pos.saturating_add_signed(n),
            SeekFrom::End(_) => return Err(io::Error::from(io::ErrorKind::Unsupported)),
        }
        Ok(self.pos)
    }
}

/// Disk numbers from here on are image files (VHD, VMDK, E01, raw...), not drives.
pub const IMAGE: u32 = 1000;

static IMAGES: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

pub trait ReadSeek: Read + Seek + Send {}
impl<R: Read + Seek + Send> ReadSeek for R {}

/// Extensions of the image files offered: virtual disks and raw dumps.
pub const IMAGE_EXTS: [&str; 10] = ["vhd", "vhdx", "vmdk", "vdi", "e01", "img", "dd", "raw", "bin", "ima"];

/// An image file as a disk of its own; the same file twice is the same disk.
pub fn add_image(path: &std::path::Path) -> io::Result<DiskDesc> {
    let (kind, size) = crate::vdisk::probe(path)?;
    if size < 512 {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut v = IMAGES.lock().unwrap_or_else(|e| e.into_inner());
    let i = v.iter().position(|p| p == path).unwrap_or_else(|| {
        v.push(path.to_path_buf());
        v.len() - 1
    });
    let name = path.file_name().map_or_else(String::new, |f| f.to_string_lossy().into_owned());
    Ok(DiskDesc { n: IMAGE + i as u32, size, model: name, bus: if kind.is_empty() { "Image" } else { kind }, drives: Vec::new(), trim: false })
}

/// The image file disk `n` is, if it is one.
pub fn image_path(n: u32) -> Option<std::path::PathBuf> {
    n.checked_sub(IMAGE).and_then(|i| IMAGES.lock().unwrap_or_else(|e| e.into_inner()).get(i as usize).cloned())
}

/// Disk `n` to read: a drive, or an image file.
pub fn open(n: u32) -> io::Result<Box<dyn ReadSeek>> {
    if n >= IMAGE {
        let p = image_path(n).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        return Ok(Box::new(crate::vdisk::Stream::new(crate::vdisk::open(&p)?)));
    }
    Ok(Box::new(Device::open(&physical(n))?))
}

fn size_of(n: u32, r: &mut dyn ReadSeek) -> u64 {
    if n >= IMAGE {
        r.seek(SeekFrom::End(0)).unwrap_or(0)
    } else {
        Device::open(&physical(n)).and_then(|d| d.len()).unwrap_or(0)
    }
}

/// A drive that stops answering is waited for: the read that met it is tried
/// again once the same drive (model and size; its number may change on replug)
/// answers again, so a scan goes on where it was instead of failing.
/// What is read from a disk, copied into an image file as it goes: a stretch
/// already copied is read from the file after that, sparing a failing drive.
/// Which stretches the file holds is kept beside it (`<file>.held`).
pub struct Copy {
    path: PathBuf,
    file: File,
    pub held: Map,
    dirty: bool,
}

impl Copy {
    fn open(path: &Path, size: u64) -> io::Result<Copy> {
        let fresh = !path.exists();
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        if fresh {
            set_sparse(&file);
        }
        if file.metadata()?.len() < size {
            file.set_len(size)?;
        }
        // A new file holds nothing yet, whatever an older list says.
        let held = if fresh { None } else { std::fs::read_to_string(held_file(path)).ok().and_then(|t| read_held(&t, size)) };
        Ok(Copy { path: path.into(), file, held: held.unwrap_or_else(|| Map::new(size)), dirty: false })
    }

    fn save(&mut self) {
        if self.dirty {
            let t: String = self.held.parts().iter().map(|&(a, b, st)| format!("{a} {b} {}\n", st as u8)).collect();
            if std::fs::write(held_file(&self.path), t).is_ok() {
                self.dirty = false;
            }
        }
    }

    fn error(&self, e: io::Error) -> io::Error {
        io::Error::new(e.kind(), format!("{}: {e}", self.path.display()))
    }
}

fn held_file(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".held");
    p.into()
}

fn read_held(t: &str, size: u64) -> Option<Map> {
    let v = t.lines().map(|l| {
        let mut w = l.split(' ').map(|x| x.parse::<u64>().ok());
        Some((w.next()??, w.next()??, St::from_u8(w.next()?? as u8)?))
    });
    Map::from_parts(size, v.collect::<Option<Vec<_>>>()?)
}

type Shared = Arc<Mutex<Copy>>;

/// The copy asked for each disk: (disk, file, the copy once a read opened it).
pub(crate) static COPIES: Mutex<Vec<(u32, PathBuf, Option<Shared>)>> = Mutex::new(Vec::new());

/// Copies what is read from disk `n` into `path` from the next read on; None stops it.
pub fn set_copy(n: u32, path: Option<PathBuf>) {
    let mut c = crate::scan::lock(&COPIES);
    if c.iter().any(|x| x.0 == n && Some(&x.1) == path.as_ref()) {
        return;
    }
    for x in c.iter().filter(|x| x.0 == n) {
        if let Some(s) = &x.2 {
            crate::scan::lock(s).save();
        }
    }
    c.retain(|x| x.0 != n);
    if let Some(p) = path {
        c.push((n, p, None));
    }
}

/// How much of disk `n` its copy holds.
pub fn copied(n: u32) -> Option<u64> {
    let c = crate::scan::lock(&COPIES);
    let s = c.iter().find(|x| x.0 == n)?.2.clone()?;
    drop(c);
    let held = crate::scan::lock(&s).held.totals()[St::Good as usize];
    Some(held)
}

fn copy_of(n: u32, size: u64) -> io::Result<Option<Shared>> {
    let mut c = crate::scan::lock(&COPIES);
    let Some(x) = c.iter_mut().find(|x| x.0 == n) else { return Ok(None) };
    if x.2.is_none() {
        let copy = Copy::open(&x.1, size).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", x.1.display())))?;
        x.2 = Some(Arc::new(Mutex::new(copy)));
    }
    Ok(x.2.clone())
}

pub struct Reopen<'a> {
    t: Timed,
    pos: u64,
    copy: Option<Shared>,
    open: Box<dyn FnMut() -> Option<Timed> + Send + 'a>,
    stop: Box<dyn Fn() -> bool + Send + 'a>,
    waiting: Box<dyn Fn(bool) + Send + 'a>,
}

impl<'a> Reopen<'a> {
    pub fn new(t: Timed, open: Box<dyn FnMut() -> Option<Timed> + Send + 'a>, stop: Box<dyn Fn() -> bool + Send + 'a>, waiting: Box<dyn Fn(bool) + Send + 'a>) -> Reopen<'a> {
        Reopen { t, pos: 0, copy: None, open, stop, waiting }
    }

    /// Reopens disk `n` by its identity, found again by model and size.
    pub fn disk(n: u32, stop: Box<dyn Fn() -> bool + Send + 'a>, waiting: Box<dyn Fn(bool) + Send + 'a>) -> io::Result<Reopen<'a>> {
        let mut dev = open(n)?;
        let copy = copy_of(n, size_of(n, &mut *dev))?;
        if n >= IMAGE {
            // A file on a share that went away: open it again.
            let open = move || open(n).ok().map(Timed::new);
            return Ok(Reopen::new(Timed::new(dev), Box::new(open), stop, waiting).with(copy));
        }
        let id = list_disks().into_iter().find(|d| d.n == n).map(|d| (d.model, d.size));
        let open = move || {
            let id = id.clone()?;
            let (tx, rx) = mpsc::channel();
            // Opening can hang too on a drive half there.
            std::thread::spawn(move || {
                let dev = list_disks().into_iter().find(|d| (&d.model, d.size) == (&id.0, id.1)).and_then(|d| Device::open(&physical(d.n)).ok());
                let _ = tx.send(dev);
            });
            rx.recv_timeout(READ_TIMEOUT).ok().flatten().map(Timed::new)
        };
        Ok(Reopen::new(Timed::new(dev), Box::new(open), stop, waiting).with(copy))
    }

    fn with(mut self, copy: Option<Shared>) -> Self {
        self.copy = copy;
        self
    }

    /// Reads from the copy when it holds the whole stretch.
    fn read_copy(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        let Some(c) = &self.copy else { return Ok(None) };
        let mut c = crate::scan::lock(c);
        let end = (self.pos + buf.len() as u64).min(c.held.size);
        if end <= self.pos || c.held.segments(self.pos, end).any(|s| s.2 != St::Good) {
            return Ok(None);
        }
        let k = (end - self.pos) as usize;
        let r = c.file.seek(SeekFrom::Start(self.pos)).and_then(|_| c.file.read_exact(&mut buf[..k]));
        r.map_err(|e| c.error(e))?;
        Ok(Some(k))
    }

    fn write_copy(&mut self, buf: &[u8]) -> io::Result<()> {
        let Some(c) = &self.copy else { return Ok(()) };
        let mut c = crate::scan::lock(c);
        let end = (self.pos + buf.len() as u64).min(c.held.size);
        if end <= self.pos || c.held.segments(self.pos, end).all(|s| s.2 == St::Good) {
            return Ok(());
        }
        let k = (end - self.pos) as usize;
        let r = c.file.seek(SeekFrom::Start(self.pos)).and_then(|_| c.file.write_all(&buf[..k]));
        r.map_err(|e| c.error(e))?;
        c.held.set(self.pos, end, St::Good);
        c.dirty = true;
        Ok(())
    }

    fn wait(&mut self) -> io::Result<()> {
        (self.waiting)(true);
        let r = loop {
            if (self.stop)() {
                break Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            std::thread::sleep(if cfg!(test) { Duration::from_millis(10) } else { Duration::from_millis(1500) });
            if let Some(mut t) = (self.open)() {
                let mut b = [0u8; 512];
                if t.read(&mut b).is_ok() {
                    self.t = t;
                    break Ok(());
                }
            }
        };
        (self.waiting)(false);
        r
    }
}

impl Read for Reopen<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(k) = self.read_copy(buf)? {
            self.pos += k as u64;
            return Ok(k);
        }
        loop {
            self.t.seek(SeekFrom::Start(self.pos))?;
            match self.t.read(buf) {
                Ok(k) => {
                    self.write_copy(&buf[..k])?;
                    self.pos += k as u64;
                    return Ok(k);
                }
                Err(e) if gone(&e) => self.wait()?,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Reopen<'_> {
    fn drop(&mut self) {
        if let Some(c) = &self.copy {
            crate::scan::lock(c).save();
        }
    }
}

impl Seek for Reopen<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match pos {
            SeekFrom::Start(n) => self.pos = n,
            SeekFrom::Current(n) => self.pos = self.pos.saturating_add_signed(n),
            SeekFrom::End(_) => return Err(io::Error::from(io::ErrorKind::Unsupported)),
        }
        Ok(self.pos)
    }
}

#[derive(Debug, PartialEq)]
pub struct Part {
    pub kind: String,
    /// File system from the boot sector ("" before it is read).
    pub fs: &'static str,
    pub start: u64,
    pub size: u64,
}

#[derive(Debug, PartialEq)]
pub enum Table {
    Mbr(Vec<Part>),
    Gpt(Vec<Part>),
    /// No valid MBR signature: the table is damaged or missing.
    None,
}

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn mbr_kind(t: u8) -> String {
    match t {
        0x07 => "NTFS / exFAT".into(),
        0x0B | 0x0C => "FAT32".into(),
        0x0E | 0x06 => "FAT16".into(),
        0x05 | 0x0F => "Extended".into(),
        0x01 | 0x04 => "FAT".into(),
        0x11 | 0x14 | 0x16 | 0x17 | 0x1B | 0x1C | 0x1E => "Hidden".into(),
        0x12 | 0x27 => "Recovery".into(),
        0x42 => "Windows dynamic disk".into(),
        0x82 => "Linux swap".into(),
        0x83 => "Linux".into(),
        0x85 => "Linux extended".into(),
        0x8E => "Linux LVM".into(),
        0xA5 => "FreeBSD".into(),
        0xA6 => "OpenBSD".into(),
        0xA8 | 0xAF => "macOS".into(),
        0xEF => "EFI system".into(),
        0xFD => "Linux RAID".into(),
        t => format!("0x{t:02X}"),
    }
}

fn guid(b: &[u8]) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{}",
        u32le(b, 0),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8],
        b[9],
        b[10..16].iter().map(|x| format!("{x:02X}")).collect::<String>()
    )
}

fn gpt_kind(g: &str, name: &str) -> String {
    let t = match g {
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7" => "Basic data",
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B" => "EFI system",
        "E3C9E316-0B5C-4DB8-817D-F92DF00215AE" => "Microsoft reserved",
        "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC" => "Recovery",
        "5808C8AA-7E8F-42E0-85D2-E1E90434CFB3" => "Windows LDM metadata",
        "AF9B60A0-1431-4F62-BC68-3311714A69AD" => "Windows LDM data",
        "E75CAF8F-F680-4CEE-AFA3-B001E56EFC2D" => "Storage Spaces",
        "21686148-6449-6E6F-744E-656564454649" => "BIOS boot",
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4" => "Linux data",
        "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F" => "Linux swap",
        "E6D6D379-F507-44C2-A23C-238F2A3DF928" => "Linux LVM",
        "A19D880F-05FC-4D3B-A006-743F0F84911E" => "Linux RAID",
        "933AC7E1-2EB4-4F13-B844-0E14E2AEF915" => "Linux home",
        "4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709" | "B921B045-1DF0-41C3-AF44-4C6F280D3FAE" | "44479540-F297-41B2-9AF7-D131D5F0458A" => "Linux root",
        "BC13C2FF-59E6-4262-A352-B275FD6F7172" => "Linux boot",
        "CA7D7CCB-63ED-4C53-861C-1742536059CC" => "LUKS",
        "48465300-0000-11AA-AA11-00306543ECAC" => "macOS HFS+",
        "7C3457EF-0000-11AA-AA11-00306543ECAC" => "macOS APFS",
        "516E7CB4-6ECF-11D6-8FF8-00022D09712B" => "FreeBSD",
        // Android names its partitions (system, vendor, userdata...); Qualcomm and
        // MediaTek images use vendor type GUIDs, so the name says more there.
        _ if !name.is_empty() => "",
        _ => g,
    };
    match (name.is_empty(), t.is_empty()) {
        (true, _) => t.to_string(),
        (false, true) => name.to_string(),
        (false, false) => format!("{name} ({t})"),
    }
}

/// The file system (or container) at a partition's start, also those this
/// extension cannot read, so the list says what is there; "" when unknown.
pub fn identify(src: &mut dyn ReadAt, start: u64) -> io::Result<&'static str> {
    let mut b = vec![0u8; 4096];
    src.read_at(start, &mut b)?;
    if let Some((fs, _)) = boot_sector(&b[..512]) {
        return Ok(fs);
    }
    if let Some((fs, _, _)) = crate::ext::superblock(&b[1024..2048]) {
        return Ok(fs);
    }
    let fs = match () {
        _ if b.starts_with(b"LUKS\xBA\xBE") => "LUKS",
        _ if b.starts_with(b"hsqs") => "squashfs",
        _ if u32le(&b, 1024) == 0xE0F5_E1E2 => "EROFS",
        _ if &b[3..11] == b"-FVE-FS-" => "BitLocker",
        _ if b.starts_with(b"XFSB") => "XFS",
        _ if &b[512..520] == b"LABELONE" => "LVM",
        _ if &b[4086..4096] == b"SWAPSPACE2" => "swap",
        _ if u32le(&b, 1024) == 0xF2F5_2010 => "F2FS",
        _ if &b[1024..1026] == b"H+" || &b[1024..1026] == b"HX" => "HFS+",
        _ if &b[32..36] == b"NXSB" => "APFS",
        _ if &b[3..11] == b"ReFS\0\0\0\0" => "ReFS",
        _ => {
            let mut m = [0u8; 8];
            src.read_at(start + 0x10040, &mut m)?;
            if &m == b"_BHRfS_M" { "Btrfs" } else { "" }
        }
    };
    Ok(fs)
}

/// The partition entries a GPT header (`h`) describes, from its entry array (`e`).
pub fn gpt_entries(h: &[u8], e: &[u8], sec: u64) -> Vec<Part> {
    let (n, sz) = (u32le(h, 80) as usize, u32le(h, 84) as usize);
    let mut v = Vec::new();
    if sz < 128 {
        return v;
    }
    for i in 0..n.min(128) {
        let Some(e) = e.get(i * sz..i * sz + 128) else { break };
        if e[..16].iter().all(|&x| x == 0) {
            continue;
        }
        let name: Vec<u16> = e[56..128].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
        let (first, last) = (u64le(e, 32), u64le(e, 40));
        if last >= first {
            v.push(Part { kind: gpt_kind(&guid(e), &String::from_utf16_lossy(&name)), fs: "", start: first * sec, size: (last + 1 - first) * sec });
        }
    }
    v
}

/// The backup GPT at the disk's last sector: the partitions it lists.
pub fn backup_gpt(src: &mut dyn ReadAt, size: u64) -> io::Result<Vec<Part>> {
    for sec in [512u64, 4096] {
        let mut h = vec![0u8; sec as usize];
        src.read_at(size.saturating_sub(sec), &mut h)?;
        if &h[..8] != b"EFI PART" {
            continue;
        }
        let (lba, n, sz) = (u64le(&h, 72), u32le(&h, 80) as u64, u32le(&h, 84) as u64);
        let mut e = vec![0u8; (n.min(128) * sz).min(1 << 20) as usize];
        src.read_at(lba * sec, &mut e)?;
        return Ok(gpt_entries(&h, &e, sec));
    }
    Ok(Vec::new())
}

/// Logical partitions of an MBR extended partition: its chain of EBRs.
fn logicals(src: &mut dyn ReadAt, ext: u64) -> io::Result<Vec<Part>> {
    let mut v = Vec::new();
    let mut ebr = ext;
    let mut b = [0u8; 512];
    for _ in 0..128 {
        src.read_at(ebr, &mut b)?;
        if b[510..512] != [0x55, 0xAA] {
            break;
        }
        let (t, s, n) = (b[446 + 4], u32le(&b, 446 + 8) as u64, u32le(&b, 446 + 12) as u64);
        if t != 0 && n > 0 {
            v.push(Part { kind: mbr_kind(t), fs: "", start: ebr + s * 512, size: n * 512 });
        }
        let next = u32le(&b, 462 + 8) as u64;
        if !matches!(b[462 + 4], 0x05 | 0x0F | 0x85) || next == 0 {
            break;
        }
        ebr = ext + next * 512;
    }
    Ok(v)
}

/// Parses the first sectors of a disk (at least 34 × the sector size).
pub fn table(b: &[u8]) -> Table {
    if b.len() < 1024 || b[510..512] != [0x55, 0xAA] {
        return Table::None;
    }
    let mbr: Vec<(u8, u64, u64)> = (0..4).map(|i| 446 + i * 16).map(|o| (b[o + 4], u32le(b, o + 8) as u64, u32le(b, o + 12) as u64)).filter(|p| p.0 != 0).collect();
    if mbr.iter().any(|p| p.0 == 0xEE) {
        if let Some(sec) = [512usize, 4096].into_iter().find(|&s| b.get(s..s + 8) == Some(b"EFI PART")) {
            let h = &b[sec..];
            let lba = u64le(h, 72) as usize;
            return Table::Gpt(b.get(lba * sec..).map(|e| gpt_entries(h, e, sec as u64)).unwrap_or_default());
        }
    }
    Table::Mbr(mbr.into_iter().map(|(t, s, n)| Part { kind: mbr_kind(t), fs: "", start: s * 512, size: n * 512 }).collect())
}

/// The partition table of physical disk `n`: (size, table), logical partitions in
/// place of the extended one, each with its file system.
pub fn disk_table(n: u32) -> io::Result<(u64, Table)> {
    let mut dev = open(n)?;
    let size = size_of(n, &mut dev);
    let mut src = Src::new(dev);
    let mut b = vec![0u8; 34 * 4096];
    src.read_at(0, &mut b)?;
    let mut t = table(&b);
    if let Table::Mbr(v) = &mut t {
        let mut all = Vec::new();
        for p in v.drain(..) {
            if p.kind == "Extended" {
                all.extend(logicals(&mut src, p.start)?);
            } else {
                all.push(p);
            }
        }
        *v = all;
    }
    if let Table::Mbr(v) | Table::Gpt(v) = &mut t {
        for p in v {
            p.fs = identify(&mut src, p.start)?;
        }
    }
    Ok((size, t))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read slower than one round still comes back; after a read that gave
    /// up, its late answer is not taken for the next read's.
    #[test]
    fn timed_reads_wait_and_drop_late_answers() {
        struct Slow(u64, Duration);
        impl Read for Slow {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                std::thread::sleep(self.1);
                b.fill(self.0 as u8);
                Ok(b.len())
            }
        }
        impl Seek for Slow {
            fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
                if let SeekFrom::Start(n) = p {
                    self.0 = n;
                }
                Ok(self.0)
            }
        }
        let mut t = Timed::new(Slow(0, READ_TIMEOUT + Duration::from_millis(500)));
        let mut b = [0u8; 4];
        t.seek(SeekFrom::Start(7)).unwrap();
        assert_eq!((t.read(&mut b).unwrap(), b), (4, [7; 4]), "one round late is still read");
        let mut t = Timed::new(Slow(0, READ_TIMEOUT * ROUNDS + Duration::from_secs(1)));
        t.seek(SeekFrom::Start(1)).unwrap();
        assert_eq!(t.read(&mut b).unwrap_err().kind(), io::ErrorKind::TimedOut);
        t.seek(SeekFrom::Start(2)).unwrap();
        let mut c = [0u8; 4];
        let r = t.read(&mut c);
        assert!(r.is_err() || c == [2; 4], "never the late answer of the read before: {c:?}");
    }

    #[test]
    fn mbr_and_gpt() {
        let mut b = vec![0u8; 34 * 512];
        assert_eq!(table(&b), Table::None);
        b[510] = 0x55;
        b[511] = 0xAA;
        b[446 + 4] = 0x07;
        b[446 + 8..446 + 12].copy_from_slice(&2048u32.to_le_bytes());
        b[446 + 12..446 + 16].copy_from_slice(&4096u32.to_le_bytes());
        assert_eq!(table(&b), Table::Mbr(vec![Part { kind: "NTFS / exFAT".into(), fs: "", start: 2048 * 512, size: 4096 * 512 }]));
        // Protective MBR + GPT header at LBA 1, entries at LBA 2.
        b[446 + 4] = 0xEE;
        b[512..520].copy_from_slice(b"EFI PART");
        b[512 + 72..512 + 80].copy_from_slice(&2u64.to_le_bytes());
        b[512 + 80..512 + 84].copy_from_slice(&4u32.to_le_bytes());
        b[512 + 84..512 + 88].copy_from_slice(&128u32.to_le_bytes());
        let e = 1024;
        let g = [0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7];
        b[e..e + 16].copy_from_slice(&g);
        b[e + 32..e + 40].copy_from_slice(&2048u64.to_le_bytes());
        b[e + 40..e + 48].copy_from_slice(&4095u64.to_le_bytes());
        for (i, c) in "Data".encode_utf16().enumerate() {
            b[e + 56 + i * 2..e + 58 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        assert_eq!(table(&b), Table::Gpt(vec![Part { kind: "Data (Basic data)".into(), fs: "", start: 2048 * 512, size: 2048 * 512 }]));
    }

    #[test]
    fn boot_sectors() {
        let mut b = vec![0u8; 512];
        b[510] = 0x55;
        b[511] = 0xAA;
        assert_eq!(boot_sector(&b), None);
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        b[0x28..0x30].copy_from_slice(&999u64.to_le_bytes());
        assert_eq!(boot_sector(&b), Some(("NTFS", 1000 * 512)));
    }

    #[test]
    fn logical_partitions_and_backup_gpt() {
        let mut d = vec![0u8; 4 << 20];
        // EBR at 1 MiB: a logical partition 2048 sectors on, then the next EBR.
        let ebr = |d: &mut Vec<u8>, at: usize, rel: u32, n: u32, next: u32| {
            d[at + 510] = 0x55;
            d[at + 511] = 0xAA;
            d[at + 446 + 4] = 0x07;
            d[at + 446 + 8..at + 446 + 12].copy_from_slice(&rel.to_le_bytes());
            d[at + 446 + 12..at + 446 + 16].copy_from_slice(&n.to_le_bytes());
            if next > 0 {
                d[at + 462 + 4] = 0x05;
                d[at + 462 + 8..at + 462 + 12].copy_from_slice(&next.to_le_bytes());
            }
        };
        ebr(&mut d, 1 << 20, 64, 100, 2048);
        ebr(&mut d, (1 << 20) + 2048 * 512, 64, 200, 0);
        let mut src = Src::new(io::Cursor::new(d.clone()));
        let l = logicals(&mut src, 1 << 20).unwrap();
        assert_eq!(l.iter().map(|p| (p.start, p.size)).collect::<Vec<_>>(), [((1 << 20) + 64 * 512, 100 * 512), ((1 << 20) + 2112 * 512, 200 * 512)]);
        // Backup GPT header at the last sector, its entries before it.
        let size = d.len() as u64;
        let h = d.len() - 512;
        d[h..h + 8].copy_from_slice(b"EFI PART");
        let lba = (size / 512) - 33;
        d[h + 72..h + 80].copy_from_slice(&lba.to_le_bytes());
        d[h + 80..h + 84].copy_from_slice(&1u32.to_le_bytes());
        d[h + 84..h + 88].copy_from_slice(&128u32.to_le_bytes());
        let e = (lba * 512) as usize;
        d[e] = 1;
        d[e + 32..e + 40].copy_from_slice(&34u64.to_le_bytes());
        d[e + 40..e + 48].copy_from_slice(&2081u64.to_le_bytes());
        let g = backup_gpt(&mut Src::new(io::Cursor::new(d)), size).unwrap();
        assert_eq!(g.iter().map(|p| (p.start, p.size)).collect::<Vec<_>>(), [(34 * 512, 2048 * 512)]);
    }

    #[test]
    fn other_file_systems_are_named() {
        let mut d = vec![0u8; 0x20000];
        let name = |d: &mut Vec<u8>, at: usize, m: &[u8]| {
            d.fill(0);
            d[at..at + m.len()].copy_from_slice(m);
            identify(&mut Src::new(io::Cursor::new(d.clone())), 0).unwrap()
        };
        assert_eq!(name(&mut d, 0, b"LUKS\xBA\xBE"), "LUKS");
        assert_eq!(name(&mut d, 1024, &0xF2F5_2010u32.to_le_bytes()), "F2FS");
        assert_eq!(name(&mut d, 0x10040, b"_BHRfS_M"), "Btrfs");
        assert_eq!(name(&mut d, 4086, b"SWAPSPACE2"), "swap");
        assert_eq!(name(&mut d, 0, b"\0\0"), "");
        assert_eq!(gpt_kind("0FC63DAF-8483-4772-8E79-3D69D8477DE4", "userdata"), "userdata (Linux data)");
        assert_eq!(gpt_kind("1B81E7E6-F50D-419B-A739-2AEEF8DA3335", "userdata"), "userdata");
        assert_eq!(mbr_kind(0x8E), "Linux LVM");
    }

    #[test]
    fn bad_sectors_read_as_zeros() {
        struct Flaky(io::Cursor<Vec<u8>>);
        impl Read for Flaky {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                let p = self.0.position();
                // Sector 2 cannot be read.
                if p <= 1024 && p + b.len() as u64 > 1024 {
                    return Err(io::Error::other("crc"));
                }
                self.0.read(b)
            }
        }
        impl Seek for Flaky {
            fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
                self.0.seek(p)
            }
        }
        let mut s = Src::new(Flaky(io::Cursor::new(vec![7u8; 4096])));
        let mut b = vec![1u8; 4096];
        s.read_at(0, &mut b).unwrap();
        assert!(b[..1024].iter().chain(&b[1536..]).all(|&x| x == 7));
        assert!(b[1024..1536].iter().all(|&x| x == 0));
        assert_eq!(s.take_bad(), [(1024, 512)]);
    }

    #[test]
    fn timed_passes_reads() {
        let mut t = Timed::new(io::Cursor::new((0..=255u8).collect::<Vec<_>>()));
        t.seek(SeekFrom::Start(10)).unwrap();
        let mut b = [0u8; 4];
        assert_eq!(t.read(&mut b).unwrap(), 4);
        assert_eq!(b, [10, 11, 12, 13]);
    }

    /// What is read goes into the copy; read again, it comes from the copy (the
    /// drive has changed since), also after the copy is opened anew.
    #[test]
    fn reads_copied_into_an_image_file() {
        let dir = std::env::temp_dir().join(format!("sc_rec_copy_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, img) = (dir.join("disk.img"), dir.join("out").join("copy.img"));
        let d: Vec<u8> = (0..4u32 << 20).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &d).unwrap();
        let n = add_image(&src).unwrap().n;
        set_copy(n, Some(img.clone()));
        let read = |at: u64, len: usize| {
            let mut r = Reopen::disk(n, Box::new(|| false), Box::new(|_| {})).unwrap();
            r.seek(SeekFrom::Start(at)).unwrap();
            let mut b = vec![0u8; len];
            r.read_exact(&mut b).unwrap();
            b
        };
        assert_eq!(read(1 << 20, 65536), d[1 << 20..(1 << 20) + 65536]);
        assert_eq!(copied(n), Some(65536));
        let f = std::fs::read(&img).unwrap();
        assert_eq!((f.len(), &f[1 << 20..(1 << 20) + 65536]), (d.len(), &d[1 << 20..(1 << 20) + 65536]));
        std::fs::write(&src, vec![0u8; d.len()]).unwrap();
        assert_eq!(read(1 << 20, 4096), d[1 << 20..(1 << 20) + 4096], "from the copy");
        assert_eq!(read(0, 4096), vec![0u8; 4096], "not copied: from the drive");
        set_copy(n, None);
        set_copy(n, Some(img.clone()));
        assert_eq!(read((1 << 20) + 512, 512), d[(1 << 20) + 512..(1 << 20) + 1024], "the list of what it holds is kept");
        assert_eq!(copied(n), Some(65536 + 4096));
        set_copy(n, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_drive_that_stops_answering_is_waited_for() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        use std::sync::Arc;
        /// ERROR_DEVICE_NOT_CONNECTED, ENODEV
        const GONE: i32 = if cfg!(windows) { 1167 } else { 19 };
        struct Gone;
        impl Read for Gone {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(GONE))
            }
        }
        impl Seek for Gone {
            fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
                Ok(if let SeekFrom::Start(n) = p { n } else { 0 })
            }
        }
        let data: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
        let tries = Arc::new(AtomicU32::new(0));
        let (seen, t2, d2) = (Arc::new(AtomicBool::new(false)), tries.clone(), data.clone());
        let s2 = seen.clone();
        let mut r = Reopen::new(
            Timed::new(Gone),
            // Back on the third try.
            Box::new(move || (t2.fetch_add(1, Ordering::Relaxed) >= 2).then(|| Timed::new(io::Cursor::new(d2.clone())))),
            Box::new(|| false),
            Box::new(move |w| if w { s2.store(true, Ordering::Relaxed) }),
        );
        r.seek(SeekFrom::Start(1000)).unwrap();
        let mut b = [0u8; 4];
        assert_eq!(r.read(&mut b).unwrap(), 4);
        assert_eq!(b, data[1000..1004]);
        assert!(seen.load(Ordering::Relaxed));
        assert_eq!(tries.load(Ordering::Relaxed), 3);

        let mut r = Reopen::new(Timed::new(Gone), Box::new(|| None), Box::new(|| true), Box::new(|_| {}));
        assert_eq!(r.read(&mut b).unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
