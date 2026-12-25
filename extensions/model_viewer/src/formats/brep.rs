//! Exact shapes (STEP, IGES) to triangles: curves, surfaces, and faces trimmed by
//! loops of edges. A face is cut up in its parameter plane (u, v): the edges are
//! sampled once, so that faces sharing one share its points, brought to (u, v) without
//! jumps at seams and poles, filled with points where the surface bends, and
//! triangulated with the loops as fixed edges.

use crate::geo::FxMap;
use crate::math::*;
use std::cell::OnceCell;
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::rc::Rc;

/// The largest turn from one piece of a curve to the next.
const ANGLE: f64 = 10.0 * PI / 180.0;
/// Pieces a surface is cut into along one side, at most.
const MAX_GRID: usize = 128;

// ---------------------------------------------------------------- frames

#[derive(Clone, Copy)]
pub struct Frame {
    c: V3,
    x: V3,
    y: V3,
    z: V3,
}

impl Frame {
    /// From a place, an axis and roughly where x goes.
    pub fn new(c: V3, z: V3, x: Option<V3>) -> Frame {
        let z = if len(z) > 0.0 { norm(z) } else { [0.0, 0.0, 1.0] };
        let mut x = x.map_or([0.0; 3], |x| sub(x, mul(z, dot(x, z))));
        if len(x) < 1e-12 {
            x = if z[0].abs() < 0.9 { cross([1.0, 0.0, 0.0], z) } else { cross([0.0, 1.0, 0.0], z) };
        }
        let x = norm(x);
        Frame { c, x, y: cross(z, x), z }
    }
    pub fn matrix(&self) -> M4 {
        M4::cols(self.x, self.y, self.z, self.c)
    }
    fn to(&self, p: V3) -> V3 {
        let d = sub(p, self.c);
        [dot(d, self.x), dot(d, self.y), dot(d, self.z)]
    }
    fn from(&self, x: f64, y: f64, z: f64) -> V3 {
        std::array::from_fn(|i| self.c[i] + x * self.x[i] + y * self.y[i] + z * self.z[i])
    }
}

// ---------------------------------------------------------------- B-splines

fn span(n: usize, p: usize, u: f64, k: &[f64]) -> usize {
    if u >= k[n + 1] {
        return n;
    }
    if u <= k[p] {
        return p;
    }
    (k[..n + 2].partition_point(|v| *v <= u) - 1).clamp(p, n)
}

const MAX_DEGREE: usize = 25;

fn basis(i: usize, u: f64, p: usize, k: &[f64]) -> [f64; MAX_DEGREE + 1] {
    let (mut n, mut left, mut right) = ([0.0; MAX_DEGREE + 1], [0.0; MAX_DEGREE + 1], [0.0; MAX_DEGREE + 1]);
    n[0] = 1.0;
    for j in 1..=p {
        left[j] = u - k[i + 1 - j];
        right[j] = k[i + j] - u;
        let mut saved = 0.0;
        for r in 0..j {
            let d = right[r + 1] + left[j - r];
            let t = if d != 0.0 { n[r] / d } else { 0.0 };
            n[r] = saved + right[r + 1] * t;
            saved = left[j - r] * t;
        }
        n[j] = saved;
    }
    n
}

fn knots_ok(k: &[f64], n: usize, p: usize) -> bool {
    (1..=MAX_DEGREE).contains(&p) && n > p && k.len() == n + p + 1 && k.windows(2).all(|w| w[0] <= w[1]) && k[p] < k[n]
}

/// Knots from distinct values and how often each stands.
pub fn expand(mults: &[f64], knots: &[f64]) -> Vec<f64> {
    knots.iter().zip(mults).flat_map(|(k, m)| std::iter::repeat_n(*k, (*m).clamp(0.0, 64.0) as usize)).collect()
}

// ---------------------------------------------------------------- curves

enum Ck {
    Line { p: V3, d: V3 },
    Ellipse { f: Frame, a: f64, b: f64 },
    Spline { deg: usize, p: Vec<V3>, k: Vec<f64>, w: Option<Vec<f64>> },
    Poly(Vec<V3>),
    /// One after another, each from its t0 to its t1; the whole over 0..=count.
    Chain(Vec<(Rc<Curve>, f64, f64)>),
    /// Cubic pieces between breakpoints, 12 coefficients each.
    Cubic { t: Vec<f64>, k: Vec<f64> },
    Moved { c: Rc<Curve>, m: M4 },
}

pub struct Curve {
    kind: Ck,
    pub range: [f64; 2],
    /// 0: does not repeat.
    pub period: f64,
}

impl Curve {
    pub fn line(p: V3, d: V3, range: [f64; 2]) -> Curve {
        Curve { kind: Ck::Line { p, d }, range, period: 0.0 }
    }
    /// A whole one repeats.
    pub fn ellipse(f: Frame, a: f64, b: f64, range: [f64; 2]) -> Curve {
        Curve { kind: Ck::Ellipse { f, a, b }, range, period: if range == [0.0, TAU] { TAU } else { 0.0 } }
    }
    pub fn bspline(deg: usize, p: Vec<V3>, k: Vec<f64>, w: Option<Vec<f64>>) -> Option<Curve> {
        if !knots_ok(&k, p.len(), deg) || w.as_ref().is_some_and(|w| w.len() != p.len()) {
            return None;
        }
        Some(Curve { range: [k[deg], k[p.len()]], kind: Ck::Spline { deg, p, k, w }, period: 0.0 })
    }
    pub fn poly(p: Vec<V3>) -> Option<Curve> {
        (p.len() >= 2).then_some(Curve { range: [0.0, p.len() as f64 - 1.0], kind: Ck::Poly(p), period: 0.0 })
    }
    pub fn chain(p: Vec<(Rc<Curve>, f64, f64)>) -> Option<Curve> {
        let ok = !p.is_empty() && p.iter().all(|x| x.1.is_finite() && x.2.is_finite());
        ok.then_some(Curve { range: [0.0, p.len() as f64], kind: Ck::Chain(p), period: 0.0 })
    }
    pub fn cubic(t: Vec<f64>, k: Vec<f64>) -> Option<Curve> {
        let ok = t.len() >= 2 && k.len() >= (t.len() - 1) * 12 && t.windows(2).all(|w| w[0] <= w[1]);
        ok.then(|| Curve { range: [t[0], t[t.len() - 1]], kind: Ck::Cubic { t, k }, period: 0.0 })
    }
    pub fn moved(c: Curve, m: Option<M4>) -> Curve {
        match m {
            Some(m) => Curve { range: c.range, period: c.period, kind: Ck::Moved { c: Rc::new(c), m } },
            None => c,
        }
    }
    pub fn finite(&self) -> bool {
        self.range.iter().all(|v| v.is_finite())
    }

