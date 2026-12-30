//! Resizing: each new pixel is the weighted mean of the old ones around its place.

use super::Picture;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Triangle,
    Lanczos3,
}

impl Filter {
    /// How far it reaches.
    fn support(self) -> f32 {
        match self {
            Filter::Triangle => 1.0,
            Filter::Lanczos3 => 3.0,
        }
    }

    fn weight(self, x: f32) -> f32 {
        let sinc = |t: f32| {
            let a = t * std::f32::consts::PI;
            if t == 0.0 { 1.0 } else { a.sin() / a }
        };
        match self {
            Filter::Triangle => (1.0 - x.abs()).max(0.0),
            Filter::Lanczos3 if x.abs() < 3.0 => sinc(x) * sinc(x / 3.0),
            Filter::Lanczos3 => 0.0,
        }
    }

    /// For each of `to` places the first of the `from` old ones that counts, and the weights
    /// from it on.
    fn weights(self, from: u32, to: u32) -> Vec<(usize, Vec<f32>)> {
        let ratio = from as f32 / to as f32;
        let wide = ratio.max(1.0);
        let reach = self.support() * wide;
        (0..to)
            .map(|i| {
                let mid = (i as f32 + 0.5) * ratio;
                let first = ((mid - reach).floor() as i64).clamp(0, i64::from(from) - 1);
                let end = ((mid + reach).ceil() as i64).clamp(first + 1, i64::from(from));
                let mid = mid - 0.5;
                let mut w: Vec<f32> = (first..end).map(|k| self.weight((k as f32 - mid) / wide)).collect();
                let sum: f32 = w.iter().fold(0.0, |a, b| a + b);
                w.iter_mut().for_each(|w| *w /= sum);
                (first as usize, w)
            })
            .collect()
    }
}

pub fn resize(p: &Picture, width: u32, height: u32, filter: Filter) -> Picture {
    if (width, height) == (p.width, p.height) || p.data.is_empty() || width == 0 || height == 0 {
        assert!(!p.data.is_empty() || width == 0 || height == 0, "nothing to resize");
        return if width == 0 || height == 0 { Picture { width, height, channels: p.channels, data: Vec::new() } } else { p.clone() };
    }
    let across = filter.weights(p.width, width);
    let down = filter.weights(p.height, height);
    let data = match p.channels {
        1 => run::<1>(p, &across, &down),
        2 => run::<2>(p, &across, &down),
        3 => run::<3>(p, &across, &down),
        _ => run::<4>(p, &across, &down),
    };
    Picture { width, height, channels: p.channels, data }
}

fn run<const N: usize>(p: &Picture, across: &[(usize, Vec<f32>)], down: &[(usize, Vec<f32>)]) -> Vec<u8> {
    let stride = p.width as usize * N;
    let mut out = vec![0; across.len() * down.len() * N];
    let mut row = vec![0f32; stride];
    for ((first, w), out) in down.iter().zip(out.chunks_exact_mut(across.len() * N)) {
        row.fill(0.0);
        for (src, w) in p.data[first * stride..].chunks_exact(stride).zip(w) {
            row.iter_mut().zip(src).for_each(|(a, b)| *a += f32::from(*b) * w);
        }
        for ((first, w), out) in across.iter().zip(out.as_chunks_mut::<N>().0) {
            let mut sum = [0f32; N];
            for (px, w) in row.as_chunks::<N>().0[*first..].iter().zip(w) {
                sum.iter_mut().zip(px).for_each(|(a, b)| *a += b * w);
            }
            *out = sum.map(nearest);
        }
    }
    out
}

/// Rounded, halves up.
fn nearest(v: f32) -> u8 {
    let v = v.clamp(0.0, 255.0);
    let whole = v as i32;
    (whole + (v - whole as f32 >= 0.5) as i32) as u8
}

/// Smaller or the same: each old pixel counts into one new one.
pub fn averaged(p: &Picture, width: u32, height: u32) -> Picture {
    let parts = |from: u32, to: u32| -> Vec<Range<usize>> {
        let k = from as f32 / to as f32;
        let at = |i: u32| ((i as f32 * k).ceil() as usize).min(from as usize);
        (0..to).map(|i| at(i).min(from as usize - 1)..at(i + 1).max(at(i) + 1).min(from as usize)).collect()
    };
    let (across, down) = (parts(p.width, width), parts(p.height, height));
    let (n, stride) = (p.channels, p.width as usize * p.channels);
    let mut data = Vec::with_capacity(across.len() * down.len() * n);
    let mut sums = vec![0u32; across.len() * n];
    for ys in &down {
        sums.fill(0);
        for row in p.data[ys.start * stride..ys.end * stride].chunks_exact(stride) {
            for (xs, sum) in across.iter().zip(sums.chunks_exact_mut(n)) {
                for px in row[xs.start * n..xs.end * n].chunks_exact(n) {
                    sum.iter_mut().zip(px).for_each(|(s, v)| *s += u32::from(*v));
                }
            }
        }
        for (xs, sum) in across.iter().zip(sums.chunks_exact(n)) {
            let k = (xs.len() * ys.len()) as u32;
            data.extend(sum.iter().map(|s| ((s + k / 2) / k) as u8));
        }
    }
    Picture { width, height, channels: n, data }
}
