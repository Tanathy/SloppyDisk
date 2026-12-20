//! Zstandard decompression (RFC 8878), as Btrfs writes it: frames of raw, RLE
//! and compressed blocks; literals raw, RLE or Huffman-coded (one or four
//! streams, the table read or kept from the previous block); sequences with
//! predefined, RLE, FSE-described or kept tables and the three repeat offsets.
//! No dictionaries. Every read is bounds-checked: a broken frame gives None.

/// Forward bit reader (FSE table descriptions): least significant bit first.
struct Fwd<'a> {
    d: &'a [u8],
    bit: usize,
}

impl Fwd<'_> {
    fn peek(&self, n: u32) -> u32 {
        let mut v = 0u64;
        for k in 0..8 {
            v |= (*self.d.get(self.bit / 8 + k).unwrap_or(&0) as u64) << (8 * k);
        }
        ((v >> (self.bit % 8)) & ((1u64 << n) - 1)) as u32
    }
}

/// Backward bit reader (Huffman and FSE streams): from the last byte's
/// marker bit down; past the start it reads zeros and says so.
struct Back<'a> {
    d: &'a [u8],
    pos: i64,
}

impl<'a> Back<'a> {
    fn new(d: &'a [u8]) -> Option<Self> {
        let last = *d.last()?;
        if last == 0 {
            return None;
        }
        Some(Back { d, pos: d.len() as i64 * 8 - 1 - last.leading_zeros() as i64 })
    }

    fn bit(&self, i: i64) -> u64 {
        if i < 0 {
            return 0;
        }
        ((self.d[(i / 8) as usize] >> (i % 8)) & 1) as u64
    }

    fn peek(&self, n: u32) -> u64 {
        (1..=n as i64).fold(0, |v, k| v << 1 | self.bit(self.pos - k))
    }

    fn read(&mut self, n: u32) -> u64 {
        let v = self.peek(n);
        self.pos -= n as i64;
        v
    }

    fn over(&self) -> bool {
        self.pos < 0
    }
}

/// An FSE decoding table: (symbol, bits to read, base of the next state).
#[derive(Clone, Default)]
struct Fse {
    log: u32,
    t: Vec<(u8, u32, u32)>,
}

impl Fse {
    fn build(norm: &[i32], log: u32) -> Option<Fse> {
        let size = 1usize << log;
        let mut t = vec![(0u8, 0u32, 0u32); size];
        let mut high = size - 1;
        let mut next = vec![0u32; norm.len()];
        for (s, &c) in norm.iter().enumerate() {
            if c == -1 {
                t[high].0 = s as u8;
                high = high.checked_sub(1)?;
                next[s] = 1;
            } else {
                next[s] = c.max(0) as u32;
            }
        }
        let step = (size >> 1) + (size >> 3) + 3;
        let mut pos = 0;
        for (s, &c) in norm.iter().enumerate() {
            for _ in 0..c.max(0) {
                t[pos].0 = s as u8;
                pos = (pos + step) & (size - 1);
                while pos > high {
                    pos = (pos + step) & (size - 1);
                }
            }
        }
        if pos != 0 {
            return None;
        }
        for e in &mut t {
            let n = next.get_mut(e.0 as usize)?;
            let x = *n;
            *n += 1;
            let bits = log - (31 - x.leading_zeros());
            *e = (e.0, bits, (x << bits).wrapping_sub(size as u32));
        }
        Some(Fse { log, t })
    }