    pub fn at(&self, t: f64) -> V3 {
        match &self.kind {
            Ck::Line { p, d } => add(*p, mul(*d, t)),
            Ck::Ellipse { f, a, b } => f.from(a * t.cos(), b * t.sin(), 0.0),
            Ck::Spline { deg, p, k, w } => {
                let t = t.clamp(k[*deg], k[p.len()]);
                let s = span(p.len() - 1, *deg, t, k);
                let n = basis(s, t, *deg, k);
                let (mut o, mut sum) = ([0.0; 3], 0.0);
                for (j, n) in n.iter().enumerate().take(deg + 1) {
                    let i = s - deg + j;
                    let wk = w.as_ref().map_or(1.0, |w| w[i]) * n;
                    o = add(o, mul(p[i], wk));
                    sum += wk;
                }
                if sum != 0.0 { mul(o, 1.0 / sum) } else { o }
            }
            Ck::Poly(p) => {
                let i = (t.max(0.0) as usize).min(p.len() - 2);
                add(p[i], mul(sub(p[i + 1], p[i]), t - i as f64))
            }
            Ck::Chain(p) => {
                let i = (t.max(0.0) as usize).min(p.len() - 1);
                let (c, a, b) = &p[i];
                c.at(a + (b - a) * (t - i as f64))
            }
            Ck::Cubic { t: ts, k } => {
                let i = ts[1..ts.len() - 1].partition_point(|v| *v < t);
                let (s, k) = (t - ts[i], &k[i * 12..]);
                std::array::from_fn(|d| k[d * 4] + s * (k[d * 4 + 1] + s * (k[d * 4 + 2] + s * k[d * 4 + 3])))
            }
            Ck::Moved { c, m } => m.point(c.at(t)),
        }
    }

    pub fn closest(&self, p: V3, hint: Option<f64>) -> f64 {
        match &self.kind {
            Ck::Line { p: o, d } => dot(sub(p, *o), *d) / dot(*d, *d).max(1e-300),
            Ck::Ellipse { f, a, b } => {
                let l = f.to(p);
                let t = (l[1] / b).atan2(l[0] / a);
                // A piece of one: the turn that lies in it.
                let from = self.range[0] - 1e-9;
                if self.period > 0.0 { t } else { t + TAU * ((from - t) / TAU).ceil() }
            }
            _ => closest_on(&|t| self.at(t), self.range, p, hint),
        }
    }

    /// Parameters from a to b, close enough to draw straight lines between.
    fn steps(&self, a: f64, b: f64) -> Vec<f64> {
        let even = |n: usize| (0..=n).map(|k| a + (b - a) * k as f64 / n as f64).collect();
        match &self.kind {
            Ck::Line { .. } => even(1),
            Ck::Ellipse { .. } => even(arc_count(b - a)),
            Ck::Poly(_) => {
                let (lo, hi) = (a.min(b), a.max(b));
                let mut v: Vec<f64> = (lo.ceil() as i64..=hi.floor() as i64).map(|k| k as f64).filter(|k| *k != a && *k != b).collect();
                if b < a {
                    v.reverse();
                }
                v.insert(0, a);
                v.push(b);
                v
            }
            Ck::Moved { c, .. } if matches!(c.kind, Ck::Line { .. } | Ck::Poly(_)) => c.steps(a, b),
            // The joints are corners: each piece on its own.
            Ck::Chain(p) if a == 0.0 && b == p.len() as f64 => {
                let mut v = vec![0.0];
                for (i, (c, s, e)) in p.iter().enumerate() {
                    v.extend(c.steps(*s, *e).iter().skip(1).map(|t| i as f64 + if e != s { (t - s) / (e - s) } else { 1.0 }));
                }
                v
            }
            _ => {
                let pieces = match &self.kind {
                    Ck::Spline { deg, p, k, .. } => k[*deg..=p.len()].windows(2).filter(|w| w[0] < w[1]).count(),
                    Ck::Cubic { t, .. } => t.len() - 1,
                    Ck::Chain(p) => p.len(),
                    _ => 2,
                };
                let n = (pieces * 2).clamp(4, 4096);
                let (mut out, mut from) = (vec![a], self.at(a));
                for k in 1..=n {
                    let t = a + (b - a) * k as f64 / n as f64;
                    let to = self.at(t);
                    self.halve((out[out.len() - 1], from), (t, to), 0, &mut out);
                    from = to;
                }
                out
            }
        }
    }
    fn halve(&self, a: (f64, V3), b: (f64, V3), depth: usize, out: &mut Vec<f64>) {
        let t = (a.0 + b.0) * 0.5;
        let m = (t, self.at(t));
        if depth < 8 && bend(a.1, m.1, b.1) > ANGLE {
            self.halve(a, m, depth + 1, out);
            self.halve(m, b, depth + 1, out);
        } else {
            out.push(b.0);
        }
    }
    pub fn points(&self) -> Vec<V3> {
        if !self.finite() {
            return Vec::new();
        }
        self.steps(self.range[0], self.range[1]).into_iter().map(|t| self.at(t)).collect()
    }
}

/// How far an arc through three points turns.
fn bend(a: V3, m: V3, b: V3) -> f64 {
    2.0 * dot(norm(sub(m, a)), norm(sub(b, m))).clamp(-1.0, 1.0).acos()
}

/// Pieces of an arc of this angle, at least six a turn.
fn arc_count(angle: f64) -> usize {
    ((angle.abs() / ANGLE - 1e-9).ceil().max(1.0) as usize).min(4096)
}

/// The nearest point's parameter: tried all along, then Newton on the squared distance.
fn closest_on(at: &dyn Fn(f64) -> V3, [a, b]: [f64; 2], p: V3, hint: Option<f64>) -> f64 {
    let mut t = hint.filter(|t| t.is_finite()).unwrap_or_else(|| {
        let near = (0..=64).map(|k| a + (b - a) * k as f64 / 64.0).map(|t| (dist(at(t), p), t));
        near.min_by(|x, y| x.0.total_cmp(&y.0)).map_or(a, |x| x.1)
    });
    let h = ((b - a) * 1e-6).max(1e-300);
    for _ in 0..30 {
        let (t0, t1) = ((t - h).max(a), (t + h).min(b));
        let (q, p0, p1) = (at(t), at(t0), at(t1));
        let d1 = mul(sub(p1, p0), 1.0 / (t1 - t0));
        let d2 = mul(add(sub(p1, mul(q, 2.0)), p0), 1.0 / (h * h));
        let r = sub(q, p);
        let bow = dot(d1, d1) + dot(r, d2);
        let next = (t - if bow > 1e-300 { dot(r, d1) / bow } else { 0.0 }).clamp(a, b);
        if (next - t).abs() < (b - a) * 1e-12 {
            return next;
        }
        t = next;
    }
    t
}

// ---------------------------------------------------------------- surfaces

enum Sk {
    Plane(Frame),
    Cylinder(Frame, f64),
    /// Radius at the frame, growing by the tangent along z.
    Cone(Frame, f64, f64),
    Sphere(Frame, f64),
    Torus(Frame, f64, f64),
    Spline { du: usize, dv: usize, nu: usize, nv: usize, p: Vec<V3>, ku: Vec<f64>, kv: Vec<f64>, w: Option<Vec<f64>> },
    /// u the angle, v along the curve.
    Turned { c: Rc<Curve>, f: Frame },
    /// u along the curve, v lengths of the vector.
    Swept { c: Rc<Curve>, d: V3 },
    /// Straight lines from one curve to the other.
    Ruled { a: Rc<Curve>, b: Rc<Curve>, flip: bool },
    Moved { s: Rc<Surf>, m: M4, back: M4 },
}

pub struct Surf {
    kind: Sk,
    /// u0, u1, v0, v1.
    dom: [f64; 4],
    period: [f64; 2],
    /// Values of v where all u are one point.
    poles: Vec<f64>,
    seeds: OnceCell<Vec<([f64; 2], V3)>>,
}

