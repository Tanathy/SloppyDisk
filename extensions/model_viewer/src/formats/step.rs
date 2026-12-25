//! STEP (ISO 10303-21; AP203, AP214, AP242): solids, shells, faceted and tessellated
//! shapes, free curves, assemblies with their placements. Offset surfaces and strips of
//! AP242 tessellation are not read.

use super::brep::{expand, fill, Curve, Edge, Face, Frame, Loop, Surf};
use super::{Res, BAD};
use crate::geo::{flat, newell, Geo, Up};
use crate::math::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::f64::consts::TAU;
use std::rc::Rc;

enum V<'a> {
    None,
    Num(f64),
    Str,
    Ref(u32),
    Enum(&'a str),
    List(Vec<V<'a>>),
    /// A value with its type: PARAMETER_VALUE(0.5).
    Typed(&'a str, Vec<V<'a>>),
}

impl<'a> V<'a> {
    fn num(&self) -> f64 {
        match self {
            V::Num(v) => *v,
            _ => 0.0,
        }
    }
    fn id(&self) -> Option<u32> {
        if let V::Ref(r) = self { Some(*r) } else { None }
    }
    fn list(&self) -> &[V<'a>] {
        if let V::List(l) = self { l } else { &[] }
    }
    fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.list().iter().filter_map(V::id)
    }
    fn nums(&self) -> Vec<f64> {
        self.list().iter().map(V::num).collect()
    }
    fn no(&self) -> bool {
        matches!(self, V::Enum("F"))
    }
}

/// An entity: one type with its values, or several (a complex one).
struct Ent<'a>(Vec<(&'a str, Vec<V<'a>>)>);

const NOTHING: V<'static> = V::None;

impl<'a> Ent<'a> {
    fn of(&self, t: &str) -> Option<&[V<'a>]> {
        self.0.iter().find(|p| p.0 == t).map(|p| p.1.as_slice())
    }
    fn is(&self, t: &str) -> bool {
        self.of(t).is_some()
    }
    /// Value i of the first (mostly the only) type.
    fn v(&self, i: usize) -> &V<'a> {
        self.0.first().and_then(|p| p.1.get(i)).unwrap_or(&NOTHING)
    }
}

struct Reader<'a> {
    s: &'a str,
    at: usize,
}

const DEPTH: usize = 32;

impl<'a> Reader<'a> {
    fn peek(&mut self) -> u8 {
        let b = self.s.as_bytes();
        loop {
            match b.get(self.at) {
                Some(b'/') if b.get(self.at + 1) == Some(&b'*') => self.at = self.s[self.at..].find("*/").map_or(b.len(), |n| self.at + n + 2),
                Some(c) if c.is_ascii_whitespace() => self.at += 1,
                c => return c.copied().unwrap_or(0),
            }
        }
    }
    fn run(&mut self, ok: impl Fn(u8) -> bool) -> &'a str {
        let from = self.at;
        while self.s.as_bytes().get(self.at).is_some_and(|c| ok(*c)) {
            self.at += 1;
        }
        self.s.get(from..self.at).unwrap_or("")
    }
    fn name(&mut self) -> &'a str {
        self.run(|c| c.is_ascii_alphanumeric() || c == b'_')
    }
    fn list(&mut self, depth: usize) -> Option<Vec<V<'a>>> {
        if self.peek() != b'(' || depth > DEPTH {
            return None;
        }
        self.at += 1;
        let mut out = Vec::new();
        if self.peek() == b')' {
            self.at += 1;
            return Some(out);
        }
        loop {
            out.push(self.value(depth + 1)?);
            let c = self.peek();
            self.at += 1;
            match c {
                b',' => {}
                b')' => return Some(out),
                _ => return None,
            }
        }
    }
    fn value(&mut self, depth: usize) -> Option<V<'a>> {
        Some(match self.peek() {
            b'\'' => {
                self.at += string(&self.s.as_bytes()[self.at..]);
                V::Str
            }
            b'"' => {
                self.at += 1;
                self.run(|c| c != b'"');
                self.at += 1;
                V::Str
            }
            b'#' => {
                self.at += 1;
                V::Ref(self.run(|c| c.is_ascii_digit()).parse().ok()?)
            }
            b'.' if !self.s.as_bytes().get(self.at + 1).is_some_and(u8::is_ascii_digit) => {
                self.at += 1;
                let e = self.run(|c| c != b'.');
                self.at += 1;
                V::Enum(e)
            }
            b'(' => V::List(self.list(depth)?),
            b'$' | b'*' => {
                self.at += 1;
                V::None
            }
            c if c.is_ascii_alphabetic() => {
                let n = self.name();
                V::Typed(n, if self.peek() == b'(' { self.list(depth)? } else { Vec::new() })
            }
            _ => V::Num(self.run(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.' | b'e' | b'E')).parse().ok()?),
        })
    }
    fn entity(&mut self) -> Option<Ent<'a>> {
        if self.peek() != b'(' {
            return Some(Ent(vec![(self.name(), self.list(0)?)]));
        }
        self.at += 1;
        let mut parts = Vec::new();
        while self.peek() != b')' {
            let n = self.name();
            if n.is_empty() {
                return None;
            }
            parts.push((n, self.list(0)?));
        }
        Some(Ent(parts))
    }
}

