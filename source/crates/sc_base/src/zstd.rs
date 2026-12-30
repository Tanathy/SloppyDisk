//! Zstandard (RFC 8878), without dictionaries.

use crate::blocks::{Blocks, Pace};
use crate::deflate::code_lengths;
use crate::lzma::{common, Finder, Options};
use std::io::{self, Read, Write};

const MAGIC: u32 = 0xfd2f_b528;
/// The most a block unpacks to.
const BLOCK: usize = 128 << 10;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged zstd data")
}

// ---- the tables both sides use ----

const LIT_BASE: [u32; 36] =
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536];
const LIT_EXTRA: [u8; 36] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
const LEN_BASE: [u32; 53] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027, 2051,
    4099, 8195, 16387, 32771, 65539,
];
const LEN_EXTRA: [u8; 53] =
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

/// One of the three codes of a sequence.
struct Kind {
    /// The shares used when a block brings none, out of 1 << `bits`; -1 is less than one.
    usual: &'static [i16],
    bits: u32,
    max_bits: u32,
    max_symbol: usize,
}

const LITS: Kind = Kind { usual: &[4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1], bits: 6, max_bits: 9, max_symbol: 35 };
const LENS: Kind = Kind {
    usual: &[1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1],
    bits: 6,
    max_bits: 9,
    max_symbol: 52,
};
const DISTS: Kind = Kind { usual: &[1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1], bits: 5, max_bits: 8, max_symbol: 31 };

/// Which symbol each state stands for.
fn spread(shares: &[i16], bits: u32) -> Vec<u8> {
    let size = 1usize << bits;
    let mut t = vec![0; size];
    let mut high = size;
    for (s, _) in shares.iter().enumerate().filter(|(_, n)| **n < 0) {
        high -= 1;
        t[high] = s as u8;
    }
    let step = (size >> 1) + (size >> 3) + 3;
    let mut at = 0;
    for (s, &n) in shares.iter().enumerate() {
        for _ in 0..n {
            t[at] = s as u8;
            at = (at + step) & (size - 1);
            while at >= high {
                at = (at + step) & (size - 1);
            }
        }
    }
    t
}

const P1: u64 = 0x9e37_79b1_85eb_ca87;
const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;
const P3: u64 = 0x1656_67b1_9e37_79f9;
const P4: u64 = 0x85eb_ca77_c2b2_ae63;
const P5: u64 = 0x27d4_eb2f_1656_67c5;

/// XXH64 with seed 0; a frame ends with its lower half.
struct Hash {
    lanes: [u64; 4],
    rest: [u8; 32],
    len: u64,
}

