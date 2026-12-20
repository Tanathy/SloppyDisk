//! Scans, each on a thread of its own, writing into a shared `Job` the view reads.
//! Quick: the file systems of the chosen partitions are read (NTFS MFT, FAT and
//! exFAT folders), deleted entries included. Deep: the whole range is read once,
//! sector by sector: every boot sector (also a backup one, when the first is gone)
//! starts a file system read on the spot, MFT records outside a known MFT are
//! rebuilt into folders of their own, and files are found by signature.

use crate::carve::{self, Sink};
use crate::disk::{self, ReadAt};
use crate::store::{Data, Entry, Run, State, Store};
use crate::{apfs, btrfs, erofs, ext, fat, fuzzy, hfs, ntfs, squashfs, xfs};
use sc_api::{tr, trf};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Squares of the drive map's data (the view groups them to its size).
pub const MAP: usize = 4096;

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How a volume was found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// Listed in the partition table.
    Table,
    /// By its boot sector.
    Boot,
    /// By its backup boot sector (the first one is damaged).
    Backup,
    /// Listed only in the backup GPT.
    BackupGpt,
    /// By its MFT's own record (no boot sector left).
    Mft,
    /// A boot sector only: what it points to was formatted over.
    Trace,
    /// No boot sector left: one made from the FAT copies and the root.
    Rebuilt,
    /// In an earlier partition table only (a GPT copy elsewhere, an old EBR).
    OldTable,
    /// Given by hand: its boot sector made from what the user knows.
    Manual,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Vol {
    pub fs: &'static str,
    pub start: u64,
    pub size: u64,
    pub origin: Origin,
}

/// What a deep scan keeps for its end (the earlier file systems' folders, FAT
/// boot rebuilds): kept with a stopped scan, so a continued one rebuilds from
/// the whole disk, not only from the part it read itself.
#[derive(Default)]
pub struct Kept {
    pub fats: Vec<fat::Walk>,
    pub exts: Vec<ext::Walk>,
    pub orphans: fat::Orphans,
    pub ext_dirs: Vec<(u64, u32, u32)>,
    pub fat_heads: Vec<(u64, bool)>,
    pub seen: std::collections::HashSet<u64>,
}

#[derive(Default)]
pub struct Job {
    pub deep: bool,
    /// The range scanned, on the disk.
    pub from: u64,
    pub to: u64,
    /// Where the whole scan started: a continued one reads from later on, but
    /// an earlier file system found before the stop may start before that.
    pub base: u64,
    /// Progress in the current step's units (bytes for a deep scan, records or folders for a quick one).
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub stop: AtomicBool,
    pub finished: AtomicBool,
    /// The drive stopped answering; the scan waits for it.
    pub waiting: AtomicBool,
    /// What is being read now.
    pub phase: Mutex<String>,
    pub store: Mutex<Store>,
    pub vols: Mutex<Vec<Vol>>,
    /// Each volume read: (its start, its folder in the store).
    pub nodes: Mutex<Vec<(u64, u32)>>,
    pub bad: AtomicU64,
    /// All-zero sectors a deep scan read: a full format, a wipe or TRIM cleared them.
    pub zero: AtomicU64,
    /// Where they lie: stretches of all-zero sectors (those under 64 KiB dropped).
    pub zeros: Mutex<Vec<(u64, u64)>>,
    /// A remembered text fragment the deep scan looks for (empty: none).
    pub text: String,
    pub bad_at: Mutex<Vec<(u64, u64)>>,
    /// Boot sectors given by hand, by volume start: used where none is left.
    pub boots: Mutex<Vec<(u64, Vec<u8>)>>,
    /// Left for the end: after errors and slow reads, and a failing head's stretches.
    pub later: Mutex<Vec<(u64, u64)>>,
    pub slow: AtomicU64,
    pub head: AtomicU64,
    /// Parts of the range where something was found (`MAP` squares).
    pub hits: Mutex<Vec<bool>>,
    pub error: Mutex<Option<String>>,
    pub kept: Mutex<Kept>,
}

impl Job {
    pub fn new(deep: bool, from: u64, to: u64) -> Job {
        Job { deep, from, to, base: from, hits: Mutex::new(vec![false; MAP]), ..Job::default() }
    }

    fn hit(&self, at: u64) {
        let span = (self.to - self.from).max(1);
        let i = ((at.saturating_sub(self.from) as u128 * MAP as u128 / span as u128) as usize).min(MAP - 1);
        lock(&self.hits)[i] = true;
    }

    fn drain_bad(&self, src: &mut dyn ReadAt) {
        let b = src.take_bad();
        if !b.is_empty() {
            self.bad.fetch_add(b.iter().map(|x| x.1).sum(), Ordering::Relaxed);
            lock(&self.bad_at).extend(b);
        }
        let s = src.take_skipped();
        lock(&self.later).extend(s.ranges);
        self.slow.fetch_add(s.slow, Ordering::Relaxed);
        if let Some(p) = s.head {
            self.head.store(p, Ordering::Relaxed);
        }
    }

    fn known(&self, start: u64) -> bool {
        lock(&self.vols).iter().any(|v| v.start == start)
    }
}

/// Reports a file system read into the job; during a deep scan the byte
/// position stays the progress, the step goes into the phase only.
struct Step<'a>(&'a Job);

impl ntfs::Progress for Step<'_> {
    fn step(&mut self, done: u64, total: u64) -> bool {
        if !self.0.deep {
            self.0.total.store(total, Ordering::Relaxed);
            self.0.done.store(done, Ordering::Relaxed);
        }
        self.0.stop.load(Ordering::Relaxed)
    }
    fn store(&mut self) -> MutexGuard<'_, Store> {
        lock(&self.0.store)
    }
}

/// Bytes of the boot sector at `at` checked against what it points to (the MFT,
/// the FAT): a stale copy or a random match fails.
fn valid(src: &mut dyn ReadAt, start: u64, b: &[u8], fs: &str) -> io::Result<bool> {
    let mut x = [0u8; 4];
    Ok(match fs {
        "NTFS" => match ntfs::geo(start, b) {
            Some(g) => {
                src.read_at(g.mft, &mut x)?;
                &x == b"FILE" || {
                    src.read_at(g.mirror, &mut x)?;
                    &x == b"FILE"
                }
            }
            None => false,
        },
        _ => match fat::geo(start, b) {
            Some(_) if fs == "exFAT" => {
                let off = u32::from_le_bytes(b[0x50..0x54].try_into().unwrap()) as u64;
                src.read_at(start + (off << b[0x6C].min(12)), &mut x)?;
                x == [0xF8, 0xFF, 0xFF, 0xFF]
            }
            Some(_) => {
                let reserved = u16::from_le_bytes([b[0x0E], b[0x0F]]) as u64;
                let bps = u16::from_le_bytes([b[0x0B], b[0x0C]]) as u64;
                src.read_at(start + reserved * bps, &mut x)?;
                x[0] == b[0x15] && x[1] == 0xFF
            }
            None => false,
        },
    })
}

/// Where a volume starts if the boot sector at `at` is its backup copy.
fn backup_start(at: u64, b: &[u8], fs: &str, size: u64) -> Option<u64> {
    let bps = u16::from_le_bytes([b[0x0B], b[0x0C]]) as u64;
    match fs {
        // NTFS keeps it in the volume's last sector.
        "NTFS" => (at + bps).checked_sub(size),
        // FAT32 names its backup sector (6), exFAT has a 12-sector backup region.
        "FAT32" => at.checked_sub(u16::from_le_bytes([b[0x32], b[0x33]]) as u64 * bps).filter(|_| b[0x32] != 0),
        "exFAT" => at.checked_sub(12 << b[0x6C].min(12)),
        _ => None,
    }
}

/// A volume whose (backup) boot sector is at `at`.
pub fn detect(src: &mut dyn ReadAt, at: u64, b: &[u8]) -> io::Result<Option<Vol>> {
    // ext keeps no boot sector: its superblock (1 KiB in, copies in later groups) says where the volume starts.
    if let Some((fs, size, off)) = ext::superblock(b) {
        return Ok(at.checked_sub(off).filter(|s| s % 512 == 0).map(|start| Vol { fs, start, size, origin: if off == 1024 { Origin::Boot } else { Origin::Backup } }));
    }
    if let Some((fs, size)) = apfs::header(b) {
        return Ok(Some(Vol { fs, start: at, size, origin: Origin::Boot }));
    }
    // HFS+: its volume header is 1 KiB in.
    if let Some((fs, size)) = hfs::header(b) {
        return Ok(at.checked_sub(1024).map(|start| Vol { fs, start, size, origin: Origin::Boot }));
    }
    if let Some(size) = erofs::header(b) {
        return Ok(at.checked_sub(1024).map(|start| Vol { fs: "EROFS", start, size, origin: Origin::Boot }));
    }
    if let Some(size) = squashfs::header(b) {
        return Ok(Some(Vol { fs: "squashfs", start: at, size, origin: Origin::Boot }));
    }
    if let Some(size) = disk::xfs_header(b) {
        return Ok(Some(Vol { fs: "XFS", start: at, size, origin: Origin::Boot }));
    }
    if let Some((own, size)) = disk::btrfs_header(b) {
        return Ok(at.checked_sub(own).map(|start| Vol { fs: "Btrfs", start, size, origin: if own == 0x10000 { Origin::Boot } else { Origin::Backup } }));
    }
    if let Some(("BitLocker", size)) = disk::encrypted(b).filter(|e| e.1 > 0) {
        return Ok(Some(Vol { fs: "BitLocker", start: at, size, origin: Origin::Boot }));
    }
    let Some((fs, size)) = disk::boot_sector(b) else { return Ok(None) };
    if size == 0 {
        return Ok(None);
    }
    if valid(src, at, b, fs)? {
        return Ok(Some(Vol { fs, start: at, size, origin: Origin::Boot }));
    }
    if let Some(start) = backup_start(at, b, fs, size) {
        if valid(src, start, b, fs)? {
            return Ok(Some(Vol { fs, start, size, origin: Origin::Backup }));
        }
    }
    Ok(None)
}

