//! JPEG (ITU-T T.81): sequential and progressive with Huffman codes, 8 bits a sample; grey,
//! YCbCr, RGB, CMYK and YCCK. A file that ends too early gives what there is.

use super::{damaged, doubled, unsupported, Bytes, Error, Limits, Picture, Res, CUT};

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45,
    38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// The place in the block of a coefficient; those past the end fall on the last one.
const PLACE: [u8; 80] = {
    let mut p = [63; 80];
    let mut i = 0;
    while i < 64 {
        p[i] = ZIGZAG[i];
        i += 1;
    }
    p
};

// ---------------------------------------------------------------- segments

/// The next marker and what belongs to it; the data of scans is stepped over.
fn segment<'a>(b: &mut Bytes<'a>) -> Res<(u8, &'a [u8])> {
    loop {
        let at = b.0.windows(2).position(|w| w[0] == 0xff && !matches!(w[1], 0 | 0xff)).ok_or(CUT)?;
        b.take(at + 1)?;
        let kind = b.u8()?;
        if matches!(kind, 1 | 0xd0..=0xd8) {
            continue;
        }
        if kind == 0xd9 {
            return Ok((kind, &[]));
        }
        let n = (b.be16()? as usize).checked_sub(2).ok_or(Error::Damaged("bad segment"))?;
        return Ok((kind, b.take(n)?));
    }
}

pub fn exif(d: &[u8]) -> Option<&[u8]> {
    let mut b = Bytes(d);
    loop {
        match segment(&mut b).ok()? {
            (0xe1, s) if s.starts_with(b"Exif\0\0") => return Some(s),
            (0xda | 0xd9, _) => return None,
            _ => {}
        }
    }
}

fn is_frame(kind: u8) -> bool {
    matches!(kind, 0xc0..=0xcf) && !matches!(kind, 0xc4 | 0xc8 | 0xcc)
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    let mut b = Bytes(d);
    loop {
        match segment(&mut b)? {
            (k, s) if is_frame(k) => {
                let mut s = Bytes(s);
                s.u8()?;
                let (h, w) = (s.be16()?.into(), s.be16()?.into());
                return if w == 0 || h == 0 { damaged("no size") } else { Ok((w, h)) };
            }
            (0xda | 0xd9, _) => return damaged("no frame"),
            _ => {}
        }
    }
}

/// One of the colours.
struct Part {
    id: u8,
    /// Sampling, across and down.
    h: usize,
    v: usize,
    quant: usize,
    /// Samples that count.
    w: usize,
    rows: usize,
    /// Blocks in memory, whole units.
    across: usize,
    down: usize,
    /// Samples, `across * 8` in a row.
    plane: Vec<u8>,
    /// Of progressive ones.
    coefs: Vec<[i16; 64]>,
    table: Option<[u16; 64]>,
}

struct Frame {
    w: usize,
    h: usize,
    progressive: bool,
    parts: Vec<Part>,
    /// Units (MCUs) across and down.
    across: usize,
    down: usize,
}

fn frame(kind: u8, s: &[u8], limits: &Limits) -> Res<Frame> {
    if !matches!(kind, 0xc0..=0xc2) {
        return unsupported("this kind of JPEG");
    }
    let mut b = Bytes(s);
    let depth = b.u8()?;
    let (h, w, n) = (b.be16()? as usize, b.be16()? as usize, b.u8()?);
    if depth != 8 {
        return unsupported("more than 8 bits a sample");
    }
    if !matches!(n, 1 | 3 | 4) {
        return unsupported("this number of colours");
    }
    limits.bytes(w as u32, h as u32, if n == 1 { 1 } else { 3 })?;
    let mut parts = Vec::new();
    for _ in 0..n {
        let [id, hv, quant] = b.array()?;
        let (h, v) = ((hv >> 4) as usize, (hv & 15) as usize);
        if !(1..=4).contains(&h) || !(1..=4).contains(&v) || quant > 3 {
            return damaged("bad frame");
        }
        parts.push(Part { id, h, v, quant: quant.into(), w: 0, rows: 0, across: 0, down: 0, plane: Vec::new(), coefs: Vec::new(), table: None });
    }
    // A single one has no units.
    if let [p] = &mut parts[..] {
        (p.h, p.v) = (1, 1);
    }
    let most = |f: fn(&Part) -> usize| parts.iter().map(f).max().unwrap_or(1);
    let (hm, vm) = (most(|p| p.h), most(|p| p.v));
    let (across, down) = (w.div_ceil(8 * hm), h.div_ceil(8 * vm));
    let progressive = kind == 0xc2;
    for p in &mut parts {
        (p.w, p.rows) = ((w * p.h).div_ceil(hm), (h * p.v).div_ceil(vm));
        (p.across, p.down) = (across * p.h, down * p.v);
        // Where nothing comes, grey.
        p.plane = vec![128; p.across * p.down * 64];
        if progressive {
            p.coefs = vec![[0; 64]; p.across * p.down];
        }
    }
    Ok(Frame { w, h, progressive, parts, across, down })
}

