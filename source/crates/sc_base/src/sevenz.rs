//! 7z archives: reading, writing, and taking folders (what is packed together) over as they are.
//! The cipher is the caller's: it opens encrypted streams, or hands in a `Seal`.

use crate::blocks::{Blocks, Pace};
use crate::branch::{self, Bcj2, Cpu, Delta};
use crate::crc::{self, Crc};
use crate::deflate::Inflate;
use crate::zip::filetime;
use crate::{bzip2, lzma, ppmd, zstd};
use std::cell::RefCell;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::time::{SystemTime, UNIX_EPOCH};

const MAGIC: [u8; 6] = [b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c];
/// Behind it stand the packed streams.
const START: u64 = 32;

const COPY: u64 = 0;
const LZMA2: u64 = 0x21;
const LZMA: u64 = 0x03_0101;
const BCJ2: u64 = 0x0303_011b;
const AES: u64 = 0x06f1_0701;

/// The names of the header's parts.
mod id {
    pub const END: u8 = 0;
    pub const HEADER: u8 = 1;
    pub const PROPERTIES: u8 = 2;
    pub const STREAMS: u8 = 4;
    pub const FILES: u8 = 5;
    pub const PACKED: u8 = 6;
    pub const FOLDERS: u8 = 7;
    pub const PARTS: u8 = 8;
    pub const SIZE: u8 = 9;
    pub const CRC: u8 = 10;
    pub const FOLDER: u8 = 11;
    pub const UNPACKED: u8 = 12;
    pub const PART_COUNT: u8 = 13;
    pub const NO_STREAM: u8 = 14;
    pub const NO_DIR: u8 = 15;
    pub const ANTI: u8 = 16;
    pub const NAMES: u8 = 17;
    pub const CREATED: u8 = 18;
    pub const MODIFIED: u8 = 20;
    pub const ATTRIBUTES: u8 = 21;
    pub const PACKED_HEADER: u8 = 23;
}

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged 7z archive")
}

fn unsupported(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("unsupported 7z {what}"))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Deletes the file it names when unpacked over another.
    anti: bool,
    crc: Option<u32>,
    /// Created, accessed, modified, in Windows' count; 0: not known.
    times: [u64; 3],
    pub attributes: Option<u32>,
    /// None for folders and empty files.
    pub folder: Option<usize>,
}

impl Entry {
    pub fn new(name: &str, is_dir: bool, modified: Option<SystemTime>, attributes: u32) -> Entry {
        let to = |t: SystemTime| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_nanos() / 100) as u64 + 116_444_736_000_000_000,
            Err(e) => 116_444_736_000_000_000u64.saturating_sub((e.duration().as_nanos() / 100) as u64),
        };
        Entry { name: name.into(), is_dir, times: [0, 0, modified.map_or(0, to)], attributes: Some(attributes), ..Default::default() }
    }

    pub fn modified(&self) -> Option<SystemTime> {
        filetime(self.times[2])
    }
}

#[derive(Clone, Debug)]
struct Coder {
    id: u64,
    inputs: usize,
    props: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct Folder {
    /// Each has one output.
    coders: Vec<Coder>,
    /// An input, and the output it reads.
    binds: Vec<(usize, usize)>,
    /// The inputs that read a packed stream.
    packed: Vec<usize>,
    /// Of every output.
    sizes: Vec<u64>,
    crc: Option<u32>,
    /// The first of its packed streams.
    first: usize,
    /// Its files, in order.
    pub files: Vec<usize>,
}

impl Folder {
    pub fn encrypted(&self) -> bool {
        self.coders.iter().any(|c| c.id == AES)
    }

    /// The output that none of the coders reads.
    fn main(&self) -> io::Result<usize> {
        (0..self.coders.len()).find(|o| self.binds.iter().all(|b| b.1 != *o)).ok_or_else(bad)
    }
}

/// Opens encrypted streams.
pub trait Opener {
    /// `props`: what the archive says about the cipher.
    fn open<'a>(&self, props: &[u8], packed: Box<dyn Read + 'a>) -> io::Result<Box<dyn Read + 'a>>;
}

/// The cipher on the way out.
pub trait Seal {
    fn props(&self) -> Vec<u8>;
    /// Gets a multiple of 16 bytes, one after the other.
    fn cover(&mut self, b: &mut [u8]) -> io::Result<()>;
}

/// What an unpacking may use.
#[derive(Clone, Copy)]
pub struct Limits {
    pub threads: usize,
    pub memory: u64,
}

struct Packed {
    at: u64,
    size: u64,
    crc: Option<u32>,
}

pub struct Archive<R> {
    from: RefCell<R>,
    packed: Vec<Packed>,
    pub folders: Vec<Folder>,
    pub entries: Vec<Entry>,
    /// The names are encrypted too.
    pub sealed: bool,
}

struct Head<'a>(&'a [u8]);

