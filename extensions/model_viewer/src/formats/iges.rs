//! IGES 5.3, text: trimmed and bounded surfaces, solids of faces and edges, free curves.
//! Offset and parametric spline surfaces are not read.

use super::brep::{Curve, Edge, Face, Frame, Loop, Surf};
use super::{Res, BAD, VARIANT};
use crate::geo::{Geo, Up};
use crate::math::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::TAU;
use std::rc::Rc;

/// Its parameters are numbers; strings and gaps count as 0.
struct Ent {
    kind: i64,
    form: i64,
    place: i64,
    /// Blank, subordinate... two digits each.
    status: i64,
    p: Vec<f64>,
}

impl Ent {
    fn n(&self, i: usize) -> f64 {
        self.p.get(i).copied().unwrap_or(0.0)
    }
    /// A pointer (or a count).
    fn i(&self, i: usize) -> i64 {
        self.n(i) as i64
    }
    fn count(&self, i: usize) -> usize {
        (self.n(i).max(0.0) as usize).min(self.p.len())
    }
    fn xyz(&self, i: usize) -> V3 {
        [self.n(i), self.n(i + 1), self.n(i + 2)]
    }
    fn some(&self, from: usize, n: usize) -> Option<&[f64]> {
        self.p.get(from..from.checked_add(n)?)
    }
    fn list(&self, from: usize, n: usize) -> impl Iterator<Item = i64> + '_ {
        self.p.iter().skip(from).take(n).map(|v| *v as i64)
    }
}

/// Values up to the end of the record; "3Habc" is a string of three.
fn tokens(s: &[u8], sep: u8, end: u8) -> Vec<Result<f64, String>> {
    let (mut out, mut i) = (Vec::new(), 0);
    while i < s.len() {
        while s.get(i) == Some(&b' ') {
            i += 1;
        }
        let digits = s[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && s.get(i + digits) == Some(&b'H') {
            let n: usize = String::from_utf8_lossy(&s[i..i + digits]).parse().unwrap_or(0);
            let from = i + digits + 1;
            let to = from.saturating_add(n).min(s.len());
            out.push(Err(String::from_utf8_lossy(&s[from..to]).into_owned()));
            i = to;
        }
        let n = s[i..].iter().position(|c| *c == sep || *c == end).unwrap_or(s.len() - i);
        if digits == 0 || i == 0 || !matches!(out.last(), Some(Err(_))) || n > 0 && !s[i..i + n].trim_ascii().is_empty() {
            let t = String::from_utf8_lossy(&s[i..i + n]).trim().replace(['D', 'd'], "E");
            out.push(Ok(t.parse().unwrap_or(0.0)));
        }
        i += n;
        if s.get(i) != Some(&sep) {
            break;
        }
        i += 1;
    }
    out
}

struct File {
    ents: BTreeMap<i64, Ent>,
    curves: RefCell<HashMap<i64, Option<Rc<Curve>>>>,
}

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    let (mut dir, mut params, mut global) = (Vec::new(), HashMap::<i64, Vec<u8>>::new(), Vec::new());
    let num = |b: &[u8]| std::str::from_utf8(b).ok().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
    for l in b.split(|c| *c == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).filter(|l| l.len() >= 73) {
        match l[72] {
            b'G' => global.extend_from_slice(&l[..72]),
            b'D' => dir.push(l),
            b'P' => params.entry(num(&l[64..72])).or_default().extend_from_slice(&l[..64]),
            b'B' | b'C' if dir.is_empty() => return Err(VARIANT),
            _ => {}
        }
    }
    if dir.is_empty() {
        return Err(BAD);
    }
    let sep = if global.starts_with(b"1H") { global.get(2).copied().unwrap_or(b',') } else { b',' };
    let end = match tokens(&global, sep, 0).get(1) {
        Some(Err(s)) if s.len() == 1 => s.as_bytes()[0],
        _ => b';',
    };
    let mut ents = BTreeMap::new();
    for (k, d) in dir.as_chunks::<2>().0.iter().enumerate() {
        g.check();
        let f = |l: usize, i: usize| num(&d[l][i * 8..i * 8 + 8]);
        let id = k as i64 * 2 + 1;
        let p = tokens(params.get(&id).map_or(&[], Vec::as_slice), sep, end);
        let p = p.into_iter().skip(1).map(|v| v.unwrap_or(0.0)).collect();
        ents.insert(id, Ent { kind: f(0, 0), form: f(1, 4), place: f(0, 6), status: f(0, 8), p });
    }
    let f = File { ents, curves: RefCell::default() };

    // What another entity points at is a part of it.
    let mut used = HashSet::new();
    for e in f.ents.values() {
        used.extend(refs(e));
        used.insert(e.place);
    }
    let top = |id: &i64, e: &Ent| !used.contains(id) && e.status / 1_000_000 % 100 != 1 && e.status / 10_000 % 100 == 0;
    for (id, e) in f.ents.iter().filter(|(id, e)| top(id, e)) {
        g.check();
        let faces = match e.kind {
            186 => f.solid(e, g),
            108 if e.form == -1 || e.form == 0 && e.i(4) == 0 => continue,
            108 | 118 | 120 | 122 | 128 | 140 | 114 | 143 | 144 | 190 | 192 | 194 | 196 | 198 => f.face(*id).map(|f| vec![f]),
            100 | 102 | 104 | 106 | 110 | 112 | 126 => {
                if let Some(c) = f.curve(*id, 0) {
                    g.polyline(&M4::ID, &c.points(), false);
                }
                continue;
            }
            _ => continue,
        };
        let m = if e.kind == 186 { f.matrix(e.place, 0).unwrap_or(M4::ID) } else { M4::ID };
        let Some(faces) = faces else {
            g.skipped += 1;
            continue;
        };
        for face in faces {
            g.check();
            match face.mesh() {
                Some((p, t)) => {
                    let a = g.points(&m, p);
                    t.iter().for_each(|t| g.tri(a + t[0] as u32, a + t[1] as u32, a + t[2] as u32));
                }
                None => g.skipped += 1,
            }
        }
    }
    Ok(Up::Z)
}

