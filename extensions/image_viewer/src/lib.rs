//! Native extension (sc_api): image quick view (Ctrl+Q, F3; Lister style). The other
//! panel's area shows the image under the cursor of the active panel. Decoding runs
//! on a worker thread; results for a file the cursor already left are dropped. No
//! frames are drawn while idle.

use guirust::geom::{pos, vec2, Color, Pos, Rect, Vec2};
use guirust::image::Image;
use guirust::input::Input;
use guirust::paint::Painter;
use guirust::text::Family;
use guirust::ui::{Sense, Ui};
use guirust::RepaintHandle;
use sc_api::{tr, Plugin, Viewer};
use sc_base::image::{self, Error, Filter, Limits, Picture};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

pub struct ImageViewer;

sc_api::export!(ImageViewer);

impl Plugin for ImageViewer {
    fn id(&self) -> &'static str {
        "image_viewer"
    }
    fn name(&self) -> String {
        tr("image_viewer").into()
    }
    fn description(&self) -> String {
        tr("image_viewer_desc").into()
    }
    fn view_formats(&self) -> &'static [&'static str] {
        &["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tga", "tif", "tiff"]
    }
    fn viewer(&self) -> Option<Box<dyn Viewer>> {
        Some(Box::new(QuickView::new()))
    }
    fn thumbnail(&self, file: &Path, side: u32) -> Option<(Vec<u8>, u32, u32)> {
        // A panic must not leave the library: the app cannot catch it.
        let t = std::panic::catch_unwind(|| load(file)).ok()?.ok()?.thumbnail(side, side).to_rgba();
        let (w, h) = (t.width(), t.height());
        Some((t.into_data(), w, h))
    }
}

/// Text starting at `x`, vertically centered on `cy`.
fn text_left(p: &Painter, x: f32, cy: f32, s: &str, c: Color) {
    let fs = sc_api::layout().font_size;
    let h = p.line_height(fs, Family::Proportional);
    p.text(pos(x, cy - h * 0.5), s, fs, Family::Proportional, c);
}

fn text_center(p: &Painter, at: Pos, s: &str, c: Color) {
    let w = p.text_width(s, sc_api::layout().font_size, Family::Proportional);
    text_left(p, at.x - w * 0.5, at.y, s, c);
}

/// Points an image pixel takes at the closest.
const CLOSEST: f32 = 32.0;
/// Largest side we keep; bigger images are downscaled once at decode.
const MAX_SIDE: u32 = 8192;
/// Hostile files: a header may claim any size. Refuse beyond these before allocating.
const MAX_DIM: u32 = 50_000;
const MAX_ALLOC: u64 = 768 << 20;
/// Files bigger than this are not opened for a quick view.
const MAX_FILE: u64 = 512 << 20;

type Decoded = (PathBuf, Result<(Image, [u32; 2]), String>);

/// One decoder thread for all views: while the cursor runs over many files, only
/// the newest request is decoded (no pile of threads, each holding a large image).
type Job = (PathBuf, Sender<Decoded>, RepaintHandle);

fn worker() -> &'static std::sync::Mutex<Sender<Job>> {
    static W: std::sync::OnceLock<std::sync::Mutex<Sender<Job>>> = std::sync::OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        std::thread::spawn(move || {
            while let Ok(mut job) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                let (p, back, rp) = job;
                // A decoder bug on a crafted file must not take the app down.
                let res = std::panic::catch_unwind(|| decode(&p)).unwrap_or_else(|_| Err(tr("image_bad").to_string()));
                let _ = back.send((p, res));
                rp.request();
            }
        });
        std::sync::Mutex::new(tx)
    })
}

struct QuickView {
    path: Option<PathBuf>,
    img: Option<Arc<Image>>,
    /// Original pixel size (before any downscale), for the status line.
    size: [u32; 2],
    err: Option<String>,
    loading: bool,
    /// Points an image pixel takes, and the pixel in the middle of the area; None: the whole
    /// image, at most 1:1.
    zoomed: Option<(f32, Pos)>,
    /// The button that drags the image, and where the pointer was.
    drag: Option<(usize, Pos)>,
    tx: Sender<Decoded>,
    rx: Receiver<Decoded>,
}

