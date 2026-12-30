//! Telling copies from look-alikes. `hash` finds the candidates; here two of them are
//! compared block by block, on a small blurred, brightness/contrast-matched version. A
//! pixel differs by how far it is from the closest pixel around the same place in the other
//! picture, both ways: a slightly shifted or resized copy matches, a line drawn on one of
//! them does not. Noise raises every block a little; something added (a collar, a caption)
//! raises a few neighbouring blocks far above that floor.
//!
//! Every match has a score, 0..1: copies from `COPY` up, by how little noise they have;
//! look-alikes below it, by how little of them differs.

use crate::turn::Turn;
use sc_base::image::{Filter, Picture};
use std::collections::HashMap;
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
/// More differing blocks than this share of those that show something: another picture, not
/// a variant.
const OTHER: f32 = 0.35;
/// A copy's contrast is changed no more than this many times: a dark picture brought up to a
/// bright one is only noise.
const CONTRAST: f32 = 2.0;
/// A block shows something when a pixel of it is this far from the ground, the commonest
/// (median) level: two pages with the same empty ground have only what is on them to compare.
const DETAIL: f32 = 12.0;
/// A typical (median) block differing this much is no noise: another picture.
const OTHER_MEDIAN: f32 = 14.0;

/// Lowest score of a copy.
pub const COPY: f32 = 0.9;

/// The compared version: `n` x `n`, colour, box-blurred.
pub struct Probe {
    n: usize,
    px: Vec<[u8; 3]>,
}

pub fn probe(img: &Picture) -> Probe {
    probe_at(img, side_for(img.width().max(img.height())))
}

fn probe_at(img: &Picture, n: usize) -> Probe {
    let small = img.resized(n as u32, n as u32, Filter::Triangle).to_rgb();
    let small = small.data().as_chunks::<3>().0;
    let at = |x: usize, y: usize| small[y * n + x];
    let mut v = vec![[0; 3]; n * n];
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
            v[y * n + x] = s.map(|t| (t / k).round() as u8);
        }
    }
    Probe { n, px: v }
}

impl Probe {
    pub fn bytes(&self) -> usize {
        self.px.len() * 3
    }

    /// The compared version of the turned picture.
    pub fn turned(&self, t: Turn) -> Probe {
        let (n, back) = (self.n, t.inverse());
        let at = |i: usize| (i as f32 + 0.5) / n as f32;
        let px = (0..n * n)
            .map(|i| {
                let (x, y) = back.point((at(i % n), at(i / n)));
                self.px[(y * n as f32) as usize * n + (x * n as f32) as usize]
            })
            .collect();
        Probe { n, px }
    }

    /// The same picture at a smaller side (area averages), to compare with a smaller one.
    fn shrunk(&self, n: usize) -> Probe {
        let from = self.n;
        let mut px = vec![[0; 3]; n * n];
        for y in 0..n {
            let (y0, y1) = (y * from / n, ((y + 1) * from / n).max(y * from / n + 1));
            for x in 0..n {
                let (x0, x1) = (x * from / n, ((x + 1) * from / n).max(x * from / n + 1));
                let mut s = [0f32; 3];
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let p = self.px[yy * from + xx];
                        for c in 0..3 {
                            s[c] += p[c] as f32;
                        }
                    }
                }
                let k = ((y1 - y0) * (x1 - x0)) as f32;
                px[y * n + x] = s.map(|t| (t / k).round() as u8);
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
}

/// Crop search: grey versions at three widths (a pyramid).
pub struct Shape {
    levels: [Picture; 3],
    /// Height / width.
    aspect: f32,
    /// The coarse pass runs for every pair: its templates (as a part) and running
    /// sums (as a whole) are made once per picture.
    coarse: Vec<(f32, Tmpl)>,
    sums: Integral,
}

/// Pixels multiplied at once; also the width of the coarsest level.
const LANES: usize = 16;

/// A picture to be looked for in a larger one.
struct Tmpl {
    w: usize,
    h: usize,
    /// Mean removed: the correlation needs only Σ a·t. Rows are filled up with zeros to LANES.
    px: Vec<[f32; LANES]>,
    /// sqrt(Σ t²) of the mean-free pixels.
    norm: f32,
}

impl Tmpl {
    /// None: an even picture, which fits anywhere.
    fn new(img: &Picture) -> Option<Tmpl> {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mean = img.data().iter().map(|&v| v as f32).sum::<f32>() / (w * h) as f32;
        let px: Vec<[f32; LANES]> = img
            .data()
            .chunks(w)
            .flat_map(|row| row.chunks(LANES))
            .map(|c| std::array::from_fn(|i| c.get(i).map_or(0.0, |&v| v as f32 - mean)))
            .collect();
        let norm = px.iter().flatten().map(|v| v * v).sum::<f32>().sqrt();
        (norm >= 1.0).then_some(Tmpl { w, h, px, norm })
    }