// ---------------------------------------------------------------- Huffman codes

const FAST: u32 = 10;

struct Codes {
    /// By the next `FAST` bits: length and symbol of a short code, 0 for a longer one.
    short: [u16; 1 << FAST],
    /// By the same: value, run and all bits taken, where the coefficient fits in as well.
    whole: [i32; 1 << FAST],
    /// By length: the end of its codes, shifted up to 16 bits, and what to add for the index.
    end: [u32; 17],
    shift: [i32; 17],
    symbols: [u8; 256],
}

impl Codes {
    fn read(b: &mut Bytes) -> Res<Box<Codes>> {
        let counts: [u8; 16] = b.array()?;
        let n: usize = counts.iter().map(|c| *c as usize).sum();
        let mut c = Box::new(Codes { short: [0; 1 << FAST], whole: [0; 1 << FAST], end: [0; 17], shift: [0; 17], symbols: [0; 256] });
        c.symbols.get_mut(..n).ok_or(Error::Damaged("bad Huffman table"))?.copy_from_slice(b.take(n)?);
        let (mut code, mut k) = (0u32, 0usize);
        for (len, count) in (1u32..).zip(counts) {
            c.shift[len as usize] = k as i32 - code as i32;
            for _ in 0..count {
                if code >> len != 0 {
                    return damaged("bad Huffman table");
                }
                if len <= FAST {
                    let at = (code << (FAST - len)) as usize;
                    c.short[at..at + (1 << (FAST - len))].fill((len as u16) << 8 | u16::from(c.symbols[k]));
                }
                code += 1;
                k += 1;
            }
            c.end[len as usize] = code << (16 - len);
            code <<= 1;
        }
        for i in 0..1usize << FAST {
            let (len, symbol) = (u32::from(c.short[i] >> 8), u32::from(c.short[i] & 255));
            let (run, size) = (symbol >> 4, symbol & 15);
            if len > 0 && size > 0 && len + size <= FAST {
                let v = (i as u32 >> (FAST - len - size)) & ((1 << size) - 1);
                c.whole[i] = extend(v, size) << 16 | (run << 8 | (len + size)) as i32;
            }
        }
        Ok(c)
    }
}

/// The value of `size` bits, whose lower half stands for negative numbers.
#[inline(always)]
fn extend(v: u32, size: u32) -> i32 {
    let v = v as i32;
    if v < 1 << (size - 1) { v - (1 << size) + 1 } else { v }
}

/// The bits of a scan, up to the next marker; behind that zeros.
struct Bits<'a> {
    d: &'a [u8],
    at: usize,
    /// From the top.
    held: u64,
    n: u32,
    /// Zeros put in.
    made: u32,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits { d, at: 0, held: 0, n: 0, made: 0 }
    }

    /// At least 32 bits, enough for a code and its value.
    #[inline(always)]
    fn fill(&mut self) {
        if self.n < 32 {
            match self.d.get(self.at..).and_then(|d| d.first_chunk()) {
                Some(b) if !b.contains(&0xff) => {
                    let v = u32::from_be_bytes(*b);
                    self.held |= u64::from(v) << (32 - self.n);
                    self.at += 4;
                    self.n += 32;
                }
                _ => self.fill_slowly(),
            }
        }
    }

    #[cold]
    fn fill_slowly(&mut self) {
        while self.n <= 56 {
            let b = match self.d.get(self.at) {
                Some(0xff) if self.d.get(self.at + 1) == Some(&0) => {
                    self.at += 2;
                    0xff
                }
                None | Some(0xff) => {
                    self.made += 8;
                    0
                }
                Some(b) => {
                    self.at += 1;
                    *b
                }
            };
            self.held |= u64::from(b) << (56 - self.n);
            self.n += 8;
        }
    }

    #[inline(always)]
    fn peek(&self, n: u32) -> u32 {
        (self.held >> (64 - n)) as u32
    }

    #[inline(always)]
    fn skip(&mut self, n: u32) {
        self.held <<= n;
        self.n -= n;
    }

    /// Up to 16, after `fill`; not 0.
    #[inline(always)]
    fn take(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.skip(n);
        v
    }

    fn bit(&mut self) -> bool {
        self.fill();
        self.take(1) != 0
    }

    /// All that was there is used up.
    fn spent(&self) -> bool {
        self.made > self.n
    }

    #[inline(always)]
    fn symbol(&mut self, c: &Codes) -> Res<u8> {
        let s = c.short[self.peek(FAST) as usize];
        if s != 0 {
            self.skip(u32::from(s >> 8));
            return Ok(s as u8);
        }
        self.long_symbol(c)
    }

    fn long_symbol(&mut self, c: &Codes) -> Res<u8> {
        let v = self.peek(16);
        let Some(len) = (1..=16).find(|l| v < c.end[*l]) else {
            // Zeros put in are no damage.
            return if self.spent() { Ok(0) } else { damaged("bad code") };
        };
        self.skip(len as u32);
        let i = (v >> (16 - len)) as i32 + c.shift[len];
        Ok(c.symbols[i as usize & 255])
    }

    /// To behind the next restart marker; false when another one or the end is next.
    fn restart(&mut self) -> bool {
        (self.held, self.n, self.made) = (0, 0, 0);
        let rest = self.d.get(self.at..).unwrap_or(&[]);
        match rest.windows(2).position(|w| w[0] == 0xff && !matches!(w[1], 0 | 0xff)) {
            Some(i) if matches!(rest[i + 1], 0xd0..=0xd7) => {
                self.at += i + 2;
                true
            }
            _ => false,
        }
    }
}