impl QuickView {
    fn new() -> Self {
        let (tx, rx) = channel();
        QuickView { path: None, img: None, size: [0, 0], err: None, loading: false, zoomed: None, drag: None, tx, rx }
    }

    /// Mouse and fingers over `body`, where an image of `size` pixels is; `whole`: the scale it fits at.
    fn steer(&mut self, inp: &Input, hovered: bool, body: Rect, size: Vec2, whole: f32) {
        let (mut s, mut mid) = self.zoomed.unwrap_or((whole, pos(size.x * 0.5, size.y * 0.5)));
        if self.drag.is_some_and(|(b, _)| !inp.down[b]) {
            self.drag = None;
        }
        // The pixel under `at` stays there.
        let scale_at = |s: &mut f32, mid: &mut Pos, to: f32, at: Pos| {
            let (to, d) = (to.clamp(whole, CLOSEST), at - body.center());
            *mid = *mid + d * (1.0 / *s - 1.0 / to);
            *s = to;
        };
        if let Some(at) = inp.pointer {
            if hovered && inp.double_clicked[0] {
                let to = if self.zoomed.is_some() { whole } else { 1.0 };
                scale_at(&mut s, &mut mid, to, at);
                self.drag = None;
            } else if let (None, true) = (self.drag, hovered) {
                self.drag = (0..3).find(|b| inp.pressed[*b]).map(|b| (b, at));
            }
            if let Some((b, from)) = self.drag {
                mid = mid - (at - from) * (1.0 / s);
                self.drag = Some((b, at));
            }
            // A notch of the wheel (60 points) is a fifth.
            let zoom = (inp.scroll.y * 0.003).exp() * inp.zoom();
            if hovered && zoom != 1.0 {
                let to = s * zoom;
                scale_at(&mut s, &mut mid, to, inp.pinch_center().unwrap_or(at));
            }
        }
        // No empty strip beside an image larger than the area; a smaller one is in the middle.
        let keep = |v: f32, len: f32, room: f32| {
            let half = room * 0.5 / s;
            if len <= half * 2.0 { len * 0.5 } else { v.clamp(half, len - half) }
        };
        mid = pos(keep(mid.x, size.x, body.width()), keep(mid.y, size.y, body.height()));
        self.zoomed = (s > whole * 1.0001).then_some((s, mid));
    }
}

impl Viewer for QuickView {
    fn set(&mut self, path: Option<&Path>, repaint: &RepaintHandle) {
        if self.path.as_deref() == path {
            return;
        }
        self.path = path.map(Path::to_path_buf);
        self.img = None;
        self.err = None;
        self.loading = false;
        (self.zoomed, self.drag) = (None, None);
        let Some(p) = path else { return };
        self.loading = true;
        let job = (p.to_path_buf(), self.tx.clone(), repaint.clone());
        let _ = worker().lock().unwrap_or_else(|e| e.into_inner()).send(job);
    }

    fn ui(&mut self, ui: &mut Ui) {
        // Keep only the result for the file still shown.
        while let Ok((p, res)) = self.rx.try_recv() {
            if Some(&p) != self.path.as_ref() {
                continue;
            }
            self.loading = false;
            match res {
                Ok((img, orig)) => {
                    self.size = orig;
                    self.img = Some(Arc::new(img));
                }
                Err(e) => self.err = Some(e),
            }
        }
        let (c, lay) = (sc_api::palette(), sc_api::layout());
        let full = ui.available_rect();
        ui.allocate(full.size());
        let row = lay.row_height;
        // No title row: the file is the one under the cursor in the other panel.
        let status = Rect::from_min_max(pos(full.min.x, full.max.y - row), full.max);
        let body = Rect::from_min_max(full.min, pos(full.max.x, status.min.y)).shrink(6.0);

        let resp = ui.interact(body, ui.make_id("image"), Sense::CLICK_AND_DRAG);
        let p = ui.painter().with_clip(full);
        p.rect(full, lay.radius, c.panel);
        p.hline(full.left(), full.right(), status.top(), 1.0, c.cursor_inactive);
        if let Some(img) = self.img.clone() {
            let size = vec2(img.w as f32, img.h as f32);
            let whole = (body.width() / size.x).min(body.height() / size.y).min(1.0);
            self.steer(ui.input(), resp.hovered, body, size, whole);
            let (s, mid) = self.zoomed.unwrap_or((whole, pos(size.x * 0.5, size.y * 0.5)));
            // From a whole pixel, so that 1:1 is not blurred.
            let px = |v: f32| (v * ui.scale()).round() / ui.scale();
            let min = pos(px(body.center().x - mid.x * s), px(body.center().y - mid.y * s));
            p.with_clip(body).image(Rect::from_min_size(min, size * s), &img, 255);
            // Of the file's own pixels: a huge image is kept smaller.
            let percent = s * size.x / self.size[0] as f32 * 100.0;
            text_left(&p, status.left() + 8.0, status.center().y, &format!("{} × {}  •  {percent:.0}%", self.size[0], self.size[1]), c.text_dim);
        } else {
            match &self.err {
                Some(e) => text_center(&p, body.center(), e, c.error),
                None if self.loading => text_center(&p, body.center(), "…", c.text_dim),
                None => {}
            }
        }
    }
}

