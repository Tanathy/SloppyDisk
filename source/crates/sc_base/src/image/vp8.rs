//! VP8 (RFC 6386) as WebP uses it: one key frame.

use super::vp8_tables::{Chances, AC, COEFS, DC, MODES, UPDATES};
use super::{damaged, doubled, Bytes, Limits, Res, CUT};

/// Reads yes and no by their chances.
struct Coder<'a> {
    d: &'a [u8],
    held: u64,
    range: u32,
    /// Bits held beyond the eight that are compared.
    n: i32,
    /// Bytes made up behind the end.
    made: u32,
}

impl<'a> Coder<'a> {
    fn new(d: &'a [u8]) -> Self {
        Coder { d, held: 0, range: 255, n: -8, made: 0 }
    }

    #[cold]
    fn fill(&mut self) {
        if let Some((a, rest)) = self.d.split_first_chunk::<4>() {
            self.held = self.held << 32 | u64::from(u32::from_be_bytes(*a));
            self.n += 32;
            self.d = rest;
        } else {
            let b = self.d.split_off_first().map_or_else(
                || {
                    self.made += 1;
                    0
                },
                |b| u64::from(*b),
            );
            self.held = self.held << 8 | b;
            self.n += 8;
        }
    }

    /// `p` of 256 is the chance of a no.
    #[inline(always)]
    fn bit(&mut self, p: u8) -> bool {
        if self.n < 0 {
            self.fill();
        }
        let split = 1 + (((self.range - 1) * u32::from(p)) >> 8);
        let at = u64::from(split) << self.n;
        let yes = self.held >= at;
        if yes {
            self.held -= at;
            self.range -= split;
        } else {
            self.range = split;
        }
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.n -= shift as i32;
        yes
    }

    fn flag(&mut self) -> bool {
        self.bit(128)
    }

    fn number(&mut self, bits: u32) -> i32 {
        (0..bits).fold(0, |v, _| v << 1 | self.flag() as i32)
    }

    /// Its sign comes last.
    fn signed(&mut self, bits: u32) -> i32 {
        let v = self.number(bits);
        if self.flag() { -v } else { v }
    }

    /// Whether it is told, then the number.
    fn maybe(&mut self, bits: u32) -> Option<i32> {
        self.flag().then(|| self.signed(bits))
    }
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    let mut b = Bytes(d);
    let tag = b.le24()?;
    if tag & 1 != 0 || b.array()? != [0x9d, 1, 0x2a] {
        return damaged("no key frame");
    }
    let (w, h) = (b.le16()? & 0x3fff, b.le16()? & 0x3fff);
    if w == 0 || h == 0 { damaged("no size") } else { Ok((w.into(), h.into())) }
}

/// Brightness or one of the colours. Around it a row above, a column to the left and four
/// more to the right.
struct Plane {
    stride: usize,
    px: Vec<u8>,
}

impl Plane {
    fn new(w: usize, h: usize) -> Plane {
        let stride = w + 5;
        let mut px = vec![0; stride * (h + 1)];
        px[..stride].fill(127);
        px.iter_mut().skip(stride).step_by(stride).for_each(|p| *p = 129);
        Plane { stride, px }
    }

    fn at(&self, x: usize, y: usize) -> usize {
        (y + 1) * self.stride + x + 1
    }

    fn row(&self, y: usize, w: usize) -> &[u8] {
        &self.px[self.at(0, y)..][..w]
    }
}

/// Of a segment: steps of brightness, of its means, of the colours, first coefficient and
/// others; then the strength of the filter.
#[derive(Clone, Copy, Default)]
struct Steps {
    y: [i32; 2],
    means: [i32; 2],
    uv: [i32; 2],
    level: i32,
}

/// How a macroblock is to be smoothed.
#[derive(Clone, Copy, Default)]
struct Smooth {
    level: u8,
    /// Its inner edges too.
    inner: bool,
}

const DC_MODE: u8 = 0;
const TM: u8 = 1;
const VE: u8 = 2;
const HE: u8 = 3;
/// The brightness is told in blocks of 4 × 4.
const SMALL: u8 = 4;

/// The picture as RGB.
pub fn decode(d: &[u8], limits: &Limits) -> Res<(u32, u32, Vec<u8>)> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("bmi2") {
        #[target_feature(enable = "avx2,bmi2")]
        fn fast(d: &[u8], limits: &Limits) -> Res<(u32, u32, Vec<u8>)> {
            decode_with(d, limits)
        }
        // SAFETY: the processor has both.
        return unsafe { fast(d, limits) };
    }
    decode_with(d, limits)
}

