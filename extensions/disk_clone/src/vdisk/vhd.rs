//! VHD: a footer of 512 bytes at the end. Fixed: the disk before it. Dynamic: a copy of the footer at the
//! start, a header with the block table's place, and before each block a bitmap of its sectors. Big-endian.

use super::raw::{be32, be64, set, Raw};
use super::sparse::{Map, Sparse, Table};
use super::Why;
use crate::block::{check, Disk};
use std::io;

const FIXED: u32 = 2;
const DYNAMIC: u32 = 3;
const DIFFERENCING: u32 = 4;
const BLOCK: u32 = 2 << 20;
/// 2000-01-01, what its times count from.
const EPOCH: u64 = 946_684_800;

pub(super) fn open(mut f: Raw) -> io::Result<Box<dyn Disk>> {
    let len = f.len();
    if len < 1024 {
        return Err(Why::Damaged.into());
    }
    let mut foot = f.read_vec(len - 512, 512)?;
    // A dynamic disk has a copy, for when a crash took the one at the end.
    let at_end = valid(&foot, b"conectix", 64);
    if !at_end {
        foot = f.read_vec(0, 512)?;
        if !valid(&foot, b"conectix", 64) {
            return Err(Why::Damaged.into());
        }
    }
    let (size, kind) = (be64(&foot, 48), be32(&foot, 60));
    if size == 0 || !size.is_multiple_of(512) {
        return Err(Why::Damaged.into());
    }
    if f.write && foot[84] != 0 {
        return Err(Why::Suspended.into());
    }
    match kind {
        FIXED if at_end && size <= len - 512 => return Ok(Box::new(Flat { f, size })),
        FIXED => return Err(Why::Damaged.into()),
        DYNAMIC => {}
        DIFFERENCING => return Err(Why::Parent.into()),
        _ => return Err(Why::Variant.into()),
    }
    let h = f.read_vec(be64(&foot, 16), 1024)?;
    if !valid(&h, b"cxsparse", 36) {
        return Err(Why::Damaged.into());
    }
    let (table, entries, block) = (be64(&h, 16), be32(&h, 28) as u64, be32(&h, 32) as u64);
    let blocks = size.div_ceil(block.max(1));
    if !block.is_power_of_two() || block < 4096 || entries < blocks {
        return Err(Why::Damaged.into());
    }
    let bat = f.read_vec(table, usize::try_from(blocks * 4).map_err(|_| Why::Damaged)?)?;
    let at = bat.as_chunks::<4>().0.iter().map(|e| u32::from_be_bytes(*e)).map(|v| if v == u32::MAX { 0 } else { v }).collect();
    let end = if at_end { len - 512 } else { len };
    let map = Map { size, sector: 512, physical: 512, block, at, unit: 512, lead: lead(block), end };
    Ok(Box::new(Sparse::new(f, map, Bat { table, foot })?))
}

