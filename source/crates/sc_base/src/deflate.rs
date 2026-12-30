//! Deflate (RFC 1951), raw, in a zlib frame (RFC 1950) or in gzip (RFC 1952), of data in
//! memory and of streams; Deflate64 for reading only.
//! What is unpacked may be untrusted: damage gives an error, and a result in memory never
//! grows past the limit the caller sets.

use crate::crc::Crc;
use std::io::{self, Read, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Damaged(&'static str),
    /// It unpacks to more than the limit.
    TooLarge,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::Damaged(e) => e,
            Error::TooLarge => "too large",
        })
    }
}

impl std::error::Error for Error {}

/// Unpacks raw deflate data into at most `max_out` bytes. What follows its end is ignored.
pub fn inflate(data: &[u8], max_out: usize) -> Result<Vec<u8>, Error> {
    let mut out = first_room(data, max_out);
    match unpack(data, 0, &mut out, max_out).map_err(Error::Damaged)? {
        Some(_) => Ok(out),
        None => Err(Error::TooLarge),
    }
}

/// `inflate` for data in a zlib frame; its checksum has to hold.
pub fn inflate_zlib(data: &[u8], max_out: usize) -> Result<Vec<u8>, Error> {
    let mut out = first_room(data, max_out);
    if unzlib(data, &mut out, max_out).map_err(Error::Damaged)? { Ok(out) } else { Err(Error::TooLarge) }
}

/// Packs `data` as raw deflate. `level` runs from 0 (stored) and 1 (fastest) to 9 (smallest).
pub fn deflate(data: &[u8], level: u8) -> Vec<u8> {
    let mut w = BitWriter::default();
    pack(&mut w, data, level, PART);
    w.out
}

/// `deflate` in a zlib frame.
pub fn deflate_zlib(data: &[u8], level: u8) -> Vec<u8> {
    let speed = match level {
        0 | 1 => 0x01,
        2..=5 => 0x5e,
        6 => 0x9c,
        _ => 0xda,
    };
    let mut w = BitWriter { out: vec![0x78, speed], ..Default::default() };
    pack(&mut w, data, level, PART);
    w.out.extend(adler32(data).to_be_bytes());
    w.out
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    // The longest run whose sums fit 32 bits is 5552 bytes; lanes of 16 add up apart.
    for part in data.chunks(5536) {
        let (blocks, tail) = part.as_chunks::<16>();
        let (mut sum, mut before) = ([0u32; 16], [0u32; 16]);
        for block in blocks {
            for i in 0..16 {
                before[i] += sum[i];
                sum[i] += block[i] as u32;
            }
        }
        b += a * (blocks.len() * 16) as u32;
        for i in 0..16 {
            b += before[i] * 16 + sum[i] * (16 - i as u32);
            a += sum[i];
        }
        for &v in tail {
            a += v as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

// ---- inflate ----

const LEN_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
/// The order the lengths of the code length code are sent in.
const CLEN_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

// A table entry: bits 0..5 the bits to drop, 5..8 its kind, 8..16 the count of extra bits,
// 16..32 the base value. A link holds the bits and the offset of a second table. 0 is no code.
const CUT: &str = "the data is cut";

const LITERAL: u32 = 0x80;
const COPY: u32 = 0x40;
const LINK: u32 = 0x20;
const END: u32 = LITERAL | COPY;
const KIND: u32 = END | LINK;

struct Bits<'a> {
    src: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
    /// Nothing comes after `src`.
    whole: bool,
}

/// Input this long holds the largest block header, or a length with its distance.
const AHEAD: usize = 1024;

impl Bits<'_> {
    /// At least 56 bits, unless the input ends.
    #[inline(always)]
    fn refill(&mut self) {
        if let Some(b) = self.src.get(self.pos..).and_then(|s| s.first_chunk::<8>()) {
            // Bits above `n` are the next bytes already; reading them again changes nothing.
            self.buf |= u64::from_le_bytes(*b) << self.n;
            self.pos += (63 - self.n as usize) >> 3;
            self.n |= 56;
        } else {
            while self.n < 56 && self.pos < self.src.len() {
                self.buf |= (self.src[self.pos] as u64) << self.n;
                self.pos += 1;
                self.n += 8;
            }
        }
    }

    #[inline(always)]
    fn take(&mut self, k: u32) -> Result<(), &'static str> {
        if k > self.n {
            return Err(CUT);
        }
        self.buf >>= k;
        self.n -= k;
        Ok(())
    }

    fn get(&mut self, k: u32) -> Result<usize, &'static str> {
        if self.n < k {
            self.refill();
        }
        let v = self.buf & ((1 << k) - 1);
        self.take(k)?;
        Ok(v as usize)
    }

    /// Drops the rest of the byte and gives back the whole bytes read ahead.
    fn align(&mut self) {
        self.pos -= (self.n / 8) as usize;
        self.buf = 0;
        self.n = 0;
    }
}

/// Fills `table` from code lengths: 1 << `first` entries, then the second tables. `entry`
/// gives a symbol's entry without its bit count.
fn code_table(lens: &[u8], first: u32, table: &mut Vec<u32>, entry: impl Fn(usize) -> u32) -> Result<(), &'static str> {
    let mut count = [0u32; 16];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let max = (1..16).rev().find(|&l| count[l as usize] > 0).unwrap_or(0) as u32;
    let mut next = [0u32; 16];
    let mut code = 0u32;
    for l in 1..16 {
        next[l] = code;
        code = (code + count[l]) << 1;
        if code > 2 << l {
            return Err("bad code lengths");
        }
    }
    // Only a lone code of one bit, or no code at all, may leave bit patterns unused.
    if code != 1 << 16 && max > 1 {
        return Err("bad code lengths");
    }
    table.clear();
    table.resize(1 << first, 0);
    for (sym, &l) in lens.iter().enumerate().filter(|(_, l)| **l > 0) {
        let l = l as u32;
        let code = next[l as usize];
        next[l as usize] += 1;
        let rev = (code.reverse_bits() >> (32 - l)) as usize;
        let e = entry(sym);
        let e = if e == 0 { 0 } else { e | l };
        if l <= first {
            table[rev..1 << first].iter_mut().step_by(1 << l).for_each(|t| *t = e);
        } else {
            let root = rev & ((1 << first) - 1);
            let bits = max - first;
            if table[root] == 0 {
                table[root] = (table.len() as u32) << 16 | bits << 8 | LINK | first;
                table.resize(table.len() + (1 << bits), 0);
            }
            let at = (table[root] >> 16) as usize;
            table[at..at + (1 << bits)][rev >> first..].iter_mut().step_by(1 << (l - first)).for_each(|t| *t = e);
        }
    }
    Ok(())
}

