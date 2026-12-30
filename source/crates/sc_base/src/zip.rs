//! Zip archives: reading, writing, and taking entries over as they are. The ciphers are the
//! caller's: it gets the bytes of an encrypted entry, or hands in a `Seal`.

use crate::crc::{self, Crc};
use crate::deflate::{Deflate, Inflate};
use crate::time::Local;
use crate::{bzip2, lzma, ppmd, xz, zstd};
use std::cell::RefCell;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const DESCRIPTOR: u32 = 0x0807_4b50;
const END: u32 = 0x0605_4b50;
const END64: u32 = 0x0606_4b50;
const END64_AT: u32 = 0x0706_4b50;
/// Stands for a number that is in the zip64 field.
const BIG: u64 = !0u32 as u64;

const ENCRYPTED: u16 = 1;
/// The sizes come behind the data.
const LATER: u16 = 8;
const UTF8: u16 = 1 << 11;

const STORED: u16 = 0;
const DEFLATE: u16 = 8;
const AES: u16 = 99;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged zip archive")
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u32_at(b, at) as u64 | (u32_at(b, at + 4) as u64) << 32
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cipher {
    /// The old one. `check` is the last of the twelve bytes before the data.
    Legacy { check: u8 },
    /// WinZip's, with a key of `bits`.
    Aes { bits: u16 },
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// As it is stored, with '/' behind a folder's.
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub packed: u64,
    pub modified: Option<SystemTime>,
    pub cipher: Option<Cipher>,
    method: u16,
    flags: u16,
    /// None: the cipher vouches for the data.
    crc: Option<u32>,
    /// The local header.
    at: u64,
    /// Its record in the central directory.
    record: (usize, usize),
}

pub struct Archive<R> {
    from: R,
    central: Vec<u8>,
    pub entries: Vec<Entry>,
}

/// The fields of an extra block: id, whole field, data.
fn fields(mut b: &[u8]) -> impl Iterator<Item = (u16, &[u8], &[u8])> {
    std::iter::from_fn(move || {
        let n = 4 + u16_at(b.get(..4)?, 2) as usize;
        let f = b.get(..n)?;
        b = &b[n..];
        Some((u16_at(f, 0), f, &f[4..]))
    })
}

fn dos_time(v: u32) -> Option<SystemTime> {
    let (t, d) = (v & 0xffff, v >> 16);
    Local::when(1980 + (d >> 9) as i32, d >> 5 & 15, d & 31, t >> 11, t >> 5 & 63, (t & 31) * 2)
}

fn to_dos_time(t: SystemTime) -> u32 {
    let l = Local::at(t);
    if !(1980..2108).contains(&l.year) {
        return 1 << 21 | 1 << 16;
    }
    let date = (l.year as u32 - 1980) << 9 | l.month << 5 | l.day;
    date << 16 | l.hour << 11 | l.min << 5 | (l.sec.min(59) / 2)
}

fn name_of(raw: &[u8], flags: u16, extra: &[u8]) -> String {
    if flags & UTF8 == 0 {
        let better = fields(extra).find(|(id, _, d)| *id == 0x7075 && d.len() > 5 && d[0] == 1 && u32_at(d, 1) == crc::hash(raw));
        if let Some(Ok(s)) = better.map(|(_, _, d)| std::str::from_utf8(&d[5..])) {
            return s.to_string();
        }
        if std::str::from_utf8(raw).is_err() {
            return oem(raw);
        }
    }
    String::from_utf8_lossy(raw).into_owned()
}

/// In the code page of this machine's DOS programs, as archivers write it.
#[cfg(windows)]
fn oem(raw: &[u8]) -> String {
    #[link(name = "kernel32")]
    extern "system" {
        fn MultiByteToWideChar(page: u32, flags: u32, from: *const u8, len: i32, to: *mut u16, room: i32) -> i32;
    }
    const CP_OEMCP: u32 = 1;
    let mut wide = vec![0u16; raw.len()];
    // SAFETY: both lengths are those of the buffers; a name has at most 65535 bytes.
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, 0, raw.as_ptr(), raw.len() as i32, wide.as_mut_ptr(), wide.len() as i32) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

#[cfg(not(windows))]
fn oem(raw: &[u8]) -> String {
    raw.iter().map(|b| if *b < 128 { *b as char } else { OEM[*b as usize - 128] }).collect()
}