impl Head<'_> {
    fn bytes(&mut self, n: usize) -> io::Result<&[u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(bad)?;
        self.0 = b;
        Ok(a)
    }
    fn byte(&mut self) -> io::Result<u8> {
        Ok(self.bytes(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(*self.bytes(4)?.first_chunk().ok_or_else(bad)?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(*self.bytes(8)?.first_chunk().ok_or_else(bad)?))
    }
    /// The ones at the top of the first byte tell how many follow; what is left of it goes on top.
    fn number(&mut self) -> io::Result<u64> {
        let first = self.byte()?;
        let more = first.leading_ones() as usize;
        let mut b = [0; 8];
        b[..more].copy_from_slice(self.bytes(more)?);
        let top = if more < 7 { (first & (0x7f >> more)) as u64 } else { 0 };
        Ok(u64::from_le_bytes(b) | if top > 0 { top << (more * 8) } else { 0 })
    }
    /// Of things that take at least a byte each.
    fn count(&mut self) -> io::Result<usize> {
        let n = self.number()?;
        if n > self.0.len() as u64 { Err(bad()) } else { Ok(n as usize) }
    }
    fn want(&mut self, id: u8) -> io::Result<()> {
        if self.byte()? == id { Ok(()) } else { Err(bad()) }
    }
    fn bits(&mut self, n: usize) -> io::Result<Vec<bool>> {
        let b = self.bytes(n.div_ceil(8))?;
        Ok((0..n).map(|i| b[i / 8] << (i % 8) & 0x80 != 0).collect())
    }
    fn all_or_bits(&mut self, n: usize) -> io::Result<Vec<bool>> {
        if self.byte()? != 0 { Ok(vec![true; n]) } else { self.bits(n) }
    }
    fn crcs(&mut self, n: usize) -> io::Result<Vec<Option<u32>>> {
        self.all_or_bits(n)?.into_iter().map(|known| if known { self.u32().map(Some) } else { Ok(None) }).collect()
    }

    fn folder(&mut self) -> io::Result<Folder> {
        let mut f = Folder::default();
        let n = self.number()?;
        if !(1..=32).contains(&n) {
            return Err(bad());
        }
        let mut inputs = 0;
        for _ in 0..n {
            let kind = self.byte()?;
            let id = self.bytes((kind & 15) as usize)?.iter().try_fold(0u64, |v, b| if v >> 56 == 0 { Some(v << 8 | *b as u64) } else { None }).ok_or_else(bad)?;
            let (mut ins, mut outs) = (1, 1);
            if kind & 0x10 != 0 {
                (ins, outs) = (self.number()?, self.number()?);
            }
            if kind & 0x80 != 0 || outs != 1 || !(1..=32).contains(&ins) {
                return Err(unsupported("coder"));
            }
            let props = if kind & 0x20 != 0 {
                let n = self.count()?;
                self.bytes(n)?.to_vec()
            } else {
                Vec::new()
            };
            inputs += ins as usize;
            f.coders.push(Coder { id, inputs: ins as usize, props });
        }
        for _ in 1..n {
            let b = (self.number()?, self.number()?);
            if b.0 >= inputs as u64 || b.1 >= n {
                return Err(bad());
            }
            f.binds.push((b.0 as usize, b.1 as usize));
        }
        let streams = (inputs + 1).checked_sub(n as usize).filter(|n| *n > 0).ok_or_else(bad)?;
        if streams == 1 {
            f.packed.push((0..inputs).find(|i| f.binds.iter().all(|b| b.0 != *i)).ok_or_else(bad)?);
        } else {
            for _ in 0..streams {
                f.packed.push(self.number()? as usize);
            }
        }
        Ok(f)
    }

    /// The packed streams, the folders, and the size and checksum of every file in them.
    #[allow(clippy::type_complexity)]
    fn streams(&mut self) -> io::Result<(Vec<Packed>, Vec<Folder>, Vec<(usize, u64, Option<u32>)>)> {
        let (mut packed, mut folders, mut parts) = (Vec::new(), Vec::<Folder>::new(), Vec::new());
        let mut next = self.byte()?;
        if next == id::PACKED {
            let mut at = START.checked_add(self.number()?).ok_or_else(bad)?;
            let n = self.count()?;
            next = self.byte()?;
            if next == id::SIZE {
                for _ in 0..n {
                    let size = self.number()?;
                    packed.push(Packed { at, size, crc: None });
                    at = at.checked_add(size).ok_or_else(bad)?;
                }
                next = self.byte()?;
            }
            if next == id::CRC {
                let crcs = self.crcs(n)?;
                packed.iter_mut().zip(crcs).for_each(|(p, c)| p.crc = c);
                next = self.byte()?;
            }
            if next != id::END {
                return Err(bad());
            }
            next = self.byte()?;
        }
        if next == id::FOLDERS {
            self.want(id::FOLDER)?;
            let n = self.count()?;
            self.want(0)?;
            let mut first = 0;
            for _ in 0..n {
                let mut f = self.folder()?;
                f.first = first;
                first += f.packed.len();
                folders.push(f);
            }
            if first > packed.len() {
                return Err(bad());
            }
            self.want(id::UNPACKED)?;
            for f in &mut folders {
                f.sizes = f.coders.iter().map(|_| self.number()).collect::<io::Result<_>>()?;
            }
            next = self.byte()?;
            if next == id::CRC {
                let crcs = self.crcs(n)?;
                folders.iter_mut().zip(crcs).for_each(|(f, c)| f.crc = c);
                next = self.byte()?;
            }
            if next != id::END {
                return Err(bad());
            }
            next = self.byte()?;
        }
        let mut counts = vec![1; folders.len()];
        let inner = next == id::PARTS;
        if inner {
            next = self.byte()?;
            if next == id::PART_COUNT {
                for c in &mut counts {
                    *c = self.count()?;
                }
                next = self.byte()?;
            }
        }
        for (i, (f, &n)) in folders.iter().zip(&counts).enumerate() {
            let mut left = f.sizes[f.main()?];
            for k in 0..n {
                let size = if k + 1 == n {
                    left
                } else if next == id::SIZE {
                    self.number()?
                } else {
                    return Err(bad());
                };
                left = left.checked_sub(size).ok_or_else(bad)?;
                parts.push((i, size, f.crc.filter(|_| n == 1)));
            }
        }
        if inner {
            if next == id::SIZE {
                next = self.byte()?;
            }
            if next == id::CRC {
                let open: Vec<usize> = (0..parts.len()).filter(|i| parts[*i].2.is_none()).collect();
                let crcs = self.crcs(open.len())?;
                open.iter().zip(crcs).for_each(|(i, c)| parts[*i].2 = c);
                next = self.byte()?;
            }
            if next != id::END {
                return Err(bad());
            }
            next = self.byte()?;
        }
        if next != id::END {
            return Err(bad());
        }
        Ok((packed, folders, parts))
    }

    fn files(&mut self, folders: &mut [Folder], parts: Vec<(usize, u64, Option<u32>)>) -> io::Result<Vec<Entry>> {
        let n = self.count()?;
        let mut v = vec![Entry::default(); n];
        let (mut empty, mut files, mut anti) = (vec![false; n], Vec::new(), Vec::new());
        loop {
            let kind = self.byte()?;
            if kind == id::END {
                break;
            }
            let size = self.count()?;
            let mut p = Head(self.bytes(size)?);
            let hollow = empty.iter().filter(|e| **e).count();
            match kind {
                id::NO_STREAM => empty = p.bits(n)?,
                id::NO_DIR => files = p.bits(hollow)?,
                id::ANTI => anti = p.bits(hollow)?,
                id::NAMES => {
                    p.want(0)?;
                    let mut chars = p.0.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b));
                    for e in &mut v {
                        let mut name = Vec::new();
                        loop {
                            match chars.next().ok_or_else(bad)? {
                                0 => break,
                                c => name.push(c),
                            }
                        }
                        e.name = String::from_utf16_lossy(&name);
                    }
                }
                id::CREATED..=id::MODIFIED => {
                    let known = p.all_or_bits(n)?;
                    p.want(0)?;
                    for (e, _) in v.iter_mut().zip(known).filter(|(_, k)| *k) {
                        e.times[(kind - id::CREATED) as usize] = p.u64()?;
                    }
                }
                id::ATTRIBUTES => {
                    let known = p.all_or_bits(n)?;
                    p.want(0)?;
                    for (e, _) in v.iter_mut().zip(known).filter(|(_, k)| *k) {
                        e.attributes = Some(p.u32()?);
                    }
                }
                _ => {}
            }
        }
        let (mut parts, mut hollow) = (parts.into_iter(), 0);
        for (i, e) in v.iter_mut().enumerate() {
            if empty[i] {
                e.is_dir = !files.get(hollow).copied().unwrap_or(false);
                e.anti = anti.get(hollow).copied().unwrap_or(false);
                hollow += 1;
            } else {
                let (folder, size, crc) = parts.next().ok_or_else(bad)?;
                (e.folder, e.size, e.crc) = (Some(folder), size, crc);
                folders[folder].files.push(i);
            }
        }
        if parts.next().is_some() { Err(bad()) } else { Ok(v) }
    }
}