const LIT_BITS: u32 = 11;
const DIST_BITS: u32 = 8;

fn lit_entry(sym: usize) -> u32 {
    match sym {
        0..256 => (sym as u32) << 16 | LITERAL,
        256 => END,
        _ => LEN_BASE.get(sym - 257).map_or(0, |&b| (b as u32) << 16 | (LEN_EXTRA[sym - 257] as u32) << 8 | COPY),
    }
}

fn dist_entry(sym: usize) -> u32 {
    DIST_BASE.get(sym).map_or(0, |&b| (b as u32) << 16 | (DIST_EXTRA[sym] as u32) << 8 | COPY)
}

/// Deflate64: the last length has 16 extra bits, and two more distances reach back 64 KB.
fn lit_entry64(sym: usize) -> u32 {
    if sym == 285 { 3 << 16 | 16 << 8 | COPY } else { lit_entry(sym) }
}

fn dist_entry64(sym: usize) -> u32 {
    match sym {
        30 => 32769 << 16 | 14 << 8 | COPY,
        31 => 49153 << 16 | 14 << 8 | COPY,
        _ => dist_entry(sym),
    }
}

/// The room to start with.
fn first_room(data: &[u8], max: usize) -> Vec<u8> {
    vec![0; data.len().saturating_mul(4).min(max)]
}

/// Makes `out` longer. False when it is at `max` already.
#[cold]
fn grow(out: &mut Vec<u8>, max: usize) -> bool {
    let more = out.len() < max;
    if more {
        out.resize(out.len().max(2048).saturating_mul(2).min(max), 0);
    }
    more
}

/// Unpacks a zlib frame like `unpack` and checks its sum. False when there is more than `max`.
fn unzlib(src: &[u8], out: &mut Vec<u8>, max: usize) -> Result<bool, &'static str> {
    match src {
        [a, b, ..] if a & 15 == 8 && a >> 4 <= 7 && b & 0x20 == 0 && (*a as u32 * 256 + *b as u32).is_multiple_of(31) => {}
        _ => return Err("bad compression header"),
    }
    let Some(end) = unpack(src, 2, out, max)? else { return Ok(false) };
    if src.get(end..end + 4).is_none_or(|sum| sum != adler32(out).to_be_bytes()) {
        return Err("checksum mismatch");
    }
    Ok(true)
}

/// Unpacks `src` from `pos` over `out`, whose length is the room at hand; it grows up to
/// `max` and ends as long as the data. Gives the place after the data, None when there is
/// more than `max`.
fn unpack(src: &[u8], pos: usize, out: &mut Vec<u8>, max: usize) -> Result<Option<usize>, &'static str> {
    let mut b = Bits { src, pos, buf: 0, n: 0, whole: true };
    let mut codes = Codes::default();
    let mut at = 0;
    loop {
        let (last, stored) = codes.head(&mut b)?;
        if let Some(len) = stored {
            let data = src.get(b.pos..b.pos + len).ok_or(CUT)?;
            while at + len > out.len() {
                if !grow(out, max) {
                    return Ok(None);
                }
            }
            out[at..at + len].copy_from_slice(data);
            at += len;
            b.pos += len;
        } else {
            while !matches!(codes.block(&mut b, out, &mut at)?, Step::End) {
                if !grow(out, max) {
                    return Ok(None);
                }
            }
        }
        if last {
            break;
        }
    }
    out.truncate(at);
    b.align();
    Ok(Some(b.pos))
}

/// Why a block's data stopped.
enum Step {
    End,
    /// No room for the next symbol.
    Full,
    /// The next symbol may not be there as a whole.
    Hungry,
}

/// The codes of the current block.
#[derive(Default)]
struct Codes {
    lit: Vec<u32>,
    dist: Vec<u32>,
    /// Deflate64.
    wide: bool,
}

