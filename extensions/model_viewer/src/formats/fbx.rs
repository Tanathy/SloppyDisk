//! FBX, binary and text: 7.x, and 6.x where the mesh is inside its model. The rest
//! pose, skins applied.

use super::{le, triples, Res, BAD, VARIANT};
use crate::geo::{Geo, Up};
use crate::math::*;
use std::collections::HashMap;
use std::io::Read;

enum P {
    Num(f64),
    Str(String),
    List(Vec<f64>),
}

struct Rec {
    name: String,
    props: Vec<P>,
    kids: Vec<Rec>,
}

const DEPTH: usize = 64;

impl Rec {
    fn kid(&self, n: &str) -> Option<&Rec> {
        self.kids.iter().find(|k| k.name == n)
    }
    /// All numbers of a child: one array (7.x) or many values (6.x).
    fn nums(&self, n: &str) -> Option<Vec<f64>> {
        let mut out = Vec::new();
        for p in &self.kid(n)?.props {
            match p {
                P::Num(v) => out.push(*v),
                P::List(l) => out.extend_from_slice(l),
                P::Str(_) => {}
            }
        }
        Some(out)
    }
    fn text(&self, i: usize) -> &str {
        match self.props.get(i) {
            Some(P::Str(s)) => s,
            _ => "",
        }
    }
    /// An object's own id: a number in 7.x, its name in 6.x.
    fn id(&self, i: usize) -> String {
        match self.props.get(i) {
            Some(P::Num(v)) => format!("{v}"),
            Some(P::Str(s)) => s.clone(),
            _ => String::new(),
        }
    }
    /// The numbers of a setting (Properties70: after four words; Properties60: after three).
    fn set(&self, key: &str) -> Option<Vec<f64>> {
        let l = self.kids.iter().find(|k| k.name.starts_with("Properties"))?;
        let p = l.kids.iter().find(|p| p.text(0) == key)?;
        Some(p.props.iter().skip(if l.name == "Properties60" { 3 } else { 4 }).filter_map(|p| if let P::Num(v) = p { Some(*v) } else { None }).collect())
    }
    fn vec(&self, key: &str, or: f64) -> V3 {
        match self.set(key).as_deref() {
            Some([x, y, z, ..]) => [*x, *y, *z],
            _ => [or; 3],
        }
    }
}

struct Bin<'a> {
    b: &'a [u8],
    at: usize,
    wide: bool,
}

impl Bin<'_> {
    fn u32(&mut self) -> Result<u32, &'static str> {
        self.at += 4;
        le(self.b, self.at - 4).map(u32::from_le_bytes).ok_or(BAD)
    }
    fn size(&mut self) -> Result<usize, &'static str> {
        if self.wide {
            self.at += 8;
            return le(self.b, self.at - 8).map(|v| u64::from_le_bytes(v) as usize).ok_or(BAD);
        }
        self.u32().map(|v| v as usize)
    }
    fn take(&mut self, n: usize) -> Result<&[u8], &'static str> {
        let r = self.b.get(self.at..self.at.checked_add(n).ok_or(BAD)?).ok_or(BAD)?;
        self.at += n;
        Ok(r)
    }

    fn value(&mut self) -> Result<P, &'static str> {
        let kind = self.take(1)?[0];
        Ok(match kind {
            b'C' | b'B' => P::Num(self.take(1)?[0] as f64),
            b'Y' => P::Num(i16::from_le_bytes(self.take(2)?.try_into().map_err(|_| BAD)?) as f64),
            b'S' | b'R' => {
                let n = self.u32()? as usize;
                let b = self.take(n)?;
                // Raw bytes are pictures.
                P::Str(if kind == b'S' { String::from_utf8_lossy(b).into_owned() } else { String::new() })
            }
            b'I' | b'F' | b'D' | b'L' => {
                let n = if matches!(kind, b'I' | b'F') { 4 } else { 8 };
                P::Num(numbers(kind.to_ascii_lowercase(), self.take(n)?).first().copied().unwrap_or(0.0))
            }
            b'i' | b'f' | b'd' | b'l' | b'b' | b'c' => {
                let (count, packed, n) = (self.u32()? as usize, self.u32()?, self.u32()? as usize);
                let raw = self.take(n)?;
                if packed == 0 {
                    P::List(numbers(kind, raw))
                } else {
                    let mut v = Vec::new();
                    flate2::read::ZlibDecoder::new(raw).take(count as u64 * 8).read_to_end(&mut v).map_err(|_| BAD)?;
                    P::List(numbers(kind, &v))
                }
            }
            _ => return Err(BAD),
        })
    }

    /// None: the empty record that ends a list.
    fn record(&mut self, depth: usize) -> Result<Option<Rec>, &'static str> {
        let (end, count, _) = (self.size()?, self.size()?, self.size()?);
        let n = self.take(1)?[0] as usize;
        let name = String::from_utf8_lossy(self.take(n)?).into_owned();
        if end == 0 {
            return Ok(None);
        }
        if end < self.at || end > self.b.len() || depth > DEPTH {
            return Err(BAD);
        }
        let mut r = Rec { name, props: Vec::new(), kids: Vec::new() };
        for _ in 0..count {
            r.props.push(self.value()?);
        }
        while self.at < end {
            match self.record(depth + 1)? {
                Some(k) => r.kids.push(k),
                None => break,
            }
        }
        self.at = end;
        Ok(Some(r))
    }
}

