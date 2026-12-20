//! squashfs 4 (read-only system images: Home Assistant OS, routers, live
//! systems). The superblock places the inode, directory and fragment tables;
//! tables are metadata blocks (a 2-byte header: size, top bit set when
//! stored) of up to 8 KiB. The root inode's directory lists names with inode
//! references (metadata block, offset); a file is a row of data blocks (each
//! stored or compressed) and maybe a tail in a fragment block shared with
//! other files. Compression: zlib, LZO, zstd (own decoders); xz, LZMA and LZ4
//! files are listed without data. Nothing is ever deleted here: all is live.

use crate::disk::ReadAt;
use crate::ntfs::Progress;
use crate::store::{Data, Entry, Run, State};
use std::collections::HashMap;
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

/// A squashfs 4 superblock: the image's size in bytes.
pub fn header(b: &[u8]) -> Option<u64> {
    let bs = le32(b, 12);
    let ok = b.starts_with(b"hsqs") && le16(b, 28) == 4 && bs.is_power_of_two() && (4096..=1 << 20).contains(&bs) && 1 << le16(b, 22) == bs;
    ok.then(|| le64(b, 40)).filter(|&n| n >= 96)
}

/// Files kept in memory at most, one and all: their blocks are compressed.
const MAX_FILE: u64 = 64 << 20;
const MAX_ALL: u64 = 1 << 30;
/// Inodes and directory entries read at most.
const MAX_ITEMS: usize = 1 << 22;

struct Img<'a> {
    src: &'a mut dyn ReadAt,
    start: u64,
    comp: u64,
    block: u64,
    inodes: u64,
    dirs: u64,
    /// Metadata blocks read: place → (bytes, place of the next).
    meta: HashMap<u64, (Vec<u8>, u64)>,
}

impl Img<'_> {
    fn unpack(&self, z: &[u8], limit: usize) -> Option<Vec<u8>> {
        match self.comp {
            1 => crate::inflate::unzlib(z, limit),
            3 => crate::lzo::lzo1x(z, limit),
            6 => crate::zstd::decompress(z, limit),
            _ => None,
        }
    }

    fn block(&mut self, at: u64) -> io::Result<Option<(Vec<u8>, u64)>> {
        if let Some(b) = self.meta.get(&at) {
            return Ok(Some(b.clone()));
        }
        let mut h = [0u8; 2];
        self.src.read_at(self.start + at, &mut h)?;
        let h = u16::from_le_bytes(h) as u64;
        let n = h & 0x7FFF;
        if n == 0 || n > 8192 {
            return Ok(None);
        }
        let mut z = vec![0u8; n as usize];
        self.src.read_at(self.start + at + 2, &mut z)?;
        let Some(b) = (if h & 0x8000 != 0 { Some(z) } else { self.unpack(&z, 8192) }) else { return Ok(None) };
        let out = (b, at + 2 + n);
        self.meta.insert(at, out.clone());
        Ok(Some(out))
    }

    /// `n` bytes of the metadata stream from block `at`, offset `off`; fewer
    /// where the stream ends unless `exact`.
    fn read(&mut self, at: u64, off: usize, n: usize) -> io::Result<Option<Vec<u8>>> {
        self.read_some(at, off, n, true)
    }

    fn read_some(&mut self, mut at: u64, mut off: usize, n: usize, exact: bool) -> io::Result<Option<Vec<u8>>> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let Some((b, next)) = self.block(at)? else {
                return Ok((!exact && !out.is_empty()).then_some(out));
            };
            let Some(part) = b.get(off..) else { return Ok(None) };
            let k = part.len().min(n - out.len());
            out.extend_from_slice(&part[..k]);
            at = next;
            off = 0;
        }
        Ok(Some(out))
    }

    /// The inode its reference names: its bytes from the start (enough for any kind's fixed part).
    fn inode(&mut self, r: u64) -> io::Result<Option<Vec<u8>>> {
        self.read_some(self.inodes + (r >> 16), (r & 0xFFFF) as usize, 64, false)
    }
}

