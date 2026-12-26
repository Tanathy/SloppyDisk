//! Telling copies from look-alikes. Two stages:
//! 1. a 64-bit difference hash (9x8 grey) groups candidates; it ignores size,
//!    re-compression and noise;
//! 2. each candidate is compared with the image kept, block by block, on a small
//!    blurred, brightness/contrast-matched version. A pixel differs by how far it is
//!    from the closest pixel around the same place in the other picture, both ways:
//!    a slightly shifted or resized copy matches, a line drawn on one of them does not.
//!    Noise raises every block a little; something added (a collar, a caption) raises
//!    a few neighbouring blocks far above that floor.

use image::imageops::FilterType;
use image::{DynamicImage, GrayImage, RgbImage};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// A block of the compared version, in its pixels.
const BLOCK: usize = 8;
/// A block's difference is the mean of this many of its most differing pixels: a thin
/// line through it counts in full.
const TOP: usize = BLOCK * BLOCK / 4;
/// A pixel this close to the one at its own place needs no search around it.
const CLOSE: f32 = 3.0;

/// Side of the compared version for a picture's longer side: (longer side, compared side),
/// in between by a straight line. Small enough to average noise away, large enough to
/// keep the thin lines of a large picture.
const SIDES: [(f32, f32); 9] = [(256.0, 128.0), (512.0, 256.0), (1024.0, 512.0), (1400.0, 1024.0), (2000.0, 1024.0), (3000.0, 1500.0), (4000.0, 1500.0), (6000.0, 1800.0), (8000.0, 2500.0)];

pub fn side_for(longer: u32) -> usize {
    let l = longer as f32;
    let s = match SIDES.iter().position(|&(from, _)| l <= from) {
        Some(0) => SIDES[0].1,
        Some(i) => {
            let ((l0, s0), (l1, s1)) = (SIDES[i - 1], SIDES[i]);
            s0 + (s1 - s0) * (l - l0) / (l1 - l0)
        }
        None => SIDES[SIDES.len() - 1].1,
    };
    // Whole blocks.
    s as usize / BLOCK * BLOCK
}

/// A block differs above this mean difference (0..255 per channel)...
const ABS_LIMIT: f32 = 16.0;
/// ...and above this many times the image's typical (median) block difference.
const NOISE_FACTOR: f32 = 3.0;
/// One differing block alone counts only when it is this strong.
const STRONG: f32 = 40.0;
/// Below this largest block difference the pictures are identical.
const SAME: f32 = 4.0;
/// More differing blocks than this share: another picture, not a variant.
const OTHER: f32 = 0.35;
/// A typical (median) block differing this much is no noise: another picture.
const OTHER_MEDIAN: f32 = 14.0;

pub fn dhash(img: &DynamicImage) -> u64 {
    let g = img.resize_exact(9, 8, FilterType::Triangle).to_luma8();
    let mut h = 0u64;
    for y in 0..8 {
        for x in 0..8 {
            h = (h << 1) | (g.get_pixel(x, y)[0] > g.get_pixel(x + 1, y)[0]) as u64;
        }
    }
    h
}

pub fn distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// The compared version: `n` x `n`, colour, box-blurred, as floats.
pub struct Probe {
    n: usize,
    px: Vec<[f32; 3]>,
}

pub fn probe(img: &DynamicImage) -> Probe {
    probe_at(img, side_for(img.width().max(img.height())))
}

fn probe_at(img: &DynamicImage, n: usize) -> Probe {
    let small: RgbImage = img.resize_exact(n as u32, n as u32, FilterType::Triangle).to_rgb8();
    let at = |x: usize, y: usize| small.get_pixel(x as u32, y as u32).0;
    let mut v = vec![[0f32; 3]; n * n];
    for y in 0..n {
        for x in 0..n {
            let mut s = [0f32; 3];
            let mut k = 0.0;
            for yy in y.saturating_sub(1)..(y + 2).min(n) {
                for xx in x.saturating_sub(1)..(x + 2).min(n) {
                    let p = at(xx, yy);
                    for c in 0..3 {
                        s[c] += p[c] as f32;
                    }
                    k += 1.0;
                }
            }
            v[y * n + x] = s.map(|t| t / k);
        }
    }
    Probe { n, px: v }
}

