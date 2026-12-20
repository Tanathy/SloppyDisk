//! Windows dynamic disks (LDM): the private header (PRIVHEAD), at sector 6 on
//! MBR and in the last sector of the LDM metadata partition on GPT, places the
//! logical disk and the database and names this disk's GUID; the database's
//! VMDB block is followed by fixed-size VBLK records, the same on every disk
//! of the group. Disk records give each disk's GUID, partition records a
//! stretch of a disk and its place in its component, component records the
//! component's kind. The partitions on this disk of a simple or spanned
//! component make up its volume (`lvm::Map`); a spanned one with pieces on
//! other disks gives only its first piece. Striped and RAID components are
//! not mapped.

use crate::disk::ReadAt;
use crate::lvm::Map;
use std::collections::HashMap;
use std::io;

fn be(b: &[u8], o: usize, n: usize) -> Option<u64> {
    b.get(o..o + n).map(|x| x.iter().fold(0u64, |a, &c| a << 8 | c as u64))
}

/// Where the variable-length field at `base + off` ends: its length byte and itself.
fn skip(b: &[u8], base: usize, off: usize) -> Option<usize> {
    Some(off + *b.get(base + off)? as usize + 1)
}

/// The VBLK records read at most.
const MAX_RECORDS: usize = 1 << 16;

/// A number with its length in the byte before it.
fn vnum(b: &[u8], at: usize) -> Option<u64> {
    let n = *b.get(at)? as usize;
    (n <= 8).then(|| be(b, at + 1, n)).flatten()
}

/// A GUID's 32 hex digits as 16 bytes, in the order written.
fn guid(t: &[u8]) -> Option<[u8; 16]> {
    let hex: Vec<u8> = t.iter().filter(|c| c.is_ascii_hexdigit()).map(|c| (*c as char).to_digit(16).unwrap() as u8).collect();
    let mut g = [0u8; 16];
    for (k, x) in g.iter_mut().enumerate() {
        *x = hex.get(2 * k)? << 4 | hex.get(2 * k + 1)?;
    }
    Some(g)
}

