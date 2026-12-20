//! Virtual disk files as a source: VHD (fixed and dynamic), VHDX, sparse VMDK,
//! VDI and EnCase images (E01, split into .E02, .E03, ...). Their blocks are mapped from the disk's offset to the file's; a block
//! the file never got reads as zeros. Everything above sees a plain disk of the
//! virtual size. An E01 chunk is zlib-compressed or stored; the last one read
//! is kept decoded, since reads come in sectors. Any other file is a raw image (dd), read as it is.
//!
//! A differencing VHD, VHDX, VMDK or VDI reads what it does not hold from its
//! parent (the file its header names, or for VDI the one whose UUID it gives,
//! next to it), up to 8 deep; without the parent
//! those parts read as zeros. A block it holds may still leave sectors to the
//! parent: VHD keeps a sector bitmap before each block, VHDX one bitmap block
//! per chunk of blocks for those marked partly present.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// How the virtual disk's blocks lie in the file.
enum Map {
    /// The file is the disk.
    Flat,
    /// Fixed-size blocks; `at[i]` is block i's data offset in the file, None: not
    /// allocated (the parent's), `ZERO`: written as zeros. `bits`: which sectors
    /// of a held block are its own.
    Blocks { block: u64, at: Vec<Option<u64>>, bits: Bits },
    /// E01: `chunk` bytes of disk per entry, from one of the segment files.
    Chunks { chunk: u64, list: Vec<Chunk>, segs: Vec<File>, last: Option<(usize, Vec<u8>)> },
}

/// Where a differencing disk says which sectors of a block it holds.
enum Bits {
    /// All of them.
    All,
    /// VHD: this many bytes of bitmap (most significant bit first) before each block.
    Before(u64),
    /// VHDX: blocks marked `partial` have their sectors' bits (least significant
    /// first) in the bitmap block of their chunk of `per` blocks.
    Chunks { sector: u64, per: u64, maps: Vec<Option<u64>>, partial: Vec<bool> },
}

struct Chunk {
    seg: usize,
    at: u64,
    len: u64,
    packed: bool,
}

/// A block table entry for a block written as zeros: not the parent's.
const ZERO: u64 = u64::MAX;

pub struct Disk {
    f: File,
    parent: Option<Box<Disk>>,
    /// "VHD", "VHDX", "VMDK", "VDI", "E01", or "" for a raw image.
    pub kind: &'static str,
    size: u64,
    map: Map,
}

/// What the file is: its kind ("VHD", "VHDX", "VMDK", "VDI", "E01", or "" for a raw image) and its disk size.
pub fn probe(path: &Path) -> io::Result<(&'static str, u64)> {
    let d = open(path)?;
    Ok((d.kind, d.size))
}

pub fn open(path: &Path) -> io::Result<Disk> {
    open_at(path, 0)
}

fn open_at(path: &Path, depth: u32) -> io::Result<Disk> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let found = match vhdx(&mut f)? {
        Some(m) => Some(("VHDX", m)),
        None => match vmdk(&mut f)? {
            Some(m) => Some(("VMDK", m)),
            None => match vhd(&mut f, len)? {
                Some(m) => Some(("VHD", m)),
                None => match vdi(&mut f)? {
                    Some(m) => Some(("VDI", m)),
                    None => ewf(path, &mut f)?.map(|m| ("E01", m)),
                },
            },
        },
    };
    let mut d = match found {
        Some((kind, (size, map))) => Disk { f, parent: None, kind, size, map },
        None => Disk { f, parent: None, kind: "", size: len, map: Map::Flat },
    };
    if depth < 8 {
        if let Some(name) = parent_name(path, &mut d.f, d.kind, len)? {
            let p = path.with_file_name(name);
            // A parent that is missing or unreadable: its parts read as zeros.
            d.parent = open_at(&p, depth + 1).ok().filter(|p| p.size >= d.size).map(Box::new);
        }
    }
    Ok(d)
}

/// The parent's file name a differencing disk keeps: VMDK in its descriptor's
/// `parentFileNameHint`, VHD (type 4) in its dynamic header (UTF-16BE).
fn parent_name(path: &Path, f: &mut File, kind: &str, len: u64) -> io::Result<Option<String>> {
    let base = |s: &str| s.rsplit(['/', '\\']).next().map(str::to_string).filter(|n| !n.is_empty());
    match kind {
        "VMDK" => {
            let h = read(f, 0, 512)?;
            let (at, n) = (le64(&h, 28), le64(&h, 36).min(128));
            if at == 0 || n == 0 {
                return Ok(None);
            }
            let d = read(f, at * 512, n as usize * 512)?;
            let text = String::from_utf8_lossy(&d);
            Ok(text.lines().find_map(|l| l.trim().strip_prefix("parentFileNameHint=")).and_then(|v| base(v.trim().trim_matches('"'))))
        }
        "VHD" => {
            let foot = read(f, len - 512, 512)?;
            if foot.len() < 512 || be32(&foot, 60) != 4 {
                return Ok(None);
            }
            let h = read(f, be64(&foot, 16), 1024)?;
            if h.len() < 1024 {
                return Ok(None);
            }
            let name: Vec<u16> = h[64..576].as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).take_while(|&c| c != 0).collect();
            Ok(base(&String::from_utf16_lossy(&name)))
        }
        // VDI names its parent by UUID only: the .vdi beside it created with it.
        "VDI" => {
            let h = read(f, 0, 0x1C8)?;
            if h.len() < 0x1C8 || le32(&h, 0x4C) != 4 || h[0x1A8..0x1B8].iter().all(|&b| b == 0) {
                return Ok(None);
            }
            let Some(dir) = path.parent() else { return Ok(None) };
            for e in std::fs::read_dir(dir)?.flatten() {
                let p = e.path();
                if p == path || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("vdi")) {
                    continue;
                }
                let Ok(mut g) = File::open(&p) else { continue };
                if read(&mut g, 0x188, 16)? == h[0x1A8..0x1B8] {
                    return Ok(p.file_name().and_then(|n| n.to_str()).map(str::to_string));
                }
            }
            Ok(None)
        }
        "VHDX" => {
            let Some((_, m)) = vhdx_meta(f)? else { return Ok(None) };
            // The parent locator: key/value pairs of UTF-16LE text.
            let Some(loc) = vhdx_item(&m, "A8D35F2D-B30B-454D-ABF7-D3D84834AB0C") else { return Ok(None) };
            let text = |o: usize, n: usize| loc.get(o..o + n).map(|b| String::from_utf16_lossy(&b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()));
            let n = loc.get(18..20).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize);
            let mut found = None;
            for i in 0..n.min(64) {
                let Some(e) = loc.get(20 + i * 12..32 + i * 12) else { break };
                let (ko, vo, kl, vl) = (le32(e, 0) as usize, le32(e, 4) as usize, u16::from_le_bytes([e[8], e[9]]) as usize, u16::from_le_bytes([e[10], e[11]]) as usize);
                match text(ko, kl).as_deref() {
                    Some("relative_path") => found = text(vo, vl).or(found),
                    Some("absolute_win32_path") if found.is_none() => found = text(vo, vl),
                    _ => {}
                }
            }
            Ok(found.as_deref().and_then(base))
        }
        _ => Ok(None),
    }
}

