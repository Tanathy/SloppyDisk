//! Collada (.dae). A skinned mesh is shown as it was bound.

use super::{nums, Res, BAD};
use crate::geo::{Geo, Up};
use crate::math::{M4, V3};
use sc_base::xml::{tree, Node};
use std::collections::HashMap;

struct Doc<'a> {
    ids: HashMap<&'a str, &'a Node>,
}

impl<'a> Doc<'a> {
    /// What an attribute like `url="#id"` points at.
    fn at(&self, n: &Node, attr: &str) -> Option<&'a Node> {
        self.ids.get(n.attr(attr)?.trim_start_matches('#')).copied()
    }
}

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    let root = tree(b).map_err(|_| BAD)?;
    let mut ids = HashMap::new();
    root.each(&mut |n| {
        if let Some(id) = n.attr("id") {
            ids.entry(id).or_insert(n);
        }
    });
    let d = Doc { ids };
    let up = match root.kid("asset").and_then(|a| a.kid("up_axis")).map(|u| u.text.trim()) {
        Some("Z_UP") => Up::Z,
        Some("X_UP") => Up::X,
        _ => Up::Y,
    };
    let scene = root.kid("scene").and_then(|s| s.kid("instance_visual_scene")).and_then(|i| d.at(i, "url")).or_else(|| root.kid("library_visual_scenes")?.kid("visual_scene"));
    match scene {
        Some(s) => {
            for n in s.all("node") {
                node(&d, n, &M4::ID, g, 0);
            }
        }
        None => {
            for m in root.all("library_geometries").flat_map(|l| l.all("geometry")) {
                mesh(&d, m, &M4::ID, g);
            }
        }
    }
    Ok(up)
}

fn node(d: &Doc, n: &Node, m: &M4, g: &mut Geo, depth: usize) {
    g.check();
    if depth > 64 {
        return;
    }
    let mut m = *m;
    for k in &n.kids {
        let v: Vec<f64> = if k.kids.is_empty() { nums(&k.text).collect() } else { Vec::new() };
        let own = match (k.name.as_str(), v.len()) {
            // Written row by row.
            ("matrix", 16) => M4::cols([v[0], v[4], v[8]], [v[1], v[5], v[9]], [v[2], v[6], v[10]], [v[3], v[7], v[11]]),
            ("translate", 3) => M4::translation([v[0], v[1], v[2]]),
            ("scale", 3) => M4::scaling([v[0], v[1], v[2]]),
            ("rotate", 4) => M4::axis_angle([v[0], v[1], v[2]], v[3].to_radians()),
            _ => continue,
        };
        m = m.times(&own);
    }
    for k in &n.kids {
        match k.name.as_str() {
            "node" => node(d, k, &m, g, depth + 1),
            "instance_node" => {
                if let Some(t) = d.at(k, "url") {
                    node(d, t, &m, g, depth + 1);
                }
            }
            "instance_geometry" => {
                if let Some(t) = d.at(k, "url") {
                    mesh(d, t, &m, g);
                }
            }
            "instance_controller" => controller(d, d.at(k, "url"), &m, g, 0),
            _ => {}
        }
    }
}

fn controller(d: &Doc, c: Option<&Node>, m: &M4, g: &mut Geo, depth: usize) {
    let Some(c) = c.filter(|_| depth < 8) else { return };
    if let Some(s) = c.kid("skin") {
        let v: Vec<f64> = s.kid("bind_shape_matrix").map(|b| nums(&b.text).collect()).unwrap_or_default();
        // The joints place it, not the node: bound, it stands where the shape matrix puts it.
        let b = if v.len() == 16 { M4::cols([v[0], v[4], v[8]], [v[1], v[5], v[9]], [v[2], v[6], v[10]], [v[3], v[7], v[11]]) } else { M4::ID };
        match d.at(s, "source") {
            Some(t) if t.name == "controller" => controller(d, Some(t), &b, g, depth + 1),
            Some(t) => mesh(d, t, &b, g),
            None => {}
        }
    } else if let Some(t) = c.kid("morph").and_then(|s| d.at(s, "source")) {
        mesh(d, t, m, g);
    }
}