fn numbers(kind: u8, b: &[u8]) -> Vec<f64> {
    match kind {
        b'f' => b.as_chunks().0.iter().map(|v| f32::from_le_bytes(*v) as f64).collect(),
        b'd' => b.as_chunks().0.iter().map(|v| f64::from_le_bytes(*v)).collect(),
        b'i' => b.as_chunks().0.iter().map(|v| i32::from_le_bytes(*v) as f64).collect(),
        b'l' => b.as_chunks().0.iter().map(|v| i64::from_le_bytes(*v) as f64).collect(),
        _ => b.iter().map(|v| *v as f64).collect(),
    }
}

struct Text<'a> {
    b: &'a [u8],
    at: usize,
}

impl Text<'_> {
    fn peek(&self) -> u8 {
        self.b.get(self.at).copied().unwrap_or(0)
    }
    fn blank(&mut self) {
        while self.at < self.b.len() {
            match self.peek() {
                b';' => self.at += self.b[self.at..].iter().position(|c| *c == b'\n').unwrap_or(self.b.len() - self.at),
                c if c.is_ascii_whitespace() => self.at += 1,
                _ => break,
            }
        }
    }

    /// "Name: value, value { records }"; "Name: *count { a: 1,2,3 }" is one array.
    fn record(&mut self, depth: usize) -> Result<Rec, &'static str> {
        if depth > DEPTH {
            return Err(BAD);
        }
        let n = self.b[self.at..].iter().take(200).position(|c| *c == b':').ok_or(BAD)?;
        let name = String::from_utf8_lossy(&self.b[self.at..self.at + n]).trim().to_owned();
        self.at += n + 1;
        let (mut r, mut run, mut array) = (Rec { name, props: Vec::new(), kids: Vec::new() }, Vec::new(), false);
        loop {
            while matches!(self.peek(), b' ' | b'\t' | b'\r') {
                self.at += 1;
            }
            match self.peek() {
                0 | b'{' | b'}' | b'\n' => break,
                b',' => {
                    // A list may run on over several lines.
                    self.at += 1;
                    self.blank();
                }
                b'"' => {
                    let n = self.b[self.at + 1..].iter().position(|c| *c == b'"').ok_or(BAD)?;
                    r.props.push(P::Str(String::from_utf8_lossy(&self.b[self.at + 1..self.at + 1 + n]).into_owned()));
                    self.at += n + 2;
                }
                _ => {
                    let n = self.b[self.at..].iter().position(|c| matches!(c, b',' | b'{' | b'}') || c.is_ascii_whitespace()).unwrap_or(self.b.len() - self.at);
                    let w = std::str::from_utf8(&self.b[self.at..self.at + n]).map_err(|_| BAD)?;
                    self.at += n;
                    match w.parse() {
                        Ok(v) if !run.is_empty() || r.name == "a" => run.push(v),
                        Ok(v) => r.props.push(P::Num(v)),
                        Err(_) if w.starts_with('*') => array = true,
                        Err(_) => r.props.push(P::Str(w.into())),
                    }
                    if r.name == "a" && run.is_empty() {
                        return Err(BAD);
                    }
                }
            }
        }
        if !run.is_empty() {
            r.props.push(P::List(run));
        }
        if self.peek() == b'{' {
            self.at += 1;
            loop {
                self.blank();
                match self.peek() {
                    0 => return Err(BAD),
                    b'}' => {
                        self.at += 1;
                        break;
                    }
                    _ => r.kids.push(self.record(depth + 1)?),
                }
            }
        }
        if array {
            r.props = r.kids.drain(..).find(|k| k.name == "a").map(|k| k.props).unwrap_or_default();
        }
        Ok(r)
    }
}

