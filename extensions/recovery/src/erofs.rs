//! EROFS (read-only system images: Android, Home Assistant OS). The superblock
//! (1 KiB in) gives the block size, the metadata area and the root's inode
//! number; an inode is 32 or 64 bytes at the metadata area + 32 × its number.
//! Folders are blocks of 12-byte entries (inode number, name offset, type)
//! followed by the names. Data is plain (whole blocks from the inode's block
//! address), inline (whole blocks, the tail right after the inode) or LZ4-
//! compressed: a map header after the inode, then one index per logical
//! cluster (8 bytes, or packed in 4- and 2-byte forms); a head cluster starts
//! an extent at its offset, decoded from its physical cluster (one block, or
//! as many as the next index says). A file's tail, or a whole small file, may
//! be a fragment: a stretch of the packed inode, itself compressed.
//! Compressed files are decoded into memory (128 MiB a file, 1 GiB in all);
//! chunked files are listed without data. Nothing is ever deleted here: all
//! is live. The index decoding follows Linux's `fs/erofs/zmap.c`.

use crate::disk::ReadAt;
use crate::ntfs::Progress;
use crate::store::{Data, Entry, Run, State};
use std::collections::{HashMap, HashSet};
use std::io;
use std::time::{Duration, UNIX_EPOCH};

fn le16(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 2).map_or(0, |x| u16::from_le_bytes([x[0], x[1]]) as u64)
}

fn le32(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()) as u64)
}

fn le64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map_or(0, |x| u64::from_le_bytes(x.try_into().unwrap()))
}

/// An EROFS superblock (1 KiB into the volume): the volume's size in bytes.
pub fn header(b: &[u8]) -> Option<u64> {
    let bits = *b.get(12)? as u64;
    (le32(b, 0) == 0xE0F5_E1E2 && (9..=16).contains(&bits)).then(|| le32(b, 36) << bits).filter(|&n| n > 0)
}

/// Folder bytes read at most, inodes listed at most.
const MAX_DIR: u64 = 16 << 20;
const MAX_ITEMS: usize = 1 << 22;
const MAX_FILE: u64 = 128 << 20;
const MAX_ALL: u64 = 1 << 30;
/// Decoded extents of the packed inode kept at most.
const MAX_CACHE: usize = 64 << 20;

struct Inode {
    dir: bool,
    file: bool,
    size: u64,
    time: u64,
    data: Data,
    /// Compressed: where its map header is (from the volume's start).
    map: Option<u64>,
    compact: bool,
}

struct Geo {
    base: u64,
    bs: u64,
    meta: u64,
    built: u64,
    zero_pad: bool,
}

