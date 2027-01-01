//! VRML 2 / 97 (.wrl, also gzipped), X3D as XML and in the classic form.

use super::{nums, shapes, triples, Res, BAD, VARIANT};
use crate::geo::{Geo, Up};
use crate::math::*;
use sc_base::deflate::Gunzip;
use std::collections::HashMap;
use std::io::Read;
use std::rc::Rc;

#[derive(Default)]
struct Node {
    kind: String,
    fields: HashMap<String, String>,
    kids: Vec<Rc<Node>>,
}

const DEPTH: usize = 100;

impl Node {
    fn field(&self, k: &str) -> &str {
        self.fields.get(k).map_or("", String::as_str)
    }
    fn nums(&self, k: &str) -> Vec<f64> {
        nums(self.field(k)).collect()
    }
    fn num(&self, k: &str, or: f64) -> f64 {
        nums(self.field(k)).next().unwrap_or(or)
    }
    fn vec(&self, k: &str, or: V3) -> V3 {
        match self.nums(k)[..] {
            [x, y, z, ..] => [x, y, z],
            _ => or,
        }
    }
    fn off(&self, k: &str) -> bool {
        self.field(k).eq_ignore_ascii_case("false")
    }
}

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    let mut plain = Vec::new();
    let b = if b.starts_with(&[0x1f, 0x8b]) {
        Gunzip::new(b).take(1 << 30).read_to_end(&mut plain).map_err(|_| BAD)?;
        &plain
    } else {
        b
    };
    let root = if b.trim_ascii_start().starts_with(b"<") {
        let t = sc_base::xml::tree(b).map_err(|_| BAD)?;
        let scene = if t.name == "X3D" { t.kid("Scene").ok_or(BAD)? } else { &t };
        from_xml(scene, &mut HashMap::new()).ok_or(BAD)?
    } else {
        if b.starts_with(b"#VRML V1") {
            return Err(VARIANT);
        }
        Rc::new(classic(&String::from_utf8_lossy(b))?)
    };
    walk(&root, &M4::ID, g, 0);
    Ok(Up::Y)
}

fn from_xml(x: &sc_base::xml::Node, defs: &mut HashMap<String, Rc<Node>>) -> Option<Rc<Node>> {
    if let Some(u) = x.attr("USE") {
        return defs.get(u).cloned();
    }
    let n = Rc::new(Node { kind: x.name.clone(), fields: x.attrs.iter().cloned().collect(), kids: x.kids.iter().filter_map(|k| from_xml(k, defs)).collect() });
    if let Some(d) = x.attr("DEF") {
        defs.insert(d.into(), n.clone());
    }
    Some(n)
}

// ---------------------------------------------------------------- classic form

struct Words<'a> {
    s: &'a str,
    at: usize,
    now: &'a str,
    defs: HashMap<String, Rc<Node>>,
}

