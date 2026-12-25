//! glTF 2.0 (.gltf, .glb): the default scene at rest, skins and morphs applied.
//! Compressed geometry (Draco, meshopt) is not read.

use super::{le, Res, BAD, VARIANT};
use crate::geo::{Geo, Up};
use crate::math::*;
use serde_json::Value;
use std::path::Path;

struct Doc {
    j: Value,
    buffers: Vec<Vec<u8>>,
}

fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map_or(&[], Vec::as_slice)
}
fn index(v: &Value) -> Option<usize> {
    v.as_u64().map(|v| v as usize)
}
fn floats(v: &Value) -> Vec<f64> {
    v.as_array().map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect()).unwrap_or_default()
}

pub fn load(b: &[u8], dir: &Path, g: &mut Geo) -> Res {
    let (mut json, mut bin) = (b, None);
    if b.starts_with(b"glTF") {
        if le(b, 4).map(u32::from_le_bytes) != Some(2) {
            return Err(VARIANT);
        }
        let mut at = 12;
        while let (Some(n), Some(kind)) = (le(b, at).map(u32::from_le_bytes), le::<4>(b, at + 4)) {
            let part = b.get(at + 8..(at + 8 + n as usize).min(b.len())).ok_or(BAD)?;
            match &kind {
                b"JSON" => json = part,
                b"BIN\0" => bin = bin.or(Some(part)),
                _ => {}
            }
            at += 8 + n as usize;
        }
    }
    let j: Value = serde_json::from_slice(json).map_err(|_| BAD)?;
    if !j["asset"]["version"].as_str().is_some_and(|v| v.starts_with('2')) {
        return Err(VARIANT);
    }
    let buffers = list(&j, "buffers").iter().map(|x| match x["uri"].as_str() {
        None => bin.unwrap_or_default().to_vec(),
        Some(u) => match u.strip_prefix("data:") {
            Some(d) => base64(d.split_once(',').map_or("", |d| d.1)),
            None => beside(dir, u),
        },
    });
    let d = Doc { buffers: buffers.collect(), j };
    let nodes = list(&d.j, "nodes");
    let mut world: Vec<Option<M4>> = vec![None; nodes.len()];
    let mut has_parent = vec![false; nodes.len()];
    for c in nodes.iter().flat_map(|n| list(n, "children")).filter_map(index) {
        if let Some(p) = has_parent.get_mut(c) {
            *p = true;
        }
    }
    let scene = &d.j["scenes"][index(&d.j["scene"]).unwrap_or(0)];
    let roots: Vec<usize> = match scene["nodes"].as_array() {
        Some(r) => r.iter().filter_map(index).collect(),
        None => (0..nodes.len()).filter(|i| !has_parent[*i]).collect(),
    };
    // Every node has one parent: seen once, or the file is wrong.
    let mut todo: Vec<(usize, M4)> = roots.into_iter().map(|r| (r, M4::ID)).collect();
    let mut order = Vec::new();
    while let Some((i, m)) = todo.pop() {
        let (Some(n), Some(None)) = (nodes.get(i), world.get(i)) else { continue };
        let m = m.times(&local(n));
        world[i] = Some(m);
        order.push(i);
        todo.extend(list(n, "children").iter().filter_map(index).map(|c| (c, m)));
    }
    if nodes.is_empty() {
        for m in list(&d.j, "meshes") {
            mesh(&d, m, &[], &M4::ID, None, g);
        }
    }
    for i in order {
        let n = &nodes[i];
        let Some(ms) = index(&n["mesh"]).map(|k| &d.j["meshes"][k]) else { continue };
        let weights = if n["weights"].is_array() { floats(&n["weights"]) } else { floats(&ms["weights"]) };
        let skin = index(&n["skin"]).map(|s| {
            let s = &d.j["skins"][s];
            let bind = index(&s["inverseBindMatrices"]).and_then(|a| d.accessor(a, 16)).unwrap_or_default();
            let joint = |(k, j): (usize, &Value)| {
                let w = index(j).and_then(|j| *world.get(j)?).unwrap_or(M4::ID);
                w.times(&M4::from_slice(bind.get(k * 16..).unwrap_or(&[])).unwrap_or(M4::ID))
            };
            list(s, "joints").iter().enumerate().map(joint).collect::<Vec<M4>>()
        });
        mesh(&d, ms, &weights, &world[i].unwrap_or(M4::ID), skin.as_deref(), g);
    }
    Ok(Up::Y)
}

