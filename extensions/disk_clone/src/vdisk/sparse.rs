//! What the formats share: a disk in blocks of one size, each somewhere in the file or not in it at all
//! (zeros), found by a table. A block is taken into the file, at its end, when something other than zeros is
//! written to it. The table is written by `flush`, after the data it points to: a crash between the two
//! loses the new blocks, and leaves the disk as it was before them.

use super::raw::Raw;
use super::Why;
use crate::block::{check, Disk};
use std::io;
use std::ops::Range;

/// The file grows by at least this much at a time; `flush` cuts off what was not used.
const GROW: u64 = 64 << 20;
/// Data starts on this in the file, for disks with 4 KiB sectors.
const ALIGN: u64 = 4096;

/// A format's own part.
pub(super) trait Table: Send {
    /// Where entry `i` is in the file; the second is a copy, if the format keeps one.
    fn places(&self, i: usize) -> [Option<u64>; 2];
    /// An entry as the file has it.
    fn entry(&self, v: u32, out: &mut Vec<u8>);
    /// Before the first change.
    fn touch(&mut self, f: &mut Raw) -> io::Result<()>;
    /// The file ends at `end`: whatever has to follow it.
    fn finish(&mut self, _f: &mut Raw, _end: u64) -> io::Result<()> {
        Ok(())
    }
}

/// Where the blocks are.
pub(super) struct Map {
    pub size: u64,
    pub sector: u32,
    pub physical: u32,
    pub block: u64,
    /// Block i starts at `at[i] * unit` in the file; 0: not in it.
    pub at: Vec<u32>,
    pub unit: u64,
    /// Bytes before a block's data: a bitmap of its 512-byte sectors ever written, most significant bit
    /// first. 0: none.
    pub lead: u64,
    /// Where the next block goes; what is behind it can be cut off.
    pub end: u64,
}

pub(super) struct Sparse<T: Table> {
    pub f: Raw,
    map: Map,
    table: T,
    /// Entries changed since the last flush.
    dirty: Vec<u32>,
    touched: bool,
    /// The bitmap last read, None: all set.
    bits: Option<(usize, Option<Vec<u8>>)>,
}

impl<T: Table> Sparse<T> {
    /// Refuses a table that leads out of the file.
    pub fn new(f: Raw, map: Map, table: T) -> io::Result<Sparse<T>> {
        for (i, &v) in map.at.iter().enumerate().filter(|x| *x.1 != 0) {
            let data = (map.size - i as u64 * map.block).min(map.block);
            if v as u64 * map.unit + map.lead + data > f.len() {
                return Err(Why::Damaged.into());
            }
        }
        Ok(Sparse { f, map, table, dirty: Vec::new(), touched: false, bits: None })
    }

