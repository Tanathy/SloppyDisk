//! FAT12/16/32 and exFAT: the directory tree walked from the root. A deleted
//! entry keeps its name (FAT: all but the first letter of the short name), first
//! cluster and size; its cluster chain is gone, so the file is taken as one
//! stretch from the first cluster, as it most often was written.

use crate::disk::ReadAt;
use crate::ntfs::Progress;
use crate::store::{Data, Entry, Run, State};
use std::collections::{HashSet, VecDeque};
use std::io;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A directory larger than this is damaged.
const MAX_DIR: u64 = 32 << 20;
/// Clusters a deleted folder is read on, at most, while they look like one.
const MAX_LOST_DIR: u64 = 256;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Fat12,
    Fat16,
    Fat32,
    ExFat,
}

#[derive(Debug)]
pub struct Geo {
    pub kind: Kind,
    pub cluster: u64,
    /// Disk offset of the first FAT, its length, and how many copies follow it.
    fat_at: u64,
    fat_len: u64,
    fats: u64,
    /// Disk offset of cluster 2.
    heap: u64,
    clusters: u64,
    /// FAT12/16: the fixed root directory (offset, length); else the root cluster.
    root_fixed: Option<(u64, u64)>,
    root: u32,
}

/// The volume a FAT or exFAT boot sector at `base` describes.
pub fn geo(base: u64, b: &[u8]) -> Option<Geo> {
    let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
    let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
    if &b[3..11] == b"EXFAT   " {
        let (bs, cs) = (b[0x6C] as u32, b[0x6D] as u32);
        if !(9..=12).contains(&bs) || bs + cs > 25 {
            return None;
        }
        let bps = 1u64 << bs;
        return Some(Geo {
            kind: Kind::ExFat,
            cluster: bps << cs,
            fat_at: base + le32(0x50) * bps,
            fat_len: le32(0x54) * bps,
            fats: b[0x6E].max(1) as u64,
            heap: base + le32(0x58) * bps,
            clusters: le32(0x5C),
            root_fixed: None,
            root: le32(0x60) as u32,
        });
    }
    let bps = le16(0x0B);
    let spc = b[0x0D] as u64;
    let (reserved, fats, root_n) = (le16(0x0E), b[0x10] as u64, le16(0x11));
    if !matches!(bps, 512 | 1024 | 2048 | 4096) || spc == 0 || !spc.is_power_of_two() || reserved == 0 || fats == 0 {
        return None;
    }
    let total = if le16(0x13) != 0 { le16(0x13) } else { le32(0x20) };
    let fat_sz = if le16(0x16) != 0 { le16(0x16) } else { le32(0x24) };
    let root_secs = (root_n * 32).div_ceil(bps);
    let first_data = reserved + fats * fat_sz + root_secs;
    let clusters = total.checked_sub(first_data)? / spc;
    let kind = match clusters {
        0..4085 => Kind::Fat12,
        4085..65525 => Kind::Fat16,
        _ => Kind::Fat32,
    };
    let root_at = base + (reserved + fats * fat_sz) * bps;
    Some(Geo {
        kind,
        cluster: spc * bps,
        fat_at: base + reserved * bps,
        fat_len: fat_sz * bps,
        fats,
        heap: base + first_data * bps,
        clusters,
        root_fixed: (kind != Kind::Fat32).then_some((root_at, root_n * 32)),
        root: if kind == Kind::Fat32 { le32(0x2C) as u32 } else { 0 },
    })
}

struct Vol {
    g: Geo,
    fat: Vec<u8>,
    /// The second FAT where it differs from the first: a damaged first one's chains.
    fat2: Option<Vec<u8>>,
    /// exFAT's allocation bitmap (else the FAT tells what is free).
    bitmap: Option<Vec<u8>>,
}

impl Vol {
    fn valid(&self, c: u32) -> bool {
        c >= 2 && (c as u64) < self.g.clusters + 2
    }

    fn next(&self, c: u32) -> u32 {
        self.entry(&self.fat, c)
    }

    /// The end-of-chain mark of the FAT's kind.
    fn end(&self, v: u32) -> bool {
        v >= match self.g.kind {
            Kind::Fat12 => 0xFF8,
            Kind::Fat16 => 0xFFF8,
            Kind::Fat32 => 0x0FFF_FFF8,
            Kind::ExFat => 0xFFFF_FFFF,
        }
    }

    /// The next cluster of a chain: from the first FAT, or where its link is
    /// free or bad, from the second.
    fn link(&self, c: u32) -> u32 {
        let v = self.next(c);
        match &self.fat2 {
            Some(f2) if !self.valid(v) && !self.end(v) => self.entry(f2, c),
            _ => v,
        }
    }

    fn entry(&self, f: &[u8], c: u32) -> u32 {
        let c = c as usize;
        let v = match self.g.kind {
            Kind::Fat12 => {
                let o = c + c / 2;
                let x = f.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as u32);
                if c & 1 == 1 { x >> 4 } else { x & 0xFFF }
            }
            Kind::Fat16 => f.get(c * 2..c * 2 + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as u32),
            Kind::Fat32 => f.get(c * 4..c * 4 + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()) & 0x0FFF_FFFF),
            Kind::ExFat => f.get(c * 4..c * 4 + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap())),
        };
        v
    }

    fn used(&self, c: u32) -> bool {
        match &self.bitmap {
            Some(bm) => {
                let i = (c - 2) as usize;
                bm.get(i / 8).is_some_and(|b| b & (1 << (i % 8)) != 0)
            }
            None => self.next(c) != 0,
        }
    }

    fn at(&self, c: u32) -> u64 {
        self.g.heap + (c as u64 - 2) * self.g.cluster
    }

    /// Clusters of a chain, merged into runs; stops at a loop or a bad link.
    fn chain(&self, first: u32, max: u64) -> Vec<Run> {
        let mut v: Vec<Run> = Vec::new();
        let mut c = first;
        let mut n = 0u64;
        while self.valid(c) && n * self.g.cluster < max {
            let at = self.at(c);
            match v.last_mut() {
                Some(r) if r.at.map(|a| a + r.len) == Some(at) => r.len += self.g.cluster,
                _ => v.push(Run { pos: n * self.g.cluster, at: Some(at), len: self.g.cluster }),
            }
            n += 1;
            c = self.link(c);
        }
        v
    }

    /// One stretch from `first`, as long as `size`.
    fn stretch(&self, first: u32, size: u64) -> Vec<Run> {
        let n = size.div_ceil(self.g.cluster).min(self.g.clusters + 2 - first as u64);
        vec![Run { pos: 0, at: Some(self.at(first)), len: n * self.g.cluster }]
    }

    fn state(&self, first: u32, size: u64) -> State {
        if size == 0 {
            return State::Good;
        }
        let n = size.div_ceil(self.g.cluster).min(self.g.clusters + 2 - first as u64);
        let used = (first..first + n as u32).filter(|&c| self.used(c)).count() as u64;
        match used {
            0 => State::Good,
            u if u == n => State::Overwritten,
            _ => State::Partial,
        }
    }

    /// A file's entry: data from its chain (live) or one stretch (deleted).
    fn file(&self, name: String, parent: u32, deleted: bool, (first, size): (u32, u64), chain: bool, modified: Option<SystemTime>) -> Entry {
        let (data, state) = if !self.valid(first) {
            (Data::None, if size == 0 { State::Good } else { State::Overwritten })
        } else if deleted {
            (Data::Runs(self.stretch(first, size)), self.state(first, size))
        } else if chain {
            (Data::Runs(self.chain(first, size)), State::Live)
        } else {
            (Data::Runs(self.stretch(first, size)), State::Live)
        };
        let state = if deleted { state } else { State::Live };
        Entry { name, parent, dir: false, deleted, size, modified, state, data }
    }
}