const INF: f64 = f64::INFINITY;

impl Surf {
    fn new(kind: Sk, dom: [f64; 4], period: [f64; 2], poles: Vec<f64>) -> Surf {
        Surf { kind, dom, period, poles, seeds: OnceCell::new() }
    }
    pub fn plane(f: Frame) -> Surf {
        Surf::new(Sk::Plane(f), [-INF, INF, -INF, INF], [0.0; 2], vec![])
    }
    pub fn cylinder(f: Frame, r: f64) -> Surf {
        Surf::new(Sk::Cylinder(f, r), [0.0, TAU, -INF, INF], [TAU, 0.0], vec![])
    }
    pub fn cone(f: Frame, r: f64, half_angle: f64) -> Surf {
        let t = half_angle.tan();
        Surf::new(Sk::Cone(f, r, t), [0.0, TAU, -INF, INF], [TAU, 0.0], if t.abs() > 1e-12 { vec![-r / t] } else { vec![] })
    }
    pub fn sphere(f: Frame, r: f64) -> Surf {
        Surf::new(Sk::Sphere(f, r), [0.0, TAU, -FRAC_PI_2, FRAC_PI_2], [TAU, 0.0], vec![-FRAC_PI_2, FRAC_PI_2])
    }
    pub fn torus(f: Frame, r: f64, tube: f64) -> Surf {
        Surf::new(Sk::Torus(f, r, tube), [0.0, TAU, 0.0, TAU], [TAU, TAU], vec![])
    }
    /// `p` (and the weights): all v of the first u, then of the next.
    pub fn bspline(du: usize, dv: usize, nu: usize, p: Vec<V3>, ku: Vec<f64>, kv: Vec<f64>, w: Option<Vec<f64>>) -> Option<Surf> {
        let nv = p.len().checked_div(nu)?;
        if nu * nv != p.len() || !knots_ok(&ku, nu, du) || !knots_ok(&kv, nv, dv) || w.as_ref().is_some_and(|w| w.len() != p.len()) {
            return None;
        }
        let dom = [ku[du], ku[nu], kv[dv], kv[nv]];
        // Closed when the first and the last row are the same.
        let same = |a: V3, b: V3| dist(a, b) < 1e-9 * (1.0 + len(a));
        let round_u = (0..nv).all(|j| same(p[j], p[(nu - 1) * nv + j]));
        let round_v = (0..nu).all(|i| same(p[i * nv], p[i * nv + nv - 1]));
        let period = [if round_u { dom[1] - dom[0] } else { 0.0 }, if round_v { dom[3] - dom[2] } else { 0.0 }];
        Some(Surf::new(Sk::Spline { du, dv, nu, nv, p, ku, kv, w }, dom, period, vec![]))
    }
    /// About the axis `d` through `a`.
    pub fn turned(c: Rc<Curve>, a: V3, d: V3, u: [f64; 2]) -> Surf {
        let f = Frame::new(a, d, None);
        let (whole, r) = ((u[1] - u[0] - TAU).abs() < 1e-9, c.range);
        Surf::new(Sk::Turned { c, f }, [u[0], u[1], r[0], r[1]], [if whole { TAU } else { 0.0 }, 0.0], vec![])
    }
    pub fn swept(c: Rc<Curve>, d: V3, v: [f64; 2]) -> Surf {
        let (r, p) = (c.range, c.period);
        Surf::new(Sk::Swept { c, d }, [r[0], r[1], v[0], v[1]], [p, 0.0], vec![])
    }
    pub fn ruled(a: Rc<Curve>, b: Rc<Curve>, flip: bool) -> Surf {
        Surf::new(Sk::Ruled { a, b, flip }, [0.0, 1.0, 0.0, 1.0], [0.0; 2], vec![])
    }
    pub fn moved(s: Surf, m: Option<M4>) -> Surf {
        match m {
            Some(m) => {
                let (dom, period, poles) = (s.dom, s.period, s.poles.clone());
                Surf::new(Sk::Moved { s: Rc::new(s), m, back: m.invert() }, dom, period, poles)
            }
            None => s,
        }
    }

    fn at(&self, u: f64, v: f64) -> V3 {
        match &self.kind {
            Sk::Plane(f) => f.from(u, v, 0.0),
            Sk::Cylinder(f, r) => f.from(r * u.cos(), r * u.sin(), v),
            Sk::Cone(f, r, t) => f.from((r + v * t) * u.cos(), (r + v * t) * u.sin(), v),
            Sk::Sphere(f, r) => f.from(r * v.cos() * u.cos(), r * v.cos() * u.sin(), r * v.sin()),
            Sk::Torus(f, r, q) => f.from((r + q * v.cos()) * u.cos(), (r + q * v.cos()) * u.sin(), q * v.sin()),
            Sk::Spline { du, dv, nu, nv, p, ku, kv, w } => {
                let (u, v) = (self.wrap(u, 0), self.wrap(v, 1));
                let (su, sv) = (span(nu - 1, *du, u, ku), span(nv - 1, *dv, v, kv));
                let (bu, bv) = (basis(su, u, *du, ku), basis(sv, v, *dv, kv));
                let (mut o, mut sum) = ([0.0; 3], 0.0);
                for (i, bu) in bu.iter().enumerate().take(du + 1) {
                    for (j, bv) in bv.iter().enumerate().take(dv + 1) {
                        let k = (su - du + i) * nv + sv - dv + j;
                        let wk = w.as_ref().map_or(1.0, |w| w[k]) * bu * bv;
                        o = add(o, mul(p[k], wk));
                        sum += wk;
                    }
                }
                if sum != 0.0 { mul(o, 1.0 / sum) } else { o }
            }
            Sk::Turned { c, f } => {
                let (l, (s, k)) = (f.to(c.at(v)), u.sin_cos());
                f.from(l[0] * k - l[1] * s, l[0] * s + l[1] * k, l[2])
            }
            Sk::Swept { c, d } => add(c.at(u), mul(*d, v)),
            Sk::Ruled { a, b, flip } => {
                let on = |c: &Curve, t: f64| c.at(c.range[0] + (c.range[1] - c.range[0]) * t);
                add(mul(on(a, u), 1.0 - v), mul(on(b, if *flip { 1.0 - u } else { u }), v))
            }
            Sk::Moved { s, m, .. } => m.point(s.at(u, v)),
        }
    }

    /// Into the domain: a closed surface goes on, another one ends.
    fn wrap(&self, x: f64, axis: usize) -> f64 {
        let (lo, hi, p) = (self.dom[axis * 2], self.dom[axis * 2 + 1], self.period[axis]);
        if p > 0.0 && (x < lo || x > hi) { lo + (x - lo).rem_euclid(p) } else { x.clamp(lo, hi) }
    }