impl Disk {
    fn read_raw(&mut self, at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = (self.size.saturating_sub(at) as usize).min(buf.len());
        match &mut self.map {
            Map::Flat => return raw(&mut self.f, at, &mut buf[..n]),
            Map::Chunks { chunk, list, segs, last } => {
                let mut done = 0;
                while done < n {
                    let pos = at + done as u64;
                    let (i, off) = ((pos / *chunk) as usize, (pos % *chunk) as usize);
                    let k = (*chunk as usize - off).min(n - done);
                    if last.as_ref().is_none_or(|l| l.0 != i) {
                        // A chunk that is missing or does not decode reads as zeros.
                        let mut data = Vec::new();
                        if let Some(c) = list.get(i) {
                            let raw = read(&mut segs[c.seg], c.at, c.len.min(*chunk * 2 + 64) as usize)?;
                            data = if c.packed { crate::inflate::unzlib(&raw, *chunk as usize).unwrap_or_default() } else { raw };
                        }
                        data.resize(*chunk as usize, 0);
                        *last = Some((i, data));
                    }
                    let d = &last.as_ref().unwrap().1;
                    buf[done..done + k].copy_from_slice(&d[off..off + k]);
                    done += k;
                }
            }
            Map::Blocks { block, at: table, bits } => {
                let block = *block;
                let mut done = 0;
                while done < n {
                    let pos = at + done as u64;
                    let (i, off) = ((pos / block) as usize, pos % block);
                    let k = ((block - off) as usize).min(n - done);
                    let out = &mut buf[done..done + k];
                    match table.get(i).copied().flatten() {
                        Some(ZERO) => out.fill(0),
                        Some(base) => {
                            let got = raw(&mut self.f, base + off, out)?;
                            // A block cut short at the file's end reads as zeros past it.
                            out[got..].fill(0);
                            if let Some(p) = self.parent.as_mut() {
                                // Which sectors from the first one read on are the block's own.
                                let (sec, own): (u64, Option<Vec<bool>>) = match bits {
                                    Bits::All => (512, None),
                                    Bits::Before(n) => {
                                        let b = read(&mut self.f, base - *n, *n as usize)?;
                                        let first = (off / 512) as usize;
                                        (512, Some((0..k.div_ceil(512)).map(|j| b.get((first + j) / 8).is_some_and(|x| x & (0x80 >> ((first + j) % 8)) != 0)).collect()))
                                    }
                                    Bits::Chunks { sector, per, maps, partial } if partial.get(i).copied().unwrap_or(false) => {
                                        let c = i as u64 / *per;
                                        let first = (pos - c * *per * block) / *sector;
                                        let n = k.div_ceil(*sector as usize) as u64;
                                        let b = match maps.get(c as usize).copied().flatten() {
                                            Some(m) => read(&mut self.f, m + first / 8, (n as usize).div_ceil(8) + 1)?,
                                            None => Vec::new(),
                                        };
                                        let bit = |s: u64| b.get(((first + s) / 8 - first / 8) as usize).is_some_and(|x| x & (1 << ((first + s) % 8)) != 0);
                                        (*sector, Some((0..n).map(bit).collect()))
                                    }
                                    Bits::Chunks { .. } => (512, None),
                                };
                                if let Some(own) = own {
                                    for (j, part) in out.chunks_mut(sec as usize).enumerate() {
                                        if !own[j] {
                                            p.read_raw(pos + j as u64 * sec, part)?;
                                        }
                                    }
                                }
                            }
                        }
                        None => match self.parent.as_mut() {
                            Some(p) => {
                                let got = p.read_raw(pos, out)?;
                                out[got..].fill(0);
                            }
                            None => out.fill(0),
                        },
                    }
                    done += k;
                }
            }
        }
        Ok(n)
    }
}

/// The disk as a stream, for the readers above it.
pub struct Stream {
    d: Disk,
    pos: u64,
}

impl Stream {
    pub fn new(d: Disk) -> Stream {
        Stream { d, pos: 0 }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.d.read_raw(self.pos, buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Stream {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.pos = match pos {
            SeekFrom::Start(n) => n,
            SeekFrom::Current(n) => self.pos.saturating_add_signed(n),
            SeekFrom::End(n) => self.d.size.saturating_add_signed(n),
        };
        Ok(self.pos)
    }
}

fn raw(f: &mut File, at: u64, buf: &mut [u8]) -> io::Result<usize> {
    f.seek(SeekFrom::Start(at))?;
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn read(f: &mut File, at: u64, n: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; n];
    f.seek(SeekFrom::Start(at))?;
    let mut got = 0;
    while got < n {
        match f.read(&mut b[got..])? {
            0 => break,
            k => got += k,
        }
    }
    b.truncate(got);
    Ok(b)
}

fn be32(b: &[u8], o: usize) -> u64 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) as u64
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}
fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Tables bigger than this are no real disk's: a damaged header.
const MAX_ENTRIES: u64 = 1 << 26;