// ---------------------------------------------------------------- scans

struct Scan {
    /// Part, table of its first coefficient, table of the others.
    parts: Vec<(usize, usize, usize)>,
    from: usize,
    to: usize,
    /// Bit that was sent before (0: this is the first time), and the one sent now.
    high: u32,
    low: u32,
}

#[derive(Default)]
struct Tables {
    quant: [Option<[u16; 64]>; 4],
    first: [Option<Box<Codes>>; 4],
    others: [Option<Box<Codes>>; 4],
    restart: usize,
}

impl Tables {
    fn read(&mut self, kind: u8, s: &[u8]) -> Res<()> {
        let mut b = Bytes(s);
        match kind {
            0xdb => {
                while !b.0.is_empty() {
                    let v = b.u8()?;
                    let mut t = [0; 64];
                    for z in ZIGZAG {
                        t[z as usize] = if v >> 4 == 0 { b.u8()?.into() } else { b.be16()? };
                    }
                    *self.quant.get_mut(v as usize & 15).ok_or(Error::Damaged("bad table"))? = Some(t);
                }
            }
            0xc4 => {
                while !b.0.is_empty() {
                    let v = b.u8()?;
                    let to = if v >> 4 == 0 { &mut self.first } else { &mut self.others };
                    *to.get_mut(v as usize & 15).ok_or(Error::Damaged("bad table"))? = Some(Codes::read(&mut b)?);
                }
            }
            0xdd => self.restart = b.be16()?.into(),
            _ => {}
        }
        Ok(())
    }
}

fn scan_head(s: &[u8], f: &Frame) -> Res<Scan> {
    let mut b = Bytes(s);
    let mut parts = Vec::new();
    for _ in 0..b.u8()? {
        let [id, t] = b.array()?;
        let i = f.parts.iter().position(|p| p.id == id).filter(|i| parts.iter().all(|p: &(usize, usize, usize)| p.0 != *i));
        let (Some(i), dc @ 0..4, ac @ 0..4) = (i, (t >> 4) as usize, (t & 15) as usize) else { return damaged("bad scan") };
        parts.push((i, dc, ac));
    }
    let [from, to, bits] = b.array()?;
    let mut s = Scan { parts, from: from.into(), to: to.into(), high: (bits >> 4).into(), low: (bits & 15).into() };
    if !f.progressive {
        (s.from, s.to, s.high, s.low) = (0, 63, 0, 0);
    }
    if s.parts.is_empty() || s.from > s.to || s.to > 63 || s.low > 13 || s.from == 0 && s.to > 0 && f.progressive || s.from > 0 && s.parts.len() > 1 {
        return damaged("bad scan");
    }
    Ok(s)
}

/// Reads a scan from what follows its header.
fn scan(d: &[u8], f: &mut Frame, s: &Scan, t: &Tables) -> Res<()> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("bmi2") {
        #[target_feature(enable = "avx2,bmi2")]
        fn fast(d: &[u8], f: &mut Frame, s: &Scan, t: &Tables) -> Res<()> {
            scan_with::<true>(d, f, s, t)
        }
        // SAFETY: the processor has both.
        return unsafe { fast(d, f, s, t) };
    }
    scan_with::<false>(d, f, s, t)
}