/// The volumes of the dynamic disk on this disk, in bytes from the disk's
/// start. `parts`: the disk's partitions, one of which may be the GPT metadata one.
pub fn volumes(src: &mut dyn ReadAt, parts: &[(u64, u64)]) -> io::Result<Vec<Map>> {
    let mut h = vec![0u8; 512];
    let mut found = false;
    for at in std::iter::once(6 * 512).chain(parts.iter().filter(|p| p.1 >= 512).map(|p| p.0 + p.1 - 512)) {
        src.read_at(at, &mut h)?;
        if &h[..8] == b"PRIVHEAD" {
            found = true;
            break;
        }
    }
    if !found {
        return Ok(Vec::new());
    }
    let (Some(disk), Some(config)) = (be(&h, 0x11B, 8), be(&h, 0x12B, 8)) else { return Ok(Vec::new()) };
    let me = guid(&h[0x30..0x30 + 36]);
    let mut v = vec![0u8; 512];
    src.read_at(config * 512, &mut v)?;
    if &v[..4] != b"VMDB" {
        return Ok(Vec::new());
    }
    let (Some(size), Some(first)) = (be(&v, 8, 4), be(&v, 12, 4)) else { return Ok(Vec::new()) };
    let (size, first) = (size as usize, first as usize);
    if !(0x40..=4096).contains(&size) {
        return Ok(Vec::new());
    }
    // Disk object id → its GUID; component id → its kind; partitions:
    // (component, place in it, start on its disk, length, disk object id).
    let mut disks: HashMap<u64, [u8; 16]> = HashMap::new();
    let mut kinds: HashMap<u64, u8> = HashMap::new();
    let mut pieces: Vec<(u64, u64, u64, u64, u64)> = Vec::new();
    let mut r = vec![0u8; size];
    for i in 0..MAX_RECORDS {
        src.read_at(config * 512 + (first + i * size) as u64, &mut r)?;
        if &r[..4] != b"VBLK" {
            break;
        }
        // Whole records only, not fragments of longer ones.
        if be(&r, 0x0E, 2) != Some(1) {
            continue;
        }
        let r = &r[..];
        let _ = (|| {
            let id = vnum(r, 0x18)?;
            let name = skip(r, 0x18, skip(r, 0x18, 0)?)?;
            match r[0x13] {
                0x32 => {
                    let state = skip(r, 0x18, name)?;
                    kinds.insert(id, *r.get(0x18 + state)?);
                }
                0x33 => {
                    let start = be(r, 0x24 + name, 8)?;
                    let place = be(r, 0x2C + name, 8)?;
                    let len = vnum(r, 0x34 + name)?;
                    let size = skip(r, 0x34, name)?;
                    let parent = vnum(r, 0x34 + size)?;
                    let dsk = vnum(r, 0x34 + skip(r, 0x34, size)?)?;
                    pieces.push((parent, place * 512, (disk + start) * 512, len * 512, dsk));
                }
                0x34 => {
                    let n = *r.get(0x18 + name)? as usize;
                    disks.insert(id, guid(r.get(0x19 + name..0x19 + name + n)?)?);
                }
                0x44 => {
                    disks.insert(id, r.get(0x18 + name..0x18 + name + 16)?.try_into().ok()?);
                }
                _ => {}
            }
            Some(())
        })();
    }
    // Without disk records every partition counts as this disk's.
    let mine = |d: u64| disks.is_empty() || disks.get(&d).is_some_and(|g| Some(*g) == me);
    let mut comps: Vec<u64> = pieces.iter().map(|p| p.0).collect();
    comps.sort_unstable();
    comps.dedup();
    let mut out = Vec::new();
    for c in comps {
        if kinds.get(&c).is_some_and(|&k| k != 2) {
            continue;
        }
        let mut all: Vec<(u64, u64, u64, bool)> = pieces.iter().filter(|p| p.0 == c && p.3 > 0).map(|p| (p.1, p.3, p.2, mine(p.4))).collect();
        all.sort_unstable();
        let follow = all.iter().scan(0, |end, p| Some(std::mem::replace(end, p.0 + p.1) == p.0)).all(|x| x);
        if follow && all.iter().all(|p| p.3) {
            out.push(Map(all.into_iter().map(|p| (p.0, p.1, p.2)).collect()));
        } else if let Some(p) = all.first().filter(|p| p.0 == 0 && p.3) {
            out.push(Map(vec![(0, p.1, p.2)]));
        }
    }
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    /// A variable-length field: its length, then itself.
    fn var(x: &[u8]) -> Vec<u8> {
        [&[x.len() as u8][..], x].concat()
    }

    fn num(n: u64) -> Vec<u8> {
        var(&n.to_be_bytes())
    }

    /// A dynamic disk's first 2 MiB: the private header at `privhead` (this
    /// disk's GUID 11111111-…), the logical disk from sector 63, the database
    /// at 1 MiB with records of 128 bytes: disks 1 (this one) and 2,
    /// component 9 (spanned) and component 10 (striped), and the partitions
    /// `parts`: (component, place in it, byte on its disk, length, disk).
    pub fn head(privhead: usize, parts: &[(u64, u64, u64, u64, u64)]) -> Vec<u8> {
        let mut d = vec![0u8; 2 << 20];
        let p = privhead;
        d[p..p + 8].copy_from_slice(b"PRIVHEAD");
        d[p + 0x30..p + 0x30 + 36].copy_from_slice(b"11111111-1111-1111-1111-111111111111");
        d[p + 0x11B..p + 0x123].copy_from_slice(&63u64.to_be_bytes());
        d[p + 0x12B..p + 0x133].copy_from_slice(&2048u64.to_be_bytes());
        let c = 1 << 20;
        d[c..c + 4].copy_from_slice(b"VMDB");
        d[c + 8..c + 12].copy_from_slice(&128u32.to_be_bytes());
        d[c + 12..c + 16].copy_from_slice(&512u32.to_be_bytes());
        let mut recs: Vec<(u8, Vec<u8>)> = vec![
            (0x34, [num(1), var(b"Disk1"), var(b"11111111-1111-1111-1111-111111111111")].concat()),
            (0x44, [num(2), var(b"Disk2"), vec![0x22; 16]].concat()),
            (0x32, [num(9), var(b"Volume1-01"), var(b"ACTIVE"), vec![2]].concat()),
            (0x32, [num(10), var(b"Volume2-01"), var(b"ACTIVE"), vec![1]].concat()),
        ];
        for (k, &(comp, place, at, len, disk)) in parts.iter().enumerate() {
            let fixed = [vec![0; 12], (at / 512 - 63).to_be_bytes().to_vec(), (place / 512).to_be_bytes().to_vec()].concat();
            recs.push((0x33, [num(20 + k as u64), var(format!("Disk1-0{k}").as_bytes()), fixed, num(len / 512), num(comp), num(disk)].concat()));
        }
        for (i, (kind, body)) in recs.iter().enumerate() {
            let r = c + 512 + i * 128;
            d[r..r + 4].copy_from_slice(b"VBLK");
            d[r + 0x0E..r + 0x10].copy_from_slice(&1u16.to_be_bytes());
            d[r + 0x13] = *kind;
            d[r + 0x18..r + 0x18 + body.len()].copy_from_slice(body);
        }
        d
    }
}
