//! Native extension (sc_api): 3D models in the quick view (Ctrl+Q, F3) and their
//! thumbnails, drawn on the CPU. Left drag turns, right or middle drag moves, the wheel
//! zooms to the pointer, a double click shows the whole model again.

mod camera;
mod formats;
mod geo;
mod math;
mod render;

use camera::Camera;
use geo::Model;
use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::image::Image;
use guirust::input::Input;
use guirust::text::Family;
use guirust::ui::{Sense, Ui};
use guirust::RepaintHandle;
use render::{render, Look, View};
use sc_api::{tr, Plugin, Viewer};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

pub struct ModelViewer;

sc_api::export!(ModelViewer);

/// Larger files get their icon: a folder of them would take long to go through. Measured:
/// CAD surfaces take about 350 ms a MB to cut up, meshes 1 to 6, packed ones several times that.
fn max_thumb_file(ext: &str) -> u64 {
    match ext.to_lowercase().as_str() {
        "step" | "stp" | "p21" | "iges" | "igs" => 2 << 20,
        "3mf" | "amf" | "usdz" => 16 << 20,
        _ => 64 << 20,
    }
}

/// Thumbnails are kept, so they must do on dark and on light.
const THUMB_LOOK: Look = Look { surface: [176, 180, 188], line: [128, 132, 140] };

impl Plugin for ModelViewer {
    fn id(&self) -> &'static str {
        "model_viewer"
    }
    fn name(&self) -> String {
        tr("model_viewer").into()
    }
    fn description(&self) -> String {
        tr("model_viewer_desc").into()
    }
    fn view_formats(&self) -> &'static [&'static str] {
        formats::FORMATS
    }
    fn viewer(&self) -> Option<Box<dyn Viewer>> {
        Some(Box::new(QuickView::new()))
    }
    fn thumbnail(&self, file: &Path, side: u32) -> Option<(Vec<u8>, u32, u32)> {
        if std::fs::metadata(file).ok()?.len() > max_thumb_file(&file.extension()?.to_string_lossy()) {
            return None;
        }
        let _turn = Turn::wait();
        // A panic must not leave the library: the app cannot catch it.
        std::panic::catch_unwind(|| thumbnail(file, side)).ok()?
    }
}

/// The app starts a thread for each file of a folder; so many models at once would fill the memory.
struct Turn;

static RUNNING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

impl Turn {
    fn wait() -> Turn {
        let most = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).max(1);
        let n = RUNNING.0.lock().unwrap_or_else(|e| e.into_inner());
        *RUNNING.1.wait_while(n, |n| *n >= most).unwrap_or_else(|e| e.into_inner()) += 1;
        Turn
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *RUNNING.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        RUNNING.1.notify_one();
    }
}

fn thumbnail(file: &Path, side: u32) -> Option<(Vec<u8>, u32, u32)> {
    let m = formats::read(file, &AtomicBool::new(false))?.ok()?;
    let s = side as usize;
    let mut cam = Camera::start(&m);
    cam.dist = cam.fit(&m, side as f32, side as f32);
    // The app makes several at a time.
    let px = render(&m, &cam, &View { w: s, h: s, ss: 4, line: 1.0, threads: 1 }, &THUMB_LOOK, &AtomicBool::new(false))?;
    let straight = px.into_iter().flat_map(|[r, g, b, a]| {
        let k = |v: u8| if a == 0 { 0 } else { (v as u32 * 255 / a as u32).min(255) as u8 };
        [k(r), k(g), k(b), a]
    });
    Some((straight.collect(), side, side))
}

/// What a picture is made from.
#[derive(Clone, Copy, PartialEq)]
struct Shot {
    cam: Camera,
    w: usize,
    h: usize,
    scale: f32,
    surface: [u8; 3],
    line: [u8; 3],
}

enum Ask {
    /// The number tells answers for an older file apart.
    Open(PathBuf, u64, Arc<AtomicBool>),
    /// The flag is set when a newer one is asked for.
    Draw(Shot, Arc<AtomicBool>),
}