#[inline(always)]
fn scan_with<const AVX2: bool>(d: &[u8], f: &mut Frame, s: &Scan, t: &Tables) -> Res<()> {
    let mut bits = Bits::new(d);
    let need = Error::Damaged("a table is missing");
    let mut tables = Vec::new();
    for (i, dc, ac) in &s.parts {
        let p = &mut f.parts[*i];
        if p.table.is_none() {
            p.table = t.quant[p.quant];
        }
        let (dc, ac) = (t.first[*dc].as_deref(), t.others[*ac].as_deref());
        let (dc_used, ac_used) = (s.from == 0 && s.high == 0, s.to > 0);
        if dc_used && dc.is_none() || ac_used && ac.is_none() || p.table.is_none() {
            return Err(need);
        }
        tables.push((*i, dc, ac));
    }
    // One alone goes block by block, without those only there to fill the units.
    let alone = s.parts.len() == 1;
    let (across, down) = if alone {
        let p = &f.parts[s.parts[0].0];
        (p.w.div_ceil(8), p.rows.div_ceil(8))
    } else {
        (f.across, f.down)
    };
    let mut before = [0i32; 4];
    let mut run = 0u32;
    let mut left = t.restart;
    for y in 0..down {
        for x in 0..across {
            if t.restart > 0 {
                if left == 0 {
                    if !bits.restart() {
                        return Ok(());
                    }
                    (before, run, left) = ([0; 4], 0, t.restart);
                }
                left -= 1;
            }
            for (k, (i, dc, ac)) in tables.iter().enumerate() {
                let p = &mut f.parts[*i];
                let (h, v) = if alone { (1, 1) } else { (p.h, p.v) };
                for by in 0..v {
                    for bx in 0..h {
                        let (cx, cy) = (x * h + bx, y * v + by);
                        if f.progressive {
                            let c = &mut p.coefs[cy * p.across + cx];
                            match (s.from, s.high) {
                                (0, 0) => {
                                    before[k] = before[k].wrapping_add(first(&mut bits, dc.ok_or(need)?)?);
                                    c[0] = (before[k] << s.low) as i16;
                                }
                                (0, _) => c[0] |= i16::from(bits.bit()) << s.low,
                                (_, 0) => ac_first(&mut bits, ac.ok_or(need)?, c, s, &mut run)?,
                                _ => ac_more(&mut bits, ac.ok_or(need)?, c, s, &mut run)?,
                            }
                        } else {
                            let mut c = [0i16; 64];
                            before[k] = before[k].wrapping_add(first(&mut bits, dc.ok_or(need)?)?);
                            c[0] = before[k] as i16;
                            let last = others(&mut bits, ac.ok_or(need)?, &mut c)?;
                            let stride = p.across * 8;
                            if let Some(q) = &p.table {
                                samples::<AVX2>(&c, q, last, &mut p.plane[cy * 8 * stride + cx * 8..], stride);
                            }
                        }
                    }
                }
            }
            if bits.spent() {
                if t.restart == 0 {
                    return Ok(());
                }
                // Damage or loss up to the next restart.
                run = 0;
            }
        }
    }
    Ok(())
}

/// The difference of the first coefficient to the one before.
#[inline(always)]
fn first(b: &mut Bits, c: &Codes) -> Res<i32> {
    b.fill();
    match u32::from(b.symbol(c)?) {
        0 => Ok(0),
        n @ 1..=15 => Ok(extend(b.take(n), n)),
        _ => damaged("bad code"),
    }
}

/// All coefficients behind the first; returns the place of the last one.
#[inline(always)]
fn others(b: &mut Bits, codes: &Codes, c: &mut [i16; 64]) -> Res<usize> {
    let (mut k, mut last) = (1, 0);
    while k < 64 {
        b.fill();
        let e = codes.whole[b.peek(FAST) as usize];
        if e != 0 {
            b.skip(e as u32 & 255);
            k += (e >> 8 & 15) as usize;
            c[PLACE[k] as usize] = (e >> 16) as i16;
        } else {
            let s = b.symbol(codes)?;
            let (run, size) = ((s >> 4) as usize, u32::from(s & 15));
            if size == 0 {
                if run < 15 {
                    break;
                }
                k += 16;
                continue;
            }
            k += run;
            c[PLACE[k] as usize] = extend(b.take(size), size) as i16;
        }
        last = k;
        k += 1;
    }
    Ok(last)
}

fn ac_first(b: &mut Bits, codes: &Codes, c: &mut [i16; 64], s: &Scan, run: &mut u32) -> Res<()> {
    if *run > 0 {
        *run -= 1;
        return Ok(());
    }
    let mut k = s.from;
    while k <= s.to {
        b.fill();
        let v = b.symbol(codes)?;
        let (r, size) = (u32::from(v >> 4), u32::from(v & 15));
        if size == 0 {
            if r < 15 {
                // This block and that many more have nothing left.
                *run = (1 << r) - 1;
                if r > 0 {
                    *run += b.take(r);
                }
                break;
            }
            k += 16;
            continue;
        }
        k += r as usize;
        c[PLACE[k] as usize] = (extend(b.take(size), size) << s.low) as i16;
        k += 1;
    }
    Ok(())
}

