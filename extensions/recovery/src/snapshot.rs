//! A disk's recovery state on disk: its surface map, the last scan with what it
//! found and how far it got, and the volumes given by hand. Written after every
//! scan and pass (stopped ones too) to a temporary file, then swapped in for the
//! last one (kept as `.bak`), so a crash while saving leaves a whole one behind.
//! Little-endian, length-prefixed, versioned.

use crate::map::{Map, St};
use crate::scan::{lock, Job, Kept, Origin, Vol};
use crate::{ext, fat};
use crate::store::{Data, Entry, Run, State, NONE};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAGIC: &[u8; 8] = b"SCRSNAP\x03";
/// Version 2: no deep scan state for its end (`scan::Kept`).
const MAGIC_V2: &[u8; 8] = b"SCRSNAP\x02";
/// Version 1: no zero stretches either.
const MAGIC_V1: &[u8; 8] = b"SCRSNAP\x01";

const ORIGINS: [Origin; 9] = [Origin::Table, Origin::Boot, Origin::Backup, Origin::BackupGpt, Origin::Mft, Origin::Trace, Origin::Rebuilt, Origin::OldTable, Origin::Manual];
const STATES: [State; 7] = [State::Live, State::Good, State::Partial, State::Overwritten, State::Carved, State::Broken, State::Checked];

/// The part of the disk a scan read: (name, kind, start, length).
pub type Part = (String, String, u64, u64);

pub struct Snap {
    pub map: Map,
    pub scan: Option<(Job, Part)>,
    pub manual: Vec<(Vol, Vec<u8>)>,
}

/// Where disk `key`'s state is kept.
pub fn file(key: &str) -> PathBuf {
    let clean: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    (sc_api::host().config_file)(&format!("recovery/{clean}.snap"))
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn time(&mut self, t: Option<SystemTime>) {
        match t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
            Some(d) => {
                self.u8(1);
                self.u64(d.as_secs());
                self.u32(d.subsec_nanos());
            }
            None => self.u8(0),
        }
    }
    fn runs(&mut self, v: &[Run]) {
        self.u64(v.len() as u64);
        for r in v {
            self.u64(r.pos);
            self.u64(r.at.unwrap_or(u64::MAX));
            self.u64(r.len);
        }
    }
    fn vol(&mut self, v: &Vol) {
        self.str(v.fs);
        self.u64(v.start);
        self.u64(v.size);
        self.u8(ORIGINS.iter().position(|&o| o == v.origin).unwrap_or(0) as u8);
    }
    fn offsets(&mut self, v: impl ExactSizeIterator<Item = u64>) {
        self.u64(v.len() as u64);
        for x in v {
            self.u64(x);
        }
    }
    fn spans(&mut self, v: &[(u64, u64)]) {
        self.u64(v.len() as u64);
        for &(a, b) in v {
            self.u64(a);
            self.u64(b);
        }
    }
}

struct R<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    }
    /// A count of items each at least `min` bytes long: no more than the rest holds.
    fn count(&mut self, min: usize) -> Option<usize> {
        let n = self.u64()? as usize;
        (n <= (self.b.len() - self.at) / min.max(1)).then_some(n)
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.count(1)?;
        self.take(n).map(<[u8]>::to_vec)
    }
    fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
    fn time(&mut self) -> Option<Option<SystemTime>> {
        Some(match self.u8()? {
            0 => None,
            _ => {
                let (s, n) = (self.u64()?, self.u32()?);
                Some(UNIX_EPOCH + Duration::new(s, n.min(999_999_999)))
            }
        })
    }
    fn runs(&mut self) -> Option<Vec<Run>> {
        (0..self.count(24)?).map(|_| Some(Run { pos: self.u64()?, at: Some(self.u64()?).filter(|&a| a != u64::MAX), len: self.u64()? })).collect()
    }
    fn vol(&mut self) -> Option<Vol> {
        Some(Vol { fs: fs_name(&self.str()?), start: self.u64()?, size: self.u64()?, origin: *ORIGINS.get(self.u8()? as usize)? })
    }
    fn offsets(&mut self) -> Option<Vec<u64>> {
        (0..self.count(8)?).map(|_| self.u64()).collect()
    }
    fn spans(&mut self) -> Option<Vec<(u64, u64)>> {
        (0..self.count(16)?).map(|_| Some((self.u64()?, self.u64()?))).collect()
    }
}