#[inline(always)]
fn decode_with(d: &[u8], limits: &Limits) -> Res<(u32, u32, Vec<u8>)> {
    let (width, height) = size(d)?;
    let len = limits.bytes(width, height, 3)?;
    let (w, h) = (width as usize, height as usize);
    let tag = Bytes(d).le24()?;
    let mut rest = Bytes(&d[10..]);
    let mut c = Coder::new(rest.take(tag as usize >> 5)?);
    c.number(2);

    let mut sides = [255; 3];
    let (mut own, mut fixed) = ([[0; 2]; 4], true);
    let segments = c.flag();
    let mut told = false;
    if segments {
        told = c.flag();
        if c.flag() {
            fixed = c.flag();
            (0..4).for_each(|i| own[i][0] = c.maybe(7).unwrap_or(0));
            (0..4).for_each(|i| own[i][1] = c.maybe(6).unwrap_or(0));
        } else {
            fixed = false;
        }
        if told {
            sides = sides.map(|p| if c.flag() { c.number(8) as u8 } else { p });
        }
    }
    let simple = c.flag();
    let (level, sharp) = (c.number(6), c.number(3));
    let mut shifts = [0; 2];
    if c.flag() && c.flag() {
        for i in 0..8 {
            // The others are for pictures that build on earlier ones.
            match c.maybe(6) {
                Some(v) if i % 4 == 0 => shifts[i / 4] = v,
                _ => {}
            }
        }
    }
    let parts = 1usize << c.number(2);
    let q = c.number(7);
    let by = [(); 5].map(|_| c.maybe(4).unwrap_or(0));
    let steps: [Steps; 4] = std::array::from_fn(|i| {
        let of = |v: i32, own: i32| if !segments { v } else if fixed { own } else { v + own };
        let q = of(q, own[i][0]);
        let at = |t: &[i32; 128], by: i32| t[(q + by).clamp(0, 127) as usize];
        Steps {
            y: [at(&DC, by[0]), at(&AC, 0)],
            means: [at(&DC, by[1]) * 2, (at(&AC, by[2]) * 155 / 100).max(8)],
            uv: [at(&DC, by[3]).min(132), at(&AC, by[4])],
            level: of(level, own[i][1]),
        }
    });
    c.flag();
    let mut chances = COEFS;
    for (c4, u4) in chances.iter_mut().flatten().flatten().flatten().zip(UPDATES.iter().flatten().flatten().flatten()) {
        if c.bit(*u4) {
            *c4 = c.number(8) as u8;
        }
    }
    let empty = c.flag().then(|| c.number(8) as u8);

    let mut lens = Bytes(rest.take(3 * (parts - 1))?);
    let mut coders = Vec::new();
    for _ in 0..parts - 1 {
        let n = (lens.le24()? as usize).min(rest.0.len());
        coders.push(Coder::new(rest.take(n)?));
    }
    coders.push(Coder::new(rest.0));

    let (across, down) = (w.div_ceil(16), h.div_ceil(16));
    let mut planes = [Plane::new(across * 16, down * 16), Plane::new(across * 8, down * 8), Plane::new(across * 8, down * 8)];
    let mut smooth = vec![Smooth::default(); across * down];
    // Modes of the small blocks, and which blocks had coefficients: brightness 4, colours 2
    // and 2, means 1.
    let (mut modes_above, mut some_above) = (vec![[DC_MODE; 4]; across], vec![[0u8; 9]; across]);
    for my in 0..down {
        let (mut modes_left, mut some_left) = ([DC_MODE; 4], [0u8; 9]);
        let coder = &mut coders[my % parts];
        if c.made > 8 || coder.made > 8 {
            return Err(CUT);
        }
        for mx in 0..across {
            let segment = if told {
                let i = c.bit(sides[0]) as usize;
                i * 2 + c.bit(sides[1 + i]) as usize
            } else {
                0
            };
            let skipped = empty.is_some_and(|p| c.bit(p));
            let mode = if !c.bit(145) {
                SMALL
            } else if !c.bit(156) {
                if c.bit(163) { VE } else { DC_MODE }
            } else if c.bit(128) {
                TM
            } else {
                HE
            };
            let mut small = [[mode; 4]; 4];
            if mode == SMALL {
                for (y, row) in small.iter_mut().enumerate() {
                    for (x, m) in row.iter_mut().enumerate() {
                        *m = small_mode(&mut c, &MODES[modes_above[mx][x] as usize][modes_left[y] as usize]);
                        (modes_above[mx][x], modes_left[y]) = (*m, *m);
                    }
                }
            } else {
                (modes_above[mx], modes_left) = ([mode; 4], [mode; 4]);
            }
            let colour = if !c.bit(142) {
                DC_MODE
            } else if !c.bit(114) {
                VE
            } else if c.bit(183) {
                TM
            } else {
                HE
            };

            let s = &steps[segment];
            let mut coefs = [[0i32; 16]; 24];
            let mut any = false;
            if skipped {
                some_above[mx][..8].fill(0);
                some_left[..8].fill(0);
                if mode != SMALL {
                    (some_above[mx][8], some_left[8]) = (0, 0);
                }
            } else {
                any = residue(coder, &chances, s, mode != SMALL, &mut coefs, &mut some_above[mx], &mut some_left);
            }

            let [y, u, v] = &mut planes;
            if mode == SMALL {
                let at = y.at(mx * 16, my * 16);
                let above = at - y.stride;
                // Of the macroblock above to the right; the last one repeats its end.
                let mut right: [u8; 4] = *y.px[above + 16..].first_chunk().ok_or(CUT)?;
                if mx + 1 == across && my > 0 {
                    right = [y.px[above + 15]; 4];
                }
                for (i, c) in coefs[..16].iter().enumerate() {
                    let at = at + i / 4 * 4 * y.stride + i % 4 * 4;
                    let mut edge = [0; 13];
                    // From the left bottom up, the corner, then to the right above.
                    (0..4).for_each(|k| edge[3 - k] = y.px[at + k * y.stride - 1]);
                    edge[4..13].copy_from_slice(&y.px[at - y.stride - 1..][..9]);
                    if i % 4 == 3 {
                        edge[9..].copy_from_slice(&right);
                    }
                    small_block(&mut y.px[at..], y.stride, small[i / 4][i % 4], &edge);
                    add(&mut y.px[at..], y.stride, c);
                }
            } else {
                block::<16>(y, mx, my, mode);
                for (i, c) in coefs[..16].iter().enumerate() {
                    let at = y.at(mx * 16 + i % 4 * 4, my * 16 + i / 4 * 4);
                    add(&mut y.px[at..], y.stride, c);
                }
            }
            for (p, coefs) in [u, v].into_iter().zip(coefs[16..].as_chunks::<4>().0) {
                block::<8>(p, mx, my, colour);
                for (i, c) in coefs.iter().enumerate() {
                    let at = p.at(mx * 8 + i % 2 * 4, my * 8 + i / 2 * 4);
                    add(&mut p.px[at..], p.stride, c);
                }
            }
            let level = s.level + shifts[0] + if mode == SMALL { shifts[1] } else { 0 };
            smooth[my * across + mx] = Smooth { level: level.clamp(0, 63) as u8, inner: mode == SMALL || any };
        }
    }
    if level > 0 {
        for (i, s) in smooth.iter().enumerate().filter(|s| s.1.level > 0) {
            soften(&mut planes, i % across, i / across, *s, simple, sharp as u8);
        }
    }

    let mut out = vec![0; len];
    let [y, u, v] = &planes;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (mut us, mut vs) = (vec![0; w], vec![0; w]);
    for (i, out) in out.chunks_exact_mut(w * 3).enumerate() {
        let near = i / 2;
        let far = if i % 2 == 0 { near.saturating_sub(1) } else { (near + 1).min(ch - 1) };
        doubled(u.row(near, cw), u.row(far, cw), (8, 8), &mut us);
        doubled(v.row(near, cw), v.row(far, cw), (8, 8), &mut vs);
        for (o, ((y, u), v)) in out.as_chunks_mut::<3>().0.iter_mut().zip(y.row(i, w).iter().zip(&us).zip(&vs)) {
            let (y, u, v) = ((i32::from(*y) * 19077) >> 8, i32::from(*u), i32::from(*v));
            *o = [y + ((v * 26149) >> 8) - 14234, y - ((u * 6419) >> 8) - ((v * 13320) >> 8) + 8708, y + ((u * 33050) >> 8) - 17685].map(|v| (v >> 6).clamp(0, 255) as u8);
        }
    }
    Ok((width, height, out))
}