    fn project(&self, p: V3, hint: Option<[f64; 2]>) -> [f64; 2] {
        match &self.kind {
            Sk::Plane(f) => {
                let l = f.to(p);
                [l[0], l[1]]
            }
            Sk::Cylinder(f, _) | Sk::Cone(f, ..) => {
                let l = f.to(p);
                [l[1].atan2(l[0]), l[2]]
            }
            Sk::Sphere(f, _) => {
                let l = f.to(p);
                [l[1].atan2(l[0]), l[2].atan2(l[0].hypot(l[1]))]
            }
            Sk::Torus(f, r, _) => {
                let l = f.to(p);
                [l[1].atan2(l[0]), l[2].atan2(l[0].hypot(l[1]) - r)]
            }
            Sk::Turned { c, f } => {
                // Heights and distances from the axis are the curve's own.
                let l = f.to(p);
                let flat = |q: V3| {
                    let l = f.to(q);
                    [l[0].hypot(l[1]), 0.0, l[2]]
                };
                let v = closest_on(&|t| flat(c.at(t)), c.range, flat(p), hint.map(|h| h[1]));
                let k = f.to(c.at(v));
                [l[1].atan2(l[0]) - k[1].atan2(k[0]), v]
            }
            Sk::Swept { c, d } => {
                let dd = dot(*d, *d).max(1e-300);
                let flat = |q: V3| sub(q, mul(*d, dot(q, *d) / dd));
                let u = if c.finite() { closest_on(&|t| flat(c.at(t)), c.range, flat(p), hint.map(|h| h[0])) } else { c.closest(p, None) };
                [u, dot(sub(p, c.at(u)), *d) / dd]
            }
            Sk::Moved { s, back, .. } => s.project(back.point(p), hint),
            Sk::Spline { .. } | Sk::Ruled { .. } => self.newton(p, hint),
        }
    }

    fn newton(&self, p: V3, hint: Option<[f64; 2]>) -> [f64; 2] {
        let d = self.dom;
        let [mut u, mut v] = hint.unwrap_or_else(|| {
            let seeds = self.seeds.get_or_init(|| {
                let at = |k: usize, n: usize| (d[0] + (d[1] - d[0]) * k as f64 / 24.0, d[2] + (d[3] - d[2]) * n as f64 / 24.0);
                (0..625).map(|k| at(k % 25, k / 25)).map(|(u, v)| ([u, v], self.at(u, v))).collect()
            });
            seeds.iter().min_by(|a, b| dist(a.1, p).total_cmp(&dist(b.1, p))).map_or([d[0], d[2]], |s| s.0)
        });
        let (hu, hv) = ((d[1] - d[0]) * 1e-6, (d[3] - d[2]) * 1e-6);
        let keep = |x: f64, k: usize| if self.period[k] > 0.0 { x } else { x.clamp(d[k * 2], d[k * 2 + 1]) };
        for _ in 0..40 {
            let r = sub(self.at(u, v), p);
            let (su, sv) = self.slopes(u, v, hu, hv);
            let (a, b, c) = (dot(su, su), dot(su, sv), dot(sv, sv));
            let (ga, gb, det) = (dot(su, r), dot(sv, r), a * c - b * b);
            if det.is_nan() || det.abs() <= 1e-300 {
                break;
            }
            let (nu, nv) = (keep(u - (c * ga - b * gb) / det, 0), keep(v - (a * gb - b * ga) / det, 1));
            let done = (nu - u).abs() < hu * 1e-4 && (nv - v).abs() < hv * 1e-4;
            (u, v) = (nu, nv);
            if done {
                break;
            }
        }
        [u, v]
    }

    /// Along u and along v; one-sided where the surface ends.
    fn slopes(&self, u: f64, v: f64, hu: f64, hv: f64) -> (V3, V3) {
        let side = |x: f64, h: f64, k: usize| if self.period[k] > 0.0 { (x - h, x + h) } else { ((x - h).max(self.dom[k * 2]), (x + h).min(self.dom[k * 2 + 1])) };
        let ((a, b), (c, d)) = (side(u, hu, 0), side(v, hv, 1));
        (mul(sub(self.at(b, v), self.at(a, v)), 1.0 / (b - a)), mul(sub(self.at(u, d), self.at(u, c)), 1.0 / (d - c)))
    }

    /// Pieces along u and v over a part of it.
    fn grid(&self, b: [f64; 4]) -> [usize; 2] {
        let arcs = |a: f64| arc_count(a).min(MAX_GRID);
        match &self.kind {
            Sk::Plane(_) => [1, 1],
            Sk::Cylinder(..) | Sk::Cone(..) => [arcs(b[1] - b[0]), 1],
            Sk::Sphere(..) | Sk::Torus(..) => [arcs(b[1] - b[0]), arcs(b[3] - b[2])],
            Sk::Moved { s, .. } => s.grid(b),
            _ => [self.bends(b, false), self.bends(b, true)],
        }
    }
    /// Over 13 lines along one side: how far the most bent one turns.
    fn bends(&self, b: [f64; 4], along_v: bool) -> usize {
        const N: usize = 12;
        let at = |k: usize, t: f64| {
            let (s, t) = (k as f64 / N as f64, t / N as f64);
            let (s, t) = if along_v { (s, t) } else { (t, s) };
            self.at(b[0] + (b[1] - b[0]) * s, b[2] + (b[3] - b[2]) * t)
        };
        let turn = |k: usize| (0..N).map(|m| bend(at(k, m as f64), at(k, m as f64 + 0.5), at(k, m as f64 + 1.0))).filter(|a| *a > 1e-4).sum::<f64>();
        let most = (0..=N).map(turn).fold(0.0, f64::max);
        ((most / ANGLE - 1e-9).ceil().max(1.0) as usize).min(MAX_GRID)
    }
}

// ---------------------------------------------------------------- faces

pub struct Edge {
    pub curve: Rc<Curve>,
    /// Where it begins and ends; None: the whole curve.
    pub ends: Option<(V3, V3)>,
    /// Runs the curve's way.
    pub sense: bool,
    /// The curve is in the surface's (u, v), as x and y.
    pub flat: bool,
    pub cut: OnceCell<Vec<V3>>,
}

impl Edge {
    pub fn new(curve: Rc<Curve>, ends: Option<(V3, V3)>, sense: bool, flat: bool) -> Rc<Edge> {
        Rc::new(Edge { curve, ends, sense, flat, cut: OnceCell::new() })
    }

    /// Its points, from the first end to the second.
    fn points(&self) -> &[V3] {
        self.cut.get_or_init(|| {
            let c = &self.curve;
            let [mut a, mut b] = c.range;
            if let Some((p, q)) = self.ends {
                let closed = dist(p, q) < 1e-9 * (1.0 + len(p));
                if c.period > 0.0 {
                    a = c.closest(p, None);
                    b = if closed { a } else { c.closest(q, None) };
                    if self.sense && b <= a + 1e-12 {
                        b += c.period;
                    } else if !self.sense && b >= a - 1e-12 {
                        b -= c.period;
                    }
                } else if closed && c.finite() {
                    if !self.sense {
                        (a, b) = (b, a);
                    }
                } else {
                    a = c.closest(p, None);
                    b = c.closest(q, None);
                }
            }
            if !a.is_finite() || !b.is_finite() {
                return Vec::new();
            }
            let mut v: Vec<V3> = if a == b { vec![c.at(a); 2] } else { c.steps(a, b).into_iter().map(|t| c.at(t)).collect() };
            if let (Some((p, q)), [first, .., last]) = (self.ends, &mut v[..]) {
                (*first, *last) = (p, q);
            }
            v
        })
    }
}

pub struct Loop {
    /// Each with whether it is run forwards.
    pub edges: Vec<(Rc<Edge>, bool)>,
    /// None: the file does not say.
    pub outer: Option<bool>,
}