/// The file system names a volume can carry, as the scan gives them.
fn fs_name(s: &str) -> &'static str {
    const KNOWN: [&str; 19] = ["", "NTFS", "FAT12", "FAT16", "FAT32", "exFAT", "ext2", "ext3", "ext4", "HFS+", "HFSX", "APFS", "ReFS", "XFS", "Btrfs", "squashfs", "EROFS", "BitLocker", "LUKS"];
    KNOWN.into_iter().find(|k| *k == s).unwrap_or_else(|| Box::leak(s.to_owned().into_boxed_str()))
}

/// `scan` has ended: unless stopped, it is kept as complete.
pub fn encode(map: &Map, scan: Option<(&Job, &Part)>, manual: &[(Vol, Vec<u8>)]) -> Vec<u8> {
    let mut w = W::default();
    w.0.extend_from_slice(MAGIC);
    w.u64(map.size);
    w.u64(map.parts().len() as u64);
    for &(a, b, s) in map.parts() {
        w.u64(a);
        w.u64(b);
        w.u8(s as u8);
    }
    w.u64(manual.len() as u64);
    for (v, boot) in manual {
        w.vol(v);
        w.bytes(boot);
    }
    let Some((job, part)) = scan else {
        w.u8(0);
        return w.0;
    };
    w.u8(1);
    w.str(&part.0);
    w.str(&part.1);
    w.u64(part.2);
    w.u64(part.3);
    w.u8(job.deep as u8);
    w.u64(job.from);
    w.u64(job.to);
    w.u64(job.done.load(Ordering::Relaxed));
    w.u64(job.total.load(Ordering::Relaxed));
    w.u8(!job.stop.load(Ordering::Relaxed) as u8);
    let vols = lock(&job.vols);
    w.u64(vols.len() as u64);
    for v in vols.iter() {
        w.vol(v);
    }
    drop(vols);
    let nodes = lock(&job.nodes);
    w.u64(nodes.len() as u64);
    for &(at, n) in nodes.iter() {
        w.u64(at);
        w.u32(n);
    }
    drop(nodes);
    w.spans(&lock(&job.bad_at));
    w.spans(&lock(&job.zeros));
    let s = lock(&job.store);
    w.u64(s.e.len() as u64 - 1);
    for e in &s.e[1..] {
        w.str(&e.name);
        w.u8(e.dir as u8 | (e.deleted as u8) << 1);
        w.u64(e.size);
        w.time(e.modified);
        w.u8(STATES.iter().position(|&x| x == e.state).unwrap_or(0) as u8);
        match &e.data {
            Data::None => w.u8(0),
            Data::Bytes(b) => {
                w.u8(1);
                w.bytes(b);
            }
            Data::Runs(r) => {
                w.u8(2);
                w.runs(r);
            }
            Data::Lznt1 { runs, unit } => {
                w.u8(3);
                w.runs(runs);
                w.u64(*unit);
            }
        }
    }
    // The tree as each entry's children, in order.
    for k in &s.kids {
        w.u64(k.len() as u64);
        for &c in k {
            w.u32(c);
        }
    }
    drop(s);
    w.u64(job.base);
    kept(&mut w, &lock(&job.kept));
    w.0
}

fn kept(w: &mut W, k: &Kept) {
    w.u64(k.fats.len() as u64);
    for f in &k.fats {
        w.u8(f.exfat as u8);
        w.u64(f.cluster);
        w.u64(f.heap);
        w.u64(f.clusters);
        w.bytes(&f.used);
        w.offsets(f.dirs.iter().copied());
    }
    w.u64(k.exts.len() as u64);
    for e in &k.exts {
        w.u64(e.base);
        w.u64(e.size);
        w.str(e.name);
        w.u64(e.bs);
        w.u64(e.inodes);
        w.u64(e.old.len() as u64);
        for (&a, &b) in &e.old {
            w.u32(a);
            w.u32(b);
        }
        w.offsets(e.dir_blocks.iter().copied());
    }
    for list in [&k.orphans.fat, &k.ext_dirs] {
        w.u64(list.len() as u64);
        for &(at, own, parent) in list {
            w.u64(at);
            w.u32(own);
            w.u32(parent);
        }
    }
    w.offsets(k.orphans.exfat.iter().copied());
    w.offsets(k.orphans.pieces.iter().copied());
    w.u64(k.fat_heads.len() as u64);
    for &(at, fat32) in &k.fat_heads {
        w.u64(at);
        w.u8(fat32 as u8);
    }
    w.offsets(k.seen.iter().copied());
}