/// The length of a string with its quotes; two quotes inside mean one.
fn string(b: &[u8]) -> usize {
    let mut i = 1;
    while i < b.len() {
        if b[i] == b'\'' {
            if b.get(i + 1) != Some(&b'\'') {
                return i + 1;
            }
            i += 1;
        }
        i += 1;
    }
    b.len()
}

type Memo<T> = RefCell<HashMap<u32, Option<Rc<T>>>>;
/// Points and polygons (a triangle each, but for faceted faces), and faces left out.
type Mesh = (Vec<V3>, Vec<Vec<u32>>, usize);

struct File<'a> {
    /// Entities as written; read when asked for.
    text: HashMap<u32, &'a str>,
    kinds: HashMap<&'a str, Vec<u32>>,
    angle: f64,
    curves: Memo<Curve>,
    surfs: Memo<Surf>,
    edges: Memo<Edge>,
    bodies: Memo<Mesh>,
    seen: RefCell<HashSet<u32>>,
    hidden: HashSet<u32>,
    /// Representations of one product definition; ones that belong together.
    reps: HashMap<u32, Vec<u32>>,
    related: HashMap<u32, Vec<u32>>,
    /// Parts of an assembly with their places.
    parts: HashMap<u32, Vec<(u32, M4)>>,
}

const SOLIDS: [&str; 3] = ["MANIFOLD_SOLID_BREP", "FACETED_BREP", "BREP_WITH_VOIDS"];
const MODELS: [&str; 2] = ["SHELL_BASED_SURFACE_MODEL", "FACE_BASED_SURFACE_MODEL"];
const SHELLS: [&str; 3] = ["CLOSED_SHELL", "OPEN_SHELL", "CONNECTED_FACE_SET"];
const TESSELLATED: [&str; 2] = ["TRIANGULATED_FACE", "TRIANGULATED_SURFACE_SET"];
const STRIPS: [&str; 2] = ["COMPLEX_TRIANGULATED_FACE", "COMPLEX_TRIANGULATED_SURFACE_SET"];

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    let text = String::from_utf8_lossy(b);
    if !text.contains("ISO-10303-21") {
        return Err(BAD);
    }
    let mut f = File::index(&text, g)?;
    f.structure();
    let children: HashSet<u32> = f.parts.values().flatten().map(|p| p.0).collect();
    let mut roots: Vec<u32> = f.reps.keys().chain(f.parts.keys()).copied().filter(|d| !children.contains(d)).collect();
    roots.sort_unstable();
    roots.dedup();
    for r in roots {
        f.product(r, &M4::ID, g, 0);
    }
    // Shapes no product leads to.
    let mut held = HashSet::new();
    for k in SOLIDS {
        for e in f.all(k) {
            held.extend(e.v(1).id());
            held.extend(e.v(2).ids());
        }
    }
    for k in MODELS {
        held.extend(f.all(k).flat_map(|e| e.v(1).ids().collect::<Vec<_>>()));
    }
    for k in ["ORIENTED_CLOSED_SHELL", "ORIENTED_OPEN_SHELL"] {
        held.extend(f.all(k).filter_map(|e| e.v(2).id()));
    }
    for k in SOLIDS.iter().chain(&MODELS).chain(&TESSELLATED).chain(&STRIPS).chain(&SHELLS) {
        for id in f.kinds.get(k).into_iter().flatten() {
            if !f.seen.borrow().contains(id) && !held.contains(id) {
                f.item(*id, &M4::ID, g, 0);
            }
        }
    }
    Ok(Up::Z)
}

