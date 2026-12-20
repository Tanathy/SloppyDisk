//! APFS: the container's object map gives each volume's superblock, the
//! volume's object map its file-system tree. Writes are copy-on-write, so the
//! tree nodes a change replaced stay on the disk until reused: the deep scan
//! finds them, and the files and folders only they hold come back as deleted.
//! Encrypted volumes are not read.

use crate::disk::ReadAt;
use crate::ntfs::Progress;
use crate::store::{Data, Entry, Run, State, Store, NONE};
use std::collections::{HashMap, HashSet};
use std::io;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn le16(b: &[u8], o: usize) -> usize {
    u16::from_le_bytes([b[o], b[o + 1]]) as usize
}

fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}

fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

const ROOT: u64 = 2;
const FSTREE: u64 = 0x0E;
/// File-system objects read at most per volume.
const MAX_NODES: usize = 1 << 20;

/// Fletcher-64 over the block after its checksum: what every object carries.
pub fn checksum(b: &[u8]) -> u64 {
    let m = 0xFFFF_FFFFu64;
    let (mut a, mut c) = (0u64, 0u64);
    for w in b[8..].as_chunks::<4>().0 {
        a = (a + u32::from_le_bytes(*w) as u64) % m;
        c = (c + a) % m;
    }
    let lo = m - ((a + c) % m);
    let hi = m - ((a + lo) % m);
    hi << 32 | lo
}

fn valid(b: &[u8]) -> bool {
    le64(b, 0) == checksum(b)
}

/// The container superblock: volume size.
pub fn header(b: &[u8]) -> Option<(&'static str, u64)> {
    if b.len() < 512 || &b[32..36] != b"NXSB" || le32(b, 24) & 0xFFFF != 1 {
        return None;
    }
    let (bs, n) = (le32(b, 36), le64(b, 40));
    (bs.is_power_of_two() && (4096..=65536).contains(&bs) && n > 0).then(|| ("APFS", bs * n))
}

/// A sector that starts a file-system tree leaf: a deleted file's old records.
pub fn fs_leaf(s: &[u8]) -> bool {
    matches!(le32(s, 24) & 0xFFFF, 2 | 3) && le32(s, 28) == FSTREE && le16(s, 32) & 2 != 0 && le64(s, 0) != 0
}

#[derive(Clone, Debug, PartialEq)]
pub struct Geo {
    pub base: u64,
    pub bs: u64,
    pub blocks: u64,
    omap: u64,
    vols: Vec<u64>,
}

pub fn geo(base: u64, b: &[u8]) -> Option<Geo> {
    header(b)?;
    let max = (le32(b, 0xB4) as usize).min(100);
    let vols = (0..max).map(|i| le64(b, 0xB8 + i * 8)).filter(|&v| v != 0).collect();
    Some(Geo { base, bs: le32(b, 36), blocks: le64(b, 40), omap: le64(b, 0xA0), vols })
}

fn block(src: &mut dyn ReadAt, g: &Geo, n: u64) -> io::Result<Option<Vec<u8>>> {
    if n == 0 || n >= g.blocks {
        return Ok(None);
    }
    let mut b = vec![0u8; g.bs as usize];
    src.read_at(g.base + n * g.bs, &mut b)?;
    Ok(valid(&b).then_some(b))
}

/// A B-tree node's entries: (key, value); fixed-size ones are an object map's.
fn entries(b: &[u8]) -> Vec<(&[u8], &[u8])> {
    let (flags, n) = (le16(b, 32), le32(b, 36) as usize);
    let (toff, tlen) = (le16(b, 40), le16(b, 42));
    let (root, leaf, fixed) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
    let keys = 56 + toff + tlen;
    let vend = b.len() - if root { 40 } else { 0 };
    let mut out = Vec::new();
    for i in 0..n {
        let t = 56 + toff + i * if fixed { 4 } else { 8 };
        if t + 8 > b.len() {
            break;
        }
        let (ko, kl, vo, vl) = if fixed { (le16(b, t), 16, le16(b, t + 2), if leaf { 16 } else { 8 }) } else { (le16(b, t), le16(b, t + 2), le16(b, t + 4), le16(b, t + 6)) };
        if vo == 0xFFFF || vo > vend {
            continue;
        }
        if let (Some(k), Some(v)) = (b.get(keys + ko..keys + ko + kl), b.get(vend - vo..vend - vo + vl)) {
            out.push((k, v));
        }
    }
    out
}

