//! What a file's reader fills (`Geo`) and what is drawn (`Model`): triangles and
//! lines, one colour. Normals are made here, the same way for every format.

use crate::math::*;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};

/// Small integer keys; the default hasher costs several times more.
#[derive(Default)]
pub struct Fx(u64);
impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        for c in b {
            self.write_u64(*c as u64);
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        let h = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
        self.0 = h ^ (h >> 32);
    }
}
pub type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<Fx>>;

/// Which way is up in the file. The viewer's own up is Z.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Up {
    X,
    Y,
    Z,
}

impl Up {
    pub fn matrix(self) -> M4 {
        match self {
            Up::X => M4::cols([0., 0., 1.], [1., 0., 0.], [0., 1., 0.], [0.; 3]),
            Up::Y => M4::cols([1., 0., 0.], [0., 0., 1.], [0., -1., 0.], [0.; 3]),
            Up::Z => M4::ID,
        }
    }
}

/// Beyond these a file is refused: instances of instances can ask for any number.
const MAX_TRIS: usize = 60_000_000;
const MAX_VERTS: usize = 120_000_000;

/// Thrown (without a panic message) out of a reader whose result nobody waits for.
pub struct Cancelled;

pub struct Geo<'a> {
    cancel: &'a AtomicBool,
    /// Subtracted from every point: single precision is not enough for survey coordinates.
    origin: Option<V3>,
    pub pts: Vec<[f32; 3]>,
    pub tris: Vec<[u32; 3]>,
    pub lines: Vec<[u32; 2]>,
    /// Parts of the file that are not read.
    pub skipped: usize,
}

impl<'a> Geo<'a> {
    pub fn new(cancel: &'a AtomicBool) -> Self {
        Geo { cancel, origin: None, pts: Vec::new(), tris: Vec::new(), lines: Vec::new(), skipped: 0 }
    }

    /// To be called in long loops: ends the reading when it was cancelled.
    pub fn check(&self) {
        if self.cancel.load(Ordering::Relaxed) {
            std::panic::resume_unwind(Box::new(Cancelled));
        }
        if self.tris.len() > MAX_TRIS || self.pts.len() > MAX_VERTS || self.lines.len() > MAX_VERTS {
            std::panic::resume_unwind(Box::new(()));
        }
    }

    /// Adds points; returns the index of the first.
    pub fn points(&mut self, m: &M4, pts: impl IntoIterator<Item = V3>) -> u32 {
        self.check();
        let first = self.pts.len() as u32;
        for p in pts {
            let p = m.point(p);
            let o = *self.origin.get_or_insert(if p.iter().all(|v| v.is_finite()) { p } else { [0.0; 3] });
            self.pts.push(sub(p, o).map(|v| v as f32));
            if self.pts.len() > MAX_VERTS {
                self.check();
            }
        }
        first
    }

    /// A triangle of points added; one with a corner that does not exist is dropped.
    pub fn tri(&mut self, a: u32, b: u32, c: u32) {
        let n = self.pts.len() as u32;
        if a < n && b < n && c < n && a != b && b != c && a != c {
            self.tris.push([a, b, c]);
            if self.tris.len().is_multiple_of(65536) {
                self.check();
            }
        }
    }

    /// A flat polygon, convex or not, over points added.
    pub fn poly(&mut self, f: &[u32]) {
        match *f {
            [a, b, c] => self.tri(a, b, c),
            [..] if f.len() < 3 || f.iter().any(|i| *i as usize >= self.pts.len()) => {}
            _ => {
                let p: Vec<V3> = f.iter().map(|i| self.pts[*i as usize].map(f64::from)).collect();
                for t in polygon(&p) {
                    self.tri(f[t[0]], f[t[1]], f[t[2]]);
                }
            }
        }
    }

    pub fn polyline(&mut self, m: &M4, pts: &[V3], closed: bool) {
        if pts.len() < 2 {
            return;
        }
        let a = self.points(m, pts.iter().copied());
        let n = pts.len() as u32;
        self.lines.extend((1..n).map(|k| [a + k - 1, a + k]));
        if closed && n > 2 {
            self.lines.push([a + n - 1, a]);
        }
    }
}

pub fn newell(p: &[V3]) -> V3 {
    let mut n = [0.0; 3];
    for (i, a) in p.iter().enumerate() {
        n = add(n, cross(sub(*a, p[0]), sub(p[(i + 1) % p.len()], p[0])));
    }
    n
}

/// Drops the axis the polygon faces most: its points in the plane.
pub fn flat(p: &[V3], n: V3) -> Vec<[f64; 2]> {
    let a = n.map(f64::abs);
    let (i, j) = if a[2] >= a[0] && a[2] >= a[1] { (0, 1) } else if a[0] >= a[1] { (1, 2) } else { (2, 0) };
    let s = if n[3 - i - j] < 0.0 { -1.0 } else { 1.0 };
    p.iter().map(|q| [q[i] * s, q[j]]).collect()
}