/// The upper half of code page 437.
#[cfg(not(windows))]
#[rustfmt::skip]
const OEM: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å',
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ',
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»',
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐',
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧',
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀',
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩',
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

impl Entry {
    fn read(b: &[u8], record: (usize, usize), shift: u64) -> io::Result<Entry> {
        let r = &b[record.0..record.1];
        let (flags, mut method) = (u16_at(r, 8), u16_at(r, 10));
        let (time, crc) = (u32_at(r, 12), u32_at(r, 16));
        let (mut packed, mut size, mut at) = (u32_at(r, 20) as u64, u32_at(r, 24) as u64, u32_at(r, 42) as u64);
        let name_end = 46 + u16_at(r, 28) as usize;
        let extra = &r[name_end..name_end + u16_at(r, 30) as usize];
        let mut modified = dos_time(time);
        let mut cipher = (flags & ENCRYPTED != 0).then_some(Cipher::Legacy { check: if flags & LATER != 0 { (time >> 8) as u8 } else { (crc >> 24) as u8 } });
        let mut sure = Some(crc);
        for (id, _, d) in fields(extra) {
            match id {
                1 => {
                    let mut rest = d;
                    for v in [&mut size, &mut packed, &mut at] {
                        if *v == BIG {
                            *v = u64_at(rest.get(..8).ok_or_else(bad)?, 0);
                            rest = &rest[8..];
                        }
                    }
                }
                // Seconds since 1970, and Windows' own.
                0x5455 if d.len() >= 5 && d[0] & 1 != 0 => {
                    let s = u32_at(d, 1) as i32;
                    let n = Duration::from_secs(s.unsigned_abs() as u64);
                    modified = if s < 0 { UNIX_EPOCH.checked_sub(n) } else { Some(UNIX_EPOCH + n) };
                }
                0x000a if d.len() >= 32 && u32_at(d, 4) == 0x18_0001 => modified = filetime(u64_at(d, 8)).or(modified),
                0x9901 if d.len() >= 7 && method == AES => {
                    let bits = match d[4] {
                        1 => 128,
                        2 => 192,
                        3 => 256,
                        _ => return Err(bad()),
                    };
                    cipher = Some(Cipher::Aes { bits });
                    method = u16_at(d, 5);
                    if u16_at(d, 0) == 2 {
                        sure = None;
                    }
                }
                _ => {}
            }
        }
        let name = name_of(&r[46..name_end], flags, extra);
        let is_dir = name.ends_with(['/', '\\']);
        Ok(Entry { is_dir, name, size, packed, modified, cipher, method, flags, crc: sure, at: at.checked_add(shift).ok_or_else(bad)?, record })
    }
}

/// From a Windows file time: 100 ns since 1601.
pub(crate) fn filetime(t: u64) -> Option<SystemTime> {
    const UNIX: u64 = 116_444_736_000_000_000;
    let d = |t: u64| Duration::new(t / 10_000_000, (t % 10_000_000) as u32 * 100);
    match t {
        0 => None,
        _ if t < UNIX => UNIX_EPOCH.checked_sub(d(UNIX - t)),
        _ => UNIX_EPOCH.checked_add(d(t - UNIX)),
    }
}