fn hash_round(a: u64, v: u64) -> u64 {
    a.wrapping_add(v.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

impl Hash {
    fn new() -> Hash {
        Hash { lanes: [P1.wrapping_add(P2), P2, 0, 0u64.wrapping_sub(P1)], rest: [0; 32], len: 0 }
    }

    fn update(&mut self, mut b: &[u8]) {
        let had = self.len as usize % 32;
        self.len += b.len() as u64;
        let mut lanes = self.lanes;
        let mut step = |b: &[u8; 32]| lanes.iter_mut().zip(b.as_chunks::<8>().0).for_each(|(l, v)| *l = hash_round(*l, u64::from_le_bytes(*v)));
        if had > 0 {
            let n = b.len().min(32 - had);
            self.rest[had..had + n].copy_from_slice(&b[..n]);
            b = &b[n..];
            if had + n < 32 {
                return;
            }
            step(&self.rest);
        }
        let (blocks, rest) = b.as_chunks::<32>();
        blocks.iter().for_each(step);
        self.lanes = lanes;
        self.rest[..rest.len()].copy_from_slice(rest);
    }

    fn value(&self) -> u32 {
        let l = &self.lanes;
        let mut h = P5;
        if self.len >= 32 {
            h = l[0].rotate_left(1).wrapping_add(l[1].rotate_left(7)).wrapping_add(l[2].rotate_left(12)).wrapping_add(l[3].rotate_left(18));
            for v in l {
                h = (h ^ hash_round(0, *v)).wrapping_mul(P1).wrapping_add(P4);
            }
        }
        h = h.wrapping_add(self.len);
        let (words, rest) = self.rest[..self.len as usize % 32].as_chunks::<8>();
        for w in words {
            h = (h ^ hash_round(0, u64::from_le_bytes(*w))).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        }
        let (half, rest) = rest.as_chunks::<4>();
        for w in half {
            h = (h ^ (u32::from_le_bytes(*w) as u64).wrapping_mul(P1)).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        }
        for b in rest {
            h = (h ^ (*b as u64).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
        }
        h = (h ^ h >> 33).wrapping_mul(P2);
        h = (h ^ h >> 29).wrapping_mul(P3);
        (h ^ h >> 32) as u32
    }
}

// ---- reading ----

/// Bits read from the end of the data to its start.
struct Back<'a> {
    /// Eight more bytes can be read behind the data.
    src: &'a [u8],
    /// Bits left; below 0 when more were read than there are.
    left: isize,
}

/// `Back` needs these behind the data.
const PAD: usize = 8;

impl<'a> Back<'a> {
    /// `src` has `PAD` bytes more than the data. The highest bit of the data's last byte ends it.
    fn new(src: &'a [u8]) -> io::Result<Back<'a>> {
        let n = src.len() - PAD;
        match src[..n].last() {
            Some(&b) if b > 0 => Ok(Back { src, left: (n * 8 - 8) as isize + b.ilog2() as isize }),
            _ => Err(bad()),
        }
    }

    /// `k` is at most 56. Past the start come zeros.
    #[inline(always)]
    fn get(&mut self, k: u32) -> usize {
        self.left -= k as isize;
        if self.left < 0 {
            return self.short(k);
        }
        let at = self.left as usize;
        let v = self.src[at / 8..].first_chunk::<8>().map_or(0, |b| u64::from_le_bytes(*b));
        (v >> (at & 7) & ((1 << k) - 1)) as usize
    }

    #[cold]
    fn short(&self, k: u32) -> usize {
        let miss = -self.left as u32;
        if miss >= k {
            return 0;
        }
        let v = self.src.first_chunk::<8>().map_or(0, |b| u64::from_le_bytes(*b));
        ((v & ((1 << (k - miss)) - 1)) << miss) as usize
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    symbol: u8,
    bits: u8,
    next: u16,
}

/// A finite state decoder.
#[derive(Default)]
struct Fse {
    bits: u32,
    states: Vec<State>,
}

impl Fse {
    fn new(shares: &[i16], bits: u32) -> Fse {
        let size = 1u32 << bits;
        let mut next: Vec<u32> = shares.iter().map(|n| n.unsigned_abs() as u32).collect();
        let states = spread(shares, bits).into_iter().map(|s| {
            let n = &mut next[s as usize];
            let k = bits - n.ilog2();
            let state = State { symbol: s, bits: k as u8, next: ((*n << k) - size) as u16 };
            *n += 1;
            state
        }).collect();
        Fse { bits, states }
    }

    fn one(symbol: u8) -> Fse {
        Fse { bits: 0, states: vec![State { symbol, bits: 0, next: 0 }] }
    }

    /// Reads the shares; gives the decoder and the bytes they took.
    fn read(src: &[u8], max_bits: u32, max_symbol: usize) -> io::Result<(Fse, usize)> {
        let mut at = 0;
        let peek = |at: usize| {
            let mut b = [0; 4];
            let from = src.get(at / 8..).unwrap_or(&[]);
            let n = from.len().min(4);
            b[..n].copy_from_slice(&from[..n]);
            u32::from_le_bytes(b) >> (at & 7)
        };
        let bits = (peek(0) & 15) + 5;
        at += 4;
        if bits > max_bits {
            return Err(bad());
        }
        let mut left = 1i32 << bits;
        let mut shares: Vec<i16> = Vec::new();
        while left > 0 {
            // 0 to left + 1; the smaller ones take a bit less.
            let k = (left + 1).ilog2() + 1;
            let small = (1 << k) - 1 - (left + 1);
            let v = peek(at) as i32 & ((1 << k) - 1);
            let low = v & ((1 << (k - 1)) - 1);
            let v = if low < small {
                at += k as usize - 1;
                low
            } else {
                at += k as usize;
                if v >= 1 << (k - 1) { v - small } else { v }
            };
            let share = v - 1;
            left -= share.abs();
            shares.push(share as i16);
            if share == 0 {
                loop {
                    let n = peek(at) & 3;
                    at += 2;
                    shares.resize(shares.len() + n as usize, 0);
                    if n < 3 || shares.len() > max_symbol + 1 {
                        break;
                    }
                }
            }
            if shares.len() > max_symbol + 1 || left < 0 {
                return Err(bad());
            }
        }
        let used = at.div_ceil(8);
        if used > src.len() {
            return Err(bad());
        }
        Ok((Fse::new(&shares, bits), used))
    }
}

/// A table for the next bits: the symbol and the bits it takes.
#[derive(Default)]
struct Huffman {
    bits: u32,
    table: Vec<[u8; 2]>,
}

impl Huffman {
    /// Reads the code; gives the bytes it took.
    fn read(src: &[u8]) -> io::Result<(Huffman, usize)> {
        let &head = src.first().ok_or_else(bad)?;
        let mut weights = Vec::new();
        let used = if head >= 128 {
            let n = head as usize - 127;
            let b = src.get(1..1 + n.div_ceil(2)).ok_or_else(bad)?;
            weights.extend((0..n).map(|i| if i % 2 == 0 { b[i / 2] >> 4 } else { b[i / 2] & 15 }));
            1 + b.len()
        } else {
            let b = src.get(1..1 + head as usize).ok_or_else(bad)?;
            let (fse, n) = Fse::read(b, 6, 12)?;
            let padded = [&b[n..], &[0; PAD]].concat();
            let mut r = Back::new(&padded)?;
            let mut s = [r.get(fse.bits), r.get(fse.bits)];
            for i in (0..2).cycle() {
                if weights.len() > 253 || r.left < 0 {
                    return Err(bad());
                }
                let e = fse.states[s[i]];
                weights.push(e.symbol);
                s[i] = e.next as usize + r.get(e.bits as u32);
                if r.left < 0 {
                    weights.push(fse.states[s[1 - i]].symbol);
                    break;
                }
            }
            1 + b.len()
        };
        // The last weight is what is missing to a power of two.
        let sum: u32 = weights.iter().map(|w| if *w > 0 { 1u32 << (*w - 1).min(20) } else { 0 }).sum();
        if sum == 0 {
            return Err(bad());
        }
        let bits = sum.ilog2() + 1;
        let rest = (1 << bits) - sum;
        if bits > 11 || !rest.is_power_of_two() {
            return Err(bad());
        }
        weights.push(rest.ilog2() as u8 + 1);
        let mut table = Vec::with_capacity(1 << bits);
        for w in 1..=bits as u8 {
            for (s, _) in weights.iter().enumerate().filter(|(_, v)| **v == w) {
                table.resize(table.len() + (1 << (w - 1)), [s as u8, bits as u8 + 1 - w]);
            }
        }
        if table.len() != 1 << bits {
            return Err(bad());
        }
        Ok((Huffman { bits, table }, used))
    }

    /// Unpacks streams side by side, each of which has to fill its part. All end with `PAD`
    /// other bytes.
    fn unpack<const N: usize>(&self, src: [&[u8]; N], mut out: [&mut [u8]; N]) -> io::Result<()> {
        let k = self.bits;
        let table = &self.table[..1 << k];
        let mask = table.len() - 1;
        let mut r: [Back; N] = std::array::from_fn(|_| Back { src: &[], left: 0 });
        for (r, src) in r.iter_mut().zip(src) {
            *r = Back::new(src)?;
        }
        // Five symbols take 55 bits at most.
        let rounds = out.iter().map(|o| o.len() / 5).min().unwrap_or(0);
        let mut at = 0;
        while at < rounds * 5 && r.iter().all(|r| r.left >= 64) {
            let mut v = [0; N];
            for (v, r) in v.iter_mut().zip(&r) {
                let from = r.left as usize - 56;
                *v = r.src[from / 8..].first_chunk::<8>().map_or(0, |b| u64::from_le_bytes(*b)) >> (from & 7) << 8;
            }
            let mut used = [0; N];
            for i in at..at + 5 {
                for (s, out) in out.iter_mut().enumerate() {
                    let e = table[(v[s] >> (64 - k)) as usize & mask];
                    out[i] = e[0];
                    v[s] <<= e[1];
                    used[s] += e[1] as isize;
                }
            }
            r.iter_mut().zip(used).for_each(|(r, n)| r.left -= n);
            at += 5;
        }
        for (r, out) in r.iter_mut().zip(out) {
            for o in &mut out[at..] {
                let e = table[r.get(k)];
                r.left += (k - e[1] as u32) as isize;
                *o = e[0];
            }
            if r.left != 0 {
                return Err(bad());
            }
        }
        Ok(())
    }
}

pub struct Reader<R> {
    from: R,
    /// The window and what was not handed over yet.
    out: Vec<u8>,
    given: usize,
    at: usize,
    window: usize,
    /// Of the current frame.
    open: bool,
    /// Where it starts in `out`: nothing before can be copied.
    start: usize,
    size: u64,
    want: Option<u64>,
    hash: Option<Hash>,
    block: Vec<u8>,
    lits: Vec<u8>,
    huffman: Huffman,
    codes: [Fse; 3],
    reps: [usize; 3],
    begun: bool,
    done: bool,
}

impl<R: Read> Reader<R> {
    pub fn new(from: R) -> Self {
        Reader {
            from,
            out: Vec::new(),
            given: 0,
            at: 0,
            window: 0,
            open: false,
            start: 0,
            size: 0,
            want: None,
            hash: None,
            block: Vec::new(),
            lits: Vec::new(),
            huffman: Huffman::default(),
            codes: Default::default(),
            reps: [1, 4, 8],
            begun: false,
            done: false,
        }
    }

    fn get<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0; N];
        self.from.read_exact(&mut b)?;
        Ok(b)
    }

    /// A number of `n` bytes.
    fn number(&mut self, n: usize) -> io::Result<u64> {
        let mut b = [0; 8];
        self.from.read_exact(&mut b[..n])?;
        Ok(u64::from_le_bytes(b))
    }

    /// Opens the next frame; false at the end of the stream.
    fn frame(&mut self) -> io::Result<bool> {
        loop {
            let mut m = [0; 4];
            let n = loop {
                match self.from.read(&mut m[..1]) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    n => break n?,
                }
            };
            if n == 0 && self.begun {
                return Ok(false);
            }
            self.from.read_exact(&mut m[n..])?;
            self.begun = true;
            match u32::from_le_bytes(m) {
                MAGIC => break,
                // Data of others, to be passed over.
                0x184d_2a50..=0x184d_2a5f => {
                    let n = self.number(4)?;
                    if io::copy(&mut (&mut self.from).take(n), &mut io::sink())? < n {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "bad zstd header")),
            }
        }
        let [flags] = self.get()?;
        let single = flags & 0x20 != 0;
        let window = if single {
            0
        } else {
            let [w] = self.get()?;
            let base = 1u64 << (10 + (w >> 3));
            base + base / 8 * (w & 7) as u64
        };
        let dict = self.number([0, 1, 2, 4][flags as usize & 3])?;
        self.want = match flags >> 6 {
            0 if !single => None,
            0 => Some(self.number(1)?),
            1 => Some(self.number(2)? + 256),
            2 => Some(self.number(4)?),
            _ => Some(self.number(8)?),
        };
        if flags & 8 != 0 {
            return Err(bad());
        }
        if dict != 0 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "zstd data that needs a dictionary"));
        }
        self.window = usize::try_from(if single { self.want.unwrap_or(0) } else { window }).map_err(|_| bad())?;
        self.hash = (flags & 4 != 0).then(Hash::new);
        self.open = true;
        self.start = self.at;
        self.size = 0;
        self.reps = [1, 4, 8];
        self.huffman = Huffman::default();
        self.codes = Default::default();
        Ok(true)
    }

    /// Unpacks the next block, or closes the frame after its last one.
    fn more(&mut self) -> io::Result<()> {
        if !self.open {
            self.done = !self.frame()?;
            return Ok(());
        }
        // Room for a block. What the window needs is moved down when a good part is old.
        if self.at + BLOCK > self.out.len() {
            let room = self.window.saturating_add((self.window / 2).clamp(BLOCK * 2, 32 << 20));
            if self.at + BLOCK > room {
                let from = self.at - self.window.min(self.at);
                self.out.copy_within(from..self.at, 0);
                self.at -= from;
                self.start = self.start.saturating_sub(from);
            }
            if self.at + BLOCK > self.out.len() {
                self.out.resize((self.out.len() * 2).max(BLOCK * 2).min(room).max(self.at + BLOCK), 0);
            }
        }
        self.given = self.at;
        let head = self.number(3)? as usize;
        let n = head >> 3;
        if n > BLOCK {
            return Err(bad());
        }
        match head >> 1 & 3 {
            0 => {
                self.from.read_exact(&mut self.out[self.at..self.at + n])?;
                self.at += n;
            }
            1 => {
                let [b] = self.get()?;
                self.out[self.at..self.at + n].fill(b);
                self.at += n;
            }
            2 => {
                self.block.clear();
                self.block.resize(n + PAD, 0);
                self.from.read_exact(&mut self.block[..n])?;
                let block = std::mem::take(&mut self.block);
                let r = self.unpack(&block);
                self.block = block;
                r?;
            }
            _ => return Err(bad()),
        }
        let new = &self.out[self.given..self.at];
        self.size += new.len() as u64;
        if let Some(h) = &mut self.hash {
            h.update(new);
        }
        if head & 1 == 1 {
            self.open = false;
            if self.want.is_some_and(|n| n != self.size) {
                return Err(bad());
            }
            if let Some(h) = self.hash.take() {
                if self.number(4)? != h.value() as u64 {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "checksum mismatch"));
                }
            }
        }
        Ok(())
    }

    /// Fills `lits`; gives the bytes the section took. `b` ends with `PAD` other bytes.
    fn literals(&mut self, b: &[u8]) -> io::Result<usize> {
        let end = b.len() - PAD;
        let head = u64::from_le_bytes(*b.first_chunk::<8>().ok_or_else(bad)?);
        let (kind, format) = (head & 3, head >> 2 & 3);
        if kind < 2 {
            let (used, n) = match format {
                0 | 2 => (1, head >> 3 & 31),
                1 => (2, head >> 4 & 0xfff),
                _ => (3, head >> 4 & 0xf_ffff),
            };
            let n = n as usize;
            if n > BLOCK {
                return Err(bad());
            }
            self.lits.clear();
            if kind == 0 {
                self.lits.extend_from_slice(b[..end].get(used..used + n).ok_or_else(bad)?);
                return Ok(used + n);
            }
            self.lits.resize(n, *b[..end].get(used).ok_or_else(bad)?);
            return Ok(used + 1);
        }
        let (used, k) = [(3, 10), (3, 10), (4, 14), (5, 18)][format as usize];
        let (n, packed) = ((head >> 4) as usize & ((1 << k) - 1), (head >> (4 + k)) as usize & ((1 << k) - 1));
        let after = used + packed;
        if n > BLOCK || after > end {
            return Err(bad());
        }
        let mut at = used;
        if kind == 2 {
            let (h, used) = Huffman::read(&b[at..after])?;
            self.huffman = h;
            at += used;
        } else if self.huffman.table.is_empty() {
            return Err(bad());
        }
        self.lits.resize(n, 0);
        if format == 0 {
            self.huffman.unpack([&b[at..after + PAD]], [&mut self.lits])?;
            return Ok(after);
        }
        let sizes = b[..after].get(at..at + 6).ok_or_else(bad)?;
        at += 6;
        let part = n.div_ceil(4);
        if part * 3 > n {
            return Err(bad());
        }
        let mut src: [&[u8]; 4] = [&[]; 4];
        for (i, src) in src.iter_mut().enumerate() {
            let to = if i < 3 { at + u16::from_le_bytes([sizes[i * 2], sizes[i * 2 + 1]]) as usize } else { after };
            *src = b[..after + PAD].get(at..to + PAD).ok_or_else(bad)?;
            at = to;
        }
        let (one, rest) = self.lits.split_at_mut(part);
        let (two, rest) = rest.split_at_mut(part);
        let (three, four) = rest.split_at_mut(part);
        self.huffman.unpack(src, [one, two, three, four])?;
        Ok(after)
    }

    fn unpack(&mut self, b: &[u8]) -> io::Result<()> {
        let end = b.len() - PAD;
        let mut at = self.literals(b)?;
        let limit = self.at + BLOCK;
        let mut byte = || {
            at += 1;
            if at > end { Err(bad()) } else { Ok(b[at - 1] as usize) }
        };
        let mut n = byte()?;
        if n >= 128 {
            n = if n < 255 { (n - 128) << 8 | byte()? } else { (byte()? | byte()? << 8) + 0x7f00 };
        }
        let mut lits = &self.lits[..];
        if n > 0 {
            let modes = byte()?;
            if modes & 3 != 0 {
                return Err(bad());
            }
            for (i, (code, kind)) in self.codes.iter_mut().zip([&LITS, &DISTS, &LENS]).enumerate() {
                match modes >> (6 - i * 2) & 3 {
                    0 => *code = Fse::new(kind.usual, kind.bits),
                    1 => {
                        let &s = b[..end].get(at).ok_or_else(bad)?;
                        if s as usize > kind.max_symbol {
                            return Err(bad());
                        }
                        *code = Fse::one(s);
                        at += 1;
                    }
                    2 => {
                        let (c, used) = Fse::read(b[..end].get(at..).ok_or_else(bad)?, kind.max_bits, kind.max_symbol)?;
                        *code = c;
                        at += used;
                    }
                    _ if code.states.is_empty() => return Err(bad()),
                    _ => {}
                }
            }
            let [lit_code, dist_code, len_code] = &self.codes;
            let mut r = Back::new(b.get(at..).filter(|b| b.len() >= PAD).ok_or_else(bad)?)?;
            let (mut ls, mut ds, mut ms) = (r.get(lit_code.bits), r.get(dist_code.bits), r.get(len_code.bits));
            let mut reps = self.reps;
            let out = &mut self.out[..limit];
            let mut to = self.at;
            for left in (0..n).rev() {
                let (l, d, m) = (lit_code.states[ls], dist_code.states[ds], len_code.states[ms]);
                let v = (1usize << d.symbol) + r.get(d.symbol as u32);
                // At most 32 bits, and 27 for the states.
                let len = LEN_BASE[m.symbol as usize] as usize + r.get(LEN_EXTRA[m.symbol as usize] as u32);
                let lit = LIT_BASE[l.symbol as usize] as usize + r.get(LIT_EXTRA[l.symbol as usize] as u32);
                if left > 0 {
                    ls = l.next as usize + r.get(l.bits as u32);
                    ms = m.next as usize + r.get(m.bits as u32);
                    ds = d.next as usize + r.get(d.bits as u32);
                }
                let dist = if v > 3 {
                    reps = [v - 3, reps[0], reps[1]];
                    v - 3
                } else {
                    // Right after a match its own distance would be of no use.
                    let i = v - (lit > 0) as usize;
                    let d = if i == 3 { reps[0] - 1 } else { reps[i] };
                    match i {
                        0 => {}
                        1 => reps = [d, reps[0], reps[2]],
                        _ => reps = [d, reps[0], reps[1]],
                    }
                    d
                };
                if lit > lits.len() || lit + len > limit - to {
                    return Err(bad());
                }
                // Short ones, which most are, as a whole; what is too much is written over.
                if lit <= 16 && lits.len() >= 16 && limit - to >= 16 {
                    let mut v = [0; 16];
                    v.copy_from_slice(&lits[..16]);
                    out[to..to + 16].copy_from_slice(&v);
                } else {
                    out[to..to + lit].copy_from_slice(&lits[..lit]);
                }
                lits = &lits[lit..];
                to += lit;
                if dist == 0 || dist > to - self.start {
                    return Err(bad());
                }
                copy(out, to, dist, len);
                to += len;
            }
            if r.left != 0 {
                return Err(bad());
            }
            self.at = to;
            self.reps = reps;
        } else if at != end {
            return Err(bad());
        }
        if lits.len() > limit - self.at {
            return Err(bad());
        }
        self.out[self.at..self.at + lits.len()].copy_from_slice(lits);
        self.at += lits.len();
        Ok(())
    }
}

