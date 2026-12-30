//! The xz container around LZMA2.

use crate::blocks::{Blocks, Pace};
use crate::branch::{self, Cpu};
use crate::crc;
use crate::lzma::{self, Options, Reader2};
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::rc::Rc;

const MAGIC: [u8; 6] = [0xfd, b'7', b'z', b'X', b'Z', 0];

fn bad(e: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

const CRC64: [[u64; 256]; 8] = {
    let mut t = [[0u64; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u64;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 { c >> 1 ^ 0xc96c_5795_d787_0f42 } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut n = 1;
    while n < 8 {
        let mut i = 0;
        while i < 256 {
            t[n][i] = t[n - 1][i] >> 8 ^ t[0][(t[n - 1][i] & 255) as usize];
            i += 1;
        }
        n += 1;
    }
    t
};

fn crc64(mut c: u64, b: &[u8]) -> u64 {
    let (words, rest) = b.as_chunks::<8>();
    for w in words {
        let v = (c ^ u64::from_le_bytes(*w)).to_le_bytes();
        c = (0..8).fold(0, |s, i| s ^ CRC64[7 - i][v[i] as usize]);
    }
    rest.iter().fold(c, |c, b| c >> 8 ^ CRC64[0][(c as u8 ^ b) as usize])
}

/// The checksum of a block's data.
enum Check {
    /// None, or a kind that is not known.
    Skip,
    Crc32(crc::Crc),
    Crc64(u64),
    Sha256(Box<Sha256>),
}

impl Check {
    fn new(id: u8) -> Check {
        match id {
            1 => Check::Crc32(crc::Crc::new()),
            4 => Check::Crc64(!0),
            10 => Check::Sha256(Box::new(Sha256::new())),
            _ => Check::Skip,
        }
    }

    fn update(&mut self, b: &[u8]) {
        match self {
            Check::Skip => {}
            Check::Crc32(c) => c.update(b),
            Check::Crc64(c) => *c = crc64(*c, b),
            Check::Sha256(s) => s.update(b),
        }
    }

    fn holds(self, want: &[u8]) -> bool {
        match self {
            Check::Skip => true,
            Check::Crc32(c) => c.value().to_le_bytes() == want,
            Check::Crc64(c) => (!c).to_le_bytes() == want,
            Check::Sha256(s) => s.value() == want,
        }
    }
}

/// Only for the checksum of files that were packed with it.
struct Sha256 {
    h: [u32; 8],
    buf: Vec<u8>,
    len: u64,
}

/// The first 32 bits behind the point of a root of the first primes.
const fn roots<const N: usize>(cube: bool) -> [u32; N] {
    let mut t = [0; N];
    let (mut n, mut p) = (0, 2u128);
    while n < N {
        let mut k = 2;
        while k * k <= p && !p.is_multiple_of(k) {
            k += 1;
        }
        if k * k > p {
            // The largest v with v^2 <= p << 64, or v^3 <= p << 96.
            let (mut v, mut bit) = (0u128, 1u128 << 36);
            while bit > 0 {
                let w = v | bit;
                if if cube { w * w * w <= p << 96 } else { w * w <= p << 64 } {
                    v = w;
                }
                bit >>= 1;
            }
            t[n] = v as u32;
            n += 1;
        }
        p += 1;
    }
    t
}

impl Sha256 {
    fn new() -> Self {
        const START: [u32; 8] = roots(false);
        Sha256 { h: START, buf: Vec::new(), len: 0 }
    }

    fn update(&mut self, b: &[u8]) {
        self.len += b.len() as u64;
        self.buf.extend_from_slice(b);
        let whole = self.buf.len() / 64 * 64;
        for block in self.buf[..whole].as_chunks::<64>().0 {
            step(&mut self.h, block);
        }
        self.buf.drain(..whole);
    }

    fn value(mut self) -> [u8; 32] {
        let bits = self.len * 8;
        let pad = 64 - (self.buf.len() + 8) % 64;
        let mut end = vec![0; pad];
        end[0] = 0x80;
        end.extend(bits.to_be_bytes());
        self.update(&end);
        let mut out = [0; 32];
        self.h.iter().zip(out.as_chunks_mut::<4>().0).for_each(|(h, o)| *o = h.to_be_bytes());
        out
    }
}

fn step(h: &mut [u32; 8], block: &[u8; 64]) {
    const K: [u32; 64] = roots(true);
    let mut w = [0u32; 64];
    block.as_chunks::<4>().0.iter().zip(&mut w).for_each(|(b, w)| *w = u32::from_be_bytes(*b));
    for i in 16..64 {
        let (a, b) = (w[i - 15], w[i - 2]);
        let s0 = a.rotate_right(7) ^ a.rotate_right(18) ^ a >> 3;
        let s1 = b.rotate_right(17) ^ b.rotate_right(19) ^ b >> 10;
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let mut v = *h;
    for i in 0..64 {
        let [a, b, c, _, e, f, g, last] = v;
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let t1 = last.wrapping_add(s1).wrapping_add(e & f ^ !e & g).wrapping_add(K[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let t2 = s0.wrapping_add(a & b ^ a & c ^ b & c);
        v.rotate_right(1);
        v[4] = v[4].wrapping_add(t1);
        v[0] = t1.wrapping_add(t2);
    }
    h.iter_mut().zip(v).for_each(|(h, v)| *h = h.wrapping_add(v));
}

/// The packed stream, which the filters of a block and the container read in turn.
struct Shared<R>(Rc<RefCell<(R, u64)>>);

impl<R> Clone for Shared<R> {
    fn clone(&self) -> Self {
        Shared(self.0.clone())
    }
}

impl<R: Read> Read for Shared<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (r, count) = &mut *self.0.borrow_mut();
        let n = r.read(buf)?;
        *count += n as u64;
        Ok(n)
    }
}

/// A number in up to nine bytes, seven bits in each.
fn number(b: &mut &[u8]) -> io::Result<u64> {
    let mut v = 0;
    for i in 0..9 {
        let (&c, rest) = b.split_first().ok_or_else(|| bad("bad xz header"))?;
        *b = rest;
        v |= (c as u64 & 127) << (i * 7);
        if c < 128 {
            // Written longer than needed.
            return if c == 0 && i > 0 { Err(bad("bad xz header")) } else { Ok(v) };
        }
    }
    Err(bad("bad xz header"))
}

fn put_number(out: &mut Vec<u8>, mut v: u64) {
    while v > 127 {
        out.push(v as u8 | 128);
        v >>= 7;
    }
    out.push(v as u8);
}

pub struct Reader<'a, R> {
    from: Shared<R>,
    block: Option<Block<'a>>,
    /// The kind of checksum; None: no stream is open.
    check: Option<u8>,
    /// Sizes of the blocks so far, packed and not.
    sizes: Vec<(u64, u64)>,
    begun: bool,
    done: bool,
}

struct Block<'a> {
    data: Box<dyn Read + 'a>,
    check: Check,
    /// Where its packed data starts, the header's length, and what the header says of both sizes.
    at: u64,
    head: u64,
    want: [Option<u64>; 2],
    size: u64,
}

impl<'a, R: Read + 'a> Reader<'a, R> {
    pub fn new(from: R) -> Self {
        Reader { from: Shared(Rc::new(RefCell::new((from, 0)))), block: None, check: None, sizes: Vec::new(), begun: false, done: false }
    }

    fn get<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0; N];
        self.from.read_exact(&mut b)?;
        Ok(b)
    }

    /// Goes on to the next block; false at the end.
    fn next(&mut self) -> io::Result<bool> {
        loop {
            let Some(check) = self.check else {
                if !self.stream()? {
                    return Ok(false);
                }
                continue;
            };
            let [size] = self.get()?;
            if size == 0 {
                self.index(check)?;
                self.check = None;
                continue;
            }
            let mut h = vec![0; (size as usize + 1) * 4];
            h[0] = size;
            self.from.read_exact(&mut h[1..])?;
            self.block = Some(self.open(&h, check)?);
            return Ok(true);
        }
    }

    /// A stream's header, after zeros in fours when others were before.
    fn stream(&mut self) -> io::Result<bool> {
        let mut h = [0; 12];
        loop {
            let n = match self.from.read(&mut h[..1])? {
                0 if self.begun => return Ok(false),
                n => n,
            };
            self.from.read_exact(&mut h[n..4])?;
            if !self.begun || h[..4] != [0; 4] {
                break;
            }
        }
        self.from.read_exact(&mut h[4..])?;
        if h[..6] != MAGIC || h[6] != 0 || h[7] > 15 || h[8..] != crc::hash(&h[6..8]).to_le_bytes() {
            return Err(bad("bad xz header"));
        }
        self.begun = true;
        self.check = Some(h[7]);
        self.sizes.clear();
        Ok(true)
    }

    fn open(&self, h: &[u8], check: u8) -> io::Result<Block<'a>> {
        let head = || bad("bad xz block");
        let (body, sum) = h.split_at(h.len() - 4);
        if sum != crc::hash(body).to_le_bytes() || body[1] & 0x3c != 0 {
            return Err(head());
        }
        let flags = body[1];
        let mut b = &body[2..];
        let mut want = [None; 2];
        for (i, w) in want.iter_mut().enumerate() {
            if flags >> (6 + i) & 1 == 1 {
                *w = Some(number(&mut b)?);
            }
        }
        // In the order they were used in: the last one is LZMA2.
        let mut filters = Vec::new();
        for _ in 0..=flags & 3 {
            let (id, n) = (number(&mut b)?, number(&mut b)?);
            let props = usize::try_from(n).ok().and_then(|n| b.split_off(..n)).ok_or_else(head)?;
            filters.push((id, props));
        }
        if b.iter().any(|b| *b != 0) {
            return Err(head());
        }
        let dict = match filters.pop() {
            Some((0x21, &[v @ 0..40])) => (2 | v as u32 & 1) << (v / 2 + 11),
            Some((0x21, &[40])) => u32::MAX,
            _ => return Err(head()),
        };
        let mut data: Box<dyn Read + 'a> = Box::new(Reader2::new(self.from.clone(), dict));
        for (id, props) in filters.into_iter().rev() {
            let cpu = match id {
                3 => {
                    let &[far] = props else { return Err(head()) };
                    data = Box::new(branch::Delta::new(data, far as usize + 1));
                    continue;
                }
                4 => Cpu::X86,
                5 => Cpu::PowerPc,
                6 => Cpu::Ia64,
                7 => Cpu::Arm,
                8 => Cpu::ArmThumb,
                9 => Cpu::Sparc,
                10 => Cpu::Arm64,
                11 => Cpu::RiscV,
                _ => return Err(bad("unsupported xz filter")),
            };
            let at = match *props {
                [] => 0,
                [a, b, c, d] => u32::from_le_bytes([a, b, c, d]),
                _ => return Err(head()),
            };
            data = Box::new(branch::Reader::new(data, cpu, at));
        }
        Ok(Block { data, check: Check::new(check), at: self.from.0.borrow().1, head: h.len() as u64, want, size: 0 })
    }

    fn close(&mut self, b: Block) -> io::Result<()> {
        let packed = self.from.0.borrow().1 - b.at;
        if b.want[0].is_some_and(|n| n != packed) || b.want[1].is_some_and(|n| n != b.size) {
            return Err(bad("bad xz block"));
        }
        let mut pad = [0; 3];
        let pad = &mut pad[..(packed.wrapping_neg() % 4) as usize];
        self.from.read_exact(pad)?;
        let len = [0, 4, 8, 16, 32, 64][self.check.map_or(0, |c| c as usize).div_ceil(3)];
        let mut sum = [0; 64];
        self.from.read_exact(&mut sum[..len])?;
        if pad.iter().any(|b| *b != 0) || !b.check.holds(&sum[..len]) {
            return Err(bad("checksum mismatch"));
        }
        self.sizes.push((b.head + packed + len as u64, b.size));
        Ok(())
    }

    /// The list of blocks, which has to fit those read, and the footer.
    fn index(&mut self, check: u8) -> io::Result<()> {
        let mut want = vec![0];
        put_number(&mut want, self.sizes.len() as u64);
        for (a, b) in &self.sizes {
            put_number(&mut want, *a);
            put_number(&mut want, *b);
        }
        want.resize(want.len().next_multiple_of(4), 0);
        want.extend(crc::hash(&want).to_le_bytes());
        let mut got = vec![0; want.len()];
        self.from.read_exact(&mut got[1..])?;
        if got != want || self.get::<12>()? != footer(want.len(), check) {
            return Err(bad("bad xz index"));
        }
        Ok(())
    }
}