impl Codes {
    /// Reads a block's header: whether it is the last one, and the length when it is stored.
    fn head(&mut self, b: &mut Bits) -> Result<(bool, Option<usize>), &'static str> {
        let last = b.get(1)? == 1;
        match b.get(2)? {
            0 => {
                b.align();
                let (len, inv) = (b.get(16)?, b.get(16)?);
                b.align();
                if len != inv ^ 0xffff {
                    return Err("bad stored block");
                }
                return Ok((last, Some(len)));
            }
            1 => {
                let mut lens = [8u8; 288];
                lens[144..256].fill(9);
                lens[256..280].fill(7);
                self.set(&lens, &[5; 32])?;
            }
            2 => {
                let (nl, nd, nc) = (b.get(5)? + 257, b.get(5)? + 1, b.get(4)? + 4);
                if nl > 286 || nd > if self.wide { 32 } else { 30 } {
                    return Err("too many codes");
                }
                let mut clens = [0u8; 19];
                for &i in &CLEN_ORDER[..nc] {
                    clens[i] = b.get(3)? as u8;
                }
                code_table(&clens, 7, &mut self.lit, |s| (s as u32) << 16 | LITERAL)?;
                let mut lens = [0u8; 286 + 32];
                let mut i = 0;
                while i < nl + nd {
                    b.refill();
                    let e = self.lit[(b.buf & 127) as usize];
                    if e == 0 {
                        return Err("bad code");
                    }
                    b.take(e & 31)?;
                    let (v, n) = match e >> 16 {
                        16 if i > 0 => (lens[i - 1], 3 + b.get(2)?),
                        16 => return Err("bad code lengths"),
                        17 => (0, 3 + b.get(3)?),
                        18 => (0, 11 + b.get(7)?),
                        v => (v as u8, 1),
                    };
                    lens[..nl + nd].get_mut(i..i + n).ok_or("bad code lengths")?.fill(v);
                    i += n;
                }
                if lens[256] == 0 {
                    return Err("no end of block code");
                }
                self.set(&lens[..nl], &lens[nl..nl + nd])?;
            }
            _ => return Err("bad block type"),
        }
        Ok((last, None))
    }

    fn set(&mut self, lit: &[u8], dist: &[u8]) -> Result<(), &'static str> {
        let wide = self.wide;
        code_table(lit, LIT_BITS, &mut self.lit, |s| if wide { lit_entry64(s) } else { lit_entry(s) })?;
        code_table(dist, DIST_BITS, &mut self.dist, |s| if wide { dist_entry64(s) } else { dist_entry(s) })
    }

    fn block(&self, b: &mut Bits, out: &mut [u8], pos: &mut usize) -> Result<Step, &'static str> {
        if self.wide { self.symbols::<true>(b, out, pos) } else { self.symbols::<false>(b, out, pos) }
    }

    /// Unpacks into `out` from `pos` on. Can be called again after anything but the end.
    fn symbols<const WIDE: bool>(&self, b: &mut Bits, out: &mut [u8], pos: &mut usize) -> Result<Step, &'static str> {
        let (lit, dist) = (&self.lit[..], &self.dist[..]);
        let lit_first: &[u32; 1 << LIT_BITS] = lit.first_chunk().ok_or("bad table")?;
        let dist_first: &[u32; 1 << DIST_BITS] = dist.first_chunk().ok_or("bad table")?;
        let link = |table: &[u32], e: u32, buf: u64| table[(e >> 16) as usize + (buf >> (e & 31)) as usize % (1 << (e >> 8 & 31))];
        let extra = |e: u32, buf: u64| (buf >> (e & 31)) as usize & ((1 << (e >> 8 & 31)) - 1);
        let mut at = *pos;
        let end = loop {
            // A length and a distance take 48 bits at most (Deflate64: 60).
            if b.n < 48 {
                b.refill();
                if !b.whole && b.src.len() - b.pos < 8 {
                    break Step::Hungry;
                }
            }
            let mut e = lit_first[(b.buf & ((1 << LIT_BITS) - 1)) as usize];
            if e & KIND == LINK {
                e = link(lit, e, b.buf);
            }
            match e & KIND {
                LITERAL => {
                    if at == out.len() {
                        break Step::Full;
                    }
                    b.take(e & 31)?;
                    out[at] = (e >> 16) as u8;
                    at += 1;
                    // More of them from the bits at hand.
                    while b.n >= LIT_BITS {
                        let e = lit_first[(b.buf & ((1 << LIT_BITS) - 1)) as usize];
                        let (LITERAL, Some(d)) = (e & KIND, out.get_mut(at)) else { break };
                        b.take(e & 31)?;
                        *d = (e >> 16) as u8;
                        at += 1;
                    }
                }
                COPY => {
                    let before = (b.pos, b.buf, b.n);
                    let len = (e >> 16) as usize + extra(e, b.buf);
                    b.take((e & 31) + (e >> 8 & 31))?;
                    if WIDE {
                        b.refill();
                    }
                    let mut e = dist_first[(b.buf & ((1 << DIST_BITS) - 1)) as usize];
                    if e & KIND == LINK {
                        e = link(dist, e, b.buf);
                    }
                    if e == 0 {
                        return Err("bad code");
                    }
                    let d = (e >> 16) as usize + extra(e, b.buf);
                    b.take((e & 31) + (e >> 8 & 31))?;
                    if d > at {
                        return Err("bad distance");
                    }
                    if len > out.len() - at {
                        (b.pos, b.buf, b.n) = before;
                        break Step::Full;
                    }
                    copy(out, at, d, len);
                    at += len;
                }
                END => {
                    b.take(e & 31)?;
                    break Step::End;
                }
                _ => return Err("bad code"),
            }
        };
        *pos = at;
        Ok(end)
    }
}

/// Unpacks a stream of raw deflate data.
pub struct Inflate<R> {
    from: R,
    input: Vec<u8>,
    /// Bytes of `input` that are data.
    len: usize,
    /// Where `Bits` stands in it.
    bits: (usize, u64, u32),
    whole: bool,
    codes: Codes,
    now: Now,
    last: bool,
    /// What was unpacked: up to 64 KB handed over already, then what was not.
    out: Vec<u8>,
    given: usize,
    at: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Now {
    Head,
    Codes,
    Stored(usize),
    Done,
}

const HISTORY: usize = 1 << 16;
/// Room for the history, the longest copy and a good deal more.
const OUT: usize = HISTORY * 4;

impl<R: Read> Inflate<R> {
    pub fn new(from: R) -> Self {
        Inflate {
            from,
            input: vec![0; 1 << 16],
            len: 0,
            bits: (0, 0, 0),
            whole: false,
            codes: Codes::default(),
            now: Now::Head,
            last: false,
            out: vec![0; OUT],
            given: 0,
            at: 0,
        }
    }

    pub fn deflate64(from: R) -> Self {
        let mut s = Inflate::new(from);
        s.codes.wide = true;
        s
    }