impl<'a> Words<'a> {
    /// "" at the end; a string comes with its opening quote.
    fn next(&mut self) -> &'a str {
        let was = self.now;
        let b = self.s.as_bytes();
        while let Some(c) = b.get(self.at) {
            match c {
                b'#' => self.at += b[self.at..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - self.at),
                b',' => self.at += 1,
                c if c.is_ascii_whitespace() => self.at += 1,
                _ => break,
            }
        }
        let rest = &self.s[self.at..];
        let (skip, n) = match rest.as_bytes().first() {
            None => (0, 0),
            Some(b'{' | b'}' | b'[' | b']') => (1, 1),
            Some(b'"') => {
                let mut n = 1;
                while let Some(c) = rest.as_bytes().get(n).filter(|c| **c != b'"') {
                    n += if *c == b'\\' { 2 } else { 1 };
                }
                let n = n.min(rest.len());
                ((n + 1).min(rest.len()), n)
            }
            _ => {
                let n = rest.find(|c: char| c.is_ascii_whitespace() || ",{}[]\"#".contains(c)).unwrap_or(rest.len());
                (n, n)
            }
        };
        self.now = rest.get(..n).unwrap_or("");
        self.at += skip;
        was
    }
    fn name(&self) -> bool {
        self.now.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && self.now != "TRUE" && self.now != "FALSE"
    }
    /// `name` may be the start of a node: "Type {", "DEF x Type {", "USE x".
    fn starts_node(&self) -> bool {
        self.name() && (matches!(self.now, "USE" | "DEF") || self.s[self.at..].trim_start().starts_with('{'))
    }
    fn skip(&mut self) {
        let mut depth = 0;
        loop {
            match self.next() {
                "{" | "[" => depth += 1,
                "}" | "]" => depth -= 1,
                "" => return,
                _ => {}
            }
            if depth <= 0 {
                return;
            }
        }
    }
    /// The declaration and the body of a prototype; its nodes are not read.
    fn proto(&mut self) {
        while !matches!(self.now, "[" | "") {
            self.next();
        }
        self.skip();
        if self.now == "{" {
            self.skip();
        }
    }

    fn node(&mut self, depth: usize) -> Result<Option<Rc<Node>>, &'static str> {
        if depth > DEPTH {
            return Err(BAD);
        }
        let mut kind = self.next();
        if kind == "USE" {
            let n = self.next();
            return Ok(self.defs.get(n).cloned());
        }
        let mut def = None;
        if kind == "DEF" {
            def = Some(self.next());
            kind = self.next();
        }
        let mut n = Node { kind: kind.into(), ..Node::default() };
        if self.now == "{" {
            self.next();
            while !matches!(self.now, "}" | "") {
                let f = self.next();
                match (f, self.now) {
                    ("ROUTE", _) => (0..3).for_each(|_| {
                        self.next();
                    }),
                    ("PROTO" | "EXTERNPROTO", _) => self.proto(),
                    (_, "[") => {
                        self.next();
                        let from = self.at - self.now.len();
                        let mut plain = true;
                        while !matches!(self.now, "]" | "") {
                            if self.starts_node() {
                                n.kids.extend(self.node(depth + 1)?);
                                plain = false;
                            } else {
                                self.next();
                            }
                        }
                        if plain {
                            // Numbers stay as they are written, read when needed.
                            let text = self.s.get(from.min(self.at)..self.at).unwrap_or("").trim_end_matches(']');
                            let text = if text.contains('#') { text.lines().map(|l| l.split('#').next().unwrap_or("")).collect::<Vec<_>>().join(" ") } else { text.into() };
                            n.fields.insert(f.into(), text);
                        }
                        self.next();
                    }
                    (_, "NULL") => {
                        self.next();
                    }
                    _ if self.starts_node() => n.kids.extend(self.node(depth + 1)?),
                    _ => {
                        let mut v = String::new();
                        while !self.name() && !matches!(self.now, "}" | "" | "{" | "[" | "]") {
                            v.push_str(self.next());
                            v.push(' ');
                        }
                        // A stray bracket must not stop the reading.
                        if v.is_empty() && matches!(self.now, "{" | "]") {
                            self.next();
                        }
                        n.fields.insert(f.into(), v.trim_end().into());
                    }
                }
            }
            self.next();
        }
        let n = Rc::new(n);
        if let Some(d) = def {
            self.defs.insert(d.into(), n.clone());
        }
        Ok(Some(n))
    }
}

fn classic(s: &str) -> Result<Node, &'static str> {
    let mut w = Words { s, at: 0, now: "", defs: HashMap::new() };
    w.next();
    let mut root = Node { kind: "Scene".into(), ..Node::default() };
    while !w.now.is_empty() {
        match w.now {
            "PROTO" | "EXTERNPROTO" => w.proto(),
            "ROUTE" => (0..4).for_each(|_| {
                w.next();
            }),
            _ if w.starts_node() => root.kids.extend(w.node(0)?),
            _ => {
                w.next();
            }
        }
    }
    if root.kids.is_empty() { Err(BAD) } else { Ok(root) }
}

// ---------------------------------------------------------------- scene

fn walk(n: &Node, m: &M4, g: &mut Geo, depth: usize) {
    g.check();
    if depth > DEPTH {
        return;
    }
    let mut m = *m;
    let mut kids = &n.kids[..];
    match n.kind.as_str() {
        "Transform" => {
            let turn = |k: &str| match n.nums(k)[..] {
                [x, y, z, a, ..] => M4::axis_angle([x, y, z], a),
                _ => M4::ID,
            };
            let (c, o) = (n.vec("center", [0.0; 3]), turn("scaleOrientation"));
            for t in [M4::translation(n.vec("translation", [0.0; 3])), M4::translation(c), turn("rotation"), o, M4::scaling(n.vec("scale", [1.0; 3])), o.invert(), M4::translation(mul(c, -1.0))] {
                m = m.times(&t);
            }
        }
        "LOD" => kids = &kids[..kids.len().min(1)],
        "Switch" => {
            let k = n.num("whichChoice", -1.0);
            kids = if k >= 0.0 { kids.get(k as usize..).map_or(&[], |k| &k[..k.len().min(1)]) } else { &[] };
        }
        "Shape" => {
            for k in &n.kids {
                shape(k, &m, g);
            }
            return;
        }
        "Inline" => g.skipped += 1,
        "Scene" | "Group" | "Collision" | "Anchor" | "Billboard" | "StaticGroup" => {}
        _ => return,
    }
    for k in kids {
        walk(k, &m, g, depth + 1);
    }
}