/// Repeats `n` bytes from `d` back at `at`. Bytes behind them may be written too.
#[inline(always)]
fn copy(out: &mut [u8], at: usize, d: usize, n: usize) {
    if d >= 16 && at + n + 16 <= out.len() {
        let mut k = 0;
        while k < n {
            let mut v = [0; 16];
            v.copy_from_slice(&out[at - d + k..][..16]);
            out[at + k..][..16].copy_from_slice(&v);
            k += 16;
        }
        return;
    }
    let mut done = 0;
    while done < n {
        let k = (d + done).min(n - done);
        out.copy_within(at - d..at - d + k, at + done);
        done += k;
    }
}

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.given == self.at {
            if self.done {
                return Ok(0);
            }
            self.more()?;
        }
        let n = buf.len().min(self.at - self.given);
        buf[..n].copy_from_slice(&self.out[self.given..][..n]);
        self.given += n;
        Ok(n)
    }
}

// ---- writing ----

/// Bits written from the start on, to be read from the end.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    /// `k` is at most 32.
    #[inline(always)]
    fn put(&mut self, v: u32, k: u32) {
        self.acc |= (v as u64 & ((1 << k) - 1)) << self.n;
        self.n += k;
        if self.n >= 32 {
            self.out.extend((self.acc as u32).to_le_bytes());
            self.acc >>= 32;
            self.n -= 32;
        }
    }

    /// Marks the end; gives the bytes.
    fn close(mut self) -> Vec<u8> {
        self.put(1, 1);
        self.out.extend(&self.acc.to_le_bytes()[..self.n.div_ceil(8) as usize]);
        self.out
    }
}

