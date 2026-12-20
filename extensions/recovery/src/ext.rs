//! ext2/3/4 (Linux, Android): the folder tree walked from the root inode. A
//! deleted name stays in its folder's block, inside the space of the entry before
//! it; its inode lost the block list on ext3/4, so older copies of the inode are
//! looked up in the journal, which keeps recently written metadata blocks.
//! Inodes deleted with no name left come under "Lost files" by number.

use crate::disk::ReadAt;
use crate::ntfs::Progress;
use crate::store::{Data, Entry, Run, State};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::time::{Duration, UNIX_EPOCH};

const ROOT: u32 = 2;
const MAX_DIR: u64 = 64 << 20;
const CACHE: usize = 4096;

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}
fn be32(b: &[u8], o: usize) -> u64 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) as u64
}

#[derive(Clone, Debug, PartialEq)]
pub struct Geo {
    pub name: &'static str,
    pub base: u64,
    pub size: u64,
    bs: u64,
    /// First data block: block bitmaps count from it.
    first: u64,
    blocks: u64,
    bpg: u64,
    ipg: u64,
    inodes: u64,
    isize: u64,
    desc: u64,
    groups: u64,
    /// Disk offset of the group descriptor table (after the superblock copy read).
    gdt: u64,
    journal: Option<u32>,
}

/// A superblock (at least its first 0x160 bytes): (name, volume size, offset of
/// this copy from the volume start). Strict, so random data does not pass.
pub fn superblock(b: &[u8]) -> Option<(&'static str, u64, u64)> {
    if b.len() < 0x160 || b[0x38..0x3A] != [0x53, 0xEF] {
        return None;
    }
    let log = le32(b, 0x18);
    if log > 6 {
        return None;
    }
    let bs = 1024u64 << log;
    let first = le32(b, 0x14);
    let (bpg, ipg) = (le32(b, 0x20), le32(b, 0x28));
    let incompat = le32(b, 0x60);
    let blocks = le32(b, 0x04) | if incompat & 0x80 != 0 { le32(b, 0x150) << 32 } else { 0 };
    if bpg != 8 * bs || ipg == 0 || ipg > 8 * bs || first != (bs == 1024) as u64 || blocks <= first {
        return None;
    }
    let groups = (blocks - first).div_ceil(bpg);
    if le32(b, 0x00) != ipg * groups {
        return None;
    }
    let g = le16(b, 0x5A);
    let at = if g == 0 { 1024 } else { (g * bpg + first) * bs };
    let compat = le32(b, 0x5C);
    let name = if incompat & (0x40 | 0x80 | 0x200) != 0 {
        "ext4"
    } else if compat & 4 != 0 {
        "ext3"
    } else {
        "ext2"
    };
    Some((name, blocks * bs, at))
}

/// The volume a superblock copy describes, its start being `base`.
pub fn geo(base: u64, b: &[u8]) -> Option<Geo> {
    let (name, size, at) = superblock(b)?;
    let bs = 1024u64 << le32(b, 0x18);
    let bpg = le32(b, 0x20);
    let first = le32(b, 0x14);
    let blocks = size / bs;
    let rev = le32(b, 0x4C);
    let isize = if rev >= 1 { le16(b, 0x58) } else { 128 };
    let desc = if le32(b, 0x60) & 0x80 != 0 { le16(b, 0xFE).max(32) } else { 32 };
    if !(128..=bs).contains(&isize) || !isize.is_power_of_two() {
        return None;
    }
    let journal = (le32(b, 0x5C) & 4 != 0).then(|| le32(b, 0xE0) as u32).filter(|&j| j != 0);
    Some(Geo {
        name,
        base,
        size,
        bs,
        first,
        blocks,
        bpg,
        ipg: le32(b, 0x28),
        inodes: le32(b, 0x00),
        isize,
        desc,
        groups: (blocks - first).div_ceil(bpg),
        gdt: base + (at / bs + 1) * bs,
        journal,
    })
}

/// The bytes of an inode that matter here.
#[derive(Clone)]
struct Inode {
    mode: u64,
    size: u64,
    mtime: u64,
    dtime: u64,
    links: u64,
    flags: u64,
    block: [u8; 60],
}

impl Inode {
    fn parse(b: &[u8]) -> Inode {
        let mut block = [0u8; 60];
        block.copy_from_slice(&b[0x28..0x64]);
        Inode { mode: le16(b, 0), size: le32(b, 4) | le32(b, 0x6C) << 32, mtime: le32(b, 0x10), dtime: le32(b, 0x14), links: le16(b, 0x1A), flags: le32(b, 0x20), block }
    }
    fn dir(&self) -> bool {
        self.mode & 0xF000 == 0x4000
    }
    fn file(&self) -> bool {
        self.mode & 0xF000 == 0x8000
    }
    fn live(&self) -> bool {
        self.links > 0 && self.dtime == 0
    }
    /// Still says where its data is (a deleted ext3/4 inode has its block list zeroed).
    fn mapped(&self) -> bool {
        if self.flags & 0x1000_0000 != 0 {
            return true;
        }
        if self.flags & 0x8_0000 != 0 {
            return le16(&self.block, 0) == 0xF30A && le16(&self.block, 2) > 0;
        }
        self.block.iter().any(|&x| x != 0)
    }
}

