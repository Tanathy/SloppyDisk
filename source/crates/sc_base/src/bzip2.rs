//! bzip2 streams. Randomised blocks, which only versions before 0.9.5 wrote, are refused.

use crate::deflate::code_lengths;
use std::io::{self, Read, Write};

const BLOCK_MAGIC: u64 = 0x3141_5926_5359;
const END_MAGIC: u64 = 0x1772_4538_5090;
/// Symbols coded with one table before the next selector.
const GROUP: usize = 50;
const MAX_LEN: usize = 20;

/// CRC-32, top bit first.
const CRC: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut k = 0;
        while k < 8 {
            c = if c >> 31 == 1 { c << 1 ^ 0x04c1_1db7 } else { c << 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

fn crc_byte(c: u32, b: u8) -> u32 {
    c << 8 ^ CRC[(c >> 24) as usize ^ b as usize]
}

fn bad(e: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

// ---- reading ----

/// Bits of a stream, the top one of each byte first.
struct Bits<R> {
    from: R,
    buf: Box<[u8]>,
    pos: usize,
    len: usize,
    /// The next `n` bits stand at the top.
    acc: u64,
    n: u32,
}

impl<R: Read> Bits<R> {
    /// At least 57 bits, unless the stream ends.
    #[inline(always)]
    fn refill(&mut self) -> io::Result<()> {
        if self.n > 56 {
            return Ok(());
        }
        // Bits below `n` are the next bytes already; reading them again changes nothing.
        if let Some(b) = self.buf[self.pos..self.len].first_chunk::<8>() {
            self.acc |= u64::from_be_bytes(*b) >> self.n;
            self.pos += (64 - self.n as usize) / 8;
            self.n += (64 - self.n) / 8 * 8;
            return Ok(());
        }
        self.refill_slow()
    }

    #[cold]
    fn refill_slow(&mut self) -> io::Result<()> {
        while self.n <= 56 {
            if self.pos == self.len {
                self.len = loop {
                    match self.from.read(&mut self.buf) {
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        r => break r?,
                    }
                };
                self.pos = 0;
                if self.len == 0 {
                    break;
                }
            }
            self.acc |= (self.buf[self.pos] as u64) << (56 - self.n);
            self.pos += 1;
            self.n += 8;
        }
        Ok(())
    }

    #[inline(always)]
    fn skip(&mut self, k: u32) -> io::Result<()> {
        if k > self.n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.acc <<= k;
        self.n -= k;
        Ok(())
    }

    /// `k` is 1 to 32.
    fn get(&mut self, k: u32) -> io::Result<u32> {
        if self.n < k {
            self.refill()?;
        }
        let v = (self.acc >> (64 - k)) as u32;
        self.skip(k)?;
        Ok(v)
    }

    fn get48(&mut self) -> io::Result<u64> {
        Ok((self.get(24)? as u64) << 24 | self.get(24)? as u64)
    }
}

const FIRST: u32 = 10;

/// Codes of up to `FIRST` bits stand in a table, longer ones are found by their length.
struct Codes {
    first: [u16; 1 << FIRST],
    /// Per length: the first code past it, at the top of 32 bits, and what to add to a code
    /// for its place in `order`.
    limit: [u64; MAX_LEN + 2],
    base: [i32; MAX_LEN + 2],
    order: Vec<u16>,
}

impl Codes {
    fn new(lens: &[u8]) -> io::Result<Codes> {
        let mut c = Codes { first: [0; 1 << FIRST], limit: [0; MAX_LEN + 2], base: [0; MAX_LEN + 2], order: Vec::with_capacity(lens.len()) };
        let mut code = 0u32;
        for l in 1..=MAX_LEN {
            code <<= 1;
            c.base[l] = c.order.len() as i32 - code as i32;
            for (sym, _) in lens.iter().enumerate().filter(|(_, n)| **n as usize == l) {
                if code >> l != 0 {
                    return Err(bad("bad code lengths"));
                }
                if l <= FIRST as usize {
                    let k = FIRST as usize - l;
                    c.first[(code as usize) << k..(code as usize + 1) << k].fill((sym << 5 | l) as u16);
                }
                c.order.push(sym as u16);
                code += 1;
            }
            c.limit[l] = (code as u64) << (32 - l);
        }
        c.limit[MAX_LEN + 1] = u64::MAX;
        Ok(c)
    }

    #[inline(always)]
    fn next<R: Read>(&self, b: &mut Bits<R>) -> io::Result<usize> {
        if b.n < MAX_LEN as u32 {
            b.refill()?;
        }
        let e = self.first[(b.acc >> (64 - FIRST)) as usize];
        if e != 0 {
            b.skip(e as u32 & 31)?;
            return Ok((e >> 5) as usize);
        }
        let top = b.acc >> 32;
        let l = (FIRST as usize + 1..).find(|&l| top < self.limit[l]).unwrap_or(MAX_LEN + 1);
        if l > MAX_LEN {
            return Err(bad("bad code"));
        }
        b.skip(l as u32)?;
        Ok(self.order[((top >> (32 - l)) as i32 + self.base[l]) as usize] as usize)
    }
}

pub struct Reader<R> {
    bits: Bits<R>,
    /// Bytes a block may have; 0 before the first header.
    size: usize,
    /// Per place the byte, and above it the place of the next one.
    block: Vec<u32>,
    /// Bytes of the block not taken yet, and the place of the next.
    left: usize,
    at: u32,
    /// The last byte and how often it came in a row; four mean that a count follows.
    last: u8,
    run: u8,
    /// Repeats of `last` still to be handed over.
    again: u8,
    crc: u32,
    want: u32,
    all: u32,
    open: bool,
    done: bool,
}

impl<R: Read> Reader<R> {
    pub fn new(from: R) -> Self {
        Reader {
            bits: Bits { from, buf: vec![0; 1 << 16].into(), pos: 0, len: 0, acc: 0, n: 0 },
            size: 0,
            block: Vec::new(),
            left: 0,
            at: 0,
            last: 0,
            run: 0,
            again: 0,
            crc: 0,
            want: 0,
            all: 0,
            open: false,
            done: false,
        }
    }

    /// Goes on to the next block; false at the end of the stream.
    fn next_block(&mut self) -> io::Result<bool> {
        if self.open {
            if !self.crc != self.want {
                return Err(bad("checksum mismatch"));
            }
            self.all = self.all.rotate_left(1) ^ self.want;
            self.open = false;
        }
        loop {
            if self.size == 0 && !self.head(false)? {
                return Ok(false);
            }
            match self.bits.get48()? {
                BLOCK_MAGIC => break,
                END_MAGIC => {
                    if self.bits.get(32)? != self.all {
                        return Err(bad("checksum mismatch"));
                    }
                    self.bits.skip(self.bits.n % 8)?;
                    if !self.head(true)? {
                        return Ok(false);
                    }
                }
                _ => return Err(bad("bad bzip2 block")),
            }
        }
        self.read_block()?;
        self.open = true;
        Ok(true)
    }

    /// "BZh" and the size. False when the stream ends instead, after an earlier one.
    fn head(&mut self, more: bool) -> io::Result<bool> {
        self.bits.refill()?;
        if more {
            // Copies are sometimes filled up with zeros.
            while self.bits.n >= 8 && self.bits.acc >> 56 == 0 {
                self.bits.skip(8)?;
                self.bits.refill()?;
            }
            if self.bits.n == 0 {
                return Ok(false);
            }
        }
        let v = self.bits.get(32)?;
        if v >> 8 != 0x42_5a_68 || !(0x31..=0x39).contains(&(v & 255)) {
            return Err(bad("bad bzip2 header"));
        }
        self.size = (v as usize & 15) * 100_000;
        self.all = 0;
        Ok(true)
    }

    fn read_block(&mut self) -> io::Result<()> {
        let b = &mut self.bits;
        self.want = b.get(32)?;
        if b.get(1)? != 0 {
            return Err(bad("unsupported old bzip2 block"));
        }
        let start = b.get(24)? as usize;
        // The bytes in use: 16 bits for the groups of 16, then 16 for each of those.
        let groups = b.get(16)?;
        let mut front = [0u8; 256];
        let mut used = 0;
        for g in (0..16).filter(|g| groups >> (15 - g) & 1 == 1) {
            let bits = b.get(16)?;
            for i in (0..16).filter(|i| bits >> (15 - i) & 1 == 1) {
                front[used] = (g * 16 + i) as u8;
                used += 1;
            }
        }
        if used == 0 {
            return Err(bad("bad bzip2 block"));
        }
        let symbols = used + 2;
        let (tables, count) = (b.get(3)? as usize, b.get(15)? as usize);
        if !(2..=6).contains(&tables) || count == 0 {
            return Err(bad("bad bzip2 block"));
        }
        let mut order = [0u8, 1, 2, 3, 4, 5];
        let mut selectors = Vec::with_capacity(count);
        for _ in 0..count {
            let mut j = 0;
            while b.get(1)? == 1 {
                j += 1;
                if j >= tables {
                    return Err(bad("bad bzip2 block"));
                }
            }
            order[..=j].rotate_right(1);
            selectors.push(order[0]);
        }
        let mut codes = Vec::with_capacity(tables);
        for _ in 0..tables {
            let mut lens = [0u8; 258];
            let mut l = b.get(5)?;
            for v in &mut lens[..symbols] {
                loop {
                    if !(1..=MAX_LEN as u32).contains(&l) {
                        return Err(bad("bad code lengths"));
                    }
                    if b.get(1)? == 0 {
                        break;
                    }
                    l = if b.get(1)? == 0 { l + 1 } else { l - 1 };
                }
                *v = l as u8;
            }
            codes.push(Codes::new(&lens[..symbols])?);
        }

        let end = symbols - 1;
        self.block.clear();
        let mut counts = [0u32; 256];
        // A run of the front byte is a number, its digits 1 and 2 with growing weight.
        let (mut run, mut weight) = (0usize, 1usize);
        'all: {
            for s in &selectors {
                let c = &codes[*s as usize];
                for _ in 0..GROUP {
                    let sym = c.next(b)?;
                    if sym <= 1 {
                        run += weight << sym;
                        weight <<= 1;
                        if run > self.size {
                            return Err(bad("bad bzip2 block"));
                        }
                        continue;
                    }
                    if run > 0 {
                        if run > self.size - self.block.len() {
                            return Err(bad("bad bzip2 block"));
                        }
                        self.block.resize(self.block.len() + run, front[0] as u32);
                        counts[front[0] as usize] += run as u32;
                        (run, weight) = (0, 1);
                    }
                    if sym == end {
                        break 'all;
                    }
                    if self.block.len() == self.size {
                        return Err(bad("bad bzip2 block"));
                    }
                    let i = sym - 1;
                    let v = front[i];
                    front.copy_within(..i, 1);
                    front[0] = v;
                    self.block.push(v as u32);
                    counts[v as usize] += 1;
                }
            }
            return Err(bad("bad bzip2 block"));
        }
        let n = self.block.len();
        if start >= n.max(1) {
            return Err(bad("bad bzip2 block"));
        }
        let mut next = 0;
        for c in &mut counts {
            next += std::mem::replace(c, next);
        }
        for i in 0..n {
            let c = &mut counts[(self.block[i] & 255) as usize];
            self.block[*c as usize] |= (i as u32) << 8;
            *c += 1;
        }
        self.left = n;
        self.at = self.block.get(start).map_or(0, |v| v >> 8);
        (self.run, self.again, self.crc) = (0, 0, !0);
        Ok(())
    }
}

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n == 0 && !buf.is_empty() && !self.done {
            while n < buf.len() {
                if self.again > 0 {
                    let k = (buf.len() - n).min(self.again as usize);
                    buf[n..n + k].fill(self.last);
                    self.crc = (0..k).fold(self.crc, |c, _| crc_byte(c, self.last));
                    self.again -= k as u8;
                    n += k;
                    continue;
                }
                if self.left == 0 {
                    break;
                }
                let v = self.block[self.at as usize];
                self.at = v >> 8;
                self.left -= 1;
                let c = v as u8;
                if self.run == 4 {
                    self.again = c;
                    self.run = 0;
                    continue;
                }
                self.run = if c == self.last && self.run > 0 { self.run + 1 } else { 1 };
                self.last = c;
                self.crc = crc_byte(self.crc, c);
                buf[n] = c;
                n += 1;
            }
            if n == 0 {
                self.done = !self.next_block()?;
            }
        }
        Ok(n)
    }
}