/// VHD: a 512-byte "conectix" footer at the end (a dynamic disk keeps a copy at
/// the start), a dynamic header ("cxsparse") with the block table.
fn vhd(f: &mut File, len: u64) -> io::Result<Option<(u64, Map)>> {
    if len < 512 {
        return Ok(None);
    }
    let mut foot = read(f, len - 512, 512)?;
    if !foot.starts_with(b"conectix") {
        // Old versions wrote a 511-byte footer.
        foot = read(f, len.saturating_sub(511), 511)?;
        if !foot.starts_with(b"conectix") {
            foot = read(f, 0, 512)?;
            if !foot.starts_with(b"conectix") {
                return Ok(None);
            }
        }
    }
    let size = be64(&foot, 48);
    match be32(&foot, 60) {
        2 => Ok(Some((size.min(len - 512), Map::Flat))),
        3 | 4 => {
            let h = read(f, be64(&foot, 16), 1024)?;
            if h.len() < 1024 || !h.starts_with(b"cxsparse") {
                return Ok(None);
            }
            let (table, entries, block) = (be64(&h, 16), be32(&h, 28), be32(&h, 32));
            if block == 0 || block % 512 != 0 || entries > MAX_ENTRIES {
                return Ok(None);
            }
            // Each block starts with its sector bitmap, padded to a sector.
            let bitmap = (block / 512).div_ceil(8).div_ceil(512) * 512;
            let bat = read(f, table, entries as usize * 4)?;
            let at = (0..entries as usize).map(|i| bat.get(i * 4..i * 4 + 4).map(|_| be32(&bat, i * 4)).filter(|&s| s != 0xFFFF_FFFF).map(|s| s * 512 + bitmap)).collect();
            Ok(Some((size, Map::Blocks { block, at, bits: Bits::Before(bitmap) })))
        }
        _ => Ok(None),
    }
}

/// A GUID as VHDX stores it: the first three fields little-endian.
fn guid(s: &str) -> [u8; 16] {
    let h: Vec<u8> = s.split('-').flat_map(|p| (0..p.len()).step_by(2).map(move |i| u8::from_str_radix(&p[i..i + 2], 16).unwrap())).collect();
    let mut g = [0u8; 16];
    g.copy_from_slice(&h);
    g[0..4].reverse();
    g[4..6].reverse();
    g[6..8].reverse();
    g
}

/// VHDX's block table place (offset, length) and its metadata region.
type VhdxMeta = ((u64, u64), Vec<u8>);

fn vhdx_meta(f: &mut File) -> io::Result<Option<VhdxMeta>> {
    if read(f, 0, 8)? != b"vhdxfile" {
        return Ok(None);
    }
    let (bat_id, meta_id) = (guid("2DC27766-F623-4200-9D64-115E9BFD4A08"), guid("8B7CA206-4790-4B9A-B8FE-575F050F886E"));
    let mut regions = None;
    for at in [192u64 << 10, 256 << 10] {
        let r = read(f, at, 64 << 10)?;
        if r.len() >= 16 && r.starts_with(b"regi") {
            regions = Some(r);
            break;
        }
    }
    let Some(r) = regions else { return Ok(None) };
    let (mut bat, mut meta) = (None, None);
    for i in 0..(le32(&r, 8) as usize).min(2047) {
        let Some(e) = r.get(16 + i * 32..48 + i * 32) else { break };
        let place = (le64(e, 16), le32(e, 24));
        if e[..16] == bat_id {
            bat = Some(place);
        } else if e[..16] == meta_id {
            meta = Some(place);
        }
    }
    let (Some(bat), Some(meta)) = (bat, meta) else { return Ok(None) };
    let m = read(f, meta.0, meta.1 as usize)?;
    Ok(m.starts_with(b"metadata").then_some((bat, m)))
}

/// A VHDX metadata item's bytes, by its GUID.
fn vhdx_item<'a>(m: &'a [u8], id: &str) -> Option<&'a [u8]> {
    let id = guid(id);
    (0..(u16::from_le_bytes([*m.get(10)?, *m.get(11)?]) as usize).min(2047)).find_map(|i| {
        let e = m.get(32 + i * 32..64 + i * 32)?;
        (e[..16] == id).then(|| (le32(e, 16) as usize, le32(e, 20) as usize)).and_then(|(o, n)| m.get(o..o + n))
    })
}

/// VHDX: the region table (at 192 KiB) names the block table and the metadata;
/// the metadata gives the block size, disk size and sector size. Every
/// `chunk` payload entries of the table are followed by one sector bitmap entry.
fn vhdx(f: &mut File) -> io::Result<Option<(u64, Map)>> {
    let Some((bat, m)) = vhdx_meta(f)? else { return Ok(None) };
    // The sector size item is 4 bytes, the disk size 8.
    let item = |id: &str, n: usize| vhdx_item(&m, id).filter(|v| v.len() >= n);
    let (Some(params), Some(size), Some(sector)) = (item("CAA16737-FA36-4D43-B3B6-33F0AA44E76B", 4), item("2FA54224-CD1B-4876-B211-5DBED83BF4B8", 8), item("8141BF1D-A96F-4709-BA47-F233A8FAAB5F", 4)) else { return Ok(None) };
    let (block, size, sector) = (le32(params, 0), le64(size, 0), le32(sector, 0));
    if block < 1 << 20 || !block.is_power_of_two() || !matches!(sector, 512 | 4096) {
        return Ok(None);
    }
    let chunk = ((1u64 << 23) * sector) / block;
    let blocks = size.div_ceil(block);
    if chunk == 0 || blocks > MAX_ENTRIES {
        return Ok(None);
    }
    let t = read(f, bat.0, bat.1 as usize)?;
    let entry = |o: u64| t.get(o as usize * 8..o as usize * 8 + 8).map(|e| le64(e, 0));
    let mut partial = Vec::with_capacity(blocks as usize);
    let at = (0..blocks)
        .map(|i| {
            let v = entry(i + i / chunk)?;
            partial.push(v & 7 == 7);
            // 6: fully present, 7: partly present (the rest is the parent's);
            // 2 and 3: zeros; 0 and 1: the parent's.
            match v & 7 {
                6 | 7 => Some((v >> 20) << 20),
                2 | 3 => Some(ZERO),
                _ => None,
            }
        })
        .collect();
    // Each chunk's bitmap entry follows its `chunk` payload entries.
    let maps = (0..blocks.div_ceil(chunk)).map(|c| entry(c * (chunk + 1) + chunk).filter(|v| v & 7 == 6).map(|v| (v >> 20) << 20)).collect();
    Ok(Some((size, Map::Blocks { block, at, bits: Bits::Chunks { sector, per: chunk, maps, partial } })))
}

