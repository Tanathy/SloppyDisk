//! Text search by a remembered fragment: Myers' bit-parallel approximate
//! matching (Levenshtein distance up to `k`) in one pass over what the deep scan
//! reads, as UTF-8, as ANSI (1250/1252) and as UTF-16LE text. Letters count
//! without their accents and case: the user rarely remembers either. A byte
//! that does not continue a UTF-8 character is read as ANSI, whose upper half
//! folds to the same letters (ő in 1250 is õ in 1252: both an o).

use crate::disk::ReadAt;
use std::io;

/// The longest pattern: one machine word of states.
const MAX: usize = 64;
/// How far a text runs from a hit, each way.
const REACH: u64 = 4 << 20;

/// The symbol a character counts as: Latin letters without accent and case;
/// others hashed into the upper half, so the same character matches itself.
fn sym(c: u32) -> u8 {
    const LATIN1: &[u8; 64] = b"AAAAAAACEEEEIIIIDNOOOOO*OUUUUYTsaaaaaaaceeeeiiiidnooooo/ouuuuyty";
    const EXT_A: &[u8; 128] = b"AaAaAaCcCcCcCcDdDdEeEeEeEeEeGgGgGgGgHhHhIiIiIiIiIiJjJjKkkLlLlLlLlLlNnNnNnnNnOoOoOoOoRrRrRrSsSsSsSsTtTtTtUuUuUuUuUuUuWwYyYZzZzZzs";
    let c = match c {
        0xC0..=0xFF => LATIN1[c as usize - 0xC0] as u32,
        0x100..=0x17F => EXT_A[c as usize - 0x100] as u32,
        c => c,
    };
    if c < 0x80 { (c as u8).to_ascii_lowercase() } else { 0x80 | (c % 0x7F) as u8 }
}

#[derive(Clone)]
pub struct Pattern {
    peq: Box<[u64; 256]>,
    m: u32,
    pub k: u32,
}

impl Pattern {
    fn new(syms: &[u8], k: u32) -> Option<Pattern> {
        let syms = &syms[..syms.len().min(MAX)];
        if syms.len() < 3 {
            return None;
        }
        let mut peq = Box::new([0u64; 256]);
        for (i, &c) in syms.iter().enumerate() {
            peq[c as usize] |= 1 << i;
        }
        Some(Pattern { peq, m: syms.len() as u32, k: k.min(syms.len() as u32 - 1) })
    }
}

/// Matching state carried over a stream.
#[derive(Clone, Copy)]
pub struct State {
    pv: u64,
    mv: u64,
    score: u32,
    /// A UTF-8 character under way: its bits so far, the bytes still to come
    /// and its first byte.
    pend: u32,
    need: u8,
    lead: u8,
}

impl State {
    pub fn new(p: &Pattern) -> State {
        State { pv: !0, mv: 0, score: p.m, pend: 0, need: 0, lead: 0 }
    }

    /// One more symbol; the distance of the best match ending here.
    #[inline]
    fn step(&mut self, p: &Pattern, c: u8) -> u32 {
        let eq = p.peq[c as usize];
        let hb = 1u64 << (p.m - 1);
        let xv = eq | self.mv;
        let xh = (((eq & self.pv).wrapping_add(self.pv)) ^ self.pv) | eq;
        let mut ph = self.mv | !(xh | self.pv);
        let mut mh = self.pv & xh;
        if ph & hb != 0 {
            self.score += 1;
        } else if mh & hb != 0 {
            self.score -= 1;
        }
        ph <<= 1;
        mh <<= 1;
        self.pv = mh | !(xv | ph);
        self.mv = ph & xv;
        self.score
    }
}

/// A fragment searched in both encodings.
#[derive(Clone)]
pub struct Fuzzy {
    pub utf8: Pattern,
    pub utf16: Pattern,
}

impl Fuzzy {
    /// A quarter of the fragment may differ: it is remembered, not copied.
    pub fn new(text: &str) -> Option<Fuzzy> {
        let text = text.trim();
        let n = text.chars().count().min(MAX) as u32;
        let k = n / 4;
        let syms: Vec<u8> = text.chars().map(|c| sym(c as u32)).collect();
        Some(Fuzzy { utf8: Pattern::new(&syms, k)?, utf16: Pattern::new(&syms, k)? })
    }
}

fn text8(b: u8) -> bool {
    b >= 0x20 && b != 0x7F || matches!(b, b'\t' | b'\n' | b'\r' | 0x0C)
}

fn text16(lo: u8, hi: u8) -> bool {
    // Latin, Greek, Cyrillic and punctuation: binary data passes rarely.
    if hi == 0 { text8(lo) } else { hi <= 0x05 || hi == 0x20 || hi == 0x21 }
}

/// Hits in `data`: (offset of the symbol a match ends at, distance, UTF-16).
/// `s8` and `s16` carry on from the bytes before `data`.
pub fn scan(f: &Fuzzy, data: &[u8], s8: &mut State, s16: &mut State, out: &mut Vec<(usize, u32, bool)>) {
    for (i, &b) in data.iter().enumerate() {
        let mut emit = |s8: &mut State, c: u32| {
            let d = s8.step(&f.utf8, sym(c));
            if d <= f.utf8.k {
                out.push((i, d, false));
            }
        };
        if s8.need > 0 {
            if b & 0xC0 == 0x80 {
                s8.pend = s8.pend << 6 | (b & 0x3F) as u32;
                s8.need -= 1;
                if s8.need == 0 {
                    let c = s8.pend;
                    emit(s8, c);
                }
                continue;
            }
            // Not UTF-8 after all: the lead byte was an ANSI letter.
            let lead = s8.lead as u32;
            s8.need = 0;
            emit(s8, lead);
        }
        match b {
            0xC2..=0xDF => (s8.need, s8.pend) = (1, (b & 0x1F) as u32),
            0xE0..=0xEF => (s8.need, s8.pend) = (2, (b & 0x0F) as u32),
            0xF0..=0xF4 => (s8.need, s8.pend) = (3, (b & 0x07) as u32),
            _ => emit(s8, b as u32),
        }
        s8.lead = b;
    }
    for (i, u) in data.as_chunks::<2>().0.iter().enumerate() {
        let d = s16.step(&f.utf16, sym(u16::from_le_bytes([u[0], u[1]]) as u32));
        if d <= f.utf16.k {
            out.push((i * 2, d, true));
        }
    }
}