fn read_kept(r: &mut R) -> Option<Kept> {
    let fats = (0..r.count(33)?).map(|_| Some(fat::Walk { exfat: r.u8()? != 0, cluster: r.u64()?, heap: r.u64()?, clusters: r.u64()?, used: r.bytes()?, dirs: r.offsets()?.into_iter().collect() })).collect::<Option<_>>()?;
    let exts = (0..r.count(56)?)
        .map(|_| {
            let (base, size, name, bs, inodes) = (r.u64()?, r.u64()?, fs_name(&r.str()?), r.u64()?, r.u64()?);
            let old = (0..r.count(8)?).map(|_| Some((r.u32()?, r.u32()?))).collect::<Option<_>>()?;
            Some(ext::Walk { base, size, name, bs, inodes, old, dir_blocks: r.offsets()?.into_iter().collect() })
        })
        .collect::<Option<_>>()?;
    let mut triples = || (0..r.count(16)?).map(|_| Some((r.u64()?, r.u32()?, r.u32()?))).collect::<Option<Vec<_>>>();
    let (fat, ext_dirs) = (triples()?, triples()?);
    let orphans = fat::Orphans { fat, exfat: r.offsets()?, pieces: r.offsets()? };
    let fat_heads = (0..r.count(9)?).map(|_| Some((r.u64()?, r.u8()? != 0))).collect::<Option<_>>()?;
    Some(Kept { fats, exts, orphans, ext_dirs, fat_heads, seen: r.offsets()?.into_iter().collect() })
}

pub fn decode(b: &[u8]) -> Option<Snap> {
    let (version, rest) = match (b.strip_prefix(MAGIC), b.strip_prefix(MAGIC_V2)) {
        (Some(r), _) => (3, r),
        (None, Some(r)) => (2, r),
        _ => (1, b.strip_prefix(MAGIC_V1)?),
    };
    let mut r = R { b: rest, at: 0 };
    let size = r.u64()?;
    let parts = (0..r.count(17)?).map(|_| Some((r.u64()?, r.u64()?, St::from_u8(r.u8()?)?))).collect::<Option<Vec<_>>>()?;
    let map = Map::from_parts(size, parts)?;
    let manual = (0..r.count(25)?).map(|_| Some((r.vol()?, r.bytes()?))).collect::<Option<Vec<_>>>()?;
    if r.u8()? == 0 {
        return Some(Snap { map, scan: None, manual });
    }
    let part = (r.str()?, r.str()?, r.u64()?, r.u64()?);
    let deep = r.u8()? != 0;
    let (from, to) = (r.u64()?, r.u64()?);
    let mut job = Job::new(deep, from, to);
    job.done.store(r.u64()?, Ordering::Relaxed);
    job.total.store(r.u64()?, Ordering::Relaxed);
    job.finished.store(true, Ordering::Relaxed);
    // A scan that ended early is a stopped one: it can go on.
    job.stop.store(r.u8()? == 0, Ordering::Relaxed);
    *lock(&job.vols) = (0..r.count(25)?).map(|_| r.vol()).collect::<Option<_>>()?;
    *lock(&job.nodes) = (0..r.count(12)?).map(|_| Some((r.u64()?, r.u32()?))).collect::<Option<_>>()?;
    *lock(&job.bad_at) = r.spans()?;
    if version >= 2 {
        *lock(&job.zeros) = r.spans()?;
    }
    let n = r.count(19)?;
    {
        let mut s = lock(&job.store);
        for _ in 0..n {
            let name = r.str()?;
            let flags = r.u8()?;
            let (size, modified) = (r.u64()?, r.time()?);
            let state = *STATES.get(r.u8()? as usize)?;
            let data = match r.u8()? {
                0 => Data::None,
                1 => Data::Bytes(r.bytes()?.into()),
                2 => Data::Runs(r.runs()?),
                3 => Data::Lznt1 { runs: r.runs()?, unit: r.u64()? },
                _ => return None,
            };
            s.add(Entry { name, parent: NONE, dir: flags & 1 != 0, deleted: flags & 2 != 0, size, modified, state, data });
        }
        let len = s.e.len() as u32;
        for p in 0..len {
            for _ in 0..r.count(4)? {
                let c = r.u32()?;
                if c >= len || c == p || s.e[c as usize].parent != NONE {
                    return None;
                }
                s.attach(c, p);
            }
        }
        s.assess(&map);
    }
    if version >= 3 {
        job.base = r.u64()?;
        *lock(&job.kept) = read_kept(&mut r)?;
    }
    Some(Snap { map, scan: Some((job, part)), manual })
}