/// A packed stream; all of an archive read from the same file.
struct Part<'a, R> {
    from: &'a RefCell<R>,
    at: u64,
    left: u64,
}

impl<R: Read + Seek> Read for Part<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.left) as usize;
        if n == 0 {
            return Ok(0);
        }
        let mut from = self.from.borrow_mut();
        from.seek(SeekFrom::Start(self.at))?;
        let n = from.read(&mut buf[..n])?;
        self.at += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}

/// Puts the coders of a folder together.
struct Chain<'a, 'o, R> {
    from: &'a RefCell<R>,
    packed: &'a [Packed],
    folder: &'a Folder,
    open: &'o dyn Opener,
    limits: Limits,
}

impl<'a, R: Read + Seek> Chain<'a, '_, R> {
    fn output(&self, o: usize, depth: usize) -> io::Result<Box<dyn Read + 'a>> {
        let f = self.folder;
        // A ring of coders has no start.
        if depth > f.coders.len() {
            return Err(bad());
        }
        let c = &f.coders[o];
        let size = f.sizes[o];
        let first: usize = f.coders[..o].iter().map(|c| c.inputs).sum();
        let mut ins = Vec::new();
        for i in first..first + c.inputs {
            ins.push(if let Some(b) = f.binds.iter().find(|b| b.0 == i) {
                self.output(b.1, depth + 1)?
            } else {
                let k = f.packed.iter().position(|p| *p == i).ok_or_else(bad)?;
                let p = &self.packed[f.first + k];
                Box::new(Part { from: self.from, at: p.at, left: p.size })
            });
        }
        let props = &c.props[..];
        let (Some(r), rest) = (if c.id == BCJ2 { None } else { ins.pop() }, ins.len()) else {
            let Ok([main, calls, jumps, bits]) = <[_; 4]>::try_from(ins) else { return Err(bad()) };
            return Ok(Box::new(Bcj2::new(main, calls, jumps, bits).take(size)));
        };
        if rest > 0 {
            return Err(bad());
        }
        let cpu = |r, cpu| -> io::Result<Box<dyn Read + 'a>> {
            let at = if props.is_empty() { 0 } else { u32::from_le_bytes(*props.first_chunk().ok_or_else(bad)?) };
            Ok(Box::new(branch::Reader::new(r, cpu, at).take(size)))
        };
        Ok(match c.id {
            COPY => Box::new(r.take(size)),
            LZMA2 => {
                let code = *props.first().filter(|c| **c <= 40).ok_or_else(bad)? as u32;
                let dict = if code == 40 { !0 } else { (2 | code & 1) << (code / 2 + 11) };
                Box::new(lzma::Threads2::new(r, dict, self.limits.threads, self.limits.memory).take(size))
            }
            LZMA => {
                let p = props.first_chunk::<5>().ok_or_else(bad)?;
                Box::new(lzma::Reader::new(r, p[0], u32::from_le_bytes([p[1], p[2], p[3], p[4]]), Some(size))?)
            }
            3 => Box::new(Delta::new(r, *props.first().ok_or_else(bad)? as usize + 1).take(size)),
            4 | 0x0303_0103 => cpu(r, Cpu::X86)?,
            5 | 0x0303_0205 => cpu(r, Cpu::PowerPc)?,
            6 | 0x0303_0401 => cpu(r, Cpu::Ia64)?,
            7 | 0x0303_0501 => cpu(r, Cpu::Arm)?,
            8 | 0x0303_0701 => cpu(r, Cpu::ArmThumb)?,
            9 | 0x0303_0805 => cpu(r, Cpu::Sparc)?,
            10 => cpu(r, Cpu::Arm64)?,
            11 => cpu(r, Cpu::RiscV)?,
            0x03_0401 => Box::new(ppmd::ReaderH::new(BufReader::with_capacity(1 << 16, r), props, size)?),
            0x04_0108 => Box::new(Inflate::new(r).take(size)),
            0x04_0109 => Box::new(Inflate::deflate64(r).take(size)),
            0x04_0202 => Box::new(bzip2::Reader::new(r).take(size)),
            0x04f7_1101 => Box::new(zstd::Reader::new(r).take(size)),
            AES => Box::new(self.open.open(props, r)?.take(size)),
            m => return Err(unsupported(format_args!("method: {m:x}"))),
        })
    }
}

