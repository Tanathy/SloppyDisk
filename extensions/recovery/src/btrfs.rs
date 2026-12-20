//! Btrfs: logical addresses map to the device through the chunks (the
//! superblock's system chunks, then the chunk tree; the first stripe is read,
//! which is the data on single, DUP and RAID1). The root tree names the main
//! subvolume's tree (5) and the other subvolumes' and snapshots' trees (their
//! names and places from ROOT_REF; each is a folder in its parent's folder); their leaves give inodes, names (INODE_REF) and data
//! (EXTENT_DATA, inline or on disk; zlib-, LZO- and zstd-compressed extents
//! are unpacked while the tree is read). Copy-on-write leaves every change in a new
//! node: the metadata chunks still hold older leaves of the tree, and the
//! inodes in them that the live tree lacks are the deleted files.

use crate::disk::ReadAt;
use crate::ntfs::Progress;
use crate::store::{Data, Entry, Run, State, Store, NONE};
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

const HEADER: usize = 101;
const FS_TREE: u64 = 5;
const ROOT_DIR: u64 = 256;
const INODE_ITEM: u8 = 1;
const INODE_REF: u8 = 12;
const EXTENT_DATA: u8 = 108;
const ROOT_ITEM: u8 = 132;
const ROOT_REF: u8 = 156;
/// Subvolume ids: from 256 up to the reserved ids at the top.
const SUBVOLS: std::ops::Range<u64> = 256..u64::MAX - 255;
const CHUNK_ITEM: u8 = 228;
/// Metadata read at most, live tree and old leaves.
const MAX_NODES: usize = 1 << 20;

#[derive(Clone, Debug)]
pub struct Geo {
    pub base: u64,
    node: u64,
    fsid: [u8; 16],
    root: u64,
    chunk_root: u64,
    /// The superblock's system chunks.
    sys: Vec<u8>,
}

/// The superblock is 64 KiB into the volume.
pub fn geo(base: u64, sb: &[u8]) -> Option<Geo> {
    crate::disk::btrfs_header(sb).filter(|h| h.0 == 0x10000)?;
    let node = le32(sb, 0x94);
    let n = (le32(sb, 0xA0) as usize).min(2048);
    (node.is_power_of_two() && (4096..=65536).contains(&node)).then(|| Geo { base, node, fsid: sb[0x20..0x30].try_into().unwrap(), root: le64(sb, 0x50), chunk_root: le64(sb, 0x58), sys: sb.get(0x32B..0x32B + n).unwrap_or_default().to_vec() })
}

/// Logical → device ranges: (logical start, length, device offset, metadata).
struct Chunks(Vec<(u64, u64, u64, bool)>);

impl Chunks {
    fn add(&mut self, logical: u64, item: &[u8]) {
        if item.len() < 48 + 32 || le16(item, 44) == 0 {
            return;
        }
        let (len, kind, dev) = (le64(item, 0), le64(item, 24), le64(item, 48 + 8));
        if !self.0.iter().any(|c| c.0 == logical) {
            self.0.push((logical, len, dev, kind & 6 != 0));
        }
    }

    fn phys(&self, l: u64) -> Option<u64> {
        self.0.iter().find(|c| c.0 <= l && l < c.0 + c.1).map(|c| c.2 + (l - c.0))
    }
}

/// A leaf's items: (objectid, type, offset, data).
type Item = (u64, u8, u64, Vec<u8>);

fn node(src: &mut dyn ReadAt, g: &Geo, ch: &Chunks, logical: u64) -> io::Result<Option<Vec<u8>>> {
    let Some(p) = ch.phys(logical) else { return Ok(None) };
    let mut b = vec![0u8; g.node as usize];
    src.read_at(g.base + p, &mut b)?;
    Ok((b[0x20..0x30] == g.fsid && le64(&b, 48) == logical).then_some(b))
}