/// Ears cut off one by one.
pub fn polygon(p: &[V3]) -> Vec<[usize; 3]> {
    let n = p.len();
    let fan = |ix: &[usize]| (1..ix.len().saturating_sub(1)).map(|k| [ix[0], ix[k], ix[k + 1]]).collect::<Vec<_>>();
    let all: Vec<usize> = (0..n).collect();
    let q = flat(p, newell(p));
    let turn = |a: usize, b: usize, c: usize| (q[b][0] - q[a][0]) * (q[c][1] - q[a][1]) - (q[b][1] - q[a][1]) * (q[c][0] - q[a][0]);
    if (0..n).all(|i| turn(i, (i + 1) % n, (i + 2) % n) >= 0.0) {
        return fan(&all);
    }
    if n > 2000 {
        let segs: Vec<[usize; 2]> = (0..n).map(|i| [i, (i + 1) % n]).collect();
        return crate::formats::brep::fill(&q, &segs, std::slice::from_ref(&q)).unwrap_or_default();
    }
    let (mut ix, mut out) = (all, Vec::with_capacity(n));
    while ix.len() > 3 {
        let m = ix.len();
        let ear = (0..m).find(|&k| {
            let (a, b, c) = (ix[(k + m - 1) % m], ix[k], ix[(k + 1) % m]);
            turn(a, b, c) > 0.0 && !ix.iter().any(|&d| d != a && d != b && d != c && q[d] != q[a] && q[d] != q[b] && q[d] != q[c] && turn(a, b, d) >= 0.0 && turn(b, c, d) >= 0.0 && turn(c, a, d) >= 0.0)
        });
        // None: it crosses itself; any corner will do.
        let k = ear.unwrap_or(0);
        out.push([ix[(k + m - 1) % m], ix[k], ix[(k + 1) % m]]);
        ix.remove(k);
    }
    out.extend(fan(&ix));
    out
}

/// Ready to draw: Z up, around its own centre, one unit from the centre to the farthest point.
#[derive(Default)]
pub struct Model {
    pub pts: Vec<[f32; 3]>,
    pub tris: Vec<[u32; 3]>,
    /// Per corner.
    pub nrm: Vec<[[f32; 3]; 3]>,
    pub lines: Vec<[u32; 2]>,
    pub skipped: usize,
}

/// Faces meeting at a smaller angle than this look like one bent surface.
const CREASE: f32 = 35.0;