/// What a header may unpack to.
const HEADER_MAX: u64 = 1 << 30;

impl<R: Read + Seek> Archive<R> {
    /// An encrypted header that does not come out right is a `PermissionDenied`.
    pub fn new(mut from: R, open: &dyn Opener) -> io::Result<Self> {
        let len = from.seek(SeekFrom::End(0))?;
        from.seek(SeekFrom::Start(0))?;
        let mut h = [0; START as usize];
        from.read_exact(&mut h).map_err(|_| bad())?;
        if h[..6] != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a 7z archive"));
        }
        if h[6] != 0 {
            return Err(unsupported("version"));
        }
        let mut s = Head(&h[8..]);
        let (sum, at, size, crc) = (s.u32()?, s.u64()?, s.u64()?, s.u32()?);
        if crc::hash(&h[12..]) != sum {
            return Err(bad());
        }
        let mut a = Archive { from: RefCell::new(from), packed: Vec::new(), folders: Vec::new(), entries: Vec::new(), sealed: false };
        if size == 0 {
            return Ok(a);
        }
        if at.checked_add(size).and_then(|n| n.checked_add(START)).is_none_or(|n| n > len) {
            return Err(bad());
        }
        let mut head = Vec::new();
        Part { from: &a.from, at: START + at, left: size }.read_to_end(&mut head)?;
        if crc::hash(&head) != crc {
            return Err(bad());
        }
        while head.first() == Some(&id::PACKED_HEADER) {
            let (packed, folders, parts) = Head(&head[1..]).streams()?;
            let (Some(f), Some(part)) = (folders.first(), parts.first()) else { return Err(bad()) };
            let sealed = f.encrypted();
            a.sealed |= sealed;
            let mut v = Vec::new();
            let limits = Limits { threads: 1, memory: 0 };
            let r = Chain { from: &a.from, packed: &packed, folder: f, open, limits }.output(f.main()?, 0)?;
            let read = r.take(HEADER_MAX).read_to_end(&mut v);
            let right = read.and_then(|_| if v.len() as u64 == part.1 && part.2.is_none_or(|c| c == crc::hash(&v)) { Ok(()) } else { Err(bad()) });
            right.map_err(|e| if sealed { io::ErrorKind::PermissionDenied.into() } else { e })?;
            head = v;
        }
        let mut h = Head(&head);
        h.want(id::HEADER)?;
        let mut next = h.byte()?;
        if next == id::PROPERTIES {
            while h.byte()? != id::END {
                let n = h.count()?;
                h.bytes(n)?;
            }
            next = h.byte()?;
        }
        let mut parts = Vec::new();
        if next == id::STREAMS {
            (a.packed, a.folders, parts) = h.streams()?;
            next = h.byte()?;
        }
        if next == id::FILES {
            a.entries = h.files(&mut a.folders, parts)?;
            next = h.byte()?;
        }
        if next != id::END {
            return Err(bad());
        }
        Ok(a)
    }

    pub fn encrypted(&self, e: &Entry) -> bool {
        e.folder.is_some_and(|f| self.folders[f].encrypted())
    }

    /// Unpacks the files of a folder one after the other.
    pub fn files<'a>(&'a self, folder: usize, open: &dyn Opener, limits: Limits) -> io::Result<Files<'a>> {
        let f = &self.folders[folder];
        let data = Chain { from: &self.from, packed: &self.packed, folder: f, open, limits }.output(f.main()?, 0)?;
        Ok(Files { data, entries: &self.entries, next: f.files.iter(), left: 0, sum: Crc::new(), crc: None })
    }
}

