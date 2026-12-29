//! One cloning from beginning to end: what is on the source, the target cleared, the data, the
//! boot sectors that know their own place, the table last.

use crate::block::Disk;
use crate::device::{self, Hold, Info};
use crate::engine::{copy, Report, Step, Stretch, Watch};
use crate::map::coarse;
use crate::table::{self, Kind, Scheme, Table, ALIGN};
use crate::used::{Fs, Volume};
use crate::vdisk::{self, Format};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Piece {
    pub start: u64,
    pub len: u64,
    pub fs: Option<Fs>,
    /// Bytes in use; None: not known, all of it is copied.
    pub used: Option<u64>,
    /// Where they are, counted from `start`, as fine as a map of the disk shows it.
    pub map: Arc<[Range<u64>]>,
    /// The room it needs as it is: its file system may be shorter than the partition.
    pub needs: u64,
}

/// What is on a disk. With no table, one piece is all of it.
#[derive(Clone, Debug)]
pub struct Look {
    pub size: u64,
    pub sector: u32,
    pub physical: u32,
    pub table: Option<Table>,
    pub parts: Vec<Piece>,
}

pub fn look(d: &mut dyn Disk) -> io::Result<Look> {
    let (size, sector, physical) = (d.size(), d.sector(), d.physical());
    let table = table::read(d)?;
    let places = table.as_ref().map_or(vec![(0, size)], |t| t.parts.iter().map(|p| (p.start, p.len)).collect());
    let mut parts = Vec::new();
    for (start, len) in places {
        let mut v = Volume { disk: &mut *d, start, len };
        let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotConnected;
        // An unreadable beginning says nothing of the rest: it is copied as it is.
        let fs = v.detect().or_else(|e| if gone(&e) { Err(e) } else { Ok(None) })?;
        let held = match fs {
            Some(fs) => v.used(fs)?,
            None => None,
        };
        let used = held.as_ref().map(|u| u.iter().map(|r| r.end - r.start).sum());
        let map = held.map_or(one(0..len), |u| coarse(&u, size)).into();
        let needs = match fs {
            Some(fs) if used.is_some() => v.length(fs)?.min(len),
            _ => len,
        };
        parts.push(Piece { start, len, fs, used, map, needs });
    }
    Ok(Look { size, sector, physical, table, parts })
}

/// A disk, or a virtual one in a file.
#[derive(Clone, PartialEq, Debug)]
pub enum Place {
    Disk(Info),
    Image(PathBuf),
}

