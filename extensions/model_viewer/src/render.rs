//! CPU rasterizer: one colour, lit from beside the eye. The screen is cut into bands;
//! threads first sort the triangles into bands, then fill the bands.

use crate::camera::{focal, Axes, Camera};
use crate::geo::{dot3, sub3, Model};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

pub struct Look {
    /// Straight RGB of a surface facing the light, and of a line.
    pub surface: [u8; 3],
    pub line: [u8; 3],
}

pub struct View {
    pub w: usize,
    pub h: usize,
    /// Samples per pixel along each side.
    pub ss: usize,
    /// Line width in pixels.
    pub line: f32,
    pub threads: usize,
}

/// Rows of samples in a band; divisible by `ss` from 1 to 4.
const BAND: usize = 48;
/// Triangle numbers from here on are in the chunk's own list (cut at the near plane, lines).
const EXTRA: u32 = 1 << 31;

/// x, y on the screen, 1 / depth.
type Pt = [f32; 3];

struct Tri {
    p: [Pt; 3],
    n: [[f32; 3]; 3],
    line: bool,
}

struct Chunk {
    bins: Vec<Vec<u32>>,
    extra: Vec<Tri>,
}

struct Light {
    key: [f32; 3],
    up: [f32; 3],
}

impl Light {
    fn new(a: &Axes) -> Light {
        let k: [f32; 3] = std::array::from_fn(|i| a.back[i] * 0.75 + a.up[i] * 0.5 - a.right[i] * 0.43);
        let l = dot3(k, k).sqrt();
        Light { key: k.map(|v| v / l), up: a.up }
    }
    /// 1..=254 (0: nothing there, 255: a line); `n` need not be a unit vector.
    fn shade(&self, n: [f32; 3], side: f32) -> u8 {
        let k = side / dot3(n, n).sqrt().max(1e-20);
        let (d, u) = (dot3(n, self.key) * k, dot3(n, self.up) * k);
        ((0.2 + 0.68 * d.max(0.0) + 0.06 * (1.0 + u)) * 254.0).clamp(1.0, 254.0) as u8
    }
}

