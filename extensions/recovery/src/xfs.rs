//! XFS (v4 and v5): every allocation group's inode B+tree lists the inode
//! chunks; each inode in them is read. A live inode is a file or folder; a
//! freed one keeps its extent records in the data fork, which is how a deleted
//! file's data is found (as xfs_undelete does). Names come from the folders:
//! short-form ones in the inode, the others in directory data blocks, where a
//! deleted entry stays as free space whose head lost the upper half of its
//! inode number (kept when inode numbers fit 32 bits).

use crate::disk::ReadAt;
use crate::ntfs::Progress;
use crate::store::{Data, Entry, Run, State, Store, NONE};
use std::collections::HashMap;
use std::io;
use std::time::{Duration, UNIX_EPOCH};

fn be16(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 2).map_or(0, |x| u16::from_be_bytes([x[0], x[1]]) as u64)
}

fn be32(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 4).map_or(0, |x| u32::from_be_bytes(x.try_into().unwrap()) as u64)
}

fn be64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map_or(0, |x| u64::from_be_bytes(x.try_into().unwrap()))
}

/// Inodes read at most, live and freed.
const MAX_INODES: usize = 4 << 20;
/// Directory data lies below this byte offset of a folder; its index above.
const LEAF_OFFSET: u64 = 32 << 30;

#[derive(Clone, Debug)]
pub struct Geo {
    pub base: u64,
    pub bs: u64,
    agblocks: u64,
    agcount: u64,
    sect: u64,
    isize: u64,
    inopblog: u32,
    agblklog: u32,
    root: u64,
    dirblk: u64,
    ftype: bool,
}

pub fn geo(base: u64, b: &[u8]) -> Option<Geo> {
    let bs = crate::disk::xfs_header(b).map(|_| be32(b, 4))?;
    let v5 = be16(b, 100) & 0xF == 5;
    let g = Geo {
        base,
        bs,
        agblocks: be32(b, 84),
        agcount: be32(b, 88),
        sect: be16(b, 102),
        isize: be16(b, 104),
        inopblog: b[123] as u32,
        agblklog: b[124] as u32,
        root: be64(b, 56),
        dirblk: bs << b[192].min(6),
        ftype: if v5 { be32(b, 216) & 1 != 0 } else { be32(b, 200) & 0x200 != 0 },
    };
    let sane = g.agblocks > 0 && g.agcount > 0 && g.agcount < 1 << 20 && matches!(g.isize, 256 | 512 | 1024 | 2048) && g.sect.is_power_of_two() && (512..=32768).contains(&g.sect) && g.inopblog < 8 && g.agblklog < 32;
    sane.then_some(g)
}

impl Geo {
    /// Disk offset of a file system block number (AG number above `agblklog` bits).
    fn fsb(&self, fsb: u64) -> u64 {
        let (ag, b) = (fsb >> self.agblklog, fsb & ((1 << self.agblklog) - 1));
        self.base + (ag * self.agblocks + b) * self.bs
    }

    fn ino(&self, ino: u64) -> u64 {
        let ag = ino >> (self.agblklog + self.inopblog);
        let b = (ino >> self.inopblog) & ((1 << self.agblklog) - 1);
        self.base + (ag * self.agblocks + b) * self.bs + (ino & ((1 << self.inopblog) - 1)) * self.isize
    }

    fn core(&self, version: u8) -> usize {
        if version >= 3 { 176 } else { 100 }
    }
}

/// A data fork extent: (file block, disk block, blocks, unwritten).
type Extent = (u64, u64, u64, bool);

fn extent(r: &[u8; 16]) -> Extent {
    let (l0, l1) = (be64(r, 0), be64(r, 8));
    ((l0 & !(1 << 63)) >> 9, ((l0 & 0x1FF) << 43) | (l1 >> 21), l1 & 0x1F_FFFF, l0 >> 63 != 0)
}

struct Inode {
    ino: u64,
    dir: bool,
    deleted: bool,
    size: u64,
    mtime: u64,
    ext: Vec<Extent>,
    /// A short-form folder's bytes (in the inode).
    local: Option<Vec<u8>>,
}

