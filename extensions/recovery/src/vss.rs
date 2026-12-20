//! Volume Shadow Copies: Windows keeps, inside an NTFS volume, the 16 KiB blocks
//! a snapshot's later writes replaced. A snapshot reads as its own store, then
//! the newer stores (what was replaced after it), then the volume as it is now.
//! Layout as libvshadow documents it.

use crate::disk::ReadAt;
use crate::store::Run;
use std::collections::HashMap;
use std::io;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GUID: [u8; 16] = [0x6B, 0x87, 0x08, 0x38, 0x76, 0xC1, 0x48, 0x4E, 0xB7, 0xAE, 0x04, 0x04, 0x6E, 0x6C, 0xC7, 0x52];
const HEADER: u64 = 0x1E00;
const BLOCK: u64 = 0x4000;
const SECTOR: u64 = 512;
/// Catalog and block-list blocks are chained; a loop or a damaged chain stops here.
const MAX_BLOCKS: usize = 1 << 16;

/// Where one store keeps a replaced block.
#[derive(Clone, Copy, Debug)]
enum Kept {
    At(u64),
    /// The block's data is the one kept for another original offset.
    Forward(u64),
}

#[derive(Default)]
struct Store {
    blocks: HashMap<u64, Kept>,
    /// Overlays: (data offset, which 512-byte sectors of the block are in it).
    overlays: HashMap<u64, (u64, u32)>,
}

/// The snapshots of a volume, oldest first.
pub struct Shadows {
    base: u64,
    stores: Vec<Store>,
    pub created: Vec<Option<SystemTime>>,
}

fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn block(src: &mut dyn ReadAt, at: u64, kind: u32) -> io::Result<Option<Vec<u8>>> {
    let mut b = vec![0u8; BLOCK as usize];
    src.read_at(at, &mut b)?;
    Ok((b[..16] == GUID && u32::from_le_bytes(b[20..24].try_into().unwrap()) == kind).then_some(b))
}

/// The shadow copies of the NTFS volume starting at `base`, if it has any.
pub fn read(src: &mut dyn ReadAt, base: u64) -> io::Result<Option<Shadows>> {
    let mut h = vec![0u8; 512];
    src.read_at(base + HEADER, &mut h)?;
    if h[..16] != GUID || u32::from_le_bytes(h[20..24].try_into().unwrap()) != 1 {
        return Ok(None);
    }
    let mut at = le64(&h, 48);
    // Catalog: snapshot entries (2) give the creation time, store entries (3) the block list.
    let mut snaps: HashMap<[u8; 16], (Option<SystemTime>, Option<u64>)> = HashMap::new();
    let mut n = 0;
    while at != 0 && n < MAX_BLOCKS {
        n += 1;
        let Some(b) = block(src, base + at, 2)? else { break };
        for e in b[128..].as_chunks::<128>().0 {
            let id: [u8; 16] = e[16..32].try_into().unwrap();
            match le64(e, 0) {
                2 => snaps.entry(id).or_default().0 = filetime(le64(e, 48)),
                3 => snaps.entry(id).or_default().1 = Some(le64(e, 8)),
                _ => {}
            }
        }
        at = le64(&b, 40);
    }
    let mut list: Vec<(Option<SystemTime>, u64)> = snaps.into_values().filter_map(|(t, l)| Some((t, l?))).collect();
    list.sort_by_key(|x| x.0);
    let mut stores = Vec::new();
    for &(_, mut at) in &list {
        let mut s = Store::default();
        let mut n = 0;
        while at != 0 && n < MAX_BLOCKS {
            n += 1;
            let Some(b) = block(src, base + at, 3)? else { break };
            for e in b[128..].as_chunks::<32>().0 {
                let (orig, rel, data, flags) = (le64(e, 0), le64(e, 8), le64(e, 16), u32::from_le_bytes(e[24..28].try_into().unwrap()));
                if orig == 0 && data == 0 && flags == 0 {
                    continue;
                }
                match flags {
                    f if f & 4 != 0 => {}
                    f if f & 2 != 0 => {
                        s.overlays.insert(orig, (data, u32::from_le_bytes(e[28..32].try_into().unwrap())));
                    }
                    f if f & 1 != 0 => {
                        s.blocks.entry(orig).or_insert(Kept::Forward(rel));
                    }
                    _ => {
                        s.blocks.entry(orig).or_insert(Kept::At(data));
                    }
                }
            }
            at = le64(&b, 40);
        }
        stores.push(s);
    }
    Ok((!stores.is_empty()).then(|| Shadows { base, stores, created: list.into_iter().map(|x| x.0).collect() }))
}