fn footer(index: usize, check: u8) -> [u8; 12] {
    let mut f = [0; 12];
    f[4..8].copy_from_slice(&(index as u32 / 4 - 1).to_le_bytes());
    f[9] = check;
    let sum = crc::hash(&f[4..10]);
    f[..4].copy_from_slice(&sum.to_le_bytes());
    f[10..].copy_from_slice(b"YZ");
    f
}

impl<'a, R: Read + 'a> Read for Reader<'a, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while !self.done {
            if let Some(mut b) = self.block.take() {
                let n = b.data.read(buf)?;
                if n > 0 {
                    b.check.update(&buf[..n]);
                    b.size += n as u64;
                    self.block = Some(b);
                    return Ok(n);
                }
                self.close(b)?;
            }
            self.done = !self.next()?;
        }
        Ok(0)
    }
}

/// Packs a stream, each `block` bytes on their own, on up to `threads` threads. `finish` has
/// to be called.
pub struct Writer<W> {
    to: W,
    blocks: Blocks<(Vec<u8>, u64, u64)>,
    sizes: Vec<(u64, u64)>,
}

/// CRC-64, which xz uses too.
const CHECK: u8 = 4;

impl<W: Write> Writer<W> {
    pub fn new(mut to: W, o: Options, block: usize, threads: usize, pace: Pace) -> io::Result<Self> {
        let mut h = MAGIC.to_vec();
        h.extend([0, CHECK]);
        h.extend(crc::hash(&h[6..]).to_le_bytes());
        to.write_all(&h)?;
        let p = pace.clone();
        let work = move |d: &[u8]| {
            let z = lzma::pack2(d, &o, &mut |n| p.tell(n))?;
            let packed = z.len() as u64 + 1;
            // Its own size, both sizes, and one filter: LZMA2 with the dictionary.
            let mut b = vec![0, 0xc0];
            put_number(&mut b, packed);
            put_number(&mut b, d.len() as u64);
            b.extend([0x21, 1, o.dict_code()]);
            b.resize(b.len().next_multiple_of(4), 0);
            b[0] = (b.len() / 4) as u8;
            b.extend(crc::hash(&b).to_le_bytes());
            let full = b.len() as u64 + packed + 8;
            b.extend(z);
            b.push(lzma::END);
            b.resize(b.len().next_multiple_of(4), 0);
            b.extend((!crc64(!0, d)).to_le_bytes());
            Ok((b, full, d.len() as u64))
        };
        Ok(Writer { to, blocks: Blocks::new(block, threads, pace, work), sizes: Vec::new() })
    }