/// "Seconds since 1970" of a DOS date and time.
fn dos_time(date: u16, time: u16) -> Option<SystemTime> {
    let (y, m, d) = (1980 + (date >> 9) as i64, ((date >> 5) & 15) as i64, (date & 31) as i64);
    if !(1..=12).contains(&m) || d == 0 {
        return None;
    }
    // Days from 1970-01-01 (proleptic Gregorian, Howard Hinnant's algorithm).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let secs = days * 86_400 + ((time >> 11) as i64) * 3600 + (((time >> 5) & 63) as i64) * 60 + ((time & 31) as i64) * 2;
    Some(UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64))
}

/// A directory to read: where its bytes are, its entry, and whether it is deleted.
enum Dir {
    Fixed(u64, u64),
    Chain { first: u32, size: Option<u64>, deleted: bool, chain: bool },
}

fn read_dir(src: &mut dyn ReadAt, v: &Vol, d: &Dir) -> io::Result<Vec<u8>> {
    let runs = match *d {
        Dir::Fixed(at, len) => vec![Run { pos: 0, at: Some(at), len: len.min(MAX_DIR) }],
        Dir::Chain { first, size: Some(s), deleted: false, chain: false } => v.stretch(first, s.min(MAX_DIR)),
        Dir::Chain { first, deleted: false, size, .. } => v.chain(first, size.unwrap_or(MAX_DIR).min(MAX_DIR)),
        Dir::Chain { first, size, deleted: true, .. } => {
            // Read on cluster by cluster while the clusters are free and the entries go on.
            let max = size.map_or(MAX_LOST_DIR, |s| s.div_ceil(v.g.cluster).min(MAX_LOST_DIR));
            let mut out = Vec::new();
            let mut c = first;
            while v.valid(c) && ((c - first) as u64) < max && (c == first || !v.used(c)) {
                let mut b = vec![0u8; v.g.cluster as usize];
                src.read_at(v.at(c), &mut b)?;
                let end = b.chunks(32).any(|e| e[0] == 0);
                out.extend_from_slice(&b);
                if end {
                    break;
                }
                c += 1;
            }
            return Ok(out);
        }
    };
    let len: u64 = runs.iter().map(|r| r.len).sum();
    let mut b = vec![0u8; len as usize];
    crate::store::read_data(src, &Data::Runs(runs), len, 0, &mut b)?;
    Ok(b)
}

/// FAT directory entries: (name, is folder, deleted, first cluster, size, modified).
fn fat_entries(b: &[u8], fat32: bool) -> Vec<(String, bool, bool, u32, u64, Option<SystemTime>)> {
    let mut v = Vec::new();
    // Long-name parts: (characters, checksum of their short name, deleted).
    let mut lfn: Vec<(Vec<u16>, u8, bool)> = Vec::new();
    for e in b.as_chunks::<32>().0 {
        if e[0] == 0 {
            break;
        }
        let deleted = e[0] == 0xE5;
        let attr = e[11];
        if attr & 0x3F == 0x0F {
            let mut part: Vec<u16> = Vec::with_capacity(13);
            for r in [1..11, 14..26, 28..32] {
                part.extend(e[r].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
            }
            if e[0] & 0x40 != 0 && !deleted {
                lfn.clear();
            }
            lfn.push((part, e[13], deleted));
            continue;
        }
        let parts = std::mem::take(&mut lfn);
        let sum = |first: u8| e[1..11].iter().fold(first, |s, &c| s.rotate_right(1).wrapping_add(c));
        let want = parts.first().map(|p| p.1);
        // A deleted short name lost its first byte. The checksum gives it back (it
        // is one-to-one in that byte); the long name's first letter must agree.
        let first = match (deleted, want) {
            (true, Some(w)) => (0u8..=255).find(|&c| sum(c) == w).filter(|&c| {
                let l = parts.last().and_then(|p| p.0.first()).copied().unwrap_or(0);
                c > 0x20 && c != 0xE5 && (l >= 0x80 || !(l as u8).is_ascii_alphanumeric() || c == (l as u8).to_ascii_uppercase())
            }),
            _ => None,
        };
        let ok = !parts.is_empty() && parts.iter().all(|p| p.2 == deleted && Some(p.1) == want) && (if deleted { first.is_some() } else { want == Some(sum(e[0])) });
        let parts: Vec<Vec<u16>> = if ok { parts.into_iter().map(|p| p.0).collect() } else { Vec::new() };
        if attr & 0x08 != 0 {
            continue;
        }
        let short = {
            let raw = |r: std::ops::Range<usize>| e[r].iter().map(|&c| if c < 0x80 { c as char } else { '_' }).collect::<String>().trim_end().to_string();
            let mut base = raw(0..8);
            if deleted {
                base.replace_range(..1, &first.filter(u8::is_ascii_graphic).map_or("_".into(), |c| (c as char).to_string()));
            }
            let ext = raw(8..11);
            if ext.is_empty() { base } else { format!("{base}.{ext}") }
        };
        if short == "." || short == ".." {
            continue;
        }
        let long: Vec<u16> = parts.iter().rev().flatten().copied().take_while(|&c| c != 0 && c != 0xFFFF).collect();
        let name = if long.is_empty() { short } else { String::from_utf16_lossy(&long) };
        let hi = if fat32 { u16::from_le_bytes([e[20], e[21]]) as u32 } else { 0 };
        let first = (hi << 16) | u16::from_le_bytes([e[26], e[27]]) as u32;
        let size = u32::from_le_bytes(e[28..32].try_into().unwrap()) as u64;
        let modified = dos_time(u16::from_le_bytes([e[24], e[25]]), u16::from_le_bytes([e[22], e[23]]));
        v.push((name, attr & 0x10 != 0, deleted, first, size, modified));
    }
    v
}

/// exFAT entry sets: (name, is folder, deleted, first cluster, size, modified, uses FAT chain);
/// also the allocation bitmap's (cluster, length) when the root lists it.
type ExEntry = (String, bool, bool, u32, u64, Option<SystemTime>, bool);
fn exfat_entries(b: &[u8]) -> (Vec<ExEntry>, Option<(u32, u64)>) {
    let mut v = Vec::new();
    let mut bitmap = None;
    let ents: Vec<&[u8]> = b.as_chunks::<32>().0.iter().map(|e| &e[..]).collect();
    let mut i = 0;
    while i < ents.len() {
        let e = ents[i];
        let t = e[0];
        if t == 0 {
            break;
        }
        if t == 0x81 && bitmap.is_none() {
            bitmap = Some((u32::from_le_bytes(e[20..24].try_into().unwrap()), u64::from_le_bytes(e[24..32].try_into().unwrap())));
        }
        if t & 0x7F != 0x05 {
            i += 1;
            continue;
        }
        let deleted = t & 0x80 == 0;
        let n = e[1] as usize;
        let attr = u16::from_le_bytes([e[4], e[5]]);
        let ts = u32::from_le_bytes(e[12..16].try_into().unwrap());
        let set = &ents[i + 1..(i + 1 + n).min(ents.len())];
        let mut name = Vec::new();
        let mut stream = None;
        for s in set {
            // A member of the set has the same in-use bit as its file entry.
            if (s[0] & 0x80 == 0) != deleted {
                break;
            }
            match s[0] & 0x7F {
                0x40 => stream = Some((s[1], s[3] as usize, u32::from_le_bytes(s[20..24].try_into().unwrap()), u64::from_le_bytes(s[24..32].try_into().unwrap()))),
                0x41 => name.extend(s[2..32].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]]))),
                _ => {}
            }
        }
        if let Some((flags, len, first, size)) = stream {
            name.truncate(len);
            v.push((String::from_utf16_lossy(&name), attr & 0x10 != 0, deleted, first, size, dos_time((ts >> 16) as u16, ts as u16), flags & 2 == 0));
            i += 1 + set.len();
        } else {
            i += 1;
        }
    }
    (v, bitmap)
}