pub struct Face {
    pub surf: Rc<Surf>,
    pub loops: Vec<Loop>,
    pub sense: bool,
}

#[derive(Clone)]
struct Ring {
    p: Vec<V3>,
    uv: Vec<[f64; 2]>,
    outer: Option<bool>,
}

fn area(l: &[[f64; 2]]) -> f64 {
    (0..l.len()).map(|i| (l[i], l[(i + 1) % l.len()])).map(|(p, q)| p[0] * q[1] - q[0] * p[1]).sum::<f64>() * 0.5
}

fn inside(p: [f64; 2], loops: &[Vec<[f64; 2]>]) -> bool {
    let mut c = false;
    for l in loops {
        for i in 0..l.len() {
            let (a, b) = (l[i], l[(i + 1) % l.len()]);
            if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
                c = !c;
            }
        }
    }
    c
}

/// x brought within half a period of `to`.
fn unwrap(x: f64, to: f64, period: f64) -> f64 {
    if period > 0.0 && to.is_finite() { x + period * ((to - x) / period).round() } else { x }
}

/// The next point that is not on a pole, going `step` (forwards or backwards) from i.
fn off_pole(pole: &[bool], i: usize, step: usize) -> usize {
    let n = pole.len();
    let mut k = (i + step) % n;
    while pole[k] && k != i {
        k = (k + step) % n;
    }
    k
}

