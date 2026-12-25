//! DXF, text: faces, meshes, and drawings as lines, with blocks. Solids kept as ACIS
//! data and texts are not read.

use super::brep::{Curve, Frame};
use super::{Res, BAD, VARIANT};
use crate::geo::{Geo, Up};
use crate::math::*;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;

struct Ent<'a> {
    kind: &'a str,
    codes: Vec<(i32, &'a str)>,
}

impl Ent<'_> {
    fn text(&self, c: i32) -> Option<&str> {
        self.codes.iter().find(|x| x.0 == c).map(|x| x.1)
    }
    fn num(&self, c: i32, or: f64) -> f64 {
        self.text(c).and_then(|v| v.parse().ok()).unwrap_or(or)
    }
    fn flag(&self, bit: i64) -> bool {
        self.num(70, 0.0) as i64 & bit != 0
    }
    fn all(&self, c: i32) -> impl Iterator<Item = f64> + '_ {
        self.codes.iter().filter(move |x| x.0 == c).map(|x| x.1.parse().unwrap_or(0.0))
    }
    fn point(&self, k: i32) -> V3 {
        [self.num(10 + k, 0.0), self.num(20 + k, 0.0), self.num(30 + k, 0.0)]
    }
    /// Flat entities are given in a plane of their own, by its normal.
    fn plane(&self) -> M4 {
        let n = norm([self.num(210, 0.0), self.num(220, 0.0), self.num(230, 1.0)]);
        if n == [0.0, 0.0, 1.0] || n == [0.0; 3] {
            return M4::ID;
        }
        let x = norm(cross(if n[0].abs() < 1.0 / 64.0 && n[1].abs() < 1.0 / 64.0 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] }, n));
        M4::cols(x, cross(n, x), n, [0.0; 3])
    }
}

struct Doc<'a> {
    hidden: HashSet<&'a str>,
    blocks: HashMap<&'a str, Vec<Ent<'a>>>,
}

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    if b.starts_with(b"AutoCAD Binary DXF") {
        return Err(VARIANT);
    }
    let text = String::from_utf8_lossy(b);
    let mut lines = text.lines().map(str::trim);
    let (mut d, mut main) = (Doc { hidden: HashSet::new(), blocks: HashMap::new() }, Vec::new());
    let (mut section, mut block, mut cur): (&str, Option<&str>, Option<Ent>) = ("", None, None);
    let mut seen = false;
    while let (Some(c), Some(v)) = (lines.next(), lines.next()) {
        let c: i32 = c.parse().map_err(|_| BAD)?;
        if c != 0 {
            match &mut cur {
                Some(e) => e.codes.push((c, v)),
                None if c == 2 && section == "?" => section = v,
                None => {}
            }
            continue;
        }
        if let Some(e) = cur.take() {
            match (section, e.kind) {
                ("TABLES", "LAYER") => {
                    // Frozen, or off (a negative colour).
                    if e.flag(1) || e.num(62, 7.0) < 0.0 {
                        d.hidden.extend(e.codes.iter().find(|x| x.0 == 2).map(|x| x.1));
                    }
                }
                ("BLOCKS", "BLOCK") => {
                    block = e.codes.iter().find(|x| x.0 == 2).map(|x| x.1);
                    d.blocks.entry(block.unwrap_or("")).or_default().push(e);
                }
                ("BLOCKS", _) => {
                    if let Some(l) = d.blocks.get_mut(block.unwrap_or("")) {
                        l.push(e);
                    }
                }
                ("ENTITIES", _) => main.push(e),
                _ => {}
            }
        }
        match v {
            "SECTION" => (section, seen) = ("?", true),
            "ENDSEC" => section = "",
            _ => cur = Some(Ent { kind: v, codes: Vec::new() }),
        }
    }
    if !seen {
        return Err(BAD);
    }
    draw(&d, &main, &M4::ID, g, 0);
    Ok(Up::Z)
}

