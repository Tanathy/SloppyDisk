//! VHDX: two headers and two region tables in the first MiB; the regions are the log, the block table and
//! the metadata (block, disk and sector size). Everything on whole MiBs, little-endian, with CRC-32C.
//!
//! A file not closed properly has a log, which has to be applied before anything else is believed.

use super::raw::{le16, le32, le64, set, Patch, Raw};
use super::sparse::{Map, Sparse, Table};
use super::Why;
use crate::block::Disk;
use std::io;

const MIB: u64 = 1 << 20;
const HEADERS: [u64; 2] = [64 << 10, 128 << 10];
const REGIONS: [u64; 2] = [192 << 10, 256 << 10];
/// Entries of the table when a new disk's block size is chosen, at most.
const ENTRIES: u64 = 1 << 20;
const MAX_LOG: u64 = 256 << 20;
/// The states of a block that is in the file, whole.
const PRESENT: u64 = 6;

const BAT: [u8; 16] = guid(0x2DC27766, 0xF623, 0x4200, 0x9D64115E9BFD4A08);
const METADATA: [u8; 16] = guid(0x8B7CA206, 0x4790, 0x4B9A, 0xB8FE575F050F886E);
const PARAMETERS: [u8; 16] = guid(0xCAA16737, 0xFA36, 0x4D43, 0xB3B633F0AA44E76B);
const SIZE: [u8; 16] = guid(0x2FA54224, 0xCD1B, 0x4876, 0xB2115DBED83BF4B8);
const DISK_ID: [u8; 16] = guid(0xBECA12AB, 0xB2E6, 0x4523, 0x93EFC309E000C746);
const LOGICAL: [u8; 16] = guid(0x8141BF1D, 0xA96F, 0x4709, 0xBA47F233A8FAAB5F);
const PHYSICAL: [u8; 16] = guid(0xCDA348C7, 0x445D, 0x4471, 0x9CC9E9885251C556);
const PARENT: [u8; 16] = guid(0xA8D35F2D, 0xB30B, 0x454D, 0xABF7D3D84834AB0C);

/// The first three fields are little-endian, the rest are bytes in order.
const fn guid(a: u32, b: u16, c: u16, d: u64) -> [u8; 16] {
    let (a, b, c, d) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes(), d.to_be_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}

pub(super) fn open(mut f: Raw) -> io::Result<Box<dyn Disk>> {
    let mut head = Header::read(&mut f)?;
    if head.raw[48..64] != [0; 16] {
        let (patches, len) = replay(&mut f, &head.raw)?;
        f.replay(patches, len)?;
        if f.write {
            head.raw[48..64].fill(0);
            head.save(&mut f)?;
        }
    }
    let (bat, meta) = regions(&mut f)?;
    let m = f.read_vec(meta.0, meta.1 as usize)?;
    let Info { size, block, sector, physical } = info(&m)?;
    let per = (sector as u64) << 23 >> block.trailing_zeros();
    let blocks = size.div_ceil(block);
    let t = f.read_vec(bat.0, bat.1 as usize)?;
    if place(blocks - 1, per) * 8 + 8 > t.len() as u64 {
        return Err(Why::Damaged.into());
    }
    let mut at = Vec::with_capacity(blocks as usize);
    for i in 0..blocks {
        let e = le64(&t, place(i, per) as usize * 8);
        at.push(match e & 7 {
            PRESENT => u32::try_from(e >> 20).ok().filter(|&v| v != 0).ok_or(Why::Damaged)?,
            // Never written, or given up: zeros are one of the allowed answers.
            0..=3 => 0,
            _ => return Err(Why::Damaged.into()),
        });
    }
    let end = f.len().next_multiple_of(MIB);
    let map = Map { size, sector, physical, block, at, unit: MIB, lead: 0, end };
    Ok(Box::new(Sparse::new(f, map, Bat { table: bat.0, per, head })?))
}