/// `-log2(share)` in 256ths of a bit.
fn cost(count: u32, sum: u32) -> u32 {
    ((sum as f32 / count.max(1) as f32).log2() * 256.0) as u32
}

/// Shares out of 1 << `bits` for the counts, at least one for each that occurs.
fn shares(counts: &[u32], bits: u32) -> Vec<i16> {
    let sum: u32 = counts.iter().sum();
    let size = 1i32 << bits;
    let mut s: Vec<i16> = counts.iter().map(|&c| if c == 0 { 0 } else { ((c as u64 * size as u64 / sum as u64) as i16).max(1) }).collect();
    let mut left = size - s.iter().map(|v| *v as i32).sum::<i32>();
    // What one more or one less changes, per symbol.
    let gain = |c: u32, a: i16, b: i16| c as f32 * (b as f32 / a as f32).log2();
    while left != 0 {
        let step = left.signum() as i16;
        let best = (0..s.len()).filter(|&i| s[i] + step > 0 && s[i] > 0).max_by(|&a, &b| gain(counts[a], s[a], s[a] + step).total_cmp(&gain(counts[b], s[b], s[b] + step)));
        let Some(i) = best else { break };
        s[i] += step;
        left -= step as i32;
    }
    s
}

/// The shares as `Fse::read` takes them.
fn put_shares(shares: &[i16], bits: u32) -> Vec<u8> {
    let mut w = Bits::default();
    w.put(bits - 5, 4);
    let mut left = 1i32 << bits;
    let mut i = 0;
    while left > 0 {
        let k = (left + 1).ilog2() + 1;
        let small = (1 << k) - 1 - (left + 1);
        let v = shares[i] as i32 + 1;
        if v < small {
            w.put(v as u32, k - 1);
        } else {
            w.put(if v >= 1 << (k - 1) { v + small } else { v } as u32, k);
        }
        left -= shares[i].abs() as i32;
        i += 1;
        if v == 1 {
            let mut zeros = shares[i..].iter().take_while(|s| **s == 0).count();
            i += zeros;
            while zeros >= 3 {
                w.put(3, 2);
                zeros -= 3;
            }
            w.put(zeros as u32, 2);
        }
    }
    w.out.extend(&w.acc.to_le_bytes()[..w.n.div_ceil(8) as usize]);
    w.out
}

/// A finite state encoder.
struct Coder {
    bits: u32,
    /// Per symbol: the bits to write, as `(state + this) >> 16`, and where its states start.
    symbols: Vec<(u32, i32)>,
    next: Vec<u16>,
}

impl Coder {
    fn new(shares: &[i16], bits: u32) -> Coder {
        let size = 1u32 << bits;
        let mut sum = 0u32;
        let mut starts = Vec::new();
        let symbols = shares.iter().map(|n| {
            let n = n.unsigned_abs() as u32;
            starts.push(sum);
            let s = match n {
                0 => (0, 0),
                1 => ((bits << 16) - size, sum as i32 - 1),
                _ => {
                    let k = bits - (n - 1).ilog2();
                    ((k << 16) - (n << k), sum as i32 - n as i32)
                }
            };
            sum += n;
            s
        }).collect();
        let mut next = vec![0; size as usize];
        for (i, s) in spread(shares, bits).into_iter().enumerate() {
            let at = &mut starts[s as usize];
            next[*at as usize] = (size + i as u32) as u16;
            *at += 1;
        }
        Coder { bits, symbols, next }
    }

    /// Always the same symbol, which takes no bits.
    fn one() -> Coder {
        Coder { bits: 0, symbols: vec![(0, 0); 256], next: vec![1] }
    }

    /// The state whose symbol is `s` and that takes the fewest bits.
    fn first(&self, s: u8) -> u32 {
        if self.bits == 0 {
            return 1;
        }
        let (bits, start) = self.symbols[s as usize];
        let k = (bits + (1 << 15)) >> 16;
        let v = (k << 16) - bits;
        self.next[((v >> k) as i32 + start) as usize] as u32
    }

    #[inline(always)]
    fn put(&self, w: &mut Bits, state: &mut u32, s: u8) {
        if self.bits == 0 {
            return;
        }
        let (bits, start) = self.symbols[s as usize];
        let k = (*state + bits) >> 16;
        w.put(*state, k);
        *state = self.next[((*state >> k) as i32 + start) as usize] as u32;
    }

    fn close(&self, w: &mut Bits, state: u32) {
        w.put(state, self.bits);
    }
}