/// What a walk leaves for the deep scan: the volume's layout, its clusters in
/// use, and the disk offsets of the folders it read.
pub struct Walk {
    pub exfat: bool,
    pub cluster: u64,
    pub heap: u64,
    pub(crate) clusters: u64,
    pub(crate) used: Vec<u8>,
    pub dirs: HashSet<u64>,
}

impl Walk {
    fn state(&self, first: u32, size: u64) -> State {
        let n = size.div_ceil(self.cluster).min((self.clusters + 2).saturating_sub(first as u64));
        let used = (first as u64..first as u64 + n).filter(|&c| {
            let i = (c - 2) as usize;
            self.used.get(i / 8).is_some_and(|b| b & (1 << (i % 8)) != 0)
        });
        match used.count() as u64 {
            0 => State::Good,
            u if u == n => State::Overwritten,
            _ => State::Partial,
        }
    }
}

/// Walks a FAT or exFAT volume into the store under `node`.
pub fn scan(src: &mut dyn ReadAt, mut g: Geo, node: u32, p: &mut dyn Progress) -> io::Result<Walk> {
    if g.kind == Kind::ExFat {
        find_exfat(src, &mut g)?;
    }
    let mut fat = vec![0u8; g.fat_len.min(512 << 20) as usize];
    src.read_at(g.fat_at, &mut fat)?;
    let fat2 = if g.fats >= 2 {
        let mut f2 = vec![0u8; fat.len()];
        src.read_at(g.fat_at + g.fat_len, &mut f2)?;
        (f2 != fat).then_some(f2)
    } else {
        None
    };
    let mut v = Vol { g, fat, fat2, bitmap: None };
    let exfat = v.g.kind == Kind::ExFat;
    let root = match v.g.root_fixed {
        Some((at, len)) => Dir::Fixed(at, len),
        None => Dir::Chain { first: v.g.root, size: None, deleted: false, chain: true },
    };
    let mut queue = VecDeque::from([(root, node)]);
    let mut seen = HashSet::new();
    let mut dirs = HashSet::new();
    let mut done = 0u64;
    while let Some((d, parent)) = queue.pop_front() {
        if let Dir::Chain { first, .. } = d {
            if !v.valid(first) || !seen.insert(first) {
                continue;
            }
        }
        if let Dir::Chain { first, .. } = d {
            dirs.insert(v.at(first));
        }
        let b = read_dir(src, &v, &d)?;
        let lost = matches!(d, Dir::Chain { deleted: true, .. });
        let mut s = p.store();
        if exfat {
            let (ents, bm) = exfat_entries(&b);
            if let (Some((c, len)), None) = (bm, &v.bitmap) {
                if v.valid(c) {
                    let mut x = vec![0u8; len.min(512 << 20) as usize];
                    drop(s);
                    src.read_at(v.at(c), &mut x)?;
                    v.bitmap = Some(x);
                    s = p.store();
                }
            }
            for (name, dir, deleted, first, size, modified, chain) in ents {
                let deleted = deleted || lost;
                if dir {
                    let i = s.add(Entry { parent, deleted, modified, state: if deleted { State::Good } else { State::Live }, ..Entry::folder(name) });
                    queue.push_back((Dir::Chain { first, size: Some(size), deleted, chain }, i));
                } else {
                    s.add(v.file(name, parent, deleted, (first, size), chain && !deleted, modified));
                }
            }
        } else {
            let ents = fat_entries(&b, v.g.kind == Kind::Fat32);
            for (name, dir, deleted, first, size, modified) in ents {
                let deleted = deleted || lost;
                if dir {
                    let i = s.add(Entry { parent, deleted, modified, state: if deleted { State::Good } else { State::Live }, ..Entry::folder(name) });
                    queue.push_back((Dir::Chain { first, size: None, deleted, chain: true }, i));
                } else {
                    s.add(v.file(name, parent, deleted, (first, size), true, modified));
                }
            }
        }
        drop(s);
        done += 1;
        if p.step(done, done + queue.len() as u64) {
            break;
        }
    }
    let mut used = vec![0u8; (v.g.clusters as usize).div_ceil(8)];
    for c in 0..v.g.clusters as u32 {
        if v.used(c + 2) {
            used[c as usize / 8] |= 1 << (c % 8);
        }
    }
    Ok(Walk { exfat, cluster: v.g.cluster, heap: v.g.heap, clusters: v.g.clusters, used, dirs })
}

