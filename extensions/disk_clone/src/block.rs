//! What every source and target is to the rest: a physical disk, a virtual disk file, memory.

use std::io;
use std::ops::Range;

pub trait Disk: Send {
    /// In bytes, a multiple of `sector`.
    fn size(&self) -> u64;
    /// Logical sector: what reads and writes are aligned to, in place and length.
    fn sector(&self) -> u32;
    /// Physical sector, at least the logical one.
    fn physical(&self) -> u32 {
        self.sector()
    }
    /// Fills `buf`, or fails; a failed read says nothing of its parts.
    fn read(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write(&mut self, at: u64, buf: &[u8]) -> io::Result<()>;
    /// Everything written is on the medium after it.
    fn flush(&mut self) -> io::Result<()>;
    /// The stretches that hold anything, in order; the rest reads as zeros. None: not known.
    fn stored(&self) -> Option<Vec<Range<u64>>> {
        None
    }
}

/// `at` and `len` must be on sectors of `d` and inside it.
pub fn check(d: &(impl Disk + ?Sized), at: u64, len: usize) -> io::Result<()> {
    let s = d.sector() as u64;
    if !at.is_multiple_of(s) || !(len as u64).is_multiple_of(s) || at.checked_add(len as u64).is_none_or(|end| end > d.size()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{len} bytes at {at}")));
    }
    Ok(())
}

/// A disk in memory, for tests.
#[cfg(test)]
pub struct Mem {
    pub data: Vec<u8>,
    pub sector: u32,
}

#[cfg(test)]
impl Mem {
    pub fn new(size: u64, sector: u32) -> Mem {
        Mem { data: vec![0; size as usize], sector }
    }
}

#[cfg(test)]
impl Disk for Mem {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }
    fn sector(&self) -> u32 {
        self.sector
    }
    fn read(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        buf.copy_from_slice(&self.data[at as usize..][..buf.len()]);
        Ok(())
    }
    fn write(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        self.data[at as usize..][..buf.len()].copy_from_slice(buf);
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