fn parse(b: &[u8]) -> Result<Vec<Rec>, &'static str> {
    let mut top = Vec::new();
    if b.starts_with(b"Kaydara FBX Binary  ") {
        let wide = le(b, 23).map(u32::from_le_bytes).ok_or(BAD)? >= 7500;
        let mut r = Bin { b, at: 27, wide };
        while let Some(x) = r.record(0)? {
            top.push(x);
        }
    } else {
        let mut t = Text { b, at: 0 };
        t.blank();
        while t.at < b.len() {
            top.push(t.record(0)?);
            t.blank();
        }
    }
    Ok(top)
}

/// Turns about x, y, z in degrees, applied in the order of `RotationOrder`.
fn turn(deg: V3, order: usize) -> M4 {
    let order = [[0, 1, 2], [0, 2, 1], [1, 2, 0], [1, 0, 2], [2, 0, 1], [2, 1, 0]].get(order).copied().unwrap_or([0, 1, 2]);
    order.iter().fold(M4::ID, |m, k| M4::axis_angle(std::array::from_fn(|i| (i == *k) as u8 as f64), deg[*k].to_radians()).times(&m))
}

/// A model against its parent, and what moves only its own mesh.
fn placement(r: &Rec) -> (M4, M4) {
    let t = |k: &str| M4::translation(r.vec(k, 0.0));
    let back = |k: &str| M4::translation(mul(r.vec(k, 0.0), -1.0));
    let order = r.set("RotationOrder").and_then(|v| v.first().copied()).unwrap_or(0.0) as usize;
    let parts = [
        t("Lcl Translation"),
        t("RotationOffset"),
        t("RotationPivot"),
        turn(r.vec("PreRotation", 0.0), 0),
        turn(r.vec("Lcl Rotation", 0.0), order),
        turn(r.vec("PostRotation", 0.0), 0).invert(),
        back("RotationPivot"),
        t("ScalingOffset"),
        t("ScalingPivot"),
        M4::scaling(r.vec("Lcl Scaling", 1.0)),
        back("ScalingPivot"),
    ];
    let own = t("GeometricTranslation").times(&turn(r.vec("GeometricRotation", 0.0), 0)).times(&M4::scaling(r.vec("GeometricScaling", 1.0)));
    (parts.iter().fold(M4::ID, |m, p| m.times(p)), own)
}

struct Scene<'a> {
    by: HashMap<String, &'a Rec>,
    /// What is connected to an object, and what it is connected to.
    into: HashMap<String, Vec<String>>,
    out: HashMap<String, Vec<String>>,
}

impl<'a> Scene<'a> {
    fn sources(&self, id: &str, kind: &'a str) -> impl Iterator<Item = (&String, &'a Rec)> + '_ {
        self.into.get(id).into_iter().flatten().filter_map(move |i| Some((i, *self.by.get(i)?))).filter(move |r| r.1.name == kind)
    }
    fn world(&self, id: &str, memo: &mut HashMap<String, M4>, depth: usize) -> M4 {
        if let Some(m) = memo.get(id) {
            return *m;
        }
        let Some(r) = self.by.get(id).filter(|_| depth < 256) else { return M4::ID };
        let parent = self.out.get(id).into_iter().flatten().find(|p| self.by.get(*p).is_some_and(|p| p.name == "Model"));
        let up = parent.map_or(M4::ID, |p| self.world(p, memo, depth + 1));
        let m = up.times(&placement(r).0);
        memo.insert(id.into(), m);
        m
    }
}

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    let top = parse(b)?;
    let find = |n: &str| top.iter().find(|r| r.name == n);
    let objects = find("Objects").ok_or(if b.starts_with(b"Kaydara") { VARIANT } else { BAD })?;
    let global = find("GlobalSettings").or_else(|| objects.kid("GlobalSettings"));
    let up = match global.and_then(|s| s.set("UpAxis")?.first().copied()) {
        Some(0.0) => Up::X,
        Some(2.0) => Up::Z,
        _ => Up::Y,
    };
    let mut s = Scene { by: objects.kids.iter().map(|o| (o.id(0), o)).collect(), into: HashMap::new(), out: HashMap::new() };
    for c in find("Connections").into_iter().flat_map(|c| &c.kids) {
        let (a, b) = (c.id(1), c.id(2));
        s.into.entry(b.clone()).or_default().push(a.clone());
        s.out.entry(a).or_default().push(b);
    }
    let mut memo = HashMap::new();
    for o in objects.kids.iter().filter(|o| o.name == "Model") {
        let id = o.id(0);
        let at = s.world(&id, &mut memo, 0);
        let m = at.times(&placement(o).1);
        if o.kid("Vertices").is_some() {
            mesh(o, &m, None, g);
        }
        for (gid, geo) in s.sources(&id, "Geometry") {
            g.check();
            if geo.kid("Vertices").is_none() {
                g.skipped += geo.text(2).contains("Nurbs") as usize;
                continue;
            }
            let bones = skin(&s, gid, &at, &mut memo);
            mesh(geo, &m, bones, g);
        }
    }
    Ok(up)
}