    pub fn finish(self) -> io::Result<W> {
        let Writer { mut to, blocks, mut sizes } = self;
        blocks.finish(&mut |b| {
            sizes.push((b.1, b.2));
            to.write_all(&b.0)
        })?;
        let mut index = vec![0];
        put_number(&mut index, sizes.len() as u64);
        for (a, b) in sizes {
            put_number(&mut index, a);
            put_number(&mut index, b);
        }
        index.resize(index.len().next_multiple_of(4), 0);
        index.extend(crc::hash(&index).to_le_bytes());
        to.write_all(&index)?;
        to.write_all(&footer(index.len(), CHECK))?;
        Ok(to)
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (to, sizes) = (&mut self.to, &mut self.sizes);
        self.blocks.add(buf, &mut |b| {
            sizes.push((b.1, b.2));
            to.write_all(&b.0)
        })
    }
    /// What waits for the end of its block stays.
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(d: &[u8], level: u8, block: usize, threads: usize) -> Vec<u8> {
        let mut w = Writer::new(Vec::new(), Options::level(level), block, threads, Pace::default()).unwrap();
        w.write_all(d).unwrap();
        w.finish().unwrap()
    }

    fn unpack(b: &[u8]) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        Reader::new(b).read_to_end(&mut v).map(|_| v)
    }

    fn data(n: usize) -> Vec<u8> {
        (0..n as u32).map(|i| (i.wrapping_mul(i) / 700 % 251) as u8).collect()
    }

    #[test]
    fn round_trip() {
        for n in [0, 1, 5, 1000, 300_000] {
            let d = data(n);
            for level in [0, 3, 6] {
                for (block, threads) in [(1 << 24, 1), (70_000, 3)] {
                    assert!(unpack(&pack(&d, level, block, threads)).unwrap() == d, "{n} {level} {block}");
                }
            }
        }
        let (a, b) = (pack(b"first, ", 1, 3, 1), pack(b"second", 6, 100, 1));
        assert_eq!(unpack(&[&a[..], &[0; 8], &b, &[0; 4]].concat()).unwrap(), b"first, second");
        assert!(unpack(&[&a[..], &[0; 3]].concat()).is_err());
        assert!(unpack(&[&a[..], b"junk"].concat()).is_err());
        (0..a.len()).for_each(|n| assert!(unpack(&a[..n]).is_err(), "{n}"));
    }

    #[test]
    fn any_damage_is_found() {
        let z = pack(&data(700), 6, 400, 1);
        for at in 0..z.len() {
            for bit in [0, 3, 7] {
                let mut b = z.clone();
                b[at] ^= 1 << bit;
                assert!(unpack(&b).is_err(), "{at} {bit}");
            }
        }
    }

    #[test]
    fn checksums() {
        assert_eq!(!crc64(!0, b"123456789"), 0x995d_c9bb_df19_39fa);
        let hex = |b: &[u8]| {
            let mut s = Sha256::new();
            b.chunks(50).for_each(|c| s.update(c));
            s.value().iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        assert_eq!(hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&b"a".repeat(64)), "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb");
    }
}