/// An object map, whole: virtual id → (its newest transaction, block).
fn omap(src: &mut dyn ReadAt, g: &Geo, phys: u64) -> io::Result<HashMap<u64, (u64, u64)>> {
    let mut map = HashMap::new();
    let Some(om) = block(src, g, phys)? else { return Ok(map) };
    let mut stack = vec![le64(&om, 0x30)];
    let mut seen = HashSet::new();
    while let Some(n) = stack.pop() {
        if !seen.insert(n) || seen.len() > MAX_NODES {
            continue;
        }
        let Some(b) = block(src, g, n)? else { continue };
        let leaf = le16(&b, 32) & 2 != 0;
        for (k, v) in entries(&b) {
            if leaf {
                let (oid, xid, addr) = (le64(k, 0), le64(k, 8), le64(v, 8));
                if map.get(&oid).is_none_or(|e: &(u64, u64)| e.0 < xid) {
                    map.insert(oid, (xid, addr));
                }
            } else {
                stack.push(le64(v, 0));
            }
        }
    }
    Ok(map)
}

#[derive(Default, Debug)]
struct Ino {
    parent: u64,
    name: Option<String>,
    dir: bool,
    modified: Option<SystemTime>,
    size: u64,
    private: u64,
}

/// What file-system tree leaves hold.
#[derive(Default, Debug)]
pub struct Recs {
    inodes: HashMap<u64, Ino>,
    /// (parent, name, file id).
    names: Vec<(u64, String, u64)>,
    /// Data stream id → (logical offset, length, block).
    extents: HashMap<u64, Vec<(u64, u64, u64)>>,
}

impl Recs {
    fn leaf(&mut self, b: &[u8]) {
        for (k, v) in entries(b) {
            if k.len() < 8 {
                continue;
            }
            let h = le64(k, 0);
            let (id, ty) = (h & 0x0FFF_FFFF_FFFF_FFFF, h >> 60);
            match ty {
                3 if v.len() >= 92 => {
                    let mut ino = Ino { parent: le64(v, 0), private: le64(v, 8), dir: le16(v, 80) & 0xF000 == 0x4000, modified: Some(UNIX_EPOCH + Duration::from_nanos(le64(v, 24))), ..Ino::default() };
                    // Extended fields: the name and the data stream's size.
                    let (n, at) = (if v.len() >= 96 { le16(v, 92) } else { 0 }, 96);
                    let mut data = at + n * 4;
                    for i in 0..n.min(32) {
                        let Some(x) = v.get(at + i * 4..at + i * 4 + 4) else { break };
                        let (t, len) = (x[0], le16(x, 2));
                        let Some(d) = v.get(data..data + len) else { break };
                        match t {
                            4 => ino.name = Some(String::from_utf8_lossy(d.strip_suffix(&[0]).unwrap_or(d)).into_owned()),
                            8 if len >= 8 => ino.size = le64(d, 0),
                            _ => {}
                        }
                        data += len.next_multiple_of(8);
                    }
                    self.inodes.insert(id, ino);
                }
                9 if k.len() >= 12 && v.len() >= 8 => {
                    let len = (le32(k, 8) & 0x3FF) as usize;
                    if let Some(n) = k.get(12..12 + len) {
                        let name = String::from_utf8_lossy(n.strip_suffix(&[0]).unwrap_or(n)).into_owned();
                        self.names.push((id, name, le64(v, 0)));
                    }
                }
                8 if k.len() >= 16 && v.len() >= 16 => {
                    self.extents.entry(id).or_default().push((le64(k, 8), le64(v, 0) & 0x00FF_FFFF_FFFF_FFFF, le64(v, 8)));
                }
                _ => {}
            }
        }
    }
}