impl<R: Read + Seek> Archive<R> {
    pub fn new(mut from: R) -> io::Result<Self> {
        let len = from.seek(SeekFrom::End(0))?;
        // Behind the end record is a comment of up to 64 KB.
        let tail_at = len.saturating_sub(22 + 0xffff);
        let mut tail = vec![0; (len - tail_at) as usize];
        from.seek(SeekFrom::Start(tail_at))?;
        from.read_exact(&mut tail)?;
        let ends = |i: &usize| u32_at(&tail, *i) == END && i + 22 + u16_at(&tail, i + 20) as usize <= tail.len();
        let i = (0..(tail.len() + 1).saturating_sub(22)).rev().find(ends).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a zip archive"))?;
        let end = &tail[i..i + 22];
        let (mut disks, mut count) = (u16_at(end, 4) as u32 | u16_at(end, 6) as u32, u16_at(end, 10) as u64);
        let (mut size, mut start) = (u32_at(end, 12) as u64, u32_at(end, 16) as u64);
        let mut end_at = tail_at + i as u64;
        if i >= 20 && u32_at(&tail, i - 20) == END64_AT {
            let told = u64_at(&tail, i - 12);
            // Something may stand before the archive, which shifts it all.
            let near = (end_at - 20).saturating_sub(56);
            let mut b = [0; 56];
            for at in [told, near] {
                if at.checked_add(56).is_none_or(|n| n > len) {
                    continue;
                }
                from.seek(SeekFrom::Start(at))?;
                from.read_exact(&mut b)?;
                if u32_at(&b, 0) == END64 {
                    end_at = at;
                    break;
                }
            }
            if u32_at(&b, 0) != END64 {
                return Err(bad());
            }
            disks = u32_at(&b, 16) | u32_at(&b, 20);
            (count, size, start) = (u64_at(&b, 32), u64_at(&b, 40), u64_at(&b, 48));
        }
        if disks != 0 && disks != 0xffff {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "zip archive on several disks"));
        }
        let real = end_at.checked_sub(size).ok_or_else(bad)?;
        let mut shift = real.checked_sub(start).ok_or_else(bad)?;
        if shift > 0 && size > 0 {
            let mut b = [0; 4];
            from.seek(SeekFrom::Start(real))?;
            from.read_exact(&mut b)?;
            if u32_at(&b, 0) != CENTRAL {
                shift = 0;
            }
        }
        from.seek(SeekFrom::Start(start + shift))?;
        let mut central = Vec::new();
        if from.by_ref().take(size).read_to_end(&mut central)? as u64 != size {
            return Err(bad());
        }
        let mut entries = Vec::new();
        let mut at = 0;
        while let Some(r) = central[at..].get(..46).filter(|r| u32_at(r, 0) == CENTRAL) {
            let next = at + 46 + [28, 30, 32].iter().map(|i| u16_at(r, *i) as usize).sum::<usize>();
            if next > central.len() {
                return Err(bad());
            }
            entries.push(Entry::read(&central, (at, next), shift)?);
            at = next;
        }
        // Some only keep the low 16 bits.
        if entries.len() as u64 & 0xffff != count & 0xffff {
            return Err(bad());
        }
        Ok(Archive { from, central, entries })
    }

    /// The local header, and then `from` is at the data.
    fn local(&mut self, i: usize) -> io::Result<Vec<u8>> {
        self.from.seek(SeekFrom::Start(self.entries[i].at))?;
        let mut h = vec![0; 30];
        self.from.read_exact(&mut h)?;
        if u32_at(&h, 0) != LOCAL {
            return Err(bad());
        }
        h.resize(30 + u16_at(&h, 26) as usize + u16_at(&h, 28) as usize, 0);
        self.from.read_exact(&mut h[30..])?;
        Ok(h)
    }

    /// An entry's data. `open` makes the packed bytes from the encrypted ones, and may check
    /// them at their end; it is called for entries with a cipher.
    pub fn data<'a>(&'a mut self, i: usize, open: impl FnOnce(Cipher, u64, Box<dyn Read + 'a>) -> io::Result<Box<dyn Read + 'a>>) -> io::Result<Box<dyn Read + 'a>> {
        self.local(i)?;
        let e = &self.entries[i];
        let mut raw: Box<dyn Read + 'a> = Box::new((&mut self.from).take(e.packed));
        if e.flags & 1 << 6 != 0 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported zip encryption"));
        }
        if let Some(c) = e.cipher {
            raw = open(c, e.packed, raw)?;
        }
        let packed = Shared(Rc::new(RefCell::new(raw)));
        let mut r = BufReader::with_capacity(1 << 16, packed.clone());
        let data: Box<dyn Read + 'a> = match e.method {
            STORED => Box::new(r),
            DEFLATE => Box::new(Inflate::new(r)),
            9 => Box::new(Inflate::deflate64(r)),
            12 => Box::new(bzip2::Reader::new(r)),
            14 => {
                let mut h = [0; 9];
                r.read_exact(&mut h)?;
                if u16_at(&h, 2) != 5 {
                    return Err(bad());
                }
                Box::new(lzma::Reader::new(r, h[4], u32_at(&h, 5), Some(e.size))?)
            }
            20 | 93 => Box::new(zstd::Reader::new(r)),
            95 => Box::new(xz::Reader::new(r)),
            98 if e.size > 0 => Box::new(ppmd::ReaderI::new(r, e.size)?),
            98 => Box::new(io::empty()),
            m => return Err(io::Error::new(io::ErrorKind::Unsupported, format!("unsupported zip method: {m}"))),
        };
        Ok(Box::new(Checked { data, packed, left: e.size, crc: Crc::new(), sure: e.crc, done: false }))
    }
}