/// A file's data: its blocks' sizes (top bit 24: stored), where they start,
/// its fragment (index, offset) and size.
struct FileInode {
    start: u64,
    size: u64,
    frag: Option<(u64, u64)>,
    sizes: Vec<u64>,
}

pub fn scan(src: &mut dyn ReadAt, start: u64, node: u32, p: &mut dyn Progress) -> io::Result<()> {
    let mut sb = [0u8; 96];
    src.read_at(start, &mut sb)?;
    if header(&sb).is_none() {
        return Ok(());
    }
    let mut img = Img { src, start, comp: le16(&sb, 20), block: le32(&sb, 12), inodes: le64(&sb, 64), dirs: le64(&sb, 72), meta: HashMap::new() };
    let frag_table = le64(&sb, 80);
    let frags = le32(&sb, 16);
    let mut budget = MAX_ALL;
    // Folders to list: (inode reference, store folder).
    let mut todo = vec![(le64(&sb, 32), node)];
    let mut seen = std::collections::HashSet::new();
    let mut items = 0;
    while let Some((r, folder)) = todo.pop() {
        if !seen.insert(r) || items > MAX_ITEMS {
            continue;
        }
        let Some(i) = img.inode(r)? else { continue };
        let (block, off, size) = match le16(&i, 0) {
            1 => (le32(&i, 16), le16(&i, 26), le16(&i, 24)),
            8 => (le32(&i, 24), le16(&i, 34), le32(&i, 20)),
            _ => continue,
        };
        // The listing is 3 bytes shorter than the size says.
        let Some(list) = img.read(img.dirs + block, off as usize, size.saturating_sub(3) as usize)? else { continue };
        let mut at = 0;
        let mut entries = Vec::new();
        while at + 12 <= list.len() {
            let (count, iblock) = (le32(&list, at) + 1, le32(&list, at + 4));
            at += 12;
            for _ in 0..count.min(256) {
                let Some(e) = list.get(at..at + 8) else { break };
                let n = le16(e, 6) as usize + 1;
                let Some(name) = list.get(at + 8..at + 8 + n) else { break };
                entries.push((iblock << 16 | le16(e, 0), String::from_utf8_lossy(name).into_owned()));
                at += 8 + n;
            }
        }
        for (r, name) in entries {
            items += 1;
            let Some(i) = img.inode(r)? else { continue };
            let time = Some(UNIX_EPOCH + Duration::from_secs(le32(&i, 8)));
            let kind = le16(&i, 0);
            if kind == 1 || kind == 8 {
                let k = p.store().add(Entry { name, parent: folder, dir: true, deleted: false, size: 0, modified: time, state: State::Live, data: Data::None });
                todo.push((r, k));
                continue;
            }
            let f = match kind {
                2 => {
                    let (frag, size) = (le32(&i, 20), le32(&i, 28));
                    FileInode { start: le32(&i, 16), size, frag: (frag != 0xFFFF_FFFF).then(|| (frag, le32(&i, 24))), sizes: Vec::new() }
                }
                9 => {
                    let (frag, size) = (le32(&i, 44), le64(&i, 24));
                    FileInode { start: le64(&i, 16), size, frag: (frag != 0xFFFF_FFFF).then(|| (frag, le32(&i, 48))), sizes: Vec::new() }
                }
                // Links, devices, sockets: no data of their own.
                _ => continue,
            };
            let head = if kind == 2 { 32 } else { 56 };
            let n = if f.frag.is_some() { f.size / img.block } else { f.size.div_ceil(img.block) };
            let Some(list) = img.read(img.inodes + (r >> 16), (r & 0xFFFF) as usize + head, (n.min(1 << 20) * 4) as usize)? else { continue };
            let f = FileInode { sizes: list.chunks(4).map(|c| le32(c, 0)).collect(), ..f };
            let data = file_data(&mut img, &f, frag_table, frags, &mut budget)?;
            p.store().add(Entry { name, parent: folder, dir: false, deleted: false, size: f.size, modified: time, state: State::Live, data });
        }
        if p.step(items as u64, le32(&sb, 4)) {
            return Ok(());
        }
    }
    Ok(())
}

