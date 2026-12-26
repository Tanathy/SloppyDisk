//! Which bytes of a partition its file system uses. Whatever is in doubt (unknown features,
//! not closed properly, a structure that does not add up) gives None, and all of it is copied.

use crate::block::Disk;
use std::collections::HashSet;
use std::io;
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fs {
    Ntfs,
    Fat,
    ExFat,
    Ext,
    Btrfs,
    Xfs,
}

impl Fs {
    pub fn name(self) -> &'static str {
        match self {
            Fs::Ntfs => "NTFS",
            Fs::Fat => "FAT",
            Fs::ExFat => "exFAT",
            Fs::Ext => "ext4",
            Fs::Btrfs => "Btrfs",
            Fs::Xfs => "XFS",
        }
    }
}

/// A partition, read at any place and length.
pub struct Volume<'a> {
    pub disk: &'a mut dyn Disk,
    pub start: u64,
    pub len: u64,
}

fn u16le(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn u32le(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn u16be(b: &[u8], o: usize) -> u64 {
    u16::from_be_bytes([b[o], b[o + 1]]) as u64
}
fn u32be(b: &[u8], o: usize) -> u64 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) as u64
}
fn u64be(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

/// No structure asked for at once is larger; a damaged length asks for no more.
const MOST: u64 = 1 << 30;

impl Volume<'_> {
    pub fn read(&mut self, at: u64, len: u64) -> io::Result<Vec<u8>> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "outside the partition");
        if len > MOST || at.checked_add(len).is_none_or(|e| e > self.len) {
            return Err(bad());
        }
        let s = self.disk.sector() as u64;
        let (from, skip) = ((self.start + at) / s * s, (self.start + at) % s);
        let mut b = vec![0; (skip + len).next_multiple_of(s) as usize];
        self.disk.read(from, &mut b)?;
        b.drain(..skip as usize);
        b.truncate(len as usize);
        Ok(b)
    }

    /// The file system at the partition's start.
    pub fn detect(&mut self) -> io::Result<Option<Fs>> {
        if self.len < 0x11000 {
            return Ok(None);
        }
        let b = self.read(0, 0x11000)?;
        let signed = b[510..512] == [0x55, 0xAA];
        Ok(match () {
            _ if &b[3..11] == b"NTFS    " && signed => Some(Fs::Ntfs),
            _ if &b[3..11] == b"EXFAT   " && signed => Some(Fs::ExFat),
            _ if b.starts_with(b"XFSB") => Some(Fs::Xfs),
            _ if &b[0x10040..0x10048] == b"_BHRfS_M" => Some(Fs::Btrfs),
            _ if u16le(&b, 0x438) == 0xEF53 => Some(Fs::Ext),
            _ if signed && matches!(b[0], 0xEB | 0xE9) && Bpb::read(&b).is_some() => Some(Fs::Fat),
            _ => None,
        })
    }

    /// The used stretches, in order; None: not safe to tell.
    pub fn used(&mut self, fs: Fs) -> io::Result<Option<Vec<Range<u64>>>> {
        let map = match fs {
            Fs::Ntfs => self.ntfs(),
            Fs::Fat => self.fat(),
            Fs::ExFat => self.exfat(),
            Fs::Ext => self.ext(),
            Fs::Btrfs => self.btrfs(),
            Fs::Xfs => self.xfs(),
        };
        match map {
            Ok(m) => Ok(m.map(|m| join(m, self.len))),
            // A structure that points outside, or cannot be read: all of it is copied, and what is bad shows there.
            Err(e) if e.kind() != io::ErrorKind::NotConnected => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// How long the file system says it is: with less room than that it is broken.
    pub fn length(&mut self, fs: Fs) -> io::Result<u64> {
        let b = self.read(0, 0x11000.min(self.len))?;
        if b.len() < 0x11000 {
            return Ok(self.len);
        }
        let sized = |n: u64, unit: u64| n.saturating_mul(unit);
        Ok(match fs {
            // One more: the boot sector's copy.
            Fs::Ntfs => sized(u64le(&b, 40).saturating_add(1), u16le(&b, 11)),
            Fs::Fat => Bpb::read(&b).map_or(self.len, |p| p.sectors * p.sector),
            Fs::ExFat => sized(u64le(&b, 72), 1 << b[108].min(12)),
            Fs::Ext => {
                let high = if u32le(&b, 1024 + 96) & 0x80 != 0 { u32le(&b, 1024 + 0x150) << 32 } else { 0 };
                sized(u32le(&b, 1024 + 4) | high, 1024 << u32le(&b, 1024 + 24).min(6))
            }
            Fs::Btrfs => u64le(&b, 0x10000 + 0xC9 + 8),
            Fs::Xfs => sized(u64be(&b, 8), u32be(&b, 4)),
        })
    }

    fn ntfs(&mut self) -> io::Result<Option<Vec<Range<u64>>>> {
        let b = self.read(0, 512)?;
        // Clusters over 64 KB are stored as a power of two, negative.
        let sector = u16le(&b, 11);
        let per = if b[13] > 128 { 1u64.checked_shl(256 - b[13] as u32).unwrap_or(0) } else { b[13] as u64 };
        let (cluster, sectors) = (sector * per, u64le(&b, 40));
        let record = match b[64] as i8 {
            n if n > 0 => n as u64 * cluster,
            n => 1u64.checked_shl(-(n as i32) as u32).unwrap_or(0),
        };
        if !matches!(sector, 512 | 1024 | 2048 | 4096) || !cluster.is_power_of_two() || cluster > 2 << 20 || !(1024..=4096).contains(&record) || sectors.checked_mul(sector).is_none_or(|n| n > self.len) {
            return Ok(None);
        }
        let mft = u64le(&b, 48).saturating_mul(cluster);
        // The table's own first run must hold the records read here.
        let Some(own) = self.record(mft, record, 0)?.and_then(|r| data_runs(&r)) else { return Ok(None) };
        if own.0.first().is_none_or(|r| r.1 * cluster < 7 * record) {
            return Ok(None);
        }
        // $Volume says whether it was closed properly; if not, the bitmap may be behind the log.
        let Some(volume) = self.record(mft, record, 3)? else { return Ok(None) };
        let dirty = attribute(&volume, 0x70).filter(|a| a[8] == 0).and_then(|a| a.get(u16le(a, 20) as usize + 10..)).is_none_or(|v| v.is_empty() || v[0] & 1 != 0);
        let Some((runs, size)) = self.record(mft, record, 6)?.and_then(|r| data_runs(&r)) else { return Ok(None) };
        let clusters = sectors * sector / cluster;
        if dirty || size < clusters.div_ceil(8) || size > MOST {
            return Ok(None);
        }
        let mut map = Vec::new();
        for (at, n) in runs {
            let Some(at) = at else { return Ok(None) };
            map.extend(self.read(at.saturating_mul(cluster), n.saturating_mul(cluster))?);
        }
        if (map.len() as u64) < clusters.div_ceil(8) {
            return Ok(None);
        }
        let mut v = bits(&map, clusters, 0, cluster);
        // The boot sector's copy stands after the last cluster, at the partition's end.
        v.push(clusters * cluster..(sectors + 1) * sector);
        Ok(Some(v))
    }

    /// An MFT record, its sector ends put back.
    fn record(&mut self, mft: u64, size: u64, n: u64) -> io::Result<Option<Vec<u8>>> {
        let mut r = self.read(mft.saturating_add(n * size), size)?;
        let (at, count) = (u16le(&r, 4) as usize, u16le(&r, 6) as usize);
        if &r[..4] != b"FILE" || count != r.len() / 512 + 1 || at + count * 2 > 512 {
            return Ok(None);
        }
        for i in 1..count {
            let end = i * 512 - 2;
            if r[end..end + 2] != r[at..at + 2] {
                return Ok(None);
            }
            r.copy_within(at + i * 2..at + i * 2 + 2, end);
        }
        Ok(Some(r))
    }

    fn fat(&mut self) -> io::Result<Option<Vec<Range<u64>>>> {
        let b = self.read(0, 512)?;
        let Some(p) = Bpb::read(&b) else { return Ok(None) };
        if p.sectors * p.sector > self.len {
            return Ok(None);
        }
        // FAT32 may keep only one of its tables up to date.
        let live = if p.bits == 32 && u16le(&b, 40) & 0x80 != 0 { u16le(&b, 40) & 0xF } else { 0 };
        let table = self.read((p.reserved + live * p.fat) * p.sector, ((p.clusters + 2) * p.bits).div_ceil(8))?;
        let mut v = Vec::new();
        v.push(0..p.data * p.sector);
        let cluster = p.per * p.sector;
        for c in 2..p.clusters + 2 {
            let i = c as usize;
            let (e, bad) = match p.bits {
                12 => ((u16le(&table, i * 3 / 2) >> (4 * (i & 1))) & 0xFFF, 0xFF7),
                16 => (u16le(&table, i * 2), 0xFFF7),
                _ => (u32le(&table, i * 4) & 0x0FFF_FFFF, 0x0FFF_FFF7),
            };
            if e != 0 && e != bad {
                let at = p.data * p.sector + (c - 2) * cluster;
                push(&mut v, at..at + cluster);
            }
        }
        Ok(Some(v))
    }

    fn exfat(&mut self) -> io::Result<Option<Vec<Range<u64>>>> {
        let b = self.read(0, 512)?;
        if !(9..=12).contains(&b[108]) || b[109] > 25 - b[108] {
            return Ok(None);
        }
        let (sector, cluster) = (1u64 << b[108], 1u64 << (b[108] + b[109]));
        let (sectors, fat, heap, clusters, root) = (u64le(&b, 72), u32le(&b, 80), u32le(&b, 88) * sector, u32le(&b, 92), u32le(&b, 96));
        let flags = u16le(&b, 106);
        // Bit 1: not closed properly. Two tables: only on Windows CE.
        if flags & 2 != 0 || b[110] != 1 || sectors.checked_mul(sector).is_none_or(|n| n > self.len) || heap + clusters * cluster > self.len {
            return Ok(None);
        }
        let table = self.read(fat * sector, (clusters + 2) * 4)?;
        let place = |c: u64| (2..clusters + 2).contains(&c).then(|| heap + (c - 2) * cluster);
        let mut c = root;
        for _ in 0..clusters {
            let Some(at) = place(c) else { break };
            let dir = self.read(at, cluster)?;
            for e in dir.chunks(32) {
                if e[0] == 0 {
                    return Ok(None);
                }
                if e[0] != 0x81 || e[1] & 1 != 0 {
                    continue;
                }
                let (mut at, len) = (u32le(e, 20), u64le(e, 24));
                if len < clusters.div_ceil(8) || len > MOST {
                    return Ok(None);
                }
                let mut map = Vec::new();
                while (map.len() as u64) < len {
                    let Some(p) = place(at) else { return Ok(None) };
                    map.extend(self.read(p, cluster)?);
                    at = u32le(&table, at as usize * 4);
                }
                let mut v = bits(&map, clusters, heap, cluster);
                v.push(0..heap);
                return Ok(Some(v));
            }
            c = u32le(&table, c as usize * 4);
        }
        Ok(None)
    }

    fn ext(&mut self) -> io::Result<Option<Vec<Range<u64>>>> {
        let b = self.read(1024, 1024)?;
        let (compat, incompat, ro) = (u32le(&b, 92), u32le(&b, 96), u32le(&b, 100));
        // Known features that leave the block bitmaps as they are. Among the others are "needs
        // its journal replayed" (4) and "is a journal" (8).
        const KNOWN: u64 = 0x2 | 0x10 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | 0x1000 | 0x2000 | 0x4000 | 0x8000 | 0x10000 | 0x20000;
        let (wide, meta_bg) = (incompat & 0x80 != 0, incompat & 0x10 != 0);
        let high = |o: usize| if wide { u32le(&b, o) << 32 } else { 0 };
        let blocks = u32le(&b, 4) | high(0x150);
        let (first, per, inodes) = (u32le(&b, 20), u32le(&b, 32), u32le(&b, 40));
        if incompat & !KNOWN != 0 || u32le(&b, 24) > 6 || per == 0 || inodes == 0 || blocks <= first {
            return Ok(None);
        }
        let block = 1024u64 << u32le(&b, 24);
        // Bitmaps count clusters where blocks are handed out in larger units (bigalloc).
        let ratio = if ro & 0x200 != 0 { 1u64.checked_shl((u32le(&b, 28) - u32le(&b, 24).min(u32le(&b, 28))) as u32).unwrap_or(0) } else { 1 };
        let dsize = if wide { u16le(&b, 0xFE).max(32) } else { 32 };
        let isize = if u32le(&b, 76) == 0 { 128 } else { u16le(&b, 88) };
        let groups = (blocks - first).div_ceil(per);
        if ratio == 0 || !dsize.is_power_of_two() || dsize > 1024 || per.div_ceil(ratio) > block * 8 || blocks.checked_mul(block).is_none_or(|n| n > self.len) || groups * dsize > MOST {
            return Ok(None);
        }
        let per_block = block / dsize;
        let dblocks = groups.div_ceil(per_block);
        let (first_meta, reserved) = (if meta_bg { u32le(&b, 0x104) } else { u64::MAX }, u16le(&b, 0xCE));
        let sparse2 = compat & 0x200 != 0;
        let backups = [u32le(&b, 0x24C), u32le(&b, 0x250)];
        let has_super = |g: u64| match g {
            0 => true,
            _ if sparse2 => backups.contains(&g),
            1 => true,
            _ if ro & 1 == 0 => true,
            _ => [3u64, 5, 7].iter().any(|p| (1..41).map_while(|e| p.checked_pow(e)).any(|n| n == g)),
        };
        let start = |g: u64| first + g * per;
        let mut table = Vec::new();
        for i in 0..dblocks {
            let at = if i < first_meta { first + 1 + i } else { start(i * per_block) + has_super(i * per_block) as u64 };
            table.extend(self.read(at * block, block)?);
        }
        let mut v = Vec::new();
        v.push(0..(first + 1) * block);
        for g in 0..groups {
            let d = &table[(g * dsize) as usize..][..dsize as usize];
            let ptr = |lo: usize, hi: usize| u32le(d, lo) | if dsize >= 64 { u32le(d, hi) << 32 } else { 0 };
            let (bitmap, ibitmap, itable) = (ptr(0, 0x20), ptr(4, 0x24), ptr(8, 0x28));
            let n = per.min(blocks - start(g));
            // What stands at fixed places is told by these; a bitmap never written (flag 2)
            // stands for just that.
            if has_super(g) {
                let old = dblocks.min(first_meta) + if meta_bg { 0 } else { reserved };
                v.push(start(g) * block..(start(g) + 1 + old) * block);
            }
            if g / per_block >= first_meta && [0, 1, per_block - 1].contains(&(g % per_block)) {
                let at = start(g) + has_super(g) as u64;
                v.push(at * block..(at + 1) * block);
            }
            v.push(bitmap * block..(bitmap + 1) * block);
            v.push(ibitmap * block..(ibitmap + 1) * block);
            v.push(itable * block..(itable + (inodes * isize).div_ceil(block)) * block);
            if u16le(d, 0x12) & 2 == 0 {
                let map = self.read(bitmap * block, block)?;
                v.extend(bits(&map, n.div_ceil(ratio), start(g) * block, ratio * block));
            }
        }
        Ok(Some(v))
    }

    /// Everything its chunks take of the disk, in use or not: copies, snapshots and all.
    fn btrfs(&mut self) -> io::Result<Option<Vec<Range<u64>>>> {
        let b = self.read(0x10000, 4096)?;
        // One disk only: the others' parts are not here. No metadata on its way (seeding).
        if u64le(&b, 0x88) != 1 || u64le(&b, 0x20) & (1 << 32) != 0 {
            return Ok(None);
        }
        let (node, own, total) = (u32le(&b, 0x94), u64le(&b, 0xC9), u64le(&b, 0xC9 + 8));
        if !(4096..=65536).contains(&node) || !node.is_power_of_two() || total > self.len {
            return Ok(None);
        }
        // (logical, length, places on this disk)
        let chunk = |key: u64, c: &[u8]| -> Option<(u64, u64, Vec<u64>, u64)> {
            let n = u16le(c, 44) as usize;
            let (len, kind) = (u64le(c, 0), u64le(c, 24));
            // Only single and DUP exist on one disk: each copy is as long as the chunk.
            if kind & 0x1D8 & !0x20 != 0 || c.len() < 48 + n * 32 {
                return None;
            }
            let s: Vec<u64> = (0..n).filter(|i| u64le(c, 48 + i * 32) == own).map(|i| u64le(c, 48 + i * 32 + 8)).collect();
            (s.len() == n && n > 0).then_some((key, len, s, 0))
        };
        let system = b.get(0x32B..0x32B + u32le(&b, 0xA0) as usize);
        let (Some(mut left), mut chunks) = (system, Vec::new()) else { return Ok(None) };
        while left.len() >= 17 + 48 {
            let n = 48 + u16le(left, 17 + 44) as usize * 32;
            let Some(c) = left.get(17..17 + n).and_then(|c| chunk(u64le(left, 9), c)) else { return Ok(None) };
            chunks.push(c);
            left = &left[17 + n..];
        }
        let system = chunks.clone();
        let (mut nodes, mut seen) = (vec![u64le(&b, 0x58)], HashSet::new());
        while let Some(at) = nodes.pop() {
            if !seen.insert(at) || seen.len() > 100_000 {
                return Ok(None);
            }
            let Some(c) = system.iter().find(|c| (c.0..c.0 + c.1).contains(&at)) else { return Ok(None) };
            let t = self.read(c.2[0] + at - c.0, node)?;
            let (n, level) = (u32le(&t, 0x60) as usize, t[0x64]);
            if u64le(&t, 0x30) != at || u64le(&t, 0x58) != 3 {
                return Ok(None);
            }
            for i in 0..n {
                let o = 0x65 + i * if level == 0 { 25 } else { 33 };
                let Some(item) = t.get(o..o + 33.min(t.len() - o.min(t.len()))).filter(|x| x.len() >= 25) else { return Ok(None) };
                if level > 0 {
                    if item.len() < 33 {
                        return Ok(None);
                    }
                    nodes.push(u64le(item, 17));
                } else if item[8] == 228 {
                    let (from, len) = (0x65 + u32le(item, 17) as usize, u32le(item, 21) as usize);
                    let Some(c) = t.get(from..from + len).filter(|c| c.len() >= 48).and_then(|c| chunk(u64le(item, 9), c)) else { return Ok(None) };
                    chunks.push(c);
                }
            }
        }
        let mut v: Vec<_> = chunks.iter().flat_map(|c| c.2.iter().map(|s| *s..s + c.1)).collect();
        // The first megabyte is kept free of chunks; the superblock's copies stand in between them.
        v.push(0..1 << 20);
        v.extend([64u64 << 20, 256 << 30].map(|s| s..s + 4096).into_iter().filter(|r| r.end <= self.len));
        Ok(Some(v))
    }

    /// All but what each allocation group's tree of free space lists.
    fn xfs(&mut self) -> io::Result<Option<Vec<Range<u64>>>> {
        let b = self.read(0, 512)?;
        let (block, log) = (u32be(&b, 4), u64be(&b, 48));
        let (per, groups, sector) = (u32be(&b, 84), u32be(&b, 88), u16be(&b, 102));
        let v5 = u16be(&b, 100) & 0xF == 5;
        if !(512..=65536).contains(&block) || !block.is_power_of_two() || !matches!(sector, 512 | 1024 | 2048 | 4096) || per == 0 || groups == 0 || log == 0 || b[126] != 0 {
            return Ok(None);
        }
        // A block number is its group's above, its place in it below.
        let shift = b[124] as u32;
        let log_at = |fsb: u64| (fsb.checked_shr(shift).unwrap_or(0) * per + (fsb & ((1u64 << shift.min(63)) - 1))) * block;
        if shift > 40 || !self.xfs_log_closed(log_at(log), u32be(&b, 96) * block)? {
            return Ok(None);
        }
        let total = u64be(&b, 8);
        let mut free = Vec::new();
        for g in 0..groups {
            let base = g * per * block;
            let f = self.read(base + sector, 512)?;
            let len = u32be(&f, 12);
            if &f[..4] != b"XAGF" || u32be(&f, 8) != g || len > per || g * per + len > total {
                return Ok(None);
            }
            let (mut nodes, mut left) = (vec![u32be(&f, 16)], len + 1);
            while let Some(n) = nodes.pop() {
                if n >= len || left == 0 {
                    return Ok(None);
                }
                left -= 1;
                let t = self.read(base + n * block, block)?;
                if t[..4] != if v5 { *b"AB3B" } else { *b"ABTB" } {
                    return Ok(None);
                }
                let (level, count, head) = (u16be(&t, 4), u16be(&t, 6) as usize, if v5 { 56 } else { 16 });
                let most = (block as usize - head) / if level == 0 { 8 } else { 12 };
                if count > most {
                    return Ok(None);
                }
                for i in 0..count {
                    if level > 0 {
                        nodes.push(u32be(&t, head + most * 8 + i * 4));
                        continue;
                    }
                    let (at, n) = (u32be(&t, head + i * 8), u32be(&t, head + i * 8 + 4));
                    if at + n > len {
                        return Ok(None);
                    }
                    free.push(base + at * block..base + (at + n) * block);
                }
            }
        }
        free.sort_by_key(|r| r.start);
        let (mut v, mut at) = (Vec::new(), 0);
        for r in free {
            if r.start < at {
                return Ok(None);
            }
            v.push(at..r.start);
            at = r.end;
        }
        v.push(at..(total * block).max(at));
        Ok(Some(v))
    }

    /// Whether the last thing in the log is an unmount: else the trees may be behind it.
    fn xfs_log_closed(&mut self, at: u64, len: u64) -> io::Result<bool> {
        const RECORD: usize = 512;
        let log = self.read(at, len)?;
        // Every sector begins with its cycle number, but a record's own header, which has it second.
        let header = |i: usize| u32be(&log, i * RECORD) == 0xFEED_BABE;
        let n = log.len() / RECORD;
        // (cycle, place): the newest record is the last one written.
        let last = (0..n).filter(|&i| header(i)).max_by_key(|&i| (u32be(&log, i * RECORD + 4), i));
        let Some(i) = last else { return Ok(false) };
        let h = &log[i * RECORD..];
        let (heads, ops) = (if u32be(h, 8) & 2 != 0 { u32be(h, 0x140).div_ceil(32 << 10).max(1) as usize } else { 1 }, u32be(h, 0x28));
        // An unmount record holds one operation, marked as such.
        let Some(op) = log.get((i + heads) * RECORD..(i + heads) * RECORD + 12) else { return Ok(false) };
        Ok(ops == 1 && op[9] & 0x20 != 0)
    }
}

/// What a FAT boot sector says, in sectors.
struct Bpb {
    sector: u64,
    per: u64,
    reserved: u64,
    fat: u64,
    sectors: u64,
    /// The first cluster's place.
    data: u64,
    clusters: u64,
    bits: u64,
}

impl Bpb {
    fn read(b: &[u8]) -> Option<Bpb> {
        let or = |a: u64, b: u64| if a != 0 { a } else { b };
        let (sector, per, reserved, fats, root) = (u16le(b, 11), b[13] as u64, u16le(b, 14), b[16] as u64, u16le(b, 17));
        let (sectors, fat) = (or(u16le(b, 19), u32le(b, 32)), or(u16le(b, 22), u32le(b, 36)));
        if !matches!(sector, 512 | 1024 | 2048 | 4096) || !per.is_power_of_two() || reserved == 0 || !(1..=2).contains(&fats) || fat == 0 {
            return None;
        }
        let data = reserved + fats * fat + (root * 32).div_ceil(sector);
        let clusters = sectors.checked_sub(data)? / per;
        let bits = match clusters {
            0..4085 => 12,
            4085..65525 => 16,
            _ => 32,
        };
        // The number of clusters decides; the fields must agree, and the table must hold them all.
        ((bits == 32) == (u16le(b, 22) == 0) && (bits == 32) == (root == 0) && (clusters + 2) * bits <= fat * sector * 8).then_some(Bpb { sector, per, reserved, fat, sectors, data, clusters, bits })
    }
}

/// An attribute of an MFT record, the first unnamed one of its kind.
fn attribute(r: &[u8], kind: u64) -> Option<&[u8]> {
    let mut at = u16le(r, 20) as usize;
    loop {
        let a = r.get(at..).filter(|a| a.len() >= 24)?;
        let len = u32le(a, 4) as usize;
        if u32le(a, 0) == 0xFFFF_FFFF || len < 24 || len > a.len() {
            return None;
        }
        if u32le(a, 0) == kind && a[9] == 0 {
            return Some(&a[..len]);
        }
        at += len;
    }
}

/// The runs (first cluster, None in a hole; number) and the size of a record's data.
#[allow(clippy::type_complexity)]
fn data_runs(r: &[u8]) -> Option<(Vec<(Option<u64>, u64)>, u64)> {
    let a = attribute(r, 0x80).filter(|a| a[8] == 1 && a.len() >= 64)?;
    let (mut left, mut v, mut at) = (a.get(u16le(a, 32) as usize..)?, Vec::new(), 0i64);
    while *left.first()? != 0 {
        let (n, o) = ((left[0] & 15) as usize, (left[0] >> 4) as usize);
        let run = left.get(1..1 + n + o).filter(|_| (1..=8).contains(&n) && o <= 8)?;
        let number = run[..n].iter().rev().fold(0, |a, b| a << 8 | *b as u64);
        if o == 0 {
            v.push((None, number));
        } else {
            let sign = if run[n + o - 1] & 0x80 != 0 { -1i64 } else { 0 };
            at = at.checked_add(run[n..].iter().rev().fold(sign, |a, b| a << 8 | *b as i64))?;
            v.push((Some(u64::try_from(at).ok()?), number));
        }
        left = &left[1 + n + o..];
    }
    Some((v, u64le(a, 48)))
}

fn push(v: &mut Vec<Range<u64>>, r: Range<u64>) {
    match v.last_mut() {
        Some(l) if l.end == r.start => l.end = r.end,
        _ => v.push(r),
    }
}

/// The set bits of `map`, the lowest of a byte first, each standing for `unit` bytes from `base` on.
fn bits(map: &[u8], n: u64, base: u64, unit: u64) -> Vec<Range<u64>> {
    let mut v = Vec::new();
    for i in (0..n).filter(|&i| map[i as usize / 8] >> (i % 8) & 1 != 0) {
        push(&mut v, base + i * unit..base + (i + 1) * unit);
    }
    v
}

/// In order, joined where they touch, inside `len`.
fn join(mut v: Vec<Range<u64>>, len: u64) -> Vec<Range<u64>> {
    v.sort_by_key(|r| r.start);
    let mut out: Vec<Range<u64>> = Vec::new();
    for r in v.into_iter().map(|r| r.start.min(len)..r.end.min(len)).filter(|r| r.start < r.end) {
        match out.last_mut() {
            Some(l) if l.end >= r.start => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::Mem;
    use crate::engine::{copy, Phase, Stretch, Watch};

    struct Quiet;
    impl Watch for Quiet {
        fn at(&self, _: Phase, _: u64, _: u64) {}
        fn stopped(&self) -> bool {
            false
        }
    }

    #[test]
    fn stretches_are_joined() {
        assert_eq!(bits(&[0b0110_0001, 0b11], 9, 100, 10), [100..110, 150..170, 180..190]);
        assert_eq!(join(vec![5..9, 0..3, 2..5, 20..40, 12..12], 30), [0..9, 20..30]);
    }

    #[test]
    fn noise_is_no_file_system() {
        for fill in [0u8, 0xFF, 0x55] {
            let mut m = Mem { data: vec![fill; 1 << 20], sector: 512 };
            let mut v = Volume { start: 0, len: 1 << 20, disk: &mut m };
            assert_eq!(v.detect().unwrap(), None);
            for fs in [Fs::Ntfs, Fs::Fat, Fs::ExFat, Fs::Ext, Fs::Btrfs, Fs::Xfs] {
                assert_eq!(v.used(fs).unwrap(), None, "{fs:?} {fill}");
            }
        }
    }

    /// Real file systems, one per file, in SC_IMAGES: each is cloned by its used part into
    /// `<name>.clone`, onto a target full of junk, for the system's own checker to judge.
    #[test]
    #[ignore]
    fn real_images() {
        let mut files: Vec<_> = std::fs::read_dir(std::env::var("SC_IMAGES").unwrap()).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "img")).collect();
        files.sort();
        for f in files {
            let mut a = Mem { data: std::fs::read(&f).unwrap(), sector: 512 };
            let len = a.size();
            let mut v = Volume { start: 0, len, disk: &mut a };
            let fs = v.detect().unwrap();
            let used = fs.and_then(|fs| v.used(fs).unwrap());
            let name = f.file_name().unwrap().to_string_lossy().into_owned();
            let Some(used) = used else {
                println!("{name}: {fs:?}, all of it");
                continue;
            };
            let mut b = Mem { data: vec![0xA5; len as usize], sector: 512 };
            let r = copy(&mut a, &mut b, &[Stretch { from: 0, to: 0, len, used }], true, &Quiet).unwrap();
            assert!(r.whole());
            println!("{name}: {fs:?}, {} of {} KB", r.copied >> 10, len >> 10);
            std::fs::write(f.with_extension("clone"), &b.data).unwrap();
        }
    }
}