pub fn save(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    if path.exists() {
        let _ = std::fs::rename(path, path.with_extension("bak"));
    }
    std::fs::rename(&tmp, path)
}

/// The saved state, or its backup copy when the last one is damaged.
pub fn load(path: &Path) -> Option<Snap> {
    [path.to_path_buf(), path.with_extension("bak")].iter().find_map(|p| decode(&std::fs::read(p).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_saved_and_read_back() {
        let mut map = Map::new(1 << 20);
        map.set(4096, 8192, St::Bad);
        map.set(8192, 1 << 19, St::Good);
        let job = Job::new(true, 0, 1 << 20);
        job.done.store(5000, Ordering::Relaxed);
        job.stop.store(true, Ordering::Relaxed);
        lock(&job.vols).push(Vol { fs: "NTFS", start: 0, size: 1 << 20, origin: Origin::Boot });
        lock(&job.bad_at).push((4096, 4096));
        lock(&job.zeros).push((1 << 19, 1 << 20));
        {
            let mut s = lock(&job.store);
            let top = s.folder(0, "Vol");
            lock(&job.nodes).push((0, top));
            let d = s.add(Entry { parent: top, deleted: true, ..Entry::folder("Old".into()) });
            s.add(Entry { name: "a.txt".into(), parent: d, dir: false, deleted: true, size: 5000, modified: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)), state: State::Partial, data: Data::Runs(vec![Run { pos: 0, at: Some(4096), len: 5000 }]) });
            s.add(Entry { name: "b.txt".into(), parent: top, dir: false, deleted: false, size: 3, modified: None, state: State::Live, data: Data::Bytes(b"abc".to_vec().into()) });
            // Out of the tree (a carved find a named file took the place of).
            s.add(Entry { name: "000001.jpg".into(), parent: NONE, dir: false, deleted: true, size: 9, modified: None, state: State::Carved, data: Data::None });
        }
        let manual = vec![(Vol { fs: "FAT32", start: 1 << 19, size: 1 << 19, origin: Origin::Manual }, vec![7u8; 512])];
        let part: Part = ("Disk".into(), "".into(), 0, 1 << 20);
        let b = encode(&map, Some((&job, &part)), &manual);
        let got = decode(&b).unwrap();
        assert_eq!(got.map.parts(), map.parts());
        assert_eq!(got.manual, manual);
        let (j, p) = got.scan.unwrap();
        assert_eq!(p, part);
        assert!(j.deep && j.stop.load(Ordering::Relaxed), "stopped: it can go on");
        assert_eq!(j.done.load(Ordering::Relaxed), 5000);
        assert_eq!(*lock(&j.vols), *lock(&job.vols));
        assert_eq!(*lock(&j.nodes), *lock(&job.nodes));
        assert_eq!(*lock(&j.zeros), *lock(&job.zeros));
        let (a, c) = (lock(&job.store), lock(&j.store));
        assert_eq!((c.files, c.deleted, c.e.len()), (a.files, a.deleted, a.e.len()));
        assert_eq!(c.kids, a.kids);
        let i = c.find(0, &["Vol", "Old", "a.txt"]).unwrap() as usize;
        assert_eq!((c.e[i].state, c.e[i].modified, &c.e[i].data), (State::Partial, a.e[i].modified, &a.e[i].data));
        assert_eq!(c.bad[i], 4096, "damage worked out from the map");
        assert!(decode(&b[..b.len() - 1]).is_none(), "a cut file is no state");
    }
}
