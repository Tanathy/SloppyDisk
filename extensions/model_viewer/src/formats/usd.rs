//! USD: text and binary layers, usdz packages. One layer: what it refers to in other
//! files (references, payloads, sublayers) and variants are not read.

use super::{shapes, triples, usdc, Res, BAD};
use crate::geo::{Geo, Up};
use crate::math::*;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Str(String),
    /// Numbers, whatever they were grouped into (vectors, matrices, lists of them).
    Nums(Vec<f64>),
    Strs(Vec<String>),
    None,
}

#[derive(Default, Debug)]
pub struct Prim {
    pub def: bool,
    pub kind: String,
    pub meta: HashMap<String, Val>,
    pub attrs: HashMap<String, Val>,
    pub kids: Vec<Prim>,
}

pub const DEPTH: usize = 100;

impl Prim {
    fn nums(&self, k: &str) -> &[f64] {
        match self.attrs.get(k) {
            Some(Val::Nums(v)) => v,
            _ => &[],
        }
    }
    fn num(&self, k: &str, or: f64) -> f64 {
        self.nums(k).first().copied().unwrap_or(or)
    }
    fn is(&self, k: &str, s: &str) -> bool {
        matches!(self.attrs.get(k), Some(Val::Str(v)) if v == s)
    }
}

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    if b.starts_with(b"PK") {
        // The first layer of the package is its root.
        let f = super::package::unzip(b, |n| [".usd", ".usda", ".usdc"].iter().any(|e| n.ends_with(e)))?;
        let (_, b) = f.into_iter().next().ok_or(BAD)?;
        return if b.starts_with(b"PK") { Err(BAD) } else { load(&b, g) };
    }
    let root = if b.starts_with(b"PXR-USDC") { usdc::read(b)? } else { text(std::str::from_utf8(b).map_err(|_| BAD)?)? };
    g.skipped += matches!(root.meta.get("subLayers"), Some(Val::Strs(_) | Val::Str(_))) as usize;
    for k in &root.kids {
        prim(k, &M4::ID, g);
    }
    Ok(if root.meta.get("upAxis") == Some(&Val::Str("Z".into())) { Up::Z } else { Up::Y })
}

// ---------------------------------------------------------------- text

#[derive(Clone, Copy, PartialEq)]
enum Tok<'a> {
    Str(&'a str),
    Word(&'a str),
    Sign(u8),
}

struct Text<'a> {
    s: &'a str,
    at: usize,
    now: Option<Tok<'a>>,
}