    /// A table description: the table and the bytes it took.
    fn read(d: &[u8], max_sym: usize, max_log: u32) -> Option<(Fse, usize)> {
        let mut r = Fwd { d, bit: 0 };
        let log = r.peek(4) + 5;
        r.bit += 4;
        if log > max_log {
            return None;
        }
        let mut remaining = (1i32 << log) + 1;
        let mut threshold = 1i32 << log;
        let mut bits = log + 1;
        let mut norm = Vec::new();
        while remaining > 1 && norm.len() <= max_sym {
            let max = 2 * threshold - 1 - remaining;
            let v = r.peek(bits) as i32;
            let mut count;
            if (v & (threshold - 1)) < max {
                count = v & (threshold - 1);
                r.bit += bits as usize - 1;
            } else {
                count = v & (2 * threshold - 1);
                if count >= threshold {
                    count -= max;
                }
                r.bit += bits as usize;
            }
            count -= 1;
            remaining -= count.abs();
            norm.push(count);
            if count == 0 {
                loop {
                    let rep = r.peek(2);
                    r.bit += 2;
                    norm.extend(std::iter::repeat_n(0, rep as usize));
                    if rep != 3 {
                        break;
                    }
                }
            }
            while remaining < threshold && bits > 1 {
                bits -= 1;
                threshold >>= 1;
            }
            if r.bit > d.len() * 8 {
                return None;
            }
        }
        if remaining != 1 || norm.len() > max_sym + 1 {
            return None;
        }
        Some((Fse::build(&norm, log)?, r.bit.div_ceil(8)))
    }

    fn rle(sym: u8) -> Fse {
        Fse { log: 0, t: vec![(sym, 0, 0)] }
    }

    fn sym(&self, state: usize) -> u8 {
        self.t[state].0
    }

    fn next(&self, state: &mut usize, r: &mut Back) {
        let (_, bits, base) = self.t[*state];
        *state = (base as u64 + r.read(bits)) as usize;
    }
}

/// A Huffman decoding table: max code length, and (symbol, length) per peek.
#[derive(Clone, Default)]
struct Huf {
    bits: u32,
    t: Vec<(u8, u32)>,
}

impl Huf {
    /// The tree description: the table and the bytes it took.
    fn read(d: &[u8]) -> Option<(Huf, usize)> {
        let h = *d.first()? as usize;
        let (mut w, used) = if h < 128 {
            let body = d.get(1..1 + h)?;
            let (f, n) = Fse::read(body, 255, 6)?;
            let mut r = Back::new(body.get(n..)?)?;
            let (mut s1, mut s2) = (r.read(f.log) as usize, r.read(f.log) as usize);
            let mut w = Vec::new();
            loop {
                w.push(f.sym(s1));
                f.next(&mut s1, &mut r);
                if r.over() {
                    w.push(f.sym(s2));
                    break;
                }
                w.push(f.sym(s2));
                f.next(&mut s2, &mut r);
                if r.over() {
                    w.push(f.sym(s1));
                    break;
                }
                if w.len() > 255 {
                    return None;
                }
            }
            (w, 1 + h)
        } else {
            let n = h - 127;
            let b = d.get(1..1 + n.div_ceil(2))?;
            ((0..n).map(|i| if i % 2 == 0 { b[i / 2] >> 4 } else { b[i / 2] & 15 }).collect(), 1 + n.div_ceil(2))
        };
        let sum: u32 = w.iter().filter(|&&x| x > 0).map(|&x| 1u32 << (x - 1)).sum();
        if sum == 0 || w.iter().any(|&x| x > 11) {
            return None;
        }
        let bits = 32 - sum.leading_zeros();
        let rest = (1u32 << bits) - sum;
        if !rest.is_power_of_two() || w.len() > 255 {
            return None;
        }
        w.push(rest.trailing_zeros() as u8 + 1);
        let mut start = vec![0u32; bits as usize + 2];
        let mut at = 0;
        for (k, s) in start.iter_mut().enumerate().take(bits as usize + 1).skip(1) {
            *s = at;
            at += (w.iter().filter(|&&x| x as usize == k).count() as u32) << (k - 1);
        }
        let mut t = vec![(0u8, 0u32); 1 << bits];
        for (s, &x) in w.iter().enumerate().filter(|x| *x.1 > 0) {
            let n = 1u32 << (x - 1);
            let from = start[x as usize];
            t.get_mut(from as usize..(from + n) as usize)?.fill((s as u8, bits + 1 - x as u32));
            start[x as usize] += n;
        }
        Some((Huf { bits, t }, used))
    }