    /// Has at least `AHEAD` bytes in `input`, unless the stream ends.
    fn feed(&mut self) -> io::Result<()> {
        if self.whole || self.len - self.bits.0 >= AHEAD {
            return Ok(());
        }
        // The last 8 bytes may be given back.
        let gone = self.bits.0.saturating_sub(8);
        self.input.copy_within(gone..self.len, 0);
        self.len -= gone;
        self.bits.0 -= gone;
        while self.len - self.bits.0 < AHEAD {
            match self.from.read(&mut self.input[self.len..]) {
                Ok(0) => {
                    self.whole = true;
                    break;
                }
                Ok(n) => self.len += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Unpacks some more; false at the end of the data.
    fn more(&mut self) -> io::Result<bool> {
        if self.at > HISTORY * 2 {
            self.out.copy_within(self.at - HISTORY..self.at, 0);
            self.at = HISTORY;
        }
        self.given = self.at;
        while self.given == self.at {
            if self.now == Now::Done {
                return Ok(false);
            }
            self.feed()?;
            let (pos, buf, n) = self.bits;
            let mut b = Bits { src: &self.input[..self.len], pos, buf, n, whole: self.whole };
            let next = match self.now {
                Now::Head => self.codes.head(&mut b).map(|(last, stored)| {
                    self.last = last;
                    stored.map_or(Now::Codes, Now::Stored)
                }),
                Now::Codes => self.codes.block(&mut b, &mut self.out, &mut self.at).map(|s| if matches!(s, Step::End) { self.after() } else { Now::Codes }),
                Now::Stored(0) => Ok(self.after()),
                Now::Stored(left) => {
                    let n = left.min(b.src.len() - b.pos).min(self.out.len() - self.at);
                    self.out[self.at..][..n].copy_from_slice(&b.src[b.pos..][..n]);
                    self.at += n;
                    b.pos += n;
                    if n == 0 { Err(CUT) } else { Ok(Now::Stored(left - n)) }
                }
                Now::Done => Ok(Now::Done),
            };
            if matches!(next, Ok(Now::Done)) {
                b.align();
            }
            self.bits = (b.pos, b.buf, b.n);
            self.now = next.map_err(bad)?;
        }
        Ok(true)
    }

    fn after(&self) -> Now {
        if self.last { Now::Done } else { Now::Head }
    }

    /// The next `N` bytes after the end of the data; None when the stream ends first.
    fn follow<const N: usize>(&mut self) -> io::Result<Option<[u8; N]>> {
        self.feed()?;
        let v = self.input[self.bits.0..self.len].first_chunk().copied();
        self.bits.0 += if v.is_some() { N } else { 0 };
        Ok(v)
    }
}

fn bad(e: &'static str) -> io::Error {
    io::Error::new(if e == CUT { io::ErrorKind::UnexpectedEof } else { io::ErrorKind::InvalidData }, e)
}

impl<R: Read> Read for Inflate<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.given == self.at && !self.more()? {
            return Ok(0);
        }
        let n = buf.len().min(self.at - self.given);
        buf[..n].copy_from_slice(&self.out[self.given..][..n]);
        self.given += n;
        Ok(n)
    }
}

/// Unpacks gzip: all members, one after the other; their checksums have to hold.
pub struct Gunzip<R> {
    data: Inflate<R>,
    crc: Crc,
    size: u32,
    /// The first member's header has been read.
    begun: bool,
    done: bool,
}

impl<R: Read> Gunzip<R> {
    pub fn new(from: R) -> Self {
        Gunzip { data: Inflate { now: Now::Done, ..Inflate::new(from) }, crc: Crc::new(), size: 0, begun: false, done: false }
    }

    /// Reads a member's header; false when the stream ends instead.
    fn head(&mut self) -> io::Result<bool> {
        let d = &mut self.data;
        // Tapes and some copies are filled up with zeros.
        let mut first = d.follow::<1>()?;
        while self.begun && first == Some([0]) {
            first = d.follow()?;
        }
        if first.is_none() && self.begun {
            return Ok(false);
        }
        let mut sum = Crc::new();
        let mut byte = || -> io::Result<u8> {
            let v = match first.take() {
                Some(v) => v,
                None => d.follow()?.ok_or_else(|| bad(CUT))?,
            };
            sum.update(&v);
            Ok(v[0])
        };
        if (byte()?, byte()?, byte()?) != (0x1f, 0x8b, 8) {
            return Err(bad("bad gzip header"));
        }
        let flags = byte()?;
        for _ in 0..6 {
            byte()?;
        }
        if flags & 0xe0 != 0 {
            return Err(bad("bad gzip header"));
        }
        if flags & 4 != 0 {
            for _ in 0..byte()? as usize | (byte()? as usize) << 8 {
                byte()?;
            }
        }
        // The file's name, then a comment.
        for text in [8, 16] {
            while flags & text != 0 && byte()? != 0 {}
        }
        if flags & 2 != 0 && d.follow()?.ok_or_else(|| bad(CUT))? != (sum.value() as u16).to_le_bytes() {
            return Err(bad("checksum mismatch"));
        }
        self.begun = true;
        self.crc = Crc::new();
        self.size = 0;
        // The members do not see each other's data.
        d.at = 0;
        d.given = 0;
        d.now = Now::Head;
        Ok(true)
    }
}

impl<R: Read> Read for Gunzip<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while !self.done {
            if self.data.now != Now::Done || self.data.given < self.data.at {
                let n = self.data.read(buf)?;
                if n > 0 {
                    self.crc.update(&buf[..n]);
                    self.size = self.size.wrapping_add(n as u32);
                    return Ok(n);
                }
            }
            if self.begun {
                let end = self.data.follow::<8>()?.ok_or_else(|| bad(CUT))?;
                if end[..4] != self.crc.value().to_le_bytes() || end[4..] != self.size.to_le_bytes() {
                    return Err(bad("checksum mismatch"));
                }
            }
            self.done = !self.head()?;
        }
        Ok(0)
    }
}

/// Repeats `n` bytes from `d` bytes back, at `at`.
#[inline(always)]
fn copy(out: &mut [u8], at: usize, d: usize, n: usize) {
    if d >= 16 && at + n + 16 <= out.len() {
        // Whole steps; the bytes written past the end are overwritten later.
        let mut k = 0;
        while k < n {
            let mut v = [0u8; 16];
            v.copy_from_slice(&out[at - d + k..][..16]);
            out[at + k..][..16].copy_from_slice(&v);
            k += 16;
        }
    } else if d == 1 {
        let v = out[at - 1];
        out[at..at + n].fill(v);
    } else {
        // Each step doubles the repeated part.
        let mut done = 0;
        while done < n {
            let k = (d + done).min(n - done);
            out.copy_within(at - d..at - d + k, at + done);
            done += k;
        }
    }
}

// ---- writing ----

const WINDOW: usize = 1 << 15;
const HASH_BITS: u32 = 15;
/// Symbols in a block.
const BLOCK: usize = 1 << 15;
/// Places are kept in 32 bits: longer data is packed in parts of this size.
const PART: usize = 1 << 30;

/// How hard a level looks for matches.
struct Search {
    /// Older places looked at.
    chain: usize,
    /// A match this long ends the search.
    nice: usize,
    /// A match shorter than this is tried against one a byte later.
    lazy: usize,
    /// The places inside a match up to this long can start later ones.
    insert: usize,
}

const fn search(chain: usize, nice: usize, lazy: usize, insert: usize) -> Search {
    Search { chain, nice, lazy, insert }
}

/// Levels 1 to 9.
const LEVELS: [Search; 9] = [
    search(4, 8, 0, 4),
    search(8, 16, 0, 5),
    search(32, 32, 0, 6),
    search(16, 16, 4, 258),
    search(32, 32, 16, 258),
    search(128, 128, 32, 258),
    search(256, 128, 32, 258),
    search(1024, 258, 128, 258),
    search(4096, 258, 258, 258),
];

#[derive(Default)]
struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    n: u32,
}