fn filetime(t: u64) -> Option<SystemTime> {
    let s = (t / 10_000_000).checked_sub(11_644_473_600)?;
    Some(UNIX_EPOCH + Duration::from_secs(s))
}

impl Shadows {
    pub fn len(&self) -> usize {
        self.stores.len()
    }

    /// The stores' kept blocks on the disk (their MFT records are a snapshot's, not lost ones).
    pub fn kept(&self) -> Vec<(u64, u64)> {
        let at = self.stores.iter().flat_map(|s| s.blocks.values().filter_map(|k| if let Kept::At(d) = k { Some(*d) } else { None }).chain(s.overlays.values().map(|o| o.0)));
        let mut v: Vec<(u64, u64)> = at.map(|d| (self.base + d, BLOCK)).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Where the sector at disk offset `at` of snapshot `snap` is on the disk now.
    fn locate(&self, snap: usize, at: u64) -> u64 {
        let Some(mut rel) = at.checked_sub(self.base) else { return at };
        for s in &self.stores[snap..] {
            let blk = rel / BLOCK * BLOCK;
            let off = rel - blk;
            if let Some(&(data, bits)) = s.overlays.get(&blk) {
                if bits & (1 << (off / SECTOR)) != 0 {
                    return self.base + data + off;
                }
            }
            match s.blocks.get(&blk) {
                Some(Kept::At(d)) => return self.base + d + off,
                Some(Kept::Forward(t)) => rel = t + off,
                None => {}
            }
        }
        self.base + rel
    }

    /// A run list of snapshot `snap` as stretches on the disk now.
    pub fn runs(&self, snap: usize, runs: &[Run]) -> Vec<Run> {
        let mut out: Vec<Run> = Vec::new();
        for r in runs {
            let Some(at) = r.at else {
                out.push(*r);
                continue;
            };
            let mut done = 0;
            while done < r.len {
                let here = at + done;
                // To the end of the 16 KiB block, a sector at a time where an overlay may split it.
                let rel = here.saturating_sub(self.base);
                let step = if self.stores[snap..].iter().any(|s| s.overlays.contains_key(&(rel / BLOCK * BLOCK))) { SECTOR - rel % SECTOR } else { BLOCK - rel % BLOCK };
                let n = step.min(r.len - done);
                let to = self.locate(snap, here);
                match out.last_mut() {
                    Some(l) if l.at.map(|a| a + l.len) == Some(to) && l.pos + l.len == r.pos + done => l.len += n,
                    _ => out.push(Run { pos: r.pos + done, at: Some(to), len: n }),
                }
                done += n;
            }
        }
        out
    }
}

/// Snapshot `snap` read as a disk.
pub struct View<'a> {
    pub src: &'a mut dyn ReadAt,
    pub shadows: &'a Shadows,
    pub snap: usize,
}

impl ReadAt for View<'_> {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let runs = self.shadows.runs(self.snap, &[Run { pos: 0, at: Some(at), len: buf.len() as u64 }]);
        for r in runs {
            if let Some(d) = r.at {
                self.src.read_at(d, &mut buf[r.pos as usize..(r.pos + r.len) as usize])?;
            }
        }
        Ok(())
    }

    fn take_bad(&mut self) -> Vec<(u64, u64)> {
        self.src.take_bad()
    }
}