impl Probe {
    /// The same picture at a smaller side (area averages), to compare with a smaller one.
    fn shrunk(&self, n: usize) -> Probe {
        let from = self.n;
        let mut px = vec![[0f32; 3]; n * n];
        for y in 0..n {
            let (y0, y1) = (y * from / n, ((y + 1) * from / n).max(y * from / n + 1));
            for x in 0..n {
                let (x0, x1) = (x * from / n, ((x + 1) * from / n).max(x * from / n + 1));
                let mut s = [0f32; 3];
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let p = self.px[yy * from + xx];
                        for c in 0..3 {
                            s[c] += p[c];
                        }
                    }
                }
                let k = ((y1 - y0) * (x1 - x0)) as f32;
                px[y * n + x] = s.map(|t| t / k);
            }
        }
        Probe { n, px }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// The same picture (maybe another size or format).
    Same,
    /// The same content with visible loss: noise, compression, blur.
    Worse,
    /// Looks alike but something is different; each changed region in 0..1 coordinates
    /// (left, top, right, bottom).
    Differs(Vec<[f32; 4]>),
    /// A cut-out of the image kept: the part of it this one shows (0..1).
    Crop([f32; 4]),
}

/// Crop search: grey versions at three widths (a pyramid).
pub struct Shape {
    levels: [GrayImage; 3],
    /// Height / width.
    aspect: f32,
    /// The coarse pass runs for every pair: its templates (as a part) and running
    /// sums (as a whole) are made once per picture.
    coarse: Vec<Tmpl>,
    sums: Integral,
}

/// The picture at the coarsest level, shrunk to a share `f` of a whole's width.
struct Tmpl {
    f: f32,
    w: usize,
    h: usize,
    /// Mean removed: the correlation needs only Σ a·t.
    px: Vec<f32>,
    /// sqrt(Σ t²) of the mean-free pixels.
    norm: f32,
}

/// Summed-area tables of the coarsest level: (w+1) × (h+1).
struct Integral {
    w: usize,
    h: usize,
    px: Vec<f32>,
    s: Vec<f64>,
    sq: Vec<f64>,
}

impl Integral {
    fn new(img: &GrayImage) -> Self {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let px: Vec<f32> = img.as_raw().iter().map(|&v| v as f32).collect();
        let (mut s, mut sq) = (vec![0f64; (w + 1) * (h + 1)], vec![0f64; (w + 1) * (h + 1)]);
        for y in 0..h {
            let (mut rs, mut rq) = (0f64, 0f64);
            for x in 0..w {
                let v = px[y * w + x] as f64;
                rs += v;
                rq += v * v;
                s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + rs;
                sq[(y + 1) * (w + 1) + x + 1] = sq[y * (w + 1) + x + 1] + rq;
            }
        }
        Integral { w, h, px, s, sq }
    }

    fn rect(t: &[f64], stride: usize, x: usize, y: usize, w: usize, h: usize) -> f64 {
        t[(y + h) * stride + x + w] - t[y * stride + x + w] - t[(y + h) * stride + x] + t[y * stride + x]
    }
}

/// Part width / whole width tried in the coarse pass; the finer levels refine it.
const COARSE_STEPS: usize = 14;

fn coarse_templates(lv0: &GrayImage, aspect: f32) -> Vec<Tmpl> {
    (0..COARSE_STEPS)
        .filter_map(|i| {
            let f = 0.30 + i as f32 * 0.05;
            let w = (WIDTHS[0] as f32 * f).round() as u32;
            let h = (w as f32 * aspect).round() as u32;
            if w < 6 || h < 4 {
                return None;
            }
            let t = image::imageops::resize(lv0, w, h, FilterType::Triangle);
            let mut px: Vec<f32> = t.as_raw().iter().map(|&v| v as f32).collect();
            let m = px.iter().sum::<f32>() / px.len() as f32;
            px.iter_mut().for_each(|v| *v -= m);
            let norm = px.iter().map(|v| v * v).sum::<f32>().sqrt();
            (norm >= 1.0).then_some(Tmpl { f, w: w as usize, h: h as usize, px, norm })
        })
        .collect()
}