/// Per point: the bones' matrices with their weights.
type Bones = (Vec<M4>, HashMap<u32, Vec<(usize, f64)>>);

fn skin(s: &Scene, geometry: &str, mesh_at: &M4, memo: &mut HashMap<String, M4>) -> Option<Bones> {
    let far = |a: &M4, b: &M4| a.0.iter().zip(b.0).map(|(x, y)| (x - y).abs()).sum::<f64>();
    let (mut bones, mut per): Bones = Default::default();
    for (sid, _) in s.sources(geometry, "Deformer").filter(|d| d.1.text(2) == "Skin") {
        for (cid, c) in s.sources(sid, "Deformer") {
            let Some((bone, _)) = s.sources(cid, "Model").next() else { continue };
            let (Some(link), Some(ix), Some(w)) = (c.nums("TransformLink").and_then(|v| M4::from_slice(&v)), c.nums("Indexes"), c.nums("Weights")) else { continue };
            // "Transform" is the mesh's place at binding, or, as some programs write it,
            // that place seen from the bone: whichever is nearer to where the mesh is.
            let mut bind = c.nums("Transform").and_then(|v| M4::from_slice(&v)).unwrap_or(*mesh_at);
            let seen = link.times(&bind);
            if far(&seen, mesh_at) < far(&bind, mesh_at) - 1e-6 {
                bind = seen;
            }
            let m = s.world(bone, memo, 0).times(&link.invert()).times(&bind);
            for (i, w) in ix.iter().zip(w).filter(|x| x.1 > 0.0) {
                per.entry(*i as u32).or_default().push((bones.len(), w));
            }
            bones.push(m);
        }
    }
    (!bones.is_empty()).then_some((bones, per))
}

fn mesh(geo: &Rec, m: &M4, skin: Option<Bones>, g: &mut Geo) {
    let (Some(v), Some(f)) = (geo.nums("Vertices"), geo.nums("PolygonVertexIndex")) else { return };
    let n = (v.len() / 3) as u32;
    let base = match skin {
        None => g.points(m, triples(&v)),
        Some((bones, per)) => {
            let pts: Vec<V3> = triples(&v)
                .enumerate()
                .map(|(i, p)| {
                    let Some(l) = per.get(&(i as u32)) else { return m.point(p) };
                    let sum: f64 = l.iter().map(|b| b.1).sum();
                    l.iter().fold([0.0; 3], |o, (b, w)| add(o, mul(bones[*b].point(p), w / sum)))
                })
                .collect();
            g.points(&M4::ID, pts)
        }
    };
    let mut face = Vec::new();
    for i in f {
        // A face ends at a corner written as its complement.
        let (i, last) = if i < 0.0 { (-i - 1.0, true) } else { (i, false) };
        face.push(if (i as u32) < n { base + i as u32 } else { u32::MAX });
        if last {
            g.poly(&face);
            face.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;

    #[test]
    fn samples() {
        for f in ["quad.fbx", "ref-scene.fbx", "rig.fbx"] {
            let m = sample(f);
            assert!(!m.tris.is_empty(), "{f}");
        }
    }
}