fn local(n: &Value) -> M4 {
    if let Some(m) = M4::from_slice(&floats(&n["matrix"])) {
        return m;
    }
    let (t, r, s) = (floats(&n["translation"]), floats(&n["rotation"]), floats(&n["scale"]));
    let mut m = M4::ID;
    if let [x, y, z] = t[..] {
        m = M4::translation([x, y, z]);
    }
    if let [x, y, z, w] = r[..] {
        m = m.times(&M4::quat([x, y, z, w]));
    }
    if let [x, y, z] = s[..] {
        m = m.times(&M4::scaling([x, y, z]));
    }
    m
}

fn mesh(d: &Doc, ms: &Value, weights: &[f64], m: &M4, skin: Option<&[M4]>, g: &mut Geo) {
    for p in list(ms, "primitives") {
        g.check();
        let at = &p["attributes"];
        let ext = &p["extensions"];
        let packed = ext["KHR_draco_mesh_compression"].is_object();
        let Some(mut pos) = index(&at["POSITION"]).filter(|_| !packed).and_then(|a| d.accessor(a, 3)) else {
            g.skipped += 1;
            continue;
        };
        for (t, w) in list(p, "targets").iter().zip(weights).filter(|t| *t.1 != 0.0) {
            for (a, b) in pos.iter_mut().zip(index(&t["POSITION"]).and_then(|a| d.accessor(a, 3)).unwrap_or_default()) {
                *a += b * w;
            }
        }
        let n = pos.len() / 3;
        let joints = skin.and_then(|s| Some((s, d.accessor(index(&at["JOINTS_0"])?, 4)?, d.accessor(index(&at["WEIGHTS_0"])?, 4)?)));
        let base = match joints {
            // The joints place a skinned mesh, not its own node.
            Some((s, j, w)) if j.len() == n * 4 && w.len() == n * 4 => {
                let pts: Vec<V3> = super::triples(&pos)
                    .enumerate()
                    .map(|(i, p)| {
                        let (mut o, mut sum) = ([0.0; 3], 0.0);
                        for k in i * 4..i * 4 + 4 {
                            if let Some(m) = s.get(j[k] as usize).filter(|_| w[k] > 0.0) {
                                o = add(o, mul(m.point(p), w[k]));
                                sum += w[k];
                            }
                        }
                        if sum > 0.0 { mul(o, 1.0 / sum) } else { p }
                    })
                    .collect();
                g.points(&M4::ID, pts)
            }
            _ => g.points(m, super::triples(&pos)),
        };
        let ix: Vec<u32> = match index(&p["indices"]) {
            Some(a) => match d.accessor(a, 1) {
                Some(v) => v.iter().map(|i| if (*i as usize) < n { base + *i as u32 } else { u32::MAX }).collect(),
                None => {
                    g.skipped += 1;
                    continue;
                }
            },
            None => (base..base + n as u32).collect(),
        };
        let line = |g: &mut Geo, a: u32, b: u32| {
            if a != u32::MAX && b != u32::MAX {
                g.lines.push([a, b]);
            }
        };
        match p["mode"].as_u64().unwrap_or(4) {
            1 => ix.as_chunks::<2>().0.iter().for_each(|l| line(g, l[0], l[1])),
            k @ (2 | 3) => {
                ix.windows(2).for_each(|l| line(g, l[0], l[1]));
                if let (2, [a, .., b]) = (k, &ix[..]) {
                    line(g, *b, *a);
                }
            }
            4 => ix.as_chunks::<3>().0.iter().for_each(|t| g.tri(t[0], t[1], t[2])),
            5 => ix.windows(3).enumerate().for_each(|(k, w)| if k % 2 == 0 { g.tri(w[0], w[1], w[2]) } else { g.tri(w[1], w[0], w[2]) }),
            6 => (2..ix.len()).for_each(|k| g.tri(ix[0], ix[k - 1], ix[k])),
            _ => g.skipped += 1,
        }
    }
}

impl Doc {
    /// `n` numbers for every element.
    fn accessor(&self, i: usize, n: usize) -> Option<Vec<f64>> {
        let a = self.j["accessors"].get(i)?;
        let kind = a["componentType"].as_u64()?;
        let count = index(&a["count"])?;
        let norm = a["normalized"].as_bool().unwrap_or(false);
        let mut out = match index(&a["bufferView"]) {
            Some(v) => self.view(v, index(&a["byteOffset"]).unwrap_or(0), kind, norm, count, n)?,
            None => {
                // All zero, with the sparse values set below; as large as the file could fill.
                if count > self.buffers.iter().map(Vec::len).sum::<usize>().max(1 << 16) * 16 {
                    return None;
                }
                vec![0.0; count * n]
            }
        };
        let s = &a["sparse"];
        if let Some(c) = index(&s["count"]) {
            let (si, sv) = (&s["indices"], &s["values"]);
            let at = self.view(index(&si["bufferView"])?, index(&si["byteOffset"]).unwrap_or(0), si["componentType"].as_u64()?, false, c, 1)?;
            let v = self.view(index(&sv["bufferView"])?, index(&sv["byteOffset"]).unwrap_or(0), kind, norm, c, n)?;
            for (i, v) in at.iter().zip(v.chunks_exact(n)) {
                if let Some(o) = (*i as usize).checked_mul(n).and_then(|i| out.get_mut(i..i + n)) {
                    o.copy_from_slice(v);
                }
            }
        }
        Some(out)
    }