/// Sparse VMDK ("KDMV"): a grain directory of grain tables, each entry the
/// sector of one grain. Stream-optimized (compressed grains): the entry is the
/// sector of a grain marker (LBA, size) followed by its zlib data, and the
/// directory offset is in the footer, a copy of the header before the last sector.
fn vmdk(f: &mut File) -> io::Result<Option<(u64, Map)>> {
    let mut h = read(f, 0, 512)?;
    if h.len() < 512 || !h.starts_with(b"KDMV") {
        return Ok(None);
    }
    let packed = le32(&h, 8) & (1 << 16) != 0;
    if packed && le64(&h, 56) == u64::MAX {
        let len = f.metadata()?.len();
        h = read(f, len.saturating_sub(1024), 512)?;
        if h.len() < 512 || !h.starts_with(b"KDMV") {
            return Ok(None);
        }
    }
    let (cap, grain, per_gt, gd) = (le64(&h, 12), le64(&h, 20), le32(&h, 44), le64(&h, 56));
    if grain == 0 || per_gt == 0 || gd == u64::MAX || grain > 1 << 17 {
        return Ok(None);
    }
    let grains = cap.div_ceil(grain);
    let tables = grains.div_ceil(per_gt);
    if grains > MAX_ENTRIES {
        return Ok(None);
    }
    let dir = read(f, gd * 512, tables as usize * 4)?;
    let mut at = Vec::with_capacity(grains as usize);
    for t in 0..tables as usize {
        let gt = dir.get(t * 4..t * 4 + 4).map(|_| le32(&dir, t * 4)).unwrap_or(0);
        let n = per_gt.min(grains - at.len() as u64) as usize;
        if gt == 0 {
            at.extend(std::iter::repeat_n(None, n));
            continue;
        }
        let e = read(f, gt * 512, n * 4)?;
        at.extend((0..n).map(|i| e.get(i * 4..i * 4 + 4).map(|_| le32(&e, i * 4)).filter(|&s| s > 0).map(|s| if s == 1 { ZERO } else { s * 512 })));
    }
    if !packed {
        return Ok(Some((cap * 512, Map::Blocks { block: grain * 512, at, bits: Bits::All })));
    }
    let mut list = Vec::with_capacity(at.len());
    for a in at {
        // A missing grain gets an empty chunk: it reads as zeros.
        let (at, len) = match a {
            Some(m) if m != ZERO => (m + 12, read(f, m + 8, 4)?.get(..4).map_or(0, |b| le32(b, 0))),
            _ => (0, 0),
        };
        list.push(Chunk { seg: 0, at, len, packed: true });
    }
    Ok(Some((cap * 512, Map::Chunks { chunk: grain * 512, list, segs: vec![f.try_clone()?], last: None })))
}

/// VirtualBox VDI (header v1.1): a block map of u32 block numbers after the
/// header; ~0 is never written (a differencing disk's parent's), ~1 a zeroed block. Each block in the data area
/// is `extra` bytes of metadata, then the data.
fn vdi(f: &mut File) -> io::Result<Option<(u64, Map)>> {
    let h = read(f, 0, 0x190)?;
    if h.len() < 0x190 || le32(&h, 0x40) != 0xBEDA_107F || le32(&h, 0x44) >> 16 != 1 {
        return Ok(None);
    }
    let (map, data, size, block, extra, n) = (le32(&h, 0x154), le32(&h, 0x158), le64(&h, 0x170), le32(&h, 0x178), le32(&h, 0x17C), le32(&h, 0x180));
    if block == 0 || block % 512 != 0 || n > MAX_ENTRIES {
        return Ok(None);
    }
    let m = read(f, map, n as usize * 4)?;
    let at = m
        .as_chunks::<4>()
        .0
        .iter()
        .map(|e| match le32(e, 0) {
            0xFFFF_FFFF => None,
            0xFFFF_FFFE => Some(ZERO),
            b => Some(data + b * (block + extra) + extra),
        })
        .collect();
    Ok(Some((size, Map::Blocks { block, at, bits: Bits::All })))
}

/// The name of the segment after `ext`: E01..E99, then EAA..EZZ, FAA.. (the
/// case kept).
fn next_ext(ext: &str) -> Option<String> {
    let b = ext.as_bytes();
    if b.len() != 3 || !b[0].is_ascii_alphabetic() {
        return None;
    }
    let a = if b[0].is_ascii_lowercase() { b'a' } else { b'A' };
    if b[1].is_ascii_digit() && b[2].is_ascii_digit() {
        let n = (b[1] - b'0') * 10 + b[2] - b'0' + 1;
        return Some(if n < 100 { format!("{}{n:02}", b[0] as char) } else { format!("{}{}{}", b[0] as char, a as char, a as char) });
    }
    let mut c = [b[0], b[1], b[2]];
    for i in (0..3).rev() {
        if c[i] - a < 25 {
            c[i] += 1;
            return Some(String::from_utf8(c.to_vec()).unwrap());
        }
        c[i] = a;
    }
    None
}