fn small_mode(c: &mut Coder, p: &[u8; 9]) -> u8 {
    if !c.bit(p[0]) {
        0
    } else if !c.bit(p[1]) {
        1
    } else if !c.bit(p[2]) {
        2
    } else if !c.bit(p[3]) {
        if !c.bit(p[4]) { 3 } else { 5 + c.bit(p[5]) as u8 }
    } else if !c.bit(p[6]) {
        4
    } else if !c.bit(p[7]) {
        7
    } else {
        8 + c.bit(p[8]) as u8
    }
}

// ---------------------------------------------------------------- coefficients

/// All of a macroblock, multiplied out: 16 blocks of brightness, 4 and 4 of colour. False
/// when there is none.
#[inline(always)]
fn residue(c: &mut Coder, chances: &Chances, s: &Steps, means: bool, out: &mut [[i32; 16]; 24], above: &mut [u8; 9], left: &mut [u8; 9]) -> bool {
    let mut any = false;
    let (kind, from) = if means {
        let mut m = [0; 16];
        let n = tokens(c, &chances[1], above[8] + left[8], 0, s.means, &mut m);
        (above[8], left[8]) = ((n > 0) as u8, (n > 0) as u8);
        any |= n > 0;
        spread(&m).into_iter().zip(out.iter_mut()).for_each(|(v, o)| o[0] = v);
        (0, 1)
    } else {
        (3, 0)
    };
    for (i, o) in out[..16].iter_mut().enumerate() {
        let (a, l) = (&mut above[i % 4], &mut left[i / 4]);
        let n = tokens(c, &chances[kind], *a + *l, from, s.y, o);
        (*a, *l) = ((n > from) as u8, (n > from) as u8);
        any |= n > from;
    }
    for (i, o) in out[16..].iter_mut().enumerate() {
        let (a, l) = (&mut above[4 + i / 4 * 2 + i % 2], &mut left[4 + i / 4 * 2 + i % 4 / 2]);
        let n = tokens(c, &chances[2], *a + *l, 0, s.uv, o);
        (*a, *l) = ((n > 0) as u8, (n > 0) as u8);
        any |= n > 0;
    }
    any
}