/// A superblock inside a volume of the same file system (its UUID) is a copy,
/// not a volume of its own: ext's journal holds one per transaction that
/// changed the superblock, XFS one in every allocation group.
fn inner_copy(src: &mut dyn ReadAt, vols: &[Vol], v: &Vol, b: &[u8]) -> io::Result<bool> {
    // Where the superblock lies in the volume, where its UUID, and its magic.
    let (at, uuid, magic): (u64, usize, (usize, &[u8])) = match v.fs {
        fs if fs.starts_with("ext") => (1024, 0x68, (0x38, b"\x53\xEF")),
        "XFS" => (0, 32, (0, b"XFSB")),
        _ => return Ok(false),
    };
    let mut sb = [0u8; 512];
    for x in vols.iter().filter(|x| x.fs == v.fs && x.start < v.start && v.start < x.start + x.size) {
        src.read_at(x.start + at, &mut sb)?;
        if sb[uuid..uuid + 16] == b[uuid..uuid + 16] && sb[magic.0..].starts_with(magic.1) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A sector worth a closer look: a boot sector's (or EBR's) end mark, an ext,
/// XFS or Btrfs superblock's magic, a GPT header.
fn candidate(s: &[u8]) -> bool {
    s[510..512] == [0x55, 0xAA] || s[0x38..0x3A] == [0x53, 0xEF] || s.starts_with(b"EFI PART") || s.starts_with(b"XFSB") || &s[0x40..0x48] == b"_BHRfS_M" || hfs::header(s).is_some() || apfs::header(s).is_some()
}

/// A partition's volume from its first sector, or from a backup boot sector
/// where its file system keeps one.
fn detect_part(src: &mut dyn ReadAt, start: u64, len: u64) -> io::Result<Option<(Vol, Vec<u8>)>> {
    let mut b = vec![0u8; 512];
    src.read_at(start, &mut b)?;
    // Encrypted: listed, so it shows why nothing in it is read.
    if let Some((fs, size)) = disk::encrypted(&b) {
        let size = if size > 0 && size <= len { size } else { len };
        return Ok(Some((Vol { fs, start, size, origin: Origin::Boot }, b)));
    }
    if let Some(v) = detect(src, start, &b)?.filter(|v| v.start == start) {
        return Ok(Some((v, b)));
    }
    let ends = [len.saturating_sub(512), len.saturating_sub(4096)];
    // ext: the superblock, then its first copies for 1, 2 and 4 KiB blocks.
    let ext = [1024, 8193 * 1024, 16384 * 2048, 32768 * 4096];
    // Btrfs: the superblock 64 KiB in, its first mirror at 64 MiB.
    let btrfs = [0x10000, 0x400_0000];
    for off in ends.into_iter().chain([6 * 512, 12 * 512, 12 * 4096]).chain(ext).chain(btrfs).filter(|&o| o > 0 && o < len) {
        src.read_at(start + off, &mut b)?;
        if let Some(v) = detect(src, start + off, &b)?.filter(|v| v.start == start) {
            // The primary ext or Btrfs superblock is not a backup: only a copy is.
            let origin = if v.fs.starts_with("ext") || v.fs.starts_with("HFS") || matches!(v.fs, "Btrfs" | "EROFS") { v.origin } else { Origin::Backup };
            return Ok(Some((Vol { origin, ..v }, b)));
        }
    }
    Ok(None)
}

/// The volume's folder in the store; the volume is listed as found.
fn vol_node(job: &Job, v: &Vol) -> u32 {
    let fmt = sc_api::host().fmt_size;
    *lock(&job.phase) = trf("rec_reading", &[v.fs, &fmt(v.start)]);
    // A second file system at a known start: the one there before a format.
    let key = if job.known(v.start) { "rec_vol_earlier" } else { "rec_vol_node" };
    lock(&job.vols).push(v.clone());
    job.hit(v.start);
    let name = trf(key, &[&fmt(v.start), v.fs, &fmt(v.size)]);
    let node = lock(&job.store).folder(0, &name);
    lock(&job.nodes).push((v.start, node));
    node
}

/// What reading a volume leaves for the deep scan.
enum Read {
    Ntfs(ntfs::Geo, u32, ntfs::Mft),
    Fat(fat::Walk),
    Ext(ext::Walk),
    /// HFS+, XFS and Btrfs: nothing left for the deep scan.
    Done,
    Apfs(apfs::Walk),
}

/// Reads a volume's file system into the store, under a folder of its own.
fn read_volume(job: &Job, src: &mut dyn ReadAt, v: &Vol, boot: &[u8]) -> io::Result<Option<Read>> {
    let node = vol_node(job, v);
    let r = if v.fs.starts_with("ext") {
        match ext::geo(v.start, boot) {
            Some(g) => Some(Read::Ext(ext::scan(src, g, node, tr("rec_lost_files"), &mut Step(job))?)),
            None => None,
        }
    } else if v.fs == "APFS" {
        match apfs::geo(v.start, boot) {
            Some(g) => Some(Read::Apfs(apfs::scan(src, g, node, tr("rec_lost_files"), &mut Step(job))?)),
            None => None,
        }
    } else if v.fs.starts_with("HFS") {
        match hfs::geo(v.start, boot) {
            Some(g) => {
                hfs::scan(src, &g, node, tr("rec_lost_files"), &mut Step(job))?;
                Some(Read::Done)
            }
            None => None,
        }
    } else if v.fs == "Btrfs" {
        // The boot sector passed is the volume's first; the superblock is 64 KiB in.
        let mut sb = vec![0u8; 4096];
        src.read_at(v.start + 0x10000, &mut sb)?;
        match btrfs::geo(v.start, &sb) {
            Some(g) => {
                btrfs::scan(src, &g, node, tr("rec_lost_files"), &mut Step(job))?;
                Some(Read::Done)
            }
            None => None,
        }
    } else if v.fs == "EROFS" {
        erofs::scan(src, v.start, node, &mut Step(job))?;
        Some(Read::Done)
    } else if v.fs == "squashfs" {
        squashfs::scan(src, v.start, node, &mut Step(job))?;
        Some(Read::Done)
    } else if v.fs == "XFS" {
        match xfs::geo(v.start, boot) {
            Some(g) => {
                xfs::scan(src, &g, node, tr("rec_lost_files"), &mut Step(job))?;
                Some(Read::Done)
            }
            None => None,
        }
    } else if v.fs == "NTFS" {
        match ntfs::geo(v.start, boot) {
            Some(g) => {
                let mut m = ntfs::scan(src, &g, node, tr("rec_lost_files"), &mut Step(job))?;
                m.extents.extend(shadows(job, src, &g, node)?);
                Some(Read::Ntfs(g, node, m))
            }
            None => None,
        }
    } else {
        match fat::geo(v.start, boot) {
            Some(g) => Some(Read::Fat(fat::scan(src, g, node, &mut Step(job))?)),
            None => None,
        }
    };
    job.drain_bad(src);
    Ok(r)
}

/// The volume's shadow copies, each under a folder of its own in the volume's:
/// its MFT read through the snapshot, its files' runs put where the data is now.
/// Returns where the stores keep blocks.
fn shadows(job: &Job, src: &mut dyn ReadAt, g: &ntfs::Geo, node: u32) -> io::Result<Vec<(u64, u64)>> {
    let Some(sh) = crate::vss::read(src, g.base)? else { return Ok(Vec::new()) };
    for snap in 0..sh.len() {
        if job.stop.load(Ordering::Relaxed) {
            break;
        }
        let when = sh.created[snap].map_or_else(|| (snap + 1).to_string(), crate::disk::local_time);
        let top = lock(&job.store).folder(node, &trf("rec_shadow", &[&when]));
        let first = lock(&job.store).e.len();
        ntfs::scan(&mut crate::vss::View { src: &mut *src, shadows: &sh, snap }, g, top, tr("rec_lost_files"), &mut Step(job))?;
        let mut s = lock(&job.store);
        for e in &mut s.e[first..] {
            if let Data::Runs(r) | Data::Lznt1 { runs: r, .. } = &mut e.data {
                *r = sh.runs(snap, r);
            }
        }
    }
    Ok(sh.kept())
}

/// An NTFS boot sector for a volume whose own is gone, from what is known of it:
/// its size, cluster size (up to 64 KiB) and where its MFT starts (bytes into
/// the volume, a whole cluster). 1 KiB records.
pub fn manual_boot(size: u64, cluster: u64, mft: u64) -> Option<Vec<u8>> {
    if !cluster.is_power_of_two() || !(512..=65536).contains(&cluster) || !mft.is_multiple_of(cluster) || mft >= size || size < 1 << 20 {
        return None;
    }
    let mut b = vec![0u8; 512];
    b[3..11].copy_from_slice(b"NTFS    ");
    b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
    b[0x0D] = (cluster / 512) as u8;
    b[0x28..0x30].copy_from_slice(&(size / 512 - 1).to_le_bytes());
    b[0x30..0x38].copy_from_slice(&(mft / cluster).to_le_bytes());
    b[0x38..0x40].copy_from_slice(&(mft / cluster).to_le_bytes());
    b[0x40] = 0xF6;
    b[0x44] = 1;
    b[510] = 0x55;
    b[511] = 0xAA;
    Some(b)
}

/// A carved find's data: in one piece, or in two around a foreign stretch.
fn carved_runs(start: u64, len: u64, gap: Option<(u64, u64)>) -> Data {
    Data::Runs(match gap {
        Some((a, g)) if a < len => vec![Run { pos: 0, at: Some(start), len: a }, Run { pos: a, at: Some(start + a + g), len: len - a }],
        _ => vec![Run { pos: 0, at: Some(start), len }],
    })
}

/// A logical volume in pieces: its file system read through the pieces, its
/// finds' runs then turned into the disk's. It is listed at its first piece.
fn lv_pieces(job: &Job, src: &mut dyn ReadAt, map: &crate::lvm::Map) -> io::Result<bool> {
    let mut view = crate::lvm::View { src, map };
    let Some((v, boot)) = detect_part(&mut view, 0, map.len())? else { return Ok(false) };
    let first = lock(&job.store).e.len();
    let (vols, nodes) = (lock(&job.vols).len(), lock(&job.nodes).len());
    let read = read_volume(job, &mut view, &v, &boot)?.is_some();
    let at = map.0[0].2;
    if let Some(x) = lock(&job.vols).get_mut(vols) {
        x.start = at;
    }
    if let Some(x) = lock(&job.nodes).get_mut(nodes) {
        x.0 = at;
    }
    let mut s = lock(&job.store);
    for e in &mut s.e[first..] {
        if let Data::Runs(r) | Data::Lznt1 { runs: r, .. } = &mut e.data {
            *r = map.runs(r);
        }
    }
    Ok(read)
}

/// Quick scan of the partitions (start, length) given.
pub fn quick(job: &Job, src: &mut dyn ReadAt, parts: &[(u64, u64)]) -> io::Result<()> {
    let mut any = false;
    let mut ldm_read = false;
    for &(start, len) in parts {
        if job.stop.load(Ordering::Relaxed) {
            break;
        }
        let given = lock(&job.boots).iter().find(|b| b.0 == start).map(|b| b.1.clone());
        let found = match (detect_part(src, start, len)?, given) {
            (Some(x), _) => Some(x),
            (None, Some(boot)) => disk::boot_sector(&boot).map(|(fs, _)| (Vol { fs, start, size: len, origin: Origin::Manual }, boot)),
            (None, None) => None,
        };
        // An LVM physical volume, or a dynamic disk's (LDM) partition: the file
        // systems of their volumes. The dynamic disk's are read only once.
        let found: Vec<(Vol, Vec<u8>)> = match found {
            Some(x) => vec![x],
            None => {
                let mut v = Vec::new();
                let mut inner: Vec<(u64, u64)> = Vec::new();
                for (_, map) in crate::lvm::volumes(src, start)? {
                    match map.0[..] {
                        [(_, l, s)] => inner.push((s, l)),
                        _ => any |= lv_pieces(job, src, &map)?,
                    }
                }
                if inner.is_empty() && !ldm_read {
                    ldm_read = true;
                    for map in crate::ldm::volumes(src, parts)? {
                        match map.0[..] {
                            [(_, l, s)] => inner.push((s, l)),
                            _ => any |= lv_pieces(job, src, &map)?,
                        }
                    }
                }
                for (s, l) in inner {
                    v.extend(detect_part(src, s, l)?);
                }
                v
            }
        };
        for (v, boot) in found {
            any |= read_volume(job, src, &v, &boot)?.is_some();
        }
    }
    if job.stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    if !any && lock(&job.vols).iter().any(|v| disk::ENCRYPTED.contains(&v.fs)) {
        *lock(&job.error) = Some(tr("rec_encrypted").into());
    } else if !any {
        *lock(&job.error) = Some(tr("rec_no_fs").into());
    } else if lock(&job.store).deleted == 0 {
        // A formatted drive's new file system holds nothing deleted; what was there before only a deep scan finds.
        *lock(&job.error) = Some(tr("rec_try_deep").into());
    }
    Ok(())
}

/// A zero run joins the last one it continues (a run cut by the chunk edge);
/// one shorter than 64 KiB is dropped once it can grow no more.
fn add_zeros(zs: &mut Vec<(u64, u64)>, a: u64, b: u64) {
    if let Some(l) = zs.last_mut().filter(|l| l.1 == a) {
        l.1 = b;
        return;
    }
    if zs.last().is_some_and(|l| l.1 - l.0 < 64 << 10) {
        zs.pop();
    }
    zs.push((a, b));
}

/// Cluster sizes, the most common first.
const CLUSTERS: [u64; 8] = [4096, 512, 1024, 2048, 8192, 16384, 32768, 65536];

/// What a file of this name starts with (offset, bytes): a stray record's first
/// cluster checked against it tells the cluster size its runs count in.
fn magic(name: &str) -> Option<(usize, &'static [u8])> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "jpg" | "jpeg" => (0, b"\xFF\xD8\xFF"),
        "png" => (0, b"\x89PNG"),
        "gif" => (0, b"GIF8"),
        "pdf" => (0, b"%PDF"),
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "jar" | "apk" | "epub" => (0, b"PK\x03\x04"),
        "7z" => (0, b"7z\xBC\xAF"),
        "rar" => (0, b"Rar!"),
        "exe" | "dll" => (0, b"MZ"),
        "doc" | "xls" | "ppt" | "msi" => (0, b"\xD0\xCF\x11\xE0"),
        "mp4" | "mov" | "m4a" | "heic" => (4, b"ftyp"),
        "mp3" => (0, b"ID3"),
        _ => return None,
    })
}

/// Stray MFT records of one assumed volume. Their runs stay in clusters until
/// the cluster size is told: a format may have changed it.
struct Lost {
    base: u64,
    size: u64,
    rec: u64,
    bps: u64,
    cluster: Option<u64>,
    /// Records whose first cluster starts as their name says, per `CLUSTERS` entry.
    votes: [u32; 8],
    pending: Vec<ntfs::Rec>,
    b: Option<ntfs::Builder>,
}

/// Records kept before the cluster size is settled on what votes there are.
const PENDING: usize = 4096;

/// NTFS folders without their record: (volume start, volume folder, [(record, sequence, entry)]).
type Held = (u64, u32, Vec<(u64, u16, u32)>);

/// The deep scan's view of each chunk.
struct Deep<'a> {
    job: &'a Job,
    /// MFT extents of the volumes read: their records are not lost ones.
    mft: Vec<(u64, u64)>,
    /// Stray records, by assumed volume start.
    lost: HashMap<u64, Lost>,
    /// NTFS volumes read so far, for stray records, and their cluster bitmaps.
    geos: Vec<ntfs::Geo>,
    bitmaps: Vec<(u64, u64, Vec<u8>)>,
    fats: Vec<fat::Walk>,
    exts: Vec<ext::Walk>,
    /// Folders found by their own entries.
    orphans: fat::Orphans,
    ext_dirs: Vec<(u64, u32, u32)>,
    /// NTFS folders without their record: (volume start, volume folder, [(record, entry)]).
    held: Vec<Held>,
    /// Names from index blocks, by volume start: (record, sequence) → (parent, name).
    names: HashMap<u64, ntfs::Names>,
    table: Vec<(u64, u64)>,
    /// Reading what was left for later: the pass's position stays the progress.
    rescue: bool,
    /// Where a FAT starts (FAT32: true): two of them rebuild a lost boot sector.
    fat_heads: Vec<(u64, bool)>,
    /// APFS containers read, and file-system tree leaves seen: old ones hold deleted files.
    apfs: Vec<apfs::Walk>,
    apfs_leaves: Vec<u64>,
    /// The text fragment searched, its matching state, where the last chunk ended
    /// and where the last text found ends.
    /// One per text fragment (the user's text split at ';').
    fuzzy: Vec<(fuzzy::Fuzzy, fuzzy::State, fuzzy::State)>,
    /// Carved finds seen, by `Meta::same`: a second copy elsewhere is no new find.
    seen: std::collections::HashSet<u64>,
    next: u64,
    text_end: u64,
}