/// The packed bytes, for a decoder and for whoever reads what it leaves.
struct Shared<'a>(Rc<RefCell<Box<dyn Read + 'a>>>);

impl Clone for Shared<'_> {
    fn clone(&self) -> Self {
        Shared(self.0.clone())
    }
}

impl Read for Shared<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.borrow_mut().read(buf)
    }
}

/// Holds the data against the size and the checksum.
struct Checked<'a> {
    data: Box<dyn Read + 'a>,
    packed: Shared<'a>,
    left: u64,
    crc: Crc,
    sure: Option<u32>,
    done: bool,
}

impl Read for Checked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            if !self.done {
                if self.sure.is_some_and(|c| c != self.crc.value()) {
                    return Err(bad());
                }
                // A cipher checks at the end.
                io::copy(&mut self.packed, &mut io::sink())?;
                self.done = true;
            }
            return Ok(0);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.left) as usize;
        let n = self.data.read(&mut buf[..n])?;
        if n == 0 {
            return Err(bad());
        }
        self.crc.update(&buf[..n]);
        self.left -= n as u64;
        Ok(n)
    }
}

/// AES with 256 bits, on the way out.
pub trait Seal {
    /// What stands before the data.
    fn head(&mut self) -> Vec<u8>;
    fn cover(&mut self, b: &mut [u8]) -> io::Result<()>;
    /// What stands behind it.
    fn tail(&mut self) -> io::Result<Vec<u8>>;
}

pub struct Meta<'a> {
    /// Without '/' at the end.
    pub name: &'a str,
    pub is_dir: bool,
    pub modified: Option<SystemTime>,
    /// Unix permissions.
    pub mode: u32,
    /// The size it is likely to have.
    pub size: u64,
}

pub struct Writer<W: Write> {
    to: W,
    at: u64,
    central: Vec<u8>,
    count: u64,
}

/// Counts and seals what goes to the archive.
struct Out<'a, 'b, W> {
    to: &'a mut W,
    seal: Option<&'b mut dyn Seal>,
    n: u64,
    buf: Vec<u8>,
}

impl<W: Write> Write for Out<'_, '_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let b = &b[..b.len().min(1 << 16)];
        match &mut self.seal {
            None => self.to.write_all(b)?,
            Some(s) => {
                self.buf.clear();
                self.buf.extend(b);
                s.cover(&mut self.buf)?;
                self.to.write_all(&self.buf)?;
            }
        }
        self.n += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn put(b: &mut Vec<u8>, v: impl Into<u64>, n: usize) {
    b.extend(&v.into().to_le_bytes()[..n]);
}

/// The value for a field of 4 bytes.
fn low(v: u64) -> u64 {
    v.min(BIG)
}

impl<W: Write + Seek> Writer<W> {
    /// `to` is at its start.
    pub fn new(to: W) -> Self {
        Writer { to, at: 0, central: Vec::new(), count: 0 }
    }