enum Answer {
    Opened(u64, Result<Info, &'static str>),
    /// With the distance the camera really had.
    Drawn(u64, Image, f32),
}

struct Info {
    cam: Camera,
    tris: usize,
    skipped: usize,
}

/// Reads and draws for one view until it is gone; only the newest requests count.
fn work(rx: Receiver<Ask>, tx: Sender<Answer>, rp: RepaintHandle) {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let (mut model, mut shown) = (None::<Model>, 0);
    while let Ok(first) = rx.recv() {
        let (mut open, mut draw) = (None, None);
        for a in std::iter::once(first).chain(rx.try_iter()) {
            match a {
                Ask::Open(p, n, stop) => (open, draw) = (Some((p, n, stop)), None),
                Ask::Draw(s, old) => draw = Some((s, old)),
            }
        }
        if let Some((p, n, stop)) = open {
            // The old one's memory first.
            model = None;
            shown = n;
            let Some(r) = formats::read(&p, &stop) else { continue };
            let r = r.map(|m| {
                let i = Info { cam: Camera::start(&m), tris: m.tris.len(), skipped: m.skipped };
                model = Some(m);
                i
            });
            let _ = tx.send(Answer::Opened(shown, r));
            rp.request();
        }
        let (Some((s, old)), Some(m)) = (draw, &model) else { continue };
        let mut cam = s.cam;
        if cam.dist == 0.0 {
            cam.dist = cam.fit(m, s.w as f32, s.h as f32);
        }
        let look = Look { surface: s.surface, line: s.line };
        // A quick one always gets there, however fast the mouse moves; a smooth one when it rests.
        let never = AtomicBool::new(false);
        for (ss, stop) in [(1, &never), (3, &*old)] {
            let v = View { w: s.w, h: s.h, ss, line: 1.2 * s.scale, threads };
            // A bug in drawing must not end the thread: the view would stay dead.
            let px = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(m, &cam, &v, &look, stop)));
            let Ok(Some(px)) = px else { break };
            let _ = tx.send(Answer::Drawn(shown, Image::from_premultiplied(s.w, s.h, px), cam.dist));
            rp.request();
        }
    }
}

struct QuickView {
    path: Option<PathBuf>,
    number: u64,
    work: Option<(Sender<Ask>, Receiver<Answer>)>,
    /// Stop flags of the running load and picture.
    loading: Arc<AtomicBool>,
    drawing: Arc<AtomicBool>,
    model: Option<Result<Info, &'static str>>,
    cam: Camera,
    asked: Option<Shot>,
    /// The picture and the distance it was made from.
    img: Option<(Arc<Image>, f32)>,
    drag: Option<(usize, Pos)>,
}

impl QuickView {
    fn new() -> Self {
        QuickView {
            path: None,
            number: 0,
            work: None,
            loading: Arc::default(),
            drawing: Arc::default(),
            model: None,
            cam: Camera { target: [0.0; 3], dist: 0.0, yaw: 0.0, pitch: 0.0 },
            asked: None,
            img: None,
            drag: None,
        }
    }

    fn stop(&self) {
        self.loading.store(true, Relaxed);
        self.drawing.store(true, Relaxed);
    }

    fn answers(&mut self) {
        let Some((_, rx)) = &self.work else { return };
        for a in rx.try_iter() {
            match a {
                Answer::Opened(n, r) if n == self.number => {
                    if let Ok(i) = &r {
                        self.cam = i.cam;
                    }
                    self.model = Some(r);
                }
                Answer::Drawn(n, img, dist) if n == self.number => self.img = Some((Arc::new(img), dist)),
                _ => {}
            }
        }
    }

