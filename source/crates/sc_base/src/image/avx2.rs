//! The busiest loops of the decoders for processors with AVX2. Each gives the same as the
//! plain one it stands for.

use std::arch::x86_64::*;

#[inline]
#[target_feature(enable = "avx2")]
fn load(b: &[u8; 16]) -> __m128i {
    // SAFETY: sixteen bytes are there, wherever they lie.
    unsafe { _mm_loadu_si128(b.as_ptr().cast()) }
}

#[inline]
#[target_feature(enable = "avx2")]
fn store(v: __m128i, to: &mut [u8; 16]) {
    // SAFETY: as above.
    unsafe { _mm_storeu_si128(to.as_mut_ptr().cast(), v) }
}

/// Numbers of `a` and `b` by turns.
#[inline]
#[target_feature(enable = "avx2")]
fn laced(a: __m128i, b: __m128i) -> __m256i {
    _mm256_set_m128i(_mm_unpackhi_epi16(a, b), _mm_unpacklo_epi16(a, b))
}

/// `jpeg::transform`.
#[inline]
#[target_feature(enable = "avx2")]
fn transform<const SHIFT: i32>(r: [__m128i; 8]) -> [__m128i; 8] {
    // Each pair of laced numbers times these two, added up.
    let sum = |v: __m256i, a: i16, b: i16| _mm256_madd_epi16(v, _mm256_set1_epi32(i32::from(b) << 16 | i32::from(a) & 0xffff));
    let round = _mm256_set1_epi32(1 << (SHIFT - 1));
    let (v04, v26, v13, v57) = (laced(r[0], r[4]), laced(r[2], r[6]), laced(r[1], r[3]), laced(r[5], r[7]));
    let (a, b) = (_mm256_add_epi32(sum(v04, 8192, 8192), round), _mm256_add_epi32(sum(v04, 8192, -8192), round));
    let (c, d) = (sum(v26, 4433, -10704), sum(v26, 10703, 4433));
    let even = [_mm256_add_epi32(a, d), _mm256_add_epi32(b, c), _mm256_sub_epi32(b, c), _mm256_sub_epi32(a, d)];
    let odd = [
        _mm256_add_epi32(sum(v13, 11363, 9633), sum(v57, 6437, 2260)),
        _mm256_add_epi32(sum(v13, 9633, -2259), sum(v57, -11362, -6436)),
        _mm256_add_epi32(sum(v13, 6437, -11362), sum(v57, 2261, 9633)),
        _mm256_add_epi32(sum(v13, 2260, -6436), sum(v57, 9633, -11363)),
    ];
    let mut out = r;
    for i in 0..4 {
        let (a, b) = (_mm256_add_epi32(even[i], odd[i]), _mm256_sub_epi32(even[i], odd[i]));
        let both = _mm256_packs_epi32(_mm256_srai_epi32::<SHIFT>(a), _mm256_srai_epi32::<SHIFT>(b));
        let both = _mm256_permute4x64_epi64::<0b11_01_10_00>(both);
        out[i] = _mm256_castsi256_si128(both);
        out[7 - i] = _mm256_extracti128_si256::<1>(both);
    }
    out
}

/// Rows and columns swapped.
#[inline]
#[target_feature(enable = "avx2")]
fn swapped(mut r: [__m128i; 8]) -> [__m128i; 8] {
    for _ in 0..3 {
        let o = r;
        for i in 0..4 {
            r[2 * i] = _mm_unpacklo_epi16(o[i], o[i + 4]);
            r[2 * i + 1] = _mm_unpackhi_epi16(o[i], o[i + 4]);
        }
    }
    r
}

/// `jpeg::block`.
#[inline]
#[target_feature(enable = "avx2")]
pub fn block(c: &[i16; 64], q: &[u16; 64]) -> [[u8; 8]; 8] {
    let mut r = [_mm_setzero_si128(); 8];
    for ((r, c), q) in r.iter_mut().zip(c.as_chunks::<8>().0).zip(q.as_chunks::<8>().0) {
        // SAFETY: both are sixteen bytes long.
        *r = unsafe { _mm_mullo_epi16(_mm_loadu_si128(c.as_ptr().cast()), _mm_loadu_si128(q.as_ptr().cast())) };
    }
    let r = swapped(transform::<18>(swapped(transform::<11>(r))));
    let mut out = [[0; 8]; 8];
    let up = _mm_set1_epi16(128);
    for (o, r) in out.as_chunks_mut::<2>().0.iter_mut().zip(r.as_chunks::<2>().0) {
        store(_mm_packus_epi16(_mm_adds_epi16(r[0], up), _mm_adds_epi16(r[1], up)), o.as_flattened_mut().try_into().unwrap());
    }
    out
}

