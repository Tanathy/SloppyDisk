//! Double precision vectors and affine matrices.

pub type V3 = [f64; 3];

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub fn mul(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
pub fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn len(a: V3) -> f64 {
    dot(a, a).sqrt()
}
pub fn dist(a: V3, b: V3) -> f64 {
    len(sub(a, b))
}
/// Zero stays zero.
pub fn norm(a: V3) -> V3 {
    let l = len(a);
    if l > 1e-300 { mul(a, 1.0 / l) } else { [0.0; 3] }
}

/// Column-major 4 × 4; the last row is taken as 0 0 0 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct M4(pub [f64; 16]);

impl M4 {
    pub const ID: M4 = M4([1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.]);

    pub fn cols(x: V3, y: V3, z: V3, t: V3) -> M4 {
        M4([x[0], x[1], x[2], 0., y[0], y[1], y[2], 0., z[0], z[1], z[2], 0., t[0], t[1], t[2], 1.])
    }
    /// 16 numbers in the file's order, where the translation comes last (column-major,
    /// or row-major with row vectors: the same bytes).
    pub fn from_slice(v: &[f64]) -> Option<M4> {
        let mut m = [0.0; 16];
        m.copy_from_slice(v.get(..16)?);
        Some(M4(m))
    }
    pub fn translation(t: V3) -> M4 {
        M4::cols([1., 0., 0.], [0., 1., 0.], [0., 0., 1.], t)
    }
    pub fn scaling(s: V3) -> M4 {
        M4::cols([s[0], 0., 0.], [0., s[1], 0.], [0., 0., s[2]], [0.; 3])
    }
    /// x, y, z, w.
    pub fn quat(q: [f64; 4]) -> M4 {
        let l = q.iter().map(|v| v * v).sum::<f64>().sqrt();
        if l.is_nan() || l <= 0.0 {
            return M4::ID;
        }
        let [x, y, z, w] = q.map(|v| v / l);
        M4::cols(
            [1. - 2. * (y * y + z * z), 2. * (x * y + z * w), 2. * (x * z - y * w)],
            [2. * (x * y - z * w), 1. - 2. * (x * x + z * z), 2. * (y * z + x * w)],
            [2. * (x * z + y * w), 2. * (y * z - x * w), 1. - 2. * (x * x + y * y)],
            [0.; 3],
        )
    }
    pub fn axis_angle(axis: V3, rad: f64) -> M4 {
        let (a, (s, c)) = (norm(axis), (rad * 0.5).sin_cos());
        M4::quat([a[0] * s, a[1] * s, a[2] * s, c])
    }
    pub fn times(&self, b: &M4) -> M4 {
        let mut o = [0.0; 16];
        for c in 0..4 {
            for r in 0..4 {
                o[c * 4 + r] = (0..4).map(|k| self.0[k * 4 + r] * b.0[c * 4 + k]).sum();
            }
        }
        M4(o)
    }
    pub fn point(&self, p: V3) -> V3 {
        let m = &self.0;
        std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
    }
    pub fn dir(&self, p: V3) -> V3 {
        let m = &self.0;
        std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2])
    }
    /// The identity when it cannot be inverted.
    pub fn invert(&self) -> M4 {
        let m = &self.0;
        let (x, y, z, t) = ([m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]], [m[12], m[13], m[14]]);
        let det = dot(x, cross(y, z));
        if det.is_nan() || det.abs() <= 1e-300 {
            return M4::ID;
        }
        let (a, b, c) = (mul(cross(y, z), 1. / det), mul(cross(z, x), 1. / det), mul(cross(x, y), 1. / det));
        M4::cols([a[0], b[0], c[0]], [a[1], b[1], c[1]], [a[2], b[2], c[2]], [-dot(a, t), -dot(b, t), -dot(c, t)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_and_rotation() {
        let m = M4::translation([1., 2., 3.]).times(&M4::axis_angle([0., 0., 1.], std::f64::consts::FRAC_PI_2)).times(&M4::scaling([2., 3., 4.]));
        let p = m.point([1., 0., 0.]);
        assert!(dist(p, [1., 4., 3.]) < 1e-12, "{p:?}");
        assert!(dist(m.invert().point(p), [1., 0., 0.]) < 1e-12);
    }
}
