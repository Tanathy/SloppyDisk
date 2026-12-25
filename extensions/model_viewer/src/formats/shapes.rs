//! Shapes some formats write by name and size.

use crate::geo::Geo;
use crate::math::{M4, V3};
use std::f64::consts::{FRAC_PI_2, TAU};

const AROUND: u32 = 48;

/// A profile (radius, height) turned about Z.
pub fn lathe(g: &mut Geo, m: &M4, profile: &[(f64, f64)]) {
    let ring = |(r, z): &(f64, f64)| {
        let (r, z) = (*r, *z);
        (0..AROUND).map(move |k| {
            let (s, c) = (k as f64 / AROUND as f64 * TAU).sin_cos();
            // The tip is one point, not a ring of nearly equal ones.
            if r == 0.0 { [0.0, 0.0, z] } else { [r * c, r * s, z] }
        })
    };
    let a = g.points(m, profile.iter().flat_map(ring).collect::<Vec<V3>>());
    for k in 1..profile.len() as u32 {
        for i in 0..AROUND {
            let (p, q, j) = (a + (k - 1) * AROUND, a + k * AROUND, (i + 1) % AROUND);
            if profile[k as usize - 1].0 != 0.0 {
                g.tri(p + i, p + j, q + j);
            }
            if profile[k as usize].0 != 0.0 {
                g.tri(p + i, q + j, q + i);
            }
        }
    }
}

pub fn cuboid(g: &mut Geo, m: &M4, s: V3) {
    let a = g.points(m, (0..8).map(|i| [(i & 1) as f64 - 0.5, (i >> 1 & 1) as f64 - 0.5, (i >> 2) as f64 - 0.5]).map(|p| [p[0] * s[0], p[1] * s[1], p[2] * s[2]]));
    for f in [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]] {
        g.poly(&f.map(|i| a + i));
    }
}

/// Two half spheres `half` above and below the middle.
pub fn capsule(g: &mut Geo, m: &M4, r: f64, half: f64) {
    let n = AROUND / 4;
    let arc = |from: f64, z: f64| {
        (0..=n).map(move |k| {
            let t = from + k as f64 / n as f64 * FRAC_PI_2;
            (if t.abs() >= FRAC_PI_2 - 1e-9 { 0.0 } else { r * t.cos() }, z + r * t.sin())
        })
    };
    let low: Vec<_> = arc(-FRAC_PI_2, -half).collect();
    let up = arc(0.0, half).skip((half == 0.0) as usize);
    lathe(g, m, &low.into_iter().chain(up).collect::<Vec<_>>());
}

pub fn sphere(g: &mut Geo, m: &M4, r: f64) {
    capsule(g, m, r, 0.0);
}

/// `top` 0: a cone.
pub fn cylinder(g: &mut Geo, m: &M4, r: f64, top: f64, h: f64, caps: (bool, bool)) {
    let mut p = vec![(r, -h * 0.5), (top, h * 0.5)];
    if caps.0 {
        p.insert(0, (0.0, -h * 0.5));
    }
    if caps.1 && top > 0.0 {
        p.push((0.0, h * 0.5));
    }
    lathe(g, m, &p);
}