fn refs(e: &Ent) -> Vec<i64> {
    let at = |ix: &[usize]| ix.iter().map(|i| e.i(*i)).collect::<Vec<_>>();
    match e.kind {
        102 => e.list(1, e.count(0)).collect(),
        118 | 120 => at(&[0, 1]),
        122 => at(&[0]),
        108 => at(&[4]),
        140 => at(&[4]),
        141 => {
            let (mut v, mut i) = (at(&[2]), 4);
            for _ in 0..e.count(3) {
                let k = e.count(i + 2);
                v.push(e.i(i));
                v.extend(e.list(i + 3, k));
                i += 3 + k;
            }
            v
        }
        142 => at(&[1, 2, 3]),
        143 => e.list(1, 1).chain(e.list(3, e.count(2))).collect(),
        144 => at(&[0, 3]).into_iter().chain(e.list(4, e.count(2))).collect(),
        186 => at(&[0]).into_iter().chain(e.list(3, e.count(2) * 2)).collect(),
        514 => e.list(1, e.count(0) * 2).step_by(2).collect(),
        510 => at(&[0]).into_iter().chain(e.list(3, e.count(1))).collect(),
        508 => {
            let (mut v, mut i) = (vec![], 1);
            for _ in 0..e.count(0) {
                let k = e.count(i + 4);
                v.push(e.i(i + 1));
                v.extend((0..k).map(|k| e.i(i + 6 + 2 * k)));
                i += 5 + 2 * k;
            }
            v
        }
        504 => (0..e.count(0)).flat_map(|k| at(&[1 + k * 5, 2 + k * 5, 4 + k * 5])).collect(),
        190 => at(&[0, 1, 2]),
        192 => at(&[0, 1, 3]),
        194 | 198 => at(&[0, 1, 4]),
        196 => at(&[0, 2, 3]),
        _ => Vec::new(),
    }
}