    /// Normalized cross-correlation with `img` at (x, y): 1 = same pattern, whatever the
    /// brightness and contrast.
    fn fits(&self, img: &Picture, x: usize, y: usize) -> f32 {
        let (n, stride) = ((self.w * self.h) as f64, img.width() as usize);
        let (mut sa, mut saa, mut sab) = (0u64, 0u64, [0f32; LANES]);
        for (ty, t) in self.px.chunks(self.w.div_ceil(LANES)).enumerate() {
            let row = &img.data()[(y + ty) * stride + x..][..self.w];
            let (mut a, mut aa) = (0u32, 0u32);
            for &v in row {
                a += u32::from(v);
                aa += u32::from(v) * u32::from(v);
            }
            (sa, saa) = (sa + u64::from(a), saa + u64::from(aa));
            let (full, rest) = row.as_chunks::<LANES>();
            for (c, t) in full.iter().zip(t) {
                for i in 0..LANES {
                    sab[i] += f32::from(c[i]) * t[i];
                }
            }
            for (i, &v) in rest.iter().enumerate() {
                sab[i] += f32::from(v) * t[full.len()][i];
            }
        }
        let va = saa as f64 - (sa * sa) as f64 / n;
        if va < 1.0 {
            return 0.0;
        }
        sab.iter().sum::<f32>() / (va.sqrt() as f32 * self.norm)
    }
}

/// Summed-area tables of the coarsest level: (w+1) × (h+1).
struct Integral {
    w: usize,
    h: usize,
    /// Rows, filled up with zeros so that LANES pixels can be read from any of theirs.
    px: Vec<[f32; 2 * LANES]>,
    s: Vec<f64>,
    sq: Vec<f64>,
}

impl Integral {
    fn new(img: &Picture) -> Self {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let px: Vec<[f32; 2 * LANES]> = img.data().chunks(w).map(|r| std::array::from_fn(|i| r.get(i).map_or(0.0, |&v| v as f32))).collect();
        let (mut s, mut sq) = (vec![0f64; (w + 1) * (h + 1)], vec![0f64; (w + 1) * (h + 1)]);
        for y in 0..h {
            let (mut rs, mut rq) = (0f64, 0f64);
            for x in 0..w {
                let v = px[y][x] as f64;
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

fn coarse_templates(lv0: &Picture, aspect: f32) -> Vec<(f32, Tmpl)> {
    (0..COARSE_STEPS)
        .filter_map(|i| {
            let f = 0.30 + i as f32 * 0.05;
            let w = (WIDTHS[0] as f32 * f).round() as u32;
            let h = (w as f32 * aspect).round() as u32;
            if w < 6 || h < 4 {
                return None;
            }
            Some((f, Tmpl::new(&lv0.resized(w, h, Filter::Triangle))?))
        })
        .collect()
}

/// Correlation, share of the whole's width, x, y.
type Place = (f32, f32, u32, u32);

/// The coarse pass: where each of `part`'s templates fits `whole` best,
/// the best first. So small, a wrong scale may fit better than the right one.
fn coarse(whole: &Integral, part: &[(f32, Tmpl)]) -> Vec<Place> {
    let stride = whole.w + 1;
    let mut all = Vec::new();
    for (f, t) in part {
        let mut best: Option<Place> = None;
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
                let mut sab = [0f32; LANES];
                for (row, t) in whole.px[y..].iter().zip(&t.px) {
                    let row: &[f32; LANES] = row[x..x + LANES].try_into().unwrap();
                    for i in 0..LANES {
                        sab[i] += row[i] * t[i];
                    }
                }
                let sc = sab.iter().sum::<f32>() / (va.sqrt() as f32 * t.norm);
                if best.is_none_or(|b| sc > b.0) {
                    best = Some((sc, *f, x as u32, y as u32));
                }
            }
        }
        all.extend(best.filter(|b| b.0 >= MIN_SCORE[0]));
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all
}

const WIDTHS: [u32; 3] = [LANES as u32, 32, 96];
/// Correlation a placement needs at each level to be looked at closer; the last one calls it a crop.
const MIN_SCORE: [f32; 3] = [0.75, 0.85, 0.92];

pub fn shape(img: &Picture) -> Shape {
    let (w, h) = (img.width().max(1), img.height().max(1));
    let aspect = h as f32 / w as f32;
    let grey = |side: u32| img.resized(side, ((side as f32 * aspect).round() as u32).max(1), Filter::Triangle).to_grey();
    let levels = WIDTHS.map(grey);
    let coarse = coarse_templates(&levels[0], aspect);
    let sums = Integral::new(&levels[0]);
    Shape { levels, aspect, coarse, sums }
}

/// A picture looked for in many others: its sizes are made once.
pub struct Part<'a> {
    shape: &'a Shape,
    /// By level and width.
    sizes: HashMap<(usize, u32), Option<Tmpl>>,
}

impl<'a> Part<'a> {
    pub fn new(shape: &'a Shape) -> Self {
        Part { shape, sizes: HashMap::new() }
    }
}

/// Best placement of `part` in `whole` at pyramid level `lv`: scales `fs` (part width /
/// whole width), positions within `near` px of `around`.
/// In that level's pixels.
fn search(whole: &Shape, part: &mut Part, lv: usize, fs: &[f32], around: (f32, f32), near: i64) -> Option<Place> {
    let img = &whole.levels[lv];
    let (src, aspect) = (&part.shape.levels[lv], part.shape.aspect);
    let mut best: Option<Place> = None;
    let mut last = 0;
    for &f in fs {
        let tw = (WIDTHS[lv] as f32 * f).round() as u32;
        let th = (tw as f32 * aspect).round() as u32;
        // So small, close scales may be the same size.
        if std::mem::replace(&mut last, tw) == tw || tw < 6 || th < 4 || tw > img.width() || th > img.height() {
            continue;
        }
        let Some(t) = part.sizes.entry((lv, tw)).or_insert_with(|| Tmpl::new(&src.resized(tw, th, Filter::Triangle))) else { continue };
        let (ax, ay) = (around.0 as i64, around.1 as i64);
        let (xs, ys) = ((ax - near)..=(ax + near), (ay - near)..=(ay + near));
        for y in ys {
            for x in xs.clone() {
                if x < 0 || y < 0 || x as u32 + tw > img.width() || y as u32 + th > img.height() {
                    continue;
                }
                let sc = t.fits(img, x as usize, y as usize);
                if best.is_none_or(|b| sc > b.0) {
                    best = Some((sc, f, x as u32, y as u32));
                }
            }
        }
    }
    best
}

/// Coarse placements looked at closer.
const TRIED: usize = 4;

/// Is `part` a cut-out of `whole`? The region of `whole` it shows (0..1). Sizes from
/// 30 % to 95 % of the width; each pyramid level refines the one before.
pub fn crop_of(whole: &Shape, part: &mut Part) -> Option<[f32; 4]> {
    let shape = part.shape;
    let mut finer = |lv: usize, (_, f, x, y): Place| {
        let k = WIDTHS[lv] as f32 / WIDTHS[lv - 1] as f32;
        let fs = [-0.04, -0.02, 0.0, 0.02, 0.04].map(|d| f + d);
        search(whole, part, lv, &fs, (x as f32 * k, y as f32 * k), k.ceil() as i64 + 1).filter(|p| p.0 >= MIN_SCORE[lv])
    };
    let mut places: Vec<Place> = Vec::new();
    for p in coarse(&whole.sums, &shape.coarse).into_iter().take(TRIED).filter_map(|p| finer(1, p)) {
        // Several of them lead to the same place.
        if !places.contains(&p) {
            places.push(p);
        }
    }
    let (_, f, x, y) = places.into_iter().filter_map(|p| finer(2, p)).max_by(|a, b| a.0.total_cmp(&b.0))?;
    let img = &whole.levels[2];
    let tw = (WIDTHS[2] as f32 * f).round() as u32;
    let th = (tw as f32 * shape.aspect).round() as u32;
    let (w, h) = (img.width() as f32, img.height() as f32);
    Some([x as f32 / w, y as f32 / h, (x + tw) as f32 / w, (y + th) as f32 / h])
}

/// Width of a cut-out when it is looked at for the last time.
const LAST: f32 = 192.0;

/// Side at which it is compared with its place.
const PLACED: usize = 128;

/// Whether what `crop_of` found holds when the pictures themselves are looked at: at the
/// width of an icon two landscapes are alike. The region, more exactly.
pub fn crop_holds(whole: &Picture, part: &Picture, [x0, y0, x1, _]: [f32; 4]) -> Option<[f32; 4]> {
    // No finer than they are.
    let w = (LAST / (x1 - x0)).min(whole.width() as f32).min(part.width() as f32 / (x1 - x0));
    let h = w * whole.height() as f32 / whole.width().max(1) as f32;
    let img = whole.resized((w as u32).max(1), (h.round() as u32).max(1), Filter::Triangle).to_grey();
    // As far as the search before may have been off: a pixel of its last level.
    let near = (w / WIDTHS[2] as f32).ceil() as i64 + 1;
    let mut best: Option<(f32, [f32; 4])> = None;
    for step in -3..=3 {
        let tw = ((x1 - x0) * w * (1.0 + step as f32 * 0.008)).round() as u32;
        let th = (tw as f32 * part.height() as f32 / part.width().max(1) as f32).round() as u32;
        if tw < 6 || th < 4 || tw > img.width() || th > img.height() {
            continue;
        }
        let Some(t) = Tmpl::new(&part.resized(tw, th, Filter::Triangle).to_grey()) else { continue };
        let (ax, ay) = ((x0 * w).round() as i64, (y0 * h).round() as i64);
        for y in (ay - near).max(0)..=(ay + near).min(i64::from(img.height() - th)) {
            for x in (ax - near).max(0)..=(ax + near).min(i64::from(img.width() - tw)) {
                let s = t.fits(&img, x as usize, y as usize);
                if best.is_none_or(|b| s > b.0) {
                    let (iw, ih) = (img.width() as f32, img.height() as f32);
                    best = Some((s, [x as f32 / iw, y as f32 / ih, (x as f32 + tw as f32) / iw, (y as f32 + th as f32) / ih]));
                }
            }
        }
    }
    let r = best.filter(|b| b.0 >= MIN_SCORE[2])?.1;
    // One strong edge is enough for a correlation: the place has to be a copy of the part.
    let (iw, ih) = (whole.width() as f32, whole.height() as f32);
    let place = whole.crop((r[0] * iw).round() as u32, (r[1] * ih).round() as u32, ((r[2] - r[0]) * iw).round() as u32, ((r[3] - r[1]) * ih).round() as u32);
    // So small that a place half a pixel off stays within the shift a copy may have.
    let small = |img: &Picture| probe_at(img, side_for(img.width().max(img.height())).min(PLACED));
    matches!(verdict(&small(&place), &small(part), 1), Some((Verdict::Same | Verdict::Worse, _))).then_some(r)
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

/// `b` compared with `a` on `threads`, and the score; None: not the same picture at all.
pub fn verdict(a: &Probe, b: &Probe, threads: usize) -> Option<(Verdict, f32)> {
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
    let floats = |p: &Probe| p.px.iter().map(|p| p.map(f32::from)).collect::<Vec<_>>();
    let (a, mut bb) = (&floats(a), floats(b));
    // b's channels matched to a's mean and spread: a lighter or contrastier copy is no change.
    for c in 0..3 {
        let stats = |v: &[[f32; 3]]| {
            let m = v.iter().map(|p| p[c]).sum::<f32>() / v.len() as f32;
            let s = (v.iter().map(|p| (p[c] - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt();
            (m, s)
        };
        let ((ma, sa), (mb, sb)) = (stats(a), stats(&bb));
        // An even channel has nothing to match by: its level is all it shows.
        if sa <= 1.0 || sb <= 1.0 {
            continue;
        }
        let k = (sa / sb).clamp(1.0 / CONTRAST, CONTRAST);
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
    let copy = 1.0 - (1.0 - COPY) * median / OTHER_MEDIAN;
    if max < SAME {
        return Some((Verdict::Same, copy));
    }
    let limit = ABS_LIMIT.max(median * NOISE_FACTOR);
    let hot: Vec<usize> = (0..blocks.len()).filter(|&i| blocks[i] > limit).collect();
    // A lone differing block is a speck of noise unless it is strong; neighbours make it real.
    let reach = reach(grid);
    let near = |i: usize, j: usize| i != j && (i % grid).abs_diff(j % grid) <= reach && (i / grid).abs_diff(j / grid) <= reach;
    let real: Vec<usize> = hot.iter().copied().filter(|&i| blocks[i] > STRONG || hot.iter().any(|&j| near(i, j))).collect();
    if real.is_empty() {
        return Some((Verdict::Worse, copy));
    }
    let shows = |px: &[[f32; 3]]| -> Vec<bool> {
        let grey: Vec<f32> = px.iter().map(|p| (p[0] + p[1] + p[2]) / 3.0).collect();
        let mut sorted = grey.clone();
        let ground = *sorted.select_nth_unstable_by(grey.len() / 2, f32::total_cmp).1;
        let far = |i: usize| {
            let (x0, y0) = (i % grid * BLOCK, i / grid * BLOCK);
            (y0..y0 + BLOCK).any(|y| grey[y * n + x0..][..BLOCK].iter().any(|v| (v - ground).abs() > DETAIL))
        };
        (0..grid * grid).map(far).collect()
    };
    let (sa, sb) = (shows(a), shows(&bb));
    let shown = (0..blocks.len()).filter(|&i| blocks[i] > limit || sa[i] || sb[i]).count() as f32;
    if real.len() as f32 > OTHER * shown {
        return None;
    }
    let changed = real.iter().map(|&i| (blocks[i] / STRONG).min(1.0)).sum::<f32>() / shown;
    // Just under a copy even for a speck.
    Some((Verdict::Differs(regions(&real, grid)), (COPY - f32::EPSILON) * (1.0 - changed / OTHER)))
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
pub mod tests {
    use super::*;
    use sc_base::image::{decode, jpeg, png, Limits};
    use std::path::Path;

    /// A "photo": soft gradients and a few shapes, so it has structure everywhere.
    pub fn scene(w: u32, h: u32) -> Picture {
        Picture::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let disc = ((fx - 0.5).powi(2) + (fy - 0.45).powi(2)).sqrt() < 0.25;
            let r = (fx * 180.0 + 40.0) as u8;
            let g = (fy * 160.0 + 50.0) as u8;
            let b = if disc { 210 } else { ((fx * fy) * 120.0) as u8 + 30 };
            [if disc { 230 } else { r }, if disc { 190 } else { g }, b]
        })
    }

    /// Deterministic noise of +-amp per channel.
    pub fn noisy(img: &Picture, amp: i32) -> Picture {
        let mut s: u32 = 12345;
        let mut out = img.data().to_vec();
        for c in &mut out {
            s = s.wrapping_mul(1103515245).wrapping_add(12345);
            let d = ((s >> 16) % (2 * amp as u32 + 1)) as i32 - amp;
            *c = (*c as i32 + d).clamp(0, 255) as u8;
        }
        Picture::new(img.width(), img.height(), 3, out)
    }

    pub fn jpeg(img: &Picture, q: u8) -> Picture {
        decode(&jpeg::encode(img, q), None, &Limits::default()).unwrap()
    }

    /// By its ending, JPEG or PNG.
    pub fn save(img: &Picture, to: impl AsRef<Path>) {
        let to = to.as_ref();
        let d = if to.extension().is_some_and(|e| e == "jpg") { jpeg::encode(img, 75) } else { png::encode(img, 1) };
        std::fs::write(to, d).unwrap();
    }

    /// A dark band across the disc's lower part: the "collar".
    fn collar(img: &Picture) -> Picture {
        let mut out = img.clone();
        let (w, h) = (out.width(), out.height());
        for y in (h as f32 * 0.62) as u32..(h as f32 * 0.68) as u32 {
            for x in (w as f32 * 0.38) as u32..(w as f32 * 0.62) as u32 {
                out.put(x, y, [150, 20, 30]);
            }
        }
        out
    }

    #[test]
    fn crops_are_found_noise_or_not() {
        let base = scene(1200, 900);
        let whole = shape(&base.clone());
        // The middle-left part, saved smaller and noisy.
        let cut = base.crop(240, 180, 600, 450);
        let cut = cut.resized(400, 300, Filter::Lanczos3);
        for (name, img) in [("crop", cut.clone()), ("noisy crop", jpeg(&noisy(&cut, 20), 60))] {
            let r = crop_of(&whole, &mut Part::new(&shape(&img))).unwrap_or_else(|| panic!("{name} not found"));
            let want = [0.2, 0.2, 0.7, 0.7];
            assert!(r.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.06), "{name}: region {r:?}");
            let r = crop_holds(&base.clone(), &img, r).unwrap_or_else(|| panic!("{name} does not hold"));
            assert!(r.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.015), "{name}: region {r:?}");
        }
        // Another picture is no crop of it.
        let other = Picture::from_fn(400, 300, |x, y| [((x * 7 + y * 3) % 256) as u8, ((x * y) % 256) as u8, (y % 256) as u8]);
        assert!(crop_of(&whole, &mut Part::new(&shape(&other))).is_none());
    }

    /// The correlation is the one of the textbook, at every width.
    #[test]
    fn fits_is_the_plain_correlation() {
        let img = noisy(&scene(60, 40), 60).to_grey();
        for w in [6, 15, 16, 17, 40] {
            let t = noisy(&scene(w, 20), 90).to_grey();
            let a: Vec<f64> = (0..20).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| f64::from(img.get::<1>(x + 7, y + 5)[0])).collect();
            let b: Vec<f64> = t.data().iter().map(|&v| f64::from(v)).collect();
            let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
            let (ma, mb) = (mean(&a), mean(&b));
            let sum = |f: &dyn Fn(f64, f64) -> f64| a.iter().zip(&b).map(|(a, b)| f(a - ma, b - mb)).sum::<f64>();
            let want = sum(&|a, b| a * b) / (sum(&|a, _| a * a) * sum(&|_, b| b * b)).sqrt();
            let got = Tmpl::new(&t).unwrap().fits(&img, 7, 5);
            assert!((f64::from(got) - want).abs() < 1e-4, "{w}: {got} {want}");
        }
    }

    /// The same hills with other trees: alike when small, not when looked at.
    #[test]
    fn hills_that_are_alike_are_no_cut_outs() {
        let land = |seed: u32| {
            let mut s = seed;
            let mut img = Picture::from_fn(900, 600, |_, y| [(y / 3) as u8, 180 - (y / 5) as u8, 90]);
            for _ in 0..900 {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                let (x, y, v) = ((s >> 8) % 885, 100 + (s >> 18) % 480, (s >> 4) as u8);
                (0..15).for_each(|k| (0..15).for_each(|i| img.put(x + i, y + k, [v, v / 2, 255 - v])));
            }
            img
        };
        let (a, b) = (land(1), land(77));
        let at = [0.2, 0.2, 0.7, 0.7];
        let cut = |i: &Picture| i.crop(180, 120, 450, 300);
        assert!(crop_holds(&a, &cut(&a), at).is_some());
        assert_eq!(crop_holds(&a, &cut(&b), at), None);
        // The same edge between other things.
        let edge = |low: [u8; 3], n: u32| Picture::from_fn(900, 600, |x, y| if y < 240 { [240; 3] } else if (x / n).is_multiple_of(2) && y % 40 < 8 { [90; 3] } else { low });
        let (a, b) = (edge([30, 30, 36], 9), edge([20, 20, 90], 25));
        assert!(crop_holds(&a, &cut(&a), at).is_some());
        assert_eq!(crop_holds(&a, &cut(&b), at), None);
    }

    /// The closest pixel is the one a plain look at every pixel around finds, bit for bit.
    #[test]
    fn closest_is_the_plain_search() {
        const N: usize = 40;
        let px = |amp| noisy(&scene(N as u32, N as u32), amp).data().as_chunks::<3>().0.iter().map(|p| p.map(|v| v as f32 / 3.0)).collect::<Vec<_>>();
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

    fn told(a: &Probe, b: &Probe, threads: usize) -> Option<Verdict> {
        verdict(a, b, threads).map(|v| v.0)
    }

    #[test]
    fn a_turned_probe_is_the_turned_picture() {
        let img = noisy(&scene(300, 200), 40);
        let p = probe(&img);
        for t in Turn::all() {
            let (v, score) = verdict(&probe(&t.image(img.clone())), &p.turned(t), 2).unwrap();
            assert!(v == Verdict::Same && score > 0.99, "{t:?}: {v:?} {score}");
        }
    }

    #[test]
    fn even_pictures_of_other_colours_are_no_copies() {
        let even = |c: [u8; 3]| probe(&Picture::from_fn(80, 60, |_, _| c));
        assert_eq!(told(&even([200, 30, 30]), &even([30, 30, 200]), 1), None);
        assert_eq!(told(&even([200, 30, 30]), &even([200, 31, 30]), 1), Some(Verdict::Same));
    }

    /// The same dark window with other things in it.
    #[test]
    fn an_empty_ground_is_no_likeness() {
        let page = |bars: &[(u32, u32)]| {
            let mut img = Picture::from_fn(800, 500, |_, _| [24, 24, 30]);
            for &(x, y) in bars {
                (0..12).for_each(|k| (0..160).for_each(|i| img.put(x + i, y + k, [200, 200, 210])));
            }
            probe(&img)
        };
        let a = page(&[(40, 40), (40, 80), (40, 120), (40, 160), (40, 200), (400, 40), (400, 300), (400, 340)]);
        assert_eq!(told(&a, &page(&[(500, 60), (120, 400)]), 1), None);
        assert!(matches!(told(&a, &page(&[(40, 40), (40, 80), (40, 120), (40, 160), (40, 200), (400, 40), (400, 300)]), 1), Some(Verdict::Differs(_))));
    }

    /// More noise or more change, lower score; a look-alike is always under a copy.
    #[test]
    fn scores_go_down_with_noise_and_change() {
        let base = scene(1200, 900);
        let pa = probe(&base.clone());
        let score = |i: &Picture| verdict(&pa, &probe(i), 2).unwrap().1;
        let exact = score(&base.clone());
        let noise = score(&jpeg(&noisy(&base, 25), 55));
        let small = score(&collar(&base));
        let mut more = collar(&base);
        for y in 0..100 {
            for x in 0..250 {
                more.put(x, y, [255, 255, 255]);
            }
        }
        let large = score(&more);
        assert_eq!(exact, 1.0);
        assert!(exact > noise && noise >= COPY && COPY > small && small > large && large > 0.0, "{exact} {noise} {small} {large}");
    }

    #[test]
    fn copies_and_look_alikes() {
        let base = scene(1200, 900);
        let a = base.clone();
        let pa = probe(&a);
        let resized = base.resized(600, 450, Filter::Lanczos3);
        let noisy_jpeg = jpeg(&noisy(&base, 25), 55);
        let brighter = Picture::from_fn(1200, 900, |x, y| base.get::<3>(x, y).map(|v| v.saturating_add(20)));
        let with_collar = collar(&base);
        let collar_noisy = jpeg(&noisy(&collar(&base), 25), 55);
        assert!(matches!(told(&pa, &probe(&resized), 2), Some(Verdict::Same | Verdict::Worse)), "resized");
        assert_eq!(told(&pa, &probe(&a), 2), Some(Verdict::Same));
        assert!(matches!(told(&pa, &probe(&noisy_jpeg), 2), Some(Verdict::Worse | Verdict::Same)), "noise is no difference: {:?}", told(&pa, &probe(&noisy_jpeg), 2));
        assert!(matches!(told(&pa, &probe(&brighter), 2), Some(Verdict::Same | Verdict::Worse)), "brightness is no difference");
        let other = Picture::from_fn(1200, 900, |x, y| [((x / 40 + y / 30) % 2 * 200) as u8, (x % 256) as u8, 90]);
        assert_eq!(told(&pa, &probe(&other), 2), None, "another picture is no variant");
        // Thin lines drawn on a slightly shifted copy, far apart: each is its own region.
        let mut drawn = Picture::from_fn(1200, 900, |x, y| base.get::<3>((x + 3).min(1199), y));
        for i in 0..90 {
            for t in 0..4 {
                drawn.put(150 + i, 120 + i / 3 + t, [255, 255, 255]);
                drawn.put(950 + i, 700 - i / 3 + t, [255, 255, 255]);
            }
        }
        let Some(Verdict::Differs(lines)) = told(&pa, &probe(&drawn), 2) else { panic!("thin lines are a difference") };
        assert_eq!(lines.len(), 2, "two regions: {lines:?}");
        assert!(lines[0][0] < 0.25 && lines[0][3] < 0.3 && lines[1][0] > 0.7 && lines[1][1] > 0.6, "{lines:?}");
        for (name, img) in [("collar", &with_collar), ("collar noisy", &collar_noisy)] {
            let Some(Verdict::Differs(all)) = told(&pa, &probe(img), 2) else { panic!("{name}: the collar is a difference: {:?}", told(&pa, &probe(img), 2)) };
            assert_eq!(all.len(), 1, "{name}: one region: {all:?}");
            let r = all[0];
            assert!(r[1] <= 0.625 && r[3] >= 0.68 - 1.0 / 16.0 && r[0] <= 0.38 && r[2] >= 0.62, "{name}: region {r:?}");
        }
    }
}