impl Place {
    pub fn open(&self) -> io::Result<Box<dyn Disk>> {
        Ok(match self {
            Place::Disk(i) => Box::new(device::open(i, false)?),
            Place::Image(p) => vdisk::open(p, false)?,
        })
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    /// All of it, with a table of its own.
    Disk(Info),
    /// The partition that starts there; the others stay.
    Part(Info, u64),
    File { path: PathBuf, format: Format, dynamic: bool, size: u64, sector: u32 },
}

#[derive(Clone, Debug)]
pub struct Job {
    pub from: Place,
    /// What was seen there when the target was laid out.
    pub seen: Look,
    /// One partition of it; None: all.
    pub part: Option<usize>,
    pub to: Target,
    /// The target's table; None: the source has none, or it goes into a partition.
    pub table: Option<Table>,
    /// Partitions of the source made smaller first, and how large they stay.
    pub shrink: Vec<(usize, u64)>,
    /// The partition of `table` whose file system is spread over the room it got.
    pub grow: Option<usize>,
    /// The files of the target are put in one piece each at the end.
    pub tidy: bool,
    pub mode: Mode,
}

#[derive(Debug)]
pub enum Fail {
    Stopped,
    /// Something uses this volume.
    Busy(String),
    /// A disk is not the one it was, or holds something else by now.
    Changed,
    Gone,
    Admin,
    /// This file system cannot be put in less room: what is in use is not known, or lies beyond.
    Shrink(usize),
    Io(io::Error),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Fail {
        match e.kind() {
            io::ErrorKind::Interrupted => Fail::Stopped,
            io::ErrorKind::ResourceBusy => Fail::Busy(e.to_string()),
            io::ErrorKind::NotConnected => Fail::Gone,
            io::ErrorKind::PermissionDenied if vdisk::why(&e).is_none() => Fail::Admin,
            _ => Fail::Io(e),
        }
    }
}

/// What the clone lacks though all of its data is there.
#[derive(Clone, PartialEq, Debug)]
pub enum Note {
    /// The file system did not take the new room.
    Grow(String),
    /// Its files are as scattered as on the source; empty: it was stopped.
    Tidy(String),
    /// The system keeps the target off: its identifiers are the source's.
    Offline,
    /// Two Btrfs of one identifier must not be mounted at once: the system takes them for one.
    Twins,
}

#[derive(Debug)]
pub struct Done {
    pub report: Report,
    pub notes: Vec<Note>,
}

/// The table to lay out on the target: the source's, or one of its own with a single partition
/// in it, for another disk with the identifier `id`.
pub fn base(seen: &Look, part: Option<usize>, id: [u8; 16]) -> Option<Table> {
    let mut t = seen.table.clone()?;
    if let Some(i) = part {
        let mut p = t.parts.swap_remove(i);
        if let Kind::Mbr { logical, .. } = &mut p.kind {
            *logical = false;
        }
        (p.start, p.slot) = (p.start.min(ALIGN), 0);
        t.parts = vec![p];
        match &mut t.scheme {
            Scheme::Mbr { id: own } => own.copy_from_slice(&id[..4]),
            Scheme::Gpt { id: own, .. } => *own = id,
        }
    }
    Some(t)
}

/// A random GUID, version 4.
pub fn random() -> [u8; 16] {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let mut g = [0; 16];
    // The standard library seeds its hash maps from the system's random source.
    g.chunks_mut(8).for_each(|c| c.copy_from_slice(&RandomState::new().build_hasher().finish().to_le_bytes()));
    (g[7], g[8]) = (g[7] & 0x0F | 0x40, g[8] & 0x3F | 0x80);
    g
}

/// File systems written for one sector size are not mounted on a disk with another.
pub fn tied_to_sector(fs: Fs) -> bool {
    matches!(fs, Fs::Ntfs | Fs::Fat | Fs::ExFat | Fs::Xfs)
}

fn one(r: Range<u64>) -> Vec<Range<u64>> {
    std::iter::once(r).collect()
}

/// Partition `i` of the source for a place of `len` bytes at `to`.
fn stretch(src: &mut dyn Disk, seen: &Look, i: usize, to: u64, len: u64, raw: bool) -> Result<Stretch, Fail> {
    let p = &seen.parts[i];
    let map = match p.fs {
        Some(fs) if !raw || len < p.len => Volume { disk: src, start: p.start, len: p.len }.used(fs)?,
        _ => None,
    };
    let used = match map {
        Some(m) if p.needs <= len && m.last().is_none_or(|r| r.end <= len) => m,
        _ if len < p.len => return Err(Fail::Shrink(i)),
        _ => one(0..p.len),
    };
    Ok(Stretch { from: p.start, to, len: len.min(p.len), used })
}

/// What stands between the partitions, where both disks have it free at the same place. The
/// boot loader of an MBR disk is in the first of these: it goes also when a partition after
/// it moves.
fn between(seen: &Look, t: &Table, dst: (u64, u32), raw: bool) -> Vec<Stretch> {
    let Some(old) = &seen.table else { return Vec::new() };
    if seen.sector != dst.1 || old.parts.len() != t.parts.len() {
        return Vec::new();
    }
    let (a, b) = (old.room(seen.size, seen.sector), t.room(dst.0, dst.1));
    let (mut at, end) = (a.0.max(b.0), a.1.min(b.1));
    let mut v = Vec::new();
    // Where the next partition starts on the one or the other, and where it ends on both.
    let places = old.parts.iter().zip(&t.parts).map(|(p, q)| (p.start.min(q.start), p.end().max(q.end())));
    for (i, (next, past)) in places.chain([(end, end)]).enumerate() {
        let to = if raw { next.min(end) } else { next.min(ALIGN) };
        if at < to && (raw || i == 0 && matches!(t.scheme, Scheme::Mbr { .. })) {
            v.push(Stretch { from: at, to: at, len: to - at, used: one(0..to - at) });
        }
        at = at.max(past);
    }
    v
}

/// What `used` (counted from `from`) and `held` have in common, counted from `from`; both in order.
fn common(used: &[Range<u64>], held: &[Range<u64>], from: u64) -> Vec<Range<u64>> {
    let (mut v, mut i) = (Vec::new(), 0);
    for u in used.iter().map(|u| u.start + from..u.end + from) {
        while held.get(i).is_some_and(|h| h.end <= u.start) {
            i += 1;
        }
        v.extend(held[i..].iter().take_while(|h| h.start < u.end).map(|h| h.start.max(u.start) - from..h.end.min(u.end) - from));
    }
    v
}

/// Zeros where a table or an earlier file system would be found again.
fn clear(d: &mut dyn Disk, r: Range<u64>) -> io::Result<()> {
    let zeros = vec![0; ALIGN as usize];
    let len = (r.end - r.start).min(ALIGN);
    d.write(r.start, &zeros[..len as usize])?;
    d.write(r.end - len, &zeros[..len as usize])
}

/// Reads whole sectors around a place, and writes them back if `f` changed anything there.
fn change(d: &mut dyn Disk, at: u64, len: u64, f: impl FnOnce(&mut [u8])) -> io::Result<()> {
    let s = d.sector() as u64;
    let from = at / s * s;
    let mut b = vec![0; (at + len - from).next_multiple_of(s) as usize];
    d.read(from, &mut b)?;
    let old = b.clone();
    f(&mut b[(at - from) as usize..][..len as usize]);
    if b == old {
        return Ok(());
    }
    d.write(from, &b)?;
    d.flush()?;
    let mut back = vec![0; b.len()];
    d.read(from, &mut back)?;
    if back == b { Ok(()) } else { Err(io::Error::other("a boot sector was not written")) }
}

/// A boot sector says in which sector of the disk it stands: after a move that is another.
/// One that says something else than the old place is left as it is.
fn moved(d: &mut dyn Disk, fs: Fs, at: u64, old: u64, new: u64) -> io::Result<()> {
    if old == new || !matches!(fs, Fs::Ntfs | Fs::Fat | Fs::ExFat) {
        return Ok(());
    }
    let mut b = [0; 512];
    change(d, at, 512, |s| b.copy_from_slice(s))?;
    if fs == Fs::ExFat {
        let s = 1u64 << b[108].clamp(9, 12);
        for region in [at, at + 12 * s] {
            change(d, region, 12 * s, |r| {
                if r[3..11] == *b"EXFAT   " && r[64..72] == old.to_le_bytes() {
                    r[64..72].copy_from_slice(&new.to_le_bytes());
                    let (own, sums) = r.split_at_mut(11 * s as usize);
                    let sum = own.iter().enumerate().filter(|(i, _)| ![106, 107, 112].contains(i)).fold(0u32, |a, (_, b)| a.rotate_right(1).wrapping_add(*b as u32));
                    sums.chunks_mut(4).for_each(|c| c.copy_from_slice(&sum.to_le_bytes()));
                }
            })?;
        }
        return Ok(());
    }
    let (Ok(old), Ok(new)) = (u32::try_from(old), u32::try_from(new)) else { return Ok(()) };
    let word = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
    let backup = match fs {
        Fs::Ntfs => u64::from_le_bytes(b[40..48].try_into().unwrap()),
        // FAT32 only: the field is part of the boot code in the others.
        _ if word(22) == 0 => word(50),
        _ => 0,
    } * word(11);
    let id = b;
    for place in [at, at + backup] {
        change(d, place, 512, |s| {
            if s[..0x1C] == id[..0x1C] && s[0x1C..0x20] == old.to_le_bytes() {
                s[0x1C..0x20].copy_from_slice(&new.to_le_bytes());
            }
        })?;
    }
    Ok(())
}

const DATA: [u8; 16] = [0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7];
const LINUX: [u8; 16] = [0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4];

/// The type a partition gets for what is copied into it; its own identifier stays.
fn kind_for(own: Kind, from: Option<Kind>, fs: Option<Fs>) -> Kind {
    let linux = matches!(fs, Some(Fs::Ext | Fs::Btrfs | Fs::Xfs));
    match (own, from) {
        (Kind::Gpt { id, attrs, .. }, Some(Kind::Gpt { kind, .. })) => Kind::Gpt { kind, id, attrs },
        (Kind::Mbr { active, logical, .. }, Some(Kind::Mbr { kind, .. })) => Kind::Mbr { kind, active, logical },
        (own, _) if fs.is_none() => own,
        (Kind::Gpt { id, attrs, .. }, _) => Kind::Gpt { kind: if linux { LINUX } else { DATA }, id, attrs },
        (Kind::Mbr { active, logical, .. }, _) => Kind::Mbr { kind: if linux { 0x83 } else if fs == Some(Fs::Fat) { 0x0C } else { 0x07 }, active, logical },
    }
}

/// Puts the type of a primary or GPT partition right; a logical one's stays.
fn retype(d: &mut dyn Disk, start: u64, from: Option<Kind>, fs: Option<Fs>) -> io::Result<()> {
    let Some(mut t) = table::read(d)? else { return Ok(()) };
    let Some(p) = t.parts.iter_mut().find(|p| p.start == start) else { return Ok(()) };
    let kind = kind_for(p.kind, from, fs);
    if kind == p.kind {
        return Ok(());
    }
    p.kind = kind;
    match kind {
        Kind::Gpt { .. } => t.write(d),
        Kind::Mbr { logical: true, .. } => Ok(()),
        Kind::Mbr { kind, .. } => {
            let lba = (start / d.sector() as u64) as u32;
            change(d, 446, 64, |b| b.chunks_mut(16).filter(|e| e[4] != 0 && e[8..12] == lba.to_le_bytes()).for_each(|e| e[4] = kind))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Mode {
    /// All of it, in use or not.
    pub raw: bool,
    /// Read back at the end.
    pub verify: bool,
}

/// Where on the target it goes.
pub enum Onto<'a> {
    /// A table and its partitions; without one, the source as it stands.
    All(Option<&'a Table>),
    /// (start, length) of a partition there.
    Part(u64, u64),
}

/// The copying itself, on two disks nobody else uses.
pub fn transfer(src: &mut dyn Disk, dst: &mut dyn Disk, seen: &Look, part: Option<usize>, onto: &Onto, mode: Mode, watch: &dyn Watch) -> Result<Report, Fail> {
    watch.step(Step::Prepare);
    let (size, sector) = (dst.size(), dst.sector());
    let which: Vec<usize> = part.map_or((0..seen.parts.len()).collect(), |i| vec![i]);
    let places: Vec<(u64, u64)> = match onto {
        Onto::All(Some(t)) => {
            t.check(size, sector)?;
            t.parts.iter().map(|p| (p.start, p.len)).collect()
        }
        Onto::All(None) => vec![(0, size)],
        Onto::Part(at, len) => vec![(*at, *len)],
    };
    if which.len() != places.len() {
        return Err(Fail::Changed);
    }
    // All of it is worked out before the first write.
    let mut work = Vec::new();
    if let Onto::All(Some(t)) = onto {
        if part.is_none() {
            work = between(seen, t, (size, sector), mode.raw);
        }
    }
    for (&i, &(to, len)) in which.iter().zip(&places) {
        work.push(stretch(src, seen, i, to, len, mode.raw)?);
    }
    if watch.stopped() {
        return Err(Fail::Stopped);
    }

    // On a new disk all is zeros already: so much of the source need not go there.
    if let (Some([]), Some(held)) = (dst.stored().as_deref(), src.stored()) {
        work.iter_mut().for_each(|s| s.used = common(&s.used, &held, s.from));
    }

    let whole = matches!(onto, Onto::All(_));
    if whole {
        clear(dst, 0..size / sector as u64 * sector as u64)?;
    }
    for &(to, len) in &places {
        clear(dst, to..to + len)?;
    }
    watch.step(Step::Copy);
    let r = copy(src, dst, &work, mode.verify, watch);
    if r.is_err() && !matches!(onto, Onto::All(Some(_))) {
        // Half a file system is not to be taken for a whole one. The table comes last, so with one there is nothing to be found yet.
        let _ = clear(dst, places[0].0..places[0].0 + places[0].1);
    }
    let report = r?;
    watch.step(Step::Finish);
    for (&i, &(to, _)) in which.iter().zip(&places) {
        let p = &seen.parts[i];
        if let Some(fs) = p.fs {
            moved(dst, fs, to, p.start / seen.sector as u64, to / sector as u64)?;
        }
    }
    match onto {
        Onto::All(Some(t)) => {
            t.write(dst)?;
            let back = table::read(dst)?.ok_or(Fail::Changed)?;
            if (&back.scheme, &back.parts, back.from_backup) != (&t.scheme, &t.parts, false) {
                return Err(Fail::Io(io::Error::other("the partition table was not written")));
            }
        }
        Onto::All(None) => {}
        Onto::Part(at, _) => {
            let i = which[0];
            retype(dst, *at, seen.table.as_ref().map(|t| t.parts[i].kind), seen.parts[i].fs)?;
        }
    }
    dst.flush()?;
    Ok(report)
}

/// The disk as it is now, if it is still the same one.
fn still(i: &Info) -> Result<Info, Fail> {
    device::info(&i.path).filter(|n| n.same(i)).ok_or(Fail::Changed)
}

/// The files `create` makes for a virtual disk.
pub fn files(path: &Path, format: Format, dynamic: bool) -> Vec<PathBuf> {
    let mut v = vec![path.to_path_buf()];
    if format == Format::Vmdk && !dynamic {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        v.push(path.with_file_name(format!("{stem}-flat.vmdk")));
    }
    v
}

pub fn run(job: &Job, watch: &dyn Watch) -> Result<Done, Fail> {
    if let Target::File { path, format, dynamic, size, sector } = &job.to {
        let mut dst = vdisk::create(path, *format, *size, *sector, *dynamic)?;
        let r = work(job, Some(&mut *dst), watch);
        drop(dst);
        if r.is_err() {
            // Made here, and of no use.
            files(path, *format, *dynamic).iter().for_each(|f| _ = std::fs::remove_file(f));
        }
        return r;
    }
    work(job, None, watch)
}

fn work(job: &Job, file: Option<&mut dyn Disk>, watch: &dyn Watch) -> Result<Done, Fail> {
    if !job.shrink.is_empty() {
        let Place::Disk(i) = &job.from else { return Err(Fail::Shrink(job.shrink[0].0)) };
        watch.step(Step::Shrink);
        still(i)?;
        for &(n, len) in &job.shrink {
            let p = &job.seen.parts[n];
            device::shrink(i, p.start, p.fs.ok_or(Fail::Shrink(n))?, len)?;
        }
    }
    watch.step(Step::Prepare);
    let mut holds: Vec<Hold> = Vec::new();
    // A virtual disk stays open meanwhile: the volume it is on cannot be taken for the target.
    let mut src = match &job.from {
        Place::Disk(i) => {
            let i = still(i)?;
            let r = job.part.map_or(0..i.size, |n| job.seen.parts[n].start..job.seen.parts[n].start + job.seen.parts[n].len);
            holds.push(device::hold(&i, &r)?);
            Box::new(device::open(&i, false)?) as Box<dyn Disk>
        }
        p => p.open()?,
    };
    let seen = look(&mut *src)?;
    let place = |l: &Look| -> Vec<u64> { l.parts.iter().map(|p| p.start).collect() };
    if seen.size != job.seen.size || place(&seen) != place(&job.seen) {
        return Err(Fail::Changed);
    }
    let mut own;
    let mut target = None;
    let mut onto = Onto::All(job.table.as_ref());
    let dst: &mut dyn Disk = match (&job.to, file) {
        (Target::File { .. }, Some(f)) => f,
        (Target::File { .. }, None) => return Err(Fail::Changed),
        (Target::Disk(i), _) | (Target::Part(i, _), _) => {
            let now = still(i)?;
            let mut r = 0..now.size;
            if let Target::Part(_, start) = job.to {
                let t = table::read(&mut device::open(&now, false)?)?.ok_or(Fail::Changed)?;
                let p = t.parts.iter().find(|p| p.start == start).ok_or(Fail::Changed)?;
                r = p.start..p.end();
                onto = Onto::Part(p.start, p.len);
            }
            // The running system's disk, or the source itself, is never written over.
            let itself = matches!(&job.from, Place::Disk(f) if f.path == now.path && job.part.is_none_or(|n| job.seen.parts[n].start < r.end && job.seen.parts[n].start + job.seen.parts[n].len > r.start));
            if itself || now.system && matches!(job.to, Target::Disk(_)) {
                return Err(Fail::Busy(now.path));
            }
            holds.push(device::hold(&now, &r)?);
            own = device::open(&now, true)?;
            target = Some(now);
            &mut own
        }
    };
    let report = transfer(&mut *src, dst, &seen, job.part, &onto, job.mode, watch)?;

    let mut notes = Vec::new();
    drop(src);
    drop(holds);
    if let Some(i) = target {
        let read = device::refresh(&i);
        if device::offline(&i) {
            notes.push(Note::Offline);
        }
        let copied = job.part.map_or(&seen.parts[..], |n| &seen.parts[n..=n]);
        if cfg!(not(windows)) && copied.iter().any(|p| p.fs == Some(Fs::Btrfs)) {
            notes.push(Note::Twins);
        }
        let spread = job.grow.zip(job.table.as_ref()).filter(|_| matches!(job.to, Target::Disk(_)));
        if let Some((g, t)) = spread {
            let p = &t.parts[g];
            let source = &seen.parts[job.part.unwrap_or(g)];
            if let Some(fs) = source.fs.filter(|_| p.len > source.len) {
                if let Err(e) = read.and_then(|()| device::grow(&i, p.start, fs, p.len)) {
                    notes.push(Note::Grow(e.to_string()));
                }
            }
        }
        if job.tidy && !notes.contains(&Note::Offline) {
            let start = |n: usize| match (&job.to, &job.table) {
                (Target::Part(_, at), _) => *at,
                (_, Some(t)) => t.parts[if job.part.is_some() { 0 } else { n }].start,
                _ => 0,
            };
            let todo: Vec<(u64, Fs)> = job.part.map_or((0..seen.parts.len()).collect(), |n| vec![n]).into_iter().filter_map(|n| Some((start(n), seen.parts[n].fs.filter(|fs| device::tidies(*fs))?))).collect();
            watch.step(Step::Tidy);
            for (at, fs) in todo {
                if let Err(e) = device::tidy(&i, at, fs, &|| watch.stopped()) {
                    let stopped = e.kind() == io::ErrorKind::Interrupted;
                    notes.push(Note::Tidy(if stopped { String::new() } else { e.to_string() }));
                    break;
                }
            }
        }
    }
    Ok(Done { report, notes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::Mem;
    use crate::engine::Phase;
    use crate::plan::{layout, TooSmall};
    use crate::table::tests::{gpt_table, mbr_table, MB};

    struct Quiet;
    impl Watch for Quiet {
        fn at(&self, _: Phase, _: u64, _: u64) {}
        fn stopped(&self) -> bool {
            false
        }
    }

    fn go(a: &mut Mem, b: &mut Mem, part: Option<usize>, onto: Onto, raw: bool) -> Result<Report, Fail> {
        let seen = look(a).unwrap();
        transfer(a, b, &seen, part, &onto, Mode { raw, verify: true }, &Quiet)
    }

    fn design(seen: &Look, part: Option<usize>, size: u64, grow: Option<usize>) -> Result<Option<Table>, TooSmall> {
        let t = base(seen, part, random()).unwrap();
        let lens: Vec<u64> = t.parts.iter().map(|p| p.len).collect();
        layout(&t, &lens, size, 512, 512, grow).map(Some)
    }

    fn at(d: &Mem, from: u64, len: u64) -> &[u8] {
        &d.data[from as usize..][..len as usize]
    }

    /// A FAT16 of 8 MB that thinks it starts at `hidden`, with one cluster in use.
    fn fat(hidden: u32) -> Vec<u8> {
        let mut v = vec![0; 8 << 20];
        v[..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
        for (o, w) in [(11, 512u16), (14, 1), (17, 512), (19, 16384), (22, 64)] {
            v[o..o + 2].copy_from_slice(&w.to_le_bytes());
        }
        (v[13], v[16]) = (2, 2);
        v[0x1C..0x20].copy_from_slice(&hidden.to_le_bytes());
        v[510..512].copy_from_slice(&[0x55, 0xAA]);
        // Clusters 0, 1 and 2; data starts at sector 1 + 2 * 64 + 32.
        v[512..518].fill(0xFF);
        v[161 * 512..163 * 512].fill(0x77);
        // Free, and not copied.
        v[163 * 512..165 * 512].fill(0x99);
        v
    }

    #[test]
    fn a_disk_onto_a_larger_one() {
        let mut a = Mem::new(32 * MB, 512);
        let t = gpt_table(&[(MB, 2 * MB), (4 * MB, 8 * MB)]);
        t.write(&mut a).unwrap();
        a.data[MB as usize..3 * MB as usize].fill(3);
        let f = fat(8192);
        a.data[4 * MB as usize..12 * MB as usize].copy_from_slice(&f);
        let seen = look(&mut a).unwrap();
        assert_eq!(seen.parts.iter().map(|p| (p.fs, p.used)).collect::<Vec<_>>(), [(None, None), (Some(Fs::Fat), Some(163 * 512))]);

        let to = design(&seen, None, 64 * MB, Some(0)).unwrap();
        let mut b = Mem { data: vec![0xEE; 64 << 20], sector: 512 };
        let r = go(&mut a, &mut b, None, Onto::All(to.as_ref()), false).unwrap();
        assert!(r.whole() && r.verified);
        let now = look(&mut b).unwrap();
        assert_eq!(now.table, to);
        // The one before it grew by 51 MB, so the FAT moved, and knows it.
        let start = now.parts[1].start;
        assert_eq!((now.parts[0].len, start), (53 * MB, 55 * MB));
        assert_eq!(at(&b, MB, 2 * MB), at(&a, MB, 2 * MB));
        assert_eq!(at(&b, start + 0x1C, 4), (55 * 2048u32).to_le_bytes());
        assert_eq!(at(&b, start + 32, 163 * 512 - 32), &f[32..163 * 512]);
        assert_eq!(at(&b, start + 163 * 512, 1024), [0; 1024]);
    }

    /// SC_CLONE_IMAGE: "source target megabytes". A virtual disk cloned into a new VHDX of that
    /// size, its last partition given the room: for a virtual machine to start from.
    #[test]
    #[ignore]
    fn an_image_onto_a_larger_one() {
        let said = std::env::var("SC_CLONE_IMAGE").unwrap();
        let w: Vec<&str> = said.split_whitespace().collect();
        let mut a = vdisk::open(Path::new(w[0]), false).unwrap();
        let seen = look(&mut *a).unwrap();
        let size = w[2].parse::<u64>().unwrap() << 20;
        let t = base(&seen, None, random()).unwrap();
        let lens: Vec<u64> = t.parts.iter().map(|p| p.len).collect();
        let t = layout(&t, &lens, size, 512, 512, Some(lens.len() - 1)).unwrap();
        let mut b = vdisk::create(Path::new(w[1]), Format::Vhdx, size, 512, true).unwrap();
        let r = transfer(&mut *a, &mut *b, &seen, None, &Onto::All(Some(&t)), Mode { raw: false, verify: true }, &Quiet).unwrap();
        println!("{:?}\n{} MB copied", seen.parts, r.copied >> 20);
        assert!(r.whole() && r.verified);
    }

    #[test]
    fn a_partition_into_another() {
        let mut a = Mem::new(16 * MB, 512);
        gpt_table(&[(MB, 8 * MB)]).write(&mut a).unwrap();
        a.data[MB as usize..9 * MB as usize].copy_from_slice(&fat(2048));
        let mut b = Mem::new(32 * MB, 512);
        let t = mbr_table(&[(MB, 4 * MB, false), (8 * MB, 10 * MB, false)]);
        t.write(&mut b).unwrap();
        b.data[MB as usize..5 * MB as usize].fill(5);
        go(&mut a, &mut b, Some(0), Onto::Part(8 * MB, 10 * MB), false).unwrap();
        // The neighbour and the table are untouched but for the type.
        assert!(at(&b, MB, 4 * MB).iter().all(|x| *x == 5));
        let now = table::read(&mut b).unwrap().unwrap();
        assert_eq!((now.scheme, now.parts[0].clone()), (t.scheme, t.parts[0].clone()));
        assert_eq!(now.parts[1].kind, Kind::Mbr { kind: 0x0C, active: false, logical: false });
        assert_eq!(look(&mut b).unwrap().parts[1].fs, Some(Fs::Fat));
        // No less room than the file system says it has.
        assert!(matches!(go(&mut a, &mut b, Some(0), Onto::Part(MB, 4 * MB), false), Err(Fail::Shrink(0))));
    }

    #[test]
    fn holes_are_not_copied() {
        assert_eq!(common(&[0..10, 20..30, 40..41], &[103..105, 108..125, 129..500], 100), [3..5, 8..10, 20..25, 29..30, 40..41]);
        assert_eq!(common(&[5..9, 11..12], &[], 0), []);
    }

    #[test]
    fn nothing_is_cut_off() {
        let mut a = Mem::new(16 * MB, 512);
        gpt_table(&[(MB, 8 * MB)]).write(&mut a).unwrap();
        a.data[MB as usize..9 * MB as usize].fill(9);
        let mut b = Mem { data: vec![7; 8 << 20], sector: 512 };
        assert!(matches!(go(&mut a, &mut b, Some(0), Onto::Part(MB, 4 * MB), false), Err(Fail::Shrink(0))));
        assert!(b.data.iter().all(|x| *x == 7), "written before it was found out");
    }

    #[test]
    fn what_stands_between() {
        let mut a = Mem::new(16 * MB, 512);
        a.data.iter_mut().enumerate().for_each(|(i, b)| *b = (i / 512 % 251) as u8 + 1);
        mbr_table(&[(MB, 2 * MB, false), (5 * MB, 2 * MB, false)]).write(&mut a).unwrap();
        let seen = look(&mut a).unwrap();
        let t = design(&seen, None, 16 * MB, None).unwrap();
        for raw in [false, true] {
            let mut b = Mem::new(16 * MB, 512);
            go(&mut a, &mut b, None, Onto::All(t.as_ref()), raw).unwrap();
            assert_eq!(at(&b, 0, 3 * MB), at(&a, 0, 3 * MB), "boot code and loader");
            assert_eq!(at(&b, 3 * MB, 2 * MB) == at(&a, 3 * MB, 2 * MB), raw);
            assert_eq!(b.data == a.data, raw);
        }
        // The first one takes the room of a larger disk and the second moves: the loader stays.
        let t = design(&seen, None, 32 * MB, Some(0)).unwrap();
        assert_eq!(t.as_ref().unwrap().parts[1].start, 30 * MB);
        for raw in [false, true] {
            let mut b = Mem::new(32 * MB, 512);
            go(&mut a, &mut b, None, Onto::All(t.as_ref()), raw).unwrap();
            assert_eq!(at(&b, 0, 440), at(&a, 0, 440), "boot code");
            assert_eq!(at(&b, 512, 3 * MB - 512), at(&a, 512, 3 * MB - 512), "loader and the first partition");
            assert_eq!(at(&b, 30 * MB, 2 * MB), at(&a, 5 * MB, 2 * MB));
        }
    }

    #[test]
    fn exfat_boot_region_moves() {
        let mut d = Mem::new(MB, 512);
        let sum = |r: &[u8]| r[..11 * 512].iter().enumerate().filter(|(i, _)| ![106, 107, 112].contains(i)).fold(0u32, |a, (_, b)| a.rotate_right(1).wrapping_add(*b as u32));
        for r in [0, 12 * 512] {
            d.data[r + 3..r + 11].copy_from_slice(b"EXFAT   ");
            d.data[r + 64] = 63;
            d.data[r + 108] = 9;
        }
        moved(&mut d, Fs::ExFat, 0, 63, 2048).unwrap();
        for r in d.data[..24 * 512].chunks(12 * 512) {
            assert_eq!(r[64..72], 2048u64.to_le_bytes());
            assert!(r[11 * 512..].chunks(4).all(|c| c == sum(r).to_le_bytes()));
        }
    }

    #[test]
    fn one_partition_as_a_disk() {
        let mut a = Mem::new(32 * MB, 512);
        gpt_table(&[(MB, 2 * MB), (20 * MB, 8 * MB)]).write(&mut a).unwrap();
        a.data[20 * MB as usize..28 * MB as usize].copy_from_slice(&fat(40960));
        let seen = look(&mut a).unwrap();
        assert!(design(&seen, Some(1), 9 * MB, None).is_err());
        let t = design(&seen, Some(1), 10 * MB, None).unwrap().unwrap();
        assert_ne!(t.scheme, seen.table.as_ref().unwrap().scheme);
        let mut b = Mem::new(10 * MB, 512);
        go(&mut a, &mut b, Some(1), Onto::All(Some(&t)), false).unwrap();
        let p = &look(&mut b).unwrap().parts[0];
        assert_eq!((p.start, p.len, p.fs), (MB, 8 * MB, Some(Fs::Fat)));
        assert_eq!(at(&b, MB + 0x1C, 4), 2048u32.to_le_bytes());
    }
}