impl<'a> Text<'a> {
    fn next(&mut self) -> Option<Tok<'a>> {
        let was = self.now;
        self.now = self.scan();
        was
    }
    fn scan(&mut self) -> Option<Tok<'a>> {
        let b = self.s.as_bytes();
        loop {
            match *b.get(self.at)? {
                b'#' => self.at += b[self.at..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - self.at),
                c if c.is_ascii_whitespace() => self.at += 1,
                _ => break,
            }
        }
        let rest = &self.s[self.at..];
        let quoted = |open: &str, close: &str| {
            let mut n = open.len();
            loop {
                n += rest.get(n..)?.find(close)?;
                let slashes = rest.as_bytes()[open.len()..n].iter().rev().take_while(|c| **c == b'\\').count();
                if slashes % 2 == 0 {
                    return Some((&rest[open.len()..n], n + close.len()));
                }
                n += 1;
            }
        };
        let c = b[self.at];
        let (t, n) = match c {
            b'"' if rest.starts_with("\"\"\"") => quoted("\"\"\"", "\"\"\"").map(|q| (Tok::Str(q.0), q.1))?,
            b'\'' if rest.starts_with("'''") => quoted("'''", "'''").map(|q| (Tok::Str(q.0), q.1))?,
            b'"' => quoted("\"", "\"").map(|q| (Tok::Str(q.0), q.1))?,
            b'\'' => quoted("'", "'").map(|q| (Tok::Str(q.0), q.1))?,
            b'@' if rest.starts_with("@@@") => quoted("@@@", "@@@").map(|q| (Tok::Str(q.0), q.1))?,
            b'@' => quoted("@", "@").map(|q| (Tok::Str(q.0), q.1))?,
            b'<' => quoted("<", ">").map(|q| (Tok::Str(q.0), q.1))?,
            b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'=' | b',' | b';' => (Tok::Sign(c), 1),
            _ => {
                let n = rest.find(|c: char| c.is_ascii_whitespace() || "()[]{}=,;\"'@<#".contains(c)).unwrap_or(rest.len());
                (Tok::Word(&rest[..n]), n.max(1))
            }
        };
        self.at += n;
        Some(t)
    }
    fn is(&self, c: u8) -> bool {
        self.now == Some(Tok::Sign(c))
    }
    fn word(&mut self) -> Option<&'a str> {
        match self.now {
            Some(Tok::Word(w)) => {
                self.next();
                Some(w)
            }
            _ => None,
        }
    }

    /// Lists and tuples run into one flat list.
    fn value(&mut self) -> Val {
        let (mut nums, mut strs, mut depth, mut first) = (Vec::new(), Vec::new(), 0usize, true);
        while let Some(t) = self.now {
            match t {
                Tok::Sign(b'(' | b'[') => depth += 1,
                Tok::Sign(b')' | b']') if depth > 0 => depth -= 1,
                Tok::Sign(b'{') if first => {
                    self.next();
                    return self.dictionary();
                }
                Tok::Sign(b',') if depth > 0 => {}
                Tok::Sign(_) => break,
                Tok::Str(s) => strs.push(s.to_owned()),
                Tok::Word(w) => match w.parse() {
                    Ok(v) => nums.push(v),
                    Err(_) if matches!(w, "true" | "false") => nums.push((w == "true") as u8 as f64),
                    Err(_) => strs.push(w.to_owned()),
                },
            }
            self.next();
            first = false;
            if depth == 0 {
                break;
            }
        }
        match (nums.is_empty(), strs.len()) {
            (true, 1) => Val::Str(strs.remove(0)),
            (true, 0) => Val::None,
            (true, _) => Val::Strs(strs),
            _ => Val::Nums(nums),
        }
    }

    /// Its first value: time samples begin with the first moment.
    fn dictionary(&mut self) -> Val {
        // "time: value, time: value"
        let key = self.word().is_some_and(|w| w.ends_with(':'));
        let v = if key && !self.is(b'{') { self.value() } else { Val::None };
        let mut depth = 1;
        while let Some(t) = self.next() {
            match t {
                Tok::Sign(b'{') => depth += 1,
                Tok::Sign(b'}') => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        v
    }

    fn meta(&mut self) -> HashMap<String, Val> {
        let mut m = HashMap::new();
        if !self.is(b'(') {
            return m;
        }
        self.next();
        while self.now.is_some() && !self.is(b')') {
            match self.word() {
                Some(k) if self.is(b'=') => {
                    self.next();
                    m.insert(k.to_owned(), self.value());
                }
                Some(_) => {}
                None => {
                    self.next();
                }
            }
        }
        self.next();
        m
    }

    fn block(&mut self, p: &mut Prim, depth: usize) -> Result<(), &'static str> {
        while self.now.is_some() && !self.is(b'}') {
            let Some(w) = self.word() else {
                self.next();
                continue;
            };
            match w {
                "def" | "over" | "class" => p.kids.push(self.prim(w == "def", depth + 1)?),
                "variantSet" => {
                    while self.now.is_some() && !self.is(b'{') {
                        self.next();
                    }
                    self.next();
                    self.dictionary();
                }
                "custom" | "uniform" | "varying" | "prepend" | "append" | "delete" | "add" | "reorder" => {}
                _ => {
                    // type name [= value] [( ... )]; a relationship is one of type "rel".
                    if self.is(b'[') {
                        self.next();
                        self.next();
                    }
                    let Some(name) = self.word() else { continue };
                    let v = if self.is(b'=') {
                        self.next();
                        self.value()
                    } else {
                        Val::None
                    };
                    self.meta();
                    let base = name.strip_suffix(".timeSamples").unwrap_or(name);
                    if v != Val::None && !(base != name && p.attrs.contains_key(base)) {
                        p.attrs.insert(base.to_owned(), v);
                    }
                }
            }
        }
        self.next();
        Ok(())
    }

    fn prim(&mut self, def: bool, depth: usize) -> Result<Prim, &'static str> {
        if depth > DEPTH {
            return Err(BAD);
        }
        let kind = self.word().unwrap_or("").to_owned();
        self.next();
        let mut p = Prim { def, kind, meta: self.meta(), ..Prim::default() };
        if self.is(b'{') {
            self.next();
            self.block(&mut p, depth)?;
        }
        Ok(p)
    }
}