pub(super) fn create(mut f: Raw, size: u64, sector: u32, dynamic: bool) -> io::Result<Box<dyn Disk>> {
    let block = size.div_ceil(ENTRIES).next_power_of_two().max(MIB);
    let per = (sector as u64) << 23 >> block.trailing_zeros();
    let blocks = size.div_ceil(block);
    let (log, meta, bat) = (MIB, 2 * MIB, 3 * MIB);
    let bat_len = (place(blocks - 1, per) * 8 + 8).next_multiple_of(MIB);
    let data = bat + bat_len;
    let at: Vec<u32> = (0..blocks).map(|i| if dynamic { 0 } else { ((data + i * block) / MIB) as u32 }).collect();
    let end = if dynamic { data } else { data + blocks * block };
    f.set_len(end)?;

    let mut id = b"vhdxfile".to_vec();
    id.extend("Sloppy Disk".encode_utf16().flat_map(u16::to_le_bytes));
    f.put(0, &id)?;

    let mut r = vec![0; 64 << 10];
    set(&mut r, 0, b"regi");
    set(&mut r, 8, &2u32.to_le_bytes());
    for (o, id, at, len) in [(16, BAT, bat, bat_len), (48, METADATA, meta, MIB)] {
        set(&mut r, o, &id);
        set(&mut r, o + 16, &at.to_le_bytes());
        set(&mut r, o + 24, &(len as u32).to_le_bytes());
        set(&mut r, o + 28, &1u32.to_le_bytes());
    }
    seal(&mut r);
    for at in REGIONS {
        f.put(at, &r)?;
    }

    let items: [([u8; 16], u32, Vec<u8>); 5] = [
        // The blocks of a fixed disk stay in the file.
        (PARAMETERS, 4, [(block as u32).to_le_bytes(), (!dynamic as u32).to_le_bytes()].concat()),
        (SIZE, 6, size.to_le_bytes().to_vec()),
        (DISK_ID, 6, super::new_guid().to_vec()),
        (LOGICAL, 6, sector.to_le_bytes().to_vec()),
        (PHYSICAL, 6, 4096u32.to_le_bytes().to_vec()),
    ];
    let mut m = vec![0; 65 << 10];
    set(&mut m, 0, b"metadata");
    set(&mut m, 10, &(items.len() as u16).to_le_bytes());
    let mut to = 64 << 10;
    for (i, (id, flags, v)) in items.iter().enumerate() {
        let o = 32 + i * 32;
        set(&mut m, o, id);
        set(&mut m, o + 16, &(to as u32).to_le_bytes());
        set(&mut m, o + 20, &(v.len() as u32).to_le_bytes());
        set(&mut m, o + 24, &flags.to_le_bytes());
        set(&mut m, to, v);
        to += v.len();
    }
    f.put(meta, &m)?;

    if !dynamic {
        let mut t = vec![0; bat_len as usize];
        for (i, &v) in at.iter().enumerate() {
            set(&mut t, place(i as u64, per) as usize * 8, &entry(v));
        }
        f.put(bat, &t)?;
    }

    let mut h = vec![0; 4096];
    set(&mut h, 0, b"head");
    set(&mut h, 16, &super::new_guid());
    set(&mut h, 32, &super::new_guid());
    set(&mut h, 66, &1u16.to_le_bytes());
    set(&mut h, 68, &(MIB as u32).to_le_bytes());
    set(&mut h, 72, &log.to_le_bytes());
    let mut head = Header { raw: h, slot: 1 };
    head.save(&mut f)?;
    f.sync()?;
    let map = Map { size, sector, physical: 4096, block, at, unit: MIB, lead: 0, end };
    Ok(Box::new(Sparse::new(f, map, Bat { table: bat, per, head })?))
}

/// Entry of block `i`: after every `per` blocks there is one of a sector bitmap, used by differencing disks.
fn place(i: u64, per: u64) -> u64 {
    i + i / per
}

fn entry(v: u32) -> [u8; 8] {
    ((v as u64) << 20 | PRESENT).to_le_bytes()
}

struct Bat {
    table: u64,
    per: u64,
    head: Header,
}

impl Table for Bat {
    fn places(&self, i: usize) -> [Option<u64>; 2] {
        [Some(self.table + place(i as u64, self.per) * 8), None]
    }
    fn entry(&self, v: u32, out: &mut Vec<u8>) {
        out.extend_from_slice(&entry(v));
    }
    fn touch(&mut self, f: &mut Raw) -> io::Result<()> {
        self.head.raw[16..32].copy_from_slice(&super::new_guid());
        self.head.raw[32..48].copy_from_slice(&super::new_guid());
        self.head.save(f)
    }
}

/// The header in force, and which of the two it is.
struct Header {
    raw: Vec<u8>,
    slot: usize,
}