const ZIGZAG: [u8; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
const BANDS: [u8; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];

/// The coefficients of a block from place `n` on; returns the place behind the last one.
#[inline(always)]
fn tokens(c: &mut Coder, chances: &[[[u8; 11]; 3]; 8], before: u8, mut n: usize, step: [i32; 2], out: &mut [i32; 16]) -> usize {
    let from = n;
    let mut p = &chances[BANDS[n] as usize][before as usize];
    let mut end = from;
    while n < 16 {
        if !c.bit(p[0]) {
            return end;
        }
        while !c.bit(p[1]) {
            n += 1;
            p = &chances[BANDS[n] as usize][0];
            if n == 16 {
                return 16;
            }
        }
        let at = n;
        n += 1;
        let next = &chances[BANDS[n] as usize];
        let v = if c.bit(p[2]) {
            let v = large(c, p);
            p = &next[2];
            v
        } else {
            p = &next[1];
            1
        };
        let v = if c.bit(128) { -v } else { v };
        out[ZIGZAG[at] as usize] = v * step[(at > 0) as usize];
        end = n;
    }
    end
}

fn large(c: &mut Coder, p: &[u8; 11]) -> i32 {
    if !c.bit(p[3]) {
        return if !c.bit(p[4]) { 2 } else { 3 + c.bit(p[5]) as i32 };
    }
    if !c.bit(p[6]) {
        return if !c.bit(p[7]) { 5 + c.bit(159) as i32 } else { 7 + 2 * c.bit(165) as i32 + c.bit(145) as i32 };
    }
    let high = c.bit(p[8]) as usize;
    let k = high * 2 + c.bit(p[9 + high]) as usize;
    let more: &[u8] = [&[173, 148, 140][..], &[176, 155, 140, 135], &[180, 157, 141, 134, 130], &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]][k];
    more.iter().fold(0, |v, p| v * 2 + c.bit(*p) as i32) + 3 + (8 << k)
}

/// The first coefficients of the 16 blocks from those of their means.
fn spread(m: &[i32; 16]) -> [i32; 16] {
    let turn = |a: i32, b: i32, c: i32, d: i32| [a + d + b + c, a - d + b - c, a + d - b - c, a - d - b + c];
    let mut t = [0; 16];
    for i in 0..4 {
        let v = turn(m[i], m[4 + i], m[8 + i], m[12 + i]);
        (0..4).for_each(|k| t[k * 4 + i] = v[k]);
    }
    let mut o = [0; 16];
    for (o, t) in o.as_chunks_mut::<4>().0.iter_mut().zip(t.as_chunks::<4>().0) {
        *o = turn(t[0] + 3, t[1], t[2], t[3]).map(|v| v >> 3);
    }
    o
}