    /// Mouse and fingers over `body`.
    fn steer(&mut self, inp: &Input, hovered: bool, body: Rect) {
        let (w, h) = (body.width(), body.height());
        if self.drag.is_some_and(|(b, _)| !inp.down[b]) {
            self.drag = None;
        }
        // Until the first picture there is nothing to move, nor a distance to move at.
        let (Some(at), Some(Ok(_)), Some(shown)) = (inp.pointer, &self.model, self.img.as_ref().map(|i| i.1)) else { return };
        if hovered && inp.double_clicked[0] {
            let Some(Ok(i)) = &self.model else { return };
            self.cam = Camera { yaw: self.cam.yaw, pitch: self.cam.pitch, ..i.cam };
            self.drag = None;
            return;
        }
        if let (None, true) = (self.drag, hovered) {
            self.drag = (0..3).find(|b| inp.pressed[*b]).map(|b| (b, at));
        }
        let known = |c: &mut Camera| {
            if c.dist == 0.0 {
                c.dist = shown;
            }
        };
        if let Some((b, from)) = self.drag {
            let (dx, dy) = (at.x - from.x, at.y - from.y);
            if (dx, dy) != (0.0, 0.0) {
                if b == 0 {
                    self.cam.turn(dx, dy, w, h);
                } else {
                    known(&mut self.cam);
                    self.cam.pan(dx, dy, w, h);
                }
                self.drag = Some((b, at));
            }
        }
        // A notch of the wheel (60 points) is a fifth.
        let zoom = (-inp.scroll.y * 0.003).exp() / inp.zoom().max(0.01);
        if hovered && zoom != 1.0 {
            known(&mut self.cam);
            let c = inp.pinch_center().unwrap_or(at) - body.center();
            self.cam.zoom(zoom, c.x, c.y, w, h);
        }
    }
}

impl Drop for QuickView {
    fn drop(&mut self) {
        self.stop();
    }
}

fn mix(a: Color, b: Color, k: f32) -> [u8; 3] {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * k) as u8;
    [m(a.r, b.r), m(a.g, b.g), m(a.b, b.b)]
}

impl Viewer for QuickView {
    fn set(&mut self, path: Option<&Path>, repaint: &RepaintHandle) {
        if self.path.as_deref() == path {
            return;
        }
        self.stop();
        self.path = path.map(Path::to_path_buf);
        self.number += 1;
        (self.model, self.img, self.asked, self.drag) = (None, None, None, None);
        let Some(p) = path else { return };
        self.loading = Arc::default();
        let (tx, _) = self.work.get_or_insert_with(|| {
            let ((ask, asked), (tell, told), rp) = (channel(), channel(), repaint.clone());
            std::thread::spawn(move || work(asked, tell, rp));
            (ask, told)
        });
        let _ = tx.send(Ask::Open(p.to_path_buf(), self.number, self.loading.clone()));
    }