/// The coarse pass: best (score, scale, x, y) of `part`'s templates anywhere in `whole`.
fn coarse(whole: &Integral, part: &[Tmpl]) -> Option<(f32, f32, u32, u32)> {
    let stride = whole.w + 1;
    let mut best: Option<(f32, f32, u32, u32)> = None;
    for t in part {
        if t.w > whole.w || t.h > whole.h {
            continue;
        }
        let n = (t.w * t.h) as f64;
        for y in 0..=whole.h - t.h {
            for x in 0..=whole.w - t.w {
                let sa = Integral::rect(&whole.s, stride, x, y, t.w, t.h);
                let va = Integral::rect(&whole.sq, stride, x, y, t.w, t.h) - sa * sa / n;
                if va < 1.0 {
                    continue;
                }
                let mut sab = 0f32;
                for ty in 0..t.h {
                    let row = &whole.px[(y + ty) * whole.w + x..][..t.w];
                    sab += row.iter().zip(&t.px[ty * t.w..][..t.w]).map(|(a, b)| a * b).sum::<f32>();
                }
                let sc = sab / (va.sqrt() as f32 * t.norm);
                if best.is_none_or(|b| sc > b.0) {
                    best = Some((sc, t.f, x as u32, y as u32));
                }
            }
        }
    }
    best
}

const WIDTHS: [u32; 3] = [16, 32, 96];
/// Correlation a placement needs at each level to be looked at closer; the last one calls it a crop.
const MIN_SCORE: [f32; 3] = [0.75, 0.85, 0.92];

pub fn shape(img: &DynamicImage) -> Shape {
    let (w, h) = (img.width().max(1), img.height().max(1));
    let aspect = h as f32 / w as f32;
    let grey = |side: u32| img.resize_exact(side, ((side as f32 * aspect).round() as u32).max(1), FilterType::Triangle).to_luma8();
    let levels = WIDTHS.map(grey);
    let coarse = coarse_templates(&levels[0], aspect);
    let sums = Integral::new(&levels[0]);
    Shape { levels, aspect, coarse, sums }
}

/// Normalized cross-correlation of `t` placed at (x, y) in `img`: 1 = same pattern,
/// whatever the brightness and contrast.
fn ncc(img: &GrayImage, t: &GrayImage, x: u32, y: u32) -> f32 {
    let n = (t.width() * t.height()) as f32;
    let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0f32, 0f32, 0f32, 0f32, 0f32);
    for ty in 0..t.height() {
        for tx in 0..t.width() {
            let a = img.get_pixel(x + tx, y + ty)[0] as f32;
            let b = t.get_pixel(tx, ty)[0] as f32;
            sa += a;
            sb += b;
            saa += a * a;
            sbb += b * b;
            sab += a * b;
        }
    }
    let va = saa - sa * sa / n;
    let vb = sbb - sb * sb / n;
    if va < 1.0 || vb < 1.0 {
        return 0.0;
    }
    (sab - sa * sb / n) / (va * vb).sqrt()
}

/// Best placement of `part` in `whole` at pyramid level `lv`: scales `fs` (part width /
/// whole width), positions within `near` px of `around`.
/// (score, scale, x, y) in that level's pixels.
fn search(whole: &Shape, part: &Shape, lv: usize, fs: &[f32], around: (f32, f32), near: i64) -> Option<(f32, f32, u32, u32)> {
    let img = &whole.levels[lv];
    let src = &part.levels[lv];
    let mut best: Option<(f32, f32, u32, u32)> = None;
    for &f in fs {
        let tw = (WIDTHS[lv] as f32 * f).round() as u32;
        let th = (tw as f32 * part.aspect).round() as u32;
        if tw < 6 || th < 4 || tw > img.width() || th > img.height() {
            continue;
        }
        let t = image::imageops::resize(src, tw, th, FilterType::Triangle);
        let (ax, ay) = (around.0 as i64, around.1 as i64);
        let (xs, ys) = ((ax - near)..=(ax + near), (ay - near)..=(ay + near));
        for y in ys {
            for x in xs.clone() {
                if x < 0 || y < 0 || x as u32 + tw > img.width() || y as u32 + th > img.height() {
                    continue;
                }
                let sc = ncc(img, &t, x as u32, y as u32);
                if best.is_none_or(|b| sc > b.0) {
                    best = Some((sc, f, x as u32, y as u32));
                }
            }
        }
    }
    best
}