// ---- writing ----

/// Packs a stream. `finish` has to be called.
pub struct Writer<W: Write> {
    to: W,
    out: Vec<u8>,
    acc: u64,
    n: u32,
    /// The block being gathered, runs shortened, and its limit.
    block: Vec<u8>,
    max: usize,
    last: u8,
    run: u8,
    crc: u32,
    all: u32,
}

impl<W: Write> Writer<W> {
    /// `level` 1 to 9: the block size in 100 KB.
    pub fn new(to: W, level: u8) -> Self {
        let level = level.clamp(1, 9);
        let max = level as usize * 100_000 - 19;
        Writer { to, out: vec![b'B', b'Z', b'h', b'0' + level], acc: 0, n: 0, block: Vec::new(), max, last: 0, run: 0, crc: !0, all: 0 }
    }

    fn put(&mut self, v: u32, k: u32) {
        self.acc = self.acc << k | v as u64;
        self.n += k;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
    }

    fn end_run(&mut self) {
        let (c, n) = (self.last, self.run as usize);
        self.crc = (0..n).fold(self.crc, |s, _| crc_byte(s, c));
        self.block.extend(&[c; 4][..n.min(4)]);
        if n >= 4 {
            self.block.push(n as u8 - 4);
        }
        self.run = 0;
    }