/// A FAT folder's first sector: its "." and ".." entries give (own cluster, parent cluster).
/// A FAT's first sector: media byte, then all ones up to the root (FAT32: `true`).
pub fn fat_head(s: &[u8]) -> Option<bool> {
    if !matches!(s[0], 0xF0 | 0xF8) || s[1..3] != [0xFF, 0xFF] {
        return None;
    }
    if s[3] == 0x0F && s[4..7] == [0xFF; 3] && s[7] & 0x0F == 0x0F && s[8..12] != [0; 4] {
        return Some(true);
    }
    (s[3] == 0xFF && s[4..6] != [0, 0] && s[4..8] != [0xFF; 4]).then_some(false)
}

/// A boot sector for a FAT volume whose own and backup are gone, from its two
/// FAT copies at `first` and `second` (TestDisk-like): the copies' distance is
/// the FAT's length, the root follows them, and folders in the root whose "."
/// entry is where a cluster size puts it tell that size. (volume start, sector).
pub fn rebuild_boot(src: &mut dyn ReadAt, first: u64, second: u64, fat32: bool, from: u64, to: u64) -> io::Result<Option<(u64, Vec<u8>)>> {
    let fat_len = second - first;
    let root_n = if fat32 { 0 } else { 512 };
    let root_at = second + fat_len;
    let heap = root_at + root_n * 32;
    let mut root = vec![0u8; if fat32 { 4096 } else { root_n as usize * 32 }];
    src.read_at(if fat32 { heap } else { root_at }, &mut root)?;
    let mut votes = [0u32; SIZES.len()];
    let mut s = [0u8; 512];
    for (name, dir, deleted, c, _, _) in fat_entries(&root, fat32) {
        if !dir || deleted || c < 2 || name == "." || name == ".." {
            continue;
        }
        for (k, cs) in SIZES.into_iter().enumerate() {
            let at = heap + (c as u64 - 2) * cs;
            if at + 512 <= to {
                src.read_at(at, &mut s)?;
                votes[k] += dot_dir(&s).is_some_and(|d| d.0 == c) as u32;
            }
        }
    }
    let Some(k) = (0..SIZES.len()).filter(|&k| votes[k] > 0).max_by_key(|&k| (votes[k], std::cmp::Reverse(k))) else { return Ok(None) };
    let (cs, bps) = (SIZES[k], 512u64);
    let clusters = (fat_len / if fat32 { 4 } else { 2 }).saturating_sub(2).min(to.saturating_sub(heap) / cs);
    if (fat32 && clusters < 65525) || (!fat32 && !(4085..65525).contains(&clusters)) {
        return Ok(None);
    }
    // The reserved sectors are not known: as many as Windows makes, as far as the range allows.
    let reserved = ((first - from) / bps).min(if fat32 { 32 } else { 1 });
    if reserved == 0 || !fat_len.is_multiple_of(bps) {
        return Ok(None);
    }
    let fat_secs = fat_len / bps;
    let total = reserved + 2 * fat_secs + root_n * 32 / bps + clusters * cs / bps;
    Ok(Some((first - reserved * bps, boot(cs, reserved, fat_secs, total, fat32))))
}

/// A FAT32 boot sector for a volume whose own and backup are gone, from what is
/// known of it: its size, cluster size and where its first FAT starts (bytes
/// into the volume: the reserved sectors). The FATs' length is what a format
/// gives that size (Microsoft's formula), two FATs, the root at cluster 2.
pub fn manual_boot(size: u64, cluster: u64, fat_at: u64) -> Option<Vec<u8>> {
    let (total, spc, reserved) = (size / 512, cluster / 512, fat_at / 512);
    if !cluster.is_power_of_two() || !(512..=65536).contains(&cluster) || !fat_at.is_multiple_of(512) || reserved == 0 || reserved > 0xFFFF || total <= reserved {
        return None;
    }
    let per = (256 * spc + 2) / 2;
    let fat_secs = (total - reserved).div_ceil(per);
    let clusters = (total - reserved - 2 * fat_secs) / spc;
    (65525..0x0FFF_FFF5).contains(&clusters).then(|| boot(cluster, reserved, fat_secs, total, true))
}