/// Its extents, also of a B+tree fork; a freed inode's records up to the first empty one.
fn fork(src: &mut dyn ReadAt, g: &Geo, b: &[u8], free: bool) -> io::Result<Vec<Extent>> {
    let core = g.core(b[4]);
    let forkoff = b[82] as usize * 8;
    let end = if forkoff > 0 { core + forkoff } else { b.len() };
    let Some(f) = b.get(core..end) else { return Ok(Vec::new()) };
    let ok = |e: &Extent| e.2 > 0 && e.1 >> g.agblklog < g.agcount && e.1 & ((1 << g.agblklog) - 1) < g.agblocks;
    if free {
        return Ok(f.as_chunks::<16>().0.iter().map(extent).take_while(ok).collect());
    }
    match b[5] {
        2 => Ok(f.as_chunks::<16>().0.iter().take(be32(b, 76) as usize).map(extent).filter(ok).collect()),
        3 => {
            let (level, n) = (be16(f, 0), be16(f, 2) as usize);
            let max = (f.len() - 4) / 16;
            let mut out = Vec::new();
            for i in 0..n.min(max) {
                bmap(src, g, be64(f, 4 + max * 8 + i * 8), level, &mut out, 0)?;
            }
            Ok(out.into_iter().filter(ok).collect())
        }
        _ => Ok(Vec::new()),
    }
}

/// A long-form B+tree block of a data fork, down to its leaves.
fn bmap(src: &mut dyn ReadAt, g: &Geo, fsb: u64, level: u64, out: &mut Vec<Extent>, depth: u32) -> io::Result<()> {
    if level == 0 || depth > 8 || out.len() > 1 << 20 {
        return Ok(());
    }
    let mut b = vec![0u8; g.bs as usize];
    src.read_at(g.fsb(fsb), &mut b)?;
    if &b[..4] != b"BMA3" && &b[..4] != b"BMAP" {
        return Ok(());
    }
    let hdr = if &b[..4] == b"BMA3" { 72 } else { 24 };
    let n = be16(&b, 6) as usize;
    let max = (b.len() - hdr) / 16;
    if be16(&b, 4) == 0 {
        out.extend(b[hdr..].as_chunks::<16>().0.iter().take(n.min(max)).map(extent));
    } else {
        for i in 0..n.min(max) {
            bmap(src, g, be64(&b, hdr + max * 8 + i * 8), level - 1, out, depth + 1)?;
        }
    }
    Ok(())
}