impl BitWriter {
    /// `k` is at most 32.
    #[inline(always)]
    fn put(&mut self, v: u32, k: u32) {
        self.buf |= (v as u64) << self.n;
        self.n += k;
        if self.n >= 32 {
            self.out.extend((self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.n -= 32;
        }
    }

    fn align(&mut self) {
        let n = self.n.div_ceil(8) as usize;
        self.out.extend(&self.buf.to_le_bytes()[..n]);
        self.buf = 0;
        self.n = 0;
    }
}

/// The match finder: per hash the last place, per place the one before with its hash.
struct Chains {
    head: Vec<u32>,
    prev: Vec<u32>,
}

impl Chains {
    const NONE: u32 = u32::MAX;

    fn hash(d: &[u8], at: usize) -> Option<usize> {
        let &[a, b, c] = d.get(at..at + 3)?.first_chunk()?;
        Some((u32::from_le_bytes([a, b, c, 0]).wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS)) as usize)
    }

    #[inline(always)]
    fn insert(&mut self, d: &[u8], at: usize) -> u32 {
        let Some(h) = Chains::hash(d, at) else { return Chains::NONE };
        let old = std::mem::replace(&mut self.head[h], at as u32);
        self.prev[at % WINDOW] = old;
        old
    }

    /// Length and distance of the longest match at `at` over `least` bytes, from place `from` back.
    #[inline(always)]
    fn find(&self, d: &[u8], at: usize, mut from: u32, least: usize, how: &Search) -> (usize, usize) {
        let max = (d.len() - at).min(258);
        let mut best = (least.max(2), 0);
        if best.0 >= max {
            return (0, 0);
        }
        let here = &d[at..at + max];
        for _ in 0..how.chain {
            let p = from as usize;
            if from == Chains::NONE || p + WINDOW <= at {
                break;
            }
            let there = &d[p..p + max];
            if there[best.0] == here[best.0] && there[best.0 - 1] == here[best.0 - 1] && there[..2] == here[..2] {
                let n = common(there, here);
                // A far match of three costs more than its literals.
                if n > best.0 && (n > 3 || at - p <= 4096) {
                    best = (n, at - p);
                    if n >= how.nice.min(max) {
                        break;
                    }
                }
            }
            let older = self.prev[p % WINDOW];
            if older >= from {
                break;
            }
            from = older;
        }
        if best.1 == 0 { (0, 0) } else { best }
    }
}

#[inline(always)]
fn common(a: &[u8], b: &[u8]) -> usize {
    let mut n = 0;
    for (x, y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        let diff = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if diff != 0 {
            return n + (diff.trailing_zeros() / 8) as usize;
        }
        n += 8;
    }
    n + a[n..].iter().zip(&b[n..]).take_while(|(x, y)| x == y).count()
}

/// Writes `d` as a whole deflate stream, `part` bytes at a time.
fn pack(w: &mut BitWriter, d: &[u8], level: u8, part: usize) {
    let mut rest = d;
    loop {
        let (now, after) = rest.split_at(rest.len().min(part));
        match level {
            0 => write_stored(w, now, after.is_empty()),
            _ => Packer::new(level).run(w, now, true, after.is_empty()),
        }
        rest = after;
        if rest.is_empty() {
            break;
        }
    }
    w.align();
}

/// Turns data into blocks. Places are those of the slice `run` gets.
struct Packer {
    how: &'static Search,
    chains: Chains,
    /// Of the block being gathered: a literal, or length << 16 | distance.
    syms: Vec<u32>,
    /// Where that block starts.
    from: usize,
    at: usize,
    /// The match at `at` found while trying to beat the one before it.
    held: Option<(usize, usize)>,
}

impl Packer {
    fn new(level: u8) -> Self {
        Packer {
            how: &LEVELS[level.clamp(1, 9) as usize - 1],
            chains: Chains { head: vec![Chains::NONE; 1 << HASH_BITS], prev: vec![Chains::NONE; WINDOW] },
            syms: Vec::with_capacity(BLOCK + 1),
            from: 0,
            at: 0,
            held: None,
        }
    }

    /// Goes on in `d`: to its end when it is `whole`, else as far as no match can be cut.
    fn run(&mut self, w: &mut BitWriter, d: &[u8], whole: bool, last: bool) {
        let how = self.how;
        let chains = &mut self.chains;
        let syms = &mut self.syms;
        let mut at = self.at;
        let mut held = self.held;
        let end = if whole { d.len() } else { d.len().saturating_sub(MATCH_AHEAD) };
        while at < end {
            let (len, dist) = match held.take() {
                Some(m) => m,
                None => {
                    let c = chains.insert(d, at);
                    chains.find(d, at, c, 0, how)
                }
            };
            if len == 0 {
                syms.push(d[at] as u32);
                at += 1;
            } else {
                let mut inserted = 1;
                if len < how.lazy && at + 1 < d.len() {
                    let c = chains.insert(d, at + 1);
                    inserted = 2;
                    let better = chains.find(d, at + 1, c, len, how);
                    if better.0 > len {
                        held = Some(better);
                    }
                }
                if held.is_some() {
                    syms.push(d[at] as u32);
                    at += 1;
                } else {
                    syms.push((len as u32) << 16 | dist as u32);
                    if len <= how.insert {
                        for i in at + inserted..at + len {
                            chains.insert(d, i);
                        }
                    }
                    at += len;
                }
            }
            if syms.len() >= BLOCK {
                write_block(w, syms, &d[self.from..at], last && at == d.len());
                syms.clear();
                self.from = at;
            }
        }
        (self.at, self.held) = (at, held);
        if whole && (self.from < d.len() || d.is_empty() && last) {
            self.close(w, d, last);
        }
    }

    /// Ends the block being gathered.
    fn close(&mut self, w: &mut BitWriter, d: &[u8], last: bool) {
        write_block(w, &self.syms, &d[self.from..self.at], last);
        self.syms.clear();
        self.from = self.at;
    }

    /// The first `n` bytes of the data are gone. `n` divides by `WINDOW`.
    fn slide(&mut self, n: usize) {
        for p in self.chains.head.iter_mut().chain(&mut self.chains.prev) {
            *p = if *p == Chains::NONE || (*p as usize) < n { Chains::NONE } else { *p - n as u32 };
        }
        self.from -= n;
        self.at -= n;
    }
}

/// A match, one tried a byte later, and what their hashes read.
const MATCH_AHEAD: usize = 258 + 1 + 3;
/// Packed at a time.
const CHUNK: usize = 1 << 20;

/// Packs a stream as raw deflate. `finish` has to be called.
pub struct Deflate<W> {
    to: W,
    w: BitWriter,
    /// None: stored.
    packer: Option<Packer>,
    /// The window, then what is to be packed.
    data: Vec<u8>,
}

impl<W: Write> Deflate<W> {
    pub fn new(to: W, level: u8) -> Self {
        Deflate { to, w: BitWriter::default(), packer: (level > 0).then(|| Packer::new(level)), data: Vec::with_capacity(CHUNK + WINDOW * 2) }
    }