/// Premultiplied RGBA on nothing; None when `stop` was set meanwhile. The camera's
/// distance must be known (not 0).
pub fn render(m: &Model, cam: &Camera, v: &View, look: &Look, stop: &AtomicBool) -> Option<Vec<[u8; 4]>> {
    let (w, h) = (v.w * v.ss, v.h * v.ss);
    let (a, f, near) = (cam.axes(), focal(w as f32, h as f32), cam.dist * 0.02);
    let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
    // Seen from the eye: right, down, depth.
    let eye = |p: [f32; 3]| {
        let q = sub3(p, cam.target);
        [dot3(q, a.right), -dot3(q, a.up), cam.dist - dot3(q, a.back)]
    };
    let screen = |e: [f32; 3]| [cx + e[0] * f / e[2], cy + e[1] * f / e[2], 1.0 / e[2]];
    let threads = v.threads.max(1);

    // Behind the near plane: the depth itself, 0 or negative or small, marks it.
    let mut pts = vec![[0f32; 3]; m.pts.len()];
    let step = m.pts.len().div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (o, p) in pts.chunks_mut(step).zip(m.pts.chunks(step)) {
            s.spawn(move || {
                for (o, p) in o.iter_mut().zip(p) {
                    let e = eye(*p);
                    *o = if e[2] >= near { screen(e) } else { [0.0, 0.0, -1.0] };
                }
            });
        }
    });

    let bands = h.div_ceil(BAND);
    let put = |c: &mut Chunk, p: &[Pt; 3], id: u32| {
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for q in p {
            for k in 0..2 {
                lo[k] = lo[k].min(q[k]);
                hi[k] = hi[k].max(q[k]);
            }
        }
        // Rows and columns whose centres it can cover.
        let (x0, x1) = ((lo[0] - 0.5).ceil().max(0.0), (hi[0] - 0.5).ceil().min(w as f32));
        let (y0, y1) = ((lo[1] - 0.5).ceil().max(0.0), (hi[1] - 0.5).ceil().min(h as f32));
        if x0 < x1 && y0 < y1 {
            for b in &mut c.bins[y0 as usize / BAND..=(y1 as usize - 1) / BAND] {
                b.push(id);
            }
        }
    };
    let extra = |c: &mut Chunk, t: Tri| {
        let id = EXTRA | c.extra.len() as u32;
        put(c, &t.p, id);
        c.extra.push(t);
    };
    let step = m.tris.len().div_ceil(threads).max(1);
    let pts = &pts;
    let sort = |k: usize| {
        let mut c = Chunk { bins: vec![Vec::new(); bands], extra: Vec::new() };
        for (i, t) in m.tris.iter().enumerate().skip(k * step).take(step) {
            if i % 65536 == 0 && stop.load(Relaxed) {
                break;
            }
            let p = t.map(|i| pts[i as usize]);
            match p.iter().filter(|q| q[2] > 0.0).count() {
                3 => put(&mut c, &p, i as u32),
                0 => {}
                _ => {
                    // Cut at the near plane: a triangle or a quad is left.
                    let e = t.map(|i| eye(m.pts[i as usize]));
                    let mut poly: Vec<(Pt, [f32; 3])> = Vec::with_capacity(4);
                    for q in 0..3 {
                        let r = (q + 1) % 3;
                        let (d, g) = (e[q][2] - near, e[r][2] - near);
                        if d >= 0.0 {
                            poly.push((screen(e[q]), m.nrm[i][q]));
                        }
                        if (d >= 0.0) != (g >= 0.0) {
                            let s = d / (d - g);
                            let mix = |a: [f32; 3], b: [f32; 3]| std::array::from_fn(|k| a[k] + (b[k] - a[k]) * s);
                            let mut at: [f32; 3] = mix(e[q], e[r]);
                            at[2] = near;
                            poly.push((screen(at), mix(m.nrm[i][q], m.nrm[i][r])));
                        }
                    }
                    for q in 2..poly.len() {
                        let c3 = [poly[0], poly[q - 1], poly[q]];
                        extra(&mut c, Tri { p: c3.map(|x| x.0), n: c3.map(|x| x.1), line: false });
                    }
                }
            }
        }
        if k == 0 {
            let r = v.line * v.ss as f32 * 0.5;
            for l in &m.lines {
                let mut e = l.map(|i| eye(m.pts[i as usize]));
                if e[0][2] < near && e[1][2] < near {
                    continue;
                }
                for (q, o) in [(0, 1), (1, 0)] {
                    if e[q][2] < near {
                        let s = (near - e[q][2]) / (e[o][2] - e[q][2]);
                        e[q] = std::array::from_fn(|k| e[q][k] + (e[o][k] - e[q][k]) * s);
                        e[q][2] = near;
                    }
                }
                // A little nearer than the surface it lies on.
                let [mut p, mut q] = e.map(screen);
                p[2] *= 1.002;
                q[2] *= 1.002;
                let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
                let l = dx.hypot(dy);
                let (dx, dy) = if l > 0.0 { (dx / l * r, dy / l * r) } else { (r, 0.0) };
                let c4 = [[p[0] - dx + dy, p[1] - dy - dx, p[2]], [p[0] - dx - dy, p[1] - dy + dx, p[2]], [q[0] + dx - dy, q[1] + dy + dx, q[2]], [q[0] + dx + dy, q[1] + dy - dx, q[2]]];
                for t in [[0, 1, 2], [0, 2, 3]] {
                    extra(&mut c, Tri { p: t.map(|i| c4[i]), n: [a.back; 3], line: true });
                }
            }
        }
        c
    };
    let chunks: Vec<Chunk> = std::thread::scope(|s| {
        let sort = &sort;
        let jobs: Vec<_> = (0..threads).map(|k| s.spawn(move || sort(k))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect()
    });
    if stop.load(Relaxed) || chunks.len() < threads {
        return None;
    }

    let light = Light::new(&a);
    let mut out = vec![[0u8; 4]; v.w * v.h];
    let rows: Vec<Mutex<&mut [[u8; 4]]>> = out.chunks_mut(v.w * BAND / v.ss).map(Mutex::new).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads.min(rows.len()) {
            s.spawn(|| {
                let (mut depth, mut shade) = (vec![0f32; w * BAND], vec![0u8; w * BAND]);
                loop {
                    let b = next.fetch_add(1, Relaxed);
                    if b >= rows.len() || stop.load(Relaxed) {
                        break;
                    }
                    depth.fill(0.0);
                    shade.fill(0);
                    let mut band = Band { w, y0: b * BAND, y1: ((b + 1) * BAND).min(h), depth: &mut depth, shade: &mut shade, light: &light };
                    for c in &chunks {
                        for id in &c.bins[b] {
                            if id & EXTRA != 0 {
                                let t = &c.extra[(id ^ EXTRA) as usize];
                                band.fill(&t.p, &t.n, t.line);
                            } else {
                                band.fill(&m.tris[*id as usize].map(|i| pts[i as usize]), &m.nrm[*id as usize], false);
                            }
                        }
                    }
                    let mut o = rows[b].lock().unwrap_or_else(|e| e.into_inner());
                    resolve(&shade, w, v.ss, look, &mut o);
                }
            });
        }
    });
    drop(rows);
    (!stop.load(Relaxed)).then_some(out)
}