    /// `level`: 0 (stored) to 9.
    pub fn add(&mut self, m: &Meta, level: u8, data: &mut dyn Read, mut seal: Option<&mut dyn Seal>) -> io::Result<()> {
        if m.is_dir {
            seal = None;
        }
        let large = m.size >= 0xf000_0000;
        let method = if level == 0 || m.is_dir { STORED } else { DEFLATE };
        let sealed = seal.is_some();
        let mut extra = Vec::new();
        if sealed {
            put(&mut extra, 0x9901u16, 2);
            put(&mut extra, 7u16, 2);
            extra.extend([2, 0, b'A', b'E', 3]);
            put(&mut extra, method, 2);
        }
        let mut name = m.name.as_bytes().to_vec();
        if m.is_dir {
            name.push(b'/');
        }
        if name.len() > 0xffff {
            return Err(io::ErrorKind::InvalidFilename.into());
        }

        // From the needed version to the length of the name.
        let head = |crc: u32, packed: u64, size: u64| {
            let mut b = Vec::new();
            put(&mut b, if sealed { 51u16 } else if large || packed.max(size).max(self.at) >= BIG { 45 } else { 20 }, 2);
            put(&mut b, if m.name.is_ascii() { 0 } else { UTF8 } | sealed as u16, 2);
            put(&mut b, if sealed { AES } else { method }, 2);
            put(&mut b, m.modified.map_or(1 << 21 | 1 << 16, to_dos_time), 4);
            put(&mut b, crc, 4);
            put(&mut b, if large { BIG } else { packed }, 4);
            put(&mut b, if large { BIG } else { size }, 4);
            put(&mut b, name.len() as u16, 2);
            b
        };
        let local = |crc: u32, packed: u64, size: u64| {
            let mut b = LOCAL.to_le_bytes().to_vec();
            b.extend(head(crc, packed, size));
            put(&mut b, (extra.len() + if large { 20 } else { 0 }) as u16, 2);
            b.extend(&name);
            if large {
                put(&mut b, 1u16, 2);
                put(&mut b, 16u16, 2);
                put(&mut b, size, 8);
                put(&mut b, packed, 8);
            }
            b.extend(&extra);
            b
        };
        let first = local(0, 0, 0);
        self.to.write_all(&first)?;

        let mut packed = 0;
        if let Some(s) = &mut seal {
            let h = s.head();
            self.to.write_all(&h)?;
            packed += h.len() as u64;
        }
        let mut data = Summed { data, crc: Crc::new(), n: 0 };
        let mut out = Out { to: &mut self.to, seal, n: 0, buf: Vec::new() };
        if method == DEFLATE {
            let mut d = Deflate::new(&mut out, level);
            io::copy(&mut data, &mut d)?;
            d.finish()?;
        } else if !m.is_dir {
            io::copy(&mut data, &mut out)?;
        }
        packed += out.n;
        if let Some(s) = out.seal.take() {
            let t = s.tail()?;
            self.to.write_all(&t)?;
            packed += t.len() as u64;
        }
        if !large && packed.max(data.n) >= BIG {
            return Err(io::Error::other(format!("{} has grown", m.name)));
        }

        let crc = if sealed { 0 } else { data.crc.value() };
        let end = self.at + first.len() as u64 + packed;
        self.to.seek(SeekFrom::Start(self.at))?;
        self.to.write_all(&local(crc, packed, data.n))?;
        self.to.seek(SeekFrom::Start(end))?;

        // What did not fit in 4 bytes.
        let mut wide = Vec::new();
        if large {
            put(&mut wide, data.n, 8);
            put(&mut wide, packed, 8);
        }
        if self.at >= BIG {
            put(&mut wide, self.at, 8);
        }
        let kind = if m.is_dir { 0o040000 } else { 0o100000 };
        let attributes = (kind | m.mode & 0o7777) << 16 | if m.is_dir { 0x10 } else { 0 };
        let h = head(crc, packed, data.n);
        let c = &mut self.central;
        put(c, CENTRAL, 4);
        // Made on Unix: the attributes are its own.
        c.extend([h[0], 3]);
        c.extend(h);
        put(c, (extra.len() + if wide.is_empty() { 0 } else { 4 + wide.len() }) as u16, 2);
        // Comment, disk, inner attributes.
        c.extend([0; 6]);
        put(c, attributes, 4);
        put(c, low(self.at), 4);
        c.extend(name);
        if !wide.is_empty() {
            put(c, 1u16, 2);
            put(c, wide.len() as u16, 2);
            c.extend(wide);
        }
        c.extend(extra);
        self.at = end;
        self.count += 1;
        Ok(())
    }