impl File {
    fn get(&self, id: i64) -> Option<&Ent> {
        self.ents.get(&id)
    }
    fn matrix(&self, id: i64, depth: usize) -> Option<M4> {
        let e = self.get(id).filter(|e| e.kind == 124 && depth < 16)?;
        let p = |i| e.n(i);
        let m = M4::cols([p(0), p(4), p(8)], [p(1), p(5), p(9)], [p(2), p(6), p(10)], [p(3), p(7), p(11)]);
        Some(self.matrix(e.place, depth + 1).map_or(m, |up| up.times(&m)))
    }
    fn point(&self, id: i64) -> V3 {
        let Some(e) = self.get(id).filter(|e| e.kind == 116) else { return [0.0; 3] };
        self.matrix(e.place, 0).unwrap_or(M4::ID).point(e.xyz(0))
    }
    fn direction(&self, id: i64) -> Option<V3> {
        let e = self.get(id).filter(|e| e.kind == 123)?;
        Some(self.matrix(e.place, 0).unwrap_or(M4::ID).dir(e.xyz(0)))
    }

    fn curve(&self, id: i64, depth: usize) -> Option<Rc<Curve>> {
        if let Some(c) = self.curves.borrow().get(&id) {
            return c.clone();
        }
        let c = self.get(id).filter(|_| depth < 16).and_then(|e| self.make_curve(e, depth)).map(Rc::new);
        self.curves.borrow_mut().insert(id, c.clone());
        c
    }
    fn make_curve(&self, e: &Ent, depth: usize) -> Option<Curve> {
        let (p, z) = (|i| e.n(i), [0.0, 0.0, 1.0]);
        let after = |a: f64, b: f64| if b <= a + 1e-12 { b + TAU } else { b };
        let c = match (e.kind, e.form) {
            (110, _) => Curve::line(e.xyz(0), sub(e.xyz(3), e.xyz(0)), [0.0, 1.0]),
            (100, _) => {
                let a = (p(4) - p(2)).atan2(p(3) - p(1));
                let b = after(a, (p(6) - p(2)).atan2(p(5) - p(1)));
                let r = (p(3) - p(1)).hypot(p(4) - p(2));
                Curve::ellipse(Frame::new([p(1), p(2), p(0)], z, Some([1.0, 0.0, 0.0])), r, r, [a, b])
            }
            // A x² + C y² + F = 0
            (104, 1) => {
                let (rx, ry) = ((p(5) / p(0)).abs().sqrt(), (p(5) / p(2)).abs().sqrt());
                let a = (p(8) / ry).atan2(p(7) / rx);
                Curve::ellipse(Frame::new([0.0, 0.0, p(6)], z, Some([1.0, 0.0, 0.0])), rx, ry, [a, after(a, (p(10) / ry).atan2(p(9) / rx))])
            }
            (106, _) => {
                let n = e.count(1);
                Curve::poly(match e.i(0) {
                    1 => e.some(3, n * 2)?.as_chunks::<2>().0.iter().map(|q| [q[0], q[1], p(2)]).collect(),
                    2 => super::triples(e.some(2, n * 3)?).collect(),
                    3 => e.some(2, n * 6)?.as_chunks::<6>().0.iter().map(|q| [q[0], q[1], q[2]]).collect(),
                    _ => return None,
                })?
            }
            (126, _) => {
                let (n, deg) = (e.count(0) + 1, e.count(1));
                let nk = n + deg + 1;
                let at = 6 + nk + n;
                let w = (e.i(4) != 1).then(|| e.some(6 + nk, n).map(<[f64]>::to_vec)).flatten();
                let mut c = Curve::bspline(deg, super::triples(e.some(at, n * 3)?).collect(), e.some(6, nk)?.to_vec(), w)?;
                let (a, b) = (p(at + n * 3), p(at + n * 3 + 1));
                if b > a {
                    c.range = [c.range[0].max(a), c.range[1].min(b)];
                }
                c
            }
            (112, _) => {
                let n = e.count(3);
                Curve::cubic(e.some(4, n + 1)?.to_vec(), e.some(5 + n, n * 12)?.to_vec())?
            }
            (102, _) => {
                let parts = e.list(1, e.count(0)).map(|i| self.curve(i, depth + 1).map(|c| (c.clone(), c.range[0], c.range[1])));
                Curve::chain(parts.collect::<Option<_>>()?)?
            }
            _ => return None,
        };
        (c.range[1] > c.range[0]).then(|| Curve::moved(c, self.matrix(e.place, 0)))
    }