impl Deep<'_> {
    /// Texts holding the fragment: each once, from the nearest non-text byte to
    /// the next, under its best distance.
    fn text(&mut self, src: &mut dyn ReadAt, at: u64, data: &[u8]) -> io::Result<()> {
        if self.fuzzy.is_empty() {
            return Ok(());
        }
        let fresh = at != self.next;
        self.next = at + data.len() as u64;
        let mut hits = Vec::new();
        for (f, s8, s16) in &mut self.fuzzy {
            if fresh {
                (*s8, *s16) = (fuzzy::State::new(&f.utf8), fuzzy::State::new(&f.utf16));
            }
            fuzzy::scan(f, data, s8, s16, &mut hits);
        }
        hits.sort_unstable_by_key(|h| h.0);
        for (off, _, wide) in hits {
            let here = at + off as u64;
            if here < self.text_end {
                continue;
            }
            let (start, end) = fuzzy::extent(src, here, wide, self.job.from, self.job.to)?;
            self.text_end = end.max(here + 1);
            let mut b = vec![0u8; (end - start) as usize];
            src.read_at(start, &mut b)?;
            // Each fragment's best distance in the text; found when within its own limit.
            let found: Vec<u32> = self.fuzzy.iter().map(|(f, ..)| (fuzzy::best(f, &b, wide), f.utf8.k)).filter(|&(d, k)| d <= k).map(|x| x.0).collect();
            let mut s = lock(&self.job.store);
            let root = s.folder(0, tr("rec_texts"));
            let parent = if self.fuzzy.len() == 1 {
                s.folder(root, &trf("rec_text_dist", &[&found.first().copied().unwrap_or(0).to_string()]))
            } else {
                let held = s.folder(root, &trf("rec_text_of", &[&found.len().to_string(), &self.fuzzy.len().to_string()]));
                s.folder(held, &trf("rec_text_dist", &[&found.iter().sum::<u32>().to_string()]))
            };
            let n = s.kids[parent as usize].len() + 1;
            let len = end - start;
            s.add(Entry { name: format!("{n:06}.txt"), parent, dir: false, deleted: true, size: len, modified: None, state: State::Carved, data: Data::Runs(vec![Run { pos: 0, at: Some(start), len }]) });
            drop(s);
            self.job.hit(start);
        }
        Ok(())
    }

    /// FAT volumes with no boot sector left: two equal FAT copies in a row, outside
    /// the volumes read, give one rebuilt.
    fn fat_boots(&mut self, src: &mut dyn ReadAt) -> io::Result<()> {
        let heads = std::mem::take(&mut self.fat_heads);
        let inside = |at: u64| lock(&self.job.vols).iter().any(|v| v.start <= at && at < v.start + v.size);
        let mut k = 0;
        while k + 1 < heads.len() {
            let ((a, fa), (b, fb)) = (heads[k], heads[k + 1]);
            let len = b - a;
            let fits = fa == fb && len >= 512 && len <= if fa { 1 << 30 } else { 128 << 10 };
            let (mut x, mut y) = (vec![0u8; 4096.min(len as usize)], vec![0u8; 4096.min(len as usize)]);
            if fits && !inside(a) {
                src.read_at(a, &mut x)?;
                src.read_at(b, &mut y)?;
            }
            if fits && !inside(a) && x == y {
                if let Some((start, boot)) = fat::rebuild_boot(src, a, b, fa, self.job.base, self.job.to)? {
                    let size = disk::boot_sector(&boot).map_or(0, |v| v.1);
                    let v = Vol { fs: if fa { "FAT32" } else { "FAT16" }, start, size, origin: Origin::Rebuilt };
                    if let Some(r) = read_volume(self.job, src, &v, &boot)? {
                        self.keep(r);
                    }
                    k += 2;
                    continue;
                }
            }
            k += 1;
        }
        Ok(())
    }

    fn keep(&mut self, r: Read) {
        match r {
            Read::Ntfs(g, node, m) => {
                self.mft.extend(m.extents);
                merge(&mut self.mft);
                self.geos.push(g);
                if let Some(bm) = m.bitmap {
                    self.bitmaps.push((g.base, g.cluster, bm));
                }
                self.held.push((g.base, node, m.held));
            }
            Read::Fat(w) => self.fats.push(w),
            Read::Ext(w) => self.exts.push(w),
            Read::Done => {}
            Read::Apfs(w) => self.apfs.push(w),
        }
    }

    /// The volume a stray MFT record at `at` belongs to: (start, size) of the NTFS
    /// volume around it, else of a partition around it, else of the range.
    fn span(&self, at: u64) -> (u64, u64) {
        if let Some(g) = self.geos.iter().rev().find(|g| g.base <= at && at < g.base + g.size) {
            return (g.base, g.size);
        }
        self.table.iter().rev().find(|p| p.0 <= at && at < p.0 + p.1).copied().unwrap_or((self.job.from, self.job.to - self.job.from))
    }

    /// A volume told by its `$MFT` record at `at`: the MFT's first cluster puts
    /// the volume's start that many clusters before it. The same records 0-3 are
    /// also in the mirror, whose cluster record 1 gives: of both readings the one
    /// whose other copy is where it says wins. A start where a volume or partition
    /// is known wins; a volume already read gives none.
    fn mft_volume(&self, src: &mut dyn ReadAt, at: u64, rec: &[u8]) -> io::Result<Option<ntfs::Geo>> {
        let probe = ntfs::Geo { base: 0, size: self.job.to, bps: 512, cluster: 1, rec: rec.len() as u64, mft: 0, mirror: 0 };
        let parsed = |b: &[u8], no: u64, name: &str| {
            let mut b = b.to_vec();
            let r = ntfs::fixup(&mut b, 512).then(|| ntfs::parse(&b, &probe)).flatten()?;
            (r.no == no && r.name.as_ref()?.0 == name).then_some(r.runs.first()?.at?)
        };
        let Some(lcn) = parsed(rec, 0, "$MFT") else { return Ok(None) };
        let mut next = vec![0u8; rec.len()];
        src.read_at(at + rec.len() as u64, &mut next)?;
        let mlcn = parsed(&next, 1, "$MFTMirr");
        let mut cands = Vec::new();
        for c in CLUSTERS {
            // (start, MFT, mirror): `at` is the MFT's start, or the mirror's.
            let mut push = |here: u64, other: Option<u64>| {
                let Some(base) = here.checked_mul(c).and_then(|o| at.checked_sub(o)).filter(|&b| b >= self.job.from && b % 512 == 0) else { return };
                let (mft, mirror) = (base + lcn * c, other.map_or(at, |o| base + o * c));
                cands.push(ntfs::Geo { base, size: self.job.to - base, bps: 512, cluster: c, rec: rec.len() as u64, mft, mirror });
            };
            push(lcn, mlcn);
            if let Some(m) = mlcn.filter(|&m| m != lcn) {
                push(m, None);
            }
        }
        if cands.iter().any(|g| self.geos.iter().any(|k| k.base == g.base && k.cluster == g.cluster)) {
            return Ok(None);
        }
        // How well the other copy agrees: a FILE record where the other reading puts it.
        let mut score = Vec::with_capacity(cands.len());
        for g in &cands {
            let other = if g.mft == at { g.mirror } else { g.mft };
            let mut n = 0;
            if (other + 4 * g.rec <= at || other >= at + 4 * g.rec) && other < self.job.to {
                for k in 0..4u64 {
                    let mut b = [0u8; 0x30];
                    src.read_at(other + k * g.rec, &mut b)?;
                    n += (&b[..4] == b"FILE" && u32::from_le_bytes(b[0x2C..0x30].try_into().unwrap()) as u64 == k) as u32;
                }
            }
            let known = self.job.known(g.base) || self.table.iter().any(|p| p.0 == g.base);
            score.push((known, n, !self.job.known(g.base)));
        }
        let Some(k) = (0..cands.len()).max_by_key(|&k| (score[k].0, score[k].1, score[k].2, std::cmp::Reverse(k))).filter(|&k| score[k].0 || score[k].2) else { return Ok(None) };
        let g = cands[k];
        // The size: the partition's or the read volume's there, else up to the range's end.
        let size = self.table.iter().find(|p| p.0 == g.base).map(|p| p.1).or_else(|| lock(&self.job.vols).iter().find(|v| v.start == g.base).map(|v| v.size)).unwrap_or(g.size);
        Ok(Some(ntfs::Geo { size, ..g }))
    }

    fn stray(&mut self, src: &mut dyn ReadAt, at: u64, rec: &mut [u8]) -> io::Result<()> {
        if let Some(g) = self.mft_volume(src, at, rec)? {
            let node = vol_node(self.job, &Vol { fs: "NTFS", start: g.base, size: g.size, origin: Origin::Mft });
            let m = ntfs::scan(src, &g, node, tr("rec_lost_files"), &mut Step(self.job))?;
            self.keep(Read::Ntfs(g, node, m));
            *lock(&self.job.phase) = String::new();
            return Ok(());
        }
        // The sector size: the update sequence has one check per sector.
        let cnt = u16::from_le_bytes([rec[6], rec[7]]) as usize;
        let bps = Some(rec.len() / cnt.saturating_sub(1).max(1)).filter(|b| matches!(b, 512 | 1024 | 2048 | 4096)).unwrap_or(512) as u64;
        if !ntfs::fixup(rec, bps as usize) {
            return Ok(());
        }
        let (base, size) = self.span(at);
        let probe = ntfs::Geo { base: 0, size, bps, cluster: 1, rec: rec.len() as u64, mft: 0, mirror: 0 };
        let Some(r) = ntfs::parse(rec, &probe) else { return Ok(()) };
        let l = self.lost.entry(base).or_insert_with(|| Lost { base, size, rec: rec.len() as u64, bps, cluster: None, votes: [0; 8], pending: Vec::new(), b: None });
        if l.cluster.is_some() {
            self.put(base, r);
        } else {
            vote(src, l, &r, self.job.to)?;
            l.pending.push(r);
            let mut v = l.votes;
            v.sort_unstable();
            if (v[7] >= 3 && v[7] >= 2 * v[6]) || l.pending.len() >= PENDING {
                self.settle(base);
            }
        }
        self.job.hit(at);
        Ok(())
    }

    /// The cluster size of a volume's strays: the most voted, else the volume's read there, else 4 KiB.
    fn settle(&mut self, base: u64) {
        let Some(l) = self.lost.get_mut(&base) else { return };
        let best = (0..8).max_by_key(|&k| (l.votes[k], std::cmp::Reverse(k))).filter(|&k| l.votes[k] > 0);
        l.cluster = Some(best.map(|k| CLUSTERS[k]).or_else(|| self.geos.iter().find(|g| g.base == base).map(|g| g.cluster)).unwrap_or(4096));
        for r in std::mem::take(&mut l.pending) {
            self.put(base, r);
        }
    }

    fn put(&mut self, base: u64, mut r: ntfs::Rec) {
        let Some(l) = self.lost.get_mut(&base) else { return };
        let mut s = lock(&self.job.store);
        let b = l.b.get_or_insert_with(|| {
            let g = ntfs::Geo { base, size: l.size, bps: l.bps, cluster: l.cluster.unwrap_or(4096), rec: l.rec, mft: base, mirror: base };
            let name = trf("rec_lost_mft", &[&(sc_api::host().fmt_size)(base)]);
            let mut b = ntfs::Builder::new(g, s.folder(0, &name));
            b.stale = true;
            if let Some((_, c, bm)) = self.bitmaps.iter().find(|x| x.0 == base) {
                (b.bitmap, b.bm_cluster) = (Some(bm.clone()), *c);
            }
            b
        });
        ntfs::place(&mut r, &ntfs::Geo { base, size: l.size, bps: l.bps, cluster: l.cluster.unwrap_or(4096), rec: l.rec, mft: base, mirror: base });
        b.add(r, &mut s);
    }
}

impl Deep<'_> {
    /// An index block at `at` (`data`: from there to the chunk's end): its names
    /// go to the volume around it.
    fn index(&mut self, src: &mut dyn ReadAt, at: u64, data: &[u8]) -> io::Result<()> {
        let cnt = u16::from_le_bytes([data[6], data[7]]) as usize;
        // One update-sequence check per sector: the block's size tells the sector size.
        let (bps, size) = match cnt {
            2 => (4096, 4096),
            3..=129 => (512, (cnt - 1) * 512),
            _ => return Ok(()),
        };
        let mut b = vec![0u8; size];
        let have = data.len().min(size);
        b[..have].copy_from_slice(&data[..have]);
        if have < size {
            src.read_at(at + have as u64, &mut b[have..])?;
        }
        let base = self.span(at).0;
        let names = self.names.entry(base).or_default();
        for (rec, seq, parent, name) in ntfs::indx(&mut b, bps) {
            names.entry((rec, seq)).or_insert((parent, name));
        }
        Ok(())
    }
}

/// Sorts stretches (start, length) and joins the touching ones.
fn merge(v: &mut Vec<(u64, u64)>) {
    v.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(v.len());
    for &(a, l) in v.iter() {
        match out.last_mut() {
            Some(p) if a <= p.0 + p.1 => p.1 = p.1.max(a + l - p.0),
            _ => out.push((a, l)),
        }
    }
    *v = out;
}

/// Whether `at` is in one of the merged stretches.
fn covered(v: &[(u64, u64)], at: u64) -> bool {
    let i = v.partition_point(|x| x.0 <= at);
    i > 0 && at < v[i - 1].0 + v[i - 1].1
}

/// Counts the cluster sizes under which a record's first cluster starts as its name says.
fn vote(src: &mut dyn ReadAt, l: &mut Lost, r: &ntfs::Rec, to: u64) -> io::Result<()> {
    let Some((off, m)) = r.name.as_ref().and_then(|n| magic(&n.0)) else { return Ok(()) };
    let Some(lcn) = r.runs.first().filter(|x| x.pos == 0).and_then(|x| x.at) else { return Ok(()) };
    let mut b = [0u8; 16];
    for (k, c) in CLUSTERS.into_iter().enumerate() {
        let at = l.base + lcn * c + off as u64;
        if at + m.len() as u64 <= to {
            src.read_at(at, &mut b[..m.len()])?;
            l.votes[k] += (&b[..m.len()] == m) as u32;
        }
    }
    Ok(())
}

impl Sink for Deep<'_> {
    fn progress(&mut self, done: u64) -> bool {
        if !self.rescue {
            self.job.done.store(done - self.job.from, Ordering::Relaxed);
        }
        self.job.stop.load(Ordering::Relaxed)
    }

    fn chunk(&mut self, src: &mut dyn ReadAt, at: u64, data: &[u8]) -> io::Result<()> {
        self.job.drain_bad(src);
        self.text(src, at, data)?;
        let mut zero = 0;
        let (mut runs, mut run) = (Vec::new(), None);
        for off in (0..data.len().saturating_sub(511)).step_by(512) {
            let s = &data[off..off + 512];
            let here = at + off as u64;
            if s.iter().all(|&b| b == 0) {
                zero += 1;
                run.get_or_insert(here);
                continue;
            }
            if let Some(a) = run.take() {
                runs.push((a, here));
            }
            if candidate(s) {
                if let Some(v) = detect(src, here, s)? {
                    let vols = lock(&self.job.vols).clone();
                    if !self.job.known(v.start) && !inner_copy(src, &vols, &v, s)? && v.start >= self.job.from && v.start + v.size <= self.job.to + 4096 {
                        // The boot sector at the volume's start, or its backup: the first one is what the parsers read.
                        let mut boot = vec![0u8; 512];
                        boot.copy_from_slice(s);
                        if let Some(r) = read_volume(self.job, src, &v, &boot)? {
                            self.keep(r);
                        }
                        *lock(&self.job.phase) = String::new();
                    }
                }
            }
            if apfs::fs_leaf(s) {
                self.apfs_leaves.push(here);
            }
            if let Some(k) = fat::fat_head(s) {
                self.fat_heads.push((here, k));
            }
            if let Some((own, parent)) = fat::dot_dir(s) {
                self.orphans.fat.push((here, own, parent));
            } else if let Some((own, parent)) = ext::dot_dir(s) {
                self.ext_dirs.push((here, own, parent));
            } else if fat::exfat_set(&data[off..]) {
                self.orphans.exfat.push(here);
            } else if &s[..4] == b"INDX" {
                self.index(src, here, &data[off..])?;
            } else if fat::dir_piece(s) {
                self.orphans.pieces.push(here);
            }
            if &s[..4] == b"FILE" && !covered(&self.mft, here) {
                let size = u32::from_le_bytes(s[0x1C..0x20].try_into().unwrap()) as usize;
                if matches!(size, 1024 | 4096) {
                    let mut rec = vec![0u8; size];
                    let have = (data.len() - off).min(size);
                    rec[..have].copy_from_slice(&data[off..off + have]);
                    if have < size {
                        src.read_at(here + have as u64, &mut rec[have..])?;
                    }
                    self.stray(src, here, &mut rec)?;
                }
            }
        }
        self.job.zero.fetch_add(zero, Ordering::Relaxed);
        if let Some(a) = run {
            runs.push((a, at + data.len() as u64 / 512 * 512));
        }
        let mut zs = lock(&self.job.zeros);
        for (a, b) in runs {
            add_zeros(&mut zs, a, b);
        }
        Ok(())
    }

    fn found(&mut self, ext: &'static str, start: u64, len: u64, meta: crate::meta::Meta) -> bool {
        let mut s = lock(&self.job.store);
        if s.known(start) {
            return false;
        }
        if meta.same != 0 && !self.seen.insert(meta.same) {
            return false;
        }
        let root = s.folder(0, tr("rec_carved"));
        let parent = s.folder(root, ext);
        let n = s.kids[parent as usize].len() + 1;
        let name = match meta.name {
            Some(t) => format!("{n:06} {t}.{ext}"),
            None => format!("{n:06}.{ext}"),
        };
        s.add(Entry { name, parent, dir: false, deleted: true, size: len, modified: meta.time, state: match meta.checked {
            Some(false) => State::Broken,
            Some(true) => State::Checked,
            None => State::Carved,
        }, data: carved_runs(start, len, meta.gap) });
        drop(s);
        self.job.hit(start);
        true
    }
}

/// Deep scan of the job's range; `table`: the partition table's (start, length).
pub fn deep(job: &Job, src: &mut dyn ReadAt, want: &[bool], table: &[(u64, u64)]) -> io::Result<()> {
    job.total.store(job.to - job.from, Ordering::Relaxed);
    let k = std::mem::take(&mut *lock(&job.kept));
    let mut d = Deep {
        job,
        mft: Vec::new(),
        lost: HashMap::new(),
        geos: Vec::new(),
        bitmaps: Vec::new(),
        fats: k.fats,
        exts: k.exts,
        orphans: k.orphans,
        ext_dirs: k.ext_dirs,
        held: Vec::new(),
        names: HashMap::new(),
        table: table.to_vec(),
        rescue: false,
        fat_heads: k.fat_heads,
        apfs: Vec::new(),
        apfs_leaves: Vec::new(),
        fuzzy: job
            .text
            .split(';')
            .filter_map(fuzzy::Fuzzy::new)
            .map(|f| {
                let (a, b) = (fuzzy::State::new(&f.utf8), fuzzy::State::new(&f.utf16));
                (f, a, b)
            })
            .collect(),
        next: 0,
        seen: k.seen,
        text_end: 0,
    };
    // The partitions the table knows first: their folders show at once, not when
    // the pass reaches them; the pass then skips them as known.
    for &(start, len) in table.iter().filter(|p| p.0 >= job.from && p.0 + p.1 <= job.to) {
        if job.stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some((v, boot)) = detect_part(src, start, len)? {
            if job.known(v.start) {
                continue;
            }
            if let Some(r) = read_volume(job, src, &v, &boot)? {
                d.keep(r);
            }
        }
    }
    *lock(&job.phase) = String::new();
    src.jumping(true);
    let r = carve::carve(src, job.from, job.to, want, &mut d);
    src.jumping(false);
    job.drain_bad(src);
    // What was left for later: read now, the last stretch first (from the far
    // side of a damaged zone towards it).
    let mut later = std::mem::take(&mut *lock(&job.later));
    later.sort_unstable();
    d.rescue = true;
    while r.is_ok() && !job.stop.load(Ordering::Relaxed) {
        let Some((a, b)) = later.pop() else { break };
        *lock(&job.phase) = trf("rec_rescue", &[&sc_api::fmt_size(a), &later.len().to_string()]);
        carve::carve(src, a.max(job.from), b.min(job.to), want, &mut d)?;
        job.drain_bad(src);
    }
    lock(&job.later).extend(later);
    let bases: Vec<u64> = d.lost.iter().filter(|l| l.1.cluster.is_none()).map(|l| *l.0).collect();
    for base in bases {
        d.settle(base);
    }
    for (base, l) in d.lost.drain() {
        if let Some(b) = l.b {
            let node = b.node();
            let held = b.finish(&mut lock(&job.store), tr("rec_lost_files"));
            d.held.push((base, node, held));
        }
    }
    let mut s = lock(&job.store);
    for (base, node, list) in &d.held {
        if let Some(names) = d.names.get(base) {
            ntfs::name_held(&mut s, *node, list, names);
        }
    }
    drop(s);
    if r.is_err() || job.stop.load(Ordering::Relaxed) {
        *lock(&job.kept) = Kept { fats: d.fats, exts: d.exts, orphans: d.orphans, ext_dirs: d.ext_dirs, fat_heads: d.fat_heads, seen: d.seen };
        return r;
    }
    d.fat_boots(src)?;
    for w in &d.apfs {
        let end = w.g.base + w.g.bs * w.g.blocks;
        let mine: Vec<u64> = d.apfs_leaves.iter().copied().filter(|&a| a >= w.g.base && a < end).collect();
        apfs::stale(src, w, &mine, tr("rec_lost_files"), &mut lock(&job.store))?;
    }
    // Folders no file system read reached: after a format, the earlier tree.
    *lock(&job.phase) = tr("rec_rebuild").into();
    let fmt = sc_api::host().fmt_size;
    let earlier = |fs: &str, at: u64| lock(&job.store).folder(0, &trf("rec_earlier", &[&fmt(at), fs]));
    fat::rebuild(src, &d.orphans, &d.fats, job.base, tr("rec_lost_files"), &mut Step(job), &mut |fs, at| earlier(fs, at))?;
    for w in &d.exts {
        ext::rebuild(src, w, &d.ext_dirs, tr("rec_lost_files"), &mut Step(job), &mut || earlier(w.name, w.base))?;
    }
    *lock(&job.phase) = String::new();
    let (zero, all) = (job.zero.load(Ordering::Relaxed) * 512, job.to - job.from);
    if all > 0 && zero * 2 >= all {
        *lock(&job.error) = Some(trf("rec_zeros", &[&(zero * 100 / all).to_string()]));
    }
    Ok(())
}