    /// Takes an entry over as it is.
    pub fn copy<R: Read + Seek>(&mut self, a: &mut Archive<R>, i: usize) -> io::Result<()> {
        let mut h = a.local(i)?;
        let e = &a.entries[i];
        let record = &a.central[e.record.0..e.record.1];
        let large = e.size.max(e.packed) >= BIG;
        let mut wide = Vec::new();
        if large {
            put(&mut wide, e.size, 8);
            put(&mut wide, e.packed, 8);
        }
        // The extra block without its zip64 field, and with that of now.
        let extra = |b: &[u8], wide: &[u8]| {
            let mut v = Vec::new();
            if !wide.is_empty() {
                put(&mut v, 1u16, 2);
                put(&mut v, wide.len() as u16, 2);
                v.extend(wide);
            }
            fields(b).filter(|(id, ..)| *id != 1).for_each(|(_, f, _)| v.extend(f));
            v
        };
        let sizes = |b: &mut [u8], at: usize| {
            b[at..at + 4].copy_from_slice(&(if large { BIG } else { e.packed } as u32).to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&(if large { BIG } else { e.size } as u32).to_le_bytes());
        };

        let crc = u32_at(record, 16);
        h[14..18].copy_from_slice(&crc.to_le_bytes());
        sizes(&mut h, 18);
        let name_end = 30 + u16_at(&h, 26) as usize;
        let x = extra(&h[name_end..], &wide);
        h.truncate(name_end);
        h.extend(&x);
        h[28..30].copy_from_slice(&(x.len() as u16).to_le_bytes());
        self.to.write_all(&h)?;
        if io::copy(&mut a.from.by_ref().take(e.packed), &mut self.to)? != e.packed {
            return Err(bad());
        }
        let mut later = Vec::new();
        // Of the local header: the two may differ.
        if u16_at(&h, 6) & LATER != 0 {
            put(&mut later, DESCRIPTOR, 4);
            put(&mut later, crc, 4);
            put(&mut later, e.packed, if large { 8 } else { 4 });
            put(&mut later, e.size, if large { 8 } else { 4 });
            self.to.write_all(&later)?;
        }

        if self.at >= BIG {
            put(&mut wide, self.at, 8);
        }
        let (name_end, extra_end) = (46 + u16_at(record, 28) as usize, 46 + u16_at(record, 28) as usize + u16_at(record, 30) as usize);
        let mut c = record[..name_end].to_vec();
        let x = extra(&record[name_end..extra_end], &wide);
        sizes(&mut c, 20);
        c[30..32].copy_from_slice(&(x.len() as u16).to_le_bytes());
        c[34..36].fill(0);
        c[42..46].copy_from_slice(&(low(self.at) as u32).to_le_bytes());
        c.extend(x);
        c.extend(&record[extra_end..]);
        self.central.extend(c);
        self.at += h.len() as u64 + e.packed + later.len() as u64;
        self.count += 1;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.to.write_all(&self.central)?;
        let size = self.central.len() as u64;
        let mut b = Vec::new();
        if self.count >= 0xffff || size >= BIG || self.at >= BIG {
            put(&mut b, END64, 4);
            put(&mut b, 44u64, 8);
            b.extend([45, 3, 45, 0]);
            b.extend([0; 8]);
            for v in [self.count, self.count, size, self.at] {
                put(&mut b, v, 8);
            }
            put(&mut b, END64_AT, 4);
            put(&mut b, 0u32, 4);
            put(&mut b, self.at + size, 8);
            put(&mut b, 1u32, 4);
        }
        put(&mut b, END, 4);
        put(&mut b, 0u32, 4);
        put(&mut b, self.count.min(0xffff), 2);
        put(&mut b, self.count.min(0xffff), 2);
        put(&mut b, low(size), 4);
        put(&mut b, low(self.at), 4);
        put(&mut b, 0u16, 2);
        self.to.write_all(&b)?;
        self.to.flush()?;
        Ok(self.to)
    }
}

struct Summed<'a> {
    data: &'a mut dyn Read,
    crc: Crc,
    n: u64,
}