struct Band<'a> {
    w: usize,
    y0: usize,
    y1: usize,
    depth: &'a mut [f32],
    shade: &'a mut [u8],
    light: &'a Light,
}

impl Band<'_> {
    fn fill(&mut self, p: &[Pt; 3], n: &[[f32; 3]; 3], line: bool) {
        // Double precision: zoomed in, the corners are far off the screen.
        let q = p.map(|c| [c[0] as f64, c[1] as f64]);
        let det = (q[1][0] - q[0][0]) * (q[2][1] - q[0][1]) - (q[2][0] - q[0][0]) * (q[1][1] - q[0][1]);
        if det == 0.0 || !det.is_finite() {
            return;
        }
        // The normals go with the triangle's own side; which side is seen, the screen tells.
        let side = if det < 0.0 { 1.0 } else { -1.0 };
        let inv = 1.0 / det;
        let mut o = [0, 1, 2];
        o.sort_by(|a, b| q[*a][1].total_cmp(&q[*b][1]));
        let [t, m, b] = o.map(|i| q[i]);
        let y0 = ((t[1] - 0.5).ceil().max(self.y0 as f64)) as usize;
        let y1 = ((b[1] - 0.5).ceil().min(self.y1 as f64)).max(0.0) as usize;
        // The same edge gives the same x in both of its triangles: no gaps, nothing twice.
        let edge = |a: [f64; 2], b: [f64; 2], y: f64| a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
        let (gx1, gx2) = ((q[2][1] - q[0][1]) * inv, (q[0][1] - q[1][1]) * inv);
        for y in y0..y1 {
            let yc = y as f64 + 0.5;
            let u = edge(t, b, yc);
            let v = if yc < m[1] { edge(t, m, yc) } else { edge(m, b, yc) };
            let (l, r) = if u < v { (u, v) } else { (v, u) };
            let x0 = (l - 0.5).ceil().max(0.0) as usize;
            let x1 = (r - 0.5).ceil().clamp(0.0, self.w as f64) as usize;
            if x0 >= x1 {
                continue;
            }
            let (dx, dy) = (x0 as f64 + 0.5 - q[0][0], yc - q[0][1]);
            let w1 = (dx * (q[2][1] - q[0][1]) - dy * (q[2][0] - q[0][0])) * inv;
            let w2 = (dy * (q[1][0] - q[0][0]) - dx * (q[1][1] - q[0][1])) * inv;
            let row = (y - self.y0) * self.w;
            let (ds, ss) = (&mut self.depth[row + x0..row + x1], &mut self.shade[row + x0..row + x1]);
            for (i, (d, s)) in ds.iter_mut().zip(ss).enumerate() {
                // Clamped: a sliver's weights run far out between two pixel centres.
                let w1 = (w1 + gx1 * i as f64).clamp(0.0, 1.0) as f32;
                let w2 = ((w2 + gx2 * i as f64) as f32).clamp(0.0, 1.0 - w1);
                let w0 = 1.0 - w1 - w2;
                let z = w0 * p[0][2] + w1 * p[1][2] + w2 * p[2][2];
                if z > *d {
                    *d = z;
                    *s = if line {
                        255
                    } else {
                        let c: [f32; 3] = std::array::from_fn(|k| w0 * n[0][k] + w1 * n[1][k] + w2 * n[2][k]);
                        self.light.shade(c, side)
                    };
                }
            }
        }
    }
}