/// The text around `at`: up to the nearest non-text byte (or code unit) each way.
pub fn extent(src: &mut dyn ReadAt, at: u64, wide: bool, lo: u64, hi: u64) -> io::Result<(u64, u64)> {
    const BLOCK: u64 = 64 << 10;
    let ok = |b: &[u8], i: usize| if wide { text16(b[i], b[i + 1]) } else { text8(b[i]) };
    let step = if wide { 2 } else { 1 };
    let mut buf = vec![0u8; BLOCK as usize];
    // Back.
    let mut start = at;
    'back: while start > lo && at - start < REACH {
        let from = start.saturating_sub(BLOCK).max(lo);
        let from = from + (start - from) % step as u64;
        let n = (start - from) as usize;
        if n < step {
            break;
        }
        src.read_at(from, &mut buf[..n])?;
        let mut i = n;
        while i >= step {
            if !ok(&buf, i - step) {
                start = from + i as u64;
                break 'back;
            }
            i -= step;
        }
        start = from;
    }
    // Forward.
    let mut end = at;
    'fwd: while end < hi && end - at < REACH {
        let n = (hi - end).min(BLOCK) as usize / step * step;
        if n == 0 {
            break;
        }
        src.read_at(end, &mut buf[..n])?;
        for i in (0..n).step_by(step) {
            if !ok(&buf, i) {
                end += i as u64;
                break 'fwd;
            }
        }
        end += n as u64;
    }
    Ok((start, end))
}

/// The best distance anywhere in `b`.
pub fn best(f: &Fuzzy, b: &[u8], wide: bool) -> u32 {
    let mut out = Vec::new();
    let (mut s8, mut s16) = (State::new(&f.utf8), State::new(&f.utf16));
    scan(f, b, &mut s8, &mut s16, &mut out);
    out.iter().filter(|h| h.2 == wide).map(|h| h.1).min().unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(f: &Fuzzy, b: &[u8]) -> Vec<(usize, u32, bool)> {
        let mut out = Vec::new();
        scan(f, b, &mut State::new(&f.utf8), &mut State::new(&f.utf16), &mut out);
        out
    }

    /// Exact, misremembered and other-case fragments are found, ranked by
    /// distance; in UTF-16 too; the text around a hit runs to the nearest NUL.
    #[test]
    fn remembered_fragments_found_by_distance() {
        let f = Fuzzy::new("quarterly budget meeting").unwrap();
        assert_eq!(f.utf8.k, 6);
        let min = |b: &[u8], wide| hits(&f, b).iter().filter(|h| h.2 == wide).map(|h| h.1).min();
        assert_eq!(min(b"notes: Quarterly Budget Meeting at 10", false), Some(0));
        assert_eq!(min(b"the quaterly budjet meetin was", false), Some(3));
        assert_eq!(min(b"nothing of the kind here at all, really", false), None);
        let w: Vec<u8> = "x Quarterly budget méeting y".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(min(&w, true), Some(0));
        // Carried over a chunk boundary.
        let (a, b) = b"see the quarterly bud".split_at(15);
        let (mut s8, mut s16, mut out) = (State::new(&f.utf8), State::new(&f.utf16), Vec::new());
        scan(&f, a, &mut s8, &mut s16, &mut out);
        scan(&f, b, &mut s8, &mut s16, &mut out);
        scan(&f, b"get meeting", &mut s8, &mut s16, &mut out);
        assert!(out.iter().any(|h| h.1 == 0 && !h.2));
        assert!(Fuzzy::new("ab").is_none());
        // Accents count as their letter, in UTF-8, in ANSI and in UTF-16.
        let f2 = Fuzzy::new("ertekeles hatarido").unwrap();
        let min2 = |b: &[u8], wide| hits(&f2, b).iter().filter(|h| h.2 == wide).map(|h| h.1).min();
        assert_eq!(min2("az ÉRTÉKELÉS HATÁRIDŐ holnap".as_bytes(), false), Some(0));
        assert_eq!(min2(b"az \xE9rt\xE9kel\xE9s hat\xE1rid\xF5 holnap", false), Some(0));
        let w: Vec<u8> = "értékelés határidő".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(min2(&w, true), Some(0));
        assert_eq!(Fuzzy::new("árvíztűrő").unwrap().utf8.m, 9);

        let mut d = vec![0u8; 8192];
        d[1000..1000 + 40].copy_from_slice(b"agenda: quarterly budget meeting, room 2");
        let at = 1000 + 20;
        let mut src = crate::disk::Src::new(io::Cursor::new(d.clone()));
        assert_eq!(extent(&mut src, at, false, 0, d.len() as u64).unwrap(), (1000, 1040));
        let mut d = vec![0u8; 8192];
        let w: Vec<u8> = "budget".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        d[2000..2000 + w.len()].copy_from_slice(&w);
        let mut src = crate::disk::Src::new(io::Cursor::new(d.clone()));
        assert_eq!(extent(&mut src, 2004, true, 0, d.len() as u64).unwrap(), (2000, 2000 + w.len() as u64));
    }
}