struct Vol {
    g: Geo,
    /// (inode table, block bitmap, flags, inodes never used at the table's end) per group.
    groups: Vec<(u64, u64, u64, u64)>,
    cache: HashMap<u64, Vec<u8>>,
    bitmaps: HashMap<u64, Option<Vec<u8>>>,
    /// Journal copies of metadata blocks: block → [(transaction, disk offset of the copy)].
    journal: Option<HashMap<u64, Vec<(u64, u64)>>>,
}

impl Vol {
    fn new(src: &mut dyn ReadAt, g: Geo) -> io::Result<Vol> {
        let read = |src: &mut dyn ReadAt, at: u64| -> io::Result<Vec<(u64, u64, u64, u64)>> {
            let mut d = vec![0u8; (g.groups * g.desc).min(64 << 20) as usize];
            src.read_at(at, &mut d)?;
            Ok(d.chunks_exact(g.desc as usize)
                .map(|e| {
                    let hi = |o: usize| if g.desc >= 64 { le32(e, o) << 32 } else { 0 };
                    let unused = le16(e, 0x1C) | if g.desc >= 64 { le16(e, 0x3C) << 16 } else { 0 };
                    (le32(e, 0x08) | hi(0x28), le32(e, 0x00) | hi(0x20), le16(e, 0x12), unused)
                })
                .collect())
        };
        let ok = |e: &(u64, u64, u64, u64)| e.0 > g.first && e.0 < g.blocks && e.1 > g.first && e.1 < g.blocks;
        let mut groups = read(src, g.gdt)?;
        if groups.iter().any(|e| !ok(e)) && g.groups > 1 {
            // Group 1's copy: its superblock in the group's first block, the table after it.
            let copy = g.base + (g.first + g.bpg + 1) * g.bs;
            if copy + g.groups * g.desc <= g.base + g.size {
                for (e, c) in groups.iter_mut().zip(read(src, copy)?) {
                    if !ok(e) && ok(&c) {
                        *e = c;
                    }
                }
            }
        }
        Ok(Vol { g, groups, cache: HashMap::new(), bitmaps: HashMap::new(), journal: None })
    }

    fn at(&self, block: u64) -> u64 {
        self.g.base + block * self.g.bs
    }

    fn block(&mut self, src: &mut dyn ReadAt, n: u64) -> io::Result<&[u8]> {
        if self.cache.len() >= CACHE && !self.cache.contains_key(&n) {
            self.cache.clear();
        }
        if !self.cache.contains_key(&n) {
            let mut b = vec![0u8; self.g.bs as usize];
            src.read_at(self.at(n), &mut b)?;
            self.cache.insert(n, b);
        }
        Ok(&self.cache[&n])
    }

    /// Block of the inode table holding inode `n`, and the inode's offset in it.
    fn place(&self, n: u32) -> Option<(u64, usize)> {
        let i = n.checked_sub(1)? as u64;
        let (table, _, _, _) = *self.groups.get((i / self.g.ipg) as usize)?;
        let off = (i % self.g.ipg) * self.g.isize;
        let blk = table + off / self.g.bs;
        (table != 0 && blk < self.g.blocks).then_some((blk, (off % self.g.bs) as usize))
    }

    fn inode(&mut self, src: &mut dyn ReadAt, n: u32) -> io::Result<Option<Inode>> {
        let Some((blk, off)) = self.place(n) else { return Ok(None) };
        let isize = self.g.isize as usize;
        Ok(Some(Inode::parse(&self.block(src, blk)?[off..off + isize.min(0x70)])))
    }

    fn used(&mut self, src: &mut dyn ReadAt, block: u64) -> io::Result<bool> {
        let Some(rel) = block.checked_sub(self.g.first) else { return Ok(true) };
        let g = rel / self.g.bpg;
        if !self.bitmaps.contains_key(&g) {
            let bm = match self.groups.get(g as usize) {
                // BLOCK_UNINIT: nothing in the group is used.
                Some(&(_, b, f, _)) if f & 2 == 0 && b != 0 && b < self.g.blocks => {
                    let mut x = vec![0u8; self.g.bs as usize];
                    src.read_at(self.at(b), &mut x)?;
                    Some(x)
                }
                _ => None,
            };
            self.bitmaps.insert(g, bm);
        }
        let i = (rel % self.g.bpg) as usize;
        Ok(self.bitmaps[&g].as_ref().is_some_and(|b| b.get(i / 8).is_some_and(|x| x & (1 << (i % 8)) != 0)))
    }

    fn state(&mut self, src: &mut dyn ReadAt, runs: &[Run]) -> io::Result<State> {
        let (mut used, mut all) = (0u64, 0u64);
        for r in runs {
            let Some(at) = r.at else { continue };
            let first = (at - self.g.base) / self.g.bs;
            for b in first..first + r.len / self.g.bs {
                all += 1;
                used += self.used(src, b)? as u64;
            }
        }
        Ok(match used {
            0 => State::Good,
            u if u == all => State::Overwritten,
            _ => State::Partial,
        })
    }