/// A file's data: in place when every block is stored and there is no
/// fragment, else unpacked into memory (within the budget, else none).
fn file_data(img: &mut Img, f: &FileInode, frag_table: u64, frags: u64, budget: &mut u64) -> io::Result<Data> {
    let stored = f.sizes.iter().all(|&s| s & 1 << 24 != 0);
    if stored && f.frag.is_none() {
        let mut runs = Vec::new();
        let (mut pos, mut at) = (0, img.start + f.start);
        for &s in &f.sizes {
            let len = (s & 0xFF_FFFF).min(f.size - pos);
            runs.push(Run { pos, at: Some(at), len });
            pos += len;
            at += s & 0xFF_FFFF;
        }
        return Ok(Data::Runs(runs));
    }
    if f.size > MAX_FILE || f.size > *budget {
        return Ok(Data::None);
    }
    *budget -= f.size;
    let mut out = Vec::with_capacity(f.size as usize);
    let mut at = img.start + f.start;
    for &s in &f.sizes {
        let n = s & 0xFF_FFFF;
        let want = img.block.min(f.size - out.len() as u64) as usize;
        if n == 0 {
            // A sparse block.
            out.resize(out.len() + want, 0);
            continue;
        }
        let mut z = vec![0u8; n as usize];
        img.src.read_at(at, &mut z)?;
        at += n;
        let b = if s & 1 << 24 != 0 { Some(z) } else { img.unpack(&z, img.block as usize) };
        match b {
            Some(b) => out.extend_from_slice(&b[..want.min(b.len())]),
            None => return Ok(Data::None),
        }
    }
    if let Some((k, off)) = f.frag {
        if k >= frags {
            return Ok(Data::None);
        }
        // The fragment table's index: one 8-byte pointer per 512 entries.
        let mut ptr = [0u8; 8];
        img.src.read_at(img.start + frag_table + k / 512 * 8, &mut ptr)?;
        let Some(e) = img.read(u64::from_le_bytes(ptr), (k % 512 * 16) as usize, 16)? else { return Ok(Data::None) };
        let (fs, n) = (le64(&e, 0), le32(&e, 8));
        let len = n & 0xFF_FFFF;
        if len == 0 || len > img.block + 64 {
            return Ok(Data::None);
        }
        let mut z = vec![0u8; len as usize];
        img.src.read_at(img.start + fs, &mut z)?;
        let b = if n & 1 << 24 != 0 { Some(z) } else { img.unpack(&z, img.block as usize) };
        let tail = (f.size - out.len() as u64) as usize;
        match b.as_ref().and_then(|b| b.get(off as usize..off as usize + tail)) {
            Some(t) => out.extend_from_slice(t),
            None => return Ok(Data::None),
        }
    }
    if out.len() as u64 != f.size {
        return Ok(Data::None);
    }
    Ok(Data::Bytes(out.into()))
}