impl Model {
    pub fn new(g: Geo, up: Up) -> Option<Model> {
        g.check();
        let ok = |i: &u32| g.pts[*i as usize].iter().all(|v| v.is_finite() && v.abs() < 1e18);
        // One point for all corners in the same place: neighbours are found by it.
        let mut same: FxMap<(u64, u32), u32> = FxMap::default();
        let mut pts: Vec<[f32; 3]> = Vec::new();
        let mut map = vec![u32::MAX; g.pts.len()];
        let mut at = |i: u32| {
            let m = &mut map[i as usize];
            if *m == u32::MAX {
                let p = g.pts[i as usize].map(|v| v + 0.0);
                let [x, y, z] = p.map(f32::to_bits);
                *m = *same.entry(((x as u64) << 32 | y as u64, z)).or_insert_with(|| {
                    pts.push(p);
                    pts.len() as u32 - 1
                });
            }
            *m
        };
        let mut tris: Vec<[u32; 3]> = g.tris.iter().filter(|t| t.iter().all(ok)).map(|t| t.map(&mut at)).collect();
        tris.retain(|t| t[0] != t[1] && t[1] != t[2] && t[0] != t[2]);
        let lines: Vec<[u32; 2]> = g.lines.iter().filter(|t| t.iter().all(ok)).map(|t| t.map(&mut at)).collect();
        if pts.is_empty() || tris.is_empty() && lines.is_empty() {
            return None;
        }
        let r = up.matrix();
        for p in &mut pts {
            *p = r.dir(p.map(f64::from)).map(|v| v as f32);
        }
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in &pts {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let c: [f32; 3] = std::array::from_fn(|k| lo[k] * 0.5 + hi[k] * 0.5);
        let far = pts.iter().map(|p| dot3(sub3(*p, c), sub3(*p, c))).fold(0.0, f32::max).sqrt();
        let s = if far > 0.0 { 1.0 / far } else { 1.0 };
        for p in &mut pts {
            *p = sub3(*p, c).map(|v| v * s);
        }
        let nrm = normals(&pts, &tris);
        Some(Model { pts, tris, nrm, lines, skipped: g.skipped })
    }
}

pub fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// A corner's normal: the faces around its point within `CREASE` of its own face,
/// weighted by area. A neighbour wound the other way counts turned around: files with
/// mixed winding are common, and both sides are lit anyway.
fn normals(pts: &[[f32; 3]], tris: &[[u32; 3]]) -> Vec<[[f32; 3]; 3]> {
    let threads = std::thread::available_parallelism().map_or(4, usize::from).min(16);
    let face: Vec<([f32; 3], f32)> = tris
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| pts[i as usize]);
            let (u, v) = (sub3(b, a), sub3(c, a));
            let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
            let l = dot3(n, n).sqrt();
            if l > 0.0 { (n.map(|x| x / l), l) } else { ([0.0, 0.0, 1.0], 0.0) }
        })
        .collect();
    // The faces of point p: list[start[p]..start[p + 1]].
    let mut start = vec![0u32; pts.len() + 1];
    for t in tris {
        for i in t {
            start[*i as usize + 1] += 1;
        }
    }
    for i in 1..start.len() {
        start[i] += start[i - 1];
    }
    let (mut next, mut list) = (start.clone(), vec![0u32; tris.len() * 3]);
    for (f, t) in tris.iter().enumerate() {
        for i in t {
            list[next[*i as usize] as usize] = f as u32;
            next[*i as usize] += 1;
        }
    }
    let limit = CREASE.to_radians().cos();
    let mut out = vec![[[0.0; 3]; 3]; tris.len()];
    let step = tris.len().div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (k, out) in out.chunks_mut(step).enumerate() {
            let (face, start, list) = (&face, &start, &list);
            s.spawn(move || {
                for (f, o) in out.iter_mut().enumerate() {
                    let f = k * step + f;
                    let own = face[f].0;
                    for (c, i) in tris[f].iter().enumerate() {
                        let around = &list[start[*i as usize] as usize..start[*i as usize + 1] as usize];
                        let mut sum = [0.0f32; 3];
                        // The tip of a fan of thousands: its neighbours one by one would take forever.
                        for g in around.iter().take(256) {
                            let (n, area) = face[*g as usize];
                            let d = dot3(n, own);
                            if d.abs() >= limit {
                                let w = if d < 0.0 { -area } else { area };
                                for q in 0..3 {
                                    sum[q] += n[q] * w;
                                }
                            }
                        }
                        let l = dot3(sum, sum).sqrt();
                        o[c] = if l > 1e-30 { sum.map(|v| v / l) } else { own };
                    }
                }
            });
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(p: &[V3], t: &[[usize; 3]]) -> f64 {
        t.iter().map(|t| len(cross(sub(p[t[1]], p[t[0]]), sub(p[t[2]], p[t[0]]))) * 0.5).sum()
    }

    #[test]
    fn concave_polygons() {
        // An L, both ways round, and a comb long enough for the triangulator.
        let l = [[0., 0., 5.], [3., 0., 5.], [3., 1., 5.], [1., 1., 5.], [1., 3., 5.], [0., 3., 5.]];
        assert!((area(&l, &polygon(&l)) - 5.0).abs() < 1e-9);
        let mut r = l;
        r.reverse();
        assert!((area(&r, &polygon(&r)) - 5.0).abs() < 1e-9);
        let teeth = 800;
        let mut comb: Vec<V3> = vec![[0., -1., 0.], [teeth as f64, -1., 0.]];
        for k in (0..teeth).rev() {
            comb.extend([[k as f64 + 1., 1., 0.], [k as f64 + 0.5, 0., 0.], [k as f64, 1., 0.]]);
        }
        let want = teeth as f64 * 1.5;
        assert!((area(&comb, &polygon(&comb)) - want).abs() < want * 1e-3, "{}", area(&comb, &polygon(&comb)));
    }

    /// A cube keeps its edges; a fine strip bent by 20° a step is smooth.
    #[test]
    fn crease() {
        let no = AtomicBool::new(false);
        let mut g = Geo::new(&no);
        let a = g.points(&M4::ID, (0..8).map(|i| [(i & 1) as f64, (i >> 1 & 1) as f64, (i >> 2) as f64]));
        for f in [[0, 1, 3, 2], [4, 5, 7, 6], [0, 1, 5, 4], [2, 3, 7, 6], [0, 2, 6, 4], [1, 3, 7, 5]] {
            g.poly(&f.map(|i| a + i));
        }
        let m = Model::new(g, Up::Z).unwrap();
        assert_eq!((m.pts.len(), m.tris.len()), (8, 12));
        assert!(m.nrm.iter().flatten().all(|n| n.iter().filter(|v| v.abs() > 0.999).count() == 1));
        let mut g = Geo::new(&no);
        for k in 0..4u32 {
            let t = (k as f64 * 20.0).to_radians();
            g.points(&M4::ID, [[t.cos(), t.sin(), 0.], [t.cos(), t.sin(), 1.]]);
            if k > 0 {
                g.poly(&[k * 2 - 2, k * 2, k * 2 + 1, k * 2 - 1]);
            }
        }
        let m = Model::new(g, Up::Z).unwrap();
        let (a, b) = (m.nrm[0], m.nrm[2]);
        assert!(a.iter().any(|n| b.iter().any(|o| dot3(*n, *o) > 0.9999)));
    }
}