    fn push(&self, v: &mut Vec<Run>, lblock: u64, pblock: Option<u64>, n: u64) {
        let bs = self.g.bs;
        let at = pblock.map(|p| self.at(p));
        match v.last_mut() {
            Some(r) if r.pos + r.len == lblock * bs && r.at.map(|a| a + r.len) == at => r.len += n * bs,
            Some(r) if r.pos + r.len == lblock * bs && r.at.is_none() && at.is_none() => r.len += n * bs,
            _ => v.push(Run { pos: lblock * bs, at, len: n * bs }),
        }
    }

    /// Where an inode's data is: None when its block list is damaged.
    fn runs(&mut self, src: &mut dyn ReadAt, ino: &Inode) -> io::Result<Option<Vec<Run>>> {
        let mut v = Vec::new();
        let ok = if ino.flags & 0x8_0000 != 0 { self.extents(src, &ino.block, 0, &mut v)? } else { self.blockmap(src, ino, &mut v)? };
        Ok(ok.then(|| {
            v.sort_by_key(|r| r.pos);
            v
        }))
    }

    fn extents(&mut self, src: &mut dyn ReadAt, node: &[u8], level: u32, v: &mut Vec<Run>) -> io::Result<bool> {
        if node.len() < 12 || le16(node, 0) != 0xF30A || level > 5 {
            return Ok(false);
        }
        let (n, depth) = (le16(node, 2) as usize, le16(node, 6));
        for i in 0..n {
            let Some(e) = node.get(12 + i * 12..24 + i * 12) else { return Ok(false) };
            if depth == 0 {
                let (lb, mut len) = (le32(e, 0), le16(e, 4));
                // Over 32768: allocated, not written yet (reads as zeros).
                let unwritten = len > 32768;
                if unwritten {
                    len -= 32768;
                }
                let start = le16(e, 6) << 32 | le32(e, 8);
                if start + len > self.g.blocks {
                    return Ok(false);
                }
                self.push(v, lb, (!unwritten).then_some(start), len);
            } else {
                let child = le16(e, 8) << 32 | le32(e, 4);
                if child >= self.g.blocks {
                    return Ok(false);
                }
                let b = self.block(src, child)?.to_vec();
                if !self.extents(src, &b, level + 1, v)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// ext2/3 block map: 12 direct blocks, then single, double and triple indirect ones.
    fn blockmap(&mut self, src: &mut dyn ReadAt, ino: &Inode, v: &mut Vec<Run>) -> io::Result<bool> {
        let want = ino.size.div_ceil(self.g.bs);
        let per = self.g.bs / 4;
        let mut lb = 0u64;
        for i in 0..15 {
            let p = le32(&ino.block, i * 4);
            let level = i.saturating_sub(11) as u32;
            if lb >= want {
                break;
            }
            if !self.indirect(src, p, level, per, want, &mut lb, v)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn indirect(&mut self, src: &mut dyn ReadAt, p: u64, level: u32, per: u64, want: u64, lb: &mut u64, v: &mut Vec<Run>) -> io::Result<bool> {
        let span = per.pow(level);
        if p >= self.g.blocks {
            return Ok(false);
        }
        if p == 0 {
            // A hole.
            let n = span.min(want - *lb);
            self.push(v, *lb, None, n);
            *lb += n;
            return Ok(true);
        }
        if level == 0 {
            self.push(v, *lb, Some(p), 1);
            *lb += 1;
            return Ok(true);
        }
        let b = self.block(src, p)?.to_vec();
        for k in 0..per as usize {
            if *lb >= want {
                break;
            }
            if !self.indirect(src, le32(&b, k * 4), level - 1, per, want, lb, v)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The inode's data as the store keeps it.
    fn data(&mut self, src: &mut dyn ReadAt, ino: &Inode) -> io::Result<Option<Data>> {
        if ino.flags & 0x1000_0000 != 0 {
            let n = (ino.size as usize).min(60);
            return Ok(Some(Data::Bytes(ino.block[..n].into())));
        }
        Ok(self.runs(src, ino)?.map(Data::Runs))
    }

    /// Reads the journal once: which metadata blocks it holds copies of.
    fn load_journal(&mut self, src: &mut dyn ReadAt) -> io::Result<()> {
        let mut map: HashMap<u64, Vec<(u64, u64)>> = HashMap::new();
        let Some(j) = self.g.journal else {
            self.journal = Some(map);
            return Ok(());
        };
        let Some(ino) = self.inode(src, j)? else {
            self.journal = Some(map);
            return Ok(());
        };
        let runs = self.runs(src, &ino)?.unwrap_or_default();
        let bs = self.g.bs as usize;
        // Journal block k → disk offset.
        let disk = |k: u64| -> Option<u64> {
            let pos = k * bs as u64;
            runs.iter().find(|r| r.pos <= pos && pos < r.pos + r.len).and_then(|r| Some(r.at? + pos - r.pos))
        };
        let total = ino.size / bs as u64;
        let mut b = vec![0u8; bs];
        let Some(at0) = disk(0) else {
            self.journal = Some(map);
            return Ok(());
        };
        src.read_at(at0, &mut b)?;
        const MAGIC: u64 = 0xC03B_3998;
        if be32(&b, 0) != MAGIC || !matches!(be32(&b, 4), 3 | 4) {
            self.journal = Some(map);
            return Ok(());
        }
        let incompat = if be32(&b, 4) == 4 { be32(&b, 0x28) } else { 0 };
        let (csum3, csum2, wide) = (incompat & 0x10 != 0, incompat & 0x8 != 0, incompat & 0x2 != 0);
        let tag = if csum3 { 16 } else if wide { 12 } else { 8 };
        let end = if csum2 || csum3 { bs - 4 } else { bs };
        let mut k = 1u64;
        while k < total {
            let Some(at) = disk(k) else { break };
            src.read_at(at, &mut b)?;
            k += 1;
            if be32(&b, 0) != MAGIC || be32(&b, 4) != 1 {
                continue;
            }
            let seq = be32(&b, 8);
            let mut o = 12;
            while o + tag <= end {
                let blk = be32(&b, o) | if wide { be32(&b, o + 8) << 32 } else { 0 };
                let flags = if csum3 { be32(&b, o + 4) } else { u16::from_be_bytes([b[o + 6], b[o + 7]]) as u64 };
                if let Some(c) = disk(k) {
                    map.entry(blk).or_default().push((seq, c));
                }
                k += 1;
                o += tag + if flags & 2 == 0 { 16 } else { 0 };
                if flags & 8 != 0 {
                    break;
                }
            }
        }
        for v in map.values_mut() {
            v.sort_by_key(|x| std::cmp::Reverse(x.0));
        }
        self.journal = Some(map);
        Ok(())
    }

    /// The inode as it was before deletion: the current one if it still has its
    /// blocks, else the newest journal copy that does.
    fn before(&mut self, src: &mut dyn ReadAt, n: u32, now: &Inode, want_dir: bool) -> io::Result<Option<Inode>> {
        let fits = |i: &Inode| if want_dir { i.dir() } else { i.file() };
        if !now.live() && fits(now) && now.mapped() {
            return Ok(Some(now.clone()));
        }
        if self.journal.is_none() {
            self.load_journal(src)?;
        }
        let Some((blk, off)) = self.place(n) else { return Ok(None) };
        let copies = self.journal.as_ref().and_then(|j| j.get(&blk)).cloned().unwrap_or_default();
        let mut b = vec![0u8; 0x70];
        for (_, at) in copies {
            src.read_at(at + off as u64, &mut b)?;
            let i = Inode::parse(&b);
            if fits(&i) && i.mapped() {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }
}

/// Folder entries of a directory block: (inode, name, deleted). Deleted ones are
/// found in the spare room after a live entry (`slack` allows that search).
fn dirents(b: &[u8], inodes: u64, slack: bool) -> Vec<(u32, String, bool)> {
    let mut v = Vec::new();
    let mut off = 0usize;
    let ok = |b: &[u8], p: usize| -> Option<(u32, usize, usize)> {
        let e = b.get(p..p + 8)?;
        let (ino, rl, nl, ft) = (le32(e, 0), le16(e, 4) as usize, e[6] as usize, e[7]);
        let name = b.get(p + 8..p + 8 + nl)?;
        (ino > 0 && ino <= inodes && nl > 0 && rl >= 8 + nl && ft <= 2 && !name.contains(&0) && !name.contains(&b'/')).then_some((ino as u32, rl, nl))
    };
    while off + 8 <= b.len() {
        let rl = le16(b, off + 4) as usize;
        if rl < 8 || off + rl > b.len() {
            break;
        }
        let (ino, nl) = (le32(b, off) as u32, b[off + 6] as usize);
        if ino != 0 && nl > 0 && off + 8 + nl <= b.len() {
            let name = String::from_utf8_lossy(&b[off + 8..off + 8 + nl]).into_owned();
            if name != "." && name != ".." {
                v.push((ino, name, false));
            }
        }
        if slack {
            let mut p = off + (8 + nl).div_ceil(4) * 4;
            while p + 12 <= off + rl {
                match ok(b, p) {
                    Some((ino, _, nl)) if p + 8 + nl <= off + rl => {
                        let name = String::from_utf8_lossy(&b[p + 8..p + 8 + nl]).into_owned();
                        if name != "." && name != ".." {
                            v.push((ino, name, true));
                        }
                        p += (8 + nl).div_ceil(4) * 4;
                    }
                    _ => p += 4,
                }
            }
        }
        off += rl;
    }
    v
}

/// What a walk leaves for the deep scan: inodes from before a format (by number,
/// their entry under "Lost files") and the folder blocks it read.
pub struct Walk {
    pub base: u64,
    pub size: u64,
    pub name: &'static str,
    pub(crate) bs: u64,
    pub(crate) inodes: u64,
    pub old: HashMap<u32, u32>,
    pub(crate) dir_blocks: HashSet<u64>,
}

/// A file inode the current file system never handed out, still whole: the
/// earlier file system's, left in a table slot a format did not clear.
fn earlier(i: &Inode) -> bool {
    i.file() && (1..1000).contains(&i.links) && i.dtime == 0 && i.size > 0 && i.mtime > 0 && i.mode & 0o777 != 0 && i.mapped()
}

/// Walks an ext2/3/4 volume into the store under `node`.
pub fn scan(src: &mut dyn ReadAt, g: Geo, node: u32, lost_name: &str, p: &mut dyn Progress) -> io::Result<Walk> {
    let mut v = Vol::new(src, g)?;
    let mut walk = Walk { base: v.g.base, size: v.g.size, name: v.g.name, bs: v.g.bs, inodes: v.g.inodes, old: HashMap::new(), dir_blocks: HashSet::new() };
    let mut queue = VecDeque::from([(ROOT, node, false)]);
    let mut seen: HashSet<u32> = HashSet::from([ROOT]);
    let mut named: HashSet<u32> = HashSet::new();
    let mut done = 0u64;
    while let Some((dir, parent, deleted)) = queue.pop_front() {
        let Some(now) = v.inode(src, dir)? else { continue };
        let ino = if deleted { v.before(src, dir, &now, true)? } else { Some(now) };
        let Some(ino) = ino.filter(|i| i.dir()) else { continue };
        let data = match v.data(src, &ino)? {
            Some(d) => d,
            None => continue,
        };
        let size = ino.size.min(MAX_DIR);
        let mut b = vec![0u8; size as usize];
        crate::store::read_data(src, &data, size, 0, &mut b)?;
        if let Data::Runs(r) = &data {
            for r in r.iter().filter(|r| r.pos < size) {
                walk.dir_blocks.extend(r.at.into_iter().flat_map(|a| (0..r.len / v.g.bs).map(move |k| a + k * v.g.bs)));
            }
        }
        // An indexed folder's first block and inner index blocks hold no deleted names.
        let indexed = ino.flags & 0x1000 != 0;
        let bs = v.g.bs as usize;
        let mut ents = Vec::new();
        for (i, blk) in b.chunks(bs).enumerate() {
            let index_block = (indexed && i == 0) || (le32(blk, 0) == 0 && le16(blk, 4) as usize == bs);
            ents.extend(dirents(blk, v.g.inodes, !index_block));
        }
        for (n, name, gone) in ents {
            let gone = gone || deleted;
            let Some(cur) = v.inode(src, n)? else { continue };
            let i = if gone { v.before(src, n, &cur, cur.dir())?.or_else(|| bare(&cur)) } else { Some(cur) };
            let Some(i) = i else { continue };
            if !gone && !named.insert(n) && !i.dir() {
                // A hard link: the file is shown once.
                continue;
            }
            named.insert(n);
            let modified = Some(UNIX_EPOCH + Duration::from_secs(i.mtime));
            if i.dir() {
                if seen.insert(n) {
                    let e = Entry { parent, deleted: gone, modified, state: if gone { State::Good } else { State::Live }, ..Entry::folder(name) };
                    let k = p.store().add(e);
                    queue.push_back((n, k, gone));
                }
            } else if i.file() {
                let e = file(src, &mut v, name, parent, gone, &i)?;
                p.store().add(e);
            }
        }
        done += 1;
        if p.step(done, done + queue.len() as u64) {
            return Ok(walk);
        }
    }
    // Deleted inodes no folder names any more, group by group.
    let isize = v.g.isize as usize;
    let mut lost = None;
    for gi in 0..v.groups.len() {
        let (table, _, flags, unused) = v.groups[gi];
        // Slots from here on were never handed out (INODE_UNINIT: none was); unless
        // zeroed (ITABLE_ZEROED), they may still hold the earlier file system's inodes.
        let fresh = if flags & 1 != 0 { 0 } else { v.g.ipg - unused.min(v.g.ipg) };
        let old = flags & 4 == 0 && fresh < v.g.ipg;
        if table == 0 || (flags & 1 != 0 && !old) {
            continue;
        }
        let mut t = vec![0u8; (v.g.ipg * v.g.isize) as usize];
        src.read_at(v.at(table), &mut t)?;
        for (k, raw) in t.chunks_exact(isize).enumerate() {
            let n = (gi as u64 * v.g.ipg + k as u64 + 1) as u32;
            let cur = Inode::parse(raw);
            if k as u64 >= fresh {
                if old && earlier(&cur) && !named.contains(&n) {
                    let parent = *lost.get_or_insert_with(|| p.store().folder(node, lost_name));
                    let e = file(src, &mut v, format!("#{n}"), parent, true, &cur)?;
                    if e.data != Data::None {
                        let i = p.store().add(e);
                        walk.old.insert(n, i);
                    }
                }
                continue;
            }
            if cur.dtime == 0 || !cur.file() || named.contains(&n) {
                continue;
            }
            let Some(i) = v.before(src, n, &cur, false)? else { continue };
            if i.size == 0 {
                continue;
            }
            let parent = *lost.get_or_insert_with(|| p.store().folder(node, lost_name));
            let e = file(src, &mut v, format!("#{n}"), parent, true, &i)?;
            p.store().add(e);
        }
        if p.step(gi as u64 + 1, v.groups.len() as u64) {
            break;
        }
    }
    Ok(walk)
}

/// An ext folder's first block: its "." and ".." entries give (own inode, parent inode).
pub fn dot_dir(s: &[u8]) -> Option<(u32, u32)> {
    let e = s.get(..24)?;
    let ok = le32(e, 0) != 0 && le16(e, 4) == 12 && e[6] == 1 && e[8] == b'.' && le32(e, 12) != 0 && le16(e, 16) >= 12 && e[18] == 2 && &e[20..22] == b"..";
    ok.then(|| (le32(e, 0) as u32, le32(e, 12) as u32))
}

/// Names the earlier file system's inodes a walk found: folder blocks found on the
/// disk (`blocks`: disk offset, own inode, parent inode) give their names and
/// folders, rebuilt under a folder `node()` makes. Folders holding none of them are left out.
pub fn rebuild(src: &mut dyn ReadAt, w: &Walk, blocks: &[(u64, u32, u32)], lost_name: &str, p: &mut dyn Progress, node: &mut dyn FnMut() -> u32) -> io::Result<()> {
    use crate::fat::Node;
    if w.old.is_empty() {
        return Ok(());
    }
    let mut dirs: HashMap<u32, (u32, Vec<(u32, String)>)> = HashMap::new();
    let mut b = vec![0u8; w.bs as usize];
    for &(at, own, parent) in blocks {
        if at < w.base || at >= w.base + w.size || !(at - w.base).is_multiple_of(w.bs) || w.dir_blocks.contains(&at) || dirs.contains_key(&own) {
            continue;
        }
        src.read_at(at, &mut b)?;
        dirs.insert(own, (parent, dirents(&b, w.inodes, false).into_iter().map(|(i, n, _)| (i, n)).collect()));
    }
    let mut names = HashMap::new();
    for (_, ents) in dirs.values() {
        for (i, n) in ents.iter().filter(|e| dirs.contains_key(&e.0)) {
            names.insert(*i, n.clone());
        }
    }
    // Folders kept: those with an earlier file, and the ones above them.
    let mut keep = HashSet::new();
    for (&own, (_, ents)) in &dirs {
        if ents.iter().any(|e| w.old.contains_key(&e.0)) {
            let mut d = own;
            while d != ROOT && keep.insert(d) {
                match dirs.get(&d) {
                    Some(&(parent, _)) => d = parent,
                    None => break,
                }
            }
        }
    }
    if keep.is_empty() {
        return Ok(());
    }
    let top = node();
    let mut s = p.store();
    let mut nodes = std::collections::BTreeMap::new();
    for &own in keep.iter().filter(|o| dirs.contains_key(o)) {
        let name = names.get(&own).cloned().unwrap_or_else(|| format!("#{own}"));
        let i = s.add(Entry { deleted: true, state: State::Good, ..Entry::folder(name) });
        let parent = dirs[&own].0;
        nodes.insert(own, Node { i, parent: (parent != ROOT).then_some(parent) });
    }
    for (own, node) in &nodes {
        for (ino, name) in &dirs[own].1 {
            if let Some(&i) = w.old.get(ino) {
                if s.e[i as usize].name.starts_with('#') {
                    s.e[i as usize].name = name.clone();
                    s.reparent(i, node.i);
                }
            }
        }
    }
    crate::fat::link(&mut s, &nodes, top, lost_name);
    Ok(())
}

/// A deleted name whose inode has no blocks anywhere: still listed, with no data.
fn bare(cur: &Inode) -> Option<Inode> {
    (cur.file() && !cur.live()).then(|| cur.clone())
}

fn file(src: &mut dyn ReadAt, v: &mut Vol, name: String, parent: u32, deleted: bool, i: &Inode) -> io::Result<Entry> {
    let data = if i.mapped() { v.data(src, i)?.unwrap_or(Data::None) } else { Data::None };
    let state = match (&data, deleted) {
        (_, false) => State::Live,
        (Data::None, true) => State::Overwritten,
        (Data::Bytes(_), true) => State::Good,
        (Data::Runs(r) | Data::Lznt1 { runs: r, .. }, true) => v.state(src, r)?,
    };
    Ok(Entry { name, parent, dir: false, deleted, size: i.size, modified: Some(UNIX_EPOCH + Duration::from_secs(i.mtime)), state, data })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::store::Store;
    use std::sync::{Mutex, MutexGuard};

    struct P(Mutex<Store>);
    impl Progress for P {
        fn step(&mut self, _: u64, _: u64) -> bool {
            false
        }
        fn store(&mut self) -> MutexGuard<'_, Store> {
            self.0.lock().unwrap()
        }
    }

    const BS: usize = 1024;

    fn inode(img: &mut [u8], n: usize, mode: u16, size: u32, links: u16, dtime: u32, extents: &[(u32, u16, u32)]) {
        let o = 5 * BS + (n - 1) * 128;
        let i = &mut img[o..o + 128];
        i[0..2].copy_from_slice(&mode.to_le_bytes());
        i[4..8].copy_from_slice(&size.to_le_bytes());
        i[0x10..0x14].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        i[0x14..0x18].copy_from_slice(&dtime.to_le_bytes());
        i[0x1A..0x1C].copy_from_slice(&links.to_le_bytes());
        i[0x20..0x24].copy_from_slice(&0x8_0000u32.to_le_bytes());
        let b = &mut i[0x28..0x64];
        b[0..2].copy_from_slice(&0xF30Au16.to_le_bytes());
        b[2..4].copy_from_slice(&(extents.len() as u16).to_le_bytes());
        b[4..6].copy_from_slice(&4u16.to_le_bytes());
        for (k, &(lb, len, start)) in extents.iter().enumerate() {
            let e = &mut b[12 + k * 12..24 + k * 12];
            e[0..4].copy_from_slice(&lb.to_le_bytes());
            e[4..6].copy_from_slice(&len.to_le_bytes());
            e[8..12].copy_from_slice(&start.to_le_bytes());
        }
    }

    fn dirent(b: &mut [u8], at: usize, ino: u32, rl: u16, name: &str, ft: u8) {
        b[at..at + 4].copy_from_slice(&ino.to_le_bytes());
        b[at + 4..at + 6].copy_from_slice(&rl.to_le_bytes());
        b[at + 6] = name.len() as u8;
        b[at + 7] = ft;
        b[at + 8..at + 8 + name.len()].copy_from_slice(name.as_bytes());
    }

    /// One 1 KiB-block group: a live file, a deleted file whose inode lost its
    /// extents (an older copy is in the journal), and a live folder.
    pub fn image() -> Vec<u8> {
        let mut d = vec![0u8; 256 * BS];
        let sb = &mut d[1024..2048];
        sb[0x00..0x04].copy_from_slice(&32u32.to_le_bytes());
        sb[0x04..0x08].copy_from_slice(&256u32.to_le_bytes());
        sb[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
        sb[0x20..0x24].copy_from_slice(&8192u32.to_le_bytes());
        sb[0x28..0x2C].copy_from_slice(&32u32.to_le_bytes());
        sb[0x38..0x3A].copy_from_slice(&[0x53, 0xEF]);
        sb[0x4C..0x50].copy_from_slice(&1u32.to_le_bytes());
        sb[0x58..0x5A].copy_from_slice(&128u16.to_le_bytes());
        sb[0x5C..0x60].copy_from_slice(&4u32.to_le_bytes());
        sb[0x60..0x64].copy_from_slice(&0x40u32.to_le_bytes());
        sb[0xE0..0xE4].copy_from_slice(&8u32.to_le_bytes());
        // Group descriptor: block bitmap 3, inode table 5.
        let gd = &mut d[2048..2080];
        gd[0..4].copy_from_slice(&3u32.to_le_bytes());
        gd[8..12].copy_from_slice(&5u32.to_le_bytes());
        // Block 40 is used again by something else.
        d[3 * BS + 4] |= 0x80;
        inode(&mut d, 2, 0x41ED, BS as u32, 3, 0, &[(0, 1, 20)]);
        inode(&mut d, 8, 0x8180, 4 * BS as u32, 1, 0, &[(0, 4, 100)]);
        inode(&mut d, 12, 0x81A4, 5, 1, 0, &[(0, 1, 21)]);
        inode(&mut d, 13, 0x81A4, 0, 0, 1_700_000_100, &[]);
        inode(&mut d, 14, 0x41ED, BS as u32, 2, 0, &[(0, 1, 22)]);
        let root = 20 * BS;
        dirent(&mut d, root, 2, 12, ".", 2);
        dirent(&mut d, root + 12, 2, 12, "..", 2);
        // "keep.txt" covers the deleted "gone.jpg" after it.
        dirent(&mut d, root + 24, 12, 32, "keep.txt", 1);
        dirent(&mut d, root + 40, 13, 16, "gone.jpg", 1);
        dirent(&mut d, root + 56, 14, (BS - 56) as u16, "Docs", 2);
        d[21 * BS..21 * BS + 5].copy_from_slice(b"hello");
        let docs = 22 * BS;
        dirent(&mut d, docs, 14, 12, ".", 2);
        dirent(&mut d, docs + 12, 2, (BS - 12) as u16, "..", 2);
        // Journal (blocks 100..103): superblock, a descriptor for inode table block 6, its copy.
        let j = 100 * BS;
        d[j..j + 4].copy_from_slice(&0xC03B_3998u32.to_be_bytes());
        d[j + 4..j + 8].copy_from_slice(&4u32.to_be_bytes());
        let ds = 101 * BS;
        d[ds..ds + 4].copy_from_slice(&0xC03B_3998u32.to_be_bytes());
        d[ds + 4..ds + 8].copy_from_slice(&1u32.to_be_bytes());
        d[ds + 8..ds + 12].copy_from_slice(&7u32.to_be_bytes());
        d[ds + 12..ds + 16].copy_from_slice(&6u32.to_be_bytes());
        d[ds + 18..ds + 20].copy_from_slice(&(2u16 | 8).to_be_bytes());
        let copy = 102 * BS;
        let blk6: Vec<u8> = d[6 * BS..7 * BS].to_vec();
        d[copy..copy + BS].copy_from_slice(&blk6);
        // Inode 13 (offset 512 in block 6) as it was: 2000 bytes in blocks 40-41.
        let mut tmp = d.clone();
        inode(&mut tmp, 13, 0x81A4, 2000, 1, 0, &[(0, 2, 40)]);
        d[copy + 512..copy + 640].copy_from_slice(&tmp[6 * BS + 512..6 * BS + 640]);
        d[40 * BS..40 * BS + 2000].fill(b'G');
        d
    }

    #[test]
    fn superblock_and_tree() {
        let d = image();
        assert_eq!(superblock(&d[1024..2048]), Some(("ext4", 256 * 1024, 1024)));
        let g = geo(0, &d[1024..2048]).unwrap();
        assert_eq!(g.gdt, 2048);
        let mut p = P(Mutex::new(Store::default()));
        let node = p.0.lock().unwrap().folder(0, "Vol");
        let mut src = crate::disk::sectors(d);
        scan(&mut src, g, node, "Lost files", &mut p).unwrap();
        let s = p.0.into_inner().unwrap();
        let get = |p: &[&str]| s.find(0, p).map(|i| &s.e[i as usize]);
        assert_eq!(get(&["Vol", "keep.txt"]).map(|e| (e.deleted, e.state, e.size)), Some((false, State::Live, 5)));
        assert!(get(&["Vol", "Docs"]).is_some_and(|e| e.dir));
        let gone = get(&["Vol", "gone.jpg"]).expect("deleted name in the slack");
        assert_eq!((gone.deleted, gone.state, gone.size), (true, State::Partial, 2000), "inode from the journal; block 40 reused");
        let mut out = Vec::new();
        crate::store::copy(&mut src, &gone.data, gone.size, &mut out).unwrap();
        assert!(out.iter().all(|&c| c == b'G'));
        assert_eq!(s.files, 2, "the journal inode is no file of the tree");
    }

    /// Inode slots the current file system never handed out still hold an earlier
    /// file; a folder block found on the disk gives its name and folder.
    /// Two groups, the first group's descriptors overwritten (a new file system's
    /// header written over them): group 1's copy gives the inode table back.
    #[test]
    fn group_descriptors_from_the_backup_copy() {
        let mut d = image();
        d.resize(8200 * BS, 0);
        d[1024 + 0x04..1024 + 0x08].copy_from_slice(&8200u32.to_le_bytes());
        d[1024 + 0x28..1024 + 0x2C].copy_from_slice(&16u32.to_le_bytes());
        let table: Vec<u8> = d[2048..2048 + 32].iter().copied().chain([8195u32, 0, 8196].iter().flat_map(|v| v.to_le_bytes()).chain([0; 20])).collect();
        d[8194 * BS..8194 * BS + 64].copy_from_slice(&table);
        d[2048..2048 + 64].fill(0xEE);
        let g = geo(0, &d[1024..2048]).unwrap();
        assert_eq!(g.groups, 2);
        let mut p = P(Mutex::new(Store::default()));
        let node = p.0.lock().unwrap().folder(0, "Vol");
        scan(&mut crate::disk::Src::new(io::Cursor::new(d)), g, node, "Lost files", &mut p).unwrap();
        let s = p.0.into_inner().unwrap();
        assert!(s.find(0, &["Vol", "keep.txt"]).is_some() && s.find(0, &["Vol", "Docs"]).is_some());
    }

    #[test]
    fn earlier_inodes_named_by_found_folder_blocks() {
        let mut d = image();
        // 10 of the 32 slots never used: inodes 23..32.
        d[2048 + 0x1C..2048 + 0x1E].copy_from_slice(&10u16.to_le_bytes());
        inode(&mut d, 25, 0x81A4, 3, 1, 0, &[(0, 1, 50)]);
        d[50 * BS..50 * BS + 3].copy_from_slice(b"old");
        let blk = 60 * BS;
        dirent(&mut d, blk, 30, 12, ".", 2);
        dirent(&mut d, blk + 12, 2, 12, "..", 2);
        dirent(&mut d, blk + 24, 25, (BS - 24) as u16, "photo.txt", 1);
        assert_eq!(dot_dir(&d[blk..]), Some((30, 2)));
        let g = geo(0, &d[1024..2048]).unwrap();
        let mut p = P(Mutex::new(Store::default()));
        let node = p.0.lock().unwrap().folder(0, "Vol");
        let mut src = crate::disk::sectors(d);
        let w = scan(&mut src, g, node, "Lost files", &mut p).unwrap();
        assert_eq!(w.old.keys().copied().collect::<Vec<_>>(), [25]);
        // The live tree's own folder blocks are no earlier folders.
        let blocks = [(20 * BS as u64, 2, 2), (22 * BS as u64, 14, 2), (blk as u64, 30, 2)];
        let top_i = p.0.lock().unwrap().folder(0, "Earlier");
        let mut q = P(Mutex::new(std::mem::take(&mut *p.0.lock().unwrap())));
        rebuild(&mut src, &w, &blocks, "Lost files", &mut q, &mut || top_i).unwrap();
        let s = q.0.into_inner().unwrap();
        let f = s.find(0, &["Earlier", "#30", "photo.txt"]).map(|i| &s.e[i as usize]).expect("named and in its folder");
        assert_eq!((f.deleted, f.state, f.size), (true, State::Good, 3));
        let mut out = Vec::new();
        crate::store::copy(&mut src, &f.data, f.size, &mut out).unwrap();
        assert_eq!(out, b"old");
        assert_eq!(s.kids[s.find(0, &["Earlier"]).unwrap() as usize].len(), 1, "no folder for the live tree's blocks");
    }
}