#[cfg(test)]
pub mod tests {
    /// A squashfs image, all stored (no compression), 4 KiB blocks: the root
    /// folder with a.txt ("hello", in a fragment) and sub/ with big.bin (one
    /// whole 4 KiB block of 7s, then "end" in the same fragment block).
    pub fn image() -> Vec<u8> {
        let mut d = vec![0u8; 64 << 10];
        let meta = |d: &mut Vec<u8>, at: usize, b: &[u8]| {
            d[at..at + 2].copy_from_slice(&(0x8000u16 | b.len() as u16).to_le_bytes());
            d[at + 2..at + 2 + b.len()].copy_from_slice(b);
        };
        // Data: big.bin's block at 4096; the fragment block at 8192: "hello" then "end".
        d[4096..8192].fill(7);
        d[8192..8197].copy_from_slice(b"hello");
        d[8197..8200].copy_from_slice(b"end");
        let head = |kind: u16, n: u32| [&kind.to_le_bytes()[..], &0o644u16.to_le_bytes(), &[0; 4], &1_700_000_000u32.to_le_bytes(), &n.to_le_bytes()].concat();
        // Inodes (one metadata block at 12288): root dir (0), sub dir (32), a.txt (64), big.bin (96).
        let dir = |n: u32, block: u32, size: u16, off: u16| [head(1, n), block.to_le_bytes().to_vec(), 2u32.to_le_bytes().to_vec(), size.to_le_bytes().to_vec(), off.to_le_bytes().to_vec(), 1u32.to_le_bytes().to_vec()].concat();
        let file = |n: u32, start: u32, frag: u32, off: u32, size: u32, blocks: &[u32]| [head(2, n), start.to_le_bytes().to_vec(), frag.to_le_bytes().to_vec(), off.to_le_bytes().to_vec(), size.to_le_bytes().to_vec(), blocks.iter().flat_map(|b| b.to_le_bytes()).collect()].concat();
        // Directory listings (one block at 16384): root's at 0, sub's after it.
        let entry = |ioff: u16, kind: u16, name: &str| [&ioff.to_le_bytes()[..], &0i16.to_le_bytes(), &kind.to_le_bytes(), &(name.len() as u16 - 1).to_le_bytes(), name.as_bytes()].concat();
        let listing = |items: &[Vec<u8>]| [(items.len() as u32 - 1).to_le_bytes().to_vec(), 0u32.to_le_bytes().to_vec(), 1u32.to_le_bytes().to_vec(), items.concat()].concat();
        let root = listing(&[entry(64, 2, "a.txt"), entry(32, 1, "sub")]);
        let sub = listing(&[entry(96, 2, "big.bin")]);
        let mut inodes = dir(1, 0, root.len() as u16 + 3, 0);
        inodes.extend(dir(2, 0, sub.len() as u16 + 3, root.len() as u16));
        inodes.extend(file(3, 0, 0, 0, 5, &[]));
        inodes.extend(file(4, 4096, 0, 5, 4099, &[(1 << 24) | 4096]));
        meta(&mut d, 12288, &inodes);
        meta(&mut d, 16384, &[root, sub].concat());
        // Fragment table: entry 0 at 20480 (a metadata block), its index at 24576.
        meta(&mut d, 20480, &[8192u64.to_le_bytes().to_vec(), ((1u32 << 24) | 8).to_le_bytes().to_vec(), vec![0; 4]].concat());
        d[24576..24584].copy_from_slice(&20480u64.to_le_bytes());
        let sb = &mut d[..96];
        sb[..4].copy_from_slice(b"hsqs");
        sb[4..8].copy_from_slice(&4u32.to_le_bytes());
        sb[12..16].copy_from_slice(&4096u32.to_le_bytes());
        sb[16..20].copy_from_slice(&1u32.to_le_bytes());
        sb[20..22].copy_from_slice(&1u16.to_le_bytes());
        sb[22..24].copy_from_slice(&12u16.to_le_bytes());
        sb[28..30].copy_from_slice(&4u16.to_le_bytes());
        // Root inode: block 0, offset 0.
        sb[32..40].copy_from_slice(&0u64.to_le_bytes());
        sb[40..48].copy_from_slice(&(64u64 << 10).to_le_bytes());
        sb[64..72].copy_from_slice(&12288u64.to_le_bytes());
        sb[72..80].copy_from_slice(&16384u64.to_le_bytes());
        sb[80..88].copy_from_slice(&24576u64.to_le_bytes());
        d
    }
}