pub(super) fn create(mut f: Raw, size: u64, dynamic: bool) -> io::Result<Box<dyn Disk>> {
    let mut foot = vec![0; 512];
    set(&mut foot, 0, b"conectix");
    // A bit that is always set, then version 1.0.
    set(&mut foot, 8, &2u32.to_be_bytes());
    set(&mut foot, 12, &0x1_0000u32.to_be_bytes());
    set(&mut foot, 16, &if dynamic { 512 } else { u64::MAX }.to_be_bytes());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    set(&mut foot, 24, &(now.saturating_sub(EPOCH) as u32).to_be_bytes());
    set(&mut foot, 28, b"slpy");
    set(&mut foot, 32, &0x1_0000u32.to_be_bytes());
    set(&mut foot, 36, b"Wi2k");
    set(&mut foot, 40, &size.to_be_bytes());
    set(&mut foot, 48, &size.to_be_bytes());
    set(&mut foot, 56, &geometry(size / 512));
    set(&mut foot, 60, &if dynamic { DYNAMIC } else { FIXED }.to_be_bytes());
    set(&mut foot, 68, &super::new_guid());
    seal(&mut foot, 64);
    if !dynamic {
        f.set_len(size)?;
        f.put(size, &foot)?;
        f.sync()?;
        return Ok(Box::new(Flat { f, size }));
    }
    let blocks = size.div_ceil(BLOCK as u64);
    let mut h = vec![0; 1024];
    set(&mut h, 0, b"cxsparse");
    set(&mut h, 8, &u64::MAX.to_be_bytes());
    set(&mut h, 16, &1536u64.to_be_bytes());
    set(&mut h, 24, &0x1_0000u32.to_be_bytes());
    set(&mut h, 28, &(blocks as u32).to_be_bytes());
    set(&mut h, 32, &BLOCK.to_be_bytes());
    seal(&mut h, 36);
    let end = 1536 + (blocks * 4).next_multiple_of(512);
    f.put(0, &foot)?;
    f.put(512, &h)?;
    f.put(1536, &vec![0xFF; end as usize - 1536])?;
    f.put(end, &foot)?;
    f.sync()?;
    let map = Map { size, sector: 512, physical: 512, block: BLOCK as u64, at: vec![0; blocks as usize], unit: 512, lead: lead(BLOCK as u64), end };
    Ok(Box::new(Sparse::new(f, map, Bat { table: 1536, foot })?))
}

struct Bat {
    table: u64,
    foot: Vec<u8>,
}

impl Table for Bat {
    fn places(&self, i: usize) -> [Option<u64>; 2] {
        [Some(self.table + i as u64 * 4), None]
    }
    fn entry(&self, v: u32, out: &mut Vec<u8>) {
        out.extend_from_slice(&v.to_be_bytes());
    }
    fn touch(&mut self, _: &mut Raw) -> io::Result<()> {
        Ok(())
    }
    fn finish(&mut self, f: &mut Raw, end: u64) -> io::Result<()> {
        f.put(end, &self.foot)
    }
}

/// The disk, then the footer.
struct Flat {
    f: Raw,
    size: u64,
}

impl Disk for Flat {
    fn size(&self) -> u64 {
        self.size
    }
    fn sector(&self) -> u32 {
        512
    }
    fn read(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        self.f.read(at, buf)
    }
    fn write(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        if !self.f.write {
            return Err(Why::ReadOnly.into());
        }
        self.f.put(at, buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.f.write { self.f.sync() } else { Ok(()) }
    }
}

/// Size of the bitmap before a block: a bit for each sector, in whole sectors.
fn lead(block: u64) -> u64 {
    (block / 512).div_ceil(8).next_multiple_of(512)
}

/// The complement of the sum of all bytes, those of the checksum left out.
fn sum(b: &[u8], at: usize) -> u32 {
    !b.iter().enumerate().filter(|(i, _)| !(at..at + 4).contains(i)).fold(0u32, |s, (_, &x)| s.wrapping_add(x as u32))
}

fn seal(b: &mut [u8], at: usize) {
    let s = sum(b, at);
    set(b, at, &s.to_be_bytes());
}

fn valid(b: &[u8], magic: &[u8], at: usize) -> bool {
    b.starts_with(magic) && be32(b, at) == sum(b, at)
}

/// Cylinders, heads and sectors per track as the format's own rule gives them.
fn geometry(sectors: u64) -> [u8; 4] {
    let n = sectors.min(65535 * 16 * 255) as u32;
    let (mut track, mut heads, mut tracks);
    if n >= 65535 * 16 * 63 {
        (track, heads, tracks) = (255, 16, n / 255);
    } else {
        (track, tracks) = (17, n / 17);
        heads = tracks.div_ceil(1024).max(4);
        if tracks >= heads * 1024 || heads > 16 {
            (track, heads, tracks) = (31, 16, n / 31);
        }
        if tracks >= heads * 1024 {
            (track, heads, tracks) = (63, 16, n / 63);
        }
    }
    let c = ((tracks / heads) as u16).to_be_bytes();
    [c[0], c[1], heads as u8, track as u8]
}