    fn surface(&self, id: i64) -> Option<Surf> {
        let e = self.get(id)?;
        let p = |i| e.n(i);
        // The axis, and where x goes when the form says so.
        let frame = |axis: usize, x: usize| Frame::new(self.point(e.i(0)), self.direction(e.i(axis)).unwrap_or([0.0, 0.0, 1.0]), (e.form == 1).then(|| self.direction(e.i(x))).flatten());
        let s = match e.kind {
            108 => {
                let n = e.xyz(0);
                Surf::plane(Frame::new(mul(n, p(3) / dot(n, n).max(1e-300)), n, None))
            }
            190 => Surf::plane(frame(1, 2)),
            192 => Surf::cylinder(frame(1, 3), p(2)),
            194 => Surf::cone(frame(1, 4), p(2), p(3).to_radians()),
            196 => Surf::sphere(frame(2, 3), p(1)),
            198 => Surf::torus(frame(1, 4), p(2), p(3)),
            128 => {
                let (nu, nv, du, dv) = (e.count(0) + 1, e.count(1) + 1, e.count(2), e.count(3));
                let (ku, kv, n) = (nu + du + 1, nv + dv + 1, nu.checked_mul(nv)?);
                let (a, b, c) = (9, 9 + ku, 9 + ku + kv);
                let pts: Vec<V3> = super::triples(e.some(c + n, n.checked_mul(3)?)?).collect();
                let w = e.some(c, n)?;
                // The file goes along u first.
                let turn = |i: usize| i % nv * nu + i / nv;
                let w = (e.i(6) != 1).then(|| (0..n).map(|i| w[turn(i)]).collect());
                Surf::bspline(du, dv, nu, (0..n).map(|i| pts[turn(i)]).collect(), e.some(a, ku)?.to_vec(), e.some(b, kv)?.to_vec(), w)?
            }
            118 => Surf::ruled(self.curve(e.i(0), 0)?, self.curve(e.i(1), 0)?, e.i(2) == 1),
            120 => {
                let l = self.get(e.i(0)).filter(|l| l.kind == 110)?;
                let m = self.matrix(l.place, 0).unwrap_or(M4::ID);
                let (a, b) = (m.point(l.xyz(0)), m.point(l.xyz(3)));
                Surf::turned(self.curve(e.i(1), 0)?, a, sub(b, a), [p(2), p(3)])
            }
            122 => {
                let c = self.curve(e.i(0), 0)?;
                let d = sub(e.xyz(1), c.at(c.range[0]));
                Surf::swept(c, d, [0.0, 1.0])
            }
            _ => return None,
        };
        Some(Surf::moved(s, self.matrix(e.place, 0)))
    }

    /// A boundary as edges: in the surface's plane where the file prefers that.
    fn boundary(&self, id: i64) -> Option<Vec<(Rc<Edge>, bool)>> {
        let e = self.get(id)?;
        let whole = |c: Rc<Curve>, flat: bool| Edge::new(c, None, true, flat);
        match e.kind {
            142 => {
                let (flat, space) = (self.curve(e.i(2), 0), self.curve(e.i(3), 0));
                let spline = self.get(e.i(1)).is_some_and(|s| s.kind == 128);
                match (flat, space) {
                    (Some(f), s) if s.is_none() || e.i(4) == 1 || spline => Some(vec![(whole(f, true), true)]),
                    (_, s) => Some(vec![(whole(s?, false), true)]),
                }
            }
            141 => {
                let (mut out, mut i) = (Vec::new(), 4);
                for _ in 0..e.count(3) {
                    out.push((whole(self.curve(e.i(i), 0)?, false), e.i(i + 1) != 2));
                    i += 3 + e.count(i + 2);
                }
                Some(out)
            }
            _ => Some(vec![(whole(self.curve(id, 0)?, false), true)]),
        }
    }