impl Header {
    fn read(f: &mut Raw) -> io::Result<Header> {
        let mut best: Option<Header> = None;
        for (slot, at) in HEADERS.into_iter().enumerate() {
            let raw = f.read_vec(at, 4096)?;
            if raw.starts_with(b"head") && sound(&raw) && best.as_ref().is_none_or(|b| le64(&b.raw, 8) < le64(&raw, 8)) {
                best = Some(Header { raw, slot });
            }
        }
        let h = best.ok_or(Why::Damaged)?;
        if le16(&h.raw, 66) != 1 {
            return Err(Why::Variant.into());
        }
        Ok(h)
    }

    /// Over the one not in force, twice: whichever write breaks, one is whole.
    fn save(&mut self, f: &mut Raw) -> io::Result<()> {
        for _ in 0..2 {
            let n = le64(&self.raw, 8) + 1;
            set(&mut self.raw, 8, &n.to_le_bytes());
            seal(&mut self.raw);
            self.slot = 1 - self.slot;
            f.put(HEADERS[self.slot], &self.raw)?;
            f.sync()?;
        }
        Ok(())
    }
}

/// Place and length of the block table and of the metadata.
fn regions(f: &mut Raw) -> io::Result<((u64, u64), (u64, u64))> {
    let mut r = Vec::new();
    for at in REGIONS {
        r = f.read_vec(at, 64 << 10)?;
        if r.starts_with(b"regi") && sound(&r) {
            break;
        }
        r.clear();
    }
    if r.is_empty() || le32(&r, 8) > 2047 {
        return Err(Why::Damaged.into());
    }
    let (mut bat, mut meta) = (None, None);
    for e in r[16..].as_chunks::<32>().0.iter().take(le32(&r, 8) as usize) {
        let at = Some((le64(e, 16), le32(e, 24) as u64));
        if e[..16] == BAT {
            bat = at;
        } else if e[..16] == METADATA {
            meta = at;
        } else if le32(e, 28) & 1 != 0 {
            return Err(Why::Variant.into());
        }
    }
    bat.zip(meta).ok_or(Why::Damaged.into())
}

struct Info {
    size: u64,
    block: u64,
    sector: u32,
    physical: u32,
}

fn info(m: &[u8]) -> io::Result<Info> {
    if m.len() < 64 << 10 || !m.starts_with(b"metadata") || le16(m, 10) > 2047 {
        return Err(Why::Damaged.into());
    }
    let mut found = [None; 4];
    for e in m[32..].as_chunks::<32>().0.iter().take(le16(m, 10) as usize) {
        let id: [u8; 16] = e[..16].try_into().unwrap();
        let (at, len) = (le32(e, 16) as usize, le32(e, 20) as usize);
        let i = match id {
            PARAMETERS => 0,
            SIZE => 1,
            LOGICAL => 2,
            PHYSICAL => 3,
            PARENT => return Err(Why::Parent.into()),
            DISK_ID => continue,
            _ if le32(e, 24) & 4 != 0 => return Err(Why::Variant.into()),
            _ => continue,
        };
        found[i] = m.get(at..at + len).filter(|v| v.len() >= [8, 8, 4, 4][i]);
    }
    let [Some(p), Some(size), Some(sector), Some(physical)] = found else { return Err(Why::Damaged.into()) };
    if le32(p, 4) & 2 != 0 {
        return Err(Why::Parent.into());
    }
    let i = Info { size: le64(size, 0), block: le32(p, 0) as u64, sector: le32(sector, 0), physical: le32(physical, 0) };
    let ok = i.block.is_power_of_two()
        && (MIB..=256 * MIB).contains(&i.block)
        && [512, 4096].contains(&i.sector)
        && [512, 4096].contains(&i.physical)
        && (1..=64 << 40).contains(&i.size)
        && i.size.is_multiple_of(i.sector as u64);
    if ok { Ok(i) } else { Err(Why::Damaged.into()) }
}

/// An entry of the log that is whole.
struct Logged {
    seq: u64,
    /// Where the oldest entry still needed starts.
    tail: u64,
    len: u64,
    raw: Vec<u8>,
}