pub struct Files<'a> {
    data: Box<dyn Read + 'a>,
    entries: &'a [Entry],
    next: std::slice::Iter<'a, usize>,
    left: u64,
    sum: Crc,
    crc: Option<u32>,
}

impl Files<'_> {
    /// Its number and its data; what was left of the one before is passed over.
    pub fn next_file(&mut self) -> io::Result<Option<usize>> {
        io::copy(self, &mut io::sink())?;
        let Some(&i) = self.next.next() else { return Ok(None) };
        let e = &self.entries[i];
        (self.left, self.sum, self.crc) = (e.size, Crc::new(), e.crc);
        Ok(Some(i))
    }
}

/// The current file, checked at its end.
impl Read for Files<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.left) as usize;
        if n == 0 {
            return if self.left == 0 && self.crc.take().is_some_and(|c| c != self.sum.value()) { Err(bad()) } else { Ok(0) };
        }
        let n = self.data.read(&mut buf[..n])?;
        if n == 0 {
            return Err(bad());
        }
        self.sum.update(&buf[..n]);
        self.left -= n as u64;
        Ok(n)
    }
}

/// How files are packed.
#[derive(Clone)]
pub struct Packing {
    /// None: stored.
    pub lzma: Option<lzma::Options>,
    /// Bytes that are packed on their own.
    pub block: usize,
    pub threads: usize,
    pub pace: Pace,
}

pub struct Writer<W> {
    to: W,
    at: u64,
    /// Sizes and checksums.
    packed: Vec<(u64, Option<u32>)>,
    folders: Vec<Folder>,
    entries: Vec<Entry>,
}

fn put_number(b: &mut Vec<u8>, v: u64) {
    let more = (0..8).find(|n| v < 1 << (7 * (n + 1))).unwrap_or(8);
    let top = if more < 8 { (v >> (more * 8)) as u8 } else { 0 };
    b.push(!(0xffu32 >> more) as u8 | top);
    b.extend(&v.to_le_bytes()[..more]);
}

fn put_bits(b: &mut Vec<u8>, bits: &[bool]) {
    b.extend(bits.chunks(8).map(|c| c.iter().enumerate().map(|(i, v)| (*v as u8) << (7 - i)).sum::<u8>()));
}

fn put_all_or_bits(b: &mut Vec<u8>, bits: &[bool]) {
    let all = bits.iter().all(|v| *v);
    b.push(all as u8);
    if !all {
        put_bits(b, bits);
    }
}

fn put_crcs(b: &mut Vec<u8>, crcs: &[Option<u32>]) {
    b.push(id::CRC);
    put_all_or_bits(b, &crcs.iter().map(|c| c.is_some()).collect::<Vec<_>>());
    crcs.iter().flatten().for_each(|c| b.extend(c.to_le_bytes()));
}

impl Folder {
    fn put(&self, b: &mut Vec<u8>) {
        put_number(b, self.coders.len() as u64);
        for c in &self.coders {
            let id = c.id.to_be_bytes();
            let id = &id[(c.id.leading_zeros() as usize / 8).min(7)..];
            b.push(id.len() as u8 | if c.inputs != 1 { 0x10 } else { 0 } | if c.props.is_empty() { 0 } else { 0x20 });
            b.extend(id);
            if c.inputs != 1 {
                put_number(b, c.inputs as u64);
                put_number(b, 1);
            }
            if !c.props.is_empty() {
                put_number(b, c.props.len() as u64);
                b.extend(&c.props);
            }
        }
        for (i, o) in &self.binds {
            put_number(b, *i as u64);
            put_number(b, *o as u64);
        }
        if self.packed.len() > 1 {
            self.packed.iter().for_each(|p| put_number(b, *p as u64));
        }
    }
}

/// Counts, and seals in blocks of 16 bytes.
struct Out<'a, 'b, W> {
    to: &'a mut W,
    seal: Option<&'b mut dyn Seal>,
    held: Vec<u8>,
    /// Before the cipher, and behind it.
    n: u64,
    packed: u64,
    crc: Crc,
}

impl<W: Write> Out<'_, '_, W> {
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.crc.update(b);
        self.packed += b.len() as u64;
        self.to.write_all(b)
    }

    fn cover(&mut self, n: usize) -> io::Result<()> {
        let mut b = std::mem::take(&mut self.held);
        if let Some(s) = &mut self.seal {
            s.cover(&mut b[..n])?;
        }
        self.put(&b[..n])?;
        b.drain(..n);
        self.held = b;
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        self.held.resize(self.held.len().next_multiple_of(16), 0);
        self.cover(self.held.len())
    }
}