/// Adds what the coefficients stand for to a block of 4 × 4.
#[inline(always)]
fn add(px: &mut [u8], stride: usize, c: &[i32; 16]) {
    if *c == [0; 16] {
        return;
    }
    // Only damage gets past 32 bits.
    let wide = |v: i32| (v.wrapping_mul(20091) >> 16) + v;
    let half = |v: i32| v.wrapping_mul(35468) >> 16;
    let turn = |a: i32, b: i32, c: i32, d: i32| {
        let (s, t, u, v) = (a + c, a - c, half(b) - wide(d), wide(b) + half(d));
        [s + v, t + u, t - u, s - v]
    };
    let mut t = [0; 16];
    for i in 0..4 {
        let v = turn(c[i], c[4 + i], c[8 + i], c[12 + i]);
        (0..4).for_each(|k| t[k * 4 + i] = v[k]);
    }
    for (row, t) in px.chunks_mut(stride).zip(t.as_chunks::<4>().0) {
        let v = turn(t[0] + 4, t[1], t[2], t[3]);
        row[..4].iter_mut().zip(v).for_each(|(p, v)| *p = (i32::from(*p) + (v >> 3)).clamp(0, 255) as u8);
    }
}

// ---------------------------------------------------------------- guesses

/// Guesses a whole block of `N` × `N` from what lies above and to the left.
#[inline(always)]
fn block<const N: usize>(p: &mut Plane, mx: usize, my: usize, mode: u8) {
    let (at, stride) = (p.at(mx * N, my * N), p.stride);
    let above: [u8; N] = *p.px[at - stride..].first_chunk().expect("a row above");
    let left: [u8; N] = std::array::from_fn(|y| p.px[at + y * stride - 1]);
    let corner = i32::from(p.px[at - stride - 1]);
    let rows = p.px[at..].chunks_mut(stride).take(N).zip(left);
    match mode {
        DC_MODE => {
            let sum = |b: &[u8; N]| b.iter().map(|v| u32::from(*v)).sum::<u32>();
            let (n, bits) = (N as u32, N.trailing_zeros());
            let v = match (my > 0, mx > 0) {
                (true, true) => (sum(&above) + sum(&left) + n) >> (bits + 1),
                (true, false) => (sum(&above) + n / 2) >> bits,
                (false, true) => (sum(&left) + n / 2) >> bits,
                _ => 128,
            };
            rows.for_each(|(r, _)| r[..N].fill(v as u8));
        }
        VE => rows.for_each(|(r, _)| r[..N].copy_from_slice(&above)),
        HE => rows.for_each(|(r, l)| r[..N].fill(l)),
        _ => rows.for_each(|(r, l)| {
            let by = i32::from(l) - corner;
            r[..N].iter_mut().zip(above).for_each(|(p, a)| *p = (i32::from(a) + by).clamp(0, 255) as u8);
        }),
    }
}

/// Guesses a block of 4 × 4. `e` runs from the bottom of the left side up to the corner (4)
/// and on to the right, four pixels past the block.
#[inline(always)]
fn small_block(px: &mut [u8], stride: usize, mode: u8, e: &[u8; 13]) {
    let of = |i: usize| u32::from(e[i]);
    let two = |i: usize| ((of(i) + of(i + 1) + 1) >> 1) as u8;
    // Around a place, the middle counting twice.
    let three = |i: usize| ((of(i - 1) + 2 * of(i) + of(i + 1) + 2) >> 2) as u8;
    let mut put = |f: &dyn Fn(usize, usize) -> u8| {
        for (y, row) in px.chunks_mut(stride).take(4).enumerate() {
            row[..4].iter_mut().enumerate().for_each(|(x, p)| *p = f(x, y));
        }
    };
    match mode {
        DC_MODE => {
            let v = ((0..4).chain(5..9).map(of).sum::<u32>() + 4) >> 3;
            put(&|_, _| v as u8);
        }
        TM => put(&|x, y| (of(5 + x) as i32 + of(3 - y) as i32 - of(4) as i32).clamp(0, 255) as u8),
        VE => put(&|x, _| three(5 + x)),
        // The last one has nothing below.
        HE => put(&|_, y| if y == 3 { ((of(1) + 3 * of(0) + 2) >> 2) as u8 } else { three(3 - y) }),
        4 => put(&|x, y| if x + y == 6 { ((of(11) + 3 * of(12) + 2) >> 2) as u8 } else { three(6 + x + y) }),
        5 => put(&|x, y| three(4 + x - y)),
        6 => put(&|x, y| match (2 * x + 7 - y).checked_sub(7) {
            Some(z) if z % 2 == 0 => two(4 + x - y / 2),
            Some(_) => three(4 + x - y / 2),
            None => three(5 - (y - 2 * x)),
        }),
        7 => put(&|x, y| match (x, y) {
            (3, 2) => three(10),
            (3, 3) => three(11),
            _ if y % 2 == 0 => two(5 + x + y / 2),
            _ => three(6 + x + y / 2),
        }),
        8 => put(&|x, y| match (2 * y + 7 - x).checked_sub(7) {
            Some(z) if z % 2 == 0 => two(3 - y + x / 2),
            Some(_) => three(4 - y + x / 2),
            None => three(3 + x - 2 * y),
        }),
        _ => put(&|x, y| match x + 2 * y {
            z @ (0 | 2 | 4) => two(2 - z / 2),
            z @ (1 | 3) => three(2 - z / 2),
            5 => ((of(1) + 3 * of(0) + 2) >> 2) as u8,
            _ => e[0],
        }),
    }
}