/// The pairs of `doubled`, as many as go sixteen at a time; returns how many.
#[target_feature(enable = "avx2")]
pub fn doubled(near: &[u8], far: &[u8], up: (u16, u16), out: &mut [[u8; 2]]) -> usize {
    let up = (_mm256_set1_epi16(up.0 as i16), _mm256_set1_epi16(up.1 as i16));
    let sums = |i: usize| {
        let [a, b] = [near, far].map(|d| _mm256_cvtepu8_epi16(load(d[i..i + 16].try_into().unwrap())));
        _mm256_add_epi16(_mm256_add_epi16(a, _mm256_slli_epi16::<1>(a)), b)
    };
    let mut done = 0;
    for o in out.as_chunks_mut::<16>().0 {
        let (a, b) = (sums(done), sums(done + 1));
        let part = |a, b, up| _mm256_srli_epi16::<4>(_mm256_add_epi16(_mm256_add_epi16(_mm256_add_epi16(a, _mm256_slli_epi16::<1>(a)), b), up));
        let v = _mm256_or_si256(part(a, b, up.1), _mm256_slli_epi16::<8>(part(b, a, up.0)));
        // SAFETY: sixteen pairs are thirty-two bytes.
        unsafe { _mm256_storeu_si256(o.as_mut_ptr().cast(), v) };
        done += 16;
    }
    done
}

/// Red, green and blue by turns.
#[inline]
#[target_feature(enable = "avx2")]
fn woven(rgb: [__m128i; 3], out: &mut [u8; 48]) {
    const PLACES: [[[i8; 16]; 3]; 3] = {
        let mut p = [[[-1; 16]; 3]; 3];
        let mut i = 0;
        while i < 48 {
            p[i / 16][i % 3][i % 16] = (i / 3) as i8;
            i += 1;
        }
        p
    };
    for (o, places) in out.as_chunks_mut::<16>().0.iter_mut().zip(&PLACES) {
        let mut v = _mm_setzero_si128();
        for (c, p) in rgb.iter().zip(places) {
            v = _mm_or_si128(v, _mm_shuffle_epi8(*c, load(&p.map(|p| p as u8))));
        }
        store(v, o);
    }
}

/// `jpeg::rgb` for as many as go sixteen at a time; returns how many.
#[target_feature(enable = "avx2")]
pub fn rgb(y: &[u8], cb: &[u8], cr: &[u8], out: &mut [[u8; 3]]) -> usize {
    let wide = |b: &[u8; 16]| _mm256_cvtepu8_epi16(load(b));
    let narrow = |v: __m256i| _mm_packus_epi16(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
    let mid = _mm256_set1_epi16(128);
    // The factors have 16 bits behind the point; whole ones are added outside.
    let times = |v, k| {
        let k = _mm256_set1_epi16(k);
        _mm256_add_epi16(_mm256_mulhi_epi16(v, k), _mm256_srli_epi16::<15>(_mm256_mullo_epi16(v, k)))
    };
    let (k, round) = (_mm256_set1_epi32(18734 << 16 | -22554 & 0xffff), _mm256_set1_epi32(32768));
    let mut done = 0;
    let parts = y.as_chunks::<16>().0.iter().zip(cb.as_chunks::<16>().0).zip(cr.as_chunks::<16>().0);
    for (o, ((y, cb), cr)) in out.as_chunks_mut::<16>().0.iter_mut().zip(parts) {
        let (y, cb, cr) = (wide(y), _mm256_sub_epi16(wide(cb), mid), _mm256_sub_epi16(wide(cr), mid));
        let r = _mm256_add_epi16(_mm256_add_epi16(y, cr), times(cr, 26345));
        let b = _mm256_add_epi16(_mm256_add_epi16(y, _mm256_slli_epi16::<1>(cb)), times(cb, -14942));
        let part = |v| _mm256_srai_epi32::<16>(_mm256_add_epi32(_mm256_madd_epi16(v, k), round));
        let both = _mm256_packs_epi32(part(_mm256_unpacklo_epi16(cb, cr)), part(_mm256_unpackhi_epi16(cb, cr)));
        let g = _mm256_add_epi16(_mm256_sub_epi16(y, cr), both);
        woven([narrow(r), narrow(g), narrow(b)], o.as_flattened_mut().try_into().unwrap());
        done += 16;
    }
    done
}