    fn end_block(&mut self) -> io::Result<()> {
        let crc = !std::mem::replace(&mut self.crc, !0);
        self.all = self.all.rotate_left(1) ^ crc;
        self.put((BLOCK_MAGIC >> 24) as u32, 24);
        self.put(BLOCK_MAGIC as u32 & 0xff_ffff, 24);
        self.put(crc, 32);
        self.put(0, 1);
        let mut used = [false; 256];
        self.block.iter().for_each(|c| used[*c as usize] = true);
        let start = rotate_sort(&mut self.block);
        self.put(start as u32, 24);
        self.put(used.chunks(16).fold(0, |v, g| v << 1 | g.contains(&true) as u32), 16);
        for g in used.chunks(16).filter(|g| g.contains(&true)) {
            self.put(g.iter().fold(0, |v, u| v << 1 | *u as u32), 16);
        }
        let (syms, count) = to_front(&self.block, &used);
        self.block.clear();
        self.codes(&syms, count);
        self.to.write_all(&self.out)?;
        self.out.clear();
        Ok(())
    }

    /// Writes the symbols (`count` kinds) with 2 to 6 tables, each group with the best.
    fn codes(&mut self, syms: &[u16], count: usize) {
        let tables = match syms.len() {
            ..200 => 2,
            200..600 => 3,
            600..1200 => 4,
            1200..2400 => 5,
            _ => 6,
        };
        let mut freq = [0u32; 258];
        syms.iter().for_each(|s| freq[*s as usize] += 1);
        // To start with, each table favours a part of the symbols with its share of the data.
        let mut lens = vec![[15u8; 258]; tables];
        let (mut from, mut left) = (0, syms.len() as u32);
        for (t, l) in lens.iter_mut().enumerate() {
            let share = left / (tables - t) as u32;
            let (mut to, mut sum) = (from, 0);
            while to < count && (sum < share || to == from) {
                sum += freq[to];
                to += 1;
            }
            l[from..to].fill(0);
            left -= sum;
            from = to;
        }
        let mut selectors = Vec::new();
        for _ in 0..4 {
            selectors.clear();
            let mut freqs = vec![[0u32; 258]; tables];
            // Per symbol its cost in every table, side by side.
            let mut cost = [0u128; 258];
            for (s, c) in cost[..count].iter_mut().enumerate() {
                *c = lens.iter().rev().fold(0, |v, l| v << 16 | l[s] as u128);
            }
            for g in syms.chunks(GROUP) {
                let sum: u128 = g.iter().map(|s| cost[*s as usize]).sum();
                let best = (0..tables).min_by_key(|t| (sum >> (t * 16)) as u16).unwrap_or(0);
                selectors.push(best as u8);
                g.iter().for_each(|s| freqs[best][*s as usize] += 1);
            }
            for (l, f) in lens.iter_mut().zip(&mut freqs) {
                // Every symbol needs a code.
                f[..count].iter_mut().for_each(|f| *f = (*f).max(1));
                code_lengths(&f[..count], 17, &mut l[..count]);
            }
        }
        self.put(tables as u32, 3);
        self.put(selectors.len() as u32, 15);
        let mut order = [0u8, 1, 2, 3, 4, 5];
        for s in &selectors {
            let j = order.iter().position(|o| o == s).unwrap_or(0);
            order[..=j].rotate_right(1);
            self.put((1 << (j + 1)) - 2, j as u32 + 1);
        }
        let mut codes = Vec::new();
        for l in &lens {
            let l = &l[..count];
            let mut now = l[0];
            self.put(now as u32, 5);
            for &want in l {
                while now != want {
                    let (bits, next) = if now < want { (0b10, now + 1) } else { (0b11, now - 1) };
                    self.put(bits, 2);
                    now = next;
                }
                self.put(0, 1);
            }
            let mut c = [(0u32, 0u32); 258];
            let mut code = 0;
            for n in 1..=17 {
                for (s, _) in l.iter().enumerate().filter(|(_, l)| **l == n) {
                    c[s] = (code, n as u32);
                    code += 1;
                }
                code <<= 1;
            }
            codes.push(c);
        }
        for (g, s) in syms.chunks(GROUP).zip(&selectors) {
            for sym in g {
                let (v, k) = codes[*s as usize][*sym as usize];
                self.put(v, k);
            }
        }
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.end_run();
        if !self.block.is_empty() {
            self.end_block()?;
        }
        self.put((END_MAGIC >> 24) as u32, 24);
        self.put(END_MAGIC as u32 & 0xff_ffff, 24);
        self.put(self.all, 32);
        self.put(0, (8 - self.n) % 8);
        self.to.write_all(&self.out)?;
        Ok(self.to)
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for &c in buf {
            if c == self.last && self.run > 0 && self.run < 255 {
                self.run += 1;
                continue;
            }
            self.end_run();
            if self.block.len() + 5 > self.max {
                self.end_block()?;
            }
            (self.last, self.run) = (c, 1);
        }
        Ok(buf.len())
    }
    /// The block being gathered stays.
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// Moves each byte to the front of the used ones: its place + 1, and runs of the front
/// one as digits 0 and 1. Also the count of symbols, the end one (the last) included.
fn to_front(block: &[u8], used: &[bool; 256]) -> (Vec<u16>, usize) {
    let mut front: Vec<u8> = (0..=255).filter(|c| used[*c as usize]).collect();
    let end = front.len() as u16 + 1;
    let mut out = Vec::with_capacity(block.len() + 1);
    let mut run = 0usize;
    let digits = |run: &mut usize, out: &mut Vec<u16>| {
        while *run > 0 {
            *run -= 1;
            out.push((*run & 1) as u16);
            *run >>= 1;
        }
    };
    for &c in block {
        if c == front[0] {
            run += 1;
            continue;
        }
        digits(&mut run, &mut out);
        let mut held = front[0];
        let mut i = 0;
        while held != c {
            i += 1;
            std::mem::swap(&mut held, &mut front[i]);
        }
        front[0] = c;
        out.push(i as u16 + 1);
    }
    digits(&mut run, &mut out);
    out.push(end);
    (out, end as usize + 1)
}

/// Sorts all rotations of `d` and leaves the last byte of each in it. Gives the place of
/// the unrotated one.
fn rotate_sort(d: &mut Vec<u8>) -> usize {
    let n = d.len();
    // Eight bytes can be read from every place.
    (0..8).for_each(|i| d.push(d[i]));
    let pair = |i: usize| (d[i] as usize) << 8 | d[i + 1] as usize;
    let mut heads = vec![0u32; (1 << 16) + 1];
    (0..n).for_each(|i| heads[pair(i) + 1] += 1);
    (0..1 << 16).for_each(|p| heads[p + 1] += heads[p]);
    let mut order = vec![0u32; n];
    let mut next = heads.clone();
    for i in 0..n {
        let h = &mut next[pair(i)];
        order[*h as usize] = i as u32;
        *h += 1;
    }
    let groups: Vec<(u32, u32)> = heads.windows(2).filter(|w| w[1] - w[0] > 1).map(|w| (w[0], w[1])).collect();
    if !by_bytes(d, n, &mut order, &groups) {
        by_ranks(d, n, &mut order, groups);
    }
    let mut start = 0;
    let last: Vec<u8> = order.iter().enumerate().map(|(at, &i)| {
        if i == 0 {
            start = at;
            d[n - 1]
        } else {
            d[i as usize - 1]
        }
    }).collect();
    *d = last;
    start
}

/// Sorts the groups, equal in two bytes, by the eight after them, and so on. False when
/// long repeats make that too slow.
fn by_bytes(d: &[u8], n: usize, order: &mut [u32], groups: &[(u32, u32)]) -> bool {
    let mut work = 16 * n;
    let mut todo: Vec<(u32, u32, u32)> = Vec::new();
    let mut keys: Vec<(u64, u32)> = Vec::new();
    for &(from, to) in groups {
        todo.push((from, to, 2));
        while let Some((from, to, depth)) = todo.pop() {
            let group = &mut order[from as usize..to as usize];
            if group.len() > work {
                return false;
            }
            work -= group.len();
            keys.clear();
            keys.extend(group.iter().map(|&i| {
                let at = (i as usize + depth as usize) % n;
                let mut b = [0; 8];
                b.copy_from_slice(&d[at..at + 8]);
                (u64::from_be_bytes(b), i)
            }));
            keys.sort_unstable_by_key(|k| k.0);
            let mut a = 0;
            while a < keys.len() {
                let same = keys[a..].iter().take_while(|k| k.0 == keys[a].0).count();
                keys[a..a + same].iter().zip(&mut group[a..]).for_each(|(k, g)| *g = k.1);
                if same > 1 && depth as usize + 8 < n {
                    todo.push((from + a as u32, from + (a + same) as u32, depth + 8));
                }
                a += same;
            }
        }
    }
    true
}

/// Sorts by the rank of what follows, over twice the length each time.
fn by_ranks(d: &[u8], n: usize, order: &mut [u32], groups: Vec<(u32, u32)>) {
    // `by_bytes` may have sorted some further, but only inside the groups.
    let mut rank = vec![0u32; n];
    order.iter().enumerate().for_each(|(at, i)| rank[*i as usize] = at as u32);
    for &(from, to) in &groups {
        order[from as usize..to as usize].iter().for_each(|i| rank[*i as usize] = from);
    }
    debug_assert!(groups.iter().all(|g| d[order[g.0 as usize] as usize] == d[order[g.1 as usize - 1] as usize]));
    let (mut groups, mut next) = (groups, Vec::new());
    let mut keys: Vec<u64> = Vec::new();
    let mut step = 2;
    while !groups.is_empty() && step < n {
        for &(from, to) in &groups {
            let group = &mut order[from as usize..to as usize];
            keys.clear();
            keys.extend(group.iter().map(|&i| (rank[(i as usize + step) % n] as u64) << 32 | i as u64));
            keys.sort_unstable();
            keys.iter().zip(group.iter_mut()).for_each(|(k, g)| *g = *k as u32);
            let mut a = 0;
            while a < keys.len() {
                let same = keys[a..].iter().take_while(|k| *k >> 32 == keys[a] >> 32).count();
                let head = from + a as u32;
                keys[a..a + same].iter().for_each(|k| rank[*k as u32 as usize] = head);
                if same > 1 {
                    next.push((head, head + same as u32));
                }
                a += same;
            }
        }
        std::mem::swap(&mut groups, &mut next);
        next.clear();
        step *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(d: &[u8], level: u8) -> Vec<u8> {
        let mut w = Writer::new(Vec::new(), level);
        d.chunks(9999).for_each(|c| w.write_all(c).unwrap());
        w.finish().unwrap()
    }

    fn unpack(b: &[u8]) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        Reader::new(b).read_to_end(&mut v).map(|_| v)
    }

    /// "hello hello hello\n" from the bzip2 program.
    #[rustfmt::skip]
    const HELLO: [u8; 47] = [0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0xe5, 0xb5, 0xf3, 0x09, 0x00, 0x00, 0x04, 0x51, 0x00, 0x00, 0x10, 0x40, 0x00, 0x02, 0x44, 0xa0, 0x00, 0x21, 0xb5, 0x18, 0x0c, 0x02, 0x90, 0x69, 0xc2, 0xa3, 0x0b, 0xb9, 0x22, 0x9c, 0x28, 0x48, 0x72, 0xda, 0xf9, 0x84, 0x80];

    #[test]
    fn round_trip() {
        let mut seed = 3u32;
        let mut rnd = move |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) % n
        };
        let lens = [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 255, 256, 260, 1000, 99_981, 250_000];
        for n in lens {
            for kind in 0..7 {
                let d: Vec<u8> = (0..n).map(|i| match kind {
                    0 => 0,
                    1 => rnd(256) as u8,
                    2 => (i % 2) as u8,
                    3 => (i / 300) as u8,
                    4 => (i % 1000 / 4) as u8,
                    5 => rnd(1 << 20).trailing_zeros() as u8,
                    _ => b"abcab"[i % 5],
                }).collect();
                let z = pack(&d, 1);
                assert!(unpack(&z).unwrap() == d, "{n} {kind}");
                if n < 10 {
                    (0..z.len()).for_each(|cut| assert_eq!(unpack(&z[..cut]).unwrap_err().kind(), io::ErrorKind::UnexpectedEof));
                }
            }
        }
    }

    #[test]
    fn both_sorts_agree() {
        let mut seed = 3u32;
        for n in [2usize, 9, 100, 700] {
            for k in [2, 3, 200] {
                let d: Vec<u8> = (0..n).map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    ((seed >> 16) % k) as u8
                }).collect();
                let turned = |i: &u32| d.iter().cycle().skip(*i as usize).take(n).copied().collect::<Vec<_>>();
                let text = |v: &[u32]| v.iter().map(turned).collect::<Vec<_>>();
                let mut want: Vec<u32> = (0..n as u32).collect();
                want.sort_by_cached_key(turned);
                let want = text(&want);
                let pair = |i: &u32| turned(i)[..2].to_vec();
                let mut a: Vec<u32> = (0..n as u32).collect();
                a.sort_by_key(pair);
                let mut groups = Vec::new();
                for g in a.chunk_by(|x, y| pair(x) == pair(y)) {
                    let from = groups.last().map_or(0, |g: &(u32, u32)| g.1);
                    groups.push((from, from + g.len() as u32));
                }
                let mut b = a.clone();
                let mut long = d.clone();
                long.extend(d.iter().cycle().take(8));
                assert!(by_bytes(&long, n, &mut a, &groups));
                by_ranks(&long, n, &mut b, groups);
                assert_eq!((text(&a), text(&b)), (want.clone(), want), "{n} {k}");
            }
        }
    }

    #[test]
    fn streams_follow_one_another() {
        let (a, b) = (pack(b"first, ", 9), pack(b"second", 1));
        assert_eq!(unpack(&[&a[..], &pack(b"", 5), &b, &[0; 99]].concat()).unwrap(), b"first, second");
        assert_eq!(unpack(&[&a[..], b"junk"].concat()).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(unpack(&HELLO).unwrap(), b"hello hello hello\n");
    }

    #[test]
    fn damage_is_found_and_does_not_panic() {
        let d: Vec<u8> = (0..3000u32).map(|i| (i * i / 50) as u8).collect();
        let good = pack(&d, 1);
        let mut seed = 11u32;
        for _ in 0..4000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let mut b = good.clone();
            b[(seed >> 8) as usize % good.len()] ^= 1 << (seed >> 28 & 7);
            // The bits that fill up the last byte mean nothing.
            assert!(unpack(&b).map_or(true, |v| v == d));
        }
    }
}
