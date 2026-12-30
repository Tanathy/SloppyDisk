//! Substring search in bytes. Two rare bytes of the needle are looked for with vector
//! compares; only where both stand is the whole needle compared.

pub struct Finder {
    needle: Vec<u8>,
    /// Places of the two bytes looked for, `a <= b`.
    a: usize,
    b: usize,
}

/// How common a byte is in texts and programs, roughly; the lower the rarer.
fn common(b: u8) -> u8 {
    match b {
        0 => 255,
        b' ' => 250,
        b'e' | b't' | b'a' | b'o' | b'i' | b'n' | b's' | b'r' => 240,
        b'l' | b'c' | b'd' | b'u' | b'm' | b'p' | b'h' => 220,
        b'\n' | b'\r' | b'\t' | 0xff => 210,
        b'a'..=b'z' => 180,
        b'0' | b'1' | b'.' | b',' | b'-' | b'_' | b'"' | b'/' | b'=' | b'(' | b')' => 170,
        b'0'..=b'9' => 140,
        b'A'..=b'Z' => 120,
        1..=0x1f => 110,
        0x21..=0x7e => 90,
        _ => 60,
    }
}

impl Finder {
    pub fn new(needle: &[u8]) -> Finder {
        let rarest = |skip: Option<usize>| (0..needle.len()).filter(|i| skip.is_none_or(|s| needle[s] != needle[*i])).min_by_key(|&i| common(needle[i]));
        let a = rarest(None).unwrap_or(0);
        let b = rarest(Some(a)).unwrap_or(needle.len().saturating_sub(1));
        Finder { needle: needle.to_vec(), a: a.min(b), b: a.max(b) }
    }

    pub fn needle(&self) -> &[u8] {
        &self.needle
    }

    /// The first match at or after `from`.
    pub fn find_from(&self, hay: &[u8], from: usize) -> Option<usize> {
        let n = self.needle.len();
        // Where a match may start: from..end.
        let end = (hay.len() + 1).checked_sub(n).filter(|e| from < *e)?;
        if n == 0 {
            return Some(from);
        }
        let mut i = from;
        #[cfg(target_arch = "x86_64")]
        {
            if is_x86_feature_detected!("avx2") {
                // SAFETY: the processor has the instructions; starts below `end` keep every read inside.
                match unsafe { self.avx2(hay, &mut i, end) } {
                    None => {}
                    found => return found,
                }
            }
            match self.sse2(hay, &mut i, end) {
                None => {}
                found => return found,
            }
        }
        #[cfg(target_arch = "aarch64")]
        match self.neon(hay, &mut i, end) {
            None => {}
            found => return found,
        }
        (i..end).find(|&i| self.at(hay, i))
    }