impl Face {
    /// Points and triangles; None when it could not be cut up.
    pub fn mesh(&self) -> Option<(Vec<V3>, Vec<[usize; 3]>)> {
        let s = &*self.surf;
        let [pu, pv] = s.period;
        let is_pole = |v: f64| s.poles.iter().any(|p| (v - p).abs() < 1e-9 * (1.0 + p.abs()));
        let turn = if self.sense { 1.0 } else { -1.0 };

        // 1. The loops, in space and in (u, v).
        let mut rings: Vec<Ring> = Vec::new();
        for l in &self.loops {
            let (mut r, mut hint) = (Ring { p: vec![], uv: vec![], outer: l.outer }, None::<[f64; 2]>);
            for (e, fwd) in &l.edges {
                let pts = e.points();
                let n = pts.len();
                for k in 0..n.saturating_sub(1) {
                    let q = pts[if *fwd { k } else { n - 1 - k }];
                    let (p, uv) = if e.flat {
                        (s.at(q[0], q[1]), [q[0], q[1]])
                    } else {
                        let mut uv = s.project(q, hint);
                        if let Some(h) = hint {
                            uv = [unwrap(uv[0], h[0], pu), unwrap(uv[1], h[1], pv)];
                        }
                        (q, uv)
                    };
                    if !uv.iter().all(|v| v.is_finite()) {
                        return None;
                    }
                    r.p.push(p);
                    r.uv.push(uv);
                    if !is_pole(uv[1]) {
                        hint = Some(uv);
                    }
                }
            }
            if r.p.len() >= 2 {
                rings.push(r);
            }
        }

        // 2. At a pole u is free; the runs between poles may be a period off (a seam run
        // both ways): the placing with the right turn and the largest area.
        for r in rings.iter_mut().filter(|_| pu > 0.0) {
            let pole: Vec<bool> = r.uv.iter().map(|q| is_pole(q[1])).collect();
            if !pole.contains(&true) || !pole.contains(&false) {
                continue;
            }
            let mut run = vec![0usize; pole.len()];
            let mut runs = 0;
            for i in 0..pole.len() {
                if !pole[i] {
                    if i == 0 || pole[i - 1] {
                        runs += 1;
                    }
                    run[i] = runs - 1;
                }
            }
            if runs > 1 && !pole[0] && !pole[pole.len() - 1] {
                runs -= 1;
                run.iter_mut().filter(|k| **k == runs).for_each(|k| *k = 0);
            }
            if runs < 2 {
                continue;
            }
            let want = r.outer.map(|o| if o { turn } else { -turn });
            let mut best: Option<(f64, Vec<[f64; 2]>)> = None;
            for c in 0..3usize.pow((runs - 1).min(5) as u32) {
                let trial: Vec<[f64; 2]> = r.uv.iter().enumerate().map(|(i, q)| {
                    let k = run[i];
                    let shift = if pole[i] || k == 0 || k > 5 { 0.0 } else { (c / 3usize.pow(k as u32 - 1) % 3) as f64 - 1.0 };
                    [q[0] + shift * pu, q[1]]
                }).collect();
                let mut line = Vec::new();
                for i in 0..pole.len() {
                    if pole[i] {
                        line.push([trial[off_pole(&pole, i, pole.len() - 1)][0], trial[i][1]]);
                        line.push([trial[off_pole(&pole, i, 1)][0], trial[i][1]]);
                    } else {
                        line.push(trial[i]);
                    }
                }
                let a = area(&line);
                let score = want.map_or(0.0, |w| if a * w > 0.0 { 1e9 } else { -1e9 }) + a.abs();
                if best.as_ref().is_none_or(|b| score > b.0) {
                    best = Some((score, trial));
                }
            }
            if let Some((_, uv)) = best {
                r.uv = uv;
            }
        }

        // 3. A pole is a point in space but a line in (u, v).
        for r in rings.iter_mut() {
            let pole: Vec<bool> = r.uv.iter().map(|q| is_pole(q[1])).collect();
            if !pole.contains(&true) || !pole.contains(&false) {
                continue;
            }
            let mut o = Ring { p: vec![], uv: vec![], outer: r.outer };
            for i in 0..pole.len() {
                if !pole[i] {
                    o.p.push(r.p[i]);
                    o.uv.push(r.uv[i]);
                    continue;
                }
                let (a, b) = (r.uv[off_pole(&pole, i, pole.len() - 1)][0], r.uv[off_pole(&pole, i, 1)][0]);
                let n = arc_count(b - a);
                for k in 0..=n {
                    o.p.push(r.p[i]);
                    o.uv.push([a + (b - a) * k as f64 / n as f64, r.uv[i][1]]);
                }
            }
            *r = o;
        }

        // 4. Loops that go around: two are joined along a seam, one is closed along a
        // pole or the surface's end.
        let (mut regions, mut around): (Vec<Ring>, Vec<(Ring, usize, f64)>) = (vec![], vec![]);
        for r in rings {
            let (a, b) = (r.uv[0], r.uv[r.uv.len() - 1]);
            if pu > 0.0 && (b[0] - a[0]).abs() > pu * 0.5 {
                around.push((r, 0, (b[0] - a[0]).signum()));
            } else if pv > 0.0 && (b[1] - a[1]).abs() > pv * 0.5 {
                around.push((r, 1, (b[1] - a[1]).signum()));
            } else {
                regions.push(r);
            }
        }
        // The points between the last one and `to`: a seam is as bent as the surface.
        let seam = |r: &mut Ring, to: [f64; 2]| {
            let from = r.uv[r.uv.len() - 1];
            let [nu, nv] = s.grid([from[0].min(to[0]), from[0].max(to[0]), from[1].min(to[1]), from[1].max(to[1])]);
            let n = nu.max(nv);
            for k in 1..n {
                let t = k as f64 / n as f64;
                let q = [from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t];
                r.uv.push(q);
                r.p.push(s.at(q[0], q[1]));
            }
        };
        let mean = |(r, ax, _): &(Ring, usize, f64)| r.uv.iter().map(|q| q[1 - ax]).sum::<f64>() / r.uv.len() as f64;
        around.sort_by(|a, b| mean(a).total_cmp(&mean(b)));
        while around.len() >= 2 {
            let (mut a, ax, da) = around.remove(0);
            let i = around.iter().position(|b| b.1 == ax && b.2 == -da).unwrap_or(0);
            let (mut b, _, db) = around.remove(i);
            if db == da {
                b.p.reverse();
                b.uv.reverse();
            }
            let period = s.period[ax];
            // b begins where a ends, one period on.
            let to = a.uv[0][ax] + da * period;
            let gap = |q: &[f64; 2]| (unwrap(q[ax], to, period) - to).abs();
            let first = (0..b.uv.len()).min_by(|i, k| gap(&b.uv[*i]).total_cmp(&gap(&b.uv[*k]))).unwrap_or(0);
            b.p.rotate_left(first);
            b.uv.rotate_left(first);
            // Both ends of the seam, so that the band reaches all the way round.
            let mut end = a.uv[0];
            end[ax] = to;
            a.uv.push(end);
            a.p.push(a.p[0]);
            let mut last = to;
            for q in &mut b.uv {
                q[ax] = unwrap(q[ax], last, period);
                last = q[ax];
            }
            let mut end = b.uv[0];
            end[ax] -= da * period;
            b.uv.push(end);
            b.p.push(b.p[0]);
            seam(&mut a, b.uv[0]);
            a.p.append(&mut b.p);
            a.uv.append(&mut b.uv);
            let home = a.uv[0];
            seam(&mut a, home);
            regions.push(a);
        }
        if let Some((mut r, ax, d)) = around.pop() {
            let mut end = r.uv[0];
            end[ax] += d * s.period[ax];
            r.uv.push(end);
            r.p.push(r.p[0]);
            let ends = [s.dom[2 - ax * 2], s.dom[3 - ax * 2]];
            let lines = if ax == 0 { &s.poles[..] } else { &[] };
            let want = turn * if r.outer == Some(false) { -1.0 } else { 1.0 };
            let mut best: Option<(f64, Ring)> = None;
            for v in lines.iter().copied().chain(ends).filter(|v| v.is_finite()) {
                let (a, b, mut o) = (end[ax], r.uv[0][ax], r.clone());
                let n = arc_count((b - a) / s.period[ax] * TAU);
                seam(&mut o, if ax == 0 { [a, v] } else { [v, a] });
                for k in 0..=n {
                    let x = a + (b - a) * k as f64 / n as f64;
                    let q = if ax == 0 { [x, v] } else { [v, x] };
                    o.uv.push(q);
                    o.p.push(s.at(q[0], q[1]));
                }
                let home = o.uv[0];
                seam(&mut o, home);
                let a = area(&o.uv);
                let score = if a * want > 0.0 { 1e9 } else { -1e9 } + a.abs();
                if a != 0.0 && best.as_ref().is_none_or(|b| score > b.0) {
                    best = Some((score, o));
                }
            }
            regions.push(best?.1);
        }
        if regions.is_empty() {
            // No edges: all of it.
            let d = s.dom;
            if !self.loops.is_empty() || !d.iter().all(|v| v.is_finite()) {
                return None;
            }
            let [nu, nv] = s.grid(d);
            let (u, v) = (|i: usize| d[0] + (d[1] - d[0]) * i as f64 / nu as f64, |j: usize| d[2] + (d[3] - d[2]) * j as f64 / nv as f64);
            let mut uv: Vec<[f64; 2]> = (0..nu).map(|i| [u(i), d[2]]).collect();
            uv.extend((0..nv).map(|j| [d[1], v(j)]));
            uv.extend((1..=nu).rev().map(|i| [u(i), d[3]]));
            uv.extend((1..=nv).rev().map(|j| [d[0], v(j)]));
            regions.push(Ring { p: uv.iter().map(|q| s.at(q[0], q[1])).collect(), uv, outer: None });
        }

        // 5. u and v scaled so that a step means about the same length both ways.
        let mut b = [INF, -INF, INF, -INF];
        for q in regions.iter().flat_map(|r| &r.uv) {
            b = [b[0].min(q[0]), b[1].max(q[0]), b[2].min(q[1]), b[3].max(q[1])];
        }
        let (bu, bv) = (b[1] - b[0], b[3] - b[2]);
        if !(bu > 0.0 && bv > 0.0) {
            return None;
        }
        let (mut ku, mut kv) = (0.0, 0.0);
        for k in 0..25 {
            let (u, v) = (b[0] + bu * (k % 5) as f64 / 4.0, b[2] + bv * (k / 5) as f64 / 4.0);
            let (su, sv) = s.slopes(u, v, bu * 1e-4, bv * 1e-4);
            ku += len(su) / 25.0;
            kv += len(sv) / 25.0;
        }
        let ok = |k: f64| if k.is_finite() && k > 0.0 { k } else { 1.0 };
        let (ku, kv) = (ok(ku), ok(kv));

        // 6. The loops' points, each once, then those inside.
        let unit = 1e9 / (bu * ku + bv * kv);
        let (mut q2, mut q3, mut segs, mut loops) = (Vec::<[f64; 2]>::new(), Vec::<V3>::new(), Vec::new(), Vec::new());
        let mut known: FxMap<(u64, u64), usize> = FxMap::default();
        for r in &regions {
            let mut ids: Vec<usize> = Vec::new();
            for (p, uv) in r.p.iter().zip(&r.uv) {
                let q = [(uv[0] - b[0]) * ku, (uv[1] - b[2]) * kv];
                let i = *known.entry(((q[0] * unit).round() as u64, (q[1] * unit).round() as u64)).or_insert_with(|| {
                    q2.push(q);
                    q3.push(*p);
                    q2.len() - 1
                });
                if ids.last() != Some(&i) {
                    ids.push(i);
                }
            }
            while ids.len() > 1 && ids.first() == ids.last() {
                ids.pop();
            }
            if ids.len() >= 3 {
                segs.extend((0..ids.len()).map(|i| [ids[i], ids[(i + 1) % ids.len()]]));
                loops.push(ids.iter().map(|i| q2[*i]).collect::<Vec<_>>());
            }
        }
        if loops.is_empty() {
            return None;
        }
        let [mut nu, mut nv] = s.grid(b);
        // Bent one way only: a plain band needs nothing inside; around a hole, square cells.
        if (nu > 1) != (nv > 1) {
            let cells = |long: f64, cell: f64| ((long / cell).round() as usize).clamp(1, MAX_GRID);
            if loops.len() == 1 {
                (nu, nv) = (1, 1);
            } else if nu > 1 {
                nv = cells(bv * kv, bu * ku / nu as f64);
            } else {
                nu = cells(bu * ku, bv * kv / nv as f64);
            }
        }
        if nu > 1 || nv > 1 {
            let (dx, dy) = (bu * ku / nu as f64, bv * kv / nv as f64);
            let keep = 0.35 * if nu == 1 { dy } else if nv == 1 { dx } else { dx.min(dy) };
            // The edges by rows of height `keep`: only those near a point are looked at.
            let rows = ((bv * kv / keep) as usize + 1).min(4096);
            let row = |y: f64| ((y / (bv * kv) * rows as f64) as usize).min(rows - 1);
            let mut near: Vec<Vec<[usize; 2]>> = vec![Vec::new(); rows];
            for g in &segs {
                let (y0, y1) = (q2[g[0]][1].min(q2[g[1]][1]), q2[g[0]][1].max(q2[g[1]][1]));
                for r in &mut near[row((y0 - keep).max(0.0))..=row(y1 + keep)] {
                    r.push(*g);
                }
            }
            for i in (nu > 1) as usize..nu {
                for j in (nv > 1) as usize..nv {
                    let mid = |k: usize, n: usize| if n > 1 { k as f64 / n as f64 } else { 0.5 };
                    let (u, v) = (bu * mid(i, nu), bv * mid(j, nv));
                    let q = [u * ku, v * kv];
                    let close = near[row(q[1])].iter().any(|g| {
                        let (a, c) = (q2[g[0]], q2[g[1]]);
                        let (dx, dy) = (c[0] - a[0], c[1] - a[1]);
                        let t = (((q[0] - a[0]) * dx + (q[1] - a[1]) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                        (q[0] - a[0] - t * dx).hypot(q[1] - a[1] - t * dy) < keep
                    });
                    if !close && inside(q, &loops) {
                        q2.push(q);
                        q3.push(s.at(b[0] + u, b[2] + v));
                    }
                }
            }
        }
        let mut t = fill(&q2, &segs, &loops)?;
        if !self.sense {
            t.iter_mut().for_each(|t| t.swap(1, 2));
        }
        Some((q3, t))
    }
}

// ---------------------------------------------------------------- triangulation

/// Triangles over the points inside the loops (even-odd), none crossing a segment.
pub fn fill(p: &[[f64; 2]], segs: &[[usize; 2]], loops: &[Vec<[f64; 2]>]) -> Option<Vec<[usize; 3]>> {
    let mut t = Cdt::new(p)?;
    for i in 0..p.len() {
        t.insert(i as u32);
    }
    for s in segs {
        t.force(s[0] as u32, s[1] as u32);
    }
    let n = p.len() as u32;
    let all = t.tris.iter().filter(|t| t[0] != DEAD && t.iter().all(|i| *i < n)).map(|t| t.map(|i| i as usize));
    Some(all.filter(|t| inside(std::array::from_fn(|k| (p[t[0]][k] + p[t[1]][k] + p[t[2]][k]) / 3.0), loops)).collect())
}

const DEAD: u32 = u32::MAX;

/// Constrained Delaunay triangulation: points one by one with Lawson's flips, missing
/// segments by Sloan's flips.
struct Cdt {
    p: Vec<[f64; 2]>,
    tris: Vec<[u32; 3]>,
    /// Directed edge to its triangle.
    edge: FxMap<(u32, u32), u32>,
    fixed: FxMap<(u32, u32), ()>,
    /// Points left out: in the same place as another.
    same: FxMap<u32, u32>,
    last: u32,
}

fn pair(a: u32, b: u32) -> (u32, u32) {
    (a.min(b), a.max(b))
}

impl Cdt {
    fn new(p: &[[f64; 2]]) -> Option<Cdt> {
        let mut b = [INF, -INF, INF, -INF];
        for q in p {
            b = [b[0].min(q[0]), b[1].max(q[0]), b[2].min(q[1]), b[3].max(q[1])];
        }
        let s = (b[1] - b[0]).max(b[3] - b[2]);
        if !(s > 0.0 && s.is_finite()) {
            return None;
        }
        let mut x: Vec<[f64; 2]> = p.iter().map(|q| [(q[0] - (b[0] + b[1]) * 0.5) / s, (q[1] - (b[2] + b[3]) * 0.5) / s]).collect();
        let n = x.len() as u32;
        x.extend([[-20.0, -20.0], [20.0, -20.0], [0.0, 20.0]]);
        let mut t = Cdt { p: x, tris: Vec::new(), edge: FxMap::default(), fixed: FxMap::default(), same: FxMap::default(), last: 0 };
        t.add(n, n + 1, n + 2);
        Some(t)
    }

    fn orient(&self, a: u32, b: u32, c: u32) -> f64 {
        let [a, b, c] = [a, b, c].map(|i| self.p[i as usize]);
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    }
    fn in_circle(&self, a: u32, b: u32, c: u32, d: u32) -> f64 {
        let d = self.p[d as usize];
        let [a, b, c] = [a, b, c].map(|i| [self.p[i as usize][0] - d[0], self.p[i as usize][1] - d[1]]);
        let sq = |a: [f64; 2]| a[0] * a[0] + a[1] * a[1];
        sq(a) * (b[0] * c[1] - c[0] * b[1]) - sq(b) * (a[0] * c[1] - c[0] * a[1]) + sq(c) * (a[0] * b[1] - b[0] * a[1])
    }
    fn add(&mut self, a: u32, b: u32, c: u32) {
        let t = self.tris.len() as u32;
        self.tris.push([a, b, c]);
        self.edge.insert((a, b), t);
        self.edge.insert((b, c), t);
        self.edge.insert((c, a), t);
        self.last = t;
    }
    fn remove(&mut self, t: u32) {
        let [a, b, c] = self.tris[t as usize];
        for e in [(a, b), (b, c), (c, a)] {
            if self.edge.get(&e) == Some(&t) {
                self.edge.remove(&e);
            }
        }
        self.tris[t as usize] = [DEAD; 3];
    }
    /// The triangles left and right of an edge, and their corners across it.
    fn across(&self, a: u32, b: u32) -> Option<(u32, u32, u32, u32)> {
        let (t, u) = (*self.edge.get(&(a, b))?, *self.edge.get(&(b, a))?);
        let third = |t: u32| self.tris[t as usize].into_iter().find(|v| *v != a && *v != b);
        Some((t, u, third(t)?, third(u)?))
    }

    fn legalize(&mut self, mut todo: Vec<(u32, u32)>) {
        // Rounding could turn an edge back and forth for ever.
        for _ in 0..200_000 {
            let Some((a, b)) = todo.pop() else { return };
            if self.fixed.contains_key(&pair(a, b)) {
                continue;
            }
            let Some((t, u, c, d)) = self.across(a, b) else { continue };
            if self.in_circle(a, b, c, d) > 1e-18 && self.orient(c, a, d) > 1e-15 && self.orient(c, d, b) > 1e-15 {
                self.remove(t);
                self.remove(u);
                self.add(c, a, d);
                self.add(c, d, b);
                todo.extend([(a, d), (d, b), (b, c), (c, a)]);
            }
        }
    }

    fn locate(&self, p: u32) -> Option<u32> {
        const E: f64 = -1e-14;
        let mut t = self.last;
        for _ in 0..self.tris.len() + 10 {
            let [a, b, c] = self.tris[t as usize];
            let out = [(a, b), (b, c), (c, a)].into_iter().find(|(a, b)| self.orient(*a, *b, p) < E);
            match out.map(|(a, b)| self.edge.get(&(b, a))) {
                None => return Some(t),
                Some(Some(n)) => t = *n,
                Some(None) => break,
            }
        }
        (0..self.tris.len() as u32).find(|t| {
            let [a, b, c] = self.tris[*t as usize];
            a != DEAD && self.orient(a, b, p) >= E && self.orient(b, c, p) >= E && self.orient(c, a, p) >= E
        })
    }

    fn insert(&mut self, i: u32) {
        let Some(t) = self.locate(i) else { return };
        let [a, b, c] = self.tris[t as usize];
        let q = self.p[i as usize];
        if let Some(s) = [a, b, c].into_iter().find(|v| (self.p[*v as usize][0] - q[0]).hypot(self.p[*v as usize][1] - q[1]) < 1e-13) {
            self.same.insert(i, s);
            return;
        }
        let on = [(a, b), (b, c), (c, a)].into_iter().find(|(a, b)| self.orient(*a, *b, i).abs() <= 1e-14);
        if let Some((p, q, (t, u, r, s))) = on.and_then(|(p, q)| Some((p, q, self.across(p, q)?))) {
            self.remove(t);
            self.remove(u);
            self.add(p, i, r);
            self.add(i, q, r);
            self.add(q, i, s);
            self.add(i, p, s);
            self.legalize(vec![(r, p), (q, r), (s, q), (p, s)]);
        } else {
            self.remove(t);
            self.add(a, b, i);
            self.add(b, c, i);
            self.add(c, a, i);
            self.legalize(vec![(a, b), (b, c), (c, a)]);
        }
    }

    fn crosses(&self, a: u32, b: u32, c: u32, d: u32) -> bool {
        a != c && a != d && b != c && b != d && self.orient(a, b, c) * self.orient(a, b, d) < 0.0 && self.orient(c, d, a) * self.orient(c, d, b) < 0.0
    }

    /// Makes a-b an edge by turning those that cross it.
    fn force(&mut self, a: u32, b: u32) {
        let real = |i: u32| self.same.get(&i).copied().unwrap_or(i);
        let (a, b) = (real(a), real(b));
        if a == b {
            return;
        }
        if self.edge.contains_key(&(a, b)) || self.edge.contains_key(&(b, a)) {
            self.fixed.insert(pair(a, b), ());
            return;
        }
        let mut todo: std::collections::VecDeque<(u32, u32)> = self.edge.keys().copied().filter(|(p, q)| p < q && self.crosses(a, b, *p, *q)).collect();
        let mut made = Vec::new();
        // Quadratic at worst.
        for _ in 0..(todo.len() * todo.len()).clamp(20_000, 20_000_000) {
            let Some((p, q)) = todo.pop_front() else { break };
            let Some((t, u, r, s)) = self.across(p, q) else { continue };
            // Only a convex pair can be turned; the others wait.
            if self.orient(r, p, s) <= 0.0 || self.orient(s, q, r) <= 0.0 {
                todo.push_back((p, q));
                continue;
            }
            self.remove(t);
            self.remove(u);
            self.add(r, p, s);
            self.add(r, s, q);
            if self.crosses(a, b, r, s) {
                todo.push_back((r, s));
            } else {
                made.push((r, s));
            }
        }
        self.fixed.insert(pair(a, b), ());
        self.legalize(made);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total(m: &(Vec<V3>, Vec<[usize; 3]>)) -> f64 {
        m.1.iter().map(|t| len(cross(sub(m.0[t[1]], m.0[t[0]]), sub(m.0[t[2]], m.0[t[0]]))) * 0.5).sum()
    }
    fn face(surf: Surf, loops: Vec<Loop>) -> Face {
        Face { surf: Rc::new(surf), loops, sense: true }
    }
    fn circle(c: V3, z: V3, r: f64) -> Rc<Edge> {
        Edge::new(Rc::new(Curve::ellipse(Frame::new(c, z, Some([1.0, 0.0, 0.0])), r, r, [0.0, TAU])), Some((add(c, [r, 0.0, 0.0]), add(c, [r, 0.0, 0.0]))), true, false)
    }
    const Z: V3 = [0.0, 0.0, 1.0];

    /// Areas against the formulas; the pieces lie inside the round shape, so a little less.
    #[test]
    fn areas() {
        let f = Frame::new([1.0, 2.0, 3.0], [0.3, 0.2, 1.0], None);
        let check = |what: &str, f: Face, want: f64| {
            let got = total(&f.mesh().unwrap_or_else(|| panic!("{what}: nothing")));
            assert!(got < want * 1.0001 && got > want * 0.985, "{what}: {got}, expected {want}");
        };
        check("sphere", face(Surf::sphere(f, 2.0), vec![]), 16.0 * PI);
        check("torus", face(Surf::torus(f, 3.0, 1.0), vec![]), 12.0 * PI * PI);
        // A plate with a hole.
        let plate = Edge::new(Rc::new(Curve::poly(vec![[0., 0., 0.], [4., 0., 0.], [4., 4., 0.], [0., 4., 0.], [0., 0., 0.]]).unwrap()), None, true, false);
        let hole = vec![Loop { edges: vec![(plate, true)], outer: Some(true) }, Loop { edges: vec![(circle([2., 2., 0.], Z, 1.0), false)], outer: Some(false) }];
        let got = total(&face(Surf::plane(Frame::new([0.0; 3], Z, None)), hole).mesh().unwrap());
        assert!((got - (16.0 - PI)).abs() < 0.03, "{got}");
        // A tube between two circles, without a seam edge.
        let tube = vec![Loop { edges: vec![(circle([0., 0., 0.], Z, 1.0), true)], outer: None }, Loop { edges: vec![(circle([0., 0., 5.], Z, 1.0), false)], outer: None }];
        check("tube", face(Surf::cylinder(Frame::new([0.0; 3], Z, None), 1.0), tube), 10.0 * PI);
        // The upper half of a sphere, by one circle; a cone up to its tip.
        check("half sphere", face(Surf::sphere(Frame::new([0.0; 3], Z, None), 1.0), vec![Loop { edges: vec![(circle([0.0; 3], Z, 1.0), true)], outer: Some(true) }]), TAU);
        check("cone", face(Surf::cone(Frame::new([0.0; 3], Z, None), 1.0, -(0.5f64.atan())), vec![Loop { edges: vec![(circle([0.0; 3], Z, 1.0), true)], outer: Some(true) }]), PI * 5f64.sqrt());
        // A line turned about an axis, and one swept.
        let line = |a: V3, b: V3| Rc::new(Curve::line(a, sub(b, a), [0.0, 1.0]));
        check("turned", face(Surf::turned(line([1., 0., 0.], [1., 0., 2.]), [0.0; 3], Z, [0.0, TAU]), vec![]), 4.0 * PI);
        check("swept", face(Surf::swept(line([1., 0., 0.], [1., 3., 0.]), Z, [0.0, 2.0]), vec![]), 6.0);
    }

    #[test]
    fn rational_spline_is_a_circle() {
        let w = std::f64::consts::FRAC_1_SQRT_2;
        let c = Curve::bspline(2, vec![[1., 0., 0.], [1., 1., 0.], [0., 1., 0.]], vec![0., 0., 0., 1., 1., 1.], Some(vec![1., w, 1.])).unwrap();
        for p in c.points() {
            assert!((len(p) - 1.0).abs() < 1e-12);
        }
        let t = c.closest([0.6, 0.8, 0.0], None);
        assert!(dist(c.at(t), [0.6, 0.8, 0.0]) < 1e-6);
        assert!(Curve::bspline(2, vec![[0.0; 3]; 3], vec![0.0; 4], None).is_none());
    }
}
