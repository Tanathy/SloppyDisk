//! The file a virtual disk is in, by offset, with fields read out of byte slices.

use super::Why;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub(super) struct Raw {
    f: File,
    len: u64,
    pub write: bool,
    /// What a VHDX log says of the file, for one opened for reading: laid over the reads, in order.
    patches: Vec<Patch>,
}

pub(super) struct Patch {
    pub at: u64,
    pub len: u64,
    /// None: zeros.
    pub data: Option<Vec<u8>>,
}

impl Raw {
    pub fn open(path: &Path, write: bool) -> io::Result<Raw> {
        let mut o = OpenOptions::new();
        o.read(true).write(write);
        share(&mut o);
        let f = o.open(path)?;
        let len = f.metadata()?.len();
        Ok(Raw { f, len, write, patches: Vec::new() })
    }

    pub fn create(path: &Path) -> io::Result<Raw> {
        let mut o = OpenOptions::new();
        o.read(true).write(true).create_new(true);
        share(&mut o);
        Ok(Raw { f: o.open(path)?, len: 0, write: true, patches: Vec::new() })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn read(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = at + buf.len() as u64;
        if end > self.len {
            return Err(Why::Damaged.into());
        }
        self.f.seek(SeekFrom::Start(at))?;
        if self.patches.is_empty() {
            return self.f.read_exact(buf);
        }
        // The log can reach past the end of the file as it is.
        let mut n = 0;
        while n < buf.len() {
            match self.f.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        buf[n..].fill(0);
        for p in &self.patches {
            let (a, b) = (p.at.max(at), (p.at + p.len).min(end));
            if a < b {
                let out = &mut buf[(a - at) as usize..(b - at) as usize];
                match &p.data {
                    Some(d) => out.copy_from_slice(&d[(a - p.at) as usize..(b - p.at) as usize]),
                    None => out.fill(0),
                }
            }
        }
        Ok(())
    }

    pub fn read_vec(&mut self, at: u64, n: usize) -> io::Result<Vec<u8>> {
        // Checked before the memory is taken: `n` comes from the file.
        if at.checked_add(n as u64).is_none_or(|e| e > self.len) {
            return Err(Why::Damaged.into());
        }
        let mut b = vec![0; n];
        self.read(at, &mut b)?;
        Ok(b)
    }

    pub fn read_up_to(&mut self, at: u64, n: u64) -> io::Result<Vec<u8>> {
        self.read_vec(at, n.min(self.len.saturating_sub(at)) as usize)
    }

    pub fn put(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
        self.f.seek(SeekFrom::Start(at))?;
        self.f.write_all(buf)?;
        self.len = self.len.max(at + buf.len() as u64);
        Ok(())
    }

    pub fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.f.set_len(len)?;
        self.len = len;
        Ok(())
    }

    pub fn sync(&mut self) -> io::Result<()> {
        self.f.sync_data()
    }

    /// Applies the log: to the file when it may be written, else to what is read of it.
    pub fn replay(&mut self, patches: Vec<Patch>, len: u64) -> io::Result<()> {
        let len = patches.iter().map(|p| p.at + p.len).fold(len, u64::max).max(self.len);
        if !self.write {
            self.patches = patches;
            self.len = len;
            return Ok(());
        }
        if len > self.len {
            self.set_len(len)?;
        }
        for p in patches {
            match p.data {
                Some(d) => self.put(p.at, &d)?,
                None => {
                    let zeros = vec![0; p.len.min(1 << 20) as usize];
                    let mut at = p.at;
                    while at < p.at + p.len {
                        let n = (p.at + p.len - at).min(zeros.len() as u64);
                        self.put(at, &zeros[..n as usize])?;
                        at += n;
                    }
                }
            }
        }
        self.sync()
    }
}

/// Nobody else writes the file meanwhile, such as the virtual machine it belongs to.
fn share(_o: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        _o.share_mode(FILE_SHARE_READ);
    }
}

pub(super) fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
pub(super) fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}
pub(super) fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
pub(super) fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
pub(super) fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
pub(super) fn set(b: &mut [u8], o: usize, v: &[u8]) {
    b[o..o + v.len()].copy_from_slice(v);
}