/// One more bit of each coefficient.
fn ac_more(b: &mut Bits, codes: &Codes, c: &mut [i16; 64], s: &Scan, run: &mut u32) -> Res<()> {
    let bit = 1i16 << s.low;
    let more = |b: &mut Bits, v: &mut i16| {
        if b.bit() && *v & bit == 0 {
            *v = v.wrapping_add(if *v > 0 { bit } else { -bit });
        }
    };
    let mut k = s.from;
    if *run == 0 {
        while k <= s.to {
            b.fill();
            let v = b.symbol(codes)?;
            let (mut r, size) = (u32::from(v >> 4), v & 15);
            let mut new = 0;
            if size == 0 {
                if r < 15 {
                    *run = 1 << r;
                    if r > 0 {
                        *run += b.take(r);
                    }
                    break;
                }
            } else {
                new = if b.bit() { bit } else { -bit };
            }
            // Past as many zeros; those that are not get their bit on the way.
            while k <= s.to {
                let v = &mut c[ZIGZAG[k] as usize];
                k += 1;
                if *v != 0 {
                    more(b, v);
                } else if r == 0 {
                    *v = new;
                    break;
                } else {
                    r -= 1;
                }
            }
        }
    }
    if *run > 0 {
        for z in ZIGZAG.iter().take(s.to + 1).skip(k) {
            let v = &mut c[*z as usize];
            if *v != 0 {
                more(b, v);
            }
        }
        *run -= 1;
    }
    Ok(())
}

// ---------------------------------------------------------------- samples

type Rows = [[i16; 8]; 8];

fn swapped(r: Rows) -> Rows {
    std::array::from_fn(|y| r.map(|r| r[y]))
}

fn narrow(v: i32) -> i16 {
    v.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

/// The inverse cosine transform down the columns, by Loeffler, Ligtenberg and Moschytz with
/// 13 bits behind the point, its factors put together; `SHIFT` of the result's bits are
/// rounded off.
fn transform<const SHIFT: u32>(r: Rows) -> Rows {
    let mut out = r;
    for x in 0..8 {
        let v = r.map(|r| i32::from(r[x]));
        let sum = |a: [i32; 4], k: [i32; 4]| (0..4).fold(0i32, |s, i| s.wrapping_add(a[i] * k[i]));
        let (even, odd) = ([v[0], v[4], v[2], v[6]], [v[1], v[3], v[5], v[7]]);
        let even = [[8192, 8192, 10703, 4433], [8192, -8192, 4433, -10704], [8192, -8192, -4433, 10704], [8192, 8192, -10703, -4433]].map(|k| sum(even, k).wrapping_add(1 << (SHIFT - 1)));
        let odd = [[11363, 9633, 6437, 2260], [9633, -2259, -11362, -6436], [6437, -11362, 2261, 9633], [2260, -6436, 9633, -11363]].map(|k| sum(odd, k));
        for i in 0..4 {
            out[i][x] = narrow(even[i].wrapping_add(odd[i]) >> SHIFT);
            out[7 - i][x] = narrow(even[i].wrapping_sub(odd[i]) >> SHIFT);
        }
    }
    out
}

pub(super) fn block(c: &[i16; 64], q: &[u16; 64]) -> [[u8; 8]; 8] {
    let r = std::array::from_fn(|y| std::array::from_fn(|x| c[y * 8 + x].wrapping_mul(q[y * 8 + x] as i16)));
    swapped(transform::<18>(swapped(transform::<11>(r)))).map(|r| r.map(|v| v.saturating_add(128).clamp(0, 255) as u8))
}

/// A block's samples. Behind `last`, in zigzag order, all coefficients are zero.
#[inline(always)]
fn samples<const AVX2: bool>(c: &[i16; 64], q: &[u16; 64], last: usize, out: &mut [u8], stride: usize) {
    let rows = if last == 0 {
        [[((i32::from(c[0].wrapping_mul(q[0] as i16)) + 4) >> 3).saturating_add(128).clamp(0, 255) as u8; 8]; 8]
    } else {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the caller asked the processor.
        if AVX2 { unsafe { super::avx2::block(c, q) } } else { block(c, q) }
        #[cfg(not(target_arch = "x86_64"))]
        block(c, q)
    };
    for (r, o) in rows.iter().zip(out.chunks_mut(stride)) {
        o[..8].copy_from_slice(r);
    }
}

// ---------------------------------------------------------------- colours

/// How the samples of the colours give the picture's.
#[derive(Clone, Copy, PartialEq)]
enum Colours {
    Grey,
    Rgb,
    YCbCr,
    Cmyk,
    Ycck,
    /// All of them as they are.
    Raw,
}

impl Colours {
    /// Of the picture, from this many in the file.
    fn channels(self, parts: usize) -> usize {
        match self {
            Colours::Grey => 1,
            Colours::Raw => parts,
            _ => 3,
        }
    }
}

/// A part's row widened to the picture's: two samples become three quarters the near one and
/// one quarter the far one; other steps repeat it.
fn widen(p: &Part, y: usize, hm: usize, vm: usize, out: &mut [u8]) {
    let stride = p.across * 8;
    let row = |y: usize| &p.plane[y * stride..][..p.w];
    let (sh, sv) = (hm / p.h, vm / p.v);
    let even = hm.is_multiple_of(p.h) && vm.is_multiple_of(p.v);
    if even && sv == 1 && sh == 1 {
        out.copy_from_slice(&row(y)[..out.len()]);
        return;
    }
    // As all do it, the narrowest are not smoothed.
    if !even || sh > 2 || sv > 2 || sh == 2 && p.w <= 2 {
        let row = row((y * p.v / vm).min(p.rows - 1));
        out.iter_mut().enumerate().for_each(|(x, o)| *o = row[(x * p.h / hm).min(p.w - 1)]);
        return;
    }
    let (near, far) = if sv == 1 {
        (y, y)
    } else {
        let near = y / 2;
        (near, if y.is_multiple_of(2) { near.saturating_sub(1) } else { (near + 1).min(p.rows - 1) })
    };
    if sh == 1 {
        let up = if y.is_multiple_of(2) { 1 } else { 2 };
        out.iter_mut().zip(row(near).iter().zip(row(far))).for_each(|(o, (a, b))| *o = ((i32::from(*a) * 3 + i32::from(*b) + up) >> 2) as u8);
        return;
    }
    // Where only one row counts, all is four times as much, and so is what is added.
    doubled(row(near), row(far), if sv == 1 { (4, 8) } else { (8, 7) }, out);
}

#[inline(always)]
pub(super) fn rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let (y, cb, cr) = (i32::from(y), i32::from(cb) - 128, i32::from(cr) - 128);
    [y + ((91881 * cr + 32768) >> 16), y + ((-22554 * cb - 46802 * cr + 32768) >> 16), y + ((116130 * cb + 32768) >> 16)].map(|v| v.clamp(0, 255) as u8)
}