/// EnCase (EWF v1): each segment file is a chain of sections. "volume" (or
/// "disk") gives the chunk and disk size, each "table" lists its segment's
/// chunks, their offsets relative to a base; the top bit marks a compressed
/// one. A chunk ends where the next one starts, the last at the end of the
/// "sectors" section holding them. "done" ends the last segment.
fn ewf(path: &Path, f: &mut File) -> io::Result<Option<(u64, Map)>> {
    const MAGIC: &[u8] = b"EVF\x09\x0D\x0A\xFF\x00";
    if read(f, 0, 8)? != MAGIC {
        return Ok(None);
    }
    let (mut segs, mut list, mut geo) = (vec![f.try_clone()?], Vec::new(), None);
    let mut name = path.to_path_buf();
    loop {
        let seg = segs.len() - 1;
        let (mut at, mut sectors_end, mut done) = (13u64, 0u64, false);
        let len = segs[seg].metadata()?.len();
        while at + 76 <= len {
            let d = read(&mut segs[seg], at, 76)?;
            let kind = d[..16].split(|&c| c == 0).next().unwrap_or_default();
            let (next, size) = (le64(&d, 16), le64(&d, 24));
            match kind {
                b"volume" | b"disk" => {
                    let v = read(&mut segs[seg], at + 76, 24)?;
                    if v.len() == 24 {
                        geo = Some((le32(&v, 8) * le32(&v, 12), le64(&v, 16) * le32(&v, 12)));
                    }
                }
                b"sectors" => sectors_end = at + size,
                b"table" => {
                    let h = read(&mut segs[seg], at + 76, 24)?;
                    if h.len() == 24 {
                        let (n, base) = (le32(&h, 0).min(MAX_ENTRIES), le64(&h, 8));
                        let e = read(&mut segs[seg], at + 100, n as usize * 4)?;
                        let offs: Vec<(u64, bool)> = e.as_chunks::<4>().0.iter().map(|c| (base + (le32(c, 0) & 0x7FFF_FFFF), c[3] & 0x80 != 0)).collect();
                        let end = if sectors_end > 0 { sectors_end } else { at };
                        for (i, &(o, packed)) in offs.iter().enumerate() {
                            let to = offs.get(i + 1).map_or(end, |x| x.0);
                            list.push(Chunk { seg, at: o, len: to.saturating_sub(o), packed });
                        }
                    }
                }
                b"done" => done = true,
                _ => {}
            }
            if done || kind == b"next" || next <= at {
                break;
            }
            at = next;
        }
        if done || list.len() as u64 > MAX_ENTRIES {
            break;
        }
        let Some(ext) = name.extension().and_then(|e| e.to_str()).and_then(next_ext) else { break };
        name.set_extension(ext);
        match File::open(&name) {
            Ok(n) => segs.push(n),
            Err(_) => break,
        }
    }
    let Some((chunk, size)) = geo.filter(|g| g.0 > 0 && g.0 <= 1 << 26) else { return Ok(None) };
    Ok(Some((size, Map::Chunks { chunk, list, segs, last: None })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str, b: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("sc_rec_vdisk_{}_{name}", std::process::id()));
        std::fs::write(&p, b).unwrap();
        p
    }

    fn all(path: &Path) -> Vec<u8> {
        let mut d = open(path).unwrap();
        let mut b = vec![0u8; d.size as usize];
        assert_eq!(d.read_raw(0, &mut b).unwrap(), b.len());
        b
    }

    /// The virtual disk each format holds: 4 MiB, "BOOT" at 0, "DATA" at 2 MiB +
    /// 512, the rest never written (zeros, and not in the file).
    fn want() -> Vec<u8> {
        let mut d = vec![0u8; 4 << 20];
        d[..4].copy_from_slice(b"BOOT");
        d[(2 << 20) + 512..(2 << 20) + 516].copy_from_slice(b"DATA");
        d
    }

    /// Differencing disks over a fixed VHD parent named in their headers: what
    /// they do not hold comes from the parent, a grain written as zeros does not.
    #[test]
    fn differencing_disks_read_their_parent() {
        let mut w = want();
        w[64 << 10..(64 << 10) + 4].copy_from_slice(b"KEEP");
        let parent = tmp("base.vhd", &[w.clone(), vhd_footer(4 << 20, 2, u64::MAX)].concat());
        let name = parent.file_name().unwrap().to_str().unwrap().to_string();

        // VMDK: grain 1 written as zeros, grain 32 its own; the descriptor (sector 4) names the parent.
        let mut f = vec![0u8; 512];
        f[..4].copy_from_slice(b"KDMV");
        f[12..20].copy_from_slice(&((4u64 << 20) / 512).to_le_bytes());
        f[20..28].copy_from_slice(&128u64.to_le_bytes());
        f[28..36].copy_from_slice(&4u64.to_le_bytes());
        f[36..44].copy_from_slice(&1u64.to_le_bytes());
        f[44..48].copy_from_slice(&32u32.to_le_bytes());
        f[56..64].copy_from_slice(&1u64.to_le_bytes());
        let mut dir = vec![0u8; 512];
        dir[..4].copy_from_slice(&2u32.to_le_bytes());
        dir[4..8].copy_from_slice(&3u32.to_le_bytes());
        f.extend_from_slice(&dir);
        let mut gt0 = vec![0u8; 512];
        gt0[4..8].copy_from_slice(&1u32.to_le_bytes());
        let mut gt1 = vec![0u8; 512];
        gt1[..4].copy_from_slice(&5u32.to_le_bytes());
        f.extend_from_slice(&gt0);
        f.extend_from_slice(&gt1);
        let mut desc = format!("# Disk DescriptorFile\nparentFileNameHint=\"D:\\vms\\{name}\"\n").into_bytes();
        desc.resize(512, 0);
        f.extend_from_slice(&desc);
        let mut grain = w[2 << 20..(2 << 20) + (64 << 10)].to_vec();
        grain[512..516].copy_from_slice(b"NEWS");
        f.extend_from_slice(&grain);
        let p = tmp("child.vmdk", &f);
        let mut want_v = w.clone();
        want_v[64 << 10..(64 << 10) + 4].fill(0);
        want_v[(2 << 20) + 512..(2 << 20) + 516].copy_from_slice(b"NEWS");
        assert_eq!(all(&p), want_v);
        let _ = std::fs::remove_file(&p);

        // VHD: block 1 its own, but its bitmap marks sector 1 only: sector 0 is the parent's.
        let mut f = vhd_footer(4 << 20, 4, 512);
        let mut h = vec![0u8; 1024];
        h[..8].copy_from_slice(b"cxsparse");
        h[16..24].copy_from_slice(&1536u64.to_be_bytes());
        h[28..32].copy_from_slice(&2u32.to_be_bytes());
        h[32..36].copy_from_slice(&(2u32 << 20).to_be_bytes());
        for (i, c) in name.encode_utf16().enumerate() {
            h[64 + i * 2..66 + i * 2].copy_from_slice(&c.to_be_bytes());
        }
        f.extend_from_slice(&h);
        let mut bat = vec![0xFFu8; 512];
        bat[4..8].copy_from_slice(&(4096u32 / 512).to_be_bytes());
        f.extend_from_slice(&bat);
        f.resize(4096, 0);
        let mut bits = vec![0u8; 512];
        bits[0] = 0x40;
        f.extend_from_slice(&bits);
        let mut block = vec![0u8; 2 << 20];
        block[..4].copy_from_slice(b"JUNK");
        block[512..516].copy_from_slice(b"DIFF");
        f.extend_from_slice(&block);
        f.extend_from_slice(&vhd_footer(4 << 20, 4, 512));
        let p = tmp("child.vhd", &f);
        let mut want_h = w.clone();
        want_h[(2 << 20) + 512..(2 << 20) + 516].copy_from_slice(b"DIFF");
        assert_eq!(all(&p), want_h);
        let _ = std::fs::remove_file(&p);

        // VHDX, 1 MiB blocks: block 0 partly present (only sector 128 its own, by
        // the chunk's bitmap block), block 1 zeros, block 2 its own, block 3 the parent's.
        let mut f = vec![0u8; 1 << 20];
        f[..8].copy_from_slice(b"vhdxfile");
        let rt = 192 << 10;
        f[rt..rt + 4].copy_from_slice(b"regi");
        f[rt + 8..rt + 12].copy_from_slice(&2u32.to_le_bytes());
        for (i, id, at, len) in [(0, "2DC27766-F623-4200-9D64-115E9BFD4A08", 320u64 << 10, 64u32 << 10), (1, "8B7CA206-4790-4B9A-B8FE-575F050F886E", 384 << 10, 4096)] {
            let o = rt + 16 + i * 32;
            f[o..o + 16].copy_from_slice(&guid(id));
            f[o + 16..o + 24].copy_from_slice(&at.to_le_bytes());
            f[o + 24..o + 28].copy_from_slice(&len.to_le_bytes());
        }
        let m = 384 << 10;
        f[m..m + 8].copy_from_slice(b"metadata");
        f[m + 10] = 4;
        let mut loc = vec![0u8; 32];
        let key: Vec<u8> = "relative_path".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let val: Vec<u8> = format!(".\\{name}").encode_utf16().flat_map(u16::to_le_bytes).collect();
        loc[18..20].copy_from_slice(&1u16.to_le_bytes());
        loc[20..24].copy_from_slice(&32u32.to_le_bytes());
        loc[24..28].copy_from_slice(&(32 + key.len() as u32).to_le_bytes());
        loc[28..30].copy_from_slice(&(key.len() as u16).to_le_bytes());
        loc[30..32].copy_from_slice(&(val.len() as u16).to_le_bytes());
        loc.extend_from_slice(&key);
        loc.extend_from_slice(&val);
        let items: [(&str, u32, Vec<u8>); 4] = [
            ("CAA16737-FA36-4D43-B3B6-33F0AA44E76B", 1024, (1u32 << 20).to_le_bytes().to_vec()),
            ("2FA54224-CD1B-4876-B211-5DBED83BF4B8", 1040, (4u64 << 20).to_le_bytes().to_vec()),
            ("8141BF1D-A96F-4709-BA47-F233A8FAAB5F", 1056, 512u32.to_le_bytes().to_vec()),
            ("A8D35F2D-B30B-454D-ABF7-D3D84834AB0C", 1088, loc),
        ];
        for (i, (id, off, v)) in items.iter().enumerate() {
            let o = m + 32 + i * 32;
            f[o..o + 16].copy_from_slice(&guid(id));
            f[o + 16..o + 20].copy_from_slice(&off.to_le_bytes());
            f[o + 20..o + 24].copy_from_slice(&(v.len() as u32).to_le_bytes());
            f[m + *off as usize..m + *off as usize + v.len()].copy_from_slice(v);
        }
        let bat = 320 << 10;
        let mut entry = |i: usize, v: u64| f[bat + i * 8..bat + i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        entry(0, (1u64 << 20) | 7);
        entry(1, 2);
        entry(2, (2u64 << 20) | 6);
        // A chunk is 2^23 × 512 / 1 MiB = 4096 blocks; its bitmap entry follows them.
        entry(4096, (3u64 << 20) | 6);
        let mut b0 = vec![0u8; 1 << 20];
        b0[..4].copy_from_slice(b"JUNK");
        b0[64 << 10..(64 << 10) + 4].copy_from_slice(b"MINE");
        f.extend_from_slice(&b0);
        let mut b2 = w[2 << 20..3 << 20].to_vec();
        b2[512..516].copy_from_slice(b"DIFF");
        f.extend_from_slice(&b2);
        let mut bits = vec![0u8; 1 << 20];
        bits[16] = 1;
        f.extend_from_slice(&bits);
        let p = tmp("child.vhdx", &f);
        let mut want_x = w.clone();
        want_x[64 << 10..(64 << 10) + 4].copy_from_slice(b"MINE");
        want_x[(2 << 20) + 512..(2 << 20) + 516].copy_from_slice(b"DIFF");
        assert_eq!(all(&p), want_x);
        let _ = std::fs::remove_file(&p);

        // VDI: the parent is the .vdi beside it created with the UUID the child links to.
        let vdi = |kind: u32, link: [u8; 16], map: [u32; 4], data: &[u8]| {
            let mut f = vec![0u8; 0x400];
            f[0x40..0x44].copy_from_slice(&0xBEDA_107Fu32.to_le_bytes());
            f[0x44..0x48].copy_from_slice(&0x0001_0001u32.to_le_bytes());
            f[0x4C..0x50].copy_from_slice(&kind.to_le_bytes());
            f[0x154..0x158].copy_from_slice(&0x200u32.to_le_bytes());
            f[0x158..0x15C].copy_from_slice(&0x400u32.to_le_bytes());
            f[0x170..0x178].copy_from_slice(&(4u64 << 20).to_le_bytes());
            f[0x178..0x17C].copy_from_slice(&(1u32 << 20).to_le_bytes());
            f[0x180..0x184].copy_from_slice(&4u32.to_le_bytes());
            f[0x188..0x198].copy_from_slice(&[kind as u8; 16]);
            f[0x1A8..0x1B8].copy_from_slice(&link);
            for (i, b) in map.iter().enumerate() {
                f[0x200 + i * 4..0x204 + i * 4].copy_from_slice(&b.to_le_bytes());
            }
            f.extend_from_slice(data);
            f
        };
        let base = tmp("base.vdi", &vdi(1, [0; 16], [0, 1, 2, 3], &w));
        let mut own = w[2 << 20..3 << 20].to_vec();
        own[512..516].copy_from_slice(b"DIFF");
        let p = tmp("child.vdi", &vdi(4, [1; 16], [0xFFFF_FFFE, 0xFFFF_FFFF, 0, 0xFFFF_FFFF], &own));
        let mut want_d = w.clone();
        want_d[..1 << 20].fill(0);
        want_d[(2 << 20) + 512..(2 << 20) + 516].copy_from_slice(b"DIFF");
        assert_eq!(all(&p), want_d);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&base);
        let _ = std::fs::remove_file(&parent);
    }

    fn vhd_footer(size: u64, kind: u32, data: u64) -> Vec<u8> {
        let mut f = vec![0u8; 512];
        f[..8].copy_from_slice(b"conectix");
        f[16..24].copy_from_slice(&data.to_be_bytes());
        f[48..56].copy_from_slice(&size.to_be_bytes());
        f[60..64].copy_from_slice(&kind.to_be_bytes());
        f
    }

    #[test]
    fn virtual_disks_read_as_the_disk_they_hold() {
        let w = want();
        // Fixed VHD: the disk, then the footer.
        let p = tmp("fixed.vhd", &[w.clone(), vhd_footer(4 << 20, 2, u64::MAX)].concat());
        assert_eq!(all(&p), w);
        let _ = std::fs::remove_file(&p);

        // Dynamic VHD, 2 MiB blocks: block 0 and 1 present, each after its bitmap sector.
        let mut f = vhd_footer(4 << 20, 3, 512);
        let mut h = vec![0u8; 1024];
        h[..8].copy_from_slice(b"cxsparse");
        h[16..24].copy_from_slice(&1536u64.to_be_bytes());
        h[28..32].copy_from_slice(&2u32.to_be_bytes());
        h[32..36].copy_from_slice(&(2u32 << 20).to_be_bytes());
        f.extend_from_slice(&h);
        let (b0, b1) = (4096u64, 4096 + 512 + (2 << 20));
        let mut bat = vec![0u8; 512];
        bat[..4].copy_from_slice(&((b1 / 512) as u32).to_be_bytes());
        bat[4..8].copy_from_slice(&((b0 / 512) as u32).to_be_bytes());
        f.extend_from_slice(&bat);
        f.resize(b0 as usize + 512, 0);
        f.extend_from_slice(&w[2 << 20..]);
        f.extend_from_slice(&[0; 512]);
        f.extend_from_slice(&w[..2 << 20]);
        f.extend_from_slice(&vhd_footer(4 << 20, 3, 512));
        let p = tmp("dyn.vhd", &f);
        assert_eq!(all(&p), w);
        let _ = std::fs::remove_file(&p);

        // VHDX, 1 MiB blocks: only blocks 0 and 2 present, stored in reverse order.
        let mut f = vec![0u8; 1 << 20];
        f[..8].copy_from_slice(b"vhdxfile");
        let rt = 192 << 10;
        f[rt..rt + 4].copy_from_slice(b"regi");
        f[rt + 8..rt + 12].copy_from_slice(&2u32.to_le_bytes());
        let region = |f: &mut Vec<u8>, i: usize, id: &str, at: u64, len: u32| {
            let o = rt + 16 + i * 32;
            f[o..o + 16].copy_from_slice(&guid(id));
            f[o + 16..o + 24].copy_from_slice(&at.to_le_bytes());
            f[o + 24..o + 28].copy_from_slice(&len.to_le_bytes());
        };
        region(&mut f, 0, "2DC27766-F623-4200-9D64-115E9BFD4A08", 320 << 10, 4096);
        region(&mut f, 1, "8B7CA206-4790-4B9A-B8FE-575F050F886E", 384 << 10, 4096);
        let m = 384 << 10;
        f[m..m + 8].copy_from_slice(b"metadata");
        f[m + 10] = 3;
        let mut item = |i: usize, id: &str, off: u32, v: &[u8]| {
            let o = m + 32 + i * 32;
            f[o..o + 16].copy_from_slice(&guid(id));
            f[o + 16..o + 20].copy_from_slice(&off.to_le_bytes());
            f[o + 20..o + 24].copy_from_slice(&(v.len() as u32).to_le_bytes());
            f[m + off as usize..m + off as usize + v.len()].copy_from_slice(v);
        };
        item(0, "CAA16737-FA36-4D43-B3B6-33F0AA44E76B", 1024, &(1u32 << 20).to_le_bytes());
        item(1, "2FA54224-CD1B-4876-B211-5DBED83BF4B8", 1040, &(4u64 << 20).to_le_bytes());
        item(2, "8141BF1D-A96F-4709-BA47-F233A8FAAB5F", 1056, &512u32.to_le_bytes());
        let bat = 320 << 10;
        f[bat..bat + 8].copy_from_slice(&((2u64 << 20) | 6).to_le_bytes());
        f[bat + 16..bat + 24].copy_from_slice(&((1u64 << 20) | 6).to_le_bytes());
        f.extend_from_slice(&w[2 << 20..3 << 20]);
        f.extend_from_slice(&w[..1 << 20]);
        let p = tmp("disk.vhdx", &f);
        assert_eq!(all(&p), w);
        let _ = std::fs::remove_file(&p);

        // Sparse VMDK, 64 KiB grains, 32 per table: grain 0 and grain 32.
        let mut f = vec![0u8; 512];
        f[..4].copy_from_slice(b"KDMV");
        f[12..20].copy_from_slice(&((4u64 << 20) / 512).to_le_bytes());
        f[20..28].copy_from_slice(&128u64.to_le_bytes());
        f[44..48].copy_from_slice(&32u32.to_le_bytes());
        f[56..64].copy_from_slice(&1u64.to_le_bytes());
        // Directory at sector 1: tables at sectors 2 and 3.
        let mut dir = vec![0u8; 512];
        dir[..4].copy_from_slice(&2u32.to_le_bytes());
        dir[4..8].copy_from_slice(&3u32.to_le_bytes());
        f.extend_from_slice(&dir);
        let mut gt0 = vec![0u8; 512];
        gt0[..4].copy_from_slice(&4u32.to_le_bytes());
        let mut gt1 = vec![0u8; 512];
        gt1[..4].copy_from_slice(&(4u32 + 128).to_le_bytes());
        f.extend_from_slice(&gt0);
        f.extend_from_slice(&gt1);
        f.extend_from_slice(&w[..64 << 10]);
        f.extend_from_slice(&w[2 << 20..(2 << 20) + (64 << 10)]);
        let p = tmp("disk.vmdk", &f);
        assert_eq!(all(&p), w);
        let _ = std::fs::remove_file(&p);

        // Stream-optimized VMDK, 64 KiB grains: directory in the footer, grain 0
        // and grain 32 as markers with zlib data (stored deflate blocks).
        let mut f = vec![0u8; 512];
        f[..4].copy_from_slice(b"KDMV");
        f[8..12].copy_from_slice(&(3u32 << 16).to_le_bytes());
        f[12..20].copy_from_slice(&((4u64 << 20) / 512).to_le_bytes());
        f[20..28].copy_from_slice(&128u64.to_le_bytes());
        f[44..48].copy_from_slice(&32u32.to_le_bytes());
        f[56..64].copy_from_slice(&u64::MAX.to_le_bytes());
        // Sector 1 in a grain table means a zeroed grain: real files start later.
        f.resize(4096, 0);
        let mut sectors = Vec::new();
        for (lba, d) in [(0u64, &w[..64 << 10]), (4096, &w[2 << 20..(2 << 20) + (64 << 10)])] {
            sectors.push(f.len() as u32 / 512);
            let mut z = vec![0x78, 0x01];
            for (i, part) in d.chunks(32 << 10).enumerate() {
                z.push((i == 1) as u8);
                z.extend_from_slice(&(part.len() as u16).to_le_bytes());
                z.extend_from_slice(&(!(part.len() as u16)).to_le_bytes());
                z.extend_from_slice(part);
            }
            f.extend_from_slice(&lba.to_le_bytes());
            f.extend_from_slice(&(z.len() as u32).to_le_bytes());
            f.extend_from_slice(&z);
            f.resize(f.len().next_multiple_of(512), 0);
        }
        let (gt0, gt1, dir) = (f.len() / 512, f.len() / 512 + 1, f.len() / 512 + 2);
        let mut t = vec![0u8; 1536];
        t[..4].copy_from_slice(&sectors[0].to_le_bytes());
        t[512..516].copy_from_slice(&sectors[1].to_le_bytes());
        t[1024..1028].copy_from_slice(&(gt0 as u32).to_le_bytes());
        t[1028..1032].copy_from_slice(&(gt1 as u32).to_le_bytes());
        f.extend_from_slice(&t);
        let mut foot = f[..512].to_vec();
        foot[56..64].copy_from_slice(&(dir as u64).to_le_bytes());
        f.extend_from_slice(&foot);
        f.extend_from_slice(&[0; 512]);
        let p = tmp("stream.vmdk", &f);
        assert_eq!(probe(&p).unwrap(), ("VMDK", 4 << 20));
        assert_eq!(all(&p), w);
        let _ = std::fs::remove_file(&p);

        // VDI, 1 MiB blocks: block 2 stored first, block 0 second, 1 and 3 never written.
        let mut f = vec![0u8; 0x400];
        f[0x40..0x44].copy_from_slice(&0xBEDA_107Fu32.to_le_bytes());
        f[0x44..0x48].copy_from_slice(&0x0001_0001u32.to_le_bytes());
        f[0x154..0x158].copy_from_slice(&0x200u32.to_le_bytes());
        f[0x158..0x15C].copy_from_slice(&0x400u32.to_le_bytes());
        f[0x170..0x178].copy_from_slice(&(4u64 << 20).to_le_bytes());
        f[0x178..0x17C].copy_from_slice(&(1u32 << 20).to_le_bytes());
        f[0x180..0x184].copy_from_slice(&4u32.to_le_bytes());
        for (i, b) in [1u32, !0, 0, !1].into_iter().enumerate() {
            f[0x200 + i * 4..0x204 + i * 4].copy_from_slice(&b.to_le_bytes());
        }
        f.extend_from_slice(&w[2 << 20..3 << 20]);
        f.extend_from_slice(&w[..1 << 20]);
        let p = tmp("disk.vdi", &f);
        assert_eq!(probe(&p).unwrap(), ("VDI", 4 << 20));
        assert_eq!(all(&p), w);
        let _ = std::fs::remove_file(&p);

        // E01 in two segments, 32 KiB chunks: 64 in each, the odd ones zlib-packed
        // (a stored deflate block), the even ones stored with their Adler-32.
        let (chunk, mut paths) = (32usize << 10, Vec::new());
        for seg in 0..2usize {
            let mut f = b"EVF\x09\x0D\x0A\xFF\x00\x01".to_vec();
            f.extend_from_slice(&(seg as u16 + 1).to_le_bytes());
            f.extend_from_slice(&[0, 0]);
            let section = |f: &mut Vec<u8>, kind: &str, data: &[u8]| {
                let at = f.len() as u64;
                let mut d = [0u8; 76];
                d[..kind.len()].copy_from_slice(kind.as_bytes());
                let size = 76 + data.len() as u64;
                d[16..24].copy_from_slice(&if kind == "done" { at } else { at + size }.to_le_bytes());
                d[24..32].copy_from_slice(&size.to_le_bytes());
                f.extend_from_slice(&d);
                f.extend_from_slice(data);
            };
            if seg == 0 {
                let mut v = vec![0u8; 1052];
                v[4..8].copy_from_slice(&128u32.to_le_bytes());
                v[8..12].copy_from_slice(&64u32.to_le_bytes());
                v[12..16].copy_from_slice(&512u32.to_le_bytes());
                v[16..24].copy_from_slice(&(8192u64).to_le_bytes());
                section(&mut f, "volume", &v);
            }
            let (mut data, mut offs) = (Vec::new(), Vec::new());
            let base = f.len() as u64 + 76;
            for i in seg * 64..seg * 64 + 64 {
                let c = &w[i * chunk..(i + 1) * chunk];
                offs.push(data.len() as u32 | if i % 2 == 1 { 0x8000_0000 } else { 0 });
                if i % 2 == 1 {
                    data.extend_from_slice(&[0x78, 0x01, 1]);
                    data.extend_from_slice(&(chunk as u16).to_le_bytes());
                    data.extend_from_slice(&(!(chunk as u16)).to_le_bytes());
                }
                data.extend_from_slice(c);
                data.extend_from_slice(&[0; 4]);
            }
            section(&mut f, "sectors", &data);
            let mut t = vec![0u8; 24];
            t[..4].copy_from_slice(&64u32.to_le_bytes());
            t[8..16].copy_from_slice(&base.to_le_bytes());
            t.extend(offs.iter().flat_map(|o| o.to_le_bytes()));
            section(&mut f, "table", &t);
            section(&mut f, if seg == 0 { "next" } else { "done" }, &[]);
            paths.push(tmp(&format!("disk.E0{}", seg + 1), &f));
        }
        assert_eq!(probe(&paths[0]).unwrap(), ("E01", 4 << 20));
        assert_eq!(all(&paths[0]), w);
        for p in paths {
            let _ = std::fs::remove_file(p);
        }
        assert_eq!(next_ext("E09").as_deref(), Some("E10"));
        assert_eq!(next_ext("e99").as_deref(), Some("eaa"));
        assert_eq!(next_ext("EAZ").as_deref(), Some("EBA"));

        // Anything else is a raw image.
        let p = tmp("raw.img", &w);
        assert_eq!(probe(&p).unwrap(), ("", 4 << 20));
        let _ = std::fs::remove_file(&p);
    }
}