impl<'a> File<'a> {
    fn index(s: &'a str, g: &Geo) -> Result<File<'a>, &'static str> {
        let b = s.as_bytes();
        let mut f = File {
            text: HashMap::new(),
            kinds: HashMap::new(),
            angle: 1.0,
            curves: Memo::default(),
            surfs: Memo::default(),
            edges: Memo::default(),
            bodies: Memo::default(),
            seen: RefCell::default(),
            hidden: HashSet::new(),
            reps: HashMap::new(),
            related: HashMap::new(),
            parts: HashMap::new(),
        };
        let mut r = Reader { s, at: s.find("DATA").ok_or(BAD)? };
        while r.at < b.len() {
            // To the end of the statement.
            let from = r.at;
            while let Some(c) = b.get(r.at) {
                match c {
                    b';' => break,
                    b'\'' => r.at += string(&b[r.at..]),
                    b'/' if b.get(r.at + 1) == Some(&b'*') => {
                        r.peek();
                    }
                    _ => r.at += 1,
                }
            }
            let end = r.at.min(b.len());
            let Some(line) = s.get(from..end) else { break };
            r.at = end + 1;
            let mut l = Reader { s: line, at: 0 };
            if l.peek() != b'#' {
                continue;
            }
            l.at += 1;
            let Ok(id) = l.run(|c| c.is_ascii_digit()).parse::<u32>() else { continue };
            if l.peek() != b'=' {
                continue;
            }
            l.at += 1;
            let complex = l.peek() == b'(';
            let body = &line[l.at..];
            if complex {
                for (n, _) in (Reader { s: body, at: 0 }).entity().into_iter().flat_map(|e| e.0) {
                    f.kinds.entry(n).or_default().push(id);
                }
            } else {
                f.kinds.entry(l.name()).or_default().push(id);
            }
            f.text.insert(id, body);
            if f.text.len().is_multiple_of(65536) {
                g.check();
            }
        }
        if f.text.is_empty() { Err(BAD) } else { Ok(f) }
    }

