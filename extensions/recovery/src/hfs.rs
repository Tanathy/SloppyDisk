//! HFS+ and HFSX (Mac OS Extended): the catalog B-tree's leaf records give the
//! tree. A deleted file's record leaves the live leaf chain but stays in the
//! node's free space or in a node freed since: those are read as deleted, unless
//! the same file or folder is still there. Forks are their first eight extents
//! (the extents-overflow file is not read).

use crate::disk::ReadAt;
use crate::ntfs::Progress;
use crate::store::{Data, Entry, Run, State, Store, NONE};
use std::collections::{HashMap, HashSet};
use std::io;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn be16(b: &[u8], o: usize) -> u64 {
    u16::from_be_bytes([b[o], b[o + 1]]) as u64
}

fn be32(b: &[u8], o: usize) -> u64 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) as u64
}

fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

const ROOT: u32 = 2;
/// The catalog read at most.
const MAX_CATALOG: u64 = 512 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Geo {
    pub base: u64,
    pub block: u64,
    pub blocks: u64,
    /// Allocation and catalog files: (logical size, extents in blocks).
    alloc: (u64, Vec<(u64, u64)>),
    catalog: (u64, Vec<(u64, u64)>),
}

/// The volume header (1 KiB into the volume, or 1 KiB before its end): file
/// system name and volume size.
pub fn header(b: &[u8]) -> Option<(&'static str, u64)> {
    if b.len() < 512 || !matches!(&b[..4], [b'H', b'+', 0, 4] | [b'H', b'X', 0, 5]) {
        return None;
    }
    let (block, blocks) = (be32(b, 0x28), be32(b, 0x2C));
    (block.is_power_of_two() && (512..=1 << 20).contains(&block) && blocks > 0).then(|| (if b[1] == b'+' { "HFS+" } else { "HFSX" }, block * blocks))
}

fn fork(b: &[u8]) -> (u64, Vec<(u64, u64)>) {
    let ext = (0..8).map(|i| (be32(b, 16 + i * 8), be32(b, 20 + i * 8))).take_while(|e| e.1 > 0).collect();
    (be64(b, 0), ext)
}

pub fn geo(base: u64, b: &[u8]) -> Option<Geo> {
    header(b)?;
    let (block, blocks) = (be32(b, 0x28), be32(b, 0x2C));
    Some(Geo { base, block, blocks, alloc: fork(&b[0x70..0xC0]), catalog: fork(&b[0x110..0x160]) })
}

fn runs(g: &Geo, ext: &[(u64, u64)], size: u64) -> Vec<Run> {
    let mut out = Vec::new();
    let mut pos = 0;
    for &(start, n) in ext {
        if pos >= size || start + n > g.blocks {
            break;
        }
        let len = (n * g.block).min(size - pos);
        out.push(Run { pos, at: Some(g.base + start * g.block), len });
        pos += len;
    }
    out
}

fn read_fork(src: &mut dyn ReadAt, g: &Geo, f: &(u64, Vec<(u64, u64)>), max: u64) -> io::Result<Vec<u8>> {
    let size = f.0.min(max);
    let mut b = vec![0u8; size as usize];
    crate::store::read_data(src, &Data::Runs(runs(g, &f.1, size)), size, 0, &mut b)?;
    Ok(b)
}