/// Is `part` a cut-out of `whole`? The region of `whole` it shows (0..1). Sizes from
/// 30 % to 95 % of the width; each pyramid level refines the one before.
pub fn crop_of(whole: &Shape, part: &Shape) -> Option<[f32; 4]> {
    let (mut s, mut f, mut x, mut y) = coarse(&whole.sums, &part.coarse)?;
    for lv in 0..3 {
        if lv > 0 {
            let k = WIDTHS[lv] as f32 / WIDTHS[lv - 1] as f32;
            let fs: Vec<f32> = [-0.04, -0.02, 0.0, 0.02, 0.04].iter().map(|d| f + d).collect();
            (s, f, x, y) = search(whole, part, lv, &fs, (x as f32 * k, y as f32 * k), k.ceil() as i64 + 1)?;
        }
        if s < MIN_SCORE[lv] {
            return None;
        }
    }
    let img = &whole.levels[2];
    let tw = (WIDTHS[2] as f32 * f).round() as u32;
    let th = (tw as f32 * part.aspect).round() as u32;
    let (w, h) = (img.width() as f32, img.height() as f32);
    Some([x as f32 / w, y as f32 / h, (x + tw) as f32 / w, (y + th) as f32 / h])
}

/// A picture's channels apart: a stretch of a row is compared eight pixels at once.
type Planes = [Vec<f32>; 3];

fn planes(px: &[[f32; 3]]) -> Planes {
    std::array::from_fn(|c| px.iter().map(|p| p[c]).collect())
}

/// How far `p` is from the closest pixel of a picture (`n` wide) within `shift` of (x, y).
/// `planes` are made of `px` when first needed.
fn closest(p: [f32; 3], px: &[[f32; 3]], planes_of: &OnceLock<Planes>, n: usize, shift: usize, (x, y): (usize, usize)) -> f32 {
    let sum = |a: f32, b: f32, c: f32| (p[0] - a).abs() + (p[1] - b).abs() + (p[2] - c).abs();
    let q = px[y * n + x];
    let mut best = sum(q[0], q[1], q[2]) / 3.0;
    if best < CLOSE {
        return best;
    }
    let planes = planes_of.get_or_init(|| planes(px));
    let (x0, x1) = (x.saturating_sub(shift), (x + shift + 1).min(n));
    for yy in y.saturating_sub(shift)..(y + shift + 1).min(n) {
        let [a, b, c] = [0, 1, 2].map(|k| planes[k][yy * n + x0..yy * n + x1].as_chunks::<8>());
        let mut least = [f32::MAX; 8];
        for ((a, b), c) in a.0.iter().zip(b.0).zip(c.0) {
            for i in 0..8 {
                let d = sum(a[i], b[i], c[i]);
                least[i] = if d < least[i] { d } else { least[i] };
            }
        }
        for ((a, b), c) in a.1.iter().zip(b.1).zip(c.1) {
            least[0] = least[0].min(sum(*a, *b, *c));
        }
        best = best.min(least.into_iter().fold(f32::MAX, f32::min) / 3.0);
        if best < CLOSE {
            break;
        }
    }
    best
}