/// An LZ4 block, `n` bytes out at most; a broken one gives what it got so far.
fn lz4(src: &[u8], n: usize) -> Vec<u8> {
    let mut o: Vec<u8> = Vec::with_capacity(n);
    let mut i = 0;
    let len = |i: &mut usize, mut v: usize| {
        if v == 15 {
            while let Some(&b) = src.get(*i) {
                *i += 1;
                v += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        v
    };
    while i < src.len() && o.len() < n {
        let t = src[i] as usize;
        i += 1;
        let l = len(&mut i, t >> 4);
        let Some(lit) = src.get(i..i + l) else { break };
        o.extend_from_slice(lit);
        i += l;
        if o.len() >= n || i + 2 > src.len() {
            break;
        }
        let off = src[i] as usize | (src[i + 1] as usize) << 8;
        i += 2;
        let m = len(&mut i, t & 15) + 4;
        if off == 0 || off > o.len() {
            break;
        }
        let from = o.len() - off;
        for k in 0..m.min(n - o.len()) {
            o.push(o[from + k]);
        }
    }
    o.truncate(n);
    o
}

/// An index: (type, cluster offset or the distance to the head, physical
/// block of a head, compressed blocks a non-head names).
type Lc = (u64, u64, u64, u64);
/// An extent: (start, end, type, physical block, blocks).
type Ext = (u64, u64, u64, u64, u64);
const NONHEAD: u64 = 2;
const CBLKCNT: u64 = 1 << 11;

/// A compressed inode's map.
struct Z {
    size: u64,
    frag: u64,
    advise: u64,
    whole_frag: bool,
    lbits: u64,
    total: u64,
    compact: bool,
    /// The indexes' start (from the volume's start) and bytes.
    ebase: u64,
    idx: Vec<u8>,
}

impl Z {
    fn read(src: &mut dyn ReadAt, g: &Geo, map: u64, compact: bool, size: u64) -> io::Result<Z> {
        let mut h = [0u8; 8];
        src.read_at(g.base + map, &mut h)?;
        let lbits = (h[7] & 7) as u64 + 12;
        let total = size.div_ceil(1 << lbits);
        let mut idx = vec![0u8; (total * 8 + 64).min(8 << 20) as usize];
        src.read_at(g.base + map + 8, &mut idx)?;
        Ok(Z { size, frag: le32(&h, 0), advise: le16(&h, 4), whole_frag: h[7] & 0x80 != 0, lbits, total, compact, ebase: map + 8, idx })
    }

    fn lc(&self, lcn: u64) -> Option<Lc> {
        let big = self.advise & 2 != 0;
        if !self.compact {
            let e = self.idx.get(lcn as usize * 8..lcn as usize * 8 + 8)?;
            let t = le16(e, 0) & 3;
            if t == NONHEAD {
                let d0 = le16(e, 4);
                return Some(if d0 & CBLKCNT != 0 { (t, 1, 0, d0 & !CBLKCNT) } else { (t, d0, 0, 0) });
            }
            return Some((t, le16(e, 2), le32(e, 4), 0));
        }
        // The first indexes up to a 32-byte boundary are 4 bytes each, then
        // packs of 16 in 2 bytes (if so advised), the rest 4 bytes again.
        let init = ((32 - self.ebase % 32) / 4) & 7;
        let two = if self.advise & 1 != 0 && init < self.total { (self.total - init) / 16 * 16 } else { 0 };
        let (mut pos, mut shift, mut l) = (0, 2, lcn);
        if l >= init {
            pos += init * 4;
            l -= init;
            if l < two {
                shift = 1;
            } else {
                pos += two * 2;
                l -= two;
            }
        }
        pos += l << shift;
        let vcnt: u64 = if shift == 2 { 2 } else { 16 };
        let pack = vcnt << shift;
        let abs = self.ebase + pos;
        let start = (abs / pack * pack).checked_sub(self.ebase)? as usize;
        let inp = self.idx.get(start..start + pack as usize)?;
        let i = ((abs % pack) >> shift) as i64;
        let lobits = self.lbits.max(12);
        let enc = (pack - 4) * 8 / vcnt;
        let dec = |j: i64| -> (u64, u64) {
            let p = (enc as i64 * j) as usize;
            let mut w = [0u8; 4];
            for (k, x) in w.iter_mut().enumerate() {
                *x = *inp.get(p / 8 + k).unwrap_or(&0);
            }
            let v = (u32::from_le_bytes(w) >> (p & 7)) as u64;
            (v & ((1 << lobits) - 1), (v >> lobits) & 3)
        };
        let (lo, t) = dec(i);
        if t == NONHEAD {
            if lo & CBLKCNT != 0 {
                return Some((t, 1, 0, lo & !CBLKCNT));
            }
            if i + 1 != vcnt as i64 {
                return Some((t, lo, 0, 0));
            }
            // A pack's last index keeps another distance: this one comes from the one before.
            let (lo2, t2) = dec(i - 1);
            let d = if t2 != NONHEAD {
                0
            } else if lo2 & CBLKCNT != 0 {
                1
            } else {
                lo2
            };
            return Some((t, d + 1, 0, 0));
        }
        // A head's block: the pack's base plus the physical clusters before it.
        let mut nblk: i64 = if big { 0 } else { 1 };
        let mut j = i;
        while j > 0 {
            j -= 1;
            let (l2, t2) = dec(j);
            if !big {
                if t2 == NONHEAD {
                    j -= l2 as i64;
                }
                if j >= 0 {
                    nblk += 1;
                }
            } else if t2 == NONHEAD {
                if l2 & CBLKCNT != 0 {
                    j -= 1;
                    nblk += (l2 & !CBLKCNT) as i64;
                } else if l2 <= 1 {
                    return None;
                } else {
                    j -= l2 as i64 - 2;
                }
            } else {
                nblk += 1;
            }
        }
        Some((t, lo, (le32(inp, pack as usize - 4) as i64 + nblk) as u64, 0))
    }

    fn extents(&self) -> Option<Vec<Ext>> {
        let mut heads = Vec::new();
        for lcn in 0..self.total {
            let (t, lo, pblk, _) = self.lc(lcn)?;
            if t != NONHEAD {
                heads.push((lcn, (lcn << self.lbits) + lo, t, pblk));
            }
        }
        let mut out = Vec::new();
        for (k, &(lcn, start, t, pblk)) in heads.iter().enumerate() {
            let end = heads.get(k + 1).map_or(self.size, |h| h.1).min(self.size);
            // A big physical cluster says its blocks in the next index.
            let big = if t == 1 { self.advise & 2 != 0 } else { self.advise & 4 != 0 };
            let blocks = match (big && lcn + 1 < self.total).then(|| self.lc(lcn + 1)).flatten() {
                Some((NONHEAD, _, _, c)) if c > 0 => c,
                _ => 1,
            };
            out.push((start, end, t, pblk, blocks));
        }
        Some(out)
    }
}

/// One extent's bytes (not a fragment).
fn extent(src: &mut dyn ReadAt, g: &Geo, e: Ext) -> io::Result<Option<Vec<u8>>> {
    let (start, end, t, pblk, blocks) = e;
    let n = (end - start) as usize;
    let mut raw = vec![0u8; (blocks * g.bs).min(MAX_FILE) as usize];
    src.read_at(g.base + pblk * g.bs, &mut raw)?;
    let d = if t == 0 {
        raw.truncate(n);
        raw
    } else {
        // Compressed data ends at its physical cluster's end: zeros before it.
        let skip = if g.zero_pad { raw.iter().take(g.bs as usize).take_while(|&&b| b == 0).count() } else { 0 };
        lz4(&raw[skip..], n)
    };
    Ok((d.len() == n).then_some(d))
}

/// The packed inode (fragments' home): its extents and those decoded so far.
struct Packed {
    ext: Vec<Ext>,
    cache: HashMap<u64, Vec<u8>>,
    held: usize,
}

impl Packed {
    fn read(&mut self, src: &mut dyn ReadAt, g: &Geo, from: u64, n: u64) -> io::Result<Option<Vec<u8>>> {
        let mut out = Vec::with_capacity(n as usize);
        let k0 = self.ext.partition_point(|e| e.1 <= from);
        for &e in self.ext.get(k0..).unwrap_or_default() {
            if out.len() as u64 >= n || e.0 >= from + n {
                break;
            }
            if !self.cache.contains_key(&e.0) {
                let Some(d) = extent(src, g, e)? else { return Ok(None) };
                if self.held + d.len() > MAX_CACHE {
                    self.cache.clear();
                    self.held = 0;
                }
                self.held += d.len();
                self.cache.insert(e.0, d);
            }
            let d = &self.cache[&e.0];
            let a = (from.max(e.0) - e.0) as usize;
            let b = ((from + n).min(e.1) - e.0) as usize;
            out.extend_from_slice(&d[a..b]);
        }
        Ok((out.len() as u64 == n).then_some(out))
    }
}

/// A compressed file's bytes, its fragment from the packed inode.
fn unpack(src: &mut dyn ReadAt, g: &Geo, z: &Z, packed: &mut Option<Packed>) -> io::Result<Option<Vec<u8>>> {
    if z.whole_frag {
        return match packed {
            Some(p) => p.read(src, g, z.frag, z.size),
            None => Ok(None),
        };
    }
    let Some(ext) = z.extents() else { return Ok(None) };
    // The extent holding the last byte is the fragment, when so advised.
    let tail = if z.advise & 0x20 != 0 { ext.iter().rposition(|e| e.0 < z.size) } else { None };
    let mut out = Vec::with_capacity(z.size as usize);
    for (k, &e) in ext.iter().enumerate() {
        if e.0 >= e.1 {
            continue;
        }
        let d = match (Some(k) == tail, packed.as_mut()) {
            (true, Some(p)) => p.read(src, g, z.frag, e.1 - e.0)?,
            (true, None) => None,
            (false, _) => extent(src, g, e)?,
        };
        let Some(d) = d.filter(|_| e.0 == out.len() as u64) else { return Ok(None) };
        out.extend_from_slice(&d);
    }
    Ok((out.len() as u64 == z.size).then_some(out))
}

fn inode(src: &mut dyn ReadAt, g: &Geo, nid: u64) -> io::Result<Inode> {
    let at = g.meta + nid * 32;
    let mut b = [0u8; 64];
    src.read_at(g.base + at, &mut b)?;
    let fmt = le16(&b, 0);
    let ext = fmt & 1 != 0;
    let layout = (fmt >> 1) & 7;
    let mode = le16(&b, 4);
    let (size, time, own) = if ext { (le64(&b, 8), le64(&b, 32), 64) } else { (le32(&b, 8), g.built, 32) };
    let icount = le16(&b, 2);
    let xattrs = if icount == 0 { 0 } else { 12 + (icount - 1) * 4 };
    let raw = le32(&b, 16);
    let blocks = |n: u64| Run { pos: 0, at: Some(g.base + raw * g.bs), len: n };
    let data = match layout {
        0 => Data::Runs(vec![blocks(size)]),
        2 => {
            let whole = size / g.bs * g.bs;
            let mut r = Vec::new();
            if whole > 0 {
                r.push(blocks(whole));
            }
            if size > whole {
                r.push(Run { pos: whole, at: Some(g.base + at + own + xattrs), len: size - whole });
            }
            Data::Runs(r)
        }
        _ => Data::None,
    };
    let map = matches!(layout, 1 | 3).then(|| (at + own + xattrs).next_multiple_of(8));
    Ok(Inode { dir: mode & 0xF000 == 0x4000, file: mode & 0xF000 == 0x8000, size, time, data, map, compact: layout == 3 })
}

/// A folder's entries: (inode number, name).
fn entries(src: &mut dyn ReadAt, g: &Geo, i: &Inode) -> io::Result<Vec<(u64, String)>> {
    let Data::Runs(runs) = &i.data else { return Ok(Vec::new()) };
    let mut d = vec![0u8; i.size.min(MAX_DIR) as usize];
    for r in runs {
        let (Some(at), Some(part)) = (r.at, d.get_mut(r.pos as usize..(r.pos + r.len).min(MAX_DIR) as usize)) else { continue };
        src.read_at(at, part)?;
    }
    let mut out = Vec::new();
    for blk in d.chunks(g.bs as usize) {
        let n = (le16(blk, 8) / 12) as usize;
        for k in 0..n {
            let e = k * 12;
            let from = le16(blk, e + 8) as usize;
            let to = if k + 1 < n { le16(blk, e + 20) as usize } else { blk.len() };
            let Some(name) = blk.get(from..to.max(from)) else { break };
            let name = name.split(|&c| c == 0).next().unwrap_or_default();
            if name != b"." && name != b".." && !name.is_empty() {
                out.push((le64(blk, e), String::from_utf8_lossy(name).into_owned()));
            }
        }
    }
    Ok(out)
}

pub fn scan(src: &mut dyn ReadAt, start: u64, node: u32, p: &mut dyn Progress) -> io::Result<()> {
    let mut sb = [0u8; 128];
    src.read_at(start + 1024, &mut sb)?;
    if header(&sb).is_none() {
        return Ok(());
    }
    let g = Geo { base: start, bs: 1 << sb[12], meta: le32(&sb, 40) << sb[12], built: le64(&sb, 24), zero_pad: le32(&sb, 80) & 1 != 0 };
    // Fragments live in the packed inode the superblock names.
    let pid = le64(&sb, 96);
    let mut packed = None;
    if le32(&sb, 80) & 0x20 != 0 && pid != 0 {
        let p = inode(src, &g, pid)?;
        if let Some(map) = p.map {
            if let Some(ext) = Z::read(src, &g, map, p.compact, p.size)?.extents() {
                packed = Some(Packed { ext, cache: HashMap::new(), held: 0 });
            }
        }
    }
    let mut budget = MAX_ALL;
    let all = le64(&sb, 16);
    let mut todo = vec![(le16(&sb, 14), node)];
    let mut seen = HashSet::new();
    let mut items = 0;
    while let Some((nid, folder)) = todo.pop() {
        if !seen.insert(nid) || items > MAX_ITEMS {
            continue;
        }
        let i = inode(src, &g, nid)?;
        if !i.dir {
            continue;
        }
        for (k, name) in entries(src, &g, &i)? {
            items += 1;
            let c = inode(src, &g, k)?;
            let time = (c.time > 0).then(|| UNIX_EPOCH + Duration::from_secs(c.time));
            if c.dir {
                let f = p.store().add(Entry { name, parent: folder, dir: true, deleted: false, size: 0, modified: time, state: State::Live, data: Data::None });
                todo.push((k, f));
            } else if c.file {
                let mut data = c.data;
                if let Some(map) = c.map.filter(|_| c.size <= MAX_FILE && c.size <= budget) {
                    let z = Z::read(src, &g, map, c.compact, c.size)?;
                    if let Some(b) = unpack(src, &g, &z, &mut packed)? {
                        budget -= c.size;
                        data = Data::Bytes(b.into());
                    }
                }
                p.store().add(Entry { name, parent: folder, dir: false, deleted: false, size: c.size, modified: time, state: State::Live, data });
            }
        }
        if p.step(items as u64, all) {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    /// An EROFS image of 4 KiB blocks, metadata from block 1: the root
    /// (extended inode, number 0) holding a.txt (compact, inline "hello") and
    /// sub/ (number 4) with big.bin (plain: one whole block of 7s at block 3),
    /// and c.bin (number 8): 6000 bytes of "ab", LZ4 in block 5 behind zeros,
    /// mapped by 8-byte indexes.
    pub fn image() -> Vec<u8> {
        let bs = 4096usize;
        let mut d = vec![0u8; 8 * bs];
        let sb = 1024;
        d[sb..sb + 4].copy_from_slice(&0xE0F5_E1E2u32.to_le_bytes());
        d[sb + 12] = 12;
        d[sb + 14..sb + 16].copy_from_slice(&0u16.to_le_bytes());
        d[sb + 16..sb + 24].copy_from_slice(&4u64.to_le_bytes());
        d[sb + 24..sb + 32].copy_from_slice(&1_700_000_000u64.to_le_bytes());
        d[sb + 36..sb + 40].copy_from_slice(&8u32.to_le_bytes());
        d[sb + 40..sb + 44].copy_from_slice(&1u32.to_le_bytes());
        // Compressed data is padded with zeros in front.
        d[sb + 80] = 1;
        let meta = bs;
        // A folder block: entries, then names.
        let folder = |items: &[(u64, &str, u8)]| {
            let mut b = vec![0u8; bs];
            let mut name_at = items.len() * 12;
            for (k, (nid, name, kind)) in items.iter().enumerate() {
                b[k * 12..k * 12 + 8].copy_from_slice(&nid.to_le_bytes());
                b[k * 12 + 8..k * 12 + 10].copy_from_slice(&(name_at as u16).to_le_bytes());
                b[k * 12 + 10] = *kind;
                b[name_at..name_at + name.len()].copy_from_slice(name.as_bytes());
                name_at += name.len();
            }
            b
        };
        d[2 * bs..3 * bs].copy_from_slice(&folder(&[(0, ".", 2), (0, "..", 2), (2, "a.txt", 1), (4, "sub", 2), (8, "c.bin", 1)]));
        d[4 * bs..5 * bs].copy_from_slice(&folder(&[(4, ".", 2), (0, "..", 2), (6, "big.bin", 1)]));
        d[3 * bs..4 * bs].fill(7);
        // Root: extended (64 bytes), plain, its folder block at block 2.
        let r = meta;
        d[r..r + 2].copy_from_slice(&1u16.to_le_bytes());
        d[r + 4..r + 6].copy_from_slice(&0o40755u16.to_le_bytes());
        d[r + 8..r + 16].copy_from_slice(&(bs as u64).to_le_bytes());
        d[r + 16..r + 20].copy_from_slice(&2u32.to_le_bytes());
        d[r + 32..r + 40].copy_from_slice(&1_650_000_000u64.to_le_bytes());
        // a.txt (number 2): compact, inline, "hello" right after its 32 bytes.
        let a = meta + 2 * 32;
        d[a..a + 2].copy_from_slice(&(2u16 << 1).to_le_bytes());
        d[a + 4..a + 6].copy_from_slice(&0o100644u16.to_le_bytes());
        d[a + 8..a + 12].copy_from_slice(&5u32.to_le_bytes());
        d[a + 32..a + 37].copy_from_slice(b"hello");
        // sub (number 4): compact, plain, its folder at block 4.
        let s = meta + 4 * 32;
        d[s + 4..s + 6].copy_from_slice(&0o40755u16.to_le_bytes());
        d[s + 8..s + 12].copy_from_slice(&(bs as u32).to_le_bytes());
        d[s + 16..s + 20].copy_from_slice(&4u32.to_le_bytes());
        // big.bin (number 6): compact, plain, one block at block 3.
        let b = meta + 6 * 32;
        d[b + 4..b + 6].copy_from_slice(&0o100644u16.to_le_bytes());
        d[b + 8..b + 12].copy_from_slice(&(bs as u32).to_le_bytes());
        d[b + 16..b + 20].copy_from_slice(&3u32.to_le_bytes());
        // c.bin: compact, compressed with full indexes; the map header (all
        // zero) at the next 8-byte boundary, then a head at block 5 and a non-head.
        let c = meta + 8 * 32;
        d[c..c + 2].copy_from_slice(&(1u16 << 1).to_le_bytes());
        d[c + 4..c + 6].copy_from_slice(&0o100644u16.to_le_bytes());
        d[c + 8..c + 12].copy_from_slice(&6000u32.to_le_bytes());
        let i = c + 32 + 8;
        d[i..i + 2].copy_from_slice(&1u16.to_le_bytes());
        d[i + 4..i + 8].copy_from_slice(&5u32.to_le_bytes());
        d[i + 8..i + 10].copy_from_slice(&2u16.to_le_bytes());
        d[i + 12..i + 14].copy_from_slice(&1u16.to_le_bytes());
        // "ab", then a match 2 back of 5998 bytes (15 + 23 × 255 + 114 + 4).
        let z = [&[0x2F, b'a', b'b', 2, 0][..], &[255; 23], &[114]].concat();
        d[6 * bs - z.len()..6 * bs].copy_from_slice(&z);
        d
    }
}