fn items(b: &[u8]) -> Vec<Item> {
    let n = (le32(b, 96) as usize).min((b.len() - HEADER) / 25);
    (0..n)
        .filter_map(|i| {
            let k = HEADER + i * 25;
            let (off, size) = (le32(b, k + 17) as usize, le32(b, k + 21) as usize);
            Some((le64(b, k), b[k + 8], le64(b, k + 9), b.get(HEADER + off..HEADER + off + size)?.to_vec()))
        })
        .collect()
}

/// Every leaf item of the tree at `root`; `seen` collects the nodes read.
fn walk(src: &mut dyn ReadAt, g: &Geo, ch: &Chunks, root: u64, seen: &mut HashSet<u64>, out: &mut Vec<Item>) -> io::Result<()> {
    let mut todo = vec![root];
    while let Some(l) = todo.pop() {
        if seen.len() > MAX_NODES || !seen.insert(l) {
            continue;
        }
        let Some(b) = node(src, g, ch, l)? else { continue };
        if b[100] == 0 {
            out.extend(items(&b));
        } else {
            let n = (le32(&b, 96) as usize).min((b.len() - HEADER) / 33);
            todo.extend((0..n).map(|i| le64(&b, HEADER + i * 33 + 17)));
        }
    }
    Ok(())
}

#[derive(Default)]
struct File {
    dir: bool,
    size: u64,
    mtime: u64,
    /// (parent, name) from its INODE_REF.
    name: Option<(u64, String)>,
    /// (file offset, device offset or None for a hole, length), or inline bytes.
    runs: Vec<(u64, Option<u64>, u64)>,
    inline: Option<Vec<u8>>,
    /// Unpacked compressed extents: (file offset, bytes).
    packed: Vec<(u64, Vec<u8>)>,
}

/// A compressed extent's on-disk size read at most (Btrfs writes at most 128 KiB).
const MAX_PACKED: u64 = 1 << 20;
/// A file holding compressed extents is kept in memory up to this size.
const MAX_PACKED_FILE: u64 = 64 << 20;

/// A compressed extent's bytes (1: zlib, 2: LZO, 3: zstd) from `extra`, `n` of them.
fn unpack(kind: u8, z: &[u8], ram: u64, extra: u64, n: u64) -> Option<Vec<u8>> {
    let limit = ram.min(MAX_PACKED_FILE) as usize;
    let all = match kind {
        1 => crate::inflate::unzlib(z, limit)?,
        2 => crate::lzo::btrfs(z, limit)?,
        3 => crate::zstd::decompress(z, limit)?,
        _ => return None,
    };
    all.get(extra as usize..(extra + n).min(all.len() as u64) as usize).map(<[u8]>::to_vec)
}