fn draw(d: &Doc, ents: &[Ent], m: &M4, g: &mut Geo, depth: usize) {
    let mut i = 0;
    while let Some(e) = ents.get(i) {
        i += 1;
        g.check();
        // The points of an old polyline follow it.
        let own = if e.kind == "POLYLINE" { ents[i..].iter().take_while(|v| v.kind == "VERTEX").count() } else { 0 };
        let verts = &ents[i..i + own];
        i += own;
        // Paper space holds the printed sheet.
        if d.hidden.contains(e.text(8).unwrap_or("0")) || e.num(67, 0.0) == 1.0 || e.num(60, 0.0) == 1.0 {
            continue;
        }
        let face = |g: &mut Geo, m: &M4, order: [i32; 4]| {
            // Three-cornered: the fourth is missing or the third again.
            let p = order.map(|k| if k == 3 && e.text(13).is_none() { e.point(2) } else { e.point(k) });
            let a = g.points(m, p);
            g.poly(&if p[2] == p[3] { vec![a, a + 1, a + 2] } else { vec![a, a + 1, a + 2, a + 3] });
        };
        let flat = m.times(&e.plane());
        match e.kind {
            "3DFACE" => face(g, m, [0, 1, 2, 3]),
            "SOLID" | "TRACE" => face(g, &flat, [0, 1, 3, 2]),
            "LINE" => g.polyline(m, &[e.point(0), e.point(1)], false),
            "CIRCLE" => arc(g, &flat, e.point(0), e.num(40, 0.0), 0.0, TAU),
            "ARC" => {
                let (a, mut b) = (e.num(50, 0.0).to_radians(), e.num(51, 360.0).to_radians());
                if b <= a {
                    b += TAU;
                }
                arc(g, &flat, e.point(0), e.num(40, 0.0), a, b);
            }
            "ELLIPSE" => {
                let (x, n) = (e.point(1), norm([e.num(210, 0.0), e.num(220, 0.0), e.num(230, 1.0)]));
                let y = mul(cross(n, x), e.num(40, 1.0));
                let (a, mut b) = (e.num(41, 0.0), e.num(42, TAU));
                if b <= a {
                    b += TAU;
                }
                arc(g, &m.times(&M4::cols(x, y, n, e.point(0))), [0.0; 3], 1.0, a, b);
            }
            "LWPOLYLINE" => {
                let z = e.num(38, 0.0);
                let mut p: Vec<(V3, f64)> = Vec::new();
                for (c, v) in &e.codes {
                    let v = v.parse().unwrap_or(0.0);
                    match (c, p.last_mut()) {
                        (10, _) => p.push(([v, 0.0, z], 0.0)),
                        (20, Some(l)) => l.0[1] = v,
                        (42, Some(l)) => l.1 = v,
                        _ => {}
                    }
                }
                bulged(g, &flat, &p, e.flag(1));
            }
            "POLYLINE" if e.flag(64) => {
                let p: Vec<V3> = verts.iter().filter(|v| v.flag(64)).map(|v| v.point(0)).collect();
                let (n, a) = (p.len() as f64, g.points(m, p));
                for v in verts.iter().filter(|v| v.flag(128) && !v.flag(64)) {
                    // Negative: an edge not to be drawn.
                    let f: Vec<u32> = (71..75).map(|c| v.num(c, 0.0).abs()).filter(|i| *i >= 1.0 && *i <= n).map(|i| a + i as u32 - 1).collect();
                    g.poly(&f);
                }
            }
            "POLYLINE" if e.flag(16) => {
                let (r, c) = (e.num(71, 0.0) as usize, e.num(72, 0.0) as usize);
                if r < 2 || c < 2 || r.checked_mul(c).is_none_or(|n| n > verts.len()) {
                    continue;
                }
                let a = g.points(m, verts.iter().map(|v| v.point(0)));
                for i in 0..if e.flag(1) { r } else { r - 1 } {
                    for j in 0..if e.flag(32) { c } else { c - 1 } {
                        let at = |i: usize, j: usize| a + (i % r * c + j % c) as u32;
                        g.poly(&[at(i, j), at(i, j + 1), at(i + 1, j + 1), at(i + 1, j)]);
                    }
                }
            }
            "POLYLINE" => {
                let solid = e.flag(8);
                // 16: the frame of a smoothed line, not the line.
                let p: Vec<(V3, f64)> = verts.iter().filter(|v| !v.flag(16)).map(|v| (if solid { v.point(0) } else { [v.num(10, 0.0), v.num(20, 0.0), e.num(30, 0.0)] }, v.num(42, 0.0))).collect();
                bulged(g, if solid { m } else { &flat }, &p, e.flag(1));
            }
            "SPLINE" => {
                let p: Vec<V3> = e.all(10).zip(e.all(20)).zip(e.all(30)).map(|((x, y), z)| [x, y, z]).collect();
                let w: Vec<f64> = e.all(41).collect();
                let w = (w.len() == p.len()).then_some(w);
                match Curve::bspline(e.num(71, 3.0) as usize, p, e.all(40).collect(), w) {
                    Some(c) => g.polyline(m, &c.points(), false),
                    None => {
                        let fit: Vec<V3> = e.all(11).zip(e.all(21)).zip(e.all(31)).map(|((x, y), z)| [x, y, z]).collect();
                        g.polyline(m, &fit, e.flag(1));
                    }
                }
            }
            "INSERT" => {
                let Some((head, body)) = e.text(2).and_then(|n| d.blocks.get(n)).and_then(|b| b.split_first()).filter(|_| depth < 16) else { continue };
                let (cols, rows) = (e.num(70, 1.0).clamp(1.0, 1000.0) as i32, e.num(71, 1.0).clamp(1.0, 1000.0) as i32);
                let turn = M4::axis_angle([0.0, 0.0, 1.0], e.num(50, 0.0).to_radians());
                for k in 0..cols * rows {
                    let shift = [(k % cols) as f64 * e.num(44, 0.0), (k / cols) as f64 * e.num(45, 0.0), 0.0];
                    let at = flat.times(&M4::translation(e.point(0))).times(&turn).times(&M4::translation(shift));
                    let at = at.times(&M4::scaling([e.num(41, 1.0), e.num(42, 1.0), e.num(43, 1.0)])).times(&M4::translation(mul(head.point(0), -1.0)));
                    draw(d, body, &at, g, depth + 1);
                }
            }
            "3DSOLID" | "BODY" | "REGION" | "SURFACE" | "MESH" | "EXTRUDEDSURFACE" | "LOFTEDSURFACE" | "REVOLVEDSURFACE" | "SWEPTSURFACE" | "PLANESURFACE" | "TEXT" | "MTEXT" | "HATCH" => g.skipped += 1,
            _ => {}
        }
    }
}