/// A read container: per volume its folder, the objects alive and the folders'
/// entries, and the blocks the live files use.
pub struct Walk {
    pub g: Geo,
    vols: Vec<(u32, HashSet<u64>, HashMap<u64, u32>)>,
    used: Vec<(u64, u64)>,
    /// Tree leaves read live: not old ones.
    pub leaves: HashSet<u64>,
}

/// Reads every volume of the container into the store, a folder each.
pub fn scan(src: &mut dyn ReadAt, g: Geo, node: u32, lost_name: &str, p: &mut dyn Progress) -> io::Result<Walk> {
    let mut w = Walk { g: g.clone(), vols: Vec::new(), used: Vec::new(), leaves: HashSet::new() };
    let nx = omap(src, &g, g.omap)?;
    for &v in &g.vols {
        let Some(&(_, at)) = nx.get(&v) else { continue };
        let Some(sb) = block(src, &g, at)? else { continue };
        // APSB; an encrypted volume's files read as noise.
        if &sb[32..36] != b"APSB" || le64(&sb, 0x108) & 1 == 0 {
            continue;
        }
        let name = String::from_utf8_lossy(sb[0x2C0..0x2C0 + 256].split(|&c| c == 0).next().unwrap_or_default()).into_owned();
        let vm = omap(src, &g, le64(&sb, 0x80))?;
        let mut recs = Recs::default();
        let mut stack = vec![le64(&sb, 0x88)];
        let mut seen = HashSet::new();
        while let Some(oid) = stack.pop() {
            let Some(&(_, at)) = vm.get(&oid) else { continue };
            if !seen.insert(at) || seen.len() > MAX_NODES {
                continue;
            }
            let Some(b) = block(src, &g, at)? else { continue };
            if le16(&b, 32) & 2 != 0 {
                recs.leaf(&b);
                w.leaves.insert(at);
            } else {
                stack.extend(entries(&b).into_iter().map(|(_, v)| le64(v, 0)));
            }
            if seen.len() % 1024 == 0 && p.step(seen.len() as u64, 0) {
                break;
            }
        }
        let mut s = p.store();
        let top = s.folder(node, if name.is_empty() { "APFS" } else { &name });
        let live: HashSet<u64> = recs.inodes.keys().copied().collect();
        for x in recs.extents.values().flatten() {
            w.used.push((x.2, x.1.div_ceil(g.bs)));
        }
        let dirs = build(&mut s, &g, top, &recs, &HashMap::from([(ROOT, top)]), false, &[], lost_name);
        w.vols.push((top, live, dirs));
    }
    w.used.sort_unstable();
    Ok(w)
}

/// Old tree leaves the deep scan found: what only they hold, as deleted, in the
/// volume most of their parents belong to.
pub fn stale(src: &mut dyn ReadAt, w: &Walk, at: &[u64], lost_name: &str, s: &mut Store) -> io::Result<()> {
    let g = &w.g;
    let mut per: Vec<Recs> = (0..w.vols.len()).map(|_| Recs::default()).collect();
    for &a in at {
        let Some(n) = a.checked_sub(g.base).filter(|o| o % g.bs == 0).map(|o| o / g.bs) else { continue };
        if w.leaves.contains(&n) {
            continue;
        }
        let Some(b) = block(src, g, n)? else { continue };
        let mut r = Recs::default();
        r.leaf(&b);
        let parents = |live: &HashSet<u64>| r.inodes.values().map(|i| i.parent).chain(r.names.iter().map(|n| n.0)).filter(|p| live.contains(p)).count();
        let Some(k) = (0..w.vols.len()).max_by_key(|&k| parents(&w.vols[k].1)) else { continue };
        let to = &mut per[k];
        for (id, i) in r.inodes {
            to.inodes.entry(id).or_insert(i);
        }
        to.names.extend(r.names);
        for (id, x) in r.extents {
            to.extents.entry(id).or_default().extend(x);
        }
    }
    for (k, mut r) in per.into_iter().enumerate() {
        let (top, live, dirs) = &w.vols[k];
        r.inodes.retain(|id, _| !live.contains(id));
        build(s, g, *top, &r, dirs, true, &w.used, lost_name);
    }
    Ok(())
}