fn gather(src: &mut dyn ReadAt, g: &Geo, files: &mut HashMap<u64, File>, ch: &Chunks, its: Vec<Item>) -> io::Result<()> {
    for (id, kind, off, d) in its {
        if id < ROOT_DIR {
            continue;
        }
        let f = files.entry(id).or_default();
        match kind {
            INODE_ITEM if d.len() >= 160 => {
                f.size = le64(&d, 16);
                f.dir = le32(&d, 52) & 0xF000 == 0x4000;
                f.mtime = le64(&d, 136);
            }
            INODE_REF if d.len() >= 10 && f.name.is_none() => {
                let n = le16(&d, 8) as usize;
                if let Some(name) = d.get(10..10 + n) {
                    f.name = Some((off, String::from_utf8_lossy(name).into_owned()));
                }
            }
            EXTENT_DATA if d.len() >= 21 && matches!(d[16], 1..=3) && !f.packed.iter().any(|p| p.0 == off) => {
                let ram = le64(&d, 8);
                let b = match d[20] {
                    0 => unpack(d[16], &d[21..], ram, 0, ram),
                    1 if d.len() >= 53 => {
                        let (at, disk, extra, n) = (le64(&d, 21), le64(&d, 29), le64(&d, 37), le64(&d, 45));
                        match ch.phys(at).filter(|_| at != 0 && disk <= MAX_PACKED) {
                            Some(p) => {
                                let mut z = vec![0u8; disk as usize];
                                src.read_at(g.base + p, &mut z)?;
                                unpack(d[16], &z, ram, extra, n)
                            }
                            None => None,
                        }
                    }
                    _ => None,
                };
                if let Some(b) = b {
                    f.packed.push((off, b));
                }
            }
            EXTENT_DATA if d.len() >= 21 && d[16] == 0 => match d[20] {
                0 => f.inline = Some(d[21..].to_vec()),
                1 | 2 if d.len() >= 53 => {
                    let (at, extra, n) = (le64(&d, 21), le64(&d, 37), le64(&d, 45));
                    let dev = (at != 0 && d[20] == 1).then(|| ch.phys(at + extra)).flatten();
                    if !f.runs.iter().any(|r| r.0 == off) {
                        f.runs.push((off, dev, n));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok(())
}

pub fn scan(src: &mut dyn ReadAt, g: &Geo, node_i: u32, lost_name: &str, p: &mut dyn Progress) -> io::Result<()> {
    // The system chunks, then the chunk tree they map.
    let mut ch = Chunks(Vec::new());
    let mut at = 0;
    while at + 17 + 48 <= g.sys.len() {
        let n = 48 + 32 * le16(&g.sys, at + 17 + 44) as usize;
        if g.sys[at + 8] == CHUNK_ITEM {
            ch.add(le64(&g.sys, at + 9), &g.sys[at + 17..(at + 17 + n).min(g.sys.len())]);
        }
        at += 17 + n;
    }
    let mut seen = HashSet::new();
    let mut its = Vec::new();
    walk(src, g, &ch, g.chunk_root, &mut seen, &mut its)?;
    for (_, kind, off, d) in its.drain(..) {
        if kind == CHUNK_ITEM {
            ch.add(off, &d);
        }
    }
    walk(src, g, &ch, g.root, &mut seen, &mut its)?;
    // The trees: (id, root node), the main one first.
    let mut trees: Vec<(u64, u64)> = Vec::new();
    for i in its.iter().filter(|i| i.1 == ROOT_ITEM && i.3.len() >= 184 && (i.0 == FS_TREE || SUBVOLS.contains(&i.0))) {
        if !trees.iter().any(|t| t.0 == i.0) {
            trees.push((i.0, le64(&i.3, 176)));
        }
    }
    trees.sort_unstable();
    if trees.first().is_none_or(|t| t.0 != FS_TREE) {
        return Ok(());
    }
    // Each subvolume's (parent tree, folder inode in it, name).
    let refs: HashMap<u64, (u64, u64, String)> = its.iter().filter(|i| i.1 == ROOT_REF && i.3.len() >= 18).filter_map(|i| Some((i.2, (i.0, le64(&i.3, 0), String::from_utf8_lossy(i.3.get(18..18 + le16(&i.3, 16) as usize)?).into_owned())))).collect();
    let mut tree = HashSet::new();
    let mut files: HashMap<u64, HashMap<u64, File>> = HashMap::new();
    for &(id, root) in &trees {
        let mut live = Vec::new();
        walk(src, g, &ch, root, &mut tree, &mut live)?;
        gather(src, g, files.entry(id).or_default(), &ch, live)?;
    }
    // Older leaves of the same tree in the metadata chunks.
    let mut old: HashMap<u64, HashMap<u64, File>> = HashMap::new();
    let meta: Vec<(u64, u64)> = ch.0.iter().filter(|c| c.3).map(|c| (c.0, c.1)).collect();
    let total: u64 = meta.iter().map(|m| m.1).sum();
    let mut done = 0;
    for (start, len) in meta {
        let mut l = start;
        while l + g.node <= start + len {
            if !tree.contains(&l) {
                if let Some(b) = node(src, g, &ch, l)? {
                    let owner = le64(&b, 88);
                    if b[100] == 0 && files.contains_key(&owner) {
                        gather(src, g, old.entry(owner).or_default(), &ch, items(&b))?;
                    }
                }
            }
            l += g.node;
            done += g.node;
            if done % (64 << 20) == 0 && p.step(done, total) {
                return Ok(());
            }
        }
    }
    let mut s = p.store();
    let mut folders: HashMap<u64, HashMap<u64, u32>> = HashMap::new();
    let mut tops = Vec::new();
    for (id, _) in trees {
        let live = files.remove(&id).unwrap_or_default();
        let mut gone = old.remove(&id).unwrap_or_default();
        gone.retain(|k, f| !live.contains_key(k) && (f.name.is_some() || !f.runs.is_empty() || !f.packed.is_empty()));
        // A subvolume's folder is hung in once every tree is built.
        let node = if id == FS_TREE {
            node_i
        } else {
            let name = refs.get(&id).map_or_else(|| format!("#{id}"), |r| r.2.clone());
            s.add(Entry { name, parent: NONE, dir: true, deleted: false, size: 0, modified: None, state: State::Live, data: Data::None })
        };
        tops.push((id, node));
        folders.insert(id, build(src, &mut s, g, node, live, gone, lost_name)?);
    }
    // Into the folder each subvolume is placed in, else the volume's root.
    for (id, node) in tops.into_iter().filter(|t| t.0 != FS_TREE) {
        // Broken refs could put a subvolume inside itself: then the root.
        let inside = |s: &Store, mut x: u32| {
            for _ in 0..4096 {
                if x == node {
                    return true;
                }
                if x == NONE {
                    return false;
                }
                x = s.e[x as usize].parent;
            }
            true
        };
        let to = refs.get(&id).and_then(|r| folders.get(&r.0)?.get(&r.1)).copied().filter(|&to| !inside(&s, to)).unwrap_or(node_i);
        s.attach(node, to);
    }
    Ok(())

}

fn build(src: &mut dyn ReadAt, s: &mut Store, g: &Geo, node: u32, live: HashMap<u64, File>, old: HashMap<u64, File>, lost_name: &str) -> io::Result<HashMap<u64, u32>> {
    let time = |t: u64| (t > 0).then(|| UNIX_EPOCH + Duration::from_secs(t));
    let mut all: Vec<(u64, File, bool)> = live.into_iter().map(|(k, f)| (k, f, false)).chain(old.into_iter().map(|(k, f)| (k, f, true))).collect();
    all.sort_by_key(|x| x.0);
    let mut idx: HashMap<u64, u32> = HashMap::from([(ROOT_DIR, node)]);
    for (id, f, deleted) in all.iter().filter(|x| x.1.dir && x.0 != ROOT_DIR) {
        let name = f.name.as_ref().map_or_else(|| format!("#{id}"), |n| n.1.clone());
        let k = s.add(Entry { name, parent: NONE, dir: true, deleted: *deleted, size: 0, modified: time(f.mtime), state: if *deleted { State::Good } else { State::Live }, data: Data::None });
        idx.entry(*id).or_insert(k);
    }
    let mut lost = None;
    let mut parent = |s: &mut Store, f: &File| match f.name.as_ref().and_then(|n| idx.get(&n.0)) {
        Some(&p) => p,
        None => *lost.get_or_insert_with(|| s.folder(node, lost_name)),
    };
    for (id, f, deleted) in all {
        if id == ROOT_DIR {
            continue;
        }
        if f.dir {
            let k = idx[&id];
            let to = parent(s, &f);
            if to != k {
                s.attach(k, to);
            }
            continue;
        }
        let ends = f.runs.iter().map(|r| r.0 + r.2).chain(f.packed.iter().map(|p| p.0 + p.1.len() as u64)).max().unwrap_or(0);
        let size = if f.size > 0 { f.size } else { ends.max(f.inline.as_ref().map_or(0, Vec::len) as u64) };
        let data = match &f.inline {
            Some(b) if f.packed.is_empty() => Data::Bytes(b[..b.len().min(size as usize)].into()),
            // Compressed pieces: the whole file is put together in memory.
            _ if !f.packed.is_empty() && size <= MAX_PACKED_FILE => {
                let mut b = vec![0u8; size as usize];
                let mut put = |pos: u64, x: &[u8]| {
                    let end = (pos as usize + x.len()).min(b.len());
                    if (pos as usize) < end {
                        b[pos as usize..end].copy_from_slice(&x[..end - pos as usize]);
                    }
                };
                for &(pos, at, n) in &f.runs {
                    if let Some(a) = at.filter(|_| n <= MAX_PACKED_FILE) {
                        let mut x = vec![0u8; n as usize];
                        if src.read_at(g.base + a, &mut x).is_ok() {
                            put(pos, &x);
                        }
                    }
                }
                for (pos, x) in &f.packed {
                    put(*pos, x);
                }
                Data::Bytes(b.into())
            }
            _ => {
                let mut r: Vec<Run> = f.runs.iter().filter(|r| r.0 < size).map(|&(pos, at, n)| Run { pos, at: at.map(|a| g.base + a), len: n.min(size - pos) }).collect();
                r.sort_by_key(|r| r.pos);
                Data::Runs(r)
            }
        };
        let name = f.name.as_ref().map_or_else(|| format!("#{id}"), |n| n.1.clone());
        let to = parent(s, &f);
        s.add(Entry { name, parent: to, dir: false, deleted, size, modified: time(f.mtime), state: if deleted { State::Good } else { State::Live }, data });
    }
    Ok(idx)
}

#[cfg(test)]
pub mod tests {
    /// A Btrfs volume of 16 MiB, 4 KiB nodes, logical = device offset (one
    /// system chunk over all, metadata): root tree at 1 MiB, chunk tree (empty)
    /// at 1 MiB + 4 KiB, the main tree at 1 MiB + 8 KiB with the root folder,
    /// /a.txt (inline "hi") and /docs/b.txt (data at 4 MiB); an older leaf of
    /// the main tree at 1 MiB + 12 KiB holds the deleted gone.txt (data at 5 MiB).
    /// The subvolume "vol1" (id 257), placed in /docs, has its tree at
    /// 1 MiB + 16 KiB with s.txt.
    pub fn image() -> Vec<u8> {
        let mut d = vec![0u8; 16 << 20];
        let fsid = [9u8; 16];
        let sb = 0x10000;
        d[sb + 0x20..sb + 0x30].copy_from_slice(&fsid);
        d[sb + 0x30..sb + 0x38].copy_from_slice(&0x10000u64.to_le_bytes());
        d[sb + 0x40..sb + 0x48].copy_from_slice(b"_BHRfS_M");
        d[sb + 0x50..sb + 0x58].copy_from_slice(&(1u64 << 20).to_le_bytes());
        d[sb + 0x58..sb + 0x60].copy_from_slice(&((1u64 << 20) + 4096).to_le_bytes());
        d[sb + 0x70..sb + 0x78].copy_from_slice(&(16u64 << 20).to_le_bytes());
        d[sb + 0x90..sb + 0x94].copy_from_slice(&4096u32.to_le_bytes());
        d[sb + 0x94..sb + 0x98].copy_from_slice(&4096u32.to_le_bytes());
        // One system chunk: key (256, CHUNK_ITEM, logical 0), length 16 MiB, type system|metadata, one stripe at 0.
        let mut sys = vec![0u8; 17 + 48 + 32];
        sys[..8].copy_from_slice(&256u64.to_le_bytes());
        sys[8] = super::CHUNK_ITEM;
        sys[17..25].copy_from_slice(&(16u64 << 20).to_le_bytes());
        sys[17 + 24..17 + 32].copy_from_slice(&6u64.to_le_bytes());
        sys[17 + 44..17 + 46].copy_from_slice(&1u16.to_le_bytes());
        d[sb + 0xA0..sb + 0xA4].copy_from_slice(&(sys.len() as u32).to_le_bytes());
        d[sb + 0x32B..sb + 0x32B + sys.len()].copy_from_slice(&sys);
        let leaf = |d: &mut Vec<u8>, at: usize, owner: u64, gen: u64, items: &[(u64, u8, u64, Vec<u8>)]| {
            let b = &mut d[at..at + 4096];
            b[0x20..0x30].copy_from_slice(&fsid);
            b[48..56].copy_from_slice(&(at as u64).to_le_bytes());
            b[80..88].copy_from_slice(&gen.to_le_bytes());
            b[88..96].copy_from_slice(&owner.to_le_bytes());
            b[96..100].copy_from_slice(&(items.len() as u32).to_le_bytes());
            let mut end = 4096 - super::HEADER;
            for (i, (id, kind, off, data)) in items.iter().enumerate() {
                end -= data.len();
                let k = super::HEADER + i * 25;
                b[k..k + 8].copy_from_slice(&id.to_le_bytes());
                b[k + 8] = *kind;
                b[k + 9..k + 17].copy_from_slice(&off.to_le_bytes());
                b[k + 17..k + 21].copy_from_slice(&(end as u32).to_le_bytes());
                b[k + 21..k + 25].copy_from_slice(&(data.len() as u32).to_le_bytes());
                b[super::HEADER + end..super::HEADER + end + data.len()].copy_from_slice(data);
            }
        };
        let inode = |dir: bool, size: u64| {
            let mut v = vec![0u8; 160];
            v[16..24].copy_from_slice(&size.to_le_bytes());
            v[52..56].copy_from_slice(&(if dir { 0o40755u32 } else { 0o100644 }).to_le_bytes());
            v[136..144].copy_from_slice(&1_600_000_000u64.to_le_bytes());
            v
        };
        let iref = |name: &str| {
            let mut v = vec![0u8; 10];
            v[8..10].copy_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(name.as_bytes());
            v
        };
        let reg = |at: u64, n: u64| {
            let mut v = vec![0u8; 53];
            v[20] = 1;
            v[21..29].copy_from_slice(&at.to_le_bytes());
            v[29..37].copy_from_slice(&n.to_le_bytes());
            v[45..53].copy_from_slice(&n.to_le_bytes());
            v
        };
        let mut root_item = vec![0u8; 239];
        root_item[176..184].copy_from_slice(&((1u64 << 20) + 8192).to_le_bytes());
        let mb = 1usize << 20;
        let mut sub_item = vec![0u8; 239];
        sub_item[176..184].copy_from_slice(&((1u64 << 20) + 16384).to_le_bytes());
        let mut sub_ref = vec![0u8; 18];
        sub_ref[..8].copy_from_slice(&258u64.to_le_bytes());
        sub_ref[16..18].copy_from_slice(&4u16.to_le_bytes());
        sub_ref.extend_from_slice(b"vol1");
        leaf(&mut d, mb, 1, 10, &[(5, super::ROOT_ITEM, 0, root_item), (5, super::ROOT_REF, 257, sub_ref), (257, super::ROOT_ITEM, 0, sub_item)]);
        leaf(&mut d, mb + 4096, 3, 10, &[]);
        // "packed hello " 40 times, zlib: on disk from its 14th byte, and inline.
        let z: &[u8] = b"\x78\x9C\x2B\x48\x4C\xCE\x4E\x4D\x51\xC8\x48\xCD\xC9\xC9\x57\x28\x18\xE5\x8C\x54\x0E\x00\xFA\xD0\xBD\x61";
        let mut packed_reg = reg(6 << 20, 507);
        packed_reg[8..16].copy_from_slice(&520u64.to_le_bytes());
        packed_reg[16] = 1;
        packed_reg[29..37].copy_from_slice(&(z.len() as u64).to_le_bytes());
        packed_reg[37..45].copy_from_slice(&13u64.to_le_bytes());
        let mut packed_inline = vec![0u8; 21];
        packed_inline[8..16].copy_from_slice(&520u64.to_le_bytes());
        packed_inline[16] = 1;
        packed_inline.extend_from_slice(z);
        let seg = crate::lzo::tests::REPEAT;
        let mut lzo_inline = vec![0u8; 21];
        lzo_inline[8..16].copy_from_slice(&21u64.to_le_bytes());
        lzo_inline[16] = 2;
        lzo_inline.extend(((seg.len() + 8) as u32).to_le_bytes());
        lzo_inline.extend((seg.len() as u32).to_le_bytes());
        lzo_inline.extend(seg);
        // "packed hello " 40 times, zstd (python-zstandard, level 3).
        let mut zstd_inline = vec![0u8; 21];
        zstd_inline[8..16].copy_from_slice(&520u64.to_le_bytes());
        zstd_inline[16] = 3;
        zstd_inline.extend_from_slice(b"\x28\xb5\x2f\xfd\x60\x08\x01\xa5\x00\x00\x68\x70\x61\x63\x6b\x65\x64\x20\x68\x65\x6c\x6c\x6f\x20\x01\x00\xf8\xa0\xce\x2f");
        let mut inline = vec![0u8; 21];
        inline.extend_from_slice(b"hi");
        leaf(&mut d, mb + 8192, 5, 10, &[
            (256, super::INODE_ITEM, 0, inode(true, 0)),
            (257, super::INODE_ITEM, 0, inode(false, 2)),
            (257, super::INODE_REF, 256, iref("a.txt")),
            (257, super::EXTENT_DATA, 0, inline),
            (258, super::INODE_ITEM, 0, inode(true, 0)),
            (258, super::INODE_REF, 256, iref("docs")),
            (259, super::INODE_ITEM, 0, inode(false, 5)),
            (259, super::INODE_REF, 258, iref("b.txt")),
            (259, super::EXTENT_DATA, 0, reg(4 << 20, 4096)),
            (261, super::INODE_ITEM, 0, inode(false, 507)),
            (261, super::INODE_REF, 256, iref("z.txt")),
            (261, super::EXTENT_DATA, 0, packed_reg),
            (262, super::INODE_ITEM, 0, inode(false, 520)),
            (262, super::INODE_REF, 256, iref("zi.txt")),
            (262, super::EXTENT_DATA, 0, packed_inline),
            (263, super::INODE_ITEM, 0, inode(false, 21)),
            (263, super::INODE_REF, 256, iref("zl.txt")),
            (263, super::EXTENT_DATA, 0, lzo_inline),
            (264, super::INODE_ITEM, 0, inode(false, 520)),
            (264, super::INODE_REF, 256, iref("zs.txt")),
            (264, super::EXTENT_DATA, 0, zstd_inline),
        ]);
        // The subvolume "vol1": its root folder and s.txt (inline "sub").
        let mut sub = vec![0u8; 21];
        sub.extend_from_slice(b"sub");
        leaf(&mut d, mb + 16384, 257, 10, &[
            (256, super::INODE_ITEM, 0, inode(true, 0)),
            (257, super::INODE_ITEM, 0, inode(false, 3)),
            (257, super::INODE_REF, 256, iref("s.txt")),
            (257, super::EXTENT_DATA, 0, sub),
        ]);
        leaf(&mut d, mb + 12288, 5, 8, &[
            (260, super::INODE_ITEM, 0, inode(false, 3)),
            (260, super::INODE_REF, 258, iref("gone.txt")),
            (260, super::EXTENT_DATA, 0, reg(5 << 20, 4096)),
        ]);
        d[(4 << 20)..(4 << 20) + 5].copy_from_slice(b"hello");
        d[(5 << 20)..(5 << 20) + 3].copy_from_slice(b"bye");
        d[(6 << 20)..(6 << 20) + z.len()].copy_from_slice(z);
        d
    }
}