    fn ui(&mut self, ui: &mut Ui) {
        self.answers();
        let (c, lay, scale) = (sc_api::palette(), sc_api::layout(), ui.scale());
        let full = ui.available_rect();
        ui.allocate(full.size());
        let status = Rect::from_min_max(pos(full.min.x, full.max.y - lay.row_height), full.max);
        let body = Rect::from_min_max(full.min, pos(full.max.x, status.min.y));
        let resp = ui.interact(body, ui.make_id("model"), Sense::CLICK_AND_DRAG);
        self.steer(ui.input(), resp.hovered, body);

        let p = ui.painter().with_clip(full);
        p.rect(full, lay.radius, c.panel);
        p.hline(full.left(), full.right(), status.top(), 1.0, c.cursor_inactive);
        let (fs, fam) = (lay.font_size, Family::Proportional);
        let text = |at: Pos, s: &str| {
            p.text(pos(at.x, at.y - p.line_height(fs, fam) * 0.5), s, fs, fam, c.text_dim);
        };
        let centre = |s: &str| text(pos(body.center().x - p.text_width(s, fs, fam) * 0.5, body.center().y), s);
        let i = match &self.model {
            Some(Ok(i)) => i,
            Some(Err(e)) => return centre(tr(e)),
            None if self.path.is_some() => return centre("…"),
            None => return,
        };
        let mut s = tr("model_triangles").replace("{}", &grouped(i.tris));
        if i.skipped > 0 {
            s = format!("{s}, {}", tr("model_skipped").replace("{}", &grouped(i.skipped)));
        }
        text(pos(status.left() + 8.0, status.center().y), &s);

        // Whole pixels, so that nothing is blurred.
        let px = |v: f32| (v * scale).round();
        let (w, h) = ((px(body.max.x) - px(body.min.x)) as usize, (px(body.max.y) - px(body.min.y)) as usize);
        if w == 0 || h == 0 {
            return;
        }
        let shot = Shot {
            cam: self.cam,
            w,
            h,
            scale,
            surface: if c.dark { mix(c.text, c.panel, 0.12) } else { mix(c.text, c.panel, 0.62) },
            line: mix(c.text, c.panel, 0.25),
        };
        if self.asked != Some(shot) {
            self.asked = Some(shot);
            self.drawing.store(true, Relaxed);
            self.drawing = Arc::default();
            if let Some((tx, _)) = &self.work {
                let _ = tx.send(Ask::Draw(shot, self.drawing.clone()));
            }
        }
        if let Some((img, _)) = &self.img {
            // Of another size until the next one is ready: in the middle, not stretched.
            let size = vec2(img.w as f32 / scale, img.h as f32 / scale);
            let min = pos(px(body.center().x - size.x * 0.5) / scale, px(body.center().y - size.y * 0.5) / scale);
            p.with_clip(body).image(Rect::from_min_max(min, min + size), img, 255);
        }
    }
}