    pub fn get(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let (i, off, n) = self.part(at + done as u64, buf.len() - done);
            let out = &mut buf[done..done + n];
            match self.map.at[i] {
                0 => out.fill(0),
                v => {
                    let base = v as u64 * self.map.unit;
                    self.f.read(base + self.map.lead + off, out)?;
                    if self.map.lead > 0 {
                        self.load_bits(i, base)?;
                        // A sector never written holds zeros; one that does not is told two ways.
                        if let Some((_, Some(bits))) = &self.bits {
                            let first = (off / 512) as usize;
                            if out.chunks(512).enumerate().any(|(j, s)| !bit(bits, first + j) && !zero(s)) {
                                return Err(Why::Damaged.into());
                            }
                        }
                    }
                }
            }
            done += n;
        }
        Ok(())
    }

    pub fn put(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
        if !self.f.write {
            return Err(Why::ReadOnly.into());
        }
        let mut done = 0;
        while done < buf.len() {
            let (i, off, n) = self.part(at + done as u64, buf.len() - done);
            let data = &buf[done..done + n];
            done += n;
            if self.map.at[i] == 0 && zero(data) {
                continue;
            }
            if !self.touched {
                self.table.touch(&mut self.f)?;
                self.touched = true;
            }
            if self.map.at[i] == 0 {
                self.take(i)?;
            }
            let base = self.map.at[i] as u64 * self.map.unit;
            self.f.put(base + self.map.lead + off, data)?;
            if self.map.lead > 0 {
                self.load_bits(i, base)?;
                if let Some((_, Some(bits))) = &mut self.bits {
                    let first = (off / 512) as usize;
                    for j in first..first + n / 512 {
                        bits[j / 8] |= 0x80 >> (j % 8);
                    }
                    self.f.put(base, bits)?;
                }
            }
        }
        Ok(())
    }

    /// Block, offset in it, and how much of `len` is in it.
    fn part(&self, at: u64, len: usize) -> (usize, u64, usize) {
        let off = at % self.map.block;
        ((at / self.map.block) as usize, off, (self.map.block - off).min(len as u64) as usize)
    }

    /// Gives block `i` a place, holding zeros.
    fn take(&mut self, i: usize) -> io::Result<()> {
        let m = &mut self.map;
        let base = (m.end + m.lead).next_multiple_of(m.unit.max(ALIGN)) - m.lead;
        let v = u32::try_from(base / m.unit).ok().filter(|&v| v != u32::MAX).ok_or(Why::Size)?;
        let end = base + m.lead + m.block;
        if end > self.f.len() {
            // Growing gives zeros, what is there already may be anything.
            if self.f.len() > m.end {
                self.f.set_len(m.end)?;
            }
            self.f.set_len(end.max(m.end + GROW))?;
        }
        if m.lead > 0 {
            self.f.put(base, &vec![0xFF; m.lead as usize])?;
            self.bits = Some((i, None));
        }
        m.at[i] = v;
        m.end = end;
        self.dirty.push(i as u32);
        Ok(())
    }

    fn load_bits(&mut self, i: usize, base: u64) -> io::Result<()> {
        if self.bits.as_ref().is_none_or(|b| b.0 != i) {
            let b = self.f.read_vec(base, self.map.lead as usize)?;
            let used = (self.map.block / 512) as usize;
            let all = b[..used / 8].iter().all(|&x| x == 0xFF) && (used / 8 * 8..used).all(|j| bit(&b, j));
            self.bits = Some((i, (!all).then_some(b)));
        }
        Ok(())
    }

    pub fn save(&mut self) -> io::Result<()> {
        if !self.touched {
            return Ok(());
        }
        self.f.sync()?;
        if self.dirty.is_empty() {
            return Ok(());
        }
        if self.f.len() > self.map.end {
            self.f.set_len(self.map.end)?;
        }
        self.table.finish(&mut self.f, self.map.end)?;
        self.dirty.sort_unstable();
        let mut i = 0;
        while i < self.dirty.len() {
            let start = self.table.places(self.dirty[i] as usize);
            let mut buf = Vec::new();
            // As far as the entries follow each other in the file too.
            while let Some(&e) = self.dirty.get(i) {
                let next = start.map(|p| p.map(|p| p + buf.len() as u64));
                if self.table.places(e as usize) != next || buf.len() >= 1 << 20 {
                    break;
                }
                self.table.entry(self.map.at[e as usize], &mut buf);
                i += 1;
            }
            for at in start.into_iter().flatten() {
                self.f.put(at, &buf)?;
            }
        }
        self.f.sync()?;
        self.dirty.clear();
        Ok(())
    }

    /// The stretches in the file, in order, moved by `shift`.
    pub fn held(&self, shift: u64, out: &mut Vec<Range<u64>>) {
        for (i, _) in self.map.at.iter().enumerate().filter(|x| *x.1 != 0) {
            let a = i as u64 * self.map.block;
            push(out, shift + a..shift + (a + self.map.block).min(self.map.size));
        }
    }
}

/// Appends, one with the last if they touch.
pub(super) fn push(out: &mut Vec<Range<u64>>, r: Range<u64>) {
    match out.last_mut() {
        Some(l) if l.end == r.start => l.end = r.end,
        _ => out.push(r),
    }
}

impl<T: Table> Disk for Sparse<T> {
    fn size(&self) -> u64 {
        self.map.size
    }
    fn sector(&self) -> u32 {
        self.map.sector
    }
    fn physical(&self) -> u32 {
        self.map.physical
    }
    fn read(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        self.get(at, buf)
    }
    fn write(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        self.put(at, buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.save()
    }
    fn stored(&self) -> Option<Vec<Range<u64>>> {
        let mut v = Vec::new();
        self.held(0, &mut v);
        Some(v)
    }
}

impl<T: Table> Drop for Sparse<T> {
    fn drop(&mut self) {
        let _ = self.save();
    }
}

fn bit(b: &[u8], i: usize) -> bool {
    b[i / 8] & (0x80 >> (i % 8)) != 0
}

fn zero(b: &[u8]) -> bool {
    b.iter().all(|&x| x == 0)
}