/// How the packer looks for matches.
#[derive(Clone, Copy)]
struct Level {
    window: u32,
    how: How,
    /// Older places looked at; for `How::Lazy` 16, 32 or 64.
    depth: u32,
    nice: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum How {
    /// Only the last place with the same bytes.
    Quick,
    /// The best match, unless one up to so many bytes later is better.
    Lazy(usize),
    /// Weighs every way, this many times with what the last one taught.
    Weigh(u32),
}

const fn level(window: u32, how: How, depth: u32, nice: usize) -> Level {
    Level { window, how, depth, nice }
}

/// 0 to 9.
const LEVELS: [Level; 10] = [
    level(20, How::Quick, 0, 0),
    level(21, How::Quick, 0, 0),
    level(21, How::Lazy(0), 16, 32),
    level(21, How::Lazy(1), 16, 48),
    level(21, How::Lazy(2), 16, 64),
    level(22, How::Lazy(2), 32, 128),
    level(22, How::Lazy(2), 64, 256),
    level(22, How::Weigh(1), 8, 48),
    level(23, How::Weigh(1), 24, 64),
    level(23, How::Weigh(2), 48, 200),
];

/// Literals, then a copy: `dist` is as stored, 1 to 3 for the last ones, else 3 more.
#[derive(Clone, Copy)]
struct Seq {
    lits: u32,
    len: u32,
    dist: u32,
}

fn lit_code(n: u32) -> usize {
    if n < 64 { LIT_BASE[..26].partition_point(|b| *b <= n) - 1 } else { n.ilog2() as usize + 19 }
}

fn len_code(n: u32) -> usize {
    if n < 131 { LEN_BASE[..44].partition_point(|b| *b <= n) - 1 } else { (n - 3).ilog2() as usize + 36 }
}

const LEAST: usize = 3;

/// The distances that a stored 1 to 3 stands for.
fn choices(reps: &[u32; 3], after_match: bool) -> [u32; 3] {
    if after_match { [reps[1], reps[2], reps[0].wrapping_sub(1)] } else { *reps }
}

fn used(reps: &mut [u32; 3], stored: u32, after_match: bool) {
    let d = if stored > 3 { stored - 3 } else { choices(reps, after_match)[stored as usize - 1] };
    match stored + after_match as u32 {
        1 => {}
        2 if stored < 3 => *reps = [d, reps[0], reps[2]],
        _ => *reps = [d, reps[0], reps[1]],
    }
}

/// The way to a place that costs least so far.
#[derive(Clone, Copy)]
struct Node {
    cost: u32,
    /// 0: a literal.
    len: u32,
    dist: u32,
    lits: u32,
    reps: [u32; 3],
}

/// What symbols cost, in 256ths of a bit.
struct Prices {
    lit: [u32; 256],
    /// By count: of the first literals, then by code.
    lits: [u32; 36],
    len: [u32; 53],
    dist: [u32; 32],
}

impl Prices {
    fn of(lit: &[u32; 256], lits: &[u32; 36], len: &[u32; 53], dist: &[u32; 32]) -> Prices {
        fn all<const N: usize>(counts: &[u32; N], extra: impl Fn(usize) -> u32) -> [u32; N] {
            let sum = counts.iter().sum::<u32>() + N as u32;
            std::array::from_fn(|i| cost(counts[i] + 1, sum) + (extra(i) << 8))
        }
        Prices { lit: all(lit, |_| 0).map(|c| c.min(11 << 8)), lits: all(lits, |i| LIT_EXTRA[i] as u32), len: all(len, |i| LEN_EXTRA[i] as u32), dist: all(dist, |i| i as u32) }
    }

    fn lits(&self, n: u32) -> u32 {
        self.lits[lit_code(n)]
    }
}

/// Per hash a row with the last places (+ 1), each with eight more bits of its hash, so that
/// most of the others need no look at the data.
#[derive(Default)]
struct Rows {
    /// Places in a row.
    size: usize,
    bits: u32,
    tags: Vec<[u8; 8]>,
    places: Vec<u32>,
    /// Where the newest of each row stands.
    heads: Vec<u8>,
    /// The first place not in them.
    next: usize,
}

impl Rows {
    fn new(size: usize, places: u32) -> Rows {
        let bits = places.max(size.ilog2() + 2) - size.ilog2();
        let all = size << bits;
        Rows { size, bits, tags: vec![[0; 8]; all / 8], places: vec![0; all], heads: vec![0; 1 << bits], next: 0 }
    }

    #[inline(always)]
    fn hash(&self, d: &[u8], at: usize) -> (usize, u8) {
        let v = d[at..].first_chunk::<8>().map_or(0, |b| u64::from_le_bytes(*b));
        // Of five bytes.
        let h = (v << 24).wrapping_mul(P1) >> (64 - 8 - self.bits);
        ((h >> 8) as usize, h as u8)
    }

    #[inline(always)]
    fn add(&mut self, row: usize, tag: u8, at: usize) {
        let head = (self.heads[row] as usize).wrapping_sub(1) & (self.size - 1);
        self.heads[row] = head as u8;
        let i = row * self.size + head;
        self.tags[i / 8][i % 8] = tag;
        self.places[i] = at as u32 + 1;
    }

    /// Enters all places up to `at`, and calls `f` with the earlier ones that look like it,
    /// the newest first, until it gives false.
    #[inline(always)]
    fn like(&mut self, d: &[u8], at: usize, mut f: impl FnMut(usize) -> bool) {
        // Inside long matches only the ends are worth it.
        if at - self.next.min(at) > 400 {
            for i in self.next..self.next + 100 {
                let (row, tag) = self.hash(d, i);
                self.add(row, tag, i);
            }
            self.next = at - 40;
        }
        for i in self.next..at {
            let (row, tag) = self.hash(d, i);
            self.add(row, tag, i);
        }
        let (row, tag) = self.hash(d, at);
        const ONES: u64 = 0x0101_0101_0101_0101;
        const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
        let mut same = 0u64;
        for (i, t) in self.tags[row * self.size / 8..][..self.size / 8].iter().enumerate() {
            let x = u64::from_le_bytes(*t) ^ (ONES * tag as u64);
            // The top bit of each byte that is 0, then those bits side by side.
            let zero = !(((x & LOW) + LOW) | x | LOW);
            same |= ((zero >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) << (i * 8);
        }
        // Turned so that the newest comes first.
        let (head, size) = (self.heads[row] as u32, self.size as u32);
        let turned = (same as u128 | (same as u128) << size) >> head;
        let mut same = turned as u64 & !0 >> (64 - size);
        while same > 0 {
            let i = (same.trailing_zeros() + head) as usize & (self.size - 1);
            same &= same - 1;
            let p = self.places[row * self.size + i] as usize;
            if p > 0 && !f(p - 1) {
                break;
            }
        }
        if self.next <= at {
            self.add(row, tag, at);
            self.next = at + 1;
        }
    }
}

struct Packer<'a> {
    d: &'a [u8],
    how: How,
    window: usize,
    /// `How::Weigh`.
    finder: Option<Finder<'a>>,
    nice: usize,
    /// `How::Quick`: per hash the last place + 1.
    last: Vec<u32>,
    /// `How::Lazy`.
    rows: Rows,
    reps: [u32; 3],
    seqs: Vec<Seq>,
    lits: Vec<u8>,
    prices: Option<Prices>,
    /// `How::Weigh`: per place of the block where its matches start in `found`.
    starts: Vec<u32>,
    found: Vec<(u32, u32)>,
    nodes: Vec<Node>,
}

impl Packer<'_> {
    fn emit(&mut self, from: usize, at: usize, len: usize, dist: u32) {
        self.lits.extend_from_slice(&self.d[from..at]);
        used(&mut self.reps, dist, from == at);
        self.seqs.push(Seq { lits: (at - from) as u32, len: len as u32, dist });
    }

    /// Bytes at `at` that go on like those `dist` before, up to `end`.
    #[inline(always)]
    fn same(&self, at: usize, dist: u32, end: usize) -> usize {
        match at.checked_sub(dist as usize) {
            Some(p) if dist > 0 => common(&self.d[p..], &self.d[at..], end - at),
            _ => 0,
        }
    }