    fn go(&mut self, last: bool) -> io::Result<()> {
        match &mut self.packer {
            None => {
                write_stored(&mut self.w, &self.data, last);
                self.data.clear();
            }
            Some(p) => {
                p.run(&mut self.w, &self.data, last, last);
                if !last {
                    let n = p.at.saturating_sub(WINDOW) / WINDOW * WINDOW;
                    if p.from < n {
                        p.close(&mut self.w, &self.data, false);
                    }
                    p.slide(n);
                    self.data.drain(..n);
                }
            }
        }
        if last {
            self.w.align();
        }
        self.to.write_all(&self.w.out)?;
        self.w.out.clear();
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.go(true)?;
        Ok(self.to)
    }

    pub fn get_mut(&mut self) -> &mut W {
        &mut self.to
    }
}

impl<W: Write> Write for Deflate<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let full = CHUNK + WINDOW * 2;
        if self.data.len() >= full {
            self.go(false)?;
        }
        let n = buf.len().min(full - self.data.len());
        self.data.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    /// What waits for more data stays.
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// Packs a stream as gzip. `finish` has to be called.
pub struct Gzip<W> {
    data: Deflate<W>,
    crc: Crc,
    size: u32,
}

impl<W: Write> Gzip<W> {
    pub fn new(mut to: W, level: u8) -> io::Result<Self> {
        let speed = match level {
            9.. => 2,
            1 => 4,
            _ => 0,
        };
        to.write_all(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, speed, 255])?;
        Ok(Gzip { data: Deflate::new(to, level), crc: Crc::new(), size: 0 })
    }

    pub fn finish(self) -> io::Result<W> {
        let mut to = self.data.finish()?;
        to.write_all(&self.crc.value().to_le_bytes())?;
        to.write_all(&self.size.to_le_bytes())?;
        Ok(to)
    }
}

impl<W: Write> Write for Gzip<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.data.write(buf)?;
        self.crc.update(&buf[..n]);
        self.size = self.size.wrapping_add(n as u32);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.data.flush()
    }
}

fn write_stored(w: &mut BitWriter, raw: &[u8], last: bool) {
    let mut rest = raw;
    loop {
        let (now, after) = rest.split_at(rest.len().min(65535));
        w.put((last && after.is_empty()) as u32, 3);
        w.align();
        w.out.extend((now.len() as u16).to_le_bytes());
        w.out.extend((!(now.len() as u16)).to_le_bytes());
        w.out.extend_from_slice(now);
        rest = after;
        if rest.is_empty() {
            break;
        }
    }
}

/// The symbol of a match length and of a distance: the last base not above it.
const LEN_SYM: [u8; 259] = {
    let mut t = [0u8; 259];
    let mut len = 3;
    let mut s = 0;
    while len < 259 {
        while s + 1 < 29 && LEN_BASE[s + 1] as usize <= len {
            s += 1;
        }
        t[len] = s as u8;
        len += 1;
    }
    t
};

fn dist_sym(d: u32) -> usize {
    if d <= 4 {
        return d as usize - 1;
    }
    let top = (d - 1).ilog2();
    (top * 2 + ((d - 1) >> (top - 1) & 1)) as usize
}

/// Code lengths of at most `limit` bits for `freq`. At least two symbols get a code.
pub(crate) fn code_lengths(freq: &[u32], limit: usize, lens: &mut [u8]) {
    let mut order: Vec<(u32, usize)> = freq.iter().enumerate().filter(|(_, f)| **f > 0).map(|(s, &f)| (f, s)).collect();
    for (s, f) in freq.iter().enumerate().take(2) {
        if order.len() < 2 && *f == 0 {
            order.push((1, s));
        }
    }
    order.sort_unstable();
    lens.fill(0);
    let n = order.len();
    // Leaves are 0..n, joined nodes follow; both come in growing weight.
    let mut weight: Vec<u64> = order.iter().map(|o| o.0 as u64).collect();
    let mut parent = vec![0usize; 2 * n - 1];
    let (mut leaf, mut node) = (0, n);
    for k in n..2 * n - 1 {
        let mut sum = 0;
        for _ in 0..2 {
            let i = if leaf < n && (node >= k || weight[leaf] <= weight[node]) { &mut leaf } else { &mut node };
            sum += weight[*i];
            parent[*i] = k;
            *i += 1;
        }
        weight.push(sum);
    }
    let mut depth = vec![0usize; 2 * n - 1];
    let mut count = vec![0usize; limit + 1];
    for i in (0..2 * n - 2).rev() {
        depth[i] = depth[parent[i]] + 1;
        if i < n {
            count[depth[i].min(limit)] += 1;
        }
    }
    // Codes cut to the limit take too much room: lengthen shorter ones until all fit.
    let mut room: usize = (1..=limit).map(|l| count[l] << (limit - l)).sum();
    while room > 1 << limit {
        count[limit] -= 1;
        if let Some(l) = (1..limit).rev().find(|&l| count[l] > 0) {
            count[l] -= 1;
            count[l + 1] += 2;
        }
        room -= 1;
    }
    let mut rarest = order.iter();
    for l in (1..=limit).rev() {
        for (_, s) in rarest.by_ref().take(count[l]) {
            lens[*s] = l as u8;
        }
    }
}