    /// Matches from left to right, none over another.
    pub fn find_iter<'a>(&'a self, hay: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
        let mut from = 0;
        std::iter::from_fn(move || {
            let i = self.find_from(hay, from)?;
            from = i + self.needle.len().max(1);
            Some(i)
        })
    }

    #[inline]
    fn at(&self, hay: &[u8], i: usize) -> bool {
        hay[i + self.a] == self.needle[self.a] && hay[i + self.b] == self.needle[self.b] && hay[i..i + self.needle.len()] == self.needle[..]
    }

    /// Goes on from `i` by whole vectors of starts below `end`, and leaves `i` where it stopped.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    fn avx2(&self, hay: &[u8], i: &mut usize, end: usize) -> Option<usize> {
        use std::arch::x86_64::*;
        let (x, y) = (_mm256_set1_epi8(self.needle[self.a] as i8), _mm256_set1_epi8(self.needle[self.b] as i8));
        let hits = |at: usize| {
            // SAFETY: the 32 starts from `at` are below `end`, so `at + a + 31` and `at + b + 31` are inside `hay`.
            let (p, q) = unsafe { (_mm256_loadu_si256(hay.as_ptr().add(at + self.a).cast()), _mm256_loadu_si256(hay.as_ptr().add(at + self.b).cast())) };
            _mm256_and_si256(_mm256_cmpeq_epi8(p, x), _mm256_cmpeq_epi8(q, y))
        };
        while *i + 64 <= end {
            let (h, k) = (hits(*i), hits(*i + 32));
            if _mm256_movemask_epi8(_mm256_or_si256(h, k)) != 0 {
                let mut m = _mm256_movemask_epi8(h) as u32 as u64 | (_mm256_movemask_epi8(k) as u32 as u64) << 32;
                while m != 0 {
                    let at = *i + m.trailing_zeros() as usize;
                    if hay[at..at + self.needle.len()] == self.needle[..] {
                        return Some(at);
                    }
                    m &= m - 1;
                }
            }
            *i += 64;
        }
        None
    }

    #[cfg(target_arch = "x86_64")]
    fn sse2(&self, hay: &[u8], i: &mut usize, end: usize) -> Option<usize> {
        use std::arch::x86_64::*;
        while *i + 16 <= end {
            // SAFETY: SSE2 is part of x86-64; the 16 starts from `i` are below `end`, so both reads are inside `hay`.
            let mut m = unsafe {
                let p = _mm_loadu_si128(hay.as_ptr().add(*i + self.a).cast());
                let q = _mm_loadu_si128(hay.as_ptr().add(*i + self.b).cast());
                _mm_movemask_epi8(_mm_and_si128(_mm_cmpeq_epi8(p, _mm_set1_epi8(self.needle[self.a] as i8)), _mm_cmpeq_epi8(q, _mm_set1_epi8(self.needle[self.b] as i8))))
            };
            while m != 0 {
                let at = *i + m.trailing_zeros() as usize;
                if hay[at..at + self.needle.len()] == self.needle[..] {
                    return Some(at);
                }
                m &= m - 1;
            }
            *i += 16;
        }
        None
    }

    #[cfg(target_arch = "aarch64")]
    fn neon(&self, hay: &[u8], i: &mut usize, end: usize) -> Option<usize> {
        use std::arch::aarch64::*;
        while *i + 16 <= end {
            // SAFETY: NEON is part of AArch64; the 16 starts from `i` are below `end`, so both reads are inside `hay`.
            let mut m = unsafe {
                let p = vceqq_u8(vld1q_u8(hay.as_ptr().add(*i + self.a)), vdupq_n_u8(self.needle[self.a]));
                let q = vceqq_u8(vld1q_u8(hay.as_ptr().add(*i + self.b)), vdupq_n_u8(self.needle[self.b]));
                // Four bits for each byte.
                vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(vandq_u8(p, q)))))
            };
            while m != 0 {
                let k = m.trailing_zeros() as usize / 4;
                let at = *i + k;
                if hay[at..at + self.needle.len()] == self.needle[..] {
                    return Some(at);
                }
                m &= !(0xf << (4 * k));
            }
            *i += 16;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_a_plain_loop_finds() {
        let mut s = 7u32;
        let mut next = |n: usize| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 16) as usize % n
        };
        for round in 0..4000 {
            let letters = 1 + round % 3;
            let hay: Vec<u8> = (0..next(300)).map(|_| b'a' + next(letters + 1) as u8).collect();
            let needle: Vec<u8> = (0..next(6)).map(|_| b'a' + next(letters + 1) as u8).collect();
            let f = Finder::new(&needle);
            let from = next(20);
            let want = (from..=hay.len()).find(|&i| hay[i..].starts_with(&needle));
            assert_eq!(f.find_from(&hay, from), want, "{hay:?} {needle:?} {from}");
        }
    }

    #[test]
    fn at_every_place_of_a_buffer() {
        let f = Finder::new(b"Needle");
        for n in 6..200 {
            for at in 0..=n - 6 {
                let mut hay = vec![b'e'; n];
                hay[at..at + 6].copy_from_slice(b"Needle");
                assert_eq!(f.find_iter(&hay).collect::<Vec<_>>(), [at], "{n}");
            }
        }
        assert_eq!(Finder::new(b"aa").find_iter(b"aaaaa").collect::<Vec<_>>(), [0, 2]);
    }
}
