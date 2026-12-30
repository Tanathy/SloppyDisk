//! WebP without loss (RFC 9649, section 3). Pixels are held as `0xAARRGGBB`.

use super::{damaged, Error, Limits, Res, CUT};

/// Near pixels by their code: how far to the left and up.
const NEAR: [(i8, i8); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1), (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3), (3, 2), (-3, 2),
    (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1), (3, 3), (-3, 3), (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0), (1, 5), (-1, 5), (5, 1), (-5, 1),
    (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4), (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0), (1, 6), (-1, 6), (6, 1), (-6, 1), (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5),
    (5, 4), (-5, 4), (3, 6), (-3, 6), (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1), (4, 6), (-4, 6), (6, 4), (-6, 4), (2, 7), (-2, 7), (7, 2), (-7, 2),
    (3, 7), (-3, 7), (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7), (-4, 7), (7, 4), (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5),
    (8, 4), (6, 7), (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

/// From the lowest bit up.
struct Bits<'a> {
    d: &'a [u8],
    held: u64,
    n: u32,
    /// Bits made up behind the end.
    made: u32,
}

impl Bits<'_> {
    /// At least 32.
    #[inline(always)]
    fn fill(&mut self) {
        if self.n < 32 {
            if let Some((a, rest)) = self.d.split_first_chunk::<4>() {
                self.held |= u64::from(u32::from_le_bytes(*a)) << self.n;
                self.n += 32;
                self.d = rest;
            } else {
                self.fill_slowly();
            }
        }
    }

    #[cold]
    fn fill_slowly(&mut self) {
        while self.n < 32 {
            match self.d.split_off_first() {
                Some(b) => self.held |= u64::from(*b) << self.n,
                None => self.made += 8,
            }
            self.n += 8;
        }
    }

    fn spent(&self) -> bool {
        self.made > self.n
    }

    #[inline(always)]
    fn skip(&mut self, n: u32) {
        self.held >>= n;
        self.n -= n;
    }

    /// Up to 32.
    #[inline(always)]
    fn take(&mut self, n: u32) -> u32 {
        self.fill();
        let v = (self.held & ((1 << n) - 1)) as u32;
        self.skip(n);
        v
    }

    fn flag(&mut self) -> bool {
        self.take(1) != 0
    }
}

const FAST: u32 = 9;