/// What the newest complete run of log entries writes, in order, and how long the file is after it.
fn replay(f: &mut Raw, head: &[u8]) -> io::Result<(Vec<Patch>, u64)> {
    let (len, at) = (le32(head, 68) as u64, le64(head, 72));
    if le16(head, 64) != 0 {
        return Err(Why::Variant.into());
    }
    if len == 0 || !len.is_multiple_of(MIB) || len > MAX_LOG {
        return Err(Why::Damaged.into());
    }
    let log = f.read_vec(at, len as usize)?;
    let entries: Vec<Option<Logged>> = (0..len).step_by(4096).map(|o| logged(&log, o, &head[48..64])).collect();
    let mut best: Option<Vec<&Logged>> = None;
    for start in 0..entries.len() {
        let (mut run, mut o, mut places) = (Vec::<&Logged>::new(), start as u64 * 4096, Vec::new());
        while let Some(e) = &entries[(o / 4096) as usize] {
            if run.last().is_some_and(|l| e.seq != l.seq + 1) {
                break;
            }
            places.push(o);
            run.push(e);
            o = (o + e.len) % len;
        }
        let Some(last) = run.last() else { continue };
        if best.as_ref().is_some_and(|b| b.last().unwrap().seq >= last.seq) {
            continue;
        }
        if let Some(first) = places.iter().position(|&p| p == last.tail) {
            best = Some(run.split_off(first));
        }
    }
    let run = best.ok_or(Why::Damaged)?;
    let last = &run.last().unwrap().raw;
    if le64(last, 48) > f.len() {
        return Err(Why::Damaged.into());
    }
    let mut out = Vec::new();
    for e in &run {
        let n = le32(&e.raw, 24) as usize;
        let mut data = e.raw[desc_len(n)..].as_chunks::<4096>().0.iter();
        for d in e.raw[64..64 + n * 32].as_chunks::<32>().0 {
            let at = le64(d, 16);
            if d.starts_with(b"zero") {
                out.push(Patch { at, len: le64(d, 8), data: None });
            } else {
                // The sector's own marks stand in for its first 8 and last 4 bytes.
                let mut s = data.next().ok_or(Why::Damaged)?.to_vec();
                s[..8].copy_from_slice(&d[8..16]);
                s[4092..].copy_from_slice(&d[4..8]);
                out.push(Patch { at, len: 4096, data: Some(s) });
            }
        }
    }
    Ok((out, le64(last, 56)))
}

/// The entry at `o` of the log, a ring, if all of it is as it was written.
fn logged(log: &[u8], o: u64, id: &[u8]) -> Option<Logged> {
    let h = &log[o as usize..];
    let (len, seq, n) = (le32(h, 8) as u64, le64(h, 16), le32(h, 24) as usize);
    if !h.starts_with(b"loge") || h[32..48] != *id || seq == 0 || len == 0 || len > log.len() as u64 || !len.is_multiple_of(4096) {
        return None;
    }
    if n > len as usize / 32 || desc_len(n) > len as usize {
        return None;
    }
    let first = (len as usize).min(h.len());
    let raw = [&h[..first], &log[..len as usize - first]].concat();
    if !sound(&raw) {
        return None;
    }
    let mut data = raw[desc_len(n)..].as_chunks::<4096>().0.iter();
    for d in raw[64..64 + n * 32].as_chunks::<32>().0 {
        let ok = le64(d, 24) == seq
            && le64(d, 16).is_multiple_of(4096)
            && match &d[..4] {
                b"zero" => le64(d, 8).is_multiple_of(4096) && le64(d, 16).checked_add(le64(d, 8)).is_some_and(|e| e < 1 << 60),
                b"desc" => le64(d, 16) < 1 << 60 && data.next().is_some_and(|s| s.starts_with(b"data") && le32(s, 4) == (seq >> 32) as u32 && le32(s, 4092) == seq as u32),
                _ => false,
            };
        if !ok {
            return None;
        }
    }
    Some(Logged { seq, tail: le32(&raw, 12) as u64, len, raw })
}

/// Header and descriptors of an entry, in whole sectors; the data follows.
fn desc_len(n: usize) -> usize {
    (64 + n * 32).next_multiple_of(4096)
}

/// CRC-32C of everything, its own field at 4 as zeros.
fn sound(b: &[u8]) -> bool {
    le32(b, 4) == sum(b)
}

fn seal(b: &mut [u8]) {
    let s = sum(b);
    set(b, 4, &s.to_le_bytes());
}

fn sum(b: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let (mut t, mut i) = ([0; 256], 0);
        while i < 256 {
            let (mut c, mut k) = (i as u32, 0);
            while k < 8 {
                c = if c & 1 != 0 { c >> 1 ^ 0x82F6_3B78 } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let step = |c: u32, x: &u8| c >> 8 ^ TABLE[(c as u8 ^ x) as usize];
    !b[8..].iter().fold([0; 4].iter().fold(b[..4].iter().fold(!0, step), step), step)
}