    fn get(&self, id: u32) -> Option<Ent<'a>> {
        Reader { s: self.text.get(&id)?, at: 0 }.entity()
    }
    fn at(&self, v: &V) -> Option<Ent<'a>> {
        self.get(v.id()?)
    }
    fn all<'s>(&'s self, kind: &str) -> impl Iterator<Item = Ent<'a>> + 's {
        self.kinds.get(kind).into_iter().flatten().filter_map(|i| self.get(*i))
    }
    /// Made once; while it is being made (a circle of references): nothing.
    fn once<T>(memo: &Memo<T>, id: Option<u32>, make: impl FnOnce(u32) -> Option<T>) -> Option<Rc<T>> {
        let id = id?;
        if let Some(t) = memo.borrow().get(&id) {
            return t.clone();
        }
        memo.borrow_mut().insert(id, None);
        let t = make(id).map(Rc::new);
        memo.borrow_mut().insert(id, t.clone());
        t
    }

    // ------------------------------------------------------------ structure

    fn structure(&mut self) {
        if self.all("PLANE_ANGLE_UNIT").any(|e| e.is("CONVERSION_BASED_UNIT")) {
            self.angle = 1f64.to_radians();
        }
        let mut hidden = HashSet::new();
        for id in self.all("INVISIBILITY").flat_map(|e| e.v(0).ids().collect::<Vec<_>>()) {
            match self.get(id) {
                Some(e) if e.is("STYLED_ITEM") || e.is("OVER_RIDING_STYLED_ITEM") => hidden.extend(e.v(2).id()),
                Some(e) if e.is("PRESENTATION_LAYER_ASSIGNMENT") => hidden.extend(e.v(2).ids()),
                _ => {
                    hidden.insert(id);
                }
            }
        }
        self.hidden = hidden;
        let shape_of = |v: &V| self.at(v).filter(|e| e.is("PRODUCT_DEFINITION_SHAPE")).and_then(|e| e.v(2).id());
        let (mut reps, mut related, mut place, mut parts) = (HashMap::<u32, Vec<u32>>::new(), HashMap::<u32, Vec<u32>>::new(), HashMap::new(), HashMap::<u32, Vec<(u32, M4)>>::new());
        for e in self.all("SHAPE_DEFINITION_REPRESENTATION") {
            if let (Some(d), Some(r)) = (shape_of(e.v(0)), e.v(1).id()) {
                if self.get(d).is_some_and(|e| e.0[0].0.starts_with("PRODUCT_DEFINITION")) {
                    reps.entry(d).or_default().push(r);
                }
            }
        }
        // Without a placement between them they describe the same part.
        for e in self.all("SHAPE_REPRESENTATION_RELATIONSHIP").filter(|e| !e.is("REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION")) {
            let v = e.of("REPRESENTATION_RELATIONSHIP").unwrap_or(&e.0[0].1);
            if let (Some(a), Some(b)) = (v.get(2).and_then(V::id), v.get(3).and_then(V::id)) {
                related.entry(a).or_default().push(b);
                related.entry(b).or_default().push(a);
            }
        }
        for e in self.all("CONTEXT_DEPENDENT_SHAPE_REPRESENTATION") {
            let by = self.at(e.v(0)).and_then(|r| self.at(r.of("REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION")?.first()?));
            if let (Some(t), Some(use_)) = (by.filter(|t| t.is("ITEM_DEFINED_TRANSFORMATION")), shape_of(e.v(1))) {
                // The part's own frame onto the one in the assembly.
                place.insert(use_, self.frame(t.v(3)).matrix().times(&self.frame(t.v(2)).matrix().invert()));
            }
        }
        for id in self.kinds.get("NEXT_ASSEMBLY_USAGE_OCCURRENCE").into_iter().flatten() {
            let Some(e) = self.get(*id) else { continue };
            if let (Some(up), Some(part)) = (e.v(3).id(), e.v(4).id()) {
                parts.entry(up).or_default().push((part, place.get(id).copied().unwrap_or(M4::ID)));
            }
        }
        (self.reps, self.related, self.parts) = (reps, related, parts);
    }

    fn product(&self, id: u32, m: &M4, g: &mut Geo, depth: usize) {
        g.check();
        if depth > 32 {
            return;
        }
        let mut done = HashSet::new();
        for r in self.reps.get(&id).into_iter().flatten() {
            self.shapes(*r, m, g, &mut done, depth);
        }
        for (p, at) in self.parts.get(&id).into_iter().flatten() {
            self.product(*p, &m.times(at), g, depth + 1);
        }
    }

    fn shapes(&self, rep: u32, m: &M4, g: &mut Geo, done: &mut HashSet<u32>, depth: usize) {
        if !done.insert(rep) || depth > 32 {
            return;
        }
        for i in self.get(rep).iter().flat_map(|e| e.v(1).ids()) {
            self.item(i, m, g, depth);
        }
        for r in self.related.get(&rep).into_iter().flatten() {
            self.shapes(*r, m, g, done, depth + 1);
        }
    }

    fn item(&self, id: u32, m: &M4, g: &mut Geo, depth: usize) {
        self.seen.borrow_mut().insert(id);
        let Some(e) = self.get(id).filter(|_| !self.hidden.contains(&id)) else { return };
        let kind = e.0[0].0;
        if kind == "MAPPED_ITEM" {
            if let Some(map) = self.at(e.v(1)) {
                let at = self.frame(e.v(2)).matrix().times(&self.frame(map.v(0)).matrix().invert());
                if let Some(r) = map.v(1).id() {
                    self.shapes(r, &m.times(&at), g, &mut HashSet::new(), depth + 1);
                }
            }
        } else if matches!(kind, "GEOMETRIC_CURVE_SET" | "GEOMETRIC_SET") {
            for c in e.v(1).ids() {
                self.free_curve(c, m, g);
            }
        } else if let Some(b) = Self::once(&self.bodies, Some(id), |_| self.body(&e, g)) {
            let a = g.points(m, b.0.iter().copied());
            let mut f = Vec::new();
            for p in &b.1 {
                f.clear();
                f.extend(p.iter().map(|i| a + i));
                g.poly(&f);
            }
            g.skipped += b.2;
        }
    }

    // ------------------------------------------------------------ geometry

    fn xyz(&self, v: &V) -> Option<V3> {
        let e = self.at(v)?;
        let c = e.v(1).list();
        let n = |i: usize| c.get(i).map_or(0.0, V::num);
        (!c.is_empty()).then(|| [n(0), n(1), n(2)])
    }
    fn frame(&self, v: &V) -> Frame {
        let z = [0.0, 0.0, 1.0];
        match self.at(v) {
            Some(e) => Frame::new(self.xyz(e.v(1)).unwrap_or_default(), self.xyz(e.v(2)).unwrap_or(z), self.xyz(e.v(3))),
            None => Frame::new([0.0; 3], z, None),
        }
    }
    fn vector(&self, v: &V) -> V3 {
        let Some(e) = self.at(v) else { return [1.0, 0.0, 0.0] };
        mul(norm(self.xyz(e.v(1)).unwrap_or([1.0, 0.0, 0.0])), if e.v(2).num() != 0.0 { e.v(2).num() } else { 1.0 })
    }

    /// Knots given with their counts, or following from the kind of spline.
    fn knots(e: &Ent, with: Option<(&V, &V)>, deg: usize, n: usize) -> Vec<f64> {
        if let Some((m, k)) = with {
            return expand(&m.nums(), &k.nums());
        }
        let is = |s: &str| e.0.iter().any(|p| p.0.starts_with(s));
        let ends = |inner: Vec<f64>, last: f64| [vec![0.0; deg + 1], inner, vec![last; deg + 1]].concat();
        if is("UNIFORM") {
            return (0..n + deg + 1).map(|i| i as f64 - deg as f64).collect();
        }
        if is("BEZIER") {
            let s = (n.saturating_sub(1) / deg.max(1)).max(1);
            return ends((1..s).flat_map(|k| std::iter::repeat_n(k as f64, deg)).collect(), s as f64);
        }
        let inner = n.saturating_sub(deg + 1);
        ends((1..=inner).map(|k| k as f64).collect(), inner as f64 + 1.0)
    }

    fn curve(&self, v: &V) -> Option<Rc<Curve>> {
        Self::once(&self.curves, v.id(), |id| {
            let e = self.get(id)?;
            match e.0[0].0 {
                "LINE" => return Some(Curve::line(self.xyz(e.v(1))?, self.vector(e.v(2)), [f64::NEG_INFINITY, f64::INFINITY])),
                "CIRCLE" => return Some(Curve::ellipse(self.frame(e.v(1)), e.v(2).num(), e.v(2).num(), [0.0, TAU])),
                "ELLIPSE" => return Some(Curve::ellipse(self.frame(e.v(1)), e.v(2).num(), e.v(3).num(), [0.0, TAU])),
                "POLYLINE" => return Curve::poly(e.v(1).list().iter().map(|p| self.xyz(p)).collect::<Option<_>>()?),
                "TRIMMED_CURVE" | "SURFACE_CURVE" | "SEAM_CURVE" | "INTERSECTION_CURVE" => {
                    let c = self.curve(e.v(1))?;
                    // The same curve under another number.
                    let whole = c.finite().then_some(c.range)?;
                    return Curve::chain(vec![(c, whole[0], whole[1])]);
                }
                _ => {}
            }
            if let Some(v) = e.of("COMPOSITE_CURVE") {
                let mut p = Vec::new();
                for s in v.get(1)?.ids() {
                    let s = self.get(s)?;
                    let (c, a, b) = self.trimmed(s.v(2))?;
                    p.push(if s.v(1).no() { (c, b, a) } else { (c, a, b) });
                }
                return Curve::chain(p);
            }
            // A simple entity has all values in a row, a complex one in parts.
            let simple = &e.0[0].1;
            let head = e.of("B_SPLINE_CURVE").or_else(|| if e.0[0].0.contains("_CURVE") { simple.get(1..) } else { None })?;
            let deg = head.first()?.num() as usize;
            let p: Vec<V3> = head.get(1)?.list().iter().map(|p| self.xyz(p)).collect::<Option<_>>()?;
            let k = e.of("B_SPLINE_CURVE_WITH_KNOTS").and_then(|v| v.get(if e.0.len() == 1 { 6.. } else { 0.. })).and_then(|v| Some((v.first()?, v.get(1)?)));
            let k = Self::knots(&e, k, deg, p.len());
            Curve::bspline(deg, p, k, e.of("RATIONAL_B_SPLINE_CURVE").and_then(|w| Some(w.first()?.nums())))
        })
    }

    /// A curve with the parameters it runs between.
    fn trimmed(&self, v: &V) -> Option<(Rc<Curve>, f64, f64)> {
        let e = self.at(v)?;
        if !e.is("TRIMMED_CURVE") {
            let c = self.curve(v)?;
            let r = c.range;
            return c.finite().then_some((c, r[0], r[1]));
        }
        let c = self.curve(e.v(1))?;
        let f = if c.period > 0.0 { self.angle } else { 1.0 };
        let end = |v: &V| {
            let by_number = v.list().iter().find_map(|x| match x {
                V::Num(n) => Some(*n),
                V::Typed("PARAMETER_VALUE", n) => n.first().map(V::num),
                _ => None,
            });
            by_number.map(|n| n * f).or_else(|| v.list().iter().find_map(|x| self.xyz(x)).map(|p| c.closest(p, None)))
        };
        let (mut a, mut b) = (end(e.v(2))?, end(e.v(3))?);
        if e.v(4).no() {
            (a, b) = (b, a);
        }
        if c.period > 0.0 && b <= a {
            b += c.period;
        }
        Some(if e.v(4).no() { (c, b, a) } else { (c, a, b) })
    }

    fn free_curve(&self, id: u32, m: &M4, g: &mut Geo) {
        if self.hidden.contains(&id) || self.get(id).is_some_and(|e| e.is("CARTESIAN_POINT")) {
            return;
        }
        match self.trimmed(&V::Ref(id)).and_then(|t| Curve::chain(vec![t])) {
            Some(c) => g.polyline(m, &c.points(), false),
            None => g.skipped += 1,
        }
    }

    fn surface(&self, v: &V) -> Option<Rc<Surf>> {
        Self::once(&self.surfs, v.id(), |id| {
            let e = self.get(id)?;
            let (f, r) = (|| self.frame(e.v(1)), e.v(2).num());
            match e.0[0].0 {
                "PLANE" => return Some(Surf::plane(f())),
                "CYLINDRICAL_SURFACE" => return Some(Surf::cylinder(f(), r)),
                "CONICAL_SURFACE" => return Some(Surf::cone(f(), r, e.v(3).num() * self.angle)),
                "SPHERICAL_SURFACE" => return Some(Surf::sphere(f(), r)),
                "TOROIDAL_SURFACE" | "DEGENERATE_TOROIDAL_SURFACE" => return Some(Surf::torus(f(), r, e.v(3).num())),
                "SURFACE_OF_REVOLUTION" => {
                    let axis = self.at(e.v(2))?;
                    let c = self.curve(e.v(1)).filter(|c| c.finite());
                    return Some(Surf::turned(c?, self.xyz(axis.v(1))?, self.xyz(axis.v(2)).unwrap_or([0.0, 0.0, 1.0]), [0.0, TAU]));
                }
                "SURFACE_OF_LINEAR_EXTRUSION" => return Some(Surf::swept(self.curve(e.v(1))?, self.vector(e.v(2)), [f64::NEG_INFINITY, f64::INFINITY])),
                _ => {}
            }
            let simple = &e.0[0].1;
            let head = e.of("B_SPLINE_SURFACE").or_else(|| if e.0[0].0.contains("_SURFACE") { simple.get(1..) } else { None })?;
            let (du, dv) = (head.first()?.num() as usize, head.get(1)?.num() as usize);
            let rows = head.get(2)?.list();
            let p: Vec<V3> = rows.iter().flat_map(V::list).map(|p| self.xyz(p)).collect::<Option<_>>()?;
            let k = e.of("B_SPLINE_SURFACE_WITH_KNOTS").and_then(|v| v.get(if e.0.len() == 1 { 8.. } else { 0.. }));
            let with = |i: usize| k.and_then(|v| Some((v.get(i)?, v.get(i + 2)?)));
            let nv = p.len().checked_div(rows.len())?;
            let (ku, kv) = (Self::knots(&e, with(0), du, rows.len()), Self::knots(&e, with(1), dv, nv));
            let w = e.of("RATIONAL_B_SPLINE_SURFACE").and_then(|w| Some(w.first()?.list().iter().flat_map(V::nums).collect()));
            Surf::bspline(du, dv, rows.len(), p, ku, kv, w)
        })
        .or_else(|| {
            let e = self.at(v)?;
            matches!(e.0[0].0, "RECTANGULAR_TRIMMED_SURFACE" | "CURVE_BOUNDED_SURFACE").then(|| self.surface(e.v(1)))?
        })
    }

    fn edge(&self, v: &V) -> Option<Rc<Edge>> {
        Self::once(&self.edges, v.id(), |id| {
            let e = self.get(id).filter(|e| e.is("EDGE_CURVE"))?;
            let end = |v: &V| self.xyz(self.at(v)?.v(1));
            let mut c = e.v(3).id()?;
            // To the curve itself: a line is known as one, and has no ends of its own.
            for _ in 0..8 {
                match self.get(c) {
                    Some(s) if matches!(s.0[0].0, "SURFACE_CURVE" | "SEAM_CURVE" | "INTERSECTION_CURVE" | "TRIMMED_CURVE") => c = s.v(1).id()?,
                    _ => break,
                }
            }
            let ends = (end(e.v(1))?, end(e.v(2))?);
            Some(Edge { curve: self.curve(&V::Ref(c))?, ends: Some(ends), sense: !e.v(4).no(), flat: false, cut: Default::default() })
        })
    }

    // ------------------------------------------------------------ bodies

    fn body(&self, e: &Ent, g: &Geo) -> Option<Mesh> {
        let mut out: Mesh = Default::default();
        let kind = e.0[0].0;
        if SOLIDS.contains(&kind) {
            for s in e.v(1).id().into_iter().chain(e.v(2).ids()) {
                self.shell(s, &mut out, g, 0);
            }
        } else if MODELS.contains(&kind) {
            for s in e.v(1).ids() {
                self.shell(s, &mut out, g, 0);
            }
        } else if SHELLS.contains(&kind) {
            for f in e.v(1).ids() {
                self.face(f, &mut out, g);
            }
        } else if TESSELLATED.contains(&kind) {
            let coords = self.at(e.v(1)).filter(|c| c.is("COORDINATES_LIST"))?;
            out.0 = coords.v(2).list().iter().map(|p| p.nums()).map(|p| std::array::from_fn(|i| p.get(i).copied().unwrap_or(0.0))).collect();
            let v = &e.0[0].1;
            let own = v.get(v.len().checked_sub(2)?)?.nums();
            // From 1; through the face's own list of points when it has one.
            let at = |i: f64| (if own.is_empty() { i } else { own.get(i as usize - 1).copied().unwrap_or(0.0) }) as u32;
            out.1 = v.last()?.list().iter().map(|t| t.nums()).filter(|t| t.iter().all(|i| *i >= 1.0)).map(|t| t.into_iter().map(|i| at(i).wrapping_sub(1)).collect()).collect();
            out.1.retain(|t: &Vec<u32>| t.iter().all(|i| (*i as usize) < out.0.len()));
        } else if STRIPS.contains(&kind) {
            out.2 = 1;
        } else {
            return None;
        }
        Some(out)
    }

    fn shell(&self, id: u32, out: &mut Mesh, g: &Geo, depth: usize) {
        let Some(e) = self.get(id).filter(|_| depth < 8) else { return };
        if e.is("ORIENTED_CLOSED_SHELL") || e.is("ORIENTED_OPEN_SHELL") {
            if let Some(s) = e.v(2).id() {
                self.shell(s, out, g, depth + 1);
            }
            return;
        }
        for f in e.v(1).ids() {
            self.face(f, out, g);
        }
    }

    fn face(&self, id: u32, out: &mut Mesh, g: &Geo) {
        g.check();
        if self.hidden.contains(&id) {
            return;
        }
        match self.cut(id, 0) {
            Some((p, t)) => {
                let a = out.0.len() as u32;
                out.0.extend(p);
                out.1.extend(t.into_iter().map(|f| f.into_iter().map(|i| a + i).collect()));
            }
            None => out.2 += 1,
        }
    }

    fn cut(&self, id: u32, depth: usize) -> Option<(Vec<V3>, Vec<Vec<u32>>)> {
        let e = self.get(id)?;
        if e.is("ORIENTED_FACE") && depth < 4 {
            return self.cut(e.v(2).id()?, depth + 1);
        }
        let faceted = e.is("FACE");
        if !faceted && !e.is("ADVANCED_FACE") && !e.is("FACE_SURFACE") {
            return None;
        }
        let bounds: Vec<Ent> = e.v(1).ids().filter_map(|b| self.get(b)).collect();
        let named = bounds.iter().any(|b| b.is("FACE_OUTER_BOUND"));
        let (mut loops, mut polys) = (Vec::new(), Vec::<Vec<V3>>::new());
        for b in &bounds {
            let (l, back) = (self.at(b.v(1))?, b.v(2).no());
            if l.is("VERTEX_LOOP") {
                continue;
            }
            if l.is("POLY_LOOP") {
                let mut p: Vec<V3> = l.v(1).list().iter().map(|p| self.xyz(p)).collect::<Option<_>>()?;
                if back {
                    p.reverse();
                }
                // The outline first.
                polys.insert(if b.is("FACE_OUTER_BOUND") { 0 } else { polys.len() }, p);
                continue;
            }
            let mut edges = Vec::new();
            for o in l.of("EDGE_LOOP")?.get(1)?.ids() {
                let o = self.get(o)?;
                edges.push((self.edge(o.v(3))?, o.v(4).no() == back));
            }
            if back {
                edges.reverse();
            }
            loops.push(Loop { edges, outer: named.then(|| b.is("FACE_OUTER_BOUND")) });
        }
        if !polys.is_empty() {
            if !loops.is_empty() {
                return None;
            }
            if polys.len() == 1 {
                let p = polys.remove(0);
                let f = (0..p.len() as u32).collect();
                return Some((p, vec![f]));
            }
            let (n, p) = (newell(&polys[0]), polys.concat());
            let q: Vec<Vec<[f64; 2]>> = polys.iter().map(|l| flat(l, n)).collect();
            let (mut segs, mut a) = (Vec::new(), 0);
            for l in &polys {
                segs.extend((0..l.len()).map(|i| [a + i, a + (i + 1) % l.len()]));
                a += l.len();
            }
            let t = fill(&q.concat(), &segs, &q)?;
            return Some((p, t.into_iter().map(|t| t.map(|i| i as u32).to_vec()).collect()));
        }
        if faceted {
            return None;
        }
        let f = Face { surf: self.surface(e.v(2))?, loops, sense: !e.v(3).no() };
        let (p, t) = f.mesh()?;
        Some((p, t.into_iter().map(|t| t.map(|i| i as u32).to_vec()).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{bodies, from, has};
    use crate::geo::{dot3, sub3};

    #[test]
    fn exact_shapes() {
        use std::f64::consts::PI;
        let b = bodies("brep-shapes.step", super::load);
        has(&b, 4.0 * PI * 625.0, true, "sphere");
        has(&b, 2.0 * PI * 20.0 * 50.0 + 2.0 * PI * 400.0, true, "cylinder");
        has(&b, PI * 30.0 * 40f64.hypot(10.0) + PI * 500.0, true, "cone");
        has(&b, 4.0 * PI * PI * 30.0 * 8.0, true, "torus");
        has(&b, PI / 2.0 * 30.0 * 50.0, false, "quarter of a cylinder");
        has(&b, 6400.0 - PI * 144.0, false, "plate with a hole");
        // Those and a bump; a hidden sheet is left out.
        assert_eq!(b.len(), 7, "{b:?}");
        let block = 2.0 * (6000.0 + 4000.0 + 2400.0) - 2.0 * PI * 225.0 + 2.0 * PI * 15.0 * 40.0;
        has(&bodies("brep-box-hole.step", super::load), block, true, "drilled block");
        // Twice the same bolt and once the block, each at its place.
        let b = bodies("brep-assembly.step", super::load);
        assert_eq!(b.len(), 3, "{b:?}");
        assert!((b[0].0 - b[1].0).abs() < 1e-3 * b[0].0 && b.iter().all(|b| b.1 == 0), "{b:?}");
        has(&b, block, true, "block in the assembly");
    }

    /// A square plate with a square hole out of POLY_LOOPs, in a file no product leads to.
    #[test]
    fn faceted_with_a_hole() {
        let pt = |i: usize, p: [i32; 2]| format!("#{i}=CARTESIAN_POINT('it''s; (',({}.,{}.E0,0.));\n", p[0], p[1]);
        let mut t = "ISO-10303-21;\nHEADER;\nENDSEC;\nDATA;\n/* #9=X(; */\n".to_string();
        for (i, p) in [[0, 0], [4, 0], [4, 4], [0, 4], [1, 1], [1, 3], [3, 3], [3, 1]].into_iter().enumerate() {
            t += &pt(i + 1, p);
        }
        t += "#11=POLY_LOOP('',(#1,#2,#3,#4));\n#12=POLY_LOOP('',(#5,#6,#7,#8));\n#13=FACE_BOUND('',#12,.T.);\n#14=FACE_OUTER_BOUND('',#11,.T.);\n#15=FACE('',(#13,#14));\n#16=OPEN_SHELL('',(#15));\nENDSEC;\nEND-ISO-10303-21;\n";
        let m = from("h.stp", t.as_bytes()).unwrap();
        let area = |t: &[u32; 3]| {
            let [a, b, c] = t.map(|i| m.pts[i as usize]);
            let (u, v) = (sub3(b, a), sub3(c, a));
            (dot3(u, u) * dot3(v, v) - dot3(u, v).powi(2)).max(0.0).sqrt() * 0.5
        };
        // 12 of 16, where the half diagonal (the unit) is 2√2.
        assert!((m.tris.iter().map(area).sum::<f32>() - 1.5).abs() < 1e-4);
    }
}