fn shape(n: &Node, m: &M4, g: &mut Geo) {
    let up = m.times(&Up::Y.matrix().invert());
    let points = |g: &mut Geo| {
        let v = n.kids.iter().find(|k| k.kind.starts_with("Coordinate")).map(|c| c.nums("point")).unwrap_or_default();
        (g.points(m, triples(&v)), (v.len() / 3) as u32)
    };
    let runs = |key: &str, a: u32, n_pts: u32| -> Vec<Vec<u32>> {
        let v: Vec<u32> = n.nums(key).into_iter().map(|i| if i < 0.0 { u32::MAX } else if (i as u32) < n_pts { a + i as u32 } else { u32::MAX - 1 }).collect();
        v.split(|i| *i == u32::MAX).filter(|r| !r.is_empty()).map(<[u32]>::to_vec).collect()
    };
    let strip = |g: &mut Geo, r: &[u32]| {
        for (k, w) in r.windows(3).enumerate() {
            if k % 2 == 0 { g.tri(w[0], w[1], w[2]) } else { g.tri(w[1], w[0], w[2]) }
        }
    };
    match n.kind.as_str() {
        "IndexedFaceSet" => {
            let (a, c) = points(g);
            for r in runs("coordIndex", a, c) {
                g.poly(&r);
            }
        }
        "IndexedTriangleSet" => {
            let (a, c) = points(g);
            for t in runs("index", a, c).concat().as_chunks::<3>().0 {
                g.tri(t[0], t[1], t[2]);
            }
        }
        "TriangleSet" => {
            let (a, c) = points(g);
            (0..c / 3).for_each(|k| g.tri(a + k * 3, a + k * 3 + 1, a + k * 3 + 2));
        }
        "IndexedTriangleStripSet" => {
            let (a, c) = points(g);
            for r in runs("index", a, c) {
                strip(g, &r);
            }
        }
        "IndexedLineSet" => {
            let (a, c) = points(g);
            for r in runs("coordIndex", a, c) {
                g.lines.extend(r.windows(2).filter(|l| l.iter().all(|i| *i < a + c)).map(|l| [l[0], l[1]]));
            }
        }
        "ElevationGrid" => {
            let (w, d) = (n.num("xDimension", 0.0) as usize, n.num("zDimension", 0.0) as usize);
            let (dx, dz, h) = (n.num("xSpacing", 1.0), n.num("zSpacing", 1.0), n.nums("height"));
            if w < 2 || d < 2 || w.checked_mul(d).is_none_or(|k| k > h.len()) {
                return;
            }
            let a = g.points(m, (0..w * d).map(|i| [(i % w) as f64 * dx, h[i], (i / w) as f64 * dz]));
            for z in 0..d - 1 {
                for x in 0..w - 1 {
                    let i = a + (z * w + x) as u32;
                    let w = w as u32;
                    g.tri(i, i + w, i + w + 1);
                    g.tri(i, i + w + 1, i + 1);
                }
            }
        }
        "Box" => shapes::cuboid(g, m, n.vec("size", [2.0; 3])),
        "Sphere" => shapes::sphere(g, m, n.num("radius", 1.0)),
        "Cone" => shapes::cylinder(g, &up, n.num("bottomRadius", 1.0), 0.0, n.num("height", 2.0), (!n.off("bottom"), false)),
        "Cylinder" => {
            let r = n.num("radius", 1.0);
            shapes::cylinder(g, &up, r, r, n.num("height", 2.0), (!n.off("bottom"), !n.off("top")));
        }
        "Appearance" | "PointSet" | "LineSet" | "Text" => {}
        _ => g.skipped += 1,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{from, sample};

    #[test]
    fn samples() {
        assert!(!sample("vrml-nested.wrl").tris.is_empty());
    }

    #[test]
    fn shapes_use_and_comments() {
        let t = "#VRML V2.0 utf8\n# Shape { geometry Sphere {} }\nDEF B Shape { geometry Box { size 1 2 3 } }\nTransform { rotation 0 1 0 1.5707963 translation 0 0 10 children USE B }\nROUTE a.b TO c.d\nSwitch { choice Shape { geometry Sphere { radius 99 } } }\nShape { geometry IndexedLineSet { coord Coordinate { point [ 0 0 0, # one\n 0 0 10 ] } coordIndex [ 0 1 -1 ] } }";
        let m = from("u.wrl", t.as_bytes()).unwrap();
        assert_eq!((m.pts.len(), m.tris.len(), m.lines.len()), (18, 24, 1));
    }
}