fn rgb_row(y: &[u8], cb: &[u8], cr: &[u8], out: &mut [[u8; 3]]) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the processor has it.
    let done = if std::arch::is_x86_feature_detected!("avx2") { unsafe { super::avx2::rgb(y, cb, cr, out) } } else { 0 };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    for (o, ((y, cb), cr)) in out[done..].iter_mut().zip(y[done..].iter().zip(&cb[done..]).zip(&cr[done..])) {
        *o = rgb(*y, *cb, *cr);
    }
}

fn join(f: &Frame, colours: Colours, out: &mut [u8]) {
    let (hm, vm) = f.parts.iter().fold((1, 1), |m, p| (m.0.max(p.h), m.1.max(p.v)));
    let mut rows = vec![vec![0; f.w]; f.parts.len()];
    for (y, out) in out.chunks_exact_mut(f.w * colours.channels(f.parts.len())).enumerate() {
        for (p, row) in f.parts.iter().zip(&mut rows) {
            widen(p, y, hm, vm, row);
        }
        match (colours, &rows[..]) {
            (Colours::Rgb, [r, g, b, ..]) => out.as_chunks_mut().0.iter_mut().zip(r.iter().zip(g).zip(b)).for_each(|(o, ((r, g), b))| *o = [*r, *g, *b]),
            (Colours::YCbCr, [y, cb, cr, ..]) => rgb_row(y, cb, cr, out.as_chunks_mut().0),
            (Colours::Cmyk | Colours::Ycck, [a, b, c, k]) => {
                for (o, (((a, b), c), k)) in out.as_chunks_mut().0.iter_mut().zip(a.iter().zip(b).zip(c).zip(k)) {
                    let v = if colours == Colours::Ycck { rgb(*a, *b, *c) } else { [*a, *b, *c] };
                    // Inks are stored the other way round: 255 is none.
                    *o = v.map(|v| super::share(v, *k));
                }
            }
            (Colours::Raw, rows) => rows.iter().enumerate().for_each(|(i, r)| out.iter_mut().skip(i).step_by(rows.len()).zip(r).for_each(|(o, v)| *o = *v)),
            (_, rows) => out.copy_from_slice(&rows[0]),
        }
    }
}

pub fn decode(d: &[u8], limits: &Limits) -> Res<Picture> {
    read(d, limits, Tables::default(), None)
}

/// A piece of a TIFF file, with the tables that all pieces share. Its colours are made RGB when
/// they are YCbCr, and left alone otherwise.
pub(super) fn part(tables: &[u8], d: &[u8], ycbcr: bool, limits: &Limits) -> Res<Picture> {
    let mut t = Tables::default();
    let mut b = Bytes(tables);
    while let Ok((kind, s)) = segment(&mut b) {
        t.read(kind, s)?;
        if kind == 0xd9 {
            break;
        }
    }
    read(d, limits, t, Some(if ycbcr { Colours::YCbCr } else { Colours::Raw }))
}