impl Read for Summed<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(buf)?;
        self.crc.update(&buf[..n]);
        self.n += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn all(a: &mut Archive<Cursor<Vec<u8>>>, i: usize) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        a.data(i, |_, _, r| Ok(r))?.read_to_end(&mut v).map(|_| v)
    }

    fn text(n: u32) -> Vec<u8> {
        (0..n).flat_map(|i| format!("{} line, ", i * i % 1000).into_bytes()).collect()
    }

    fn meta(name: &str, size: u64) -> Meta<'_> {
        Meta { name, is_dir: false, modified: Local::when(2024, 5, 6, 7, 8, 10), mode: 0o640, size }
    }

    struct Xor(u8);

    impl Seal for Xor {
        fn head(&mut self) -> Vec<u8> {
            vec![1; 18]
        }
        fn cover(&mut self, b: &mut [u8]) -> io::Result<()> {
            b.iter_mut().for_each(|b| *b ^= self.0);
            Ok(())
        }
        fn tail(&mut self) -> io::Result<Vec<u8>> {
            Ok(vec![2; 10])
        }
    }

    struct Plain<R>(R);

    impl<R: Read> Read for Plain<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            buf[..n].iter_mut().for_each(|b| *b ^= 9);
            Ok(n)
        }
    }

    fn sample() -> Vec<u8> {
        let mut w = Writer::new(Cursor::new(Vec::new()));
        w.add(&Meta { is_dir: true, ..meta("dir", 0) }, 6, &mut io::empty(), None).unwrap();
        w.add(&meta("dir/a.txt", 0), 6, &mut &text(3000)[..], None).unwrap();
        w.add(&meta("árvíz.bin", 0), 0, &mut &b"stored"[..], None).unwrap();
        w.add(&meta("large", 0xffff_ffff), 1, &mut &b"not that large"[..], None).unwrap();
        w.add(&meta("secret", 0), 6, &mut &text(200)[..], Some(&mut Xor(9))).unwrap();
        w.add(&meta("empty", 0), 9, &mut io::empty(), None).unwrap();
        w.finish().unwrap().into_inner()
    }

    fn check(z: Vec<u8>) {
        let mut a = Archive::new(Cursor::new(z)).unwrap();
        let names: Vec<_> = a.entries.iter().map(|e| (e.name.as_str(), e.is_dir, e.size)).collect();
        assert_eq!(names, [("dir/", true, 0), ("dir/a.txt", false, text(3000).len() as u64), ("árvíz.bin", false, 6), ("large", false, 14), ("secret", false, text(200).len() as u64), ("empty", false, 0)]);
        assert!(a.entries.iter().all(|e| e.modified == Local::when(2024, 5, 6, 7, 8, 10)));
        assert!(all(&mut a, 1).unwrap() == text(3000));
        assert_eq!(all(&mut a, 2).unwrap(), b"stored");
        assert_eq!(all(&mut a, 3).unwrap(), b"not that large");
        assert_eq!(all(&mut a, 5).unwrap(), b"");
        assert_eq!(a.entries[4].cipher, Some(Cipher::Aes { bits: 256 }));
        let mut v = Vec::new();
        a.data(4, |_, packed, mut r| {
            io::copy(&mut r.by_ref().take(18), &mut io::sink())?;
            Ok(Box::new(Plain(r.take(packed - 28))))
        })
        .unwrap()
        .read_to_end(&mut v)
        .unwrap();
        assert!(v == text(200));
    }

    #[test]
    fn round_trip() {
        let z = sample();
        check(z.clone());
        // Behind something else, and with a comment.
        check([&b"program"[..], &z].concat());
        let mut c = z.clone();
        let n = c.len();
        c[n - 2..].copy_from_slice(&5u16.to_le_bytes());
        c.extend(b"hello");
        check(c);
        assert!(Archive::new(Cursor::new(z[..z.len() - 1].to_vec())).is_err());
        assert!(Archive::new(Cursor::new(Vec::new())).is_err());
        let empty = Writer::new(Cursor::new(Vec::new())).finish().unwrap();
        assert!(Archive::new(empty).unwrap().entries.is_empty());
    }

    #[test]
    fn copied_as_they_are() {
        let mut a = Archive::new(Cursor::new(sample())).unwrap();
        let mut w = Writer::new(Cursor::new(Vec::new()));
        for i in 0..a.entries.len() {
            w.copy(&mut a, i).unwrap();
        }
        check(w.finish().unwrap().into_inner());
    }

    #[test]
    fn damage() {
        let z = sample();
        let mut a = Archive::new(Cursor::new(z.clone())).unwrap();
        let at = a.entries[1].at as usize + 60;
        a.from.get_mut()[at] ^= 1;
        assert!(all(&mut a, 1).is_err());
        for at in 0..z.len() {
            let mut b = z.clone();
            b[at] ^= 0x41;
            if let Ok(mut a) = Archive::new(Cursor::new(b)) {
                (0..a.entries.len()).for_each(|i| drop(all(&mut a, i)));
            }
        }
    }

    /// More entries than two bytes can count.
    #[test]
    fn many_entries() {
        let mut w = Writer::new(Cursor::new(Vec::new()));
        for i in 0..70_000 {
            w.add(&meta(&i.to_string(), 0), 0, &mut io::empty(), None).unwrap();
        }
        let a = Archive::new(w.finish().unwrap()).unwrap();
        assert_eq!(a.entries.len(), 70_000);
        assert_eq!(a.entries[69_999].name, "69999");
    }

    #[test]
    fn old_names() {
        assert_eq!(name_of(b"\x82t\x94.txt", 0, &[]), "étö.txt");
        assert_eq!(name_of("ő".as_bytes(), 0, &[]), "ő");
        let mut x = vec![0x75, 0x70, 7, 0, 1];
        x.extend(crc::hash(b"\x8b").to_le_bytes());
        x.extend("ő".as_bytes());
        assert_eq!(name_of(b"\x8b", 0, &x), "ő");
    }
}