    fn quick(&mut self, from: usize, end: usize) {
        let d = self.d;
        let bits = self.last.len().ilog2();
        let hash = |at: usize| (u64::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3], d[at + 4], 0, 0, 0]).wrapping_mul(0x9e37_79b1_85eb_ca87 << 24) >> (64 - bits)) as usize;
        let (mut lit, mut at) = (from, from);
        while at + 8 < end {
            let h = hash(at);
            let p = std::mem::replace(&mut self.last[h], at as u32 + 1) as usize;
            // The last distance again, a byte on.
            let n = self.same(at + 1, self.reps[0], end);
            if n >= 4 {
                self.emit(lit, at + 1, n, 1);
                at += 1 + n;
            } else if p > 0 && at + 1 - p < self.window && d[p - 1..p + 3] == d[at..at + 4] {
                let dist = at + 1 - p;
                let n = self.same(at, dist as u32, end);
                let back = (0..(at - lit).min(p - 1)).take_while(|i| d[at - 1 - i] == d[p - 2 - i]).count();
                self.emit(lit, at - back, n + back, dist as u32 + 3);
                self.last[hash(at + 2)] = at as u32 + 3;
                at += n;
            } else {
                at += 1 + ((at - lit) >> 7);
                continue;
            }
            lit = at;
            if at + 8 < end {
                self.last[hash(at - 2)] = at as u32 - 1;
            }
        }
        self.lits.extend_from_slice(&d[lit..end]);
    }

    /// The best at `at`: its worth, length and stored distance.
    fn best(&mut self, at: usize, lit: usize, end: usize) -> (i32, usize, u32) {
        let mut best = (0, 0, 0);
        for (i, r) in choices(&self.reps, at == lit).into_iter().enumerate() {
            let n = self.same(at, r, end);
            if n >= LEAST && n as i32 * 4 > best.0 {
                best = (n as i32 * 4, n, i as u32 + 1);
            }
        }
        let (d, window, nice) = (self.d, self.window, self.nice);
        let mut long = best.1.max(3);
        self.rows.like(d, at, |p| {
            if at - p >= window || at + long >= end {
                return false;
            }
            // One that is longer than the best so far has these in common.
            if d[p + long - 3..][..4] == d[at + long - 3..][..4] {
                let n = common(&d[p..], &d[at..], end - at);
                let stored = (at - p) as u32 + 3;
                let worth = n as i32 * 4 - stored.ilog2() as i32;
                if n > long && worth > best.0 {
                    best = (worth, n, stored);
                }
                long = long.max(n);
            }
            long < nice
        });
        best
    }

    fn lazy(&mut self, from: usize, end: usize, wait: usize) {
        let (mut lit, mut at) = (from, from);
        while at + 8 < end {
            let mut m = self.best(at, lit, end);
            if m.1 == 0 {
                at += 1 + ((at - lit) >> 8);
                continue;
            }
            let mut tries = 0;
            while tries < wait && at + tries + 9 < end && m.1 < self.nice {
                tries += 1;
                let next = self.best(at + tries, lit, end);
                if next.1 > 0 && next.0 > m.0 + if tries == 1 { 4 } else { 7 } {
                    at += tries;
                    m = next;
                    tries = 0;
                }
            }
            let (_, mut n, dist) = m;
            if dist > 3 {
                // It may start earlier.
                let dist = dist as usize - 3;
                while at > lit && at > dist && self.d[at - 1] == self.d[at - 1 - dist] {
                    at -= 1;
                    n += 1;
                }
            }
            self.emit(lit, at, n, dist);
            at += n;
            lit = at;
        }
        self.lits.extend_from_slice(&self.d[lit..end]);
    }

    /// Looks up all matches of the block, then weighs.
    fn weigh(&mut self, from: usize, end: usize, times: u32) {
        let mut one = Vec::new();
        self.starts.clear();
        self.found.clear();
        if let Some(f) = &mut self.finder {
            for _ in from..end {
                self.starts.push(self.found.len() as u32);
                f.step(Some(&mut one));
                self.found.extend_from_slice(&one);
            }
        }
        self.starts.push(self.found.len() as u32);
        let mut prices = self.prices.take().unwrap_or_else(|| {
            let mut lit = [0; 256];
            self.d[from..end].iter().for_each(|b| lit[*b as usize] += 1);
            let mut lits = [2; 36];
            (lits[0], lits[1]) = (12, 6);
            let mut len = [1; 53];
            len[..6].copy_from_slice(&[12, 12, 8, 6, 4, 3]);
            Prices::of(&lit, &lits, &len, &[2; 32])
        });
        let reps = self.reps;
        for _ in 0..times {
            self.reps = reps;
            self.seqs.clear();
            self.lits.clear();
            self.path(from, end, &prices);
            let (mut lit, mut lits, mut len, mut dist) = ([0; 256], [0; 36], [0; 53], [0; 32]);
            self.lits.iter().for_each(|b| lit[*b as usize] += 1);
            for s in &self.seqs {
                lits[lit_code(s.lits)] += 1;
                len[len_code(s.len)] += 1;
                dist[s.dist.ilog2() as usize] += 1;
            }
            prices = Prices::of(&lit, &lits, &len, &dist);
        }
        self.prices = Some(prices);
    }

    /// Fills `seqs` and `lits` with the cheapest way through the block.
    fn path(&mut self, from: usize, end: usize, p: &Prices) {
        const FAR: Node = Node { cost: u32::MAX, len: 0, dist: 0, lits: 0, reps: [0; 3] };
        let mut nodes = std::mem::take(&mut self.nodes);
        let size = end - from;
        nodes.clear();
        nodes.resize(size + 1, FAR);
        nodes[0] = Node { cost: p.lits(0), len: 0, dist: 0, lits: 0, reps: self.reps };
        let mut i = 0;
        while i < size {
            let at = from + i;
            let n = nodes[i];
            // A literal: the count of them before a match has its price too.
            let cost = (n.cost + p.lit[self.d[at] as usize]).wrapping_add(p.lits(n.lits + 1)).wrapping_sub(p.lits(n.lits));
            if cost < nodes[i + 1].cost {
                nodes[i + 1] = Node { cost, len: 0, dist: 0, lits: n.lits + 1, reps: n.reps };
            }
            let new = |nodes: &mut [Node], len: usize, dist: u32, base: u32| {
                let cost = base + p.len[len_code(len as u32)];
                let to = &mut nodes[i + len];
                if cost < to.cost {
                    *to = Node { cost, len: len as u32, dist, lits: 0, reps: n.reps };
                    used(&mut to.reps, dist, n.lits == 0);
                }
            };
            let base = n.cost + p.lits(0);
            let mut long = 0;
            for (k, r) in choices(&n.reps, n.lits == 0).into_iter().enumerate() {
                let same = self.same(at, r, end);
                let stored = k as u32 + 1;
                let base = base + p.dist[stored.ilog2() as usize];
                if same >= self.nice {
                    new(&mut nodes, same, stored, base);
                } else {
                    (LEAST..=same).for_each(|len| new(&mut nodes, len, stored, base));
                }
                long = long.max(same);
            }
            let mut len = LEAST;
            for k in self.starts[i]..self.starts[i + 1] {
                let (most, dist) = self.found[k as usize];
                let mut most = (most as usize).min(end - at);
                let stored = dist + 4;
                let base = base + p.dist[stored.ilog2() as usize];
                if most >= self.nice {
                    most = self.same(at, dist + 1, end);
                    new(&mut nodes, most, stored, base);
                }
                while len <= most.min(self.nice) {
                    new(&mut nodes, len, stored, base);
                    len += 1;
                }
                long = long.max(most);
            }
            // Nothing inside so long a match is worth a look.
            i += if long >= self.nice && nodes[i + long].len as usize == long { long } else { 1 };
        }
        let mut steps = Vec::new();
        let mut at = size;
        while at > 0 {
            let n = nodes[at];
            if n.len > 0 {
                steps.push((from + at - n.len as usize, n.len as usize, n.dist));
            }
            at -= n.len.max(1) as usize;
        }
        let mut lit = from;
        for (at, len, dist) in steps.into_iter().rev() {
            self.emit(lit, at, len, dist);
            lit = at + len;
        }
        self.lits.extend_from_slice(&self.d[lit..end]);
        self.nodes = nodes;
    }
}