/// 1234567 → "1 234 567".
fn grouped(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::testing::Harness;
    use std::time::{Duration, Instant};

    struct A(QuickView);

    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }

    const SIZE: (f32, f32) = (640.0, 420.0);

    fn sample(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata").join(name)
    }

    fn view(file: &Path) -> Harness<A> {
        sc_net::testing::host();
        let mut v = QuickView::new();
        v.set(Some(file), &RepaintHandle::headless());
        Harness::new(A(v), SIZE)
    }

    fn until(h: &mut Harness<A>, what: &str, f: impl Fn(&QuickView) -> bool) {
        let t = Instant::now();
        while !f(&h.app.0) {
            assert!(t.elapsed() < Duration::from_secs(20), "waited for {what}");
            std::thread::sleep(Duration::from_millis(5));
            h.step();
        }
    }

    /// The picture of what was asked last.
    fn settle(h: &mut Harness<A>) {
        h.step();
        h.app.0.img = None;
        h.app.0.asked = None;
        until(h, "a picture", |v| v.img.is_some());
    }

    #[test]
    fn mouse_controls() {
        let mut h = view(&sample("brep-box-hole.step"));
        until(&mut h, "the model", |v| v.img.is_some());
        assert!(h.texts().iter().any(|t| t.contains("háromszög")), "{:?}", h.texts());
        let start = h.app.0.cam;
        assert_eq!(start.dist, 0.0);
        let c = pos(300.0, 200.0);
        h.drag(c, pos(360.0, 180.0));
        let turned = h.app.0.cam;
        assert!(turned.yaw != start.yaw && turned.pitch < start.pitch && turned.target == start.target && turned.dist == 0.0, "{turned:?}");
        settle(&mut h);
        h.move_to(pos(400.0, 120.0));
        h.scroll(60.0);
        let near = h.app.0.cam;
        assert!(near.dist > 0.0 && near.dist < h.app.0.img.as_ref().unwrap().1 && near.target != start.target, "{near:?}");
        h.scroll(-60.0);
        let back = h.app.0.cam;
        assert!((0..3).all(|k| (back.target[k] - start.target[k]).abs() < 1e-4), "out again to the same place: {back:?}");
        h.double_click(c);
        let whole = h.app.0.cam;
        assert!(whole.dist == 0.0 && whole.target == start.target && whole.yaw == turned.yaw, "{whole:?}");
        // On the status row nothing happens.
        h.drag(pos(300.0, SIZE.1 - 10.0), pos(350.0, SIZE.1 - 60.0));
        h.move_to(pos(300.0, SIZE.1 - 10.0));
        h.scroll(60.0);
        assert_eq!(h.app.0.cam, whole);
    }

    /// The right and the middle button move the model along.
    #[test]
    fn moving() {
        let mut h = view(&sample("quad.fbx"));
        until(&mut h, "the model", |v| v.img.is_some());
        let body = Rect::from_min_max(pos(0.0, 0.0), pos(600.0, 400.0));
        for b in [1, 2] {
            let v = &mut h.app.0;
            let before = v.cam;
            let mut i = Input::default();
            i.pointer = Some(pos(100.0, 100.0));
            (i.down[b], i.pressed[b]) = (true, true);
            v.steer(&i, true, body);
            assert_eq!(v.cam, before);
            i.pressed[b] = false;
            // Outside too, while the button is held.
            i.pointer = Some(pos(140.0, -20.0));
            v.steer(&i, false, body);
            assert!(v.cam.target != before.target && v.cam.yaw == before.yaw && v.cam.dist > 0.0);
            i.down[b] = false;
            i.pointer = Some(pos(0.0, 0.0));
            let there = v.cam;
            v.steer(&i, true, body);
            assert_eq!(v.cam, there);
        }
    }

    /// Another file: the old one's answers do not count, its error neither; at rest no frames are asked for.
    #[test]
    fn other_files() {
        let mut h = view(&sample("brep-shapes.step"));
        let rp = RepaintHandle::headless();
        let dir = std::env::temp_dir().join(format!("sc_modelview_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let junk = dir.join("junk.step");
        std::fs::write(&junk, b"not a model").unwrap();
        h.app.0.set(Some(&junk), &rp);
        until(&mut h, "the error", |v| v.model.is_some());
        assert_eq!(h.app.0.model.as_ref().unwrap().as_ref().err(), Some(&formats::BAD));
        assert!(h.app.0.img.is_none());
        h.app.0.set(Some(&sample("two-materials.glb")), &rp);
        until(&mut h, "the model", |v| v.img.is_some());
        let (asked, old) = (h.app.0.asked, h.app.0.drawing.clone());
        h.step();
        h.step();
        assert!(h.app.0.asked == asked && Arc::ptr_eq(&old, &h.app.0.drawing), "drawn once");
        h.app.0.set(None, &rp);
        h.step();
        assert!(h.app.0.img.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn thumbnails() {
        let (px, w, h) = ModelViewer.thumbnail(&sample("brep-box-hole.step"), 96).unwrap();
        assert!((w, h) == (96, 96) && px.len() == 96 * 96 * 4);
        let seen = px.as_chunks::<4>().0.iter().filter(|p| p[3] == 255).count();
        assert!(seen > 96 * 96 / 5 && px[3] == 0, "{seen}");
        // More at once than may run: all get their turn.
        let made: Vec<_> = (0..100).map(|_| std::thread::spawn(|| ModelViewer.thumbnail(&sample("quad.fbx"), 96).is_some())).collect();
        assert!(made.into_iter().all(|t| t.join().unwrap()));
        assert_eq!(*RUNNING.0.lock().unwrap(), 0);
        let big = std::env::temp_dir().join(format!("sc_modelbig_{}.stl", std::process::id()));
        std::fs::File::create(&big).unwrap().set_len((64 << 20) + 1).unwrap();
        assert!(ModelViewer.thumbnail(&big, 96).is_none());
        std::fs::remove_file(&big).unwrap();
    }

    #[test]
    fn grouping() {
        assert_eq!([0, 999, 1000, 1234567].map(grouped), ["0", "999", "1\u{a0}000", "1\u{a0}234\u{a0}567"]);
    }
}