fn read(d: &[u8], limits: &Limits, mut t: Tables, known: Option<Colours>) -> Res<Picture> {
    let mut b = Bytes(d);
    let mut f: Option<Frame> = None;
    let (mut jfif, mut adobe) = (false, None);
    let mut seen = false;
    loop {
        let (kind, s) = match segment(&mut b) {
            Ok(s) => s,
            Err(_) if seen => break,
            Err(e) => return Err(e),
        };
        match kind {
            0xd9 => break,
            0xe0 if s.starts_with(b"JFIF") => jfif = true,
            0xee if s.starts_with(b"Adobe") => adobe = s.get(11).copied(),
            0xda => {
                let f = f.as_mut().ok_or(Error::Damaged("no frame"))?;
                let head = scan_head(s, f)?;
                scan(b.0, f, &head, &t)?;
                seen = true;
            }
            k if is_frame(k) => {
                if f.is_some() {
                    return damaged("two frames");
                }
                f = Some(frame(k, s, limits)?);
            }
            k => t.read(k, s)?,
        }
    }
    let Some(mut f) = f.filter(|_| seen) else { return damaged("no picture") };
    if f.progressive {
        for p in &mut f.parts {
            // One that never came stays grey.
            let Some(q) = p.table else { continue };
            blocks(p, &q);
        }
    }
    let ids: Vec<u8> = f.parts.iter().map(|p| p.id).collect();
    let colours = match (f.parts.len(), adobe) {
        (_, _) if known.is_some_and(|k| k == Colours::Raw || f.parts.len() == 3) => known.unwrap_or(Colours::Raw),
        (1, _) => Colours::Grey,
        (4, Some(2)) => Colours::Ycck,
        (4, _) => Colours::Cmyk,
        (_, Some(0)) => Colours::Rgb,
        (_, None) if !jfif && ids == *b"RGB" => Colours::Rgb,
        _ => Colours::YCbCr,
    };
    let channels = colours.channels(f.parts.len());
    let mut data = vec![0; f.w * f.h * channels];
    join(&f, colours, &mut data);
    Ok(Picture { width: f.w as u32, height: f.h as u32, channels, data })
}

/// The samples of a progressive part.
fn blocks(p: &mut Part, q: &[u16; 64]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        #[target_feature(enable = "avx2")]
        fn fast(p: &mut Part, q: &[u16; 64]) {
            blocks_with::<true>(p, q)
        }
        // SAFETY: the processor has it.
        return unsafe { fast(p, q) };
    }
    blocks_with::<false>(p, q)
}

#[inline(always)]
fn blocks_with<const AVX2: bool>(p: &mut Part, q: &[u16; 64]) {
    let stride = p.across * 8;
    for (i, c) in p.coefs.iter().enumerate() {
        let last = c[1..].iter().any(|v| *v != 0) as usize;
        samples::<AVX2>(c, q, last, &mut p.plane[i / p.across * 8 * stride + i % p.across * 8..], stride);
    }
    p.coefs = Vec::new();
}

// ---------------------------------------------------------------- writing

/// Tables of the standard, for brightness and colour, in the order of rows.
const QUANT: [[u8; 64]; 2] = [
    [
        16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
        92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
    ],
    [
        17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    ],
];