/// `b` compared with `a` (the image kept) on `threads`; None: not the same picture at all.
pub fn verdict(a: &Probe, b: &Probe, threads: usize) -> Option<Verdict> {
    // At the smaller one's side: a picture has no finer detail than its own.
    let n = a.n.min(b.n);
    let (sa, sb);
    let a = if a.n > n {
        sa = a.shrunk(n);
        &sa
    } else {
        a
    };
    let b = if b.n > n {
        sb = b.shrunk(n);
        &sb
    } else {
        b
    };
    let (a, b) = (&a.px, &b.px);
    // b's channels matched to a's mean and spread: a lighter or contrastier copy is no change.
    let mut bb = b.clone();
    for c in 0..3 {
        let stats = |v: &[[f32; 3]]| {
            let m = v.iter().map(|p| p[c]).sum::<f32>() / v.len() as f32;
            let s = (v.iter().map(|p| (p[c] - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt();
            (m, s)
        };
        let ((ma, sa), (mb, sb)) = (stats(a), stats(b));
        let k = if sb > 1.0 { sa / sb } else { 1.0 };
        for p in bb.iter_mut() {
            p[c] = (p[c] - mb) * k + ma;
        }
    }
    // Blocks per side, and how far around its place a pixel is matched (a share of the side).
    let (grid, shift) = (n / BLOCK, (n / 128).max(1));
    let (pa, pb) = (OnceLock::new(), OnceLock::new());
    let mut blocks = vec![0f32; grid * grid];
    // With this many blocks over OTHER_MEDIAN the median is over it too: another picture.
    let (over, most) = (AtomicUsize::new(0), blocks.len() - blocks.len() / 2);
    let rows = Mutex::new(blocks.chunks_mut(grid).enumerate());
    let work = || loop {
        let Some((by, row)) = rows.lock().unwrap_or_else(|e| e.into_inner()).next() else { break };
        for (bx, block) in row.iter_mut().enumerate() {
            if over.load(Ordering::Relaxed) >= most {
                return;
            }
            let mut px: [f32; BLOCK * BLOCK] = std::array::from_fn(|i| {
                let at @ (x, y) = (bx * BLOCK + i % BLOCK, by * BLOCK + i / BLOCK);
                // Both ways: what only one of the two has finds no match in the other.
                closest(a[y * n + x], &bb, &pb, n, shift, at).max(closest(bb[y * n + x], a, &pa, n, shift, at))
            });
            px.sort_by(|p, q| q.total_cmp(p));
            *block = px[..TOP].iter().sum::<f32>() / TOP as f32;
            if *block > OTHER_MEDIAN {
                over.fetch_add(1, Ordering::Relaxed);
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads {
            s.spawn(work);
        }
        work();
    });
    if over.into_inner() >= most {
        return None;
    }
    let mut sorted = blocks.clone();
    sorted.sort_by(f32::total_cmp);
    let (median, max) = (sorted[sorted.len() / 2], sorted[sorted.len() - 1]);
    if max < SAME {
        return Some(Verdict::Same);
    }
    let limit = ABS_LIMIT.max(median * NOISE_FACTOR);
    let hot: Vec<usize> = (0..blocks.len()).filter(|&i| blocks[i] > limit).collect();
    // A lone differing block is a speck of noise unless it is strong; neighbours make it real.
    let reach = reach(grid);
    let near = |i: usize, j: usize| i != j && (i % grid).abs_diff(j % grid) <= reach && (i / grid).abs_diff(j / grid) <= reach;
    let real: Vec<usize> = hot.iter().copied().filter(|&i| blocks[i] > STRONG || hot.iter().any(|&j| near(i, j))).collect();
    if real.is_empty() {
        return Some(Verdict::Worse);
    }
    if real.len() as f32 > OTHER * blocks.len() as f32 {
        return None;
    }
    Some(Verdict::Differs(regions(&real, grid)))
}

/// How many blocks apart two differing blocks still belong together: the same share of
/// the picture at every compared size (the letters of a caption are one region).
fn reach(grid: usize) -> usize {
    ((grid + 12) / 24).max(1)
}

/// The differing blocks as separate regions: blocks within reach of each other are one,
/// each with its bounding box in 0..1.
fn regions(blocks: &[usize], grid: usize) -> Vec<[f32; 4]> {
    let mut left: Vec<usize> = blocks.to_vec();
    let mut out = Vec::new();
    while let Some(first) = left.pop() {
        let (mut x0, mut x1, mut y0, mut y1) = (first % grid, first % grid, first / grid, first / grid);
        let mut todo = vec![first];
        while let Some(i) = todo.pop() {
            let (x, y) = (i % grid, i / grid);
            (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
            let (touching, rest): (Vec<usize>, Vec<usize>) = left.iter().partition(|&&j| (j % grid).abs_diff(x) <= reach(grid) && (j / grid).abs_diff(y) <= reach(grid));
            todo.extend(touching);
            left = rest;
        }
        let g = grid as f32;
        out.push([x0 as f32 / g, y0 as f32 / g, (x1 + 1) as f32 / g, (y1 + 1) as f32 / g]);
    }
    // Top to bottom, left to right: a stable order.
    out.sort_by(|a, b| a[1].total_cmp(&b[1]).then(a[0].total_cmp(&b[0])));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    /// A "photo": soft gradients and a few shapes, so it has structure everywhere.
    fn scene(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let disc = ((fx - 0.5).powi(2) + (fy - 0.45).powi(2)).sqrt() < 0.25;
            let r = (fx * 180.0 + 40.0) as u8;
            let g = (fy * 160.0 + 50.0) as u8;
            let b = if disc { 210 } else { ((fx * fy) * 120.0) as u8 + 30 };
            Rgb([if disc { 230 } else { r }, if disc { 190 } else { g }, b])
        })
    }

    /// Deterministic noise of +-amp per channel.
    fn noisy(img: &RgbImage, amp: i32) -> RgbImage {
        let mut s: u32 = 12345;
        let mut out = img.clone();
        for p in out.pixels_mut() {
            for c in &mut p.0 {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                let d = ((s >> 16) % (2 * amp as u32 + 1)) as i32 - amp;
                *c = (*c as i32 + d).clamp(0, 255) as u8;
            }
        }
        out
    }

    fn jpeg(img: &RgbImage, q: u8) -> DynamicImage {
        let mut buf = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, q).encode_image(img).unwrap();
        image::load_from_memory(&buf).unwrap()
    }

    /// A dark band across the disc's lower part: the "collar".
    fn collar(img: &RgbImage) -> RgbImage {
        let mut out = img.clone();
        let (w, h) = out.dimensions();
        for y in (h as f32 * 0.62) as u32..(h as f32 * 0.68) as u32 {
            for x in (w as f32 * 0.38) as u32..(w as f32 * 0.62) as u32 {
                out.put_pixel(x, y, Rgb([150, 20, 30]));
            }
        }
        out
    }

    #[test]
    fn crops_are_found_noise_or_not() {
        let base = scene(1200, 900);
        let whole = shape(&DynamicImage::ImageRgb8(base.clone()));
        // The middle-left part, saved smaller and noisy.
        let cut = image::imageops::crop_imm(&base, 240, 180, 600, 450).to_image();
        let cut = image::imageops::resize(&cut, 400, 300, FilterType::Lanczos3);
        for (name, img) in [("crop", DynamicImage::ImageRgb8(cut.clone())), ("noisy crop", jpeg(&noisy(&cut, 20), 60))] {
            let r = crop_of(&whole, &shape(&img)).unwrap_or_else(|| panic!("{name} not found"));
            let want = [0.2, 0.2, 0.7, 0.7];
            assert!(r.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.06), "{name}: region {r:?}");
        }
        // Another picture is no crop of it.
        let other = DynamicImage::ImageRgb8(RgbImage::from_fn(400, 300, |x, y| Rgb([((x * 7 + y * 3) % 256) as u8, ((x * y) % 256) as u8, (y % 256) as u8])));
        assert!(crop_of(&whole, &shape(&other)).is_none());
    }

    /// The closest pixel is the one a plain look at every pixel around finds, bit for bit.
    #[test]
    fn closest_is_the_plain_search() {
        const N: usize = 40;
        let px = |amp| noisy(&scene(N as u32, N as u32), amp).pixels().map(|p| p.0.map(|v| v as f32 / 3.0)).collect::<Vec<_>>();
        let (a, b) = (px(90), px(120));
        let far = |p: [f32; 3], q: [f32; 3]| (0..3).map(|c| (p[c] - q[c]).abs()).sum::<f32>() / 3.0;
        let made = OnceLock::new();
        for shift in [1, 4, 11] {
            for y in 0..N {
                for x in 0..N {
                    let p = a[y * N + x];
                    let mut best = far(p, b[y * N + x]);
                    for yy in y.saturating_sub(shift)..(y + shift + 1).min(N) {
                        if best < CLOSE {
                            break;
                        }
                        for xx in x.saturating_sub(shift)..(x + shift + 1).min(N) {
                            best = best.min(far(p, b[yy * N + xx]));
                        }
                    }
                    assert_eq!(closest(p, &b, &made, N, shift, (x, y)), best, "{x} {y} within {shift}");
                }
            }
        }
    }

    #[test]
    fn copies_and_look_alikes() {
        let base = scene(1200, 900);
        let a = DynamicImage::ImageRgb8(base.clone());
        let pa = probe(&a);
        let resized = DynamicImage::ImageRgb8(image::imageops::resize(&base, 600, 450, FilterType::Lanczos3));
        let noisy_jpeg = jpeg(&noisy(&base, 25), 55);
        let brighter = DynamicImage::ImageRgb8(RgbImage::from_fn(1200, 900, |x, y| Rgb(base.get_pixel(x, y).0.map(|v| v.saturating_add(20)))));
        let with_collar = DynamicImage::ImageRgb8(collar(&base));
        let collar_noisy = jpeg(&noisy(&collar(&base), 25), 55);
        for (name, img) in [("resized", &resized), ("noisy jpeg", &noisy_jpeg), ("brighter", &brighter), ("collar", &with_collar), ("collar noisy", &collar_noisy)] {
            assert!(distance(dhash(&a), dhash(img)) <= 10, "{name}: one group by the hash ({})", distance(dhash(&a), dhash(img)));
        }
        assert!(matches!(verdict(&pa, &probe(&resized), 2), Some(Verdict::Same | Verdict::Worse)), "resized");
        assert_eq!(verdict(&pa, &probe(&a), 2), Some(Verdict::Same));
        assert!(matches!(verdict(&pa, &probe(&noisy_jpeg), 2), Some(Verdict::Worse | Verdict::Same)), "noise is no difference: {:?}", verdict(&pa, &probe(&noisy_jpeg), 2));
        assert!(matches!(verdict(&pa, &probe(&brighter), 2), Some(Verdict::Same | Verdict::Worse)), "brightness is no difference");
        let other = DynamicImage::ImageRgb8(RgbImage::from_fn(1200, 900, |x, y| Rgb([((x / 40 + y / 30) % 2 * 200) as u8, (x % 256) as u8, 90])));
        assert_eq!(verdict(&pa, &probe(&other), 2), None, "another picture is no variant");
        // Thin lines drawn on a slightly shifted copy, far apart: each is its own region.
        let mut drawn = RgbImage::from_fn(1200, 900, |x, y| *base.get_pixel((x + 3).min(1199), y));
        for i in 0..90 {
            for t in 0..4 {
                drawn.put_pixel(150 + i, 120 + i / 3 + t, Rgb([255, 255, 255]));
                drawn.put_pixel(950 + i, 700 - i / 3 + t, Rgb([255, 255, 255]));
            }
        }
        let Some(Verdict::Differs(lines)) = verdict(&pa, &probe(&DynamicImage::ImageRgb8(drawn)), 2) else { panic!("thin lines are a difference") };
        assert_eq!(lines.len(), 2, "two regions: {lines:?}");
        assert!(lines[0][0] < 0.25 && lines[0][3] < 0.3 && lines[1][0] > 0.7 && lines[1][1] > 0.6, "{lines:?}");
        for (name, img) in [("collar", &with_collar), ("collar noisy", &collar_noisy)] {
            let Some(Verdict::Differs(all)) = verdict(&pa, &probe(img), 2) else { panic!("{name}: the collar is a difference: {:?}", verdict(&pa, &probe(img), 2)) };
            assert_eq!(all.len(), 1, "{name}: one region: {all:?}");
            let r = all[0];
            assert!(r[1] <= 0.625 && r[3] >= 0.68 - 1.0 / 16.0 && r[0] <= 0.38 && r[2] >= 0.62, "{name}: region {r:?}");
        }
    }
}