/// A search of a disk for partitions not in its table.
#[derive(Default)]
pub struct Search {
    pub total: u64,
    pub done: AtomicU64,
    pub stop: AtomicBool,
    pub finished: AtomicBool,
    /// The drive stopped answering; the search waits for it.
    pub waiting: AtomicBool,
    pub found: Mutex<Vec<Vol>>,
    pub error: Mutex<Option<String>>,
}

/// The backup GPT first, then the disk start to end for boot sectors, also inside
/// volumes found (an older volume formatted over keeps its boot sector there).
pub fn search(src: &mut dyn ReadAt, s: &Search) -> io::Result<()> {
    for p in disk::backup_gpt(src, s.total)? {
        lock(&s.found).push(Vol { fs: "", start: p.start, size: p.size, origin: Origin::BackupGpt });
    }
    let mut buf = vec![0u8; carve::CHUNK];
    let mut at = 0u64;
    while at < s.total && !s.stop.load(Ordering::Relaxed) {
        s.done.store(at, Ordering::Relaxed);
        let n = ((s.total - at) as usize).min(buf.len());
        src.read_at(at, &mut buf[..n])?;
        for off in (0..n.saturating_sub(511)).step_by(512) {
            let b = &buf[off..off + 512];
            if !candidate(b) {
                continue;
            }
            let here = at + off as u64;
            let vols = match detect(src, here, b)? {
                Some(v) => vec![v],
                None => match trace(src, here, b, s.total)? {
                    Some(v) => vec![v],
                    None => old_tables(src, here, b)?,
                },
            };
            for v in vols.into_iter().filter(|v| v.start + v.size <= s.total + 4096) {
                let known = lock(&s.found).clone();
                if inner_copy(src, &known, &v, b)? {
                    continue;
                }
                let mut f = lock(&s.found);
                match f.iter_mut().find(|x| x.start == v.start) {
                    Some(x) if x.fs.is_empty() => x.fs = v.fs,
                    // A trace's or an old table's entry says less than a boot sector.
                    Some(x) if matches!(x.origin, Origin::Trace | Origin::OldTable) && !matches!(v.origin, Origin::Trace | Origin::OldTable) => *x = v,
                    Some(_) => {}
                    None => f.push(v),
                }
            }
        }
        at += n as u64;
    }
    s.done.store(s.total, Ordering::Relaxed);
    Ok(())
}

/// Partitions an earlier table at `at` lists. A GPT header (its CRC checked)
/// says its own sector number, so a table from a smaller disk, or from a disk
/// cloned elsewhere, is placed right. An EBR (an extended partition's link: no
/// code before its entries, one partition and a link) names a logical partition
/// relative to itself; those outlive repartitioning in the disk's middle.
fn old_tables(src: &mut dyn ReadAt, at: u64, b: &[u8]) -> io::Result<Vec<Vol>> {
    let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
    let le64 = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let mut parts = Vec::new();
    if &b[..8] == b"EFI PART" {
        let hs = (le32(12) as usize).clamp(92, 512);
        let mut h = b[..hs].to_vec();
        h[16..20].fill(0);
        if crate::verify::crc32(0, &h) as u64 != le32(16) {
            return Ok(Vec::new());
        }
        let Some(base) = at.checked_sub(le64(24).saturating_mul(512)) else { return Ok(Vec::new()) };
        let mut e = vec![0u8; (le32(80).min(128) * le32(84)).min(1 << 20) as usize];
        src.read_at(base + le64(72) * 512, &mut e)?;
        parts = disk::gpt_entries(b, &e, 512).into_iter().map(|p| (base + p.start, p.size)).collect();
    } else if at > 0 && b[..446].iter().all(|&c| c == 0) {
        let e = |i: usize| &b[446 + i * 16..462 + i * 16];
        let fs_type = matches!(e(0)[4], 0x01 | 0x04 | 0x06 | 0x07 | 0x0B | 0x0C | 0x0E | 0x83);
        let link = matches!(e(1)[4], 0x00 | 0x05 | 0x0F | 0x85);
        let (s, n) = (u32::from_le_bytes(e(0)[8..12].try_into().unwrap()) as u64, u32::from_le_bytes(e(0)[12..16].try_into().unwrap()) as u64);
        if fs_type && link && e(2).iter().chain(e(3)).all(|&c| c == 0) && s > 0 && n > 0 {
            parts.push((at + s * 512, n * 512));
        }
    }
    let mut v = Vec::new();
    for (start, size) in parts {
        // What its boot sector says, if it is still there.
        let fs = detect_part(src, start, size)?.map_or("", |(x, _)| x.fs);
        v.push(Vol { fs, start, size, origin: Origin::OldTable });
    }
    Ok(v)
}