/// Folders and files of `r` into the store under `top`; a parent not among them
/// nor in `known` puts the item under "Lost files". Returns the folders made.
#[allow(clippy::too_many_arguments)]
fn build(s: &mut Store, g: &Geo, top: u32, r: &Recs, known: &HashMap<u64, u32>, deleted: bool, used: &[(u64, u64)], lost_name: &str) -> HashMap<u64, u32> {
    let name_of: HashMap<u64, (u64, &str)> = r.names.iter().map(|(p, n, id)| (*id & 0x0FFF_FFFF_FFFF_FFFF, (*p, n.as_str()))).collect();
    let mut dirs: HashMap<u64, u32> = HashMap::new();
    let mut ids: Vec<u64> = r.inodes.keys().copied().filter(|&i| i > ROOT).collect();
    ids.sort_unstable();
    let named = |id: u64, i: &Ino| -> (u64, String) {
        match name_of.get(&id) {
            Some(&(p, n)) => (p, n.to_string()),
            None => (i.parent, i.name.clone().unwrap_or_else(|| format!("#{id}"))),
        }
    };
    let in_use = |b: u64, n: u64| {
        let k = used.partition_point(|u| u.0 + u.1 <= b);
        used.get(k).is_some_and(|u| u.0 < b + n)
    };
    let mut placed = Vec::new();
    for &id in &ids {
        let i = &r.inodes[&id];
        let (parent, name) = named(id, i);
        let e = if i.dir {
            Entry { name, parent: NONE, dir: true, deleted, size: 0, modified: i.modified, state: if deleted { State::Good } else { State::Live }, data: Data::None }
        } else {
            let mut x = r.extents.get(&i.private).cloned().unwrap_or_default();
            x.sort_unstable();
            x.dedup_by_key(|e| e.0);
            let runs: Vec<Run> = x.iter().filter(|e| e.0 < i.size).map(|e| Run { pos: e.0, at: (e.2 != 0).then(|| g.base + e.2 * g.bs), len: e.1.min(i.size - e.0) }).collect();
            let state = if !deleted {
                State::Live
            } else {
                let hit = x.iter().filter(|e| e.2 != 0 && in_use(e.2, e.1.div_ceil(g.bs))).count();
                match hit {
                    0 => State::Good,
                    h if h == x.len() => State::Overwritten,
                    _ => State::Partial,
                }
            };
            Entry { name, parent: NONE, dir: false, deleted, size: i.size, modified: i.modified, state, data: Data::Runs(runs) }
        };
        let k = s.add(e);
        if i.dir {
            dirs.insert(id, k);
        }
        placed.push((k, parent));
    }
    let mut lost = None;
    for (k, parent) in &placed {
        let to = match dirs.get(parent).or_else(|| known.get(parent)).filter(|&&d| d != *k) {
            Some(&d) => d,
            None => *lost.get_or_insert_with(|| s.folder(top, lost_name)),
        };
        s.attach(*k, to);
    }
    dirs
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A B-tree node of `bs` bytes: fixed-size (object map) or variable entries.
    pub fn node(bs: usize, root: bool, leaf: bool, subtype: u32, fixed: bool, kv: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut b = vec![0u8; bs];
        b[24..28].copy_from_slice(&(if root { 2u32 } else { 3 }).to_le_bytes());
        b[28..32].copy_from_slice(&subtype.to_le_bytes());
        b[32..34].copy_from_slice(&((root as u16) | (leaf as u16) << 1 | (fixed as u16) << 2).to_le_bytes());
        b[36..40].copy_from_slice(&(kv.len() as u32).to_le_bytes());
        let tlen = kv.len() * if fixed { 4 } else { 8 };
        b[42..44].copy_from_slice(&(tlen as u16).to_le_bytes());
        let keys = 56 + tlen;
        let vend = bs - if root { 40 } else { 0 };
        let (mut ko, mut vo) = (0usize, 0usize);
        for (i, (k, v)) in kv.iter().enumerate() {
            vo += v.len();
            b[keys + ko..keys + ko + k.len()].copy_from_slice(k);
            b[vend - vo..vend - vo + v.len()].copy_from_slice(v);
            let t = 56 + i * if fixed { 4 } else { 8 };
            if fixed {
                b[t..t + 2].copy_from_slice(&(ko as u16).to_le_bytes());
                b[t + 2..t + 4].copy_from_slice(&(vo as u16).to_le_bytes());
            } else {
                for (j, x) in [ko, k.len(), vo, v.len()].into_iter().enumerate() {
                    b[t + j * 2..t + j * 2 + 2].copy_from_slice(&(x as u16).to_le_bytes());
                }
            }
            ko += k.len();
        }
        seal(&mut b);
        b
    }

    pub fn seal(b: &mut [u8]) {
        let c = checksum(b);
        b[..8].copy_from_slice(&c.to_le_bytes());
    }

    fn key(id: u64, ty: u64, rest: &[u8]) -> Vec<u8> {
        [&(id | ty << 60).to_le_bytes()[..], rest].concat()
    }

    pub fn inode(id: u64, parent: u64, name: &str, dir: bool, size: u64) -> (Vec<u8>, Vec<u8>) {
        let mut v = vec![0u8; 92];
        v[0..8].copy_from_slice(&parent.to_le_bytes());
        v[8..16].copy_from_slice(&id.to_le_bytes());
        v[24..32].copy_from_slice(&1_700_000_000_000_000_000u64.to_le_bytes());
        v[80..82].copy_from_slice(&(if dir { 0x41EDu16 } else { 0x81A4 }).to_le_bytes());
        let n = [name.as_bytes(), &[0]].concat();
        let fields: Vec<(u8, Vec<u8>)> = if dir { vec![(4, n)] } else { vec![(4, n), (8, [size.to_le_bytes(), [0; 8], [0; 8], [0; 8], [0; 8]].concat())] };
        v.extend_from_slice(&(fields.len() as u16).to_le_bytes());
        v.extend_from_slice(&[0, 0]);
        for (t, d) in &fields {
            v.extend_from_slice(&[*t, 0]);
            v.extend_from_slice(&(d.len() as u16).to_le_bytes());
        }
        for (_, d) in &fields {
            v.extend_from_slice(d);
            v.resize(v.len().next_multiple_of(8), 0);
        }
        (key(id, 3, &[]), v)
    }

    pub fn dirrec(parent: u64, name: &str, id: u64) -> (Vec<u8>, Vec<u8>) {
        let n = [name.as_bytes(), &[0]].concat();
        (key(parent, 9, &[&(n.len() as u32).to_le_bytes()[..], &n].concat()), [id.to_le_bytes(), [0; 8]].concat().into_iter().chain([8, 0]).collect())
    }

    pub fn extent(id: u64, logical: u64, len: u64, block: u64) -> (Vec<u8>, Vec<u8>) {
        (key(id, 8, &logical.to_le_bytes()), [len.to_le_bytes(), block.to_le_bytes(), [0; 8]].concat())
    }

    #[test]
    fn checksums_and_leaf_records() {
        let n = node(4096, true, true, FSTREE as u32, false, &[dirrec(2, "a.txt", 16), inode(16, 2, "a.txt", false, 5), extent(16, 0, 4096, 20)]);
        assert!(valid(&n) && fs_leaf(&n));
        let mut r = Recs::default();
        r.leaf(&n);
        assert_eq!(r.names, [(2, "a.txt".to_string(), 16)]);
        let i = &r.inodes[&16];
        assert_eq!((i.parent, i.name.as_deref(), i.dir, i.size), (2, Some("a.txt"), false, 5));
        assert_eq!(r.extents[&16], [(0, 4096, 20)]);
    }
}