/// Samples to pixels.
fn resolve(shade: &[u8], w: usize, ss: usize, look: &Look, out: &mut [[u8; 4]]) {
    let (pw, n) = (w / ss, (ss * ss) as u32);
    for (y, row) in out.chunks_mut(pw).enumerate() {
        for (x, o) in row.iter_mut().enumerate() {
            let (mut faces, mut lines, mut light) = (0u32, 0u32, 0u32);
            for sy in 0..ss {
                for s in &shade[(y * ss + sy) * w + x * ss..][..ss] {
                    match s {
                        0 => {}
                        255 => lines += 1,
                        s => {
                            faces += 1;
                            light += *s as u32;
                        }
                    }
                }
            }
            if faces + lines > 0 {
                let c = |k: usize| ((look.surface[k] as u32 * light / 254 + look.line[k] as u32 * lines) / n) as u8;
                *o = [c(0), c(1), c(2), (255 * (faces + lines) / n) as u8];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::{Geo, Up};
    use crate::math::M4;

    const LOOK: Look = Look { surface: [200; 3], line: [0, 0, 255] };
    static GO: AtomicBool = AtomicBool::new(false);

    fn quad_grid(n: u32) -> Model {
        let no = AtomicBool::new(false);
        let mut g = Geo::new(&no);
        let k = n + 1;
        g.points(&M4::ID, (0..k * k).map(|i| [(i % k) as f64, (i / k) as f64, 0.0]));
        for y in 0..n {
            for x in 0..n {
                let a = y * k + x;
                g.poly(&[a, a + 1, a + k + 1, a + k]);
            }
        }
        Model::new(g, Up::Z).unwrap()
    }

    /// A plate of 2 × 60² triangles, seen from any side and near: no hole where they meet.
    #[test]
    fn watertight() {
        let m = quad_grid(60);
        for (yaw, pitch, near) in [(0.3, 1.2, 1.0), (1.1, -0.9, 0.5), (2.0, 0.7, 0.12), (0.0, 1.57, 0.05)] {
            let mut c = Camera { target: [0.0; 3], dist: 0.0, yaw, pitch };
            c.dist = c.fit(&m, 300.0, 200.0) * near;
            let view = View { w: 300, h: 200, ss: 1, line: 1.0, threads: 4 };
            let px = render(&m, &c, &view, &LOOK, &GO).unwrap();
            for row in px.chunks(300) {
                let on: Vec<bool> = row.iter().map(|p| p[3] == 255).collect();
                let (a, b) = (on.iter().position(|v| *v), on.iter().rposition(|v| *v));
                if let (Some(a), Some(b)) = (a, b) {
                    assert!(on[a..=b].iter().all(|v| *v), "a hole at yaw {yaw}");
                }
            }
            assert!(px.iter().any(|p| p[3] == 255));
            // Near enough to go through the plate's plane: the view is still full.
            if near < 0.2 {
                assert!(px.iter().filter(|p| p[3] == 255).count() > 300 * 200 * 9 / 10);
            }
        }
    }

    /// The whole model is in the picture and nearly fills it.
    #[test]
    fn fits() {
        let m = quad_grid(4);
        let mut c = Camera { target: [0.0; 3], dist: 0.0, yaw: 0.6, pitch: 0.5 };
        for (w, h) in [(300usize, 200usize), (90, 260)] {
            c.dist = c.fit(&m, w as f32, h as f32);
            let px = render(&m, &c, &View { w, h, ss: 2, line: 1.0, threads: 2 }, &LOOK, &GO).unwrap();
            let on = |x: usize, y: usize| px[y * w + x][3] > 0;
            assert!((0..w).all(|x| !on(x, 0) && !on(x, h - 1)) && (0..h).all(|y| !on(0, y) && !on(w - 1, y)));
            let xs: Vec<usize> = (0..w).filter(|x| (0..h).any(|y| on(*x, y))).collect();
            let ys: Vec<usize> = (0..h).filter(|y| (0..w).any(|x| on(x, *y))).collect();
            assert!(xs.len() * 10 > w * 8 || ys.len() * 10 > h * 8, "{} {}", xs.len(), ys.len());
        }
    }

    /// The nearer plate hides the farther one, and a line on it is seen.
    #[test]
    fn depth_and_lines() {
        let no = AtomicBool::new(false);
        let mut g = Geo::new(&no);
        g.points(&M4::ID, [[-1., -1., 0.], [1., -1., 0.], [1., 1., 0.], [-1., 1., 0.], [-1., 0., -0.5], [1., 0., -0.5]]);
        g.poly(&[0, 1, 2, 3]);
        g.lines.push([4, 5]);
        let m = Model::new(g, Up::Z).unwrap();
        let mut c = Camera { target: [0.0; 3], dist: 3.0, yaw: 0.0, pitch: 1.57 };
        let view = View { w: 100, h: 100, ss: 1, line: 2.0, threads: 2 };
        let blue = |c: &Camera| render(&m, c, &view, &LOOK, &GO).unwrap().iter().filter(|p| p[2] == 255 && p[0] == 0).count();
        assert_eq!(blue(&c), 0);
        c.pitch = -1.57;
        assert!(blue(&c) > 40);
    }
}