    fn view(&self, v: usize, offset: usize, kind: u64, norm: bool, count: usize, n: usize) -> Option<Vec<f64>> {
        let v = self.j["bufferViews"].get(v)?;
        if v["extensions"]["EXT_meshopt_compression"].is_object() {
            return None;
        }
        let from = index(&v["byteOffset"]).unwrap_or(0);
        let b = self.buffers.get(index(&v["buffer"])?)?.get(from..)?;
        let b = &b[..index(&v["byteLength"]).unwrap_or(b.len()).min(b.len())];
        let size = match kind {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            _ => return None,
        };
        let step = index(&v["byteStride"]).filter(|s| *s > 0).unwrap_or(size * n);
        let need = count.checked_sub(1).map_or(Some(0), |c| c.checked_mul(step)?.checked_add(offset)?.checked_add(size * n))?;
        if need > b.len() {
            return None;
        }
        let mut out = Vec::with_capacity(count * n);
        for i in 0..count {
            for k in 0..n {
                let p = offset + i * step + k * size;
                let (x, max) = match kind {
                    5120 => (b[p] as i8 as f64, 127.0),
                    5121 => (b[p] as f64, 255.0),
                    5122 => (i16::from_le_bytes(le(b, p)?) as f64, 32767.0),
                    5123 => (u16::from_le_bytes(le(b, p)?) as f64, 65535.0),
                    5125 => (u32::from_le_bytes(le(b, p)?) as f64, 1.0),
                    _ => (f32::from_le_bytes(le(b, p)?) as f64, 1.0),
                };
                out.push(if norm { (x / max).max(-1.0) } else { x });
            }
        }
        Some(out)
    }
}

/// A file next to the model, by a relative address; nothing outside is opened.
fn beside(dir: &Path, uri: &str) -> Vec<u8> {
    let (mut name, mut b) = (Vec::new(), uri.as_bytes().iter());
    while let Some(c) = b.next() {
        let hex = b.as_slice().get(..2).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (c, hex) {
            (b'%', Some(h)) => {
                name.push(h);
                b.nth(1);
            }
            _ => name.push(*c),
        }
    }
    let name = String::from_utf8_lossy(&name).into_owned();
    let p = Path::new(&name);
    if p.components().any(|c| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
        return Vec::new();
    }
    std::fs::read(dir.join(p)).unwrap_or_default()
}

fn base64(s: &str) -> Vec<u8> {
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(s.len() / 4 * 3), 0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::tests::{from, sample};

    #[test]
    fn samples() {
        // A 2-material cube, and a strip bent by its skin.
        let m = sample("two-materials.glb");
        assert!(!m.tris.is_empty() && m.skipped == 0);
        let m = sample("skin-bend.gltf");
        assert!(!m.tris.is_empty());
    }

    #[test]
    fn data_uri_indices_and_quantized_points() {
        // Three i8 points normalized to -1..1, and u8 indices, in one embedded buffer.
        let j = r#"{"asset":{"version":"2.0"},"buffers":[{"byteLength":15,"uri":"data:;base64,AAAAAH8AAAAAfwAAAAEC"}],
            "bufferViews":[{"buffer":0,"byteLength":12,"byteStride":4},{"buffer":0,"byteOffset":12,"byteLength":3}],
            "accessors":[{"bufferView":0,"componentType":5120,"normalized":true,"count":3,"type":"VEC3"},{"bufferView":1,"componentType":5121,"count":3,"type":"SCALAR"}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],"nodes":[{"mesh":0,"scale":[2,1,1]}]}"#;
        let m = from("q.gltf", j.as_bytes()).unwrap();
        assert_eq!(m.tris.len(), 1);
        let x = |i: usize| m.pts.iter().map(|p| p[i]).fold(f32::MIN, f32::max) - m.pts.iter().map(|p| p[i]).fold(f32::MAX, f32::min);
        assert!((x(0) / x(2) - 2.0).abs() < 1e-4);
        let packed = j.replace(r#""indices":1"#, r#""indices":1,"extensions":{"KHR_draco_mesh_compression":{}}"#);
        assert_eq!(from("d.gltf", packed.as_bytes()).err(), Some(super::VARIANT));
    }
}