impl<W: Write> Write for Out<'_, '_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.n += b.len() as u64;
        if self.seal.is_none() {
            self.put(b)?;
        } else {
            self.held.extend(b);
            if self.held.len() >= 1 << 16 {
                self.cover(self.held.len() & !15)?;
            }
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The folder of a packed stream, and the size and CRC of what went in.
type Coded = (Folder, (u64, Option<u32>));

impl<W: Write + Seek> Writer<W> {
    pub fn new(mut to: W) -> io::Result<Self> {
        to.write_all(&[0; START as usize])?;
        Ok(Writer { to, at: START, packed: Vec::new(), folders: Vec::new(), entries: Vec::new() })
    }

    /// Packs a stream; None when it is empty.
    fn pack(&mut self, data: &mut dyn Read, p: &Packing, seal: Option<&mut dyn Seal>) -> io::Result<Option<Coded>> {
        let mut buf = vec![0; 1 << 16];
        let mut n = data.read(&mut buf)?;
        if n == 0 {
            return Ok(None);
        }
        let props = seal.as_ref().map(|s| s.props());
        let mut out = Out { to: &mut self.to, seal, held: Vec::new(), n: 0, packed: 0, crc: Crc::new() };
        let mut blocks = p.lzma.map(|o| {
            let pace = p.pace.clone();
            Blocks::new(p.block, p.threads, p.pace.clone(), move |d| lzma::pack2(d, &o, &mut |n| pace.tell(n)))
        });
        let (mut size, mut crc) = (0, Crc::new());
        while n > 0 {
            size += n as u64;
            crc.update(&buf[..n]);
            let mut b = &buf[..n];
            match &mut blocks {
                None => out.write_all(b)?,
                Some(blocks) => {
                    while !b.is_empty() {
                        let n = blocks.add(b, &mut |z| out.write_all(&z))?;
                        b = &b[n..];
                    }
                }
            }
            n = data.read(&mut buf)?;
        }
        if let Some(blocks) = blocks {
            blocks.finish(&mut |z| out.write_all(&z))?;
            out.write_all(&[lzma::END])?;
        }
        let first = match &p.lzma {
            Some(o) => Coder { id: LZMA2, inputs: 1, props: vec![o.dict_code()] },
            None => Coder { id: COPY, inputs: 1, props: Vec::new() },
        };
        let mut f = Folder { coders: vec![first], packed: vec![0], sizes: vec![size], crc: Some(crc.value()), ..Default::default() };
        if let Some(props) = props {
            f.sizes.push(out.n);
            out.finish()?;
            f.coders.push(Coder { id: AES, inputs: 1, props });
            f.binds.push((0, 1));
            f.packed = vec![1];
        }
        self.at += out.packed;
        Ok(Some((f, (out.packed, Some(out.crc.value())))))
    }

    /// Adds a file as a folder of its own. Its size and place are those it gets.
    pub fn add(&mut self, e: &Entry, data: &mut dyn Read, p: &Packing, seal: Option<&mut dyn Seal>) -> io::Result<()> {
        let mut e = Entry { size: 0, crc: None, folder: None, ..e.clone() };
        if !e.is_dir {
            if let Some((mut f, packed)) = self.pack(data, p, seal)? {
                (e.size, e.crc, e.folder) = (f.sizes[0], f.crc.take(), Some(self.folders.len()));
                f.files.push(self.entries.len());
                self.folders.push(f);
                self.packed.push(packed);
            }
        }
        self.entries.push(e);
        Ok(())
    }

    /// Takes a folder over with all its files.
    pub fn copy<R: Read + Seek>(&mut self, a: &Archive<R>, folder: usize) -> io::Result<()> {
        let f = &a.folders[folder];
        for p in &a.packed[f.first..f.first + f.packed.len()] {
            if io::copy(&mut Part { from: &a.from, at: p.at, left: p.size }, &mut self.to)? != p.size {
                return Err(bad());
            }
            self.at += p.size;
            self.packed.push((p.size, p.crc));
        }
        let first = self.entries.len();
        self.entries.extend(f.files.iter().map(|i| Entry { folder: Some(self.folders.len()), ..a.entries[*i].clone() }));
        self.folders.push(Folder { crc: None, files: (first..self.entries.len()).collect(), ..f.clone() });
        Ok(())
    }

    /// `seal`: encrypts the names too.
    pub fn finish(mut self, seal: Option<&mut dyn Seal>) -> io::Result<W> {
        let mut h = vec![id::HEADER];
        if !self.folders.is_empty() {
            h.push(id::STREAMS);
            put_packed(&mut h, 0, &self.packed);
            put_folders(&mut h, &self.folders);
            h.push(id::PARTS);
            if self.folders.iter().any(|f| f.files.len() != 1) {
                h.push(id::PART_COUNT);
                self.folders.iter().for_each(|f| put_number(&mut h, f.files.len() as u64));
            }
            if self.folders.iter().any(|f| f.files.len() > 1) {
                h.push(id::SIZE);
                for f in &self.folders {
                    // The last one has the rest.
                    f.files.iter().rev().skip(1).rev().for_each(|i| put_number(&mut h, self.entries[*i].size));
                }
            }
            let crcs: Vec<_> = self.entries.iter().filter(|e| e.folder.is_some()).map(|e| e.crc).collect();
            put_crcs(&mut h, &crcs);
            h.extend([id::END, id::END]);
        }
        self.put_files(&mut h);
        h.push(id::END);

        let o = lzma::Options::level(if h.len() > 1 << 20 { 6 } else { 5 });
        let p = Packing { lzma: Some(o), block: usize::MAX, threads: 1, pace: Pace::default() };
        let at = self.at;
        if let Some((mut f, packed)) = self.pack(&mut &h[..], &p, seal)? {
            f.files.push(0);
            h = vec![id::PACKED_HEADER];
            put_packed(&mut h, at - START, &[packed]);
            put_folders(&mut h, &[f]);
            h.push(id::END);
        }
        self.to.write_all(&h)?;
        let mut b = Vec::new();
        b.extend((self.at - START).to_le_bytes());
        b.extend((h.len() as u64).to_le_bytes());
        b.extend(crc::hash(&h).to_le_bytes());
        self.to.seek(SeekFrom::Start(0))?;
        self.to.write_all(&MAGIC)?;
        self.to.write_all(&[0, 4])?;
        self.to.write_all(&crc::hash(&b).to_le_bytes())?;
        self.to.write_all(&b)?;
        self.to.flush()?;
        Ok(self.to)
    }

    fn put_files(&self, h: &mut Vec<u8>) {
        if self.entries.is_empty() {
            return;
        }
        h.push(id::FILES);
        put_number(h, self.entries.len() as u64);
        let mut part = |kind: u8, b: Vec<u8>| {
            h.push(kind);
            put_number(h, b.len() as u64);
            h.extend(b);
        };
        let hollow: Vec<&Entry> = self.entries.iter().filter(|e| e.folder.is_none()).collect();
        if !hollow.is_empty() {
            let bits = |v: Vec<bool>| {
                let mut b = Vec::new();
                put_bits(&mut b, &v);
                b
            };
            part(id::NO_STREAM, bits(self.entries.iter().map(|e| e.folder.is_none()).collect()));
            if hollow.iter().any(|e| !e.is_dir) {
                part(id::NO_DIR, bits(hollow.iter().map(|e| !e.is_dir).collect()));
            }
            if hollow.iter().any(|e| e.anti) {
                part(id::ANTI, bits(hollow.iter().map(|e| e.anti).collect()));
            }
        }
        let mut b = vec![0];
        for e in &self.entries {
            e.name.encode_utf16().chain([0]).for_each(|c| b.extend(c.to_le_bytes()));
        }
        part(id::NAMES, b);
        for k in 0..3 {
            let known: Vec<bool> = self.entries.iter().map(|e| e.times[k] != 0).collect();
            if known.contains(&true) {
                let mut b = Vec::new();
                put_all_or_bits(&mut b, &known);
                b.push(0);
                self.entries.iter().map(|e| e.times[k]).filter(|t| *t != 0).for_each(|t| b.extend(t.to_le_bytes()));
                part(id::CREATED + k as u8, b);
            }
        }
        let known: Vec<bool> = self.entries.iter().map(|e| e.attributes.is_some()).collect();
        if known.contains(&true) {
            let mut b = Vec::new();
            put_all_or_bits(&mut b, &known);
            b.push(0);
            self.entries.iter().filter_map(|e| e.attributes).for_each(|a| b.extend(a.to_le_bytes()));
            part(id::ATTRIBUTES, b);
        }
        h.push(id::END);
    }
}

fn put_packed(h: &mut Vec<u8>, at: u64, packed: &[(u64, Option<u32>)]) {
    h.push(id::PACKED);
    put_number(h, at);
    put_number(h, packed.len() as u64);
    h.push(id::SIZE);
    packed.iter().for_each(|p| put_number(h, p.0));
    if packed.iter().any(|p| p.1.is_some()) {
        put_crcs(h, &packed.iter().map(|p| p.1).collect::<Vec<_>>());
    }
    h.push(id::END);
}

fn put_folders(h: &mut Vec<u8>, folders: &[Folder]) {
    h.extend([id::FOLDERS, id::FOLDER]);
    put_number(h, folders.len() as u64);
    h.push(0);
    folders.iter().for_each(|f| f.put(h));
    h.push(id::UNPACKED);
    folders.iter().flat_map(|f| &f.sizes).for_each(|s| put_number(h, *s));
    if folders.iter().any(|f| f.crc.is_some()) {
        put_crcs(h, &folders.iter().map(|f| f.crc).collect::<Vec<_>>());
    }
    h.push(id::END);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Stands in for the cipher: every byte of a stream by its place.
    struct Key(u8);

    struct Mix<R>(R, u8, u8);

    impl<R: Read> Read for Mix<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            for b in &mut buf[..n] {
                *b ^= self.1 ^ self.2;
                self.2 = self.2.wrapping_add(1);
            }
            Ok(n)
        }
    }

    impl Opener for Key {
        fn open<'a>(&self, props: &[u8], packed: Box<dyn Read + 'a>) -> io::Result<Box<dyn Read + 'a>> {
            assert_eq!(props, [7, 8]);
            Ok(Box::new(Mix(packed, self.0, 0)))
        }
    }

    impl Seal for Mix<()> {
        fn props(&self) -> Vec<u8> {
            vec![7, 8]
        }
        fn cover(&mut self, b: &mut [u8]) -> io::Result<()> {
            assert_eq!(b.len() % 16, 0);
            for b in b {
                *b ^= self.1 ^ self.2;
                self.2 = self.2.wrapping_add(1);
            }
            Ok(())
        }
    }

    const LIMITS: Limits = Limits { threads: 3, memory: 1 << 28 };

    fn packing(level: u8, block: usize) -> Packing {
        Packing { lzma: (level > 0).then(|| lzma::Options::level(level)), block, threads: 2, pace: Pace::default() }
    }

    fn text(n: u32) -> Vec<u8> {
        (0..n).flat_map(|i| format!("{} line, ", i.wrapping_mul(i) % 1000).into_bytes()).collect()
    }

    fn all<R: Read + Seek>(a: &Archive<R>, key: u8) -> io::Result<Vec<(String, Vec<u8>)>> {
        let mut v = Vec::new();
        for f in 0..a.folders.len() {
            let mut files = a.files(f, &Key(key), LIMITS)?;
            while let Some(i) = files.next_file()? {
                let mut d = Vec::new();
                files.read_to_end(&mut d)?;
                v.push((a.entries[i].name.clone(), d));
            }
        }
        Ok(v)
    }

    fn sample(names_too: bool) -> Vec<u8> {
        let mut w = Writer::new(Cursor::new(Vec::new())).unwrap();
        let t = Some(UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_001));
        w.add(&Entry::new("dir", true, t, 0x10), &mut io::empty(), &packing(5, 9), None).unwrap();
        w.add(&Entry::new("dir/a.txt", false, t, 0x20), &mut &text(9000)[..], &packing(5, 30_000), None).unwrap();
        w.add(&Entry::new("stored ő", false, None, 0x20), &mut &b"stored"[..], &packing(0, 9), None).unwrap();
        w.add(&Entry::new("empty", false, t, 0x20), &mut io::empty(), &packing(5, 9), None).unwrap();
        w.add(&Entry::new("secret", false, t, 0x20), &mut &text(20_000)[..], &packing(1, 1 << 20), Some(&mut Mix((), 77, 0))).unwrap();
        w.add(&Entry::new("secret stored", false, t, 0x20), &mut &b"12345"[..], &packing(0, 9), Some(&mut Mix((), 77, 0))).unwrap();
        let mut names = Mix((), 77, 0);
        w.finish(if names_too { Some(&mut names) } else { None }).unwrap().into_inner()
    }

    fn files() -> Vec<(String, Vec<u8>)> {
        vec![("dir/a.txt".into(), text(9000)), ("stored ő".into(), b"stored".to_vec()), ("secret".into(), text(20_000)), ("secret stored".into(), b"12345".to_vec())]
    }

    #[test]
    fn round_trip() {
        for names_too in [false, true] {
            let z = sample(names_too);
            let a = Archive::new(Cursor::new(&z[..]), &Key(77)).unwrap();
            assert_eq!(a.sealed, names_too);
            assert_eq!(a.entries.iter().map(|e| (e.name.as_str(), e.is_dir, a.encrypted(e))).collect::<Vec<_>>(), [("dir", true, false), ("dir/a.txt", false, false), ("stored ő", false, false), ("empty", false, false), ("secret", false, true), ("secret stored", false, true)]);
            assert_eq!(a.entries[1].modified(), Some(UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_001)));
            assert_eq!(a.entries[2].modified(), None);
            assert_eq!(a.entries[4].attributes, Some(0x20));
            assert!(all(&a, 77).unwrap() == files());
            assert!(all(&a, 78).is_err());
            if names_too {
                let e = Archive::new(Cursor::new(&z[..]), &Key(78)).err().unwrap();
                assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            }
        }
        let z = Writer::new(Cursor::new(Vec::new())).unwrap().finish(None).unwrap();
        assert!(Archive::new(z, &Key(0)).unwrap().entries.is_empty());
    }

    #[test]
    fn copied_as_they_are() {
        let z = sample(true);
        let a = Archive::new(Cursor::new(&z[..]), &Key(77)).unwrap();
        let mut w = Writer::new(Cursor::new(Vec::new())).unwrap();
        for e in &a.entries {
            match e.folder {
                Some(f) => w.copy(&a, f).unwrap(),
                None => w.add(e, &mut io::empty(), &packing(5, 9), None).unwrap(),
            }
        }
        let b = Archive::new(w.finish(None).unwrap(), &Key(77)).unwrap();
        assert_eq!(a.entries, b.entries);
        assert!(all(&b, 77).unwrap() == files());
    }

    #[test]
    fn numbers() {
        for v in [0, 1, 127, 128, 0x3fff, 0x4000, 1 << 20, 1 << 32, (1 << 56) - 1, 1 << 56, u64::MAX] {
            let mut b = Vec::new();
            put_number(&mut b, v);
            assert_eq!(Head(&b).number().unwrap(), v, "{b:x?}");
        }
    }

    #[test]
    fn damage() {
        let z = sample(false);
        let mut unseen = 0;
        for at in (0..z.len()).step_by(3) {
            for bit in [1, 0x80] {
                let mut b = z.clone();
                b[at] ^= bit;
                let same = Archive::new(Cursor::new(b), &Key(77)).and_then(|a| all(&a, 77)).is_ok_and(|v| v == files());
                assert!(!same || at > 6, "{at}");
                unseen += same as u32;
            }
            assert!(Archive::new(Cursor::new(&z[..at]), &Key(77)).is_err());
        }
        // The version, and what fills the last block of the cipher.
        assert!(unseen <= 20, "{unseen}");
    }
}
