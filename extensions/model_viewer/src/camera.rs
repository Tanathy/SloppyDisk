//! Turntable camera around a point, Z up. Screen units are whatever the caller uses,
//! as long as the view's size comes in the same ones.

use crate::geo::{dot3, sub3, Model};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Camera {
    pub target: [f32; 3],
    /// From the eye to the target; 0: as near as the whole model still fits.
    pub dist: f32,
    pub yaw: f32,
    pub pitch: f32,
}

/// Camera axes in the model's space.
#[derive(Clone, Copy)]
pub struct Axes {
    pub right: [f32; 3],
    pub up: [f32; 3],
    /// Towards the eye.
    pub back: [f32; 3],
}

/// Focal length over the view's smaller side (a 35° view).
const FOCAL: f32 = 1.585;
const NEAREST: f32 = 1e-4;
const FARTHEST: f32 = 40.0;

pub fn focal(w: f32, h: f32) -> f32 {
    w.min(h).max(1.0) * FOCAL
}

impl Camera {
    /// From the front, a little from the right and above; a flat drawing from the top.
    pub fn start(m: &Model) -> Camera {
        let (lo, hi) = m.pts.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[2]), b.max(p[2])));
        let (yaw, pitch) = if hi - lo < 1e-3 { (0.0, 90f32) } else { (35f32, 22.0) };
        Camera { target: [0.0; 3], dist: 0.0, yaw: yaw.to_radians(), pitch: pitch.to_radians() }
    }

    pub fn axes(&self) -> Axes {
        let ((sy, cy), (sp, cp)) = (self.yaw.sin_cos(), self.pitch.sin_cos());
        Axes { right: [cy, sy, 0.0], up: [-sy * sp, cy * sp, cp], back: [sy * cp, -cy * cp, sp] }
    }

    /// The distance from which the whole model just fits in `w` × `h`.
    pub fn fit(&self, m: &Model, w: f32, h: f32) -> f32 {
        let (a, f) = (self.axes(), focal(w, h) * 1.06);
        let (kx, ky) = (2.0 * f / w.max(1.0), 2.0 * f / h.max(1.0));
        let d = m.pts.iter().map(|p| {
            let q = sub3(*p, self.target);
            (dot3(q, a.right).abs() * kx).max(dot3(q, a.up).abs() * ky) + dot3(q, a.back)
        });
        d.fold(NEAREST, f32::max).min(FARTHEST)
    }

    /// The pointer moved by (dx, dy); half a turn across the view.
    pub fn turn(&mut self, dx: f32, dy: f32, w: f32, h: f32) {
        let k = std::f32::consts::PI / w.min(h).max(1.0);
        self.yaw = (self.yaw - dx * k) % std::f32::consts::TAU;
        self.pitch = (self.pitch + dy * k).clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2);
    }

    /// What is as far as the target stays under the pointer.
    pub fn pan(&mut self, dx: f32, dy: f32, w: f32, h: f32) {
        let (a, k) = (self.axes(), self.dist / focal(w, h));
        for i in 0..3 {
            self.target[i] += (a.up[i] * dy - a.right[i] * dx) * k;
        }
    }

    /// `factor` < 1 goes nearer; the point under (cx, cy), measured from the view's centre, stays.
    pub fn zoom(&mut self, factor: f32, cx: f32, cy: f32, w: f32, h: f32) {
        let to = (self.dist * factor).clamp(NEAREST, FARTHEST);
        let k = 1.0 - to / self.dist;
        self.pan(-cx * k, -cy * k, w, h);
        self.dist = to;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(c: &Camera, p: [f32; 3], w: f32, h: f32) -> (f32, f32) {
        let (a, q) = (c.axes(), sub3(p, c.target));
        let k = focal(w, h) / (c.dist - dot3(q, a.back));
        (dot3(q, a.right) * k, -dot3(q, a.up) * k)
    }

    #[test]
    fn pan_and_zoom_follow_the_pointer() {
        let (w, h) = (640.0, 400.0);
        let mut c = Camera { target: [0.1, 0.2, -0.1], dist: 3.0, yaw: 0.7, pitch: 0.4 };
        let p = c.target;
        c.pan(30.0, -12.0, w, h);
        let (x, y) = project(&c, p, w, h);
        assert!((x - 30.0).abs() < 1e-2 && (y + 12.0).abs() < 1e-2, "{x} {y}");
        // p lies in the target's plane, at (30, -12): zooming there leaves it there.
        c.zoom(0.25, 30.0, -12.0, w, h);
        let (x, y) = project(&c, p, w, h);
        assert!((x - 30.0).abs() < 0.05 && (y + 12.0).abs() < 0.05, "{x} {y}");
        assert!((c.dist - 0.75).abs() < 1e-5);
        c.turn(0.0, 1e6, w, h);
        assert!((c.axes().back[2] - 1.0).abs() < 1e-5, "looks straight down, not over the top");
    }
}