fn load(path: &Path) -> Result<Picture, String> {
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_FILE {
        return Err(tr("image_too_large").into());
    }
    let d = std::fs::read(path).map_err(|e| e.to_string())?;
    let told = |e| match e {
        Error::TooLarge => tr("image_too_large").to_string(),
        e => e.to_string(),
    };
    let info = image::info(&d, Some(path)).map_err(told)?;
    let img = image::decode(&d, Some(path), &Limits { side: MAX_DIM, bytes: MAX_ALLOC }).map_err(told)?;
    Ok(img.upright(info.orientation))
}

fn decode(path: &Path) -> Result<(Image, [u32; 2]), String> {
    let img = load(path)?;
    let orig = [img.width(), img.height()];
    let img = if orig[0] > MAX_SIDE || orig[1] > MAX_SIDE { img.fitted(MAX_SIDE, MAX_SIDE, Filter::Triangle) } else { img };
    let rgba = img.to_rgba();
    Ok((Image::from_rgba(rgba.width() as usize, rgba.height() as usize, rgba.data()), orig))
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::testing::Harness;

    struct A(QuickView);

    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }

    /// A view of a `w` × `h` picture, decoded.
    fn view(w: u32, h: u32) -> Harness<A> {
        sc_net::testing::host();
        let file = std::env::temp_dir().join(format!("sc_imgview_{}_{w}x{h}.png", std::process::id()));
        std::fs::write(&file, image::png::encode(&Picture::from_fn(w, h, |x, y| [(x * 255 / w) as u8, (y * 255 / h) as u8, 90]), 1)).unwrap();
        let mut v = QuickView::new();
        v.set(Some(&file), &RepaintHandle::headless());
        let mut hs = Harness::new(A(v), (640.0, 420.0));
        let t = std::time::Instant::now();
        while hs.app.0.img.is_none() {
            assert!(t.elapsed().as_secs() < 20 && hs.app.0.err.is_none(), "{:?}", hs.app.0.err);
            std::thread::sleep(std::time::Duration::from_millis(5));
            hs.step();
        }
        std::fs::remove_file(&file).unwrap();
        hs
    }

    fn says(h: &Harness<A>, s: &str) -> bool {
        h.texts().iter().any(|t| t.ends_with(s))
    }

    /// Cameras only note how the picture has to be turned.
    #[test]
    fn it_stands_upright() {
        let file = std::env::temp_dir().join(format!("sc_imgview_{}_turned.jpg", std::process::id()));
        let d = image::jpeg::encode(&Picture::from_fn(80, 40, |x, _| [if x < 40 { 250 } else { 5 }]), 90);
        let exif = b"\xff\xd8\xff\xe1\0\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        std::fs::write(&file, [exif, &d[2..]].concat()).unwrap();
        let p = load(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!((p.width(), p.height()), (40, 80));
        assert!(p.get::<1>(20, 5)[0] > 200 && p.get::<1>(20, 75)[0] < 50);
    }

    /// It starts whole and at most 1:1; the wheel zooms at the pointer, dragging moves the
    /// picture up to its edge, a double click goes to 1:1 and back.
    #[test]
    fn zoom_and_pan() {
        let mut h = view(200, 100);
        assert!(says(&h, "•  100%"), "{:?}", h.texts());
        let mut h2 = view(2000, 1000);
        h2.step();
        assert!(h2.app.0.zoomed.is_none() && !says(&h2, "•  100%"));

        // Nothing to move while all of it shows, and no smaller than that.
        let (c, at) = (pos(300.0, 200.0), pos(420.0, 130.0));
        h2.drag(c, at);
        h2.move_to(at);
        h2.scroll(-120.0);
        assert!(h2.app.0.zoomed.is_none());

        h2.scroll(240.0);
        let (s, mid) = h2.app.0.zoomed.unwrap();
        // One more notch: the pixel under the pointer is the same.
        h2.scroll(60.0);
        let (s2, mid2) = h2.app.0.zoomed.unwrap();
        assert!((s2 / s - 0.18f32.exp()).abs() < 1e-3);
        let body = pos(320.0, 199.0);
        let pixel = |s: f32, m: Pos| (m.x + (at.x - body.x) / s, m.y + (at.y - body.y) / s);
        let (a, b) = (pixel(s, mid), pixel(s2, mid2));
        assert!((a.0 - b.0).abs() < 2.0 && (a.1 - b.1).abs() < 2.0, "{a:?} {b:?}");

        h2.drag(c, pos(c.x - 50.0, c.y - 20.0));
        let (_, moved) = h2.app.0.zoomed.unwrap();
        assert!((moved.x - mid2.x - 50.0 / s2).abs() < 0.1 && (moved.y - mid2.y - 20.0 / s2).abs() < 0.1, "{mid2:?} {moved:?}");
        for _ in 0..40 {
            h2.drag(c, pos(c.x + 250.0, c.y + 150.0));
        }
        let (_, edge) = h2.app.0.zoomed.unwrap();
        assert!(edge.x > 0.0 && edge.x * s2 < 330.0 && edge.y * s2 < 220.0, "stops at the corner: {edge:?}");

        h2.double_click(c);
        assert!(h2.app.0.zoomed.is_none());
        h2.double_click(c);
        assert!(says(&h2, "•  100%"), "{:?}", h2.texts());

        // A small one can be enlarged, and another file starts whole.
        h.move_to(c);
        h.scroll(100_000.0);
        assert_eq!(h.app.0.zoomed.unwrap().0, CLOSEST);
        h.app.0.set(None, &RepaintHandle::headless());
        assert!(h.app.0.zoomed.is_none());
    }

    /// `SC_PICS=<dir> cargo test -p ext_image_viewer pictures -- --ignored`.
    #[test]
    #[ignore]
    fn pictures() {
        let Some(dir) = std::env::var_os("SC_PICS").map(PathBuf::from) else { return };
        let mut h = view(2000, 1000);
        h.save_png(&dir.join("iv_whole.png"));
        h.move_to(pos(420.0, 130.0));
        h.scroll(600.0);
        h.save_png(&dir.join("iv_zoomed.png"));
    }

    /// A PNG whose header claims 60000 x 60000 (14 GB of pixels) is refused
    /// before anything is allocated; junk with an image name is just an error.
    #[test]
    fn hostile_files() {
        sc_net::testing::host();
        let dir = std::env::temp_dir().join(format!("sc_imgtest_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&60000u32.to_be_bytes());
        png.extend_from_slice(&60000u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        let crc = {
            // CRC-32 of "IHDR" + data, as PNG wants it.
            let mut c = 0xffff_ffffu32;
            for b in &png[12..] {
                c ^= *b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            !c
        };
        png.extend_from_slice(&crc.to_be_bytes());
        let big = dir.join("big.png");
        std::fs::write(&big, &png).unwrap();
        assert_eq!(decode(&big).err().as_deref(), Some(tr("image_too_large")));
        let junk = dir.join("junk.jpg");
        std::fs::write(&junk, b"\xff\xd8\xff\xe0 not really a jpeg").unwrap();
        assert!(decode(&junk).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