fn text(s: &str) -> Result<Prim, &'static str> {
    if !s.starts_with("#usda") {
        return Err(BAD);
    }
    let mut t = Text { s, at: 0, now: None };
    t.next();
    let mut root = Prim { def: true, meta: t.meta(), ..Prim::default() };
    while let Some(k) = t.next() {
        if let Tok::Word(w @ ("def" | "over" | "class")) = k {
            root.kids.push(t.prim(w == "def", 0)?);
        }
    }
    Ok(root)
}

// ---------------------------------------------------------------- scene

fn local(p: &Prim) -> M4 {
    let one;
    let order = match p.attrs.get("xformOpOrder") {
        Some(Val::Strs(v)) => v.as_slice(),
        Some(Val::Str(s)) => {
            one = [s.clone()];
            &one
        }
        _ => &[],
    };
    let axis = |k: usize| std::array::from_fn(|i| (i == k) as u8 as f64);
    order.iter().fold(M4::ID, |m, op| {
        let (name, inverse) = op.strip_prefix("!invert!").map_or((op.as_str(), false), |n| (n, true));
        let v = p.nums(name);
        let kind = name.split(':').nth(1).unwrap_or("");
        let o = match (kind, v) {
            ("translate", [x, y, z]) => M4::translation([*x, *y, *z]),
            ("scale", [x, y, z]) => M4::scaling([*x, *y, *z]),
            ("scale", [s]) => M4::scaling([*s; 3]),
            // Real part first.
            ("orient", [w, x, y, z]) => M4::quat([*x, *y, *z, *w]),
            ("transform", v) => M4::from_slice(v).unwrap_or(M4::ID),
            _ => match kind.strip_prefix("rotate") {
                // rotateXYZ: about x first.
                Some(a) if a.len() == v.len() => a.bytes().fold(M4::ID, |m, c| {
                    let k = (c.wrapping_sub(b'X') as usize).min(2);
                    M4::axis_angle(axis(k), v[if v.len() == 1 { 0 } else { k }].to_radians()).times(&m)
                }),
                _ => M4::ID,
            },
        };
        m.times(&if inverse { o.invert() } else { o })
    })
}

fn prim(p: &Prim, m: &M4, g: &mut Geo) {
    g.check();
    if !p.def || p.is("visibility", "invisible") || p.is("purpose", "proxy") || p.is("purpose", "guide") || p.meta.get("active") == Some(&Val::Nums(vec![0.0])) {
        return;
    }
    if ["references", "payload"].iter().any(|k| p.meta.get(*k).is_some_and(|v| *v != Val::None)) {
        g.skipped += 1;
    }
    let m = m.times(&local(p));
    // Shapes with an axis are made along Z.
    let along = match p.attrs.get("axis") {
        Some(Val::Str(a)) if a == "X" => m.times(&Up::X.matrix().invert()),
        Some(Val::Str(a)) if a == "Y" => m.times(&Up::Y.matrix().invert()),
        _ => m,
    };
    match p.kind.as_str() {
        "Mesh" => {
            let pts = p.nums("points");
            let (n, base) = ((pts.len() / 3) as u32, g.points(&m, triples(pts)));
            let (ix, mut i) = (p.nums("faceVertexIndices"), 0usize);
            let mut f = Vec::new();
            for c in p.nums("faceVertexCounts") {
                let Some(l) = ix.get(i..i + *c as usize) else { break };
                i += *c as usize;
                f.clear();
                f.extend(l.iter().map(|v| if *v >= 0.0 && *v < n as f64 { base + *v as u32 } else { u32::MAX }));
                g.poly(&f);
            }
        }
        "Cube" => shapes::cuboid(g, &m, [p.num("size", 2.0); 3]),
        "Sphere" => shapes::sphere(g, &m, p.num("radius", 1.0)),
        "Cylinder" => shapes::cylinder(g, &along, p.num("radius", 1.0), p.num("radius", 1.0), p.num("height", 2.0), (true, true)),
        "Cone" => shapes::cylinder(g, &along, p.num("radius", 1.0), 0.0, p.num("height", 2.0), (true, true)),
        "Capsule" => shapes::capsule(g, &along, p.num("radius", 0.5), p.num("height", 1.0) * 0.5),
        "Plane" => shapes::cuboid(g, &along, [p.num("width", 2.0), p.num("length", 2.0), 0.0]),
        "BasisCurves" | "NurbsCurves" => curves(p, &m, g),
        "Points" | "PointInstancer" | "NurbsPatch" | "Volume" => g.skipped += 1,
        // Placed copies come from their instancer; materials have no shape.
        "Material" | "Shader" | "NodeGraph" => return,
        _ => {}
    }
    if p.kind != "PointInstancer" {
        for k in &p.kids {
            prim(k, &m, g);
        }
    }
}