/// How many codes of each length, and their symbols; for brightness, used for all.
const FIRST: ([u8; 16], [u8; 12]) = ([0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0], [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
const OTHERS: ([u8; 16], [u8; 162]) = (
    [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125],
    [
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
        0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
        0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
        0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
        0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
        0xf9, 0xfa,
    ],
);

/// Code and length by symbol.
fn codes(counts: &[u8; 16], symbols: &[u8]) -> [(u32, u32); 256] {
    let (mut out, mut code, mut left) = ([(0, 0); 256], 0, symbols.iter());
    for (len, n) in (1..).zip(counts) {
        for s in left.by_ref().take(*n as usize) {
            out[*s as usize] = (code, len);
            code += 1;
        }
        code <<= 1;
    }
    out
}

struct Out {
    to: Vec<u8>,
    held: u32,
    n: u32,
}

impl Out {
    fn put(&mut self, (v, len): (u32, u32)) {
        self.held = self.held << len | v;
        self.n += len;
        while self.n >= 8 {
            self.n -= 8;
            let b = (self.held >> self.n) as u8;
            self.to.push(b);
            if b == 0xff {
                self.to.push(0);
            }
        }
        self.held &= (1 << self.n) - 1;
    }

    /// A value behind the symbol that tells its size.
    fn value(&mut self, table: &[(u32, u32); 256], run: u32, v: i32) {
        let size = 32 - v.unsigned_abs().leading_zeros();
        self.put(table[(run << 4 | size) as usize]);
        if size > 0 {
            self.put(((if v < 0 { v - 1 } else { v }) as u32 & ((1 << size) - 1), size));
        }
    }
}

/// Sequential, all colours in full size. `quality` runs from 1 to 100; alpha is left out.
/// Panics when a side is longer than 65535.
pub fn encode(p: &Picture, quality: u8) -> Vec<u8> {
    let p = if matches!(p.channels, 2 | 4) { &if p.channels == 2 { p.to_grey() } else { p.to_rgb() } } else { p };
    assert!(p.width <= 0xffff && p.height <= 0xffff);
    let quality = u32::from(quality.clamp(1, 100));
    let scale = if quality < 50 { 5000 / quality } else { 200 - quality * 2 };
    let quant = QUANT.map(|t| t.map(|v| ((u32::from(v) * scale + 50) / 100).clamp(1, 255) as u8));
    let mut out = Out { to: vec![0xff, 0xd8], held: 0, n: 0 };
    let mut put = |kind: u8, s: &[u8]| {
        out.to.extend([0xff, kind]);
        out.to.extend((s.len() as u16 + 2).to_be_bytes());
        out.to.extend(s);
    };
    put(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0");
    for (i, t) in (0u8..).zip(&quant) {
        put(0xdb, &[&[i][..], &ZIGZAG.map(|z| t[z as usize])].concat());
    }
    let parts = 0..p.channels as u8;
    let [h, w] = [p.height, p.width].map(|v| (v as u16).to_be_bytes());
    let mut head = vec![8, h[0], h[1], w[0], w[1], p.channels as u8];
    parts.clone().for_each(|i| head.extend([i + 1, 0x11, i.min(1)]));
    put(0xc0, &head);
    put(0xc4, &[&[0][..], &FIRST.0, &FIRST.1].concat());
    put(0xc4, &[&[0x10][..], &OTHERS.0, &OTHERS.1].concat());
    let mut head = vec![p.channels as u8];
    parts.for_each(|i| head.extend([i + 1, 0]));
    head.extend([0, 63, 0]);
    put(0xda, &head);

    let (first, others) = (codes(&FIRST.0, &FIRST.1), codes(&OTHERS.0, &OTHERS.1));
    let wave: [[f32; 8]; 8] = std::array::from_fn(|k| {
        std::array::from_fn(|x| (std::f32::consts::PI * (2 * x + 1) as f32 * k as f32 / 16.0).cos() * if k == 0 { 0.125f32.sqrt() } else { 0.5 })
    });
    let mut before = [0; 3];
    for y in (0..p.height).step_by(8) {
        for x in (0..p.width).step_by(8) {
            let mut parts = [[[0f32; 8]; 8]; 3];
            for (dy, dx) in (0..8).flat_map(|y| (0..8).map(move |x| (y, x))) {
                let (sx, sy) = ((x + dx).min(p.width - 1), (y + dy).min(p.height - 1));
                let v = if p.channels == 1 {
                    [f32::from(p.get::<1>(sx, sy)[0]) - 128.0, 0.0, 0.0]
                } else {
                    let [r, g, b] = p.get::<3>(sx, sy).map(f32::from);
                    [0.299 * r + 0.587 * g + 0.114 * b - 128.0, -0.168_736 * r - 0.331_264 * g + 0.5 * b, 0.5 * r - 0.418_688 * g - 0.081_312 * b]
                };
                parts.iter_mut().zip(v).for_each(|(p, v)| p[dy as usize][dx as usize] = v);
            }
            for (i, part) in parts.iter().enumerate().take(p.channels) {
                let rows = part.map(|r| wave.map(|w| r.iter().zip(w).map(|(a, b)| a * b).sum::<f32>()));
                let c = ZIGZAG.map(|z| {
                    let (k, x) = (z as usize / 8, z as usize % 8);
                    let v: f32 = (0..8).map(|y| rows[y][x] * wave[k][y]).sum();
                    (v / f32::from(quant[i.min(1)][z as usize])).round() as i32
                });
                out.value(&first, 0, c[0] - before[i]);
                before[i] = c[0];
                let mut run = 0;
                let last = c.iter().rposition(|v| *v != 0).unwrap_or(0);
                for v in c.get(1..=last).unwrap_or(&[]) {
                    if *v == 0 {
                        run += 1;
                        continue;
                    }
                    while run > 15 {
                        out.put(others[0xf0]);
                        run -= 16;
                    }
                    out.value(&others, run, v.clamp(&-1023, &1023).to_owned());
                    run = 0;
                }
                if last < 63 {
                    out.put(others[0]);
                }
            }
        }
    }
    // The last byte is filled with ones.
    if out.n > 0 {
        out.put((0xff >> out.n, 8 - out.n));
    }
    out.to.extend([0xff, 0xd9]);
    out.to
}