/// Canonical codes, bit reversed as deflate sends them.
fn codes(lens: &[u8]) -> Vec<(u32, u32)> {
    let mut count = [0u32; 16];
    for &l in lens.iter().filter(|l| **l > 0) {
        count[l as usize] += 1;
    }
    let mut next = [0u32; 16];
    for l in 1..16 {
        next[l] = (next[l - 1] + count[l - 1]) << 1;
    }
    lens.iter()
        .map(|&l| {
            if l == 0 {
                return (0, 0);
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            (c.reverse_bits() >> (32 - l as u32), l as u32)
        })
        .collect()
}

fn write_block(w: &mut BitWriter, syms: &[u32], raw: &[u8], last: bool) {
    let (mut lf, mut df) = ([0u32; 286], [0u32; 30]);
    lf[256] = 1;
    for &s in syms {
        if s < 256 {
            lf[s as usize] += 1;
        } else {
            lf[257 + LEN_SYM[(s >> 16) as usize] as usize] += 1;
            df[dist_sym(s & 0xffff)] += 1;
        }
    }
    let mut lens = [0u8; 286 + 30];
    code_lengths(&lf, 15, &mut lens[..286]);
    code_lengths(&df, 15, &mut lens[286..]);
    let used = |l: &[u8], least: usize| l.iter().rposition(|v| *v > 0).map_or(least, |p| (p + 1).max(least));
    let (nl, nd) = (used(&lens[..286], 257), used(&lens[286..], 1));
    lens.copy_within(286..286 + nd, nl);
    let lens = &lens[..nl + nd];

    // Runs of equal lengths: symbol, extra bits, their count.
    let mut runs: Vec<(usize, u32, u32)> = Vec::new();
    let mut i = 0;
    while i < lens.len() {
        let v = lens[i];
        let n = lens[i..].iter().take_while(|l| **l == v).count();
        let used = match n {
            _ if v == 0 && n >= 11 => {
                runs.push((18, n.min(138) as u32 - 11, 7));
                n.min(138)
            }
            _ if v == 0 && n >= 3 => {
                runs.push((17, n as u32 - 3, 3));
                n
            }
            _ if v > 0 && n >= 4 => {
                runs.push((v as usize, 0, 0));
                runs.push((16, (n - 1).min(6) as u32 - 3, 2));
                1 + (n - 1).min(6)
            }
            _ => {
                runs.push((v as usize, 0, 0));
                1
            }
        };
        i += used;
    }
    let mut cf = [0u32; 19];
    runs.iter().for_each(|r| cf[r.0] += 1);
    let mut clens = [0u8; 19];
    code_lengths(&cf, 7, &mut clens);
    let nc = CLEN_ORDER.iter().rposition(|&s| clens[s] > 0).map_or(4, |p| (p + 1).max(4));

    let extras: u64 = (0..29).map(|s| lf[257 + s] as u64 * LEN_EXTRA[s] as u64).sum::<u64>() + (0..30).map(|s| df[s] as u64 * DIST_EXTRA[s] as u64).sum::<u64>();
    let coded = |f: &[u32], l: &[u8]| f.iter().zip(l).map(|(f, l)| *f as u64 * *l as u64).sum::<u64>();
    let bits = 17 + 3 * nc as u64 + runs.iter().map(|r| (clens[r.0] as u32 + r.2) as u64).sum::<u64>() + coded(&lf, &lens[..nl]) + coded(&df, &lens[nl..]) + extras;
    let fixed_len = |s: usize| match s {
        0..144 | 280.. => 8,
        144..256 => 9,
        _ => 7,
    };
    let fixed = 3 + lf.iter().enumerate().map(|(s, f)| *f as u64 * fixed_len(s)).sum::<u64>() + df.iter().map(|f| *f as u64 * 5).sum::<u64>() + extras;
    let stored = (raw.len() as u64 + 5 * (raw.len() as u64 / 65535 + 1)) * 8 + 7;

    if stored < bits.min(fixed) {
        return write_stored(w, raw, last);
    }
    let (lc, dc);
    if fixed <= bits {
        w.put(last as u32 | 1 << 1, 3);
        lc = codes(&(0..288).map(|s| fixed_len(s) as u8).collect::<Vec<_>>());
        dc = codes(&[5; 32]);
    } else {
        w.put(last as u32 | 2 << 1, 3);
        w.put((nl - 257) as u32 | (nd as u32 - 1) << 5 | (nc as u32 - 4) << 10, 14);
        for &s in &CLEN_ORDER[..nc] {
            w.put(clens[s] as u32, 3);
        }
        let cc = codes(&clens);
        for &(s, extra, k) in &runs {
            w.put(cc[s].0, cc[s].1);
            w.put(extra, k);
        }
        lc = codes(&lens[..nl]);
        dc = codes(&lens[nl..]);
    }
    for &s in syms {
        if s < 256 {
            let (c, k) = lc[s as usize];
            w.put(c, k);
        } else {
            let (len, dist) = (s >> 16, s & 0xffff);
            let ls = LEN_SYM[len as usize] as usize;
            let (c, k) = lc[257 + ls];
            w.put(c | (len - LEN_BASE[ls] as u32) << k, k + LEN_EXTRA[ls] as u32);
            let ds = dist_sym(dist);
            let (c, k) = dc[ds];
            w.put(c | (dist - DIST_BASE[ds] as u32) << k, k + DIST_EXTRA[ds] as u32);
        }
    }
    w.put(lc[256].0, lc[256].1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rnd(seed: &mut u32) -> usize {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (*seed >> 8) as usize
    }

    /// Data of several kinds in each of many lengths.
    fn samples() -> impl Iterator<Item = Vec<u8>> {
        let mut seed = 7;
        [0usize, 1, 2, 3, 4, 257, 258, 259, 5000, 70_000, 200_000].into_iter().flat_map(|n| (0..5).map(move |kind| (n, kind))).map(move |(n, kind)| {
            (0..n)
                .map(|i| match kind {
                    0 => 0,
                    1 => rnd(&mut seed) as u8,
                    2 => (i / 7 % 11) as u8,
                    3 => (rnd(&mut seed) % 3) as u8,
                    // Very uneven counts: codes past 15 bits without the limit.
                    _ => rnd(&mut seed).trailing_zeros() as u8,
                })
                .collect()
        })
    }

    #[test]
    fn checksum() {
        assert_eq!(adler32(b"checksum"), 0x0ea1_0354);
        let long = vec![255u8; 100_003];
        let (mut a, mut b) = (1u32, 0u32);
        for &v in &long {
            a = (a + v as u32) % 65521;
            b = (b + a) % 65521;
        }
        assert_eq!(adler32(&long), b << 16 | a);
    }

    #[test]
    fn round_trip_at_every_level() {
        for data in samples() {
            let n = data.len();
            for level in 0..=9 {
                let raw = deflate(&data, level);
                assert!(raw.len() <= n + 5 * (n / 32768 + 1), "{n} {level} {}", raw.len());
                assert!(inflate(&raw, n).unwrap() == data, "{n} {level}");
                assert!(inflate(&raw, usize::MAX).unwrap() == data, "{n} {level}");
                let framed = deflate_zlib(&data, level);
                assert_eq!(framed[2..framed.len() - 4], raw);
                assert!(inflate_zlib(&framed, n).unwrap() == data);
            }
        }
    }

    #[test]
    fn output_stops_at_the_limit() {
        for data in samples().filter(|d| !d.is_empty()) {
            for level in [0, 1, 6] {
                let max = data.len() - 1;
                assert_eq!(inflate(&deflate(&data, level), max), Err(Error::TooLarge));
                assert_eq!(inflate_zlib(&deflate_zlib(&data, level), max), Err(Error::TooLarge));
            }
        }
        assert_eq!(inflate(&deflate(&[], 6), 0), Ok(vec![]));
        assert_eq!(inflate(&deflate(&vec![0; 1 << 20], 9), 0), Err(Error::TooLarge));
    }

    #[test]
    fn long_data_goes_in_parts() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * i / 90) as u8).collect();
        for (level, part) in [(0, 999), (1, 1000), (6, 777), (9, 9999), (6, 10_000)] {
            let mut w = BitWriter::default();
            pack(&mut w, &data, level, part);
            assert!(inflate(&w.out, data.len()).unwrap() == data);
        }
    }

    #[test]
    fn what_follows_is_ignored_and_a_cut_is_an_error() {
        let data = b"abcabcabcabcabcabc, and so on, and so on";
        for level in [0, 6] {
            let mut raw = deflate(data, level);
            for n in 0..raw.len() {
                assert!(matches!(inflate(&raw[..n], 1000), Err(Error::Damaged(_))), "{n}");
            }
            raw.extend([1, 2, 3]);
            assert_eq!(inflate(&raw, 1000).unwrap(), data);
        }
        let mut framed = deflate_zlib(data, 6);
        *framed.last_mut().unwrap() ^= 1;
        assert_eq!(inflate_zlib(&framed, 1000), Err(Error::Damaged("checksum mismatch")));
    }

    /// Gives and takes a few bytes at a time.
    struct Drip<T>(T, usize);

    impl<T: Read> Read for Drip<T> {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let n = b.len().min(self.1);
            self.0.read(&mut b[..n])
        }
    }

    fn read_all(mut r: impl Read) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        r.read_to_end(&mut v).map(|_| v)
    }

    #[test]
    fn streams_match_the_whole() {
        let long: Vec<u8> = (0..5_000_000usize).map(|i| if i % 3_000_000 < 1_500_000 { 7 } else { (i * i / 1000 % 251) as u8 }).collect();
        for data in samples().chain([long]) {
            for level in [0, 1, 4, 6, 9] {
                let mut w = Deflate::new(Vec::new(), level);
                data.chunks(77_777).for_each(|c| w.write_all(c).unwrap());
                let raw = w.finish().unwrap();
                assert!(inflate(&raw, data.len()).unwrap() == data, "{} {level}", data.len());
                assert!(read_all(Inflate::new(&raw[..])).unwrap() == data);
                if data.len() <= 5000 {
                    assert!(read_all(Drip(Inflate::new(Drip(&raw[..], 1)), 7)).unwrap() == data);
                    for n in 0..raw.len() {
                        assert_eq!(read_all(Inflate::new(&raw[..n])).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
                    }
                }
            }
        }
    }

    #[test]
    fn gzip_members() {
        let pack = |d: &[u8]| {
            let mut w = Gzip::new(Vec::new(), 6).unwrap();
            w.write_all(d).unwrap();
            w.finish().unwrap()
        };
        let (a, b) = (pack(b"first, "), pack(b"second"));
        // With all the optional fields.
        let mut full = vec![0x1f, 0x8b, 8, 31, 0, 0, 0, 0, 0, 3, 2, 0, 1, 2];
        full.extend(b"name\0note\0");
        full.extend(&crate::crc::hash(&full).to_le_bytes()[..2]);
        full.extend(&a[10..]);
        for step in [1, 3, 1000] {
            let all = [&full[..], &pack(b""), &b, &[0; 700]].concat();
            assert_eq!(read_all(Gunzip::new(Drip(&all[..], step))).unwrap(), b"first, second");
        }
        assert_eq!(read_all(Gunzip::new(&[][..])).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let kind = |d: &[u8]| read_all(Gunzip::new(d)).unwrap_err().kind();
        assert_eq!(kind(&[&a[..], b"junk"].concat()), io::ErrorKind::InvalidData);
        for at in [0, 1, 2, a.len() - 1, a.len() - 8] {
            let mut d = a.clone();
            d[at] ^= 1;
            assert_eq!(kind(&d), io::ErrorKind::InvalidData, "{at}");
        }
        (0..a.len()).for_each(|n| assert_eq!(kind(&a[..n]), io::ErrorKind::UnexpectedEof, "{n}"));
    }

    #[test]
    fn code_lengths_keep_the_limit() {
        // Fibonacci counts give the deepest tree.
        let mut f = vec![1u32, 1];
        while f.len() < 30 {
            f.push(f[f.len() - 1] + f[f.len() - 2]);
        }
        for limit in [7, 15] {
            let mut lens = vec![0u8; 30];
            code_lengths(&f, limit, &mut lens);
            assert_eq!(lens.iter().map(|l| 1usize << (limit - *l as usize)).sum::<usize>(), 1 << limit);
            assert!(lens.iter().all(|l| (1..=limit as u8).contains(l)));
        }
    }

    #[test]
    fn random_streams_do_not_panic() {
        let mut seed = 99;
        let good = deflate_zlib(&(0..3000).map(|i| (i * i / 50) as u8).collect::<Vec<_>>(), 6);
        for _ in 0..20_000 {
            let mut b = good.clone();
            for _ in 0..1 + rnd(&mut seed) % 4 {
                let at = 2 + rnd(&mut seed) % (b.len() - 2);
                b[at] = rnd(&mut seed) as u8;
            }
            b.truncate(b.len() - rnd(&mut seed) % 3);
            let max = rnd(&mut seed) % 4000;
            let _ = inflate_zlib(&b, max);
            let whole = inflate(&b[2..], usize::MAX).ok();
            assert_eq!(read_all(Drip(Inflate::new(&b[2..]), 100)).ok(), whole);
            let _ = read_all(Inflate::deflate64(&b[2..]));
            assert!(inflate(&b[2..], max).map_or(0, |v| v.len()) <= max);
        }
    }
}
