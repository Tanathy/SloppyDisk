//! PLY (text, binary of both byte orders) and OFF.

use super::{nums, Res, BAD, VARIANT};
use crate::geo::{Geo, Up};
use crate::math::{M4, V3};

#[derive(Clone, Copy)]
enum Ty {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Ty {
    fn of(s: &str) -> Option<Ty> {
        Some(match s {
            "char" | "int8" => Ty::I8,
            "uchar" | "uint8" => Ty::U8,
            "short" | "int16" => Ty::I16,
            "ushort" | "uint16" => Ty::U16,
            "int" | "int32" => Ty::I32,
            "uint" | "uint32" => Ty::U32,
            "float" | "float32" => Ty::F32,
            "double" | "float64" => Ty::F64,
            _ => return None,
        })
    }
}

struct Prop {
    /// The type of a list's length.
    list: Option<Ty>,
    ty: Ty,
    name: String,
}

enum Data<'a> {
    Text(Box<dyn Iterator<Item = &'a str> + 'a>),
    Bin { b: &'a [u8], big: bool },
}

impl Data<'_> {
    fn next(&mut self, t: Ty) -> Option<f64> {
        match self {
            Data::Text(w) => w.next()?.parse().ok(),
            Data::Bin { b, big } => {
                macro_rules! get {
                    ($t:ty) => {{
                        let (h, r) = b.split_first_chunk()?;
                        *b = r;
                        (if *big { <$t>::from_be_bytes(*h) } else { <$t>::from_le_bytes(*h) }) as f64
                    }};
                }
                Some(match t {
                    Ty::I8 => get!(i8),
                    Ty::U8 => get!(u8),
                    Ty::I16 => get!(i16),
                    Ty::U16 => get!(u16),
                    Ty::I32 => get!(i32),
                    Ty::U32 => get!(u32),
                    Ty::F32 => get!(f32),
                    Ty::F64 => get!(f64),
                })
            }
        }
    }
}

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    if !b.starts_with(b"ply") {
        return Err(BAD);
    }
    let end = b.windows(10).position(|w| w == b"end_header").ok_or(BAD)?;
    let body = end + b[end..].iter().position(|c| *c == b'\n').ok_or(BAD)? + 1;
    let head = String::from_utf8_lossy(&b[..end]);
    let (mut elems, mut form) = (Vec::<(String, usize, Vec<Prop>)>::new(), "");
    for l in head.lines() {
        let w: Vec<&str> = l.split_whitespace().collect();
        match w[..] {
            ["format", f, ..] => form = if f == "ascii" { "a" } else if f.ends_with("big_endian") { "b" } else { "l" },
            ["element", name, n] => elems.push((name.into(), n.parse().map_err(|_| BAD)?, Vec::new())),
            ["property", "list", n, t, name] => elems.last_mut().ok_or(BAD)?.2.push(Prop { list: Some(Ty::of(n).ok_or(BAD)?), ty: Ty::of(t).ok_or(BAD)?, name: name.into() }),
            ["property", t, name] => elems.last_mut().ok_or(BAD)?.2.push(Prop { list: None, ty: Ty::of(t).ok_or(BAD)?, name: name.into() }),
            _ => {}
        }
    }
    let mut d = match form {
        "a" => Data::Text(Box::new(std::str::from_utf8(&b[body..]).map_err(|_| BAD)?.split_ascii_whitespace())),
        f => Data::Bin { b: &b[body..], big: f == "b" },
    };
    let mut list: Vec<u32> = Vec::new();
    'all: for (name, n, props) in &elems {
        if props.is_empty() {
            continue;
        }
        for i in 0..*n {
            if i % 65536 == 0 {
                g.check();
            }
            let mut p: V3 = [0.0; 3];
            for q in props {
                // A file cut short: what came until then is shown.
                match q.list {
                    None => {
                        let Some(v) = d.next(q.ty) else { break 'all };
                        if let Some(k) = ["x", "y", "z"].iter().position(|a| *a == q.name) {
                            p[k] = v;
                        }
                    }
                    Some(t) => {
                        let Some(n) = d.next(t) else { break 'all };
                        list.clear();
                        for _ in 0..n as usize {
                            let Some(v) = d.next(q.ty) else { break 'all };
                            // -1 ends a strip.
                            list.push(if v < 0.0 { u32::MAX } else { v as u32 });
                        }
                        if name == "face" && matches!(&*q.name, "vertex_indices" | "vertex_index") {
                            g.poly(&list);
                        } else if name == "tristrips" {
                            for s in list.split(|i| *i == u32::MAX) {
                                for (k, w) in s.windows(3).enumerate() {
                                    if k % 2 == 0 { g.tri(w[0], w[1], w[2]) } else { g.tri(w[1], w[0], w[2]) }
                                }
                            }
                        }
                    }
                }
            }
            if name == "vertex" {
                g.points(&M4::ID, [p]);
            }
        }
    }
    Ok(Up::Z)
}

pub fn off(b: &[u8], g: &mut Geo) -> Res {
    let t = std::str::from_utf8(b).map_err(|_| VARIANT)?;
    let mut lines = t.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty());
    let head = lines.next().ok_or(BAD)?;
    let at = head.find("OFF").ok_or(BAD)?;
    if head[at..].contains("BINARY") {
        return Err(VARIANT);
    }
    // The counts may be on the first line too. Before OFF: what else a point has (C, N, ST: after x y z; 4: w).
    let rest = head[at + 3..].trim();
    let counts = if rest.is_empty() { lines.next().ok_or(BAD)? } else { rest };
    let mut c = nums(counts);
    let (nv, nf) = (c.next().ok_or(BAD)? as usize, c.next().ok_or(BAD)? as usize);
    for l in lines.by_ref().take(nv) {
        let mut v = nums(l);
        g.points(&M4::ID, [[v.next().unwrap_or(0.0), v.next().unwrap_or(0.0), v.next().unwrap_or(0.0)]]);
    }
    let mut f = Vec::new();
    for l in lines.take(nf) {
        let mut v = nums(l);
        let n = v.next().unwrap_or(0.0) as usize;
        f.clear();
        f.extend(v.take(n).map(|i| i as u32));
        g.poly(&f);
    }
    Ok(Up::Z)
}