    fn stream(&self, d: &[u8], n: usize, out: &mut Vec<u8>) -> Option<()> {
        let mut r = Back::new(d)?;
        for _ in 0..n {
            let (s, len) = self.t[r.peek(self.bits) as usize];
            r.pos -= len as i64;
            out.push(s);
        }
        (r.pos == 0).then_some(())
    }
}

const LL_BASE: [(u32, u32); 36] = [
    (0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0), (11, 0), (12, 0), (13, 0), (14, 0), (15, 0),
    (16, 1), (18, 1), (20, 1), (22, 1), (24, 2), (28, 2), (32, 3), (40, 3), (48, 4), (64, 6), (128, 7), (256, 8), (512, 9), (1024, 10),
    (2048, 11), (4096, 12), (8192, 13), (16384, 14), (32768, 15), (65536, 16),
];
const ML_EXTRA: [(u32, u32); 21] = [
    (35, 1), (37, 1), (39, 1), (41, 1), (43, 2), (47, 2), (51, 3), (59, 3), (67, 4), (83, 4), (99, 5), (131, 7), (259, 8), (515, 9),
    (1027, 10), (2051, 11), (4099, 12), (8195, 13), (16387, 14), (32771, 15), (65539, 16),
];
const LL_DEFAULT: [i32; 36] = [4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1];
const ML_DEFAULT: [i32; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
const OF_DEFAULT: [i32; 29] = [1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1];

/// What a frame's blocks hand on to the next: tables and repeat offsets.
struct State {
    huf: Option<Huf>,
    ll: Option<Fse>,
    of: Option<Fse>,
    ml: Option<Fse>,
    rep: [usize; 3],
}

fn le(d: &[u8], at: usize, n: usize) -> Option<usize> {
    Some(d.get(at..at + n)?.iter().rev().fold(0, |v, &b| v << 8 | b as usize))
}

/// The literals section: the literals and the bytes it took.
fn literals(d: &[u8], st: &mut State) -> Option<(Vec<u8>, usize)> {
    let b0 = *d.first()? as usize;
    let (kind, sf) = (b0 & 3, (b0 >> 2) & 3);
    if kind < 2 {
        let (n, h) = match sf {
            0 | 2 => (b0 >> 3, 1),
            1 => (le(d, 0, 2)? >> 4, 2),
            _ => (le(d, 0, 3)? >> 4, 3),
        };
        return if kind == 0 { Some((d.get(h..h + n)?.to_vec(), h + n)) } else { Some((vec![*d.get(h)?; n], h + 1)) };
    }
    let (regen, comp, h, four) = match sf {
        0 | 1 => {
            let x = le(d, 0, 3)?;
            ((x >> 4) & 0x3FF, (x >> 14) & 0x3FF, 3, sf == 1)
        }
        2 => {
            let x = le(d, 0, 4)?;
            ((x >> 4) & 0x3FFF, (x >> 18) & 0x3FFF, 4, true)
        }
        _ => {
            let x = le(d, 0, 5)?;
            ((x >> 4) & 0x3FFFF, (x >> 22) & 0x3FFFF, 5, true)
        }
    };
    let mut body = d.get(h..h + comp)?;
    if kind == 2 {
        let (t, used) = Huf::read(body)?;
        st.huf = Some(t);
        body = &body[used..];
    }
    let huf = st.huf.as_ref()?;
    let mut out = Vec::with_capacity(regen);
    if four {
        let (a, b, c) = (le(body, 0, 2)?, le(body, 2, 2)?, le(body, 4, 2)?);
        let s = body.get(6..)?;
        let seg = regen.div_ceil(4);
        let cuts = [0, a, a + b, a + b + c, s.len()];
        for k in 0..4 {
            let n = if k < 3 { seg } else { regen.checked_sub(3 * seg)? };
            huf.stream(s.get(cuts[k]..cuts[k + 1])?, n, &mut out)?;
        }
    } else {
        huf.stream(body, regen, &mut out)?;
    }
    Some((out, h + comp))
}

/// One table of the sequences section by its mode: the bytes it took.
fn table(d: &[u8], mode: u8, keep: &mut Option<Fse>, default: &[i32], log: u32, max_sym: usize, max_log: u32) -> Option<usize> {
    match mode {
        0 => {
            *keep = Some(Fse::build(default, log)?);
            Some(0)
        }
        1 => {
            *keep = Some(Fse::rle(*d.first()?));
            Some(1)
        }
        2 => {
            let (f, n) = Fse::read(d, max_sym, max_log)?;
            *keep = Some(f);
            Some(n)
        }
        _ => keep.is_some().then_some(0),
    }
}

/// A compressed block's content, appended to `out`.
fn block(d: &[u8], st: &mut State, out: &mut Vec<u8>, limit: usize) -> Option<()> {
    let (lit, mut at) = literals(d, st)?;
    let b0 = *d.get(at)? as usize;
    let n = match b0 {
        0..=127 => {
            at += 1;
            b0
        }
        128..=254 => {
            at += 2;
            ((b0 - 128) << 8) + *d.get(at - 1)? as usize
        }
        _ => {
            at += 3;
            le(d, at - 2, 2)? + 0x7F00
        }
    };
    if n == 0 {
        if out.len() + lit.len() > limit {
            return None;
        }
        out.extend_from_slice(&lit);
        return Some(());
    }
    let modes = *d.get(at)?;
    at += 1;
    at += table(d.get(at..)?, modes >> 6, &mut st.ll, &LL_DEFAULT, 6, 35, 9)?;
    at += table(d.get(at..)?, (modes >> 4) & 3, &mut st.of, &OF_DEFAULT, 5, 31, 8)?;
    at += table(d.get(at..)?, (modes >> 2) & 3, &mut st.ml, &ML_DEFAULT, 6, 52, 9)?;
    let (ll, of, ml) = (st.ll.as_ref()?, st.of.as_ref()?, st.ml.as_ref()?);
    let mut r = Back::new(d.get(at..)?)?;
    let (mut sl, mut so, mut sm) = (r.read(ll.log) as usize, r.read(of.log) as usize, r.read(ml.log) as usize);
    let mut li = 0;
    for k in 0..n {
        let (lc, oc, mc) = (ll.sym(sl) as usize, of.sym(so) as u32, ml.sym(sm) as usize);
        if oc > 31 {
            return None;
        }
        let ov = (1usize << oc) + r.read(oc) as usize;
        let mlen = match mc {
            0..=31 => mc + 3,
            _ => {
                let (base, bits) = *ML_EXTRA.get(mc - 32)?;
                base as usize + r.read(bits) as usize
            }
        };
        let (base, bits) = *LL_BASE.get(lc)?;
        let llen = base as usize + r.read(bits) as usize;
        let rep = &mut st.rep;
        let off = if ov > 3 {
            *rep = [ov - 3, rep[0], rep[1]];
            ov - 3
        } else {
            match ov + (llen == 0) as usize {
                1 => rep[0],
                2 => {
                    *rep = [rep[1], rep[0], rep[2]];
                    rep[0]
                }
                3 => {
                    *rep = [rep[2], rep[0], rep[1]];
                    rep[0]
                }
                _ => {
                    let o = rep[0].checked_sub(1).filter(|&o| o > 0)?;
                    *rep = [o, rep[0], rep[1]];
                    o
                }
            }
        };
        if out.len() + llen + mlen > limit || off > out.len() + llen {
            return None;
        }
        out.extend_from_slice(lit.get(li..li + llen)?);
        li += llen;
        let from = out.len() - off;
        for j in 0..mlen {
            out.push(out[from + j]);
        }
        if k + 1 < n {
            ll.next(&mut sl, &mut r);
            ml.next(&mut sm, &mut r);
            of.next(&mut so, &mut r);
        }
    }
    let rest = lit.get(li..)?;
    if out.len() + rest.len() > limit || r.pos != 0 {
        return None;
    }
    out.extend_from_slice(rest);
    Some(())
}

/// Zstandard frames one after another, at most `limit` bytes out.
pub fn decompress(d: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < d.len() {
        let magic = le(d, at, 4)? as u32;
        // Skippable frames carry other data.
        if magic & 0xFFFF_FFF0 == 0x184D_2A50 {
            at += 8 + le(d, at + 4, 4)?;
            continue;
        }
        if magic != 0xFD2F_B528 {
            // Zero padding after the last frame.
            return d[at..].iter().all(|&b| b == 0).then_some(out);
        }
        let fhd = *d.get(at + 4)?;
        let single = fhd & 0x20 != 0;
        let dict = [0, 1, 2, 4][(fhd & 3) as usize];
        let fcs = match fhd >> 6 {
            0 => single as usize,
            1 => 2,
            2 => 4,
            _ => 8,
        };
        at += 5 + (!single) as usize + dict + fcs;
        if dict > 0 && le(d, at - fcs - dict, dict)? != 0 {
            return None;
        }
        let mut st = State { huf: None, ll: None, of: None, ml: None, rep: [1, 4, 8] };
        loop {
            let h = le(d, at, 3)?;
            at += 3;
            let (last, kind, size) = (h & 1 != 0, (h >> 1) & 3, h >> 3);
            match kind {
                0 => {
                    let b = d.get(at..at + size)?;
                    if out.len() + size > limit {
                        return None;
                    }
                    out.extend_from_slice(b);
                    at += size;
                }
                1 => {
                    if out.len() + size > limit {
                        return None;
                    }
                    out.extend(std::iter::repeat_n(*d.get(at)?, size));
                    at += 1;
                }
                2 => {
                    block(d.get(at..at + size)?, &mut st, &mut out, limit)?;
                    at += size;
                }
                _ => return None,
            }
            if last {
                break;
            }
        }
        if fhd & 4 != 0 {
            at += 4;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    /// The text `testdata/zt.zst` holds: 140000 bytes of a skewed alphabet,
    /// with copies of earlier stretches mixed in (an LCG decides).
    fn text() -> Vec<u8> {
        let alphabet = b"eeeettttaaoinshr dlu";
        let (mut x, mut out) = (1u32, Vec::new());
        while out.len() < 140_000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let r = (x >> 16) as usize;
            if r.is_multiple_of(50) && out.len() > 100 {
                let n = 8 + (r >> 8) % 40;
                let back = (1 + (r >> 4) % out.len()).min(out.len());
                for _ in 0..n {
                    out.push(out[out.len() - back]);
                }
            } else {
                out.push(alphabet[r % 20]);
            }
        }
        out.truncate(140_000);
        out
    }

    #[test]
    fn zstd_frames() {
        // Made by the reference library (python-zstandard 0.26, level 3):
        // "packed hello " 40 times, raw literals and a long repeat match.
        let small = b"\x28\xb5\x2f\xfd\x60\x08\x01\xa5\x00\x00\x68\x70\x61\x63\x6b\x65\x64\x20\x68\x65\x6c\x6c\x6f\x20\x01\x00\xf8\xa0\xce\x2f";
        assert_eq!(super::decompress(small, 1000).unwrap(), b"packed hello ".repeat(40));
        assert!(super::decompress(small, 100).is_none());
        assert!(super::decompress(&small[..20], 1000).is_none());
        // Two blocks: Huffman-coded literals in four streams, then the same
        // Huffman table kept; FSE-coded sequences.
        let z = include_bytes!("../testdata/zt.zst");
        assert_eq!(super::decompress(z, 1 << 20).unwrap(), text());
        let mut bad = z.to_vec();
        bad[3000] ^= 0x10;
        assert_ne!(super::decompress(&bad, 1 << 20), Some(text()));
    }
}