// ---------------------------------------------------------------- the filter

/// Smooths the edges of a macroblock.
#[inline(always)]
fn soften(planes: &mut [Plane; 3], mx: usize, my: usize, s: Smooth, simple: bool, sharp: u8) {
    let level = i32::from(s.level);
    let mut inside = level;
    if sharp > 0 {
        inside = (inside >> if sharp > 4 { 2 } else { 1 }).min(9 - i32::from(sharp));
    }
    let inside = inside.max(1);
    let rough = (level >= 15) as i32 + (level >= 40) as i32;
    let (outer, inner) = (2 * (level + 2) + inside, 2 * level + inside);
    let n = if simple { 1 } else { 3 };
    // Upright edges first, then level ones.
    for upright in [true, false] {
        for (i, p) in planes.iter_mut().take(n).enumerate() {
            let size = if i == 0 { 16 } else { 8 };
            let (at, stride) = (p.at(mx * size, my * size), p.stride);
            let (across, along) = if upright { (1, stride) } else { (stride, 1) };
            if if upright { mx > 0 } else { my > 0 } {
                (0..size).for_each(|k| edge(&mut p.px, at + k * along, across, outer, inside, rough, simple, true));
            }
            if s.inner {
                for e in (4..size).step_by(4) {
                    (0..size).for_each(|k| edge(&mut p.px, at + e * across + k * along, across, inner, inside, rough, simple, false));
                }
            }
        }
    }
}

/// Smooths across an edge at one place; `at` is the first pixel behind it.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn edge(px: &mut [u8], at: usize, step: usize, limit: i32, inside: i32, rough: i32, simple: bool, whole: bool) {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = std::array::from_fn(|i| i32::from(px[at + i * step - 4 * step]));
    if (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 > limit {
        return;
    }
    let small = |v: i32| v.clamp(-128, 127);
    let mut turn = |i: isize, v: i32, by: i32| px[at.wrapping_add_signed(i * step as isize)] = (small(v - 128 + by) + 128) as u8;
    let strong = small(small(p1 - q1) + 3 * (q0 - p0));
    let halves = |a: i32| (small(a + 4) >> 3, small(a + 3) >> 3);
    if simple {
        let (a, b) = halves(strong);
        turn(0, q0, -a);
        turn(-1, p0, b);
        return;
    }
    if [p3 - p2, p2 - p1, p1 - p0, q1 - q0, q2 - q1, q3 - q2].iter().any(|v| v.abs() > inside) {
        return;
    }
    if (p1 - p0).abs() > rough || (q1 - q0).abs() > rough {
        let (a, b) = halves(strong);
        turn(0, q0, -a);
        turn(-1, p0, b);
    } else if whole {
        for (k, p, q, i) in [(27, p0, q0, 0), (18, p1, q1, 1), (9, p2, q2, 2)] {
            let a = small((k * strong + 63) >> 7);
            turn(i, q, -a);
            turn(-1 - i, p, a);
        }
    } else {
        let (a, b) = halves(small(3 * (q0 - p0)));
        turn(0, q0, -a);
        turn(-1, p0, b);
        let a = (a + 1) >> 1;
        turn(1, q1, -a);
        turn(-2, p1, a);
    }
}