    fn face(&self, id: i64) -> Option<Face> {
        let e = self.get(id)?;
        let mut loops = Vec::new();
        let mut add = |id: i64, outer: bool| -> Option<()> {
            loops.push(Loop { edges: self.boundary(id)?, outer: Some(outer) });
            Some(())
        };
        let surf = match e.kind {
            144 => {
                if e.i(1) != 0 && e.i(3) != 0 {
                    add(e.i(3), true)?;
                }
                for h in e.list(4, e.count(2)) {
                    add(h, false)?;
                }
                self.surface(e.i(0))
            }
            143 => {
                for (k, b) in e.list(3, e.count(2)).enumerate() {
                    add(b, k == 0)?;
                }
                self.surface(e.i(1))
            }
            _ => {
                if e.kind == 108 && e.i(4) != 0 {
                    add(e.i(4), true)?;
                }
                self.surface(id)
            }
        };
        Some(Face { surf: Rc::new(surf?), loops, sense: true })
    }

    /// Faces that share their edges.
    fn solid(&self, e: &Ent, g: &mut Geo) -> Option<Vec<Face>> {
        let mut known: HashMap<(i64, i64), Option<Rc<Edge>>> = HashMap::new();
        let vertex = |list: i64, i: i64| {
            let v = self.get(list).filter(|v| v.kind == 502 && i >= 1)?;
            Some(self.matrix(v.place, 0).unwrap_or(M4::ID).point(super::triples(v.some(1 + (i as usize - 1) * 3, 3)?).next()?))
        };
        let mut edge = |list: i64, i: i64| {
            known
                .entry((list, i))
                .or_insert_with(|| {
                    let l = self.get(list).filter(|l| l.kind == 504 && i >= 1)?;
                    let k = 1 + (i as usize - 1) * 5;
                    Some(Edge::new(self.curve(l.i(k), 0)?, Some((vertex(l.i(k + 1), l.i(k + 2))?, vertex(l.i(k + 3), l.i(k + 4))?)), true, false))
                })
                .clone()
        };
        let mut faces = Vec::new();
        // The outer shell, then those of the hollows, each followed by its direction.
        for shell in std::iter::once(e.i(0)).chain(e.list(3, e.count(2) * 2).step_by(2)) {
            let Some(s) = self.get(shell).filter(|s| s.kind == 514) else { continue };
            for k in 0..s.count(0) {
                let mut make = || {
                    let f = self.get(s.i(1 + k * 2)).filter(|f| f.kind == 510)?;
                    let mut loops = Vec::new();
                    for (n, l) in f.list(3, f.count(1)).enumerate() {
                        let l = self.get(l).filter(|l| l.kind == 508)?;
                        let (mut edges, mut i) = (Vec::new(), 1);
                        for _ in 0..l.count(0) {
                            // 1: only a vertex (a pole).
                            if l.i(i) != 1 {
                                edges.push((edge(l.i(i + 1), l.i(i + 2))?, l.i(i + 3) != 0));
                            }
                            i += 5 + 2 * l.count(i + 4);
                        }
                        loops.push(Loop { edges, outer: (f.i(2) == 1).then_some(n == 0) });
                    }
                    Some(Face { surf: Rc::new(self.surface(f.i(0))?), loops, sense: s.i(2 + k * 2) != 0 })
                };
                match make() {
                    Some(f) => faces.push(f),
                    None => g.skipped += 1,
                }
            }
        }
        Some(faces)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{bodies, has};

    #[test]
    fn exact_shapes() {
        use std::f64::consts::PI;
        let b = bodies("brep-shapes.igs", super::load);
        has(&b, PI * 35.0 * 40f64.hypot(15.0), false, "cone of revolution");
        has(&b, 6400.0 - PI * 144.0, false, "plate with a hole");
        has(&b, 2.0 * PI * 20.0 * 40.0, false, "cylinder's side");
        has(&b, 2.0 * PI * 10.0 * 30.0 + 2.0 * PI * 100.0, true, "solid cylinder");
        // Those and a bump; the blanked surface is left out.
        assert_eq!(b.len(), 5, "{b:?}");
    }

    #[test]
    fn strings_and_numbers() {
        let t = super::tokens(b"5H1,2;3,1.5D2,,7H;;;;;;;,-4;9", b',', b';');
        let t: Vec<_> = t.iter().map(|v| v.as_ref().map_or_else(|s| s.clone(), |n| n.to_string())).collect();
        assert_eq!(t, ["1,2;3", "150", "0", ";;;;;;;", "-4"]);
    }
}
