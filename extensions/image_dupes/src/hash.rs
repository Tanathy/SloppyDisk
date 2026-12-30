//! A picture's fingerprint: 256 bits that hardly change with its size, compression,
//! colours, or a small change on it. Grey, averaged to 64x64, then a cosine transform; each
//! bit says whether one of the 16x16 lowest frequencies (the constant ones left out) is
//! above their median.

use crate::turn::Turn;
use sc_base::image::Picture;
use std::sync::OnceLock;

pub type Hash = [u64; 4];

const SIDE: usize = 64;
const KEPT: usize = 16;

/// The frequencies the bits come from; the hashes of the turned picture come from them too.
pub struct Spectrum([[f32; KEPT]; KEPT]);

/// The grey picture as area averages, `SIDE` x `SIDE`.
fn averages(img: &Picture) -> Vec<f32> {
    let g = img.to_grey();
    let (w, h) = (g.width() as usize, g.height() as usize);
    // The pixels under each cell of `n` and how much of each: the same from both ends, so
    // a mirrored picture has the mirrored averages.
    let cells = |n: usize| -> Vec<(usize, Vec<f32>)> {
        let k = n as f32 / SIDE as f32;
        (0..SIDE)
            .map(|i| {
                let (from, to) = (i as f32 * k, (i + 1) as f32 * k);
                let (first, last) = (from as usize, (to.ceil() as usize).min(n));
                (first, (first..last).map(|p| (to.min((p + 1) as f32) - from.max(p as f32)).max(0.0) / k).collect())
            })
            .collect()
    };
    let (across, down) = (cells(w), cells(h));
    let rows: Vec<[f32; SIDE]> = g.data().chunks_exact(w).map(|r| std::array::from_fn(|i| r[across[i].0..].iter().zip(&across[i].1).map(|(&p, k)| f32::from(p) * k).sum())).collect();
    down.iter().flat_map(|(first, ks)| std::array::from_fn::<f32, SIDE, _>(|x| rows[*first..].iter().zip(ks).map(|(r, k)| r[x] * k).sum())).collect()
}

pub fn spectrum(img: &Picture) -> Spectrum {
    static WAVES: OnceLock<Vec<[f32; SIDE]>> = OnceLock::new();
    let waves = WAVES.get_or_init(|| (1..=KEPT).map(|k| std::array::from_fn(|i| ((i as f32 + 0.5) * k as f32 * std::f32::consts::PI / SIDE as f32).cos())).collect());
    let px = averages(img);
    // Rows first, then the columns of the result.
    let rows: Vec<[f32; KEPT]> = px.as_chunks::<SIDE>().0.iter().map(|r| std::array::from_fn(|k| r.iter().zip(&waves[k]).map(|(a, b)| a * b).sum())).collect();
    Spectrum(std::array::from_fn(|v| std::array::from_fn(|u| rows.iter().zip(&waves[v]).map(|(r, w)| r[u] * w).sum())))
}

impl Spectrum {
    /// The hash of the picture after `t`: turning only swaps frequencies and flips the sign
    /// of the odd ones.
    pub fn hash(&self, t: Turn) -> Hash {
        let back = t.inverse();
        // Where the axes of the turned picture point in the original.
        let ((ox, oy), (ax, ay), (bx, by)) = (back.point((0.0, 0.0)), back.point((1.0, 0.0)), back.point((0.0, 1.0)));
        let swapped = ax == ox;
        let (flip_u, flip_v) = if swapped { (ay < oy, bx < ox) } else { (ax < ox, by < oy) };
        // Index 0 is frequency 1: the odd frequencies are the even indices.
        let sign = |i: usize, flip: bool| if flip && i.is_multiple_of(2) { -1.0 } else { 1.0 };
        let c: Vec<f32> = (0..KEPT * KEPT)
            .map(|i| {
                let (v, u) = (i / KEPT, i % KEPT);
                let x = if swapped { self.0[u][v] } else { self.0[v][u] };
                x * sign(u, flip_u) * sign(v, flip_v)
            })
            .collect();
        let mut sorted = c.clone();
        sorted.sort_by(f32::total_cmp);
        let median = (sorted[c.len() / 2 - 1] + sorted[c.len() / 2]) / 2.0;
        let mut h = [0; 4];
        for (i, x) in c.iter().enumerate() {
            h[i / 64] |= u64::from(*x > median) << (i % 64);
        }
        h
    }
}

/// Differing bits, 0..=256.
pub fn distance(a: &Hash, b: &Hash) -> u32 {
    a.iter().zip(b).map(|(a, b)| (a ^ b).count_ones()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::tests::{jpeg, noisy, scene};

    #[test]
    fn a_turned_picture_has_the_turned_hash() {
        let img = noisy(&scene(300, 200), 60);
        let s = spectrum(&img);
        for t in Turn::all() {
            let d = distance(&s.hash(t), &spectrum(&t.image(img.clone())).hash(Turn::NONE));
            assert!(d <= 2, "{t:?}: {d}");
        }
    }

    #[test]
    fn copies_are_near_and_others_far() {
        let base = noisy(&scene(1200, 900), 60);
        let h = |i: &Picture| spectrum(i).hash(Turn::NONE);
        let a = h(&base.clone());
        let small = base.fitted(300, 300, sc_base::image::Filter::Triangle);
        assert!(distance(&a, &h(&small)) <= 31);
        assert!(distance(&a, &h(&jpeg(&base, 30))) <= 31);
        let other = Picture::from_fn(400, 300, |x, y| [((x / 23 + y / 31) % 3 * 90) as u8, (x * y % 200) as u8, 40]);
        assert!(distance(&a, &h(&other)) > crate::scan::CANDIDATE);
    }
}
