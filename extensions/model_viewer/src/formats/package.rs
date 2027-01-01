//! 3MF and AMF, with their zip package.

use super::{nums, triples, Res, BAD, TOO_LARGE};
use crate::geo::{Geo, Up};
use crate::math::M4;
use sc_base::xml::{walk, Attrs, Tag};
use sc_base::zip;
use std::collections::HashMap;
use std::io::{Cursor, Read};

/// All entries together, unpacked.
const MAX_SIZE: u64 = 1 << 30;

/// The entries of a zip for which `want` holds.
pub fn unzip(b: &[u8], want: impl Fn(&str) -> bool) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    let mut z = zip::Archive::new(Cursor::new(b)).map_err(|_| BAD)?;
    let (mut out, mut left) = (Vec::new(), MAX_SIZE);
    for i in 0..z.entries.len() {
        let name = z.entries[i].name.trim_start_matches('/').to_lowercase();
        if want(&name) {
            let Ok(f) = z.data(i, |_, _, _| Err(std::io::ErrorKind::Unsupported.into())) else { continue };
            // The size in the directory may lie.
            let mut v = Vec::new();
            f.take(left + 1).read_to_end(&mut v).map_err(|_| BAD)?;
            left = left.checked_sub(v.len() as u64).ok_or(TOO_LARGE)?;
            out.push((name, v));
        }
    }
    Ok(out)
}

#[derive(Default)]
struct Object {
    pts: Vec<f64>,
    tris: Vec<[u32; 3]>,
    /// Model file, id, placement.
    parts: Vec<Part>,
}

/// File, object, place.
type Part = (String, u32, M4);

fn placement(s: Option<String>) -> M4 {
    let v: Vec<f64> = s.as_deref().map(nums).into_iter().flatten().collect();
    if v.len() < 12 {
        return M4::ID;
    }
    M4::cols([v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7], v[8]], [v[9], v[10], v[11]])
}

pub fn load_3mf(b: &[u8], g: &mut Geo) -> Res {
    let files = unzip(b, |n| n.ends_with(".model"))?;
    let mut objects: HashMap<(String, u32), Object> = HashMap::new();
    let mut builds: Vec<(String, Vec<Part>)> = Vec::new();
    for (file, b) in &files {
        let (mut ob, mut id, mut build, mut n) = (Object::default(), 0, Vec::new(), 0usize);
        let part = |a: &Attrs| {
            let path = a.get("path").map_or_else(|| file.clone(), |p| p.trim_start_matches('/').to_lowercase());
            Some((path, a.num("objectid")?, placement(a.get("transform"))))
        };
        walk(b, |t| {
            n += 1;
            if n.is_multiple_of(65536) {
                g.check();
            }
            match t {
                Tag::Open("vertex", a) => ob.pts.extend(["x", "y", "z"].map(|k| a.num::<f64>(k).unwrap_or(0.0))),
                Tag::Open("triangle", a) => ob.tris.push(["v1", "v2", "v3"].map(|k| a.num(k).unwrap_or(u32::MAX))),
                Tag::Open("component", a) => ob.parts.extend(part(a)),
                Tag::Open("item", a) => build.extend(part(a)),
                Tag::Open("object", a) => {
                    ob = Object::default();
                    id = a.num("id").unwrap_or(0);
                }
                Tag::Close("object") => {
                    objects.insert((file.clone(), id), std::mem::take(&mut ob));
                }
                _ => {}
            }
            Ok(())
        })
        .map_err(|_| BAD)?;
        builds.push((file.clone(), build));
    }
    let build = builds.iter().find(|x| x.0 == "3d/3dmodel.model" && !x.1.is_empty()).or_else(|| builds.iter().find(|x| !x.1.is_empty()));
    match build {
        Some((_, items)) => {
            for i in items {
                place(&objects, i, &M4::ID, g, 0);
            }
        }
        None => {
            for (f, id) in objects.keys() {
                place(&objects, &(f.clone(), *id, M4::ID), &M4::ID, g, 0);
            }
        }
    }
    Ok(Up::Z)
}

fn place(all: &HashMap<(String, u32), Object>, (file, id, at): &(String, u32, M4), m: &M4, g: &mut Geo, depth: usize) {
    g.check();
    let Some(o) = all.get(&(file.clone(), *id)).filter(|_| depth < 32) else { return };
    let m = m.times(at);
    let a = g.points(&m, triples(&o.pts));
    let n = (o.pts.len() / 3) as u32;
    for t in o.tris.iter().filter(|t| t.iter().all(|i| *i < n)) {
        g.tri(a + t[0], a + t[1], a + t[2]);
    }
    for p in &o.parts {
        place(all, p, &m, g, depth + 1);
    }
}

pub fn load_amf(b: &[u8], g: &mut Geo) -> Res {
    if b.starts_with(b"PK") {
        let f = unzip(b, |n| n.ends_with(".amf") || n.ends_with(".xml"))?;
        return load_amf(&f.into_iter().next().ok_or(BAD)?.1, g);
    }
    // Numbers are the text of their own small elements.
    let (mut text, mut p, mut t, mut depth) = (String::new(), [0.0; 3], [0u32; 3], 0);
    let mut objects: Vec<(String, Object)> = Vec::new();
    // Constellations: (object, shift, turn in degrees).
    let mut placed: Vec<(String, [f64; 3], [f64; 3])> = Vec::new();
    walk(b, |tag| {
        match tag {
            Tag::Open(n, a) => {
                depth += 1;
                text.clear();
                match n {
                    "object" => objects.push((a.get("id").unwrap_or_default(), Object::default())),
                    "instance" => placed.push((a.get("objectid").unwrap_or_default(), [0.0; 3], [0.0; 3])),
                    _ => {}
                }
            }
            Tag::Text(s) => text.push_str(s),
            Tag::Close(n) => {
                depth -= 1;
                let v: f64 = text.trim().parse().unwrap_or(0.0);
                if let Some((_, o)) = objects.last_mut() {
                    match n {
                        "x" => p[0] = v,
                        "y" => p[1] = v,
                        "z" => p[2] = v,
                        "v1" => t[0] = v as u32,
                        "v2" => t[1] = v as u32,
                        "v3" => t[2] = v as u32,
                        "coordinates" => o.pts.extend(p),
                        "triangle" => o.tris.push(t),
                        _ => {}
                    }
                }
                if let Some(i) = placed.last_mut() {
                    match n {
                        "deltax" => i.1[0] = v,
                        "deltay" => i.1[1] = v,
                        "deltaz" => i.1[2] = v,
                        "rx" => i.2[0] = v,
                        "ry" => i.2[1] = v,
                        "rz" => i.2[2] = v,
                        _ => {}
                    }
                }
                text.clear();
            }
        }
        Ok(())
    })
    .map_err(|_| BAD)?;
    if depth != 0 {
        return Err(BAD);
    }
    if placed.is_empty() {
        placed = objects.iter().map(|o| (o.0.clone(), [0.0; 3], [0.0; 3])).collect();
    }
    let all: HashMap<_, _> = objects.into_iter().map(|(n, o)| ((n, 0), o)).collect();
    for (n, d, r) in placed {
        let turn = |k: usize| M4::axis_angle(std::array::from_fn(|i| (i == k) as u8 as f64), r[k].to_radians());
        place(&all, &(n, 0, M4::translation(d).times(&turn(2)).times(&turn(1)).times(&turn(0))), &M4::ID, g, 0);
    }
    Ok(Up::Z)
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;

    #[test]
    fn samples() {
        assert!(!sample("io-wedge.3mf").tris.is_empty());
    }
}
