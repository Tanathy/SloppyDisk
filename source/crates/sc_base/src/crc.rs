//! CRC-32 (IEEE, as in ZIP, PNG and GPT).

const POLY: u32 = 0xedb8_8320;

const TABLES: [[u32; 256]; 16] = {
    let mut t = [[0u32; 256]; 16];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 { c >> 1 ^ POLY } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut n = 1;
    while n < 16 {
        let mut i = 0;
        while i < 256 {
            t[n][i] = t[n - 1][i] >> 8 ^ t[0][(t[n - 1][i] & 255) as usize];
            i += 1;
        }
        n += 1;
    }
    t
};

pub fn hash(b: &[u8]) -> u32 {
    let mut c = Crc::new();
    c.update(b);
    c.value()
}

/// The CRC of data that comes in pieces.
#[derive(Clone)]
pub struct Crc(u32);

impl Default for Crc {
    fn default() -> Self {
        Crc::new()
    }
}

impl Crc {
    pub fn new() -> Crc {
        Crc(!0)
    }

    pub fn update(&mut self, b: &[u8]) {
        self.0 = step(self.0, b);
    }

    pub fn value(&self) -> u32 {
        !self.0
    }
}

fn step(c: u32, b: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if b.len() >= 64 && is_x86_feature_detected!("pclmulqdq") {
        // SAFETY: the processor has the instruction.
        return unsafe { x86::step(c, b) };
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("crc") {
        // SAFETY: the processor has the instructions.
        return unsafe { arm::step(c, b) };
    }
    by_table(c, b)
}

fn by_table(mut c: u32, b: &[u8]) -> u32 {
    let (blocks, rest) = b.as_chunks::<16>();
    for k in blocks {
        let first = c ^ u32::from_le_bytes([k[0], k[1], k[2], k[3]]);
        let mut v = 0;
        for (i, x) in first.to_le_bytes().into_iter().chain(k[4..].iter().copied()).enumerate() {
            v ^= TABLES[15 - i][x as usize];
        }
        c = v;
    }
    for x in rest {
        c = c >> 8 ^ TABLES[0][(c as u8 ^ x) as usize];
    }
    c
}

/// Folding with carry-less multiplication: Gopal et al., "Fast CRC Computation for Generic
/// Polynomials Using PCLMULQDQ Instruction" (Intel, 2009), with its constants for this polynomial.
#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    #[target_feature(enable = "pclmulqdq")]
    fn fold(x: __m128i, k: __m128i, next: __m128i) -> __m128i {
        _mm_xor_si128(_mm_xor_si128(_mm_clmulepi64_si128::<0x00>(x, k), _mm_clmulepi64_si128::<0x11>(x, k)), next)
    }

    fn load(b: &[u8; 16]) -> __m128i {
        // SAFETY: 16 readable bytes, no alignment asked.
        unsafe { _mm_loadu_si128(b.as_ptr().cast()) }
    }

    /// `b` holds 64 bytes at least.
    #[target_feature(enable = "pclmulqdq")]
    pub fn step(c: u32, b: &[u8]) -> u32 {
        let (blocks, rest) = b.as_chunks::<16>();
        let (fours, ones) = blocks.as_chunks::<4>();
        let mut x: [__m128i; 4] = std::array::from_fn(|i| load(&fours[0][i]));
        x[0] = _mm_xor_si128(x[0], _mm_cvtsi32_si128(c as i32));
        let far = _mm_set_epi64x(0x1_c6e4_1596, 0x1_5444_2bd4);
        for f in &fours[1..] {
            x = [fold(x[0], far, load(&f[0])), fold(x[1], far, load(&f[1])), fold(x[2], far, load(&f[2])), fold(x[3], far, load(&f[3]))];
        }
        let near = _mm_set_epi64x(0x0_ccaa_009e, 0x1_7519_97d0);
        let mut v = fold(x[0], near, x[1]);
        v = fold(v, near, x[2]);
        v = fold(v, near, x[3]);
        for o in ones {
            v = fold(v, near, load(o));
        }
        let mut last = [0u8; 16];
        // SAFETY: 16 writable bytes, no alignment asked.
        unsafe { _mm_storeu_si128(last.as_mut_ptr().cast(), v) };
        // What is folded has the same remainder as all before it.
        super::by_table(super::by_table(0, &last), rest)
    }
}

#[cfg(target_arch = "aarch64")]
mod arm {
    use std::arch::aarch64::*;

    #[target_feature(enable = "crc")]
    pub fn step(mut c: u32, b: &[u8]) -> u32 {
        let (words, rest) = b.as_chunks::<8>();
        for w in words {
            c = __crc32d(c, u64::from_le_bytes(*w));
        }
        for x in rest {
            c = __crc32b(c, *x);
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values() {
        assert_eq!(hash(b""), 0);
        assert_eq!(hash(b"123456789"), 0xcbf4_3926);
        assert_eq!(hash(&[0; 32]), 0x190a_55ad);
    }

    #[test]
    fn every_length_cut_and_path_agrees() {
        let mut s = 1u32;
        let b: Vec<u8> = (0..700)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                (s >> 24) as u8
            })
            .collect();
        let bitwise = |b: &[u8]| !b.iter().fold(!0u32, |c, x| (0..8).fold(c ^ *x as u32, |c, _| if c & 1 == 1 { c >> 1 ^ POLY } else { c >> 1 }));
        for n in 0..b.len() {
            let want = bitwise(&b[..n]);
            assert_eq!(hash(&b[..n]), want, "{n}");
            assert_eq!(!by_table(!0, &b[..n]), want, "{n} by table");
            let mut c = Crc::new();
            let (x, y) = b[..n].split_at(n * 2 / 3);
            c.update(x);
            c.update(y);
            assert_eq!(c.value(), want, "{n} in pieces");
        }
    }
}