/// An exFAT boot sector for a volume whose own and backup are gone. The heap
/// start is what the user knows (the first folder's cluster); the FAT and the
/// root folder are left 0 for `scan` to find on the disk.
pub fn manual_exfat(size: u64, cluster: u64, heap_at: u64) -> Option<Vec<u8>> {
    if !cluster.is_power_of_two() || !(512..=(32 << 20)).contains(&cluster) || !heap_at.is_multiple_of(512) || heap_at < 24 * 512 || size <= heap_at {
        return None;
    }
    let clusters = (size - heap_at) / cluster;
    if clusters == 0 || clusters > 0xFFFF_FFF5 {
        return None;
    }
    let mut b = vec![0u8; 512];
    b[..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    b[3..11].copy_from_slice(b"EXFAT   ");
    b[0x48..0x50].copy_from_slice(&(size / 512).to_le_bytes());
    b[0x54..0x58].copy_from_slice(&(((clusters + 2) * 4).div_ceil(512) as u32).to_le_bytes());
    b[0x58..0x5C].copy_from_slice(&((heap_at / 512) as u32).to_le_bytes());
    b[0x5C..0x60].copy_from_slice(&(clusters as u32).to_le_bytes());
    b[0x68..0x6A].copy_from_slice(&0x100u16.to_le_bytes());
    b[0x6C] = 9;
    b[0x6D] = (cluster / 512).trailing_zeros() as u8;
    b[0x6E] = 1;
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    Some(b)
}

/// An exFAT FAT not where the boot sector says (a by-hand boot, a wrong
/// offset): the sector before the heap that starts with the media and end
/// entries. Root unknown: among the first clusters, the folder that holds the
/// bitmap and up-case entries.
fn find_exfat(src: &mut dyn ReadAt, g: &mut Geo) -> io::Result<()> {
    let head = |s: &[u8]| s[..8] == [0xF8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
    let mut sec = [0u8; 512];
    src.read_at(g.fat_at, &mut sec)?;
    if !head(&sec) {
        let (mut at, end) = (g.fat_at + 512, g.heap.min(g.fat_at + (256 << 20)));
        let mut buf = vec![0u8; 1 << 20];
        'find: while at < end {
            let n = buf.len().min((end - at) as usize);
            src.read_at(at, &mut buf[..n])?;
            for (i, s) in buf[..n].as_chunks::<512>().0.iter().enumerate() {
                if head(s) {
                    g.fat_at = at + i as u64 * 512;
                    break 'find;
                }
            }
            at += n as u64;
        }
    }
    if g.root < 2 {
        for c in 2..(2 + g.clusters.min(256)) {
            src.read_at(g.heap + (c - 2) * g.cluster, &mut sec)?;
            let has = |t: u8| sec.as_chunks::<32>().0.iter().any(|e| e[0] == t);
            if has(0x81) && has(0x82) {
                g.root = c as u32;
                break;
            }
        }
    }
    Ok(())
}

fn boot(cs: u64, reserved: u64, fat_secs: u64, total: u64, fat32: bool) -> Vec<u8> {
    let (bps, root_n) = (512u64, if fat32 { 0 } else { 512 });
    let mut b = vec![0u8; 512];
    b[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    b[3..11].copy_from_slice(b"MSWIN4.1");
    b[0x0B..0x0D].copy_from_slice(&(bps as u16).to_le_bytes());
    b[0x0D] = (cs / bps) as u8;
    b[0x0E..0x10].copy_from_slice(&(reserved as u16).to_le_bytes());
    b[0x10] = 2;
    b[0x11..0x13].copy_from_slice(&(root_n as u16).to_le_bytes());
    b[0x15] = 0xF8;
    b[0x20..0x24].copy_from_slice(&(total.min(u32::MAX as u64) as u32).to_le_bytes());
    if fat32 {
        b[0x24..0x28].copy_from_slice(&(fat_secs as u32).to_le_bytes());
        b[0x2C..0x30].copy_from_slice(&2u32.to_le_bytes());
        b[0x52..0x5A].copy_from_slice(b"FAT32   ");
    } else {
        b[0x16..0x18].copy_from_slice(&(fat_secs as u16).to_le_bytes());
        b[0x36..0x3E].copy_from_slice(b"FAT16   ");
    }
    b[510..512].copy_from_slice(&[0x55, 0xAA]);
    b
}

/// A sector of FAT folder entries that does not start a folder: at least two
/// named entries, nothing that is no entry before the end mark.
pub fn dir_piece(s: &[u8]) -> bool {
    let named = s.as_chunks::<32>().0.iter().take_while(|e| e[0] != 0).filter(|e| e[11] & 0x3F != 0x0F && e[0] != 0xE5).count();
    s[0] != 0 && s[0] != b'.' && named >= 2 && looks_dir(s, false)
}

pub fn dot_dir(s: &[u8]) -> Option<(u32, u32)> {
    let cl = |e: &[u8]| (u16::from_le_bytes([e[20], e[21]]) as u32) << 16 | u16::from_le_bytes([e[26], e[27]]) as u32;
    let (a, b) = (s.get(..32)?, s.get(32..64)?);
    (&a[..11] == b".          " && &b[..11] == b"..         " && a[11] & 0x10 != 0 && b[11] & 0x10 != 0 && cl(a) >= 2).then(|| (cl(a), cl(b)))
}

/// An exFAT file entry set at the start of `s`, its checksum right (a deleted
/// set's type bytes are counted with their in-use bit back).
pub fn exfat_set(s: &[u8]) -> bool {
    let n = s.get(1).copied().unwrap_or(0) as usize;
    if s[0] & 0x7F != 0x05 || !(2..=18).contains(&n) || s.len() < 32 * (n + 1) {
        return false;
    }
    let live = s[0] & 0x80;
    if (1..=n).any(|k| s[k * 32] & 0x80 != live) || s[32] & 0x7F != 0x40 || s[64] & 0x7F != 0x41 || s[35] == 0 {
        return false;
    }
    let mut sum = 0u16;
    for (i, &b) in s[..32 * (n + 1)].iter().enumerate() {
        if i == 2 || i == 3 {
            continue;
        }
        let b = if i % 32 == 0 { b | 0x80 } else { b };
        sum = sum.rotate_right(1).wrapping_add(b as u16);
    }
    sum == u16::from_le_bytes([s[2], s[3]])
}

/// A cluster that reads as folder entries up to its end mark.
fn looks_dir(b: &[u8], exfat: bool) -> bool {
    for e in b.as_chunks::<32>().0 {
        if e[0] == 0 {
            return true;
        }
        let ok = if exfat {
            matches!(e[0] & 0x7F, 0x01 | 0x02 | 0x03 | 0x05 | 0x20 | 0x21 | 0x40 | 0x41)
        } else {
            e[11] & 0x3F == 0x0F || (e[11] & 0xC0 == 0 && e[1..11].iter().all(|&c| c >= 0x20) && (e[0] >= 0x20 || e[0] == 0x05))
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Folders found on the disk by their own entries, which no file system read reached.
#[derive(Default)]
pub struct Orphans {
    /// FAT: (disk offset, own cluster, parent cluster).
    pub fat: Vec<(u64, u32, u32)>,
    /// exFAT: disk offsets of sectors starting with an entry set.
    pub exfat: Vec<u64>,
    /// FAT: sectors of folder entries without "." (a folder's later clusters).
    pub pieces: Vec<u64>,
}

const SIZES: [u64; 8] = [512, 1024, 2048, 4096, 8192, 16384, 32768, 65536];

/// Layouts (cluster size, disk offset of cluster 2) that `points` (disk offset,
/// cluster number) agree on: each point votes for one layout per cluster size,
/// the most voted wins, its points go, and so on. A layout of a read volume
/// needs one point, any other two.
fn layouts(mut points: Vec<(u64, u32)>, known: &[(u64, u64)], from: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    loop {
        let mut votes: std::collections::HashMap<(u64, u64), u32> = std::collections::HashMap::new();
        for &(at, c) in &points {
            for cs in SIZES {
                if let Some(heap) = (c as u64).checked_sub(2).and_then(|k| at.checked_sub(k * cs)).filter(|&h| h >= from) {
                    *votes.entry((cs, heap)).or_default() += 1;
                }
            }
        }
        let best = votes.into_iter().filter(|&(l, n)| n >= 2 || known.contains(&l)).max_by_key(|&(l, n)| (n, known.contains(&l), l.0));
        let Some(((cs, heap), _)) = best else { break };
        points.retain(|&(at, c)| at.checked_sub(heap).is_none_or(|d| d % cs != 0 || d / cs + 2 != c as u64));
        out.push((cs, heap));
    }
    out
}

/// One rebuilt folder: its entry in the store, its cluster, its parent's.
pub(crate) struct Node {
    pub i: u32,
    pub parent: Option<u32>,
}

/// Reads a lost folder on from its first cluster while the clusters look like
/// folder entries and no other folder starts.
fn lost_dir(src: &mut dyn ReadAt, at: u64, cs: u64, exfat: bool, starts: &HashSet<u64>) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut b = vec![0u8; cs as usize];
    for k in 0..MAX_LOST_DIR {
        let here = at + k * cs;
        if k > 0 && starts.contains(&here) {
            break;
        }
        src.read_at(here, &mut b)?;
        if k > 0 && !looks_dir(&b, exfat) {
            break;
        }
        out.extend_from_slice(&b);
        if b.chunks(32).any(|e| e[0] == 0) {
            break;
        }
    }
    Ok(out)
}

/// The folders' tree, linked bottom-up: `nodes` by cluster, each to its parent's
/// node, the root's (`None`) to `top`; a missing parent or a loop to "Lost files".
pub(crate) fn link(s: &mut crate::store::Store, nodes: &std::collections::BTreeMap<u32, Node>, top: u32, lost_name: &str) {
    let mut kids: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    let mut queue = VecDeque::new();
    for (&c, n) in nodes {
        match n.parent {
            None => queue.push_back((c, top)),
            Some(p) if p != c && nodes.contains_key(&p) => kids.entry(p).or_default().push(c),
            _ => {}
        }
    }
    let mut placed = HashSet::new();
    let mut rest = nodes.keys().copied();
    loop {
        while let Some((c, under)) = queue.pop_front() {
            if placed.insert(c) {
                s.attach(nodes[&c].i, under);
                queue.extend(kids.remove(&c).unwrap_or_default().into_iter().map(|k| (k, nodes[&c].i)));
            }
        }
        // Not reached from the root: its parent is gone, or it sits in a loop.
        let Some(c) = rest.by_ref().find(|c| !placed.contains(c)) else { break };
        queue.push_back((c, s.folder(top, lost_name)));
    }
}

/// Rebuilds folders no file system read reached (after a format: the earlier
/// tree) into folders of their own, one per layout. `node(fs, heap)` makes a
/// layout's top folder.
/// The layout of a folder alone on its line of layouts (no other folder agrees
/// with any): each cluster size puts its files somewhere else, and the right one
/// is where they start with their kind's header, or its subfolders with ".".
/// None when no size or two sizes fit equally.
fn by_contents(src: &mut dyn ReadAt, at: u64, own: u32, from: u64) -> io::Result<Option<(u64, u64)>> {
    let mut b = vec![0u8; 4096];
    src.read_at(at, &mut b)?;
    let ents = fat_entries(&b, true);
    let mut s = [0u8; 512];
    let mut best: Option<((u64, u64), u32)> = None;
    let mut tie = false;
    for cs in SIZES {
        let Some(heap) = (own as u64).checked_sub(2).and_then(|k| at.checked_sub(k * cs)).filter(|&h| h >= from) else { continue };
        let mut hits = 0;
        for (name, dir, _, c, _, _) in &ents {
            if *c < 2 || name == "." || name == ".." {
                continue;
            }
            let kind = name.rsplit_once('.').map(|x| x.1.to_ascii_lowercase());
            let sig = crate::sigs::sigs().iter().find(|g| Some(g.ext) == kind.as_deref() && g.magic.len() >= 3 && g.at + g.magic.len() <= s.len());
            if !*dir && sig.is_none() {
                continue;
            }
            src.read_at(heap + (*c as u64 - 2) * cs, &mut s)?;
            hits += match sig {
                _ if *dir => dot_dir(&s).is_some_and(|d| d.0 == *c) as u32,
                Some(g) => (s[g.at..g.at + g.magic.len()] == *g.magic) as u32,
                None => 0,
            };
        }
        match best {
            Some((_, n)) if hits == n && hits > 0 => tie = true,
            Some((_, n)) if hits <= n => {}
            _ if hits > 0 => (best, tie) = (Some(((cs, heap), hits)), false),
            _ => {}
        }
    }
    Ok(best.filter(|_| !tie).map(|b| b.0))
}

pub fn rebuild(src: &mut dyn ReadAt, o: &Orphans, walks: &[Walk], from: u64, lost_name: &str, p: &mut dyn Progress, node: &mut dyn FnMut(&str, u64) -> u32) -> io::Result<()> {
    let walked: HashSet<u64> = walks.iter().flat_map(|w| w.dirs.iter().copied()).collect();
    // FAT: the "." entry names the folder's own cluster.
    let known: Vec<(u64, u64)> = walks.iter().filter(|w| !w.exfat).map(|w| (w.cluster, w.heap)).collect();
    let starts: HashSet<u64> = o.fat.iter().map(|d| d.0).collect();
    let mut lays = layouts(o.fat.iter().map(|d| (d.0, d.1)).collect(), &known, from);
    let on = |lays: &[(u64, u64)], d: &(u64, u32, u32)| lays.iter().any(|&(cs, heap)| d.0.checked_sub(heap).is_some_and(|x| x % cs == 0 && x / cs + 2 == d.1 as u64));
    for d in o.fat.iter().filter(|d| !walked.contains(&d.0)) {
        if !on(&lays, d) {
            if let Some(l) = by_contents(src, d.0, d.1, from)? {
                lays.push(l);
            }
        }
    }
    for (cs, heap) in lays {
        let walk = walks.iter().find(|w| !w.exfat && w.cluster == cs && w.heap == heap);
        let dirs: Vec<_> = o.fat.iter().filter(|d| !walked.contains(&d.0) && d.0.checked_sub(heap).is_some_and(|x| x % cs == 0 && x / cs + 2 == d.1 as u64)).collect();
        if dirs.is_empty() {
            continue;
        }
        let top = node("FAT", heap);
        let mut nodes = std::collections::BTreeMap::new();
        for &&(_, own, parent) in &dirs {
            let i = p.store().add(Entry { deleted: true, state: State::Good, ..Entry::folder(format!("#{own}")) });
            nodes.insert(own, Node { i, parent: (parent >= 2).then_some(parent) });
        }
        let mut taken = HashSet::new();
        for &&(at, own, _) in &dirs {
            let b = lost_dir(src, at, cs, false, &starts)?;
            taken.extend((0..b.len() as u64 / cs).map(|k| at + k * cs));
            let mut s = p.store();
            for (name, dir, _, first, size, modified) in fat_entries(&b, true) {
                put(&mut s, &nodes, nodes[&own].i, name, dir, first, size, modified, cs, heap, walk);
            }
            drop(s);
            if p.step(0, 0) {
                return Ok(());
            }
        }
        // A fragmented folder's later clusters: the FAT that chained them is gone,
        // so each run of them is a folder of its own, named by its first cluster.
        let mut pieces: Vec<u64> = o.pieces.iter().copied().filter(|&at| at.checked_sub(heap).is_some_and(|x| x % cs == 0) && !walked.contains(&at) && !starts.contains(&at)).collect();
        pieces.sort_unstable();
        for at in pieces {
            if taken.contains(&at) {
                continue;
            }
            let b = lost_dir(src, at, cs, false, &starts)?;
            taken.extend((0..b.len() as u64 / cs).map(|k| at + k * cs));
            let own = ((at - heap) / cs + 2) as u32;
            if nodes.contains_key(&own) {
                continue;
            }
            let i = p.store().add(Entry { deleted: true, state: State::Good, ..Entry::folder(format!("#{own}")) });
            nodes.insert(own, Node { i, parent: Some(0) });
            let mut s = p.store();
            for (name, dir, _, first, size, modified) in fat_entries(&b, true) {
                put(&mut s, &nodes, i, name, dir, first, size, modified, cs, heap, walk);
            }
        }
        link(&mut p.store(), &nodes, top, lost_name);
    }
    // exFAT: a folder has no "." entry; the layout comes from a read volume, or
    // from subfolder entries whose first cluster lands on a found folder.
    let mut sets: Vec<u64> = o.exfat.clone();
    sets.sort_unstable();
    if sets.is_empty() {
        return Ok(());
    }
    let mut lays: Vec<(u64, u64)> = walks.iter().filter(|w| w.exfat).map(|w| (w.cluster, w.heap)).collect();
    if lays.is_empty() {
        let mut refs = Vec::new();
        let mut b = vec![0u8; 4096];
        for &at in sets.iter().take(4096) {
            src.read_at(at, &mut b)?;
            refs.extend(exfat_entries(&b).0.into_iter().filter(|e| e.1 && e.3 >= 2).map(|e| (e.3, at)));
            if refs.len() >= 64 {
                break;
            }
        }
        let mut votes: std::collections::HashMap<(u64, u64), u32> = std::collections::HashMap::new();
        for &(f, holder) in refs.iter().take(64) {
            for cs in SIZES {
                // A folder never holds itself.
                for &at in sets.iter().take(4096).filter(|&&at| at != holder) {
                    if let Some(heap) = at.checked_sub((f as u64 - 2) * cs).filter(|&h| h >= from) {
                        *votes.entry((cs, heap)).or_default() += 1;
                    }
                }
            }
        }
        lays.extend(votes.into_iter().filter(|&(_, n)| n >= 3).max_by_key(|&(l, n)| (n, l.0)).map(|x| x.0));
    }
    for (cs, heap) in lays {
        let walk = walks.iter().find(|w| w.exfat && w.cluster == cs && w.heap == heap);
        let cand: Vec<u64> = sets.iter().copied().filter(|&at| !walked.contains(&at) && at.checked_sub(heap).is_some_and(|x| x % cs == 0)).collect();
        if cand.is_empty() {
            continue;
        }
        let clus = |at: u64| ((at - heap) / cs + 2) as u32;
        // First clusters subfolder entries point at: a found cluster there starts a folder.
        let mut b = vec![0u8; cs as usize];
        let mut refs = HashSet::new();
        for &at in &cand {
            src.read_at(at, &mut b)?;
            refs.extend(exfat_entries(&b).0.into_iter().filter(|e| e.1).map(|e| e.3));
        }
        let firsts: HashSet<u64> = cand.iter().copied().filter(|&at| refs.contains(&clus(at))).collect();
        let mut taken = HashSet::new();
        let mut dirs = Vec::new();
        for &at in &cand {
            if taken.contains(&at) {
                continue;
            }
            let d = lost_dir(src, at, cs, true, &firsts)?;
            for k in 0..d.len() as u64 / cs {
                taken.insert(at + k * cs);
            }
            dirs.push((at, d));
        }
        let top = node("exFAT", heap);
        let mut nodes = std::collections::BTreeMap::new();
        for (at, _) in &dirs {
            let i = p.store().add(Entry { deleted: true, state: State::Good, ..Entry::folder(format!("#{}", clus(*at))) });
            // The parent is set when a folder's entry names this one.
            nodes.insert(clus(*at), Node { i, parent: Some(u32::MAX - 1) });
        }
        for (at, d) in &dirs {
            let own = clus(*at);
            let mut s = p.store();
            for (name, dir, _, first, size, modified, _) in exfat_entries(d).0 {
                if dir {
                    if let Some(n) = nodes.get_mut(&first).filter(|n| n.parent == Some(u32::MAX - 1)) {
                        n.parent = Some(own);
                        let e = &mut s.e[n.i as usize];
                        (e.name, e.modified) = (name, modified);
                        continue;
                    }
                }
                put(&mut s, &nodes, nodes[&own].i, name, dir, first, size, modified, cs, heap, walk);
            }
        }
        link(&mut p.store(), &nodes, top, lost_name);
    }
    Ok(())
}

/// An entry of a rebuilt folder: a file as one stretch from its first cluster
/// (the FAT that chained it is gone), a subfolder by name unless found itself.
#[allow(clippy::too_many_arguments)]
fn put(s: &mut crate::store::Store, nodes: &std::collections::BTreeMap<u32, Node>, parent: u32, name: String, dir: bool, first: u32, size: u64, modified: Option<SystemTime>, cs: u64, heap: u64, walk: Option<&Walk>) {
    if dir {
        if nodes.contains_key(&first) {
            let i = nodes[&first].i;
            let e = &mut s.e[i as usize];
            if e.name.starts_with('#') {
                (e.name, e.modified) = (name, modified);
            }
        } else {
            s.add(Entry { parent, deleted: true, modified, state: State::Good, ..Entry::folder(name) });
        }
        return;
    }
    let (data, state) = if first < 2 {
        (Data::None, if size == 0 { State::Good } else { State::Overwritten })
    } else {
        let at = heap + (first as u64 - 2) * cs;
        (Data::Runs(vec![Run { pos: 0, at: Some(at), len: size.div_ceil(cs) * cs }]), walk.map_or(State::Good, |w| w.state(first, size)))
    };
    s.add(Entry { name, parent, dir: false, deleted: true, size, modified, state, data });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use std::sync::{Mutex, MutexGuard};

    pub struct P(pub Mutex<Store>);
    impl Progress for P {
        fn step(&mut self, _: u64, _: u64) -> bool {
            false
        }
        fn store(&mut self) -> MutexGuard<'_, Store> {
            self.0.lock().unwrap()
        }
    }

    fn sfn(name: &[u8; 11], attr: u8, first: u32, size: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(name);
        e[11] = attr;
        e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        e[24..26].copy_from_slice(&((44 << 9) | (3 << 5) | 15u16).to_le_bytes());
        e
    }

    fn lfn(name: &str, deleted: bool, sfn: &[u8; 11]) -> [u8; 32] {
        let mut w: Vec<u16> = name.encode_utf16().collect();
        w.push(0);
        w.resize(13, 0xFFFF);
        let mut e = [0u8; 32];
        e[0] = if deleted { 0xE5 } else { 0x41 };
        e[11] = 0x0F;
        e[13] = sfn.iter().fold(0u8, |s, &c| s.rotate_right(1).wrapping_add(c));
        let mut k = 0;
        for r in [1..11, 14..26, 28..32] {
            for o in r.step_by(2) {
                e[o..o + 2].copy_from_slice(&w[k].to_le_bytes());
                k += 1;
            }
        }
        e
    }

    /// A small FAT32 volume: a live folder, a deleted file with a long name, a deleted folder.
    #[test]
    fn fat32_tree_and_deleted_files() {
        let mut d = vec![0u8; 4 << 20];
        let b = &mut d[..512];
        b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        b[0x0D] = 1;
        b[0x0E..0x10].copy_from_slice(&32u16.to_le_bytes());
        b[0x10] = 1;
        b[0x20..0x24].copy_from_slice(&8192u32.to_le_bytes());
        b[0x24..0x28].copy_from_slice(&64u32.to_le_bytes());
        b[0x2C..0x30].copy_from_slice(&2u32.to_le_bytes());
        b[0x52..0x5A].copy_from_slice(b"FAT32   ");
        b[510] = 0x55;
        b[511] = 0xAA;
        let mut g = geo(0, &d[..512]).unwrap();
        // Tiny on purpose: the cluster count decides the type, forced here.
        g.kind = Kind::Fat32;
        g.root_fixed = None;
        g.root = 2;
        let heap = g.heap as usize;
        let fat = 32 * 512;
        let set = |d: &mut Vec<u8>, c: usize, v: u32| d[fat + c * 4..fat + c * 4 + 4].copy_from_slice(&v.to_le_bytes());
        set(&mut d, 2, 0x0FFF_FFFF);
        set(&mut d, 3, 0x0FFF_FFFF);
        // Cluster 11 used again by something else.
        set(&mut d, 11, 0x0FFF_FFFF);
        let cl = |c: usize| heap + (c - 2) * 512;
        let root = cl(2);
        let ents = [sfn(b"DOCS       ", 0x10, 3, 0), lfn("Holiday.jpeg", true, b"HOLIDA~1JPG"), { let mut e = sfn(b"HOLIDA~1JPG", 0x20, 10, 1000); e[0] = 0xE5; e }, { let mut e = sfn(b"OLD        ", 0x10, 20, 0); e[0] = 0xE5; e }];
        for (i, e) in ents.iter().enumerate() {
            d[root + i * 32..root + i * 32 + 32].copy_from_slice(e);
        }
        d[cl(10)..cl(10) + 1000].fill(b'J');
        let docs = cl(3);
        d[docs..docs + 32].copy_from_slice(&sfn(b".          ", 0x10, 3, 0));
        d[docs + 32..docs + 64].copy_from_slice(&sfn(b"..         ", 0x10, 0, 0));
        d[docs + 64..docs + 96].copy_from_slice(&sfn(b"README  TXT", 0x20, 4, 5));
        d[cl(4)..cl(4) + 5].copy_from_slice(b"hello");
        set(&mut d, 4, 0x0FFF_FFFF);
        let old = cl(20);
        d[old..old + 32].copy_from_slice(&sfn(b".          ", 0x10, 20, 0));
        d[old + 32..old + 64].copy_from_slice(&{ let mut e = sfn(b"NOTE    TXT", 0x20, 21, 3); e[0] = 0xE5; e });
        let mut p = P(Mutex::new(Store::default()));
        let node = p.0.lock().unwrap().folder(0, "Vol");
        let mut src = crate::disk::sectors(d);
        scan(&mut src, g, node, &mut p).unwrap();
        let s = p.0.into_inner().unwrap();
        let get = |p: &[&str]| s.find(0, p).map(|i| &s.e[i as usize]);
        let f = get(&["Vol", "Holiday.jpeg"]).expect("long name of a deleted file");
        assert_eq!((f.deleted, f.state, f.size), (true, State::Partial, 1000));
        let mut out = Vec::new();
        crate::store::copy(&mut src, &f.data, f.size, &mut out).unwrap();
        assert!(out.iter().all(|&c| c == b'J'));
        assert_eq!(get(&["Vol", "DOCS", "README.TXT"]).map(|e| e.state), Some(State::Live));
        assert_eq!(get(&["Vol", "_LD", "_OTE.TXT"]).map(|e| (e.deleted, e.state)), Some((true, State::Good)));
        assert!(f.modified.is_some());
    }

    #[test]
    fn exfat_sets() {
        let mut b = vec![0u8; 32 * 6];
        b[0] = 0x81;
        b[20..24].copy_from_slice(&2u32.to_le_bytes());
        b[24..32].copy_from_slice(&100u64.to_le_bytes());
        // Deleted file entry with its stream and name.
        b[32] = 0x05;
        b[33] = 2;
        b[64] = 0x40;
        b[65] = 3;
        b[67] = 5;
        b[84..88].copy_from_slice(&7u32.to_le_bytes());
        b[88..96].copy_from_slice(&1234u64.to_le_bytes());
        b[96] = 0x41;
        for (i, c) in "a.txt".encode_utf16().enumerate() {
            b[98 + i * 2..100 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        let (v, bm) = exfat_entries(&b);
        assert_eq!(bm, Some((2, 100)));
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].0.as_str(), v[0].2, v[0].3, v[0].4, v[0].6), ("a.txt", true, 7, 1234, false));
        assert!(dos_time(0x5821, 0).is_some());
    }
}