/// `Finder` looks no further than this for a match.
fn f_nice(nice: usize) -> usize {
    nice.min(273)
}

fn put_literals(lits: &[u8], out: &mut Vec<u8>) {
    let n = lits.len();
    let plain = |out: &mut Vec<u8>, kind: u32| {
        let v = n as u32;
        match n {
            0..32 => out.push((kind | v << 3) as u8),
            32..4096 => out.extend(&(kind | 1 << 2 | v << 4).to_le_bytes()[..2]),
            _ => out.extend(&(kind | 3 << 2 | v << 4).to_le_bytes()[..3]),
        }
    };
    let mut counts = [0u32; 256];
    lits.iter().for_each(|b| counts[*b as usize] += 1);
    if n > 3 && counts[lits[0] as usize] as usize == n {
        plain(out, 1);
        return out.push(lits[0]);
    }
    if let Some((code, body)) = (n >= 32).then(|| huffman(lits, &counts)).flatten() {
        let packed = code.len() + body.len();
        let (head, k, format) = match n.max(packed) {
            ..1024 => (3, 10, if n < 256 { 0 } else { 1 }),
            1024..16384 => (4, 14, 2),
            _ => (5, 18, 3),
        };
        if head + packed < n {
            let v = 2 | format << 2 | (n as u64) << 4 | (packed as u64) << (4 + k);
            out.extend(&v.to_le_bytes()[..head]);
            out.extend(code);
            return out.extend(body);
        }
    }
    plain(out, 0);
    out.extend_from_slice(lits);
}

/// The code's description and the coded literals: one stream below 256 bytes, else four.
fn huffman(lits: &[u8], counts: &[u32; 256]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut lens = [0u8; 256];
    // Longer codes cost more in the description than they save in short data.
    let limit = (lits.len().ilog2().max(2) - 1).clamp(8, 11) as usize;
    code_lengths(counts, limit, &mut lens);
    let most = *lens.iter().max()? as u32;
    let mut codes = [(0u32, 0u32); 256];
    let mut at = 0u32;
    for l in (1..=most).rev() {
        for (s, _) in lens.iter().enumerate().filter(|(_, v)| **v as u32 == l) {
            codes[s] = (at >> (most - l), l);
            at += 1 << (most - l);
        }
    }
    let last = lens.iter().rposition(|l| *l > 0)?;
    let weights: Vec<u8> = lens[..last].iter().map(|l| if *l > 0 { most as u8 + 1 - l } else { 0 }).collect();
    let mut code = pack_weights(&weights).filter(|c| c.len() < 128 && (weights.len() > 128 || c.len() < weights.len().div_ceil(2)));
    if let Some(c) = &mut code {
        c.insert(0, c.len() as u8);
    } else if weights.len() <= 128 {
        let mut c = vec![127 + weights.len() as u8];
        c.extend(weights.chunks(2).map(|w| w[0] << 4 | w.get(1).unwrap_or(&0)));
        code = Some(c);
    }
    let code = code?;
    let stream = |part: &[u8]| {
        let mut w = Bits::default();
        w.out.reserve(part.len());
        for b in part.iter().rev() {
            let (v, k) = codes[*b as usize];
            w.put(v, k);
        }
        w.close()
    };
    if lits.len() < 256 {
        return Some((code, stream(lits)));
    }
    let mut body = vec![0; 6];
    for (i, part) in lits.chunks(lits.len().div_ceil(4)).enumerate() {
        let s = stream(part);
        if i < 3 {
            body[i * 2..i * 2 + 2].copy_from_slice(&u16::try_from(s.len()).ok()?.to_le_bytes());
        }
        body.extend(s);
    }
    Some((code, body))
}

/// The weights with two states that take turns.
fn pack_weights(w: &[u8]) -> Option<Vec<u8>> {
    let mut counts = [0u32; 13];
    w.iter().for_each(|v| counts[*v as usize] += 1);
    if w.len() < 2 || counts.iter().filter(|c| **c > 0).count() < 2 {
        return None;
    }
    let bits = (w.len().ilog2().max(3) + 1).clamp(5, 6);
    let s = shares(&counts, bits);
    let c = Coder::new(&s, bits);
    let mut out = put_shares(&s, bits);
    let mut b = Bits::default();
    let n = w.len();
    let mut states = [0; 2];
    states[(n - 1) % 2] = c.first(w[n - 1]);
    states[n % 2] = c.first(w[n - 2]);
    for i in (0..n - 2).rev() {
        c.put(&mut b, &mut states[i % 2], w[i]);
    }
    c.close(&mut b, states[1]);
    c.close(&mut b, states[0]);
    out.extend(b.close());
    Some(out)
}

fn put_seqs(seqs: &[Seq], out: &mut Vec<u8>) {
    let n = seqs.len();
    match n {
        0..128 => out.push(n as u8),
        128..0x7f00 => out.extend([(n >> 8) as u8 + 128, n as u8]),
        _ => {
            out.push(255);
            out.extend(((n - 0x7f00) as u16).to_le_bytes());
        }
    }
    if n == 0 {
        return;
    }
    let codes: Vec<[u8; 3]> = seqs.iter().map(|s| [lit_code(s.lits) as u8, s.dist.ilog2() as u8, len_code(s.len) as u8]).collect();
    let modes = out.len();
    out.push(0);
    let mut table = |i: usize, kind: &Kind| {
        let mut counts = vec![0u32; kind.max_symbol + 1];
        codes.iter().for_each(|c| counts[c[i] as usize] += 1);
        let most = counts.iter().rposition(|c| *c > 0).unwrap_or(0);
        let shift = 6 - i * 2;
        if counts[most] as usize == n && n > 2 {
            out[modes] |= 1 << shift;
            out.push(most as u8);
            return Coder::one();
        }
        counts.truncate(most + 1);
        let size = |s: &[i16], bits: u32| counts.iter().zip(s).map(|(c, s)| *c as u64 * cost(s.unsigned_abs() as u32, 1 << bits) as u64).sum::<u64>() / 2048;
        let usual = if most < kind.usual.len() { size(kind.usual, kind.bits) } else { u64::MAX };
        let kinds = counts.iter().filter(|c| **c > 0).count() as u32;
        let bits = ((n as u32).ilog2().max(3) - 1).max(kinds.ilog2() + 2).clamp(5, kind.max_bits);
        let s = shares(&counts, bits);
        let head = put_shares(&s, bits);
        if usual <= size(&s, bits) + head.len() as u64 {
            return Coder::new(kind.usual, kind.bits);
        }
        out[modes] |= 2 << shift;
        out.extend(head);
        Coder::new(&s, bits)
    };
    let (lit, dist, len) = (table(0, &LITS), table(1, &DISTS), table(2, &LENS));
    let mut w = Bits::default();
    let extras = |w: &mut Bits, s: &Seq, c: &[u8; 3]| {
        w.put(s.lits - LIT_BASE[c[0] as usize], LIT_EXTRA[c[0] as usize] as u32);
        w.put(s.len - LEN_BASE[c[2] as usize], LEN_EXTRA[c[2] as usize] as u32);
        w.put(s.dist, c[1] as u32);
    };
    let end = &codes[n - 1];
    let (mut ls, mut ds, mut ms) = (lit.first(end[0]), dist.first(end[1]), len.first(end[2]));
    extras(&mut w, &seqs[n - 1], end);
    for (s, c) in seqs[..n - 1].iter().zip(&codes).rev() {
        dist.put(&mut w, &mut ds, c[1]);
        len.put(&mut w, &mut ms, c[2]);
        lit.put(&mut w, &mut ls, c[0]);
        extras(&mut w, s, c);
    }
    len.close(&mut w, ms);
    dist.close(&mut w, ds);
    lit.close(&mut w, ls);
    out.extend(w.close());
}