/// A prefix code.
struct Code {
    /// By the next bits: symbol and length; length 0 for those longer than the table.
    table: Vec<(u16, u8)>,
    mask: u32,
    /// Longer ones: by length how many codes there are, and all symbols in their order.
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Code {
    fn single(symbol: u16) -> Code {
        Code { table: vec![(symbol, 0)], mask: 0, counts: [0; 16], symbols: Vec::new() }
    }

    fn new(lens: &[u8]) -> Res<Code> {
        let mut counts = [0u16; 16];
        lens.iter().for_each(|l| counts[*l as usize] += 1);
        counts[0] = 0;
        let used: u32 = counts.iter().map(|c| u32::from(*c)).sum();
        if used == 0 {
            // It may stand for what never comes.
            return Ok(Code::single(0));
        }
        if used == 1 {
            return Ok(Code::single(lens.iter().position(|l| *l > 0).unwrap_or(0) as u16));
        }
        let room: u32 = (1..16).map(|l| u32::from(counts[l]) << (15 - l)).sum();
        if room != 1 << 15 {
            return damaged("bad prefix code");
        }
        let longest = counts.iter().rposition(|c| *c > 0).unwrap_or(1) as u32;
        let bits = longest.min(FAST);
        let mut c = Code { table: vec![(0, 0); 1 << bits], mask: (1 << bits) - 1, counts, symbols: Vec::new() };
        let mut code = 0u32;
        for len in 1..=longest {
            code <<= 1;
            for (s, _) in lens.iter().enumerate().filter(|l| u32::from(*l.1) == len) {
                if len <= bits {
                    let at = (code.reverse_bits() >> (32 - len)) as usize;
                    c.table.iter_mut().skip(at).step_by(1 << len).for_each(|t| *t = (s as u16, len as u8));
                }
                if longest > bits {
                    c.symbols.push(s as u16);
                }
                code += 1;
            }
        }
        Ok(c)
    }

    /// After `fill`; at most 15 bits.
    #[inline(always)]
    fn read(&self, b: &mut Bits) -> usize {
        let (s, len) = self.table[(b.held as u32 & self.mask) as usize];
        if len > 0 || self.mask == 0 {
            b.skip(len.into());
            return s.into();
        }
        self.read_long(b)
    }

    fn read_long(&self, b: &mut Bits) -> usize {
        let (mut code, mut first, mut at) = (0, 0, 0);
        for len in 1..16 {
            code |= (b.held >> (len - 1)) as u32 & 1;
            let n = u32::from(self.counts[len]);
            if code < first + n {
                b.skip(len as u32);
                return self.symbols[(at + code - first) as usize].into();
            }
            at += n;
            first = (first + n) << 1;
            code <<= 1;
        }
        0
    }

    fn load(b: &mut Bits, symbols: usize) -> Res<Code> {
        let mut lens = vec![0u8; symbols];
        if b.flag() {
            let two = b.flag();
            let first = if b.flag() { b.take(8) } else { b.take(1) } as usize;
            *lens.get_mut(first).ok_or(Error::Damaged("bad prefix code"))? = 1;
            if two {
                *lens.get_mut(b.take(8) as usize).ok_or(Error::Damaged("bad prefix code"))? = 1;
            }
            return Code::new(&lens);
        }
        const ORDER: [u8; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let mut own = [0; 19];
        let n = 4 + b.take(4) as usize;
        ORDER[..n].iter().for_each(|o| own[*o as usize] = b.take(3) as u8);
        let own = Code::new(&own)?;
        let mut left = symbols;
        if b.flag() {
            let bits = 2 + 2 * b.take(3);
            left = 2 + b.take(bits) as usize;
            if left > symbols {
                return damaged("bad prefix code");
            }
        }
        let (mut at, mut last) = (0, 8);
        while at < symbols && left > 0 {
            left -= 1;
            b.fill();
            let (v, n) = match own.read(b) {
                16 => (last, 3 + b.take(2)),
                17 => (0, 3 + b.take(3)),
                18 => (0, 11 + b.take(7)),
                v => {
                    if v > 0 {
                        last = v as u8;
                    }
                    (v as u8, 1)
                }
            };
            lens.get_mut(at..at + n as usize).ok_or(Error::Damaged("bad prefix code"))?.fill(v);
            at += n as usize;
        }
        if b.spent() {
            return Err(CUT);
        }
        Code::new(&lens)
    }
}

/// A number told by a symbol and more bits.
#[inline(always)]
fn far(b: &mut Bits, symbol: usize) -> usize {
    if symbol < 4 {
        return symbol + 1;
    }
    let more = (symbol as u32 - 2) >> 1;
    ((2 + (symbol & 1)) << more) + b.take(more) as usize + 1
}

/// Sides divided, rounded up.
fn part(v: usize, bits: u32) -> usize {
    v.div_ceil(1 << bits)
}

/// Pixels of a picture or of one of those that steer it.
fn pixels(b: &mut Bits, w: usize, h: usize, main: bool) -> Res<Vec<u32>> {
    let cache_bits = if b.flag() { b.take(4) } else { 0 };
    if cache_bits > 11 || b.spent() {
        return damaged("bad colour cache");
    }
    // Which codes count where.
    let (mut groups, mut bits, mut which) = (1, 0, Vec::new());
    if main && b.flag() {
        bits = b.take(3) + 2;
        which = pixels(b, part(w, bits), part(h, bits), false)?;
        which.iter_mut().for_each(|p| *p = *p >> 8 & 0xffff);
        groups = which.iter().max().map_or(1, |m| *m as usize + 1);
    }
    let mut codes = Vec::new();
    for _ in 0..groups {
        let mut of = |n| Code::load(b, n);
        codes.push([of(280 + if cache_bits > 0 { 1 << cache_bits } else { 0 })?, of(256)?, of(256)?, of(256)?, of(40)?]);
    }
    let mut cache = vec![0u32; 1 << cache_bits];
    // Pixels up to there are in it.
    let mut kept = 0;
    let slot = |p: u32| (0x1e35_a7bdu32.wrapping_mul(p) >> (32 - cache_bits)) as usize;
    let len = w * h;
    // It grows with what is read, whatever size is told.
    let mut px: Vec<u32> = Vec::with_capacity(len.min(1 << 20));
    let mut code = &codes[0];
    let mask = if which.is_empty() { usize::MAX } else { (1 << bits) - 1 };
    let (mut x, mut y) = (0, 0);
    while px.len() < len {
        if x & mask == 0 && !which.is_empty() {
            code = &codes[which[(y >> bits) * part(w, bits) + (x >> bits)] as usize];
        }
        b.fill();
        let g = code[0].read(b);
        if g < 256 {
            let r = code[1].read(b);
            b.fill();
            let blue = code[2].read(b);
            let a = code[3].read(b);
            px.push((a << 24 | r << 16 | g << 8 | blue) as u32);
            x += 1;
            if x == w {
                (x, y) = (0, y + 1);
            }
        } else if g < 280 {
            let n = far(b, g - 256).min(len - px.len());
            b.fill();
            let s = code[4].read(b);
            let back = match far(b, s) {
                c @ 1..=120 => {
                    let (dx, dy) = NEAR[c - 1];
                    (i64::from(dx) + i64::from(dy) * w as i64).max(1) as usize
                }
                c => c - 120,
            };
            let at = px.len().checked_sub(back).ok_or(Error::Damaged("bad distance"))?;
            if back >= n {
                px.extend_from_within(at..at + n);
            } else {
                (at..at + n).for_each(|i| px.push(px[i]));
            }
            (x, y) = (px.len() % w, px.len() / w);
            if x & mask != 0 && !which.is_empty() && px.len() < len {
                code = &codes[which[(y >> bits) * part(w, bits) + (x >> bits)] as usize];
            }
        } else {
            px[kept..].iter().for_each(|p| cache[slot(*p)] = *p);
            kept = px.len();
            px.push(cache[g - 280]);
            x += 1;
            if x == w {
                (x, y) = (0, y + 1);
            }
        }
        if b.spent() {
            return Err(CUT);
        }
        // Not to fall too far behind.
        if cache_bits > 0 && px.len() - kept > 4096 {
            px[kept..].iter().for_each(|p| cache[slot(*p)] = *p);
            kept = px.len();
        }
    }
    Ok(px)
}

enum Turn {
    Guess(u32, Vec<u32>),
    Colour(u32, Vec<u32>),
    Green,
    /// Bits that tell how many pixels share one, and the palette.
    Palette(u32, Vec<u32>),
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    let Some([0x2f, a, b, c, e, ..]) = d.first_chunk::<5>() else { return damaged("no signature") };
    let v = u32::from_le_bytes([*a, *b, *c, *e]);
    if v >> 29 != 0 { damaged("unknown version") } else { Ok(((v & 0x3fff) + 1, (v >> 14 & 0x3fff) + 1)) }
}

/// The pixels, and whether their alpha counts.
pub fn decode(d: &[u8], limits: &Limits) -> Res<(u32, u32, Vec<u32>, bool)> {
    let (w, h) = size(d)?;
    limits.bytes(w, h, 4)?;
    Ok((w, h, bare(&d[5..], w, h)?, d[4] & 0x10 != 0))
}

/// Without the header, as alpha is stored.
pub fn bare(d: &[u8], width: u32, height: u32) -> Res<Vec<u32>> {
    let b = &mut Bits { d, held: 0, n: 0, made: 0 };
    let (w, h) = (width as usize, height as usize);
    let mut turns = Vec::new();
    // Narrower when pixels share one.
    let mut now = w;
    let mut seen = 0;
    while b.flag() {
        let kind = b.take(2);
        if seen >> kind & 1 != 0 {
            return damaged("a transform comes twice");
        }
        seen |= 1 << kind;
        turns.push(match kind {
            0 | 1 => {
                let bits = b.take(3) + 2;
                let v = pixels(b, part(now, bits), part(h, bits), false)?;
                if kind == 0 { Turn::Guess(bits, v) } else { Turn::Colour(bits, v) }
            }
            2 => Turn::Green,
            _ => {
                let n = b.take(8) as usize + 1;
                let mut p = pixels(b, n, 1, false)?;
                (1..n).for_each(|i| p[i] = sum(p[i], p[i - 1]));
                let bits = match n {
                    1 | 2 => 3,
                    3 | 4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                now = part(now, bits);
                // Behind the palette all is clear.
                p.resize(256, 0);
                Turn::Palette(bits, p)
            }
        });
    }
    let mut px = pixels(b, now, h, true)?;
    for t in turns.iter().rev() {
        match t {
            Turn::Green => px.iter_mut().for_each(|p| {
                let g = *p >> 8 & 255;
                *p = sum(*p, g << 16 | g);
            }),
            Turn::Colour(bits, by) => colours(&mut px, now, *bits, by),
            Turn::Guess(bits, by) => guesses(&mut px, now, *bits, by),
            Turn::Palette(bits, p) => {
                now = w;
                let packed = part(w, *bits);
                let (each, mask) = (8 >> bits, (1u32 << (8 >> bits)) - 1);
                let mut out = Vec::with_capacity(w * h);
                for row in px.chunks_exact(packed) {
                    out.extend((0..w).map(|x| p[(row[x >> bits] >> 8 >> ((x & ((1 << bits) - 1)) * each) & mask) as usize]));
                }
                px = out;
            }
        }
    }
    Ok(px)
}

/// Each channel by itself.
#[inline(always)]
fn sum(a: u32, b: u32) -> u32 {
    (a & 0xff00_ff00).wrapping_add(b & 0xff00_ff00) & 0xff00_ff00 | (a & 0x00ff_00ff).wrapping_add(b & 0x00ff_00ff) & 0x00ff_00ff
}

fn colours(px: &mut [u32], w: usize, bits: u32, by: &[u32]) {
    let share = |t: u32, c: u32| (i32::from(t as u8 as i8) * i32::from(c as u8 as i8)) >> 5;
    for (y, row) in px.chunks_exact_mut(w).enumerate() {
        let by = &by[(y >> bits) * part(w, bits)..];
        for (row, t) in row.chunks_mut(1 << bits).zip(by) {
            for p in row {
                let g = *p >> 8;
                let red = (*p >> 16).wrapping_add_signed(share(*t, g)) & 255;
                let blue = p.wrapping_add_signed(share(*t >> 8, g)).wrapping_add_signed(share(*t >> 16, red)) & 255;
                *p = *p & 0xff00_ff00 | red << 16 | blue;
            }
        }
    }
}

#[inline(always)]
fn mean(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefe_fefe) >> 1) + (a & b)
}

fn guesses(px: &mut [u32], w: usize, bits: u32, by: &[u32]) {
    // The first pixel has nothing before it, the first row only the left one.
    px[0] = sum(px[0], 0xff00_0000);
    (1..w).for_each(|x| px[x] = sum(px[x], px[x - 1]));
    let across = part(w, bits);
    for y in 1..px.len() / w {
        let (above, now) = px[(y - 1) * w..].split_at_mut(w);
        let now = &mut now[..w];
        now[0] = sum(now[0], above[0]);
        let by = &by[(y >> bits) * across..][..across];
        for (i, t) in by.iter().enumerate() {
            let (from, to) = ((i << bits).max(1), ((i + 1) << bits).min(w));
            // Above to the right of the last one lies the first of this row.
            macro_rules! run {
                ($f:expr) => {
                    for x in from..to {
                        let (l, t, tl) = (now[x - 1], above[x], above[x - 1]);
                        let tr = if x + 1 < w { above[x + 1] } else { now[0] };
                        let f: fn(u32, u32, u32, u32) -> u32 = $f;
                        now[x] = sum(now[x], f(l, t, tr, tl));
                    }
                };
            }
            match t >> 8 & 15 {
                1 => run!(|l, _, _, _| l),
                2 => run!(|_, t, _, _| t),
                3 => run!(|_, _, tr, _| tr),
                4 => run!(|_, _, _, tl| tl),
                5 => run!(|l, t, tr, _| mean(mean(l, tr), t)),
                6 => run!(|l, _, _, tl| mean(l, tl)),
                7 => run!(|l, t, _, _| mean(l, t)),
                8 => run!(|_, t, _, tl| mean(tl, t)),
                9 => run!(|_, t, tr, _| mean(t, tr)),
                10 => run!(|l, t, tr, tl| mean(mean(l, tl), mean(t, tr))),
                11 => run!(|l, t, _, tl| {
                    // Which of the two lies nearer to the guess of left and above less the corner.
                    let away = |p: u32| p.to_le_bytes().iter().zip(tl.to_le_bytes()).map(|(a, b)| i32::from(a.abs_diff(b))).sum::<i32>();
                    if away(t) < away(l) { l } else { t }
                }),
                12 => run!(|l, t, _, tl| {
                    let (l, t, c) = (l.to_le_bytes(), t.to_le_bytes(), tl.to_le_bytes());
                    u32::from_le_bytes(std::array::from_fn(|i| (i32::from(l[i]) + i32::from(t[i]) - i32::from(c[i])).clamp(0, 255) as u8))
                }),
                13 => run!(|l, t, _, tl| {
                    let (m, c) = (mean(l, t).to_le_bytes(), tl.to_le_bytes());
                    u32::from_le_bytes(std::array::from_fn(|i| (i32::from(m[i]) + (i32::from(m[i]) - i32::from(c[i])) / 2).clamp(0, 255) as u8))
                }),
                _ => run!(|_, _, _, _| 0xff00_0000),
            }
        }
    }
}