fn arc(g: &mut Geo, m: &M4, c: V3, r: f64, a: f64, b: f64) {
    let p = Curve::ellipse(Frame::new(c, [0.0, 0.0, 1.0], Some([1.0, 0.0, 0.0])), r, r, [a, b]).points();
    g.polyline(m, &p, false);
}

/// A line of straight and round pieces: `bulge` = tan(a quarter of the arc's angle).
fn bulged(g: &mut Geo, m: &M4, p: &[(V3, f64)], closed: bool) {
    let mut out: Vec<V3> = Vec::with_capacity(p.len());
    for (i, (a, bulge)) in p.iter().enumerate() {
        out.push(*a);
        let Some((b, _)) = p.get(i + 1).or(p.first().filter(|_| closed)) else { break };
        let angle = 4.0 * bulge.atan();
        if angle.abs() > 1e-6 {
            // The centre: from the middle of the chord, across it.
            let (h, k) = (mul(sub(*b, *a), 0.5), (1.0 - bulge * bulge) / (2.0 * bulge));
            let c = add(add(*a, h), [-h[1] * k, h[0] * k, 0.0]);
            let r = sub(*a, c);
            let n = (angle.abs() / 10f64.to_radians()).ceil() as usize;
            for j in 1..n {
                let (s, co) = (angle * j as f64 / n as f64).sin_cos();
                out.push(add(c, [r[0] * co - r[1] * s, r[0] * s + r[1] * co, 0.0]));
            }
        }
    }
    g.polyline(m, &out, closed);
}

#[cfg(test)]
mod tests {
    use super::super::tests::from;

    fn dxf(blocks: &str, ents: &str) -> String {
        format!("0\nSECTION\n2\nTABLES\n0\nLAYER\n2\noff\n62\n-7\n0\nENDSEC\n0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n0\nSECTION\n2\nENTITIES\n{ents}0\nENDSEC\n0\nEOF\n")
    }

    /// A half circle as a bulge, a block placed twice (scaled), a hidden layer.
    #[test]
    fn drawing() {
        let t = dxf(
            "0\nBLOCK\n2\nb\n10\n1\n20\n0\n0\nLINE\n10\n1\n20\n0\n11\n2\n21\n0\n0\nENDBLK\n",
            "0\nLWPOLYLINE\n70\n0\n10\n0\n20\n0\n42\n1\n10\n2\n20\n0\n0\nINSERT\n2\nb\n10\n0\n20\n5\n0\nINSERT\n2\nb\n10\n0\n20\n0\n41\n4\n42\n4\n0\nLINE\n8\noff\n10\n0\n20\n0\n11\n500\n21\n0\n",
        );
        let m = from("d.dxf", t.as_bytes()).unwrap();
        assert!(m.tris.is_empty());
        // 18 pieces of the arc and the two lines; from y = -1 (the arc's bottom) to 5, x from 0 to 4.
        assert_eq!(m.lines.len(), 20);
        let d = |k: usize| m.pts.iter().map(|p| p[k]).fold(f32::MIN, f32::max) - m.pts.iter().map(|p| p[k]).fold(f32::MAX, f32::min);
        assert!((d(1) / d(0) - 1.5).abs() < 1e-3, "{}", d(1) / d(0));
    }
}