/// A boot sector that agrees with nothing on the disk any more (at least 1 MiB).
/// An NTFS backup copy (in a volume's last sector) is told by its primary at the volume's start.
fn trace(src: &mut dyn ReadAt, at: u64, b: &[u8], size: u64) -> io::Result<Option<Vol>> {
    let Some((fs, len)) = disk::boot_sector(b) else { return Ok(None) };
    if len < 1 << 20 || at + len > size + 4096 {
        return Ok(None);
    }
    if let Some(start) = backup_start(at, b, fs, len) {
        let mut p = vec![0u8; 512];
        src.read_at(start, &mut p)?;
        if p == b {
            return Ok(None);
        }
    }
    Ok(Some(Vol { fs, start: at, size: len, origin: Origin::Trace }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ext_volume_found_by_superblock_and_copy() {
        sc_net::testing::host();
        // A superblock 1 KiB into the volume at 1 MiB, nothing else: the quick scan and the search see it.
        let mut d = vec![0u8; 4 << 20];
        let sb = (1 << 20) + 1024;
        let b = &mut d[sb..sb + 1024];
        b[0x00..0x04].copy_from_slice(&32u32.to_le_bytes());
        b[0x04..0x08].copy_from_slice(&1024u32.to_le_bytes());
        b[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
        b[0x20..0x24].copy_from_slice(&8192u32.to_le_bytes());
        b[0x28..0x2C].copy_from_slice(&32u32.to_le_bytes());
        b[0x38..0x3A].copy_from_slice(&[0x53, 0xEF]);
        let s = Search { total: d.len() as u64, ..Search::default() };
        search(&mut crate::disk::sectors(d.clone()), &s).unwrap();
        assert_eq!(lock(&s.found).iter().map(|v| (v.fs, v.start, v.size)).collect::<Vec<_>>(), [("ext2", 1 << 20, 1 << 20)]);
        let v = detect_part(&mut crate::disk::sectors(d), 1 << 20, 1 << 20).unwrap().map(|x| x.0);
        assert_eq!(v.map(|v| (v.fs, v.origin)), Some(("ext2", Origin::Boot)));
    }

    use super::*;
    use crate::ntfs::tests::rec;

    /// An NTFS volume at 1 MiB on a 32 MiB disk: boot sector (and its backup),
    /// MFT at cluster 4 with $MFT, $Bitmap, the root and a deleted file.
    fn image(primary: bool) -> Vec<u8> {
        let mut d = vec![0u8; 32 << 20];
        let base = 1 << 20;
        let size = 16u64 << 20;
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        b[0x0D] = 8;
        b[0x28..0x30].copy_from_slice(&(size / 512 - 1).to_le_bytes());
        b[0x30..0x38].copy_from_slice(&4u64.to_le_bytes());
        b[0x38..0x40].copy_from_slice(&8u64.to_le_bytes());
        b[0x40] = 0xF6;
        b[510] = 0x55;
        b[511] = 0xAA;
        if primary {
            d[base..base + 512].copy_from_slice(&b);
        }
        let bk = base + size as usize - 512;
        d[bk..bk + 512].copy_from_slice(&b);
        let mft = base + 4 * 4096;
        let put = |d: &mut Vec<u8>, no: usize, r: Vec<u8>| d[mft + no * 1024..mft + no * 1024 + 1024].copy_from_slice(&r);
        put(&mut d, 0, rec(0, 1, 1, "$MFT", (5, 5), Some((4, 16, 64 * 1024)), None));
        put(&mut d, 5, rec(5, 5, 3, ".", (5, 5), None, None));
        put(&mut d, 6, rec(6, 6, 1, "$Bitmap", (5, 5), None, Some(&[0xFF; 8])));
        put(&mut d, 20, rec(20, 2, 0, "gone.txt", (5, 5), Some((100, 1, 11)), None));
        d[base + 100 * 4096..base + 100 * 4096 + 11].copy_from_slice(b"hello world");
        // A stray record from an older MFT elsewhere on the volume.
        let old = base + (8 << 20);
        d[old..old + 1024].copy_from_slice(&rec(30, 1, 0, "old.doc", (5, 5), Some((200, 1, 3)), None));
        // A JPEG with no record pointing at it.
        let j = base + (12 << 20);
        d[j..j + 4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        d[j + 600..j + 602].copy_from_slice(&[0xFF, 0xD9]);
        d
    }

    /// A remembered fragment: the texts holding it come back whole, by distance;
    /// a text on a sector boundary is found once.
    #[test]
    fn deep_finds_texts_by_a_remembered_fragment() {
        sc_net::testing::host();
        let mut d = vec![0u8; 4 << 20];
        let a = b"Minutes: the quarterly budget meeting moved to Friday.";
        d[(1 << 20) - 20..(1 << 20) - 20 + a.len()].copy_from_slice(a);
        let b = b"draft - quaterly budjet meetin, notes";
        d[3 << 20..(3 << 20) + b.len()].copy_from_slice(b);
        let job = Job { text: "Quarterly budget meeting".into(), ..Job::new(true, 0, d.len() as u64) };
        deep(&job, &mut crate::disk::sectors(d.clone()), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let root = tr("rec_texts");
        assert_eq!(data(&d, &job, &[root, &trf("rec_text_dist", &["0"]), "000001.txt"]), a);
        assert_eq!(data(&d, &job, &[root, &trf("rec_text_dist", &["3"]), "000001.txt"]), b);
        assert_eq!(tree(&job, &[root]).len(), 2, "{:?}", tree(&job, &[root]));

        let job = Job { text: "budget meeting; moved to friday".into(), ..Job::new(true, 0, d.len() as u64) };
        deep(&job, &mut crate::disk::sectors(d.clone()), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let (two, one) = (trf("rec_text_of", &["2", "2"]), trf("rec_text_of", &["1", "2"]));
        assert_eq!(data(&d, &job, &[root, &two, &trf("rec_text_dist", &["0"]), "000001.txt"]), a);
        assert_eq!(data(&d, &job, &[root, &one, &trf("rec_text_dist", &["2"]), "000001.txt"]), b);
    }

    /// An XFS volume read: the live tree from short-form and block folders, and
    /// a deleted file named by its folder's freed entry, read by the extent its
    /// freed inode kept.
    #[test]
    fn xfs_live_and_deleted() {
        sc_net::testing::host();
        let v = crate::xfs::tests::image();
        let base = 1usize << 20;
        let mut d = vec![0u8; base + v.len()];
        d[base..].copy_from_slice(&v);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(base as u64, v.len() as u64)]).unwrap();
        assert_eq!(lock(&job.vols).iter().map(|v| v.fs).collect::<Vec<_>>(), ["XFS"]);
        let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
        assert_eq!(tree(&job, &[&top]), ["/a.txt false", "/sub/b.txt false", "/sub/gone.txt true"]);
        assert_eq!(data(&d, &job, &[&top, "a.txt"]), b"hello");
        assert_eq!(data(&d, &job, &[&top, "sub", "b.txt"]), b"abc");
        assert_eq!(&data(&d, &job, &[&top, "sub", "gone.txt"])[..3], b"bye");
    }

    /// An XFS volume inside a linear LVM logical volume: found through the
    /// physical volume's metadata, at the logical volume's place.
    #[test]
    fn xfs_inside_lvm() {
        sc_net::testing::host();
        let v = crate::xfs::tests::image();
        assert_eq!(v.len(), 1 << 20);
        // Extents are 512 KiB from 1 MiB into the physical volume.
        let base = 1usize << 20;
        let ext = |n: usize| base + (1 << 20) + n * (512 << 10);
        let mut d = vec![0u8; ext(16)];
        d[base..base + (1 << 20)].copy_from_slice(&crate::lvm::tests::pv());
        // "data" in one piece; a second copy in "more", its halves swapped on the disk.
        d[ext(2)..ext(2) + v.len()].copy_from_slice(&v);
        d[ext(10)..ext(11)].copy_from_slice(&v[..512 << 10]);
        d[ext(6)..ext(7)].copy_from_slice(&v[512 << 10..]);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(base as u64, (d.len() - base) as u64)]).unwrap();
        let vols: Vec<(&str, u64)> = lock(&job.vols).iter().map(|v| (v.fs, v.start)).collect();
        assert_eq!(vols, [("XFS", ext(10) as u64), ("XFS", ext(2) as u64)]);
        for k in 0..2 {
            let top = lock(&job.store).e[lock(&job.nodes)[k].1 as usize].name.clone();
            assert_eq!(data(&d, &job, &[&top, "a.txt"]), b"hello");
            assert_eq!(data(&d, &job, &[&top, "sub", "b.txt"]), b"abc");
        }
    }

    /// An XFS volume in a dynamic disk's (LDM) partition, placed by the database.
    #[test]
    fn xfs_inside_ldm() {
        sc_net::testing::host();
        let v = crate::xfs::tests::image();
        let (mb, half) = (1u64 << 20, 1usize << 19);
        let mut d = vec![0u8; 12 << 20];
        let parts = [(9, 0, 5 * mb, mb / 2, 1), (9, mb / 2, 3 * mb, mb / 2, 1), (10, 0, 7 * mb, mb, 1), (11, 0, 8 * mb, mb, 2), (12, 0, 10 * mb, mb, 1)];
        // MBR: the header at sector 6. GPT: in the last sector of the 1 MiB
        // metadata partition at 17 KiB.
        for (privhead, parts_of_table) in [(6 * 512, vec![(63 * 512, d.len() as u64 - 63 * 512)]), ((17 << 10) + (1 << 20) - 512, vec![(17 << 10, 1 << 20), ((2 << 20) as u64, d.len() as u64 - (2 << 20))])] {
            d[..2 << 20].copy_from_slice(&crate::ldm::tests::head(privhead, &parts));
            d[5 << 20..(5 << 20) + half].copy_from_slice(&v[..half]);
            d[3 << 20..(3 << 20) + half].copy_from_slice(&v[half..]);
            for at in [7usize, 8, 10] {
                d[at << 20..(at << 20) + v.len()].copy_from_slice(&v);
            }
            let job = Job::new(false, 0, d.len() as u64);
            quick(&job, &mut crate::disk::sectors(d.clone()), &parts_of_table).unwrap();
            let vols: Vec<(&str, u64)> = lock(&job.vols).iter().map(|v| (v.fs, v.start)).collect();
            assert_eq!(vols, [("XFS", 5 * mb), ("XFS", 10 * mb)]);
            for k in 0..2 {
                let top = lock(&job.store).e[lock(&job.nodes)[k].1 as usize].name.clone();
                assert_eq!(data(&d, &job, &[&top, "a.txt"]), b"hello");
            }
        }
    }

    /// Encrypted volumes are listed (with why nothing in them is read), and a
    /// BitLocker volume is found by the lost-partition search.
    #[test]
    fn encrypted_volumes_listed() {
        sc_net::testing::host();
        let mut d = vec![0u8; 8 << 20];
        let (bl, lk) = (1usize << 20, 5usize << 20);
        d[bl + 3..bl + 11].copy_from_slice(b"-FVE-FS-");
        d[bl + 0x0B..bl + 0x0D].copy_from_slice(&512u16.to_le_bytes());
        d[bl + 0x28..bl + 0x30].copy_from_slice(&4096u64.to_le_bytes());
        d[bl + 510..bl + 512].copy_from_slice(&[0x55, 0xAA]);
        d[lk..lk + 8].copy_from_slice(b"LUKS\xBA\xBE\x00\x01");
        d[lk + 8..lk + 11].copy_from_slice(b"aes");
        d[lk + 40..lk + 47].copy_from_slice(b"xts-64\0");
        d[lk + 168..lk + 172].copy_from_slice(b"1234");
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(bl as u64, 4 << 20), (lk as u64, 3 << 20)]).unwrap();
        assert_eq!(lock(&job.error).as_deref(), Some(tr("rec_encrypted")));
        let vols: Vec<(&str, u64, u64)> = lock(&job.vols).iter().map(|v| (v.fs, v.start, v.size)).collect();
        assert_eq!(vols, [("BitLocker", bl as u64, 2 << 20), ("LUKS", lk as u64, 3 << 20)]);
        let s = Search { total: d.len() as u64, ..Search::default() };
        search(&mut crate::disk::sectors(d.clone()), &s).unwrap();
        assert!(lock(&s.found).iter().any(|v| v.fs == "BitLocker" && v.start == bl as u64));
        let f = crate::info::volume(&mut crate::disk::sectors(d), lk as u64, "LUKS").unwrap();
        assert!(f.iter().any(|v| v.1 == "aes-xts-64") && f.iter().any(|v| v.1 == "1234"), "{f:?}");
    }

    /// An EROFS image read: an inline file and a plain one in a folder.
    #[test]
    fn erofs_read() {
        sc_net::testing::host();
        let v = crate::erofs::tests::image();
        let base = 1usize << 20;
        let mut d = vec![0u8; base + v.len()];
        d[base..].copy_from_slice(&v);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(base as u64, v.len() as u64)]).unwrap();
        let vols: Vec<(&str, u64, Origin)> = lock(&job.vols).iter().map(|v| (v.fs, v.start, v.origin)).collect();
        assert_eq!(vols, [("EROFS", base as u64, Origin::Boot)]);
        let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
        assert_eq!(tree(&job, &[&top]), ["/a.txt false", "/c.bin false", "/sub/big.bin false"]);
        assert_eq!(data(&d, &job, &[&top, "a.txt"]), b"hello");
        assert_eq!(data(&d, &job, &[&top, "sub", "big.bin"]), vec![7u8; 4096]);
        assert_eq!(data(&d, &job, &[&top, "c.bin"]), b"ab".repeat(3000));
        let f = crate::info::volume(&mut crate::disk::sectors(d), base as u64, "EROFS").unwrap();
        assert!(f.iter().any(|v| v.1 == "4 KiB") && f.iter().any(|v| v.1.starts_with("2023-11-1")), "{f:?}");
    }

    /// A squashfs image read: folders, a file in a fragment, a file of a whole
    /// block and a tail.
    #[test]
    fn squashfs_read() {
        sc_net::testing::host();
        let v = crate::squashfs::tests::image();
        let base = 1usize << 20;
        let mut d = vec![0u8; base + v.len()];
        d[base..].copy_from_slice(&v);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(base as u64, v.len() as u64)]).unwrap();
        assert_eq!(lock(&job.vols).iter().map(|v| v.fs).collect::<Vec<_>>(), ["squashfs"]);
        let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
        assert_eq!(tree(&job, &[&top]), ["/a.txt false", "/sub/big.bin false"]);
        assert_eq!(data(&d, &job, &[&top, "a.txt"]), b"hello");
        assert_eq!(data(&d, &job, &[&top, "sub", "big.bin"]), [vec![7u8; 4096], b"end".to_vec()].concat());
    }

    /// A Btrfs volume read: the live tree through the root tree, and a deleted
    /// file from an older leaf of the main tree left in the metadata chunk.
    #[test]
    fn btrfs_live_and_deleted() {
        sc_net::testing::host();
        let v = crate::btrfs::tests::image();
        let base = 1usize << 20;
        let mut d = vec![0u8; base + v.len()];
        d[base..].copy_from_slice(&v);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(base as u64, v.len() as u64)]).unwrap();
        assert_eq!(lock(&job.vols).iter().map(|v| v.fs).collect::<Vec<_>>(), ["Btrfs"]);
        let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
        assert_eq!(tree(&job, &[&top]), ["/a.txt false", "/docs/b.txt false", "/docs/gone.txt true", "/docs/vol1/s.txt false", "/z.txt false", "/zi.txt false", "/zl.txt false", "/zs.txt false"]);
        assert_eq!(data(&d, &job, &[&top, "a.txt"]), b"hi");
        let text = b"packed hello ".repeat(40);
        assert_eq!(data(&d, &job, &[&top, "z.txt"]), &text[13..]);
        assert_eq!(data(&d, &job, &[&top, "zi.txt"]), text);
        assert_eq!(data(&d, &job, &[&top, "zs.txt"]), text);
        assert_eq!(data(&d, &job, &[&top, "zl.txt"]), b"abc".repeat(7));
        assert_eq!(data(&d, &job, &[&top, "docs", "vol1", "s.txt"]), b"sub");
        assert_eq!(data(&d, &job, &[&top, "docs", "b.txt"]), b"hello");
        assert_eq!(data(&d, &job, &[&top, "docs", "gone.txt"]), b"bye");
    }

    /// XFS and Btrfs volumes are found by their superblocks: XFS's copies in its
    /// allocation groups are no volumes, and a Btrfs volume whose first
    /// superblock is gone is placed by its 64 MiB mirror.
    #[test]
    fn xfs_and_btrfs_volumes_found() {
        let mut d = vec![0u8; 80 << 20];
        let x = 1usize << 20;
        let mut sb = vec![0u8; 512];
        sb[..4].copy_from_slice(b"XFSB");
        sb[4..8].copy_from_slice(&4096u32.to_be_bytes());
        sb[8..16].copy_from_slice(&1024u64.to_be_bytes());
        sb[32..48].copy_from_slice(&[7; 16]);
        // Primary, and the copy at the second allocation group (2 MiB in).
        for at in [x, x + (2 << 20)] {
            d[at..at + 512].copy_from_slice(&sb);
        }
        let b = 8usize << 20;
        let mut m = vec![0u8; 512];
        m[0x30..0x38].copy_from_slice(&0x400_0000u64.to_le_bytes());
        m[0x40..0x48].copy_from_slice(b"_BHRfS_M");
        m[0x70..0x78].copy_from_slice(&(70u64 << 20).to_le_bytes());
        d[b + 0x400_0000..b + 0x400_0000 + 512].copy_from_slice(&m);
        let s = Search { total: d.len() as u64, ..Search::default() };
        search(&mut crate::disk::sectors(d.clone()), &s).unwrap();
        let got: Vec<(&str, u64, u64, Origin)> = lock(&s.found).iter().map(|v| (v.fs, v.start, v.size, v.origin)).collect();
        assert_eq!(got, [("XFS", x as u64, 4 << 20, Origin::Boot), ("Btrfs", b as u64, 70 << 20, Origin::Backup)]);
        let f = crate::info::volume(&mut crate::disk::sectors(d), x as u64, "XFS").unwrap();
        assert!(f.iter().any(|v| v.1 == "07070707-0707-0707-0707-070707070707"), "{f:?}");
    }

    /// An ext journal holds copies of the superblock: inside the volume, with its
    /// UUID, they are no volumes of their own. Another ext's superblock is.
    #[test]
    fn ext_journal_superblock_copies_are_no_volumes() {
        let v = crate::ext::tests::image();
        let base = 1usize << 20;
        let mut d = vec![0u8; 4 << 20];
        d[base..base + v.len()].copy_from_slice(&v);
        let sb = v[1024..1536].to_vec();
        // Two journal copies (1 KiB blocks: the superblock block alone) in the volume.
        for at in [base + 110 * 1024, base + 120 * 1024] {
            d[at..at + 512].copy_from_slice(&sb);
        }
        // A different ext (another UUID) after the volume.
        let mut other = sb.clone();
        other[0x68] ^= 0xFF;
        let o = base + v.len() + (1 << 20);
        d[o + 1024..o + 1536].copy_from_slice(&other);
        let s = Search { total: d.len() as u64, ..Search::default() };
        search(&mut crate::disk::sectors(d), &s).unwrap();
        assert_eq!(lock(&s.found).iter().map(|v| v.start).collect::<Vec<_>>(), [base as u64, o as u64]);
    }


    /// A lone earlier folder (no other to agree on the cluster size): the size
    /// where its files start with their headers is the one.
    #[test]
    fn lone_fat_folder_placed_by_its_files() {
        sc_net::testing::host();
        let mut d = vec![0u8; 8 << 20];
        let (heap, cs) = (1usize << 20, 4096usize);
        let cl = |c: usize| heap + (c - 2) * cs;
        let put = |d: &mut Vec<u8>, at: usize, es: &[[u8; 32]]| {
            for (k, e) in es.iter().enumerate() {
                d[at + k * 32..at + k * 32 + 32].copy_from_slice(e);
            }
        };
        put(&mut d, cl(40), &[sfn(b".          ", 0x10, 40, 0), sfn(b"..         ", 0x10, 0, 0), sfn(b"IMG     JPG", 0x20, 50, 4), sfn(b"DOC     PDF", 0x20, 60, 8)]);
        d[cl(50)..cl(50) + 4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        d[cl(60)..cl(60) + 8].copy_from_slice(b"%PDF-1.4");
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d.clone()), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let top = trf("rec_earlier", &[&sc_api::fmt_size(heap as u64), "FAT"]);
        assert_eq!(tree(&job, &[&top]), ["/#40/DOC.PDF true", "/#40/IMG.JPG true"]);
        assert_eq!(data(&d, &job, &[&top, "#40", "DOC.PDF"]), b"%PDF-1.4");
    }


    /// The same file twice on the disk (a copy, a version moved away) is one find;
    /// a file as long but different is its own.
    #[test]
    fn copies_of_a_carved_file_found_once() {
        sc_net::testing::host();
        let chunk = |t: &[u8], body: &[u8]| [&(body.len() as u32).to_be_bytes()[..], t, body, &crate::verify::crc32(0, &[t, body].concat()).to_be_bytes()].concat();
        let png = |w: u8| [&b"\x89PNG\r\n\x1a\n"[..], &chunk(b"IHDR", &[0, 0, 0, w, 0, 0, 0, 1, 8, 0, 0, 0, 0]), &chunk(b"IEND", &[])].concat();
        let mut d = vec![0u8; 1 << 20];
        for (at, p) in [(64usize << 10, png(1)), (512 << 10, png(1)), (768 << 10, png(2))] {
            d[at..at + p.len()].copy_from_slice(&p);
        }
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let s = lock(&job.store);
        assert!(s.known(64 << 10) && !s.known(512 << 10) && s.known(768 << 10));
    }


    /// An APFS container: the volume's live tree by the object maps; an old tree
    /// leaf (copy-on-write left it) gives a deleted file in a deep scan.
    #[test]
    fn apfs_live_and_deleted_from_old_tree_nodes() {
        use crate::apfs::tests::{dirrec, extent, inode, node, seal};
        sc_net::testing::host();
        let (base, bs) = (1usize << 20, 4096usize);
        let mut d = vec![0u8; base + 64 * bs];
        let mut put = |n: usize, b: Vec<u8>| d[base + n * bs..base + (n + 1) * bs].copy_from_slice(&b);
        let obj = |ty: u32, f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = vec![0u8; bs];
            b[24..28].copy_from_slice(&ty.to_le_bytes());
            f(&mut b);
            seal(&mut b);
            b
        };
        put(0, obj(1, &|b| {
            b[32..36].copy_from_slice(b"NXSB");
            b[36..40].copy_from_slice(&(bs as u32).to_le_bytes());
            b[40..48].copy_from_slice(&64u64.to_le_bytes());
            b[0xA0..0xA8].copy_from_slice(&1u64.to_le_bytes());
            b[0xB4..0xB8].copy_from_slice(&1u32.to_le_bytes());
            b[0xB8..0xC0].copy_from_slice(&1026u64.to_le_bytes());
        }));
        let omap_entry = |oid: u64, at: u64| ([oid.to_le_bytes(), 1u64.to_le_bytes()].concat(), [0u32.to_le_bytes(), (bs as u32).to_le_bytes()].concat().into_iter().chain(at.to_le_bytes()).collect::<Vec<u8>>());
        put(1, obj(0x0B, &|b| b[0x30..0x38].copy_from_slice(&2u64.to_le_bytes())));
        put(2, node(bs, true, true, 0x0B, true, &[omap_entry(1026, 3)]));
        put(3, obj(0x0D, &|b| {
            b[32..36].copy_from_slice(b"APSB");
            b[0x80..0x88].copy_from_slice(&4u64.to_le_bytes());
            b[0x88..0x90].copy_from_slice(&1028u64.to_le_bytes());
            b[0x108] = 1;
            b[0x2C0..0x2C3].copy_from_slice(b"Mac");
        }));
        put(4, obj(0x0B, &|b| b[0x30..0x38].copy_from_slice(&5u64.to_le_bytes())));
        put(5, node(bs, true, true, 0x0B, true, &[omap_entry(1028, 6)]));
        put(6, node(bs, true, true, 0x0E, false, &[dirrec(2, "Docs", 16), inode(16, 2, "Docs", true, 0), dirrec(16, "a.txt", 17), inode(17, 16, "a.txt", false, 5), extent(17, 0, bs as u64, 20)]));
        // An old leaf: the deleted file, and an earlier state of the live one.
        put(7, node(bs, false, true, 0x0E, false, &[dirrec(16, "gone.txt", 18), inode(18, 16, "gone.txt", false, 3), extent(18, 0, bs as u64, 21), inode(17, 16, "a.txt", false, 4)]));
        d[base + 20 * bs..base + 20 * bs + 5].copy_from_slice(b"hello");
        d[base + 21 * bs..base + 21 * bs + 3].copy_from_slice(b"abc");
        let want = vec![true; crate::sigs::sigs().len()];
        for deep_scan in [false, true] {
            let job = Job::new(deep_scan, 0, d.len() as u64);
            if deep_scan {
                deep(&job, &mut crate::disk::sectors(d.clone()), &want, &[(base as u64, (64 * bs) as u64)]).unwrap();
            } else {
                quick(&job, &mut crate::disk::sectors(d.clone()), &[(base as u64, (64 * bs) as u64)]).unwrap();
            }
            assert_eq!(lock(&job.vols).iter().map(|v| v.fs).collect::<Vec<_>>(), ["APFS"]);
            let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
            assert_eq!(data(&d, &job, &[&top, "Mac", "Docs", "a.txt"]), b"hello");
            let gone = lock(&job.store).find(0, &[&top, "Mac", "Docs", "gone.txt"]);
            if deep_scan {
                let st = lock(&job.store).e[gone.expect("an old leaf's file") as usize].state;
                assert_eq!(st, State::Good);
                assert_eq!(data(&d, &job, &[&top, "Mac", "Docs", "gone.txt"]), b"abc");
                assert_eq!(tree(&job, &[&top, "Mac", "Docs"]).len(), 2, "the live file once");
            } else {
                assert!(gone.is_none(), "old leaves only in a deep scan");
            }
        }
    }

    /// An HFS+ volume: the live catalog tree, a deleted file left in a leaf's
    /// free space, and a folder in a node no longer in the leaf chain.
    #[test]
    fn hfs_plus_live_and_deleted() {
        use crate::hfs::tests::{leaf, leaf_node};
        sc_net::testing::host();
        let (base, bs) = (1usize << 20, 4096usize);
        let mut d = vec![0u8; base + 1024 * bs];
        let h = base + 1024;
        d[h..h + 4].copy_from_slice(&[b'H', b'+', 0, 4]);
        d[h + 0x28..h + 0x2C].copy_from_slice(&(bs as u32).to_be_bytes());
        d[h + 0x2C..h + 0x30].copy_from_slice(&1024u32.to_be_bytes());
        let fork = |d: &mut Vec<u8>, at: usize, size: u64, start: u32, n: u32| {
            d[at..at + 8].copy_from_slice(&size.to_be_bytes());
            d[at + 16..at + 20].copy_from_slice(&start.to_be_bytes());
            d[at + 20..at + 24].copy_from_slice(&n.to_be_bytes());
        };
        fork(&mut d, h + 0x70, 128, 1, 1);
        fork(&mut d, h + 0x110, 4 * bs as u64, 2, 4);
        // Blocks 0-10 and 12 in use: 11 (the deleted file's) is free.
        d[base + bs] = 0xFF;
        d[base + bs + 1] = 0xE8;
        let cat = base + 2 * bs;
        d[cat + 8] = 1;
        d[cat + 14 + 10..cat + 14 + 14].copy_from_slice(&1u32.to_be_bytes());
        d[cat + 32..cat + 34].copy_from_slice(&(bs as u16).to_be_bytes());
        let n1 = leaf_node(bs, 0, &[leaf(2, "Docs", true, 16, None), leaf(16, "a.txt", false, 18, Some((10, 1, 5)))], &[leaf(16, "gone.txt", false, 17, Some((11, 1, 3)))]);
        d[cat + bs..cat + 2 * bs].copy_from_slice(&n1);
        let n2 = leaf_node(bs, 0, &[leaf(2, "Old", true, 20, None), leaf(20, "b.txt", false, 21, Some((12, 1, 3)))], &[]);
        d[cat + 2 * bs..cat + 3 * bs].copy_from_slice(&n2);
        d[base + 10 * bs..base + 10 * bs + 5].copy_from_slice(b"hello");
        d[base + 11 * bs..base + 11 * bs + 3].copy_from_slice(b"abc");
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(base as u64, (1024 * bs) as u64)]).unwrap();
        assert_eq!(lock(&job.vols).iter().map(|v| v.fs).collect::<Vec<_>>(), ["HFS+"]);
        let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
        let st = |p: &[&str]| {
            let s = lock(&job.store);
            let mut path = vec![top.as_str()];
            path.extend_from_slice(p);
            s.find(0, &path).map(|i| (s.e[i as usize].deleted, s.e[i as usize].state))
        };
        assert_eq!(st(&["Docs", "a.txt"]), Some((false, State::Live)));
        assert_eq!(st(&["Docs", "gone.txt"]), Some((true, State::Good)));
        assert_eq!(st(&["Old", "b.txt"]), Some((true, State::Overwritten)));
        assert_eq!(data(&d, &job, &[&top, "Docs", "a.txt"]), b"hello");
        assert_eq!(data(&d, &job, &[&top, "Docs", "gone.txt"]), b"abc");
    }

    /// A real disk, read only: `SC_REC_DISK=<n>` quick-scans its partitions and
    /// the found ones (`SC_REC_SEARCH`: searched over the whole disk), then deep-scans the first `SC_REC_DEEP_MB` MiB (if given).
    #[test]
    #[ignore]
    fn real_disk_read_only() {
        sc_net::testing::host();
        let Some(n) = std::env::var("SC_REC_DISK").ok().and_then(|v| v.parse::<u32>().ok()) else { return };
        let (size, t) = crate::disk::disk_table(n).unwrap();
        let open = || crate::guard::Guard::new(crate::disk::Reopen::disk(n, Box::new(|| false), Box::new(|w| println!("drive {}", if w { "gone, waiting" } else { "back" }))).unwrap(), size);
        println!("disk {n}: {size} bytes, {t:?}");
        let s = Search { total: size, ..Search::default() };
        if std::env::var_os("SC_REC_SEARCH").is_some() {
            if let Err(e) = search(&mut open(), &s) {
                println!("search stopped at {}: {e:?} os {:?}", s.done.load(Ordering::Relaxed), e.raw_os_error());
            }
        }
        let found = lock(&s.found).clone();
        println!("search: {found:?}");
        let mut parts: Vec<(u64, u64)> = match &t {
            crate::disk::Table::Mbr(v) | crate::disk::Table::Gpt(v) => v.iter().map(|p| (p.start, p.size)).collect(),
            crate::disk::Table::None => Vec::new(),
        };
        for f in found.iter().map(|v| (v.start, v.size)) {
            if !parts.contains(&f) {
                parts.push(f);
            }
        }
        let report = |job: &Job, what: &str| {
            let st = lock(&job.store);
            let mut by: HashMap<String, usize> = HashMap::new();
            for e in st.e.iter().filter(|e| !e.dir) {
                *by.entry(format!("{:?}", e.state)).or_default() += 1;
            }
            println!("{what}: vols {:?}\n  files {} deleted {} by state {by:?} error {:?}", lock(&job.vols), st.files, st.deleted, lock(&job.error));
            let mut stack = vec![(0u32, String::new())];
            let mut shown = 0;
            while let Some((i, p)) = stack.pop() {
                for &k in &st.kids[i as usize] {
                    let e = &st.e[k as usize];
                    let path = format!("{p}/{}", e.name);
                    if e.dir {
                        stack.push((k, path));
                    } else if e.deleted && shown < 60 && !path.contains("Partíció 73") {
                        shown += 1;
                        println!("  {path} {} {:?}", e.size, e.state);
                    }
                }
            }
            for &(_, node) in lock(&job.nodes).iter() {
                let names: Vec<String> = st.kids[node as usize].iter().take(12).map(|&k| st.e[k as usize].name.clone()).collect();
                println!("  {} -> {names:?}", st.e[node as usize].name);
            }
        };
        let job = Job::new(false, 0, size);
        if let Err(e) = quick(&job, &mut open(), &parts) {
            println!("quick stopped: {e:?}");
        }
        report(&job, "quick");
        if let Some(mb) = std::env::var("SC_REC_DEEP_MB").ok().and_then(|v| v.parse::<u64>().ok()) {
            let job = Job::new(true, 0, (mb << 20).min(size));
            let table: Vec<(u64, u64)> = parts.clone();
            if let Err(e) = deep(&job, &mut open(), &vec![true; crate::sigs::sigs().len()], &table) {
                println!("deep stopped: {e:?}");
            }
            report(&job, "deep");
            // Device trees start with their magic: a check that names and contents agree.
            let st = lock(&job.store);
            let mut src = open();
            let (mut ok, mut all) = (0, 0);
            for e in st.e.iter().filter(|e| e.deleted && !e.dir && e.name.to_lowercase().contains(".dtb")) {
                let mut b = [0u8; 4];
                crate::store::read_data(&mut src, &e.data, e.size, 0, &mut b).unwrap();
                all += 1;
                ok += (b == [0xD0, 0x0D, 0xFE, 0xED]) as u32;
            }
            println!("device trees with their magic: {ok} of {all}");
        }
    }

    /// The MFT's mirror (records 0-3 at the boot sector's mirror cluster) is no
    /// volume of its own; with the MFT's start damaged it gives the volume.
    #[test]
    fn mft_mirror_is_a_copy_and_a_fallback() {
        sc_net::testing::host();
        let mirror = |mut d: Vec<u8>| {
            let (base, m) = (1usize << 20, (1usize << 20) + 8 * 4096);
            d[m..m + 1024].copy_from_slice(&rec(0, 1, 1, "$MFT", (5, 5), Some((4, 16, 64 * 1024)), None));
            d[m + 1024..m + 2048].copy_from_slice(&rec(1, 1, 1, "$MFTMirr", (5, 5), Some((8, 1, 4096)), None));
            let mft = base + 4 * 4096;
            d[mft + 1024..mft + 2048].copy_from_slice(&rec(1, 1, 1, "$MFTMirr", (5, 5), Some((8, 1, 4096)), None));
            d
        };
        let want = &vec![true; crate::sigs::sigs().len()];
        let d = mirror(image(true));
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d), want, &[]).unwrap();
        assert_eq!(lock(&job.vols).len(), 1, "{:?}", lock(&job.vols));
        // No boot sectors and the MFT's first record gone: the mirror tells where the volume is.
        let mut d = mirror(image(false));
        let (base, size) = (1usize << 20, 16usize << 20);
        d[base + size - 512..base + size].fill(0);
        d[base + 4 * 4096..base + 4 * 4096 + 1024].fill(0);
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d), want, &[]).unwrap();
        let v = lock(&job.vols).clone();
        assert_eq!(v.iter().map(|v| (v.start, v.origin)).collect::<Vec<_>>(), [(base as u64, Origin::Mft)]);
        assert!(names(&job).iter().any(|p| p.ends_with("/gone.txt")), "{:?}", names(&job));
    }

    fn names(job: &Job) -> Vec<String> {
        let s = lock(&job.store);
        let mut out = Vec::new();
        let mut stack = vec![(0u32, String::new())];
        while let Some((i, p)) = stack.pop() {
            for (k, n) in s.names(i) {
                let path = format!("{p}/{n}");
                if !s.e[k as usize].dir {
                    out.push(path.clone());
                }
                stack.push((k, path));
            }
        }
        out.sort();
        out
    }

    #[test]
    fn quick_reads_the_file_system() {
        sc_net::testing::host();
        let d = image(true);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d), &[(1 << 20, 16 << 20)]).unwrap();
        let n = names(&job);
        assert_eq!(n.len(), 1, "{n:?}");
        assert!(n[0].ends_with("/gone.txt"), "{n:?}");
        let s = lock(&job.store);
        let i = s.kids[s.kids[0][0] as usize][0] as usize;
        assert_eq!(s.e[i].state, State::Good);
    }

    /// Nothing deleted in the file system read (as after a format): the deep scan is suggested.
    #[test]
    fn quick_suggests_deep_when_nothing_is_deleted() {
        sc_net::testing::host();
        let mut d = image(true);
        let r = (1 << 20) + 4 * 4096 + 20 * 1024;
        d[r + 0x16] = 1;
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d), &[(1 << 20, 16 << 20)]).unwrap();
        assert_eq!(lock(&job.error).as_deref(), Some(tr("rec_try_deep")));
        let job = Job::new(false, 0, 32 << 20);
        quick(&job, &mut crate::disk::sectors(image(true)), &[(1 << 20, 16 << 20)]).unwrap();
        assert_eq!(*lock(&job.error), None);
    }

    #[test]
    fn quick_uses_the_backup_boot_sector() {
        sc_net::testing::host();
        let d = image(false);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d), &[(1 << 20, 16 << 20)]).unwrap();
        assert_eq!(lock(&job.vols)[0].origin, Origin::Backup);
        assert_eq!(names(&job).len(), 1);
    }

    #[test]
    fn deep_finds_volume_stray_records_and_signatures() {
        sc_net::testing::host();
        let d = image(false);
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let v = lock(&job.vols).clone();
        assert_eq!(v, [Vol { fs: "NTFS", start: 1 << 20, size: 31 << 20, origin: Origin::Mft }], "no boot sector before the MFT: found by its own record");
        let n = names(&job);
        assert_eq!(n.len(), 3, "{n:?}");
        assert!(n.iter().any(|p| p.ends_with("/gone.txt")));
        assert!(n.iter().any(|p| p.ends_with("/old.doc")), "stray MFT record");
        assert!(n.iter().any(|p| p.ends_with(".jpg")), "signature find");
        assert_eq!(job.done.load(Ordering::Relaxed), 32 << 20);
        assert!(lock(&job.error).as_deref().is_some_and(|e| e.contains("99%")), "a mostly empty image: {:?}", lock(&job.error));
        let zeros: u64 = lock(&job.zeros).iter().filter(|z| z.1 - z.0 >= 64 << 10).map(|z| z.1 - z.0).sum();
        assert!(zeros > 30 << 20, "where the zeros lie: {zeros}");
        // With the partition in the table it is read before the pass, from its backup boot sector.
        let job = Job::new(true, 0, 32 << 20);
        deep(&job, &mut crate::disk::sectors(image(false)), &vec![true; crate::sigs::sigs().len()], &[(1 << 20, 16 << 20)]).unwrap();
        assert_eq!(lock(&job.vols).iter().map(|v| v.origin).collect::<Vec<_>>(), [Origin::Backup]);
        assert_eq!(names(&job).len(), 3, "nothing twice");
    }

    /// A bad sector just before the picture: the main pass leaves the stretch after
    /// it for later, and the end of the scan reads it and finds the picture.
    #[test]
    fn stretches_left_for_later_are_read_at_the_end() {
        struct Bad(io::Cursor<Vec<u8>>);
        impl io::Read for Bad {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let (p, bad) = (self.0.position(), (13u64 << 20) - 512);
                if p <= bad && bad < p + buf.len() as u64 {
                    return Err(io::Error::other("media"));
                }
                self.0.read(buf)
            }
        }
        impl io::Seek for Bad {
            fn seek(&mut self, s: io::SeekFrom) -> io::Result<u64> {
                self.0.seek(s)
            }
        }
        sc_net::testing::host();
        let d = image(false);
        let len = d.len() as u64;
        let job = Job::new(true, 0, len);
        deep(&job, &mut crate::guard::Guard::new(Bad(io::Cursor::new(d)), len), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        assert!(names(&job).iter().any(|p| p.ends_with(".jpg")), "found in the stretch left for later");
        assert!(lock(&job.later).is_empty(), "everything left was read");
        assert_eq!(lock(&job.bad_at).clone(), [((13 << 20) - 512, 512)], "only the bad sector is lost");
    }

    #[test]
    fn search_finds_earlier_partition_tables() {
        let mut d = image(true);
        let mb = 1u64 << 20;
        // EBR at 20 MiB: a logical NTFS partition 1 MiB after it, 2 MiB long, boot sector gone.
        let ebr = 20 * mb as usize;
        d[ebr + 446 + 4] = 0x07;
        d[ebr + 446 + 8..ebr + 446 + 12].copy_from_slice(&2048u32.to_le_bytes());
        d[ebr + 446 + 12..ebr + 446 + 16].copy_from_slice(&4096u32.to_le_bytes());
        d[ebr + 510] = 0x55;
        d[ebr + 511] = 0xAA;
        // A 24 MiB disk's backup GPT: header in its last sector, entries before it,
        // one partition at 22 MiB that nothing else knows.
        let hdr = 24 * mb as usize - 512;
        let ents = hdr - 32 * 512;
        d[ents..ents + 16].copy_from_slice(&[0xA2; 16]);
        d[ents + 32..ents + 40].copy_from_slice(&(22u64 * 2048).to_le_bytes());
        d[ents + 40..ents + 48].copy_from_slice(&(23u64 * 2048 - 1).to_le_bytes());
        let mut h = vec![0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&((hdr / 512) as u64).to_le_bytes());
        h[72..80].copy_from_slice(&((ents / 512) as u64).to_le_bytes());
        h[80..84].copy_from_slice(&1u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        let crc = crate::verify::crc32(0, &h);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        d[hdr..hdr + 92].copy_from_slice(&h);
        let s = Search { total: d.len() as u64, ..Search::default() };
        search(&mut crate::disk::sectors(d), &s).unwrap();
        let got: Vec<_> = lock(&s.found).iter().map(|v| (v.fs, v.start, v.size, v.origin)).collect();
        assert_eq!(got, [("NTFS", mb, 16 * mb, Origin::Boot), ("", 21 * mb, 2 * mb, Origin::OldTable), ("", 22 * mb, mb, Origin::OldTable)]);
    }

    #[test]
    fn search_finds_lost_partitions() {
        let d = image(false);
        let s = Search { total: d.len() as u64, ..Search::default() };
        search(&mut crate::disk::sectors(d), &s).unwrap();
        assert_eq!(lock(&s.found).iter().map(|v| (v.fs, v.start, v.origin)).collect::<Vec<_>>(), [("NTFS", 1 << 20, Origin::Backup)]);
    }

    /// The tree under `path` (names as the view shows them), files with their first bytes.
    fn tree(job: &Job, path: &[&str]) -> Vec<String> {
        let s = lock(&job.store);
        let path: Vec<String> = path.iter().map(|p| p.replace(':', "_")).collect();
        let top = s.find(0, &path.iter().map(String::as_str).collect::<Vec<_>>()).unwrap_or_else(|| panic!("{path:?} not in {:?}", s.names(0)));
        let mut out = Vec::new();
        let mut stack = vec![(top, String::new())];
        while let Some((i, p)) = stack.pop() {
            for (k, n) in s.names(i) {
                let path = format!("{p}/{n}");
                let e = &s.e[k as usize];
                if !e.dir {
                    out.push(format!("{path} {}", e.deleted));
                }
                stack.push((k, path));
            }
        }
        out.sort();
        out
    }

    fn data(d: &[u8], job: &Job, path: &[&str]) -> Vec<u8> {
        let s = lock(&job.store);
        let path: Vec<String> = path.iter().map(|p| p.replace(':', "_")).collect();
        let e = &s.e[s.find(0, &path.iter().map(String::as_str).collect::<Vec<_>>()).unwrap() as usize];
        let mut out = Vec::new();
        crate::store::copy(&mut crate::disk::sectors(d.to_vec()), &e.data, e.size, &mut out).unwrap();
        out
    }

    fn sfn(name: &[u8; 11], attr: u8, first: u32, size: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(name);
        e[11] = attr;
        e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        e
    }

    /// A FAT32 drive formatted over (no boot sector, FAT or root left): the
    /// folders found by "." and ".." tell the layout and the tree below the root.
    #[test]
    fn deep_rebuilds_fat_folders_after_a_format() {
        sc_net::testing::host();
        let mut d = vec![0u8; 4 << 20];
        let heap = 1usize << 20;
        let cl = |c: usize| heap + (c - 2) * 512;
        let put = |d: &mut Vec<u8>, at: usize, es: &[[u8; 32]]| {
            for (k, e) in es.iter().enumerate() {
                d[at + k * 32..at + k * 32 + 32].copy_from_slice(e);
            }
        };
        put(&mut d, cl(3), &[sfn(b".          ", 0x10, 3, 0), sfn(b"..         ", 0x10, 0, 0), sfn(b"SUB        ", 0x10, 5, 0), sfn(b"A       TXT", 0x20, 4, 5)]);
        d[cl(4)..cl(4) + 5].copy_from_slice(b"hello");
        let mut gone = sfn(b"C       TXT", 0x20, 7, 2);
        gone[0] = 0xE5;
        put(&mut d, cl(5), &[sfn(b".          ", 0x10, 5, 0), sfn(b"..         ", 0x10, 3, 0), sfn(b"B       TXT", 0x20, 6, 3), gone]);
        d[cl(6)..cl(6) + 3].copy_from_slice(b"abc");
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d.clone()), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let top = trf("rec_earlier", &[&sc_api::fmt_size(heap as u64), "FAT"]);
        assert_eq!(tree(&job, &[&top]), ["/#3/A.TXT true", "/#3/SUB/B.TXT true", "/#3/SUB/_.TXT true"]);
        assert_eq!(data(&d, &job, &[&top, "#3", "SUB", "B.TXT"]), b"abc");
        assert_eq!(data(&d, &job, &[&top, "#3", "A.TXT"]), b"hello");
    }

    /// A deep scan stopped after the earlier FAT's folders, kept, read back and
    /// continued to the end: the folders it found before the stop are rebuilt.
    #[test]
    fn continued_deep_scan_rebuilds_what_was_found_before_the_stop() {
        struct StopAt<'a>(crate::disk::Src<crate::disk::Sectors>, &'a Job);
        impl ReadAt for StopAt<'_> {
            fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
                if at >= 4 << 20 {
                    self.1.stop.store(true, Ordering::Relaxed);
                }
                self.0.read_at(at, buf)
            }
        }
        sc_net::testing::host();
        let mut d = vec![0u8; 8 << 20];
        let heap = 1usize << 20;
        let cl = |c: usize| heap + (c - 2) * 512;
        let put = |d: &mut Vec<u8>, at: usize, es: &[[u8; 32]]| {
            for (k, e) in es.iter().enumerate() {
                d[at + k * 32..at + k * 32 + 32].copy_from_slice(e);
            }
        };
        put(&mut d, cl(3), &[sfn(b".          ", 0x10, 3, 0), sfn(b"..         ", 0x10, 0, 0), sfn(b"SUB        ", 0x10, 5, 0), sfn(b"A       TXT", 0x20, 4, 5)]);
        d[cl(4)..cl(4) + 5].copy_from_slice(b"hello");
        put(&mut d, cl(5), &[sfn(b".          ", 0x10, 5, 0), sfn(b"..         ", 0x10, 3, 0), sfn(b"B       TXT", 0x20, 6, 3)]);
        d[cl(6)..cl(6) + 3].copy_from_slice(b"abc");
        let want = vec![true; crate::sigs::sigs().len()];
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut StopAt(crate::disk::sectors(d.clone()), &job), &want, &[]).unwrap();
        let top = trf("rec_earlier", &[&sc_api::fmt_size(heap as u64), "FAT"]);
        assert!(lock(&job.store).find(0, &[&top]).is_none(), "not rebuilt while stopped");
        let part = (String::new(), String::new(), 0, d.len() as u64);
        let snap = crate::snapshot::decode(&crate::snapshot::encode(&crate::map::Map::new(d.len() as u64), Some((&job, &part)), &[])).unwrap();
        let (old, _) = snap.scan.unwrap();
        let at = old.done.load(Ordering::Relaxed) / 512 * 512;
        assert!(at > cl(3) as u64 && at < d.len() as u64, "{at}");
        let job = Job { base: old.base, ..Job::new(true, at, d.len() as u64) };
        *lock(&job.store) = std::mem::take(&mut *lock(&old.store));
        *lock(&job.kept) = std::mem::take(&mut *lock(&old.kept));
        deep(&job, &mut crate::disk::sectors(d.clone()), &want, &[]).unwrap();
        assert_eq!(tree(&job, &[&top]), ["/#3/A.TXT true", "/#3/SUB/B.TXT true"]);
        assert_eq!(data(&d, &job, &[&top, "#3", "SUB", "B.TXT"]), b"abc");
    }

    /// A fragmented folder after a format: its later cluster has no "." entry and
    /// no FAT chains it any more; its files still come back, in a folder of its own.
    #[test]
    fn deep_keeps_later_clusters_of_fragmented_folders() {
        sc_net::testing::host();
        let mut d = vec![0u8; 4 << 20];
        let heap = 1usize << 20;
        let cl = |c: usize| heap + (c - 2) * 512;
        let put = |d: &mut Vec<u8>, at: usize, es: &[[u8; 32]]| {
            for (k, e) in es.iter().enumerate() {
                d[at + k * 32..at + k * 32 + 32].copy_from_slice(e);
            }
        };
        put(&mut d, cl(3), &[sfn(b".          ", 0x10, 3, 0), sfn(b"..         ", 0x10, 0, 0), sfn(b"SUB        ", 0x10, 5, 0), sfn(b"A       TXT", 0x20, 4, 5)]);
        put(&mut d, cl(5), &[sfn(b".          ", 0x10, 5, 0), sfn(b"..         ", 0x10, 3, 0)]);
        // The folder's second cluster, far from its first: entries only, all 16 slots used.
        let mut more = Vec::new();
        for k in 0..16u8 {
            let mut n = *b"F0      DTB";
            n[1] = b'A' + k;
            more.push(sfn(&n, 0x20, 20 + k as u32, 3));
        }
        put(&mut d, cl(12), &more);
        d[cl(20)..cl(20) + 3].copy_from_slice(b"one");
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d.clone()), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let top = trf("rec_earlier", &[&sc_api::fmt_size(heap as u64), "FAT"]);
        let t = tree(&job, &[&top]);
        assert!(t.contains(&format!("/{}/#12/FA.DTB true", tr("rec_lost_files"))), "{t:?}");
        assert_eq!(t.iter().filter(|p| p.contains("/#12/")).count(), 16);
        assert_eq!(data(&d, &job, &[&top, tr("rec_lost_files"), "#12", "FA.DTB"]), b"one");
    }

    /// A FAT32 volume with both boot sectors gone: its two FAT copies and root give
    /// one rebuilt, and files are read along their chains.
    #[test]
    fn fat32_without_boot_sectors_is_rebuilt() {
        sc_net::testing::host();
        let d = fat32_gone();
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d.clone()), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        fat32_gone_found(&d, &job);
    }

    /// The FAT starts seen before a stop are kept: the continued scan, which
    /// reads none of them, still rebuilds the boot sector from them.
    #[test]
    fn fat_heads_kept_over_a_stop() {
        struct StopAt<'a>(crate::disk::Src<crate::disk::Sectors>, &'a Job);
        impl ReadAt for StopAt<'_> {
            fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
                if at >= 1 << 20 {
                    self.1.stop.store(true, Ordering::Relaxed);
                }
                self.0.read_at(at, buf)
            }
        }
        sc_net::testing::host();
        let d = fat32_gone();
        let want = vec![true; crate::sigs::sigs().len()];
        let old = Job::new(true, 0, d.len() as u64);
        deep(&old, &mut StopAt(crate::disk::sectors(d.clone()), &old), &want, &[]).unwrap();
        assert!(lock(&old.vols).is_empty());
        assert_eq!(lock(&old.kept).fat_heads, [(32 * 512, true), (32 * 512 + (256 << 10), true)]);
        let at = old.done.load(Ordering::Relaxed) / 512 * 512;
        let job = Job { base: old.base, ..Job::new(true, at, d.len() as u64) };
        *lock(&job.store) = std::mem::take(&mut *lock(&old.store));
        *lock(&job.kept) = std::mem::take(&mut *lock(&old.kept));
        deep(&job, &mut crate::disk::sectors(d.clone()), &want, &[]).unwrap();
        fat32_gone_found(&d, &job);
    }

    fn fat32_gone() -> Vec<u8> {
        let mut d = vec![0u8; 34 << 20];
        let (fat1, fat_len) = (32 * 512usize, 256usize << 10);
        let heap = fat1 + 2 * fat_len;
        let cl = |c: usize| heap + (c - 2) * 512;
        let mut fat = vec![0u8; 64];
        for (c, v) in [(0, 0x0FFF_FFF8u32), (1, 0x0FFF_FFFF), (2, 0x0FFF_FFFF), (3, 0x0FFF_FFFF), (4, 10), (10, 0x0FFF_FFFF), (5, 0x0FFF_FFFF)] {
            fat[c * 4..c * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        d[fat1..fat1 + 64].copy_from_slice(&fat);
        d[fat1 + fat_len..fat1 + fat_len + 64].copy_from_slice(&fat);
        let put = |d: &mut Vec<u8>, at: usize, es: &[[u8; 32]]| {
            for (k, e) in es.iter().enumerate() {
                d[at + k * 32..at + k * 32 + 32].copy_from_slice(e);
            }
        };
        put(&mut d, cl(2), &[sfn(b"SUB        ", 0x10, 3, 0), sfn(b"A       TXT", 0x20, 4, 1000)]);
        put(&mut d, cl(3), &[sfn(b".          ", 0x10, 3, 0), sfn(b"..         ", 0x10, 0, 0), sfn(b"B       TXT", 0x20, 5, 3)]);
        d[cl(4)..cl(4) + 512].fill(b'x');
        d[cl(10)..cl(10) + 488].fill(b'y');
        d[cl(5)..cl(5) + 3].copy_from_slice(b"abc");
        d
    }

    fn fat32_gone_found(d: &[u8], job: &Job) {
        let v = lock(&job.vols).clone();
        assert_eq!(v.iter().map(|v| (v.fs, v.start, v.origin)).collect::<Vec<_>>(), [("FAT32", 0, Origin::Rebuilt)]);
        let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
        assert_eq!(data(d, job, &[&top, "SUB", "B.TXT"]), b"abc");
        let a = data(d, job, &[&top, "A.TXT"]);
        assert_eq!((a.len(), a[511], a[512]), (1000, b'x', b'y'), "along the chain");
    }

    /// An exFAT entry set: file, stream, one name entry; its checksum filled in.
    fn exset(name: &str, dir: bool, first: u32, size: u64) -> Vec<u8> {
        let mut b = vec![0u8; 96];
        b[0] = 0x85;
        b[1] = 2;
        b[4] = if dir { 0x10 } else { 0x20 };
        b[32] = 0xC0;
        b[33] = 3;
        b[35] = name.len() as u8;
        b[52..56].copy_from_slice(&first.to_le_bytes());
        b[56..64].copy_from_slice(&size.to_le_bytes());
        b[64] = 0xC1;
        for (i, c) in name.encode_utf16().enumerate() {
            b[66 + i * 2..68 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        let mut sum = 0u16;
        for (i, &x) in b.iter().enumerate().filter(|(i, _)| *i != 2 && *i != 3) {
            let _ = i;
            sum = sum.rotate_right(1).wrapping_add(x as u16);
        }
        b[2..4].copy_from_slice(&sum.to_le_bytes());
        b
    }

    /// An exFAT drive formatted over: no "." entries, so the layout comes from
    /// subfolder entries landing on found folders; the root is gone.
    #[test]
    fn deep_rebuilds_exfat_folders_after_a_format() {
        sc_net::testing::host();
        let mut d = vec![0u8; 4 << 20];
        let (heap, cs) = (2usize << 20, 4096usize);
        let cl = |c: usize| heap + (c - 2) * cs;
        let mut top = Vec::new();
        for (k, n) in ["d1", "d2", "d3"].iter().enumerate() {
            top.extend(exset(n, true, 11 + k as u32, cs as u64));
        }
        top.extend(exset("f.txt", false, 20, 5));
        d[cl(10)..cl(10) + top.len()].copy_from_slice(&top);
        for k in 0..3 {
            let f = exset(&format!("x{k}.txt"), false, 21 + k as u32, 2);
            d[cl(11 + k)..cl(11 + k) + 96].copy_from_slice(&f);
            d[cl(21 + k)..cl(21 + k) + 2].copy_from_slice(b"ok");
        }
        d[cl(20)..cl(20) + 5].copy_from_slice(b"hello");
        assert!(crate::fat::exfat_set(&d[cl(10)..]));
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d.clone()), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let top = trf("rec_earlier", &[&sc_api::fmt_size(heap as u64), "exFAT"]);
        let lost = tr("rec_lost_files");
        assert_eq!(tree(&job, &[&top, lost]), ["/#10/d1/x0.txt true", "/#10/d2/x1.txt true", "/#10/d3/x2.txt true", "/#10/f.txt true"]);
        assert_eq!(data(&d, &job, &[&top, lost, "#10", "f.txt"]), b"hello");
    }

    /// NTFS formatted over with 512-byte clusters: the earlier MFT's records count
    /// their runs in 4 KiB clusters, which the pictures they point at tell; they
    /// were in use, but the current MFT holds none of them.
    #[test]
    fn deep_reads_earlier_mft_records_in_their_own_cluster_size() {
        sc_net::testing::host();
        let mut d = vec![0u8; 32 << 20];
        let base = 1usize << 20;
        let size = 16u64 << 20;
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        b[0x0D] = 1;
        b[0x28..0x30].copy_from_slice(&(size / 512 - 1).to_le_bytes());
        b[0x30..0x38].copy_from_slice(&8192u64.to_le_bytes());
        b[0x38..0x40].copy_from_slice(&8200u64.to_le_bytes());
        b[0x40] = 0xF6;
        b[510] = 0x55;
        b[511] = 0xAA;
        d[base..base + 512].copy_from_slice(&b);
        let mft = base + 8192 * 512;
        let put = |d: &mut Vec<u8>, at: usize, r: Vec<u8>| d[at..at + 1024].copy_from_slice(&r);
        put(&mut d, mft, rec(0, 1, 1, "$MFT", (5, 5), Some((8192, 128, 64 * 1024)), None));
        put(&mut d, mft + 5 * 1024, rec(5, 5, 3, ".", (5, 5), None, None));
        put(&mut d, mft + 6 * 1024, rec(6, 6, 1, "$Bitmap", (5, 5), None, Some(&[0xFF; 8])));
        // The earlier MFT, further on.
        let old = base + (10 << 20);
        for (k, n) in ["a.jpg", "b.jpg", "c.jpg"].iter().enumerate() {
            let lcn = 1000 + 10 * k;
            put(&mut d, old + (20 + k) * 1024, rec(20 + k as u32, 1, 1, n, (5, 5), Some((lcn as u64, 1, 700)), None));
            let at = base + lcn * 4096;
            d[at..at + 4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
            d[at + 600..at + 602].copy_from_slice(&[0xFF, 0xD9]);
        }
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d.clone()), &vec![true; crate::sigs::sigs().len()], &[(base as u64, size)]).unwrap();
        let lost = trf("rec_lost_mft", &[&sc_api::fmt_size(base as u64)]).replace(':', "_");
        assert_eq!(tree(&job, &[&lost]), ["/a.jpg true", "/b.jpg true", "/c.jpg true"]);
        assert_eq!(data(&d, &job, &[&lost, "b.jpg"])[..4], [0xFF, 0xD8, 0xFF, 0xE0]);
        let s = lock(&job.store);
        let e = &s.e[s.find(0, &[&lost, "a.jpg"]).unwrap() as usize];
        assert_eq!(e.state, State::Good);
        let carved = s.find(0, &[tr("rec_carved"), "jpg"]).map_or(0, |i| s.kids[i as usize].len());
        assert_eq!(carved, 0, "the named records take the signature finds' place");
    }

    /// Folders whose records are gone, named and placed by index blocks found in
    /// the pass; an entry of the wrong sequence (a reused record) names nothing.
    #[test]
    fn index_blocks_name_folders_without_records() {
        use crate::ntfs::tests::{ientry, indx_block};
        sc_net::testing::host();
        let mut d = image(true);
        let base = 1usize << 20;
        let mft = base + 4 * 4096;
        // Files in folders 30 and 31 (31 inside 30), whose own records are gone.
        d[mft + 21 * 1024..mft + 22 * 1024].copy_from_slice(&rec(21, 1, 0, "a.txt", (30, 2), None, Some(b"a")));
        d[mft + 22 * 1024..mft + 23 * 1024].copy_from_slice(&rec(22, 1, 0, "b.txt", (31, 4), None, Some(b"b")));
        let blk = base + (6 << 20);
        d[blk..blk + 4096].copy_from_slice(&indx_block(&[ientry(30, 2, 5, "Photos")], &[ientry(31, 4, 30, "2019"), ientry(31, 9, 5, "wrong")]));
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d), &[], &[(base as u64, 16 << 20)]).unwrap();
        let s = lock(&job.store);
        let vol = s.kids[0][0];
        assert!(s.find(vol, &["Photos", "a.txt"]).is_some() && s.find(vol, &["Photos", "2019", "b.txt"]).is_some(), "{:?}", s.names(vol));
    }

    /// The change journal names a folder whose record is gone, in a quick scan.
    #[test]
    fn change_journal_names_folders_without_records() {
        sc_net::testing::host();
        let mut d = image(true);
        let base = 1usize << 20;
        let mft = base + 4 * 4096;
        d[mft + 21 * 1024..mft + 22 * 1024].copy_from_slice(&rec(21, 1, 0, "a.txt", (40, 3), None, Some(b"a")));
        // $UsnJrnl in $Extend (11), its $J stream at cluster 300.
        let mut j = rec(24, 1, 1, "$UsnJrnl", (11, 11), None, None);
        let end = (0..1024).step_by(8).find(|&o| j[o..o + 4] == [0xFF; 4]).unwrap();
        let mut a = vec![0u8; 0x50];
        a[0] = 0x80;
        a[4] = 0x50;
        a[8] = 1;
        a[9] = 2;
        a[0x0A] = 0x40;
        a[0x20] = 0x48;
        a[0x30..0x38].copy_from_slice(&4096u64.to_le_bytes());
        a[0x40..0x44].copy_from_slice(&[b'$', 0, b'J', 0]);
        a[0x48..0x4C].copy_from_slice(&[0x21, 1, 0x2C, 0x01]);
        j[end..end + 0x50].copy_from_slice(&a);
        j[end + 0x50..end + 0x54].copy_from_slice(&[0xFF; 4]);
        d[mft + 24 * 1024..mft + 25 * 1024].copy_from_slice(&j);
        // One USN record: record 40 (sequence 3) is "Docs" in the root.
        let u = base + 300 * 4096;
        let name: Vec<u8> = "Docs".encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let len = (60 + name.len()).div_ceil(8) * 8;
        d[u..u + 4].copy_from_slice(&(len as u32).to_le_bytes());
        d[u + 4..u + 6].copy_from_slice(&2u16.to_le_bytes());
        d[u + 8..u + 16].copy_from_slice(&(40u64 | 3 << 48).to_le_bytes());
        d[u + 16..u + 24].copy_from_slice(&(5u64 | 5 << 48).to_le_bytes());
        d[u + 56..u + 58].copy_from_slice(&(name.len() as u16).to_le_bytes());
        d[u + 58..u + 60].copy_from_slice(&60u16.to_le_bytes());
        d[u + 60..u + 60 + name.len()].copy_from_slice(&name);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d), &[(base as u64, 16 << 20)]).unwrap();
        let s = lock(&job.store);
        let vol = s.kids[0][0];
        assert!(s.find(vol, &["Docs", "a.txt"]).is_some(), "{:?}", s.names(vol));
    }

    /// A shadow copy holding the MFT block and a data block as they were: the
    /// snapshot's folder shows the file with its old name and old content.
    #[test]
    fn shadow_copies_give_earlier_files() {
        sc_net::testing::host();
        let mut d = image(true);
        let base = 1usize << 20;
        let guid = [0x6B, 0x87, 0x08, 0x38, 0x76, 0xC1, 0x48, 0x4E, 0xB7, 0xAE, 0x04, 0x04, 0x6E, 0x6C, 0xC7, 0x52];
        let head = |d: &mut Vec<u8>, at: usize, kind: u32| {
            d[at..at + 16].copy_from_slice(&guid);
            d[at + 16..at + 20].copy_from_slice(&1u32.to_le_bytes());
            d[at + 20..at + 24].copy_from_slice(&kind.to_le_bytes());
        };
        let put64 = |d: &mut Vec<u8>, at: usize, v: u64| d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        head(&mut d, base + 0x1E00, 1);
        put64(&mut d, base + 0x1E00 + 48, 0x10_0000);
        let cat = base + 0x10_0000;
        head(&mut d, cat, 2);
        put64(&mut d, cat + 128, 2);
        d[cat + 128 + 16..cat + 128 + 32].fill(7);
        put64(&mut d, cat + 128 + 48, 133_000_000_000_000_000);
        put64(&mut d, cat + 256, 3);
        put64(&mut d, cat + 256 + 8, 0x10_4000);
        d[cat + 256 + 16..cat + 256 + 32].fill(7);
        let list = base + 0x10_4000;
        head(&mut d, list, 3);
        put64(&mut d, list + 128, 32768);
        put64(&mut d, list + 128 + 16, 0x10_8000);
        put64(&mut d, list + 160, 606_208);
        put64(&mut d, list + 160 + 16, 0x10_C000);
        // The MFT block as it was: record 20 was "old.txt", in cluster 150.
        let (mft_blk, kept) = (base + 32768, base + 0x10_8000);
        let blk: Vec<u8> = d[mft_blk..mft_blk + 16384].to_vec();
        d[kept..kept + 16384].copy_from_slice(&blk);
        d[kept + 4096..kept + 5120].copy_from_slice(&rec(20, 1, 1, "old.txt", (5, 5), Some((150, 1, 5)), None));
        d[base + 150 * 4096..base + 150 * 4096 + 5].copy_from_slice(b"new!!");
        d[base + 0x10_C000 + 8192..base + 0x10_C000 + 8197].copy_from_slice(b"older");
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(base as u64, 16 << 20)]).unwrap();
        let s = lock(&job.store);
        let vol = s.kids[0][0];
        let snap = s.names(vol).into_iter().find(|x| x.1.starts_with(&tr("rec_shadow")[..4])).expect("a snapshot folder").0;
        let f = s.find(snap, &["old.txt"]).map(|i| &s.e[i as usize]).expect("the file as it was");
        let mut out = Vec::new();
        crate::store::copy(&mut crate::disk::sectors(d.clone()), &f.data, f.size, &mut out).unwrap();
        assert_eq!(out, b"older");
        assert!(s.find(vol, &["old.txt"]).is_none(), "not in the volume as it is now");
        drop(s);
        // The deep pass does not take the kept MFT block's records for lost ones.
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d), &[], &[(base as u64, 16 << 20)]).unwrap();
        let s = lock(&job.store);
        let lost = s.find(0, &[&trf("rec_lost_mft", &[&sc_api::fmt_size(base as u64)]).replace(':', "_")]);
        assert!(lost.is_none_or(|l| s.find(l, &["old.txt"]).is_none()));
    }

    /// Volumes inside a newer one: one still whole, one whose MFT is gone (a trace).
    #[test]
    fn search_finds_older_volumes_inside_newer_ones() {
        let mut d = image(true);
        let base = 1usize << 20;
        let mut b = d[base..base + 512].to_vec();
        b[0x28..0x30].copy_from_slice(&((2u64 << 20) / 512 - 1).to_le_bytes());
        let (kept, gone) = (base + (4 << 20), base + (10 << 20));
        d[kept..kept + 512].copy_from_slice(&b);
        d[kept + 4 * 4096..kept + 4 * 4096 + 4].copy_from_slice(b"FILE");
        d[gone..gone + 512].copy_from_slice(&b);
        let s = Search { total: d.len() as u64, ..Search::default() };
        search(&mut crate::disk::sectors(d), &s).unwrap();
        let got: Vec<_> = lock(&s.found).iter().map(|v| (v.fs, v.start, v.size, v.origin)).collect();
        assert_eq!(got, [("NTFS", 1 << 20, 16 << 20, Origin::Boot), ("NTFS", kept as u64, 2 << 20, Origin::Boot), ("NTFS", gone as u64, 2 << 20, Origin::Trace)]);
    }

    /// A FAT32 volume with both boot sectors gone, laid out as a format makes it,
    /// read from what is given by hand: size, cluster size, first FAT's place.
    #[test]
    fn quick_reads_a_fat32_volume_given_by_hand() {
        sc_net::testing::host();
        let (size, start) = (40u64 << 20, 1usize << 20);
        assert!(crate::fat::manual_boot(size, 3000, 32 * 512).is_none());
        assert!(crate::fat::manual_boot(1 << 20, 512, 32 * 512).is_none(), "too small for FAT32");
        let boot = crate::fat::manual_boot(size, 512, 32 * 512).unwrap();
        let fat_len = u32::from_le_bytes(boot[0x24..0x28].try_into().unwrap()) as usize * 512;
        let mut d = vec![0u8; start + size as usize];
        let (fat1, heap) = (start + 32 * 512, start + 32 * 512 + 2 * fat_len);
        let cl = |c: usize| heap + (c - 2) * 512;
        for f in [fat1, fat1 + fat_len] {
            for (c, v) in [(0, 0x0FFF_FFF8u32), (1, 0x0FFF_FFFF), (2, 0x0FFF_FFFF), (3, 0x0FFF_FFFF)] {
                d[f + c * 4..f + c * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        d[cl(2)..cl(2) + 32].copy_from_slice(&sfn(b"NOTE    TXT", 0x20, 3, 5));
        d[cl(3)..cl(3) + 5].copy_from_slice(b"hello");
        let job = Job::new(false, 0, d.len() as u64);
        lock(&job.boots).push((start as u64, boot));
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(start as u64, size)]).unwrap();
        assert_eq!(lock(&job.vols).iter().map(|v| (v.fs, v.origin)).collect::<Vec<_>>(), [("FAT32", Origin::Manual)]);
        let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
        assert_eq!(data(&d, &job, &[&top, "NOTE.TXT"]), b"hello");
    }

    /// An exFAT volume whose boot sectors are gone, given by its heap start:
    /// the FAT and the root folder are found on the disk.
    #[test]
    fn quick_reads_an_exfat_volume_given_by_hand() {
        sc_net::testing::host();
        let (size, start, cs) = (8u64 << 20, 1usize << 20, 4096usize);
        assert!(crate::fat::manual_exfat(size, 3000, 256 * 512).is_none());
        let boot = crate::fat::manual_exfat(size, cs as u64, 256 * 512).unwrap();
        let mut d = vec![0u8; start + size as usize];
        let (fat, heap) = (start + 128 * 512, start + 256 * 512);
        let cl = |c: usize| heap + (c - 2) * cs;
        for (c, v) in [(0, 0xFFFF_FFF8u32), (1, 0xFFFF_FFFF), (2, 0xFFFF_FFFF), (3, 0xFFFF_FFFF), (4, 0xFFFF_FFFF), (5, 0xFFFF_FFFF)] {
            d[fat + c * 4..fat + c * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        d[cl(2)] = 0x3F;
        let r = cl(4);
        d[r] = 0x81;
        d[r + 20..r + 24].copy_from_slice(&2u32.to_le_bytes());
        d[r + 24..r + 32].copy_from_slice(&1u64.to_le_bytes());
        d[r + 32] = 0x82;
        d[r + 52..r + 56].copy_from_slice(&3u32.to_le_bytes());
        d[r + 64] = 0x85;
        d[r + 65] = 2;
        d[r + 68] = 0x20;
        d[r + 96] = 0xC0;
        d[r + 97] = 1;
        d[r + 99] = 8;
        d[r + 104..r + 112].copy_from_slice(&5u64.to_le_bytes());
        d[r + 116..r + 120].copy_from_slice(&5u32.to_le_bytes());
        d[r + 120..r + 128].copy_from_slice(&5u64.to_le_bytes());
        d[r + 128] = 0xC1;
        for (i, c) in "note.txt".encode_utf16().enumerate() {
            d[r + 130 + i * 2..r + 132 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        d[cl(5)..cl(5) + 5].copy_from_slice(b"hello");
        let job = Job::new(false, 0, d.len() as u64);
        lock(&job.boots).push((start as u64, boot));
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(start as u64, size)]).unwrap();
        assert_eq!(lock(&job.vols).iter().map(|v| (v.fs, v.origin)).collect::<Vec<_>>(), [("exFAT", Origin::Manual)]);
        let top = lock(&job.store).e[lock(&job.nodes)[0].1 as usize].name.clone();
        assert_eq!(data(&d, &job, &[&top, "note.txt"]), b"hello");
    }

    /// An NTFS volume whose boot sector (and its backup) is gone is read from
    /// what is given by hand: its start, size, cluster size and MFT place.
    #[test]
    fn quick_reads_an_ntfs_volume_given_by_hand() {
        sc_net::testing::host();
        let mut d = image(true);
        let mb = 1usize << 20;
        d[mb..mb + 512].fill(0);
        d[17 * mb - 512..17 * mb].fill(0);
        let job = Job::new(false, 0, d.len() as u64);
        quick(&job, &mut crate::disk::sectors(d.clone()), &[(1 << 20, 16 << 20)]).unwrap();
        assert!(lock(&job.vols).is_empty());
        assert!(manual_boot(16 << 20, 3000, 16384).is_none());
        let job = Job::new(false, 0, d.len() as u64);
        lock(&job.boots).push((1 << 20, manual_boot(16 << 20, 4096, 16384).unwrap()));
        quick(&job, &mut crate::disk::sectors(d), &[(1 << 20, 16 << 20)]).unwrap();
        assert!(names(&job).iter().any(|n| n.ends_with("/gone.txt")));
    }

    /// An image file is a disk like the drives: its volumes are read from it.
    #[test]
    fn image_file_read_as_a_disk() {
        sc_net::testing::host();
        let d = image(true);
        let p = std::env::temp_dir().join(format!("sc_rec_image_{}.img", std::process::id()));
        std::fs::write(&p, &d).unwrap();
        let desc = crate::disk::add_image(&p).unwrap();
        assert_eq!((desc.n >= crate::disk::IMAGE, desc.size, desc.bus), (true, d.len() as u64, "Image"));
        assert_eq!(crate::disk::add_image(&p).unwrap().n, desc.n, "the same file is the same disk");
        assert_eq!(crate::disk::disk_table(desc.n).unwrap().0, d.len() as u64);
        let job = Job::new(false, 0, d.len() as u64);
        let r = crate::disk::Reopen::disk(desc.n, Box::new(|| false), Box::new(|_| {})).unwrap();
        quick(&job, &mut crate::guard::Guard::new(r, d.len() as u64), &[(1 << 20, 16 << 20)]).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert!(names(&job).iter().any(|n| n.ends_with("/gone.txt")));
    }

    /// An NTFS volume formatted to exFAT: the deep scan lists both, and the old
    /// MFT's deleted file is still found.
    #[test]
    fn deep_reads_ntfs_under_a_later_exfat() {
        sc_net::testing::host();
        let mut d = image(true);
        let base = 1usize << 20;
        let mut boot = crate::fat::manual_exfat(16 << 20, 4096, 256 * 512).unwrap();
        boot[0x50..0x54].copy_from_slice(&128u32.to_le_bytes());
        d[base..base + 512].copy_from_slice(&boot);
        d[base + 64 * 1024..base + 64 * 1024 + 8].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        let job = Job::new(true, 0, d.len() as u64);
        deep(&job, &mut crate::disk::sectors(d), &vec![true; crate::sigs::sigs().len()], &[]).unwrap();
        let fs: Vec<&str> = lock(&job.vols).iter().map(|v| v.fs).collect();
        assert!(fs.contains(&"exFAT") && fs.contains(&"NTFS"), "{fs:?}");
        assert!(names(&job).iter().any(|p| p.ends_with("/gone.txt")), "{:?}", names(&job));
    }
}