/// HFS+ dates count seconds from 1904.
fn date(t: u64) -> Option<SystemTime> {
    t.checked_sub(2_082_844_800).filter(|&s| s > 0).map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

#[derive(Clone, Debug, PartialEq)]
struct Rec {
    parent: u32,
    name: String,
    dir: bool,
    id: u32,
    modified: Option<SystemTime>,
    size: u64,
    ext: Vec<(u64, u64)>,
}

/// A leaf record at `o`: key (length, parent, name), then the folder or file record.
fn record(n: &[u8], o: usize) -> Option<Rec> {
    let klen = be16(n, o) as usize;
    let k = n.get(o..o + 2 + klen)?;
    if klen < 6 {
        return None;
    }
    let (parent, len) = (be32(k, 2) as u32, be16(k, 6) as usize);
    if parent == 0 || len == 0 || len > 255 || 8 + len * 2 != 2 + klen {
        return None;
    }
    let w: Vec<u16> = k[8..8 + len * 2].chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    let name = String::from_utf16(&w).ok().filter(|s| !s.chars().any(|c| c < ' ' && c != '\0'))?;
    let r = n.get(o + 2 + klen..)?;
    match (be16(r, 0), r.len()) {
        (1, l) if l >= 0x58 => Some(Rec { parent, name, dir: true, id: be32(r, 8) as u32, modified: date(be32(r, 16)), size: 0, ext: Vec::new() }),
        (2, l) if l >= 0xF8 => {
            let (size, ext) = fork(&r[0x58..0xA8]);
            Some(Rec { parent, name, dir: false, id: be32(r, 8) as u32, modified: date(be32(r, 16)), size, ext })
        }
        _ => None,
    }
    .filter(|r| r.id >= ROOT)
}

/// A node's records: the live ones by its offset table, then what its free
/// space still holds (records moved out or deleted).
fn node_records(n: &[u8]) -> (Vec<Rec>, Vec<Rec>) {
    let size = n.len();
    let count = be16(n, 10) as usize;
    if n[8] != 0xFF || count == 0 || 14 + 2 * (count + 1) > size {
        return (Vec::new(), Vec::new());
    }
    let off = |i: usize| be16(n, size - 2 * (i + 1)) as usize;
    let live: Vec<Rec> = (0..count).filter_map(|i| record(n, off(i))).collect();
    let free = off(count).min(size - 2 * (count + 1));
    let mut slack = Vec::new();
    let mut o = free.max(14);
    while o + 8 < size - 2 * (count + 1) {
        match record(&n[..size - 2 * (count + 1)], o) {
            Some(r) => {
                o += 2 + be16(n, o) as usize + if r.dir { 0x58 } else { 0xF8 };
                slack.push(r);
            }
            None => o += 2,
        }
    }
    (live, slack)
}

/// Reads the catalog into the store under `node`.
pub fn scan(src: &mut dyn ReadAt, g: &Geo, node: u32, lost_name: &str, p: &mut dyn Progress) -> io::Result<()> {
    let cat = read_fork(src, g, &g.catalog, MAX_CATALOG)?;
    if cat.len() < 512 || cat[8] != 1 {
        return Ok(());
    }
    let ns = be16(&cat, 32) as usize;
    if !ns.is_power_of_two() || !(512..=32768).contains(&ns) {
        return Ok(());
    }
    let nodes = cat.len() / ns;
    // The live leaves: the chain from the first leaf.
    let mut chain = HashSet::new();
    let mut at = be32(&cat, 14 + 10) as usize;
    while at != 0 && at < nodes && chain.insert(at) {
        at = be32(&cat[at * ns..], 0) as usize;
    }
    let (mut live, mut old) = (Vec::new(), Vec::new());
    for k in 1..nodes {
        let (l, s) = node_records(&cat[k * ns..(k + 1) * ns]);
        if chain.contains(&k) {
            live.extend(l);
        } else {
            old.extend(l);
        }
        old.extend(s);
        if k % 4096 == 0 && p.step(k as u64, nodes as u64) {
            return Ok(());
        }
    }
    let ids: HashSet<u32> = live.iter().map(|r| r.id).collect();
    let mut seen = HashSet::new();
    old.retain(|r| !ids.contains(&r.id) && seen.insert(r.id));
    let alloc = read_fork(src, g, &g.alloc, g.blocks.div_ceil(8))?;
    let mut s = p.store();
    build(&mut s, g, node, &alloc, live, old, lost_name);
    Ok(())
}

fn build(s: &mut Store, g: &Geo, node: u32, alloc: &[u8], live: Vec<Rec>, old: Vec<Rec>, lost_name: &str) {
    let used = |b: u64| alloc.get((b / 8) as usize).is_some_and(|x| x & (0x80 >> (b % 8)) != 0);
    let state = |ext: &[(u64, u64)]| {
        let (mut u, mut all) = (0u64, 0u64);
        for &(start, n) in ext {
            for b in start..start + n {
                all += 1;
                u += used(b) as u64;
            }
        }
        match u {
            0 => State::Good,
            u if u == all => State::Overwritten,
            _ => State::Partial,
        }
    };
    let recs: Vec<(Rec, bool)> = live.into_iter().map(|r| (r, false)).chain(old.into_iter().map(|r| (r, true))).collect();
    let mut dirs: HashMap<u32, u32> = HashMap::from([(ROOT, node)]);
    let mut made = Vec::new();
    for (r, deleted) in recs.iter().filter(|r| r.0.dir && r.0.id != ROOT) {
        let i = s.add(Entry { name: r.name.clone(), parent: NONE, dir: true, deleted: *deleted, size: 0, modified: r.modified, state: if *deleted { State::Good } else { State::Live }, data: Data::None });
        dirs.entry(r.id).or_insert(i);
        made.push((i, r.parent));
    }
    let mut lost = None;
    let mut parent_of = |s: &mut Store, p: u32| match dirs.get(&p) {
        Some(&i) => i,
        None => {
            let l = *lost.get_or_insert_with(|| s.folder(node, lost_name));
            let i = s.folder(l, &format!("#{p}"));
            dirs.insert(p, i);
            i
        }
    };
    for (i, p) in made {
        let to = parent_of(s, p);
        s.attach(i, if to == i { node } else { to });
    }
    for (r, deleted) in recs.into_iter().filter(|r| !r.0.dir) {
        let parent = parent_of(s, r.parent);
        let st = if deleted { state(&r.ext) } else { State::Live };
        s.add(Entry { name: r.name, parent, dir: false, deleted, size: r.size, modified: r.modified, state: st, data: Data::Runs(runs(g, &r.ext, r.size)) });
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A catalog leaf record: key and a folder or file record.
    pub fn leaf(parent: u32, name: &str, dir: bool, id: u32, fork: Option<(u32, u32, u64)>) -> Vec<u8> {
        let w: Vec<u8> = name.encode_utf16().flat_map(|c| c.to_be_bytes()).collect();
        let mut b = Vec::new();
        b.extend_from_slice(&((6 + w.len()) as u16).to_be_bytes());
        b.extend_from_slice(&parent.to_be_bytes());
        b.extend_from_slice(&((w.len() / 2) as u16).to_be_bytes());
        b.extend_from_slice(&w);
        let mut r = vec![0u8; if dir { 0x58 } else { 0xF8 }];
        r[1] = if dir { 1 } else { 2 };
        r[8..12].copy_from_slice(&id.to_be_bytes());
        r[16..20].copy_from_slice(&(2_082_844_800u32 + 1_000_000_000).to_be_bytes());
        if let Some((start, n, size)) = fork {
            r[0x58..0x60].copy_from_slice(&size.to_be_bytes());
            r[0x58 + 16..0x58 + 20].copy_from_slice(&start.to_be_bytes());
            r[0x58 + 20..0x58 + 24].copy_from_slice(&n.to_be_bytes());
        }
        b.extend_from_slice(&r);
        b
    }

    /// A leaf node of `ns` bytes holding `live` records, with `slack` after them.
    pub fn leaf_node(ns: usize, next: u32, live: &[Vec<u8>], slack: &[Vec<u8>]) -> Vec<u8> {
        let mut n = vec![0u8; ns];
        n[..4].copy_from_slice(&next.to_be_bytes());
        n[8] = 0xFF;
        n[9] = 1;
        n[10..12].copy_from_slice(&(live.len() as u16).to_be_bytes());
        let mut o = 14;
        for (i, r) in live.iter().enumerate() {
            n[o..o + r.len()].copy_from_slice(r);
            n[ns - 2 * (i + 1)..ns - 2 * i].copy_from_slice(&(o as u16).to_be_bytes());
            o += r.len();
        }
        n[ns - 2 * (live.len() + 1)..ns - 2 * live.len()].copy_from_slice(&(o as u16).to_be_bytes());
        for r in slack {
            n[o..o + r.len()].copy_from_slice(r);
            o += r.len();
        }
        n
    }

    #[test]
    fn records_live_and_in_free_space() {
        let n = leaf_node(4096, 0, &[leaf(2, "Docs", true, 16, None)], &[leaf(16, "old.txt", false, 17, Some((50, 1, 10)))]);
        let (live, slack) = node_records(&n);
        assert_eq!(live.iter().map(|r| (r.name.as_str(), r.id, r.dir)).collect::<Vec<_>>(), [("Docs", 16, true)]);
        assert_eq!(slack.iter().map(|r| (r.name.as_str(), r.id, r.size, r.ext.clone())).collect::<Vec<_>>(), [("old.txt", 17, 10, vec![(50, 1)])]);
        assert_eq!(live[0].modified, Some(UNIX_EPOCH + Duration::from_secs(1_000_000_000)));
    }
}