fn curves(p: &Prim, m: &M4, g: &mut Geo) {
    let pts: Vec<V3> = triples(p.nums("points")).collect();
    let whole = [pts.len() as f64];
    let counts = if p.nums("curveVertexCounts").is_empty() { &whole[..] } else { p.nums("curveVertexCounts") };
    let closed = p.is("wrap", "periodic");
    let straight = p.kind == "NurbsCurves" || p.is("type", "linear");
    let step = if p.is("basis", "bspline") || p.is("basis", "catmullRom") { 1 } else { 3 };
    // Weights of the four points of a piece at t.
    let blend = |t: f64| -> [f64; 4] {
        let (u, t2, t3) = (1.0 - t, t * t, t * t * t);
        if p.is("basis", "bspline") {
            [u * u * u / 6.0, (3.0 * t3 - 6.0 * t2 + 4.0) / 6.0, (3.0 * (t2 + t - t3) + 1.0) / 6.0, t3 / 6.0]
        } else if p.is("basis", "catmullRom") {
            [(2.0 * t2 - t3 - t) / 2.0, (3.0 * t3 - 5.0 * t2 + 2.0) / 2.0, (4.0 * t2 + t - 3.0 * t3) / 2.0, (t3 - t2) / 2.0]
        } else {
            [u * u * u, 3.0 * u * u * t, 3.0 * u * t2, t3]
        }
    };
    let mut at = 0;
    for n in counts {
        let Some(c) = pts.get(at..at + *n as usize) else { break };
        at += c.len();
        g.check();
        if straight || c.len() < 4 {
            g.polyline(m, c, closed);
            continue;
        }
        let pieces = if closed { c.len() / step } else { (c.len() - 4) / step + 1 };
        let line: Vec<V3> = (0..=pieces * 8)
            .map(|k| {
                let (i, t) = if k == pieces * 8 { (pieces - 1, 1.0) } else { (k / 8, (k % 8) as f64 / 8.0) };
                let w = blend(t);
                (0..4).fold([0.0; 3], |o, j| add(o, mul(c[(i * step + j) % c.len()], w[j])))
            })
            .collect();
        g.polyline(m, &line, false);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{from, sample};

    #[test]
    fn samples() {
        assert!(!sample("usd-binary-zipped.usdz").tris.is_empty());
        // Every kind of value there is, but no shape.
        let probe = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/src/testdata/usd-crate-probe.usdc")).unwrap();
        assert_eq!(from("probe.usdc", &probe).err(), Some(super::super::EMPTY));
    }

    #[test]
    fn shapes_transforms_and_time() {
        // A cylinder along x turned onto y (up): twice as high as wide. The invisible one and the shader do not count.
        let t = "#usda 1.0\ndef Cylinder \"c\" (\n  doc = \"\"\"a { \"b\" }\"\"\"\n) {\n  uniform token axis = \"X\"\n  double radius = 1\n  double height.timeSamples = { 0: 4, 10: 9 }\n  float3 xformOp:rotateXYZ = (0, 0, 90)\n  uniform token[] xformOpOrder = [\"xformOp:rotateXYZ\"]\n}\ndef Cube \"h\" { token visibility = \"invisible\"\n double size = 50 }\nover Cube \"o\" { double size = 50 }\n";
        let m = from("s.usda", t.as_bytes()).unwrap();
        let d = |k: usize| m.pts.iter().map(|p| p[k]).fold(f32::MIN, f32::max) - m.pts.iter().map(|p| p[k]).fold(f32::MAX, f32::min);
        assert!((d(2) / d(0) - 2.0).abs() < 1e-3 && (d(1) / d(0) - 1.0).abs() < 1e-3, "{} {} {}", d(0), d(1), d(2));
    }
}