/// The inode chunks an AG's inode B+tree lists: their first AG-relative inode.
fn chunks(src: &mut dyn ReadAt, g: &Geo, ag: u64) -> io::Result<Vec<u64>> {
    let at = g.base + ag * g.agblocks * g.bs;
    let mut agi = vec![0u8; g.sect as usize];
    src.read_at(at + 2 * g.sect, &mut agi)?;
    if &agi[..4] != b"XAGI" {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut todo = vec![(be32(&agi, 20), 0u32)];
    let mut b = vec![0u8; g.bs as usize];
    while let Some((blk, depth)) = todo.pop() {
        if blk == 0 || blk >= g.agblocks || depth > 8 || out.len() > MAX_INODES / 64 {
            continue;
        }
        src.read_at(at + blk * g.bs, &mut b)?;
        let hdr = match &b[..4] {
            b"IAB3" => 56,
            b"IABT" => 16,
            _ => continue,
        };
        let n = be16(&b, 6) as usize;
        if be16(&b, 4) == 0 {
            out.extend(b[hdr..].as_chunks::<16>().0.iter().take(n).map(|r| be32(r, 0)));
        } else {
            let max = (b.len() - hdr) / 8;
            todo.extend((0..n.min(max)).map(|i| (be32(&b, hdr + max * 4 + i * 4), depth + 1)));
        }
    }
    Ok(out)
}

fn inode(src: &mut dyn ReadAt, g: &Geo, ino: u64, b: &[u8]) -> io::Result<Option<Inode>> {
    if &b[..2] != b"IN" {
        return Ok(None);
    }
    let mode = be16(b, 2);
    let deleted = mode == 0;
    let dir = mode & 0xF000 == 0x4000;
    if !deleted && mode & 0xF000 != 0x8000 && !dir {
        return Ok(None);
    }
    let core = g.core(b[4]);
    let local = (!deleted && dir && b[5] == 1).then(|| b[core..].to_vec());
    let ext = if local.is_some() { Vec::new() } else { fork(src, g, b, deleted)? };
    if deleted && ext.is_empty() {
        return Ok(None);
    }
    Ok(Some(Inode { ino, dir, deleted, size: be64(b, 56), mtime: be32(b, 40), ext, local }))
}

/// Names a folder holds: (inode, name, deleted).
fn names(src: &mut dyn ReadAt, g: &Geo, d: &Inode) -> io::Result<Vec<(u64, String, bool)>> {
    let mut out = Vec::new();
    if let Some(sf) = &d.local {
        let (n, wide) = (sf[0] as usize, sf[1] != 0);
        let iw = if wide { 8 } else { 4 };
        let mut at = 2 + iw;
        for _ in 0..n {
            let Some(&len) = sf.get(at) else { break };
            let len = len as usize;
            let name = sf.get(at + 3..at + 3 + len).map(|x| String::from_utf8_lossy(x).into_owned());
            let i = at + 3 + len + g.ftype as usize;
            let ino = if wide { be64(sf, i) } else { be32(sf, i) };
            if let Some(name) = name.filter(|_| ino != 0) {
                out.push((ino, name, false));
            }
            at = i + iw;
        }
        return Ok(out);
    }
    let mut blk = vec![0u8; g.dirblk as usize];
    for &(off, start, n, _) in &d.ext {
        for k in 0..n {
            let pos = (off + k) * g.bs;
            if pos >= LEAF_OFFSET || !pos.is_multiple_of(g.dirblk) {
                continue;
            }
            src.read_at(g.fsb(start + k), &mut blk)?;
            dir_block(g, &blk, &mut out);
            if out.len() > 1 << 20 {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

/// Entries of a directory data (or single-block) block, the deleted ones too.
fn dir_block(g: &Geo, b: &[u8], out: &mut Vec<(u64, String, bool)>) {
    let (hdr, end) = match &b[..4] {
        b"XDB3" | b"XD2B" => {
            let count = be32(b, b.len() - 8) as usize;
            (if &b[..4] == b"XDB3" { 64 } else { 16 }, b.len().saturating_sub(8 + count * 8))
        }
        b"XDD3" => (64, b.len()),
        b"XD2D" => (16, b.len()),
        _ => return,
    };
    let size = |len: usize| (8 + 1 + len + g.ftype as usize + 2).next_multiple_of(8);
    let entry = |at: usize, ino: u64, deleted: bool| -> Option<(usize, (u64, String, bool))> {
        let len = *b.get(at + 8)? as usize;
        let n = size(len);
        let name = b.get(at + 9..at + 9 + len)?;
        let tag_ok = be16(b, at + n - 2) as usize == at;
        let text = len > 0 && name.iter().all(|&c| c >= 0x20 && c != b'/');
        (at + n <= end && tag_ok && text).then(|| (n, (ino, String::from_utf8_lossy(name).into_owned(), deleted)))
    };
    let mut at = hdr;
    while at + 16 <= end {
        if be16(b, at) == 0xFFFF {
            // Free space: deleted entries, the first with only its inode's lower half.
            let len = be16(b, at + 2) as usize;
            if len < 8 || !len.is_multiple_of(8) {
                return;
            }
            let free_end = (at + len).min(end);
            let mut p = at;
            while p + 16 <= free_end {
                let ino = if p == at { be32(b, p + 4) } else { be64(b, p) };
                match entry(p, ino, true) {
                    Some((n, e)) if p + n <= free_end => {
                        out.push(e);
                        p += n;
                    }
                    _ => break,
                }
            }
            at = free_end;
            continue;
        }
        match entry(at, be64(b, at), false) {
            Some((n, e)) => {
                out.push(e);
                at += n;
            }
            None => return,
        }
    }
}

pub fn scan(src: &mut dyn ReadAt, g: &Geo, node: u32, lost_name: &str, p: &mut dyn Progress) -> io::Result<()> {
    let mut inodes: HashMap<u64, Inode> = HashMap::new();
    let mut buf = vec![0u8; (64 * g.isize) as usize];
    for ag in 0..g.agcount {
        if p.step(ag, g.agcount) {
            return Ok(());
        }
        for start in chunks(src, g, ag)? {
            let first = (ag << (g.agblklog + g.inopblog)) | start;
            src.read_at(g.ino(first), &mut buf)?;
            for (k, b) in buf.chunks_exact(g.isize as usize).enumerate() {
                let ino = first + k as u64;
                if let Some(i) = inode(src, g, ino, b)? {
                    inodes.insert(ino, i);
                }
            }
            if inodes.len() > MAX_INODES {
                break;
            }
        }
    }
    // Names: (parent, name); a live entry wins over a deleted one.
    let mut named: HashMap<u64, (u64, String, bool)> = HashMap::new();
    let dirs: Vec<u64> = inodes.values().filter(|i| i.dir).map(|i| i.ino).collect();
    for d in dirs {
        for (ino, name, deleted) in names(src, g, &inodes[&d])? {
            if name == "." || name == ".." || ino == d {
                continue;
            }
            match named.get(&ino) {
                Some(x) if !x.2 => {}
                _ => {
                    named.insert(ino, (d, name, deleted));
                }
            }
        }
    }
    let mut s = p.store();
    build(&mut s, g, node, inodes, named, lost_name);
    Ok(())
}

fn runs(g: &Geo, ext: &[Extent], size: u64) -> Vec<Run> {
    let mut v: Vec<Run> = ext
        .iter()
        .filter(|e| e.0 * g.bs < size)
        .map(|&(off, start, n, unwritten)| {
            let pos = off * g.bs;
            Run { pos, at: (!unwritten).then(|| g.fsb(start)), len: (n * g.bs).min(size - pos) }
        })
        .collect();
    v.sort_by_key(|r| r.pos);
    v
}

fn build(s: &mut Store, g: &Geo, node: u32, mut inodes: HashMap<u64, Inode>, named: HashMap<u64, (u64, String, bool)>, lost_name: &str) {
    let time = |t: u64| (t > 0).then(|| UNIX_EPOCH + Duration::from_secs(t));
    let mut idx: HashMap<u64, u32> = HashMap::from([(g.root, node)]);
    let mut order: Vec<u64> = inodes.keys().copied().filter(|&i| i != g.root).collect();
    order.sort_unstable();
    for &ino in &order {
        let i = &inodes[&ino];
        if i.dir {
            let name = named.get(&ino).map_or_else(|| format!("#{ino}"), |n| n.1.clone());
            let k = s.add(Entry { name, parent: NONE, dir: true, deleted: i.deleted, size: 0, modified: time(i.mtime), state: if i.deleted { State::Good } else { State::Live }, data: Data::None });
            idx.insert(ino, k);
        }
    }
    let mut lost = None;
    let mut parent = |s: &mut Store, ino: u64| -> u32 {
        match named.get(&ino).and_then(|n| idx.get(&n.0)) {
            Some(&p) => p,
            None => *lost.get_or_insert_with(|| s.folder(node, lost_name)),
        }
    };
    for &ino in &order {
        let i = inodes.remove(&ino).unwrap();
        if i.dir {
            let k = idx[&ino];
            let to = parent(s, ino);
            s.attach(k, if to == k { node } else { to });
            continue;
        }
        let blocks: u64 = i.ext.iter().map(|e| (e.0 + e.2) * g.bs).max().unwrap_or(0);
        // A freed inode's size is gone: its extents give it, to the block.
        let size = if i.size > 0 { i.size } else { blocks };
        let name = named.get(&ino).map_or_else(|| format!("#{ino}"), |n| n.1.clone());
        let to = parent(s, ino);
        s.add(Entry { name, parent: to, dir: false, deleted: i.deleted, size, modified: time(i.mtime), state: if i.deleted { State::Good } else { State::Live }, data: Data::Runs(runs(g, &i.ext, size)) });
    }
}

#[cfg(test)]
pub mod tests {
    /// An XFS v5 volume of 4 KiB blocks, one AG of 256 blocks, 512-byte inodes
    /// (8 a block), the inode chunk at block 8 (inodes 64..127, root 64):
    /// /a.txt (65), /sub (66, a single-block folder at block 20) with b.txt (67)
    /// and the deleted gone.txt (68, freed, its extent left: block 30).
    pub fn image() -> Vec<u8> {
        let bs = 4096usize;
        let mut d = vec![0u8; 256 * bs];
        let sb = &mut d[..512];
        sb[..4].copy_from_slice(b"XFSB");
        sb[4..8].copy_from_slice(&4096u32.to_be_bytes());
        sb[8..16].copy_from_slice(&256u64.to_be_bytes());
        sb[56..64].copy_from_slice(&64u64.to_be_bytes());
        sb[84..88].copy_from_slice(&256u32.to_be_bytes());
        sb[88..92].copy_from_slice(&1u32.to_be_bytes());
        sb[100..102].copy_from_slice(&0xB4A5u16.to_be_bytes());
        sb[102..104].copy_from_slice(&512u16.to_be_bytes());
        sb[104..106].copy_from_slice(&512u16.to_be_bytes());
        sb[106..108].copy_from_slice(&8u16.to_be_bytes());
        sb[123] = 3;
        sb[124] = 8;
        sb[216..220].copy_from_slice(&1u32.to_be_bytes());
        // AGI (sector 2): the inode B+tree root at block 3, a leaf of one chunk.
        d[1024..1028].copy_from_slice(b"XAGI");
        d[1024 + 20..1024 + 24].copy_from_slice(&3u32.to_be_bytes());
        let t = 3 * bs;
        d[t..t + 4].copy_from_slice(b"IAB3");
        d[t + 6..t + 8].copy_from_slice(&1u16.to_be_bytes());
        d[t + 56..t + 60].copy_from_slice(&64u32.to_be_bytes());
        let ext = |off: u64, blk: u64, n: u64| -> [u8; 16] {
            let mut r = [0u8; 16];
            r[..8].copy_from_slice(&((off << 9) | (blk >> 43)).to_be_bytes());
            r[8..].copy_from_slice(&(((blk & ((1 << 43) - 1)) << 21) | n).to_be_bytes());
            r
        };
        let ino = |d: &mut Vec<u8>, n: usize, mode: u16, format: u8, size: u64, fork: &[u8], next: u32| {
            let at = 8 * bs + (n - 64) * 512;
            let b = &mut d[at..at + 512];
            b[..2].copy_from_slice(b"IN");
            b[2..4].copy_from_slice(&mode.to_be_bytes());
            b[4] = 3;
            b[5] = format;
            b[40..44].copy_from_slice(&1_600_000_000u32.to_be_bytes());
            b[56..64].copy_from_slice(&size.to_be_bytes());
            b[76..80].copy_from_slice(&next.to_be_bytes());
            b[176..176 + fork.len()].copy_from_slice(fork);
        };
        // Root: short form, parent 64, entries a.txt → 65, sub → 66 (with file types).
        let mut sf = vec![2u8, 0];
        sf.extend_from_slice(&64u32.to_be_bytes());
        for (name, i) in [("a.txt", 65u32), ("sub", 66)] {
            sf.push(name.len() as u8);
            sf.extend_from_slice(&[0, 0]);
            sf.extend_from_slice(name.as_bytes());
            sf.push(1);
            sf.extend_from_slice(&i.to_be_bytes());
        }
        ino(&mut d, 64, 0x41ED, 1, sf.len() as u64, &sf, 0);
        ino(&mut d, 65, 0x81A4, 2, 5, &ext(0, 21, 1), 1);
        ino(&mut d, 66, 0x41ED, 2, 4096, &ext(0, 20, 1), 1);
        ino(&mut d, 67, 0x81A4, 2, 3, &ext(0, 22, 1), 1);
        // Freed: mode and size cleared, the extent record still there.
        ino(&mut d, 68, 0, 2, 0, &ext(0, 30, 1), 0);
        d[21 * bs..21 * bs + 5].copy_from_slice(b"hello");
        d[22 * bs..22 * bs + 3].copy_from_slice(b"abc");
        d[30 * bs..30 * bs + 3].copy_from_slice(b"bye");
        // /sub: a single-block folder; b.txt, then gone.txt freed.
        let f = 20 * bs;
        d[f..f + 4].copy_from_slice(b"XDB3");
        let mut at = 64;
        for (name, i, free) in [("b.txt", 67u64, false), ("gone.txt", 68, true)] {
            let n = (8 + 1 + name.len() + 1 + 2).next_multiple_of(8);
            let e = &mut d[f + at..f + at + n];
            e[..8].copy_from_slice(&i.to_be_bytes());
            e[8] = name.len() as u8;
            e[9..9 + name.len()].copy_from_slice(name.as_bytes());
            e[n - 2..].copy_from_slice(&(at as u16).to_be_bytes());
            if free {
                e[..2].copy_from_slice(&0xFFFFu16.to_be_bytes());
                e[2..4].copy_from_slice(&(n as u16).to_be_bytes());
            }
            at += n;
        }
        d
    }
}