/// The points of a `source`, by its accessor.
fn source(d: &Doc, s: &Node) -> Option<Vec<V3>> {
    let a = s.kid("technique_common")?.kid("accessor")?;
    let v: Vec<f64> = nums(&d.at(a, "source").or_else(|| s.kid("float_array"))?.text).collect();
    let n = |k: &str, or: usize| a.attr(k).and_then(|v| v.trim().parse().ok()).unwrap_or(or);
    let (first, step) = (n("offset", 0), n("stride", 3).max(1));
    Some((0..n("count", 0).min(v.len())).map_while(|i| Some([*v.get(first + i * step)?, *v.get(first + i * step + 1)?, *v.get(first + i * step + 2)?])).collect())
}

fn mesh(d: &Doc, geometry: &Node, m: &M4, g: &mut Geo) {
    let Some(ms) = geometry.kid("mesh").or_else(|| geometry.kid("convex_mesh")) else {
        g.skipped += geometry.kid("spline").is_some() as usize;
        return;
    };
    let points = ms.kid("vertices").and_then(|v| v.all("input").find(|i| i.attr("semantic") == Some("POSITION"))).and_then(|i| source(d, d.at(i, "source")?));
    let Some(points) = points else { return };
    let (count, base) = (points.len() as u32, g.points(m, points));
    for p in &ms.kids {
        let inputs: Vec<(&str, usize)> = p.all("input").map(|i| (i.attr("semantic").unwrap_or(""), i.attr("offset").and_then(|o| o.trim().parse().ok()).unwrap_or(0))).collect();
        let step = inputs.iter().map(|i| i.1).max().unwrap_or(0).saturating_add(1);
        let Some(at) = inputs.iter().find(|i| i.0 == "VERTEX").map(|i| i.1) else { continue };
        let list = |s: &str| -> Vec<u32> { nums(s).skip(at).step_by(step).map(|i| i as u32).map(|i| if i < count { base + i } else { u32::MAX }).collect() };
        let runs = p.all("p").map(|p| list(&p.text));
        match p.name.as_str() {
            "triangles" => runs.for_each(|r| r.as_chunks::<3>().0.iter().for_each(|t| g.tri(t[0], t[1], t[2]))),
            "polylist" => {
                let (all, mut i) = (runs.flatten().collect::<Vec<_>>(), 0usize);
                for n in p.kid("vcount").map(|v| nums(&v.text)).into_iter().flatten() {
                    let Some(f) = all.get(i..i + n as usize) else { break };
                    g.poly(f);
                    i += n as usize;
                }
            }
            "polygons" => {
                runs.for_each(|r| g.poly(&r));
                // With holes: the outline alone.
                for h in p.all("ph").filter_map(|h| h.kid("p")) {
                    g.poly(&list(&h.text));
                }
            }
            "trifans" => runs.for_each(|r| (2..r.len()).for_each(|k| g.tri(r[0], r[k - 1], r[k]))),
            "tristrips" => runs.for_each(|r| {
                for (k, w) in r.windows(3).enumerate() {
                    if k % 2 == 0 { g.tri(w[0], w[1], w[2]) } else { g.tri(w[1], w[0], w[2]) }
                }
            }),
            "lines" => runs.for_each(|r| r.as_chunks::<2>().0.iter().filter(|l| l[0] != u32::MAX && l[1] != u32::MAX).for_each(|l| g.lines.push(*l))),
            "linestrips" => runs.for_each(|r| r.windows(2).filter(|l| l[0] != u32::MAX && l[1] != u32::MAX).for_each(|l| g.lines.push([l[0], l[1]]))),
            _ => {}
        }
    }
}