/// Packs `d` as a frame of its own.
fn frame(d: &[u8], l: &Level, pace: &Pace) -> io::Result<Vec<u8>> {
    let mut out = MAGIC.to_le_bytes().to_vec();
    // The size in 4 bytes, a checksum at the end, and the window.
    out.extend([2 << 6 | 4, ((l.window - 10) << 3) as u8]);
    out.extend((d.len() as u32).to_le_bytes());
    let o = Options { dict: 1 << l.window, thorough: true, depth: l.depth, nice: f_nice(l.nice) };
    let weigh = matches!(l.how, How::Weigh(_));
    let size = d.len().max(1).ilog2();
    let mut p = Packer {
        d,
        how: l.how,
        window: 1 << l.window,
        finder: weigh.then(|| Finder::new(d, &o)),
        nice: l.nice,
        last: if l.how == How::Quick { vec![0; 1 << size.clamp(8, l.window - 4)] } else { Vec::new() },
        rows: if let How::Lazy(_) = l.how { Rows::new(l.depth as usize, (size + 1).min(l.window)) } else { Rows::default() },
        reps: [1, 4, 8],
        seqs: Vec::new(),
        lits: Vec::new(),
        prices: None,
        starts: Vec::new(),
        found: Vec::new(),
        nodes: Vec::new(),
    };
    let mut body = Vec::new();
    let mut hash = Hash::new();
    let mut from = 0;
    loop {
        let end = (from + BLOCK).min(d.len());
        let raw = &d[from..end];
        hash.update(raw);
        let reps = p.reps;
        p.seqs.clear();
        p.lits.clear();
        match p.how {
            How::Quick => p.quick(from, end),
            How::Lazy(wait) => p.lazy(from, end, wait),
            How::Weigh(times) => p.weigh(from, end, times),
        }
        body.clear();
        put_literals(&p.lits, &mut body);
        put_seqs(&p.seqs, &mut body);
        let last = (end == d.len()) as usize;
        let mut head = |kind: usize, n: usize| out.extend(&(last | kind << 1 | n << 3).to_le_bytes()[..3]);
        if raw.len() > 4 && raw.iter().all(|b| *b == raw[0]) {
            head(1, raw.len());
            out.push(raw[0]);
            p.reps = reps;
        } else if body.len() < raw.len() {
            head(2, body.len());
            out.extend(&body);
        } else {
            head(0, raw.len());
            out.extend(raw);
            p.reps = reps;
        }
        if !pace.tell(raw.len()) {
            return Err(io::Error::other("stopped"));
        }
        from = end;
        if last == 1 {
            break;
        }
    }
    out.extend(hash.value().to_le_bytes());
    Ok(out)
}

/// Packs a stream, in frames of `Writer::block` bytes, on up to `threads` threads. `finish`
/// has to be called.
pub struct Writer<W> {
    to: W,
    blocks: Blocks<Vec<u8>>,
    empty: bool,
}

impl<W: Write> Writer<W> {
    /// The bytes packed on their own at `level` (0 to 9), and the memory that takes.
    pub fn block(level: u8) -> (usize, u64) {
        let l = &LEVELS[level.min(9) as usize];
        let block = (2 << l.window).max(8 << 20);
        (block, (block as u64) * 2 + (12 << l.window) + (8 << 20))
    }

    pub fn new(to: W, level: u8, threads: usize, pace: Pace) -> Self {
        let l = LEVELS[level.min(9) as usize];
        let p = pace.clone();
        Writer { to, blocks: Blocks::new(Self::block(level).0, threads, pace, move |d| frame(d, &l, &p)), empty: true }
    }

    pub fn finish(self) -> io::Result<W> {
        let Writer { mut to, blocks, empty } = self;
        if empty {
            to.write_all(&frame(&[], &LEVELS[0], &Pace::default())?)?;
        }
        blocks.finish(&mut |b| to.write_all(&b))?;
        Ok(to)
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.empty &= buf.is_empty();
        let to = &mut self.to;
        self.blocks.add(buf, &mut |b| to.write_all(&b))
    }
    /// What waits for the end of its frame stays.
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(d: &[u8], level: u8, threads: usize) -> Vec<u8> {
        let mut w = Writer::new(Vec::new(), level, threads, Pace::default());
        w.write_all(d).unwrap();
        w.finish().unwrap()
    }

    fn unpack(b: &[u8]) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        Reader::new(b).read_to_end(&mut v).map(|_| v)
    }

    fn lines(n: u32) -> Vec<u8> {
        (0..n).flat_map(|i| format!("{} line {}, ", i.wrapping_mul(i).wrapping_mul(7919) % 1000, i % 7).into_bytes()).collect()
    }

    #[test]
    fn round_trip() {
        let mut x = 7u32;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .take(200_000)
        .collect();
        let cases = [vec![], vec![1], lines(3), lines(30_000), noise.clone(), vec![5; 400_000], [&noise[..3000], &lines(500), &noise[..2000], &[0; 900]].concat()];
        for level in 0..10 {
            for (i, d) in cases.iter().enumerate() {
                let z = pack(d, level, 1);
                assert!(unpack(&z).unwrap() == *d, "{level} {i}");
                assert!(z.len() < d.len() + 50, "{level} {i}: {}", z.len());
            }
        }
        assert!(pack(&cases[3], 9, 1).len() < pack(&cases[3], 0, 1).len());
    }

    #[test]
    fn frames_on_threads() {
        let d: Vec<u8> = lines(5000).into_iter().cycle().take((17 << 20) + 3).collect();
        let z = pack(&d, 1, 3);
        assert!(z == pack(&d, 1, 1));
        assert!(unpack(&z).unwrap() == d);
        // Something else's data between them.
        let (a, b) = (pack(b"first, ", 1, 1), pack(b"second", 6, 1));
        let skip = [&0x184d_2a53u32.to_le_bytes()[..], &3u32.to_le_bytes(), b"abc"].concat();
        assert_eq!(unpack(&[&skip[..], &a, &skip, &b].concat()).unwrap(), b"first, second");
        assert!(unpack(&[&a[..], b"junk"].concat()).is_err());
        (1..a.len()).for_each(|n| assert!(unpack(&a[..n]).is_err(), "{n}"));
    }

    /// What the reference encoder made at level 19.
    #[test]
    fn from_elsewhere() {
        let hex = "\
            28b52ffd04681d0500e20b1a0ed0e7a50f8e2492a44c49321d10217534d6e8b8f9a541f7ce22b2d3ce802e9df91d6489235f83a83fb8224185d9bde26f24e23deea5bd15e66a8bc6fb2d88\
            eee633f3d613665790acabfa49f4578f8305c20d10cc7c105a3208450b10c4f940e079100890530ca03ba82004d1d2da018015a4c00d102422e03a4ee7657105162cb6a078a3c347553178\
            15d5b2ace00abd688df4ab4820ba6d718bd5debf28051b5ecf2b";
        let z: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect();
        assert!(unpack(&z).unwrap() == lines(60));
    }

    #[test]
    fn damage_is_found() {
        let d = lines(200);
        let z = pack(&d, 9, 1);
        // Behind the magic, the flags and the window.
        for at in 6..z.len() {
            for bit in [0, 3, 7] {
                let mut b = z.clone();
                b[at] ^= 1 << bit;
                // Some bits only pad, or have a twin that means the same.
                assert!(unpack(&b).map_or(true, |b| b == d), "{at} {bit}");
            }
        }
    }

    #[test]
    fn checksum() {
        let mut h = Hash::new();
        h.update(b"abc");
        assert_eq!(h.value(), 0x44bc_2cf5_ad77_0999u64 as u32);
        assert_eq!(Hash::new().value(), 0xef46_db37_51d8_e999u64 as u32);
    }
}
