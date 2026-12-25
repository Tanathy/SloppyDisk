//! Native extension (sc_api): image quick view (Ctrl+Q, F3; Lister style). The other
//! panel's area shows the image under the cursor of the active panel. Decoding runs
//! on a worker thread; results for a file the cursor already left are dropped. No
//! frames are drawn while idle.

use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::image::Image;
use guirust::paint::Painter;
use guirust::text::Family;
use guirust::ui::Ui;
use guirust::RepaintHandle;
use sc_api::{tr, Plugin, Viewer};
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
        let t = std::panic::catch_unwind(|| load(file)).ok()?.ok()?.thumbnail(side, side).into_rgba8();
        let (w, h) = t.dimensions();
        Some((t.into_raw(), w, h))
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
    tx: Sender<Decoded>,
    rx: Receiver<Decoded>,
}

impl QuickView {
    fn new() -> Self {
        let (tx, rx) = channel();
        QuickView { path: None, img: None, size: [0, 0], err: None, loading: false, tx, rx }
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
        let p = ui.painter().with_clip(full);
        p.rect(full, lay.radius, c.panel);
        let row = lay.row_height;
        // No title row: the file is the one under the cursor in the other panel.
        let status = Rect::from_min_max(pos(full.min.x, full.max.y - row), full.max);
        let body = Rect::from_min_max(full.min, pos(full.max.x, status.min.y)).shrink(6.0);

        p.hline(full.left(), full.right(), status.top(), 1.0, c.cursor_inactive);
        if let Some(img) = &self.img {
            // Fit inside the area, never upscale past 1:1.
            let (w, h) = (img.w as f32, img.h as f32);
            let s = (body.width() / w).min(body.height() / h).min(1.0);
            let ir = Rect::from_center_size(body.center(), vec2(w * s, h * s));
            p.image(ir, img, 255);
            text_left(&p, status.left() + 8.0, status.center().y, &format!("{} × {}", self.size[0], self.size[1]), c.text_dim);
        } else {
            match &self.err {
                Some(e) => text_center(&p, body.center(), e, c.error),
                None if self.loading => text_center(&p, body.center(), "…", c.text_dim),
                None => {}
            }
        }
    }
}

fn load(path: &Path) -> Result<image::DynamicImage, String> {
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_FILE {
        return Err(tr("image_too_large").into());
    }
    let mut r = image::ImageReader::open(path).map_err(|e| e.to_string())?.with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIM);
    limits.max_image_height = Some(MAX_DIM);
    limits.max_alloc = Some(MAX_ALLOC);
    r.limits(limits);
    r.decode().map_err(|e| match e {
        image::ImageError::Limits(_) => tr("image_too_large").to_string(),
        e => e.to_string(),
    })
}

fn decode(path: &Path) -> Result<(Image, [u32; 2]), String> {
    let img = load(path)?;
    let orig = [img.width(), img.height()];
    let img = if orig[0] > MAX_SIDE || orig[1] > MAX_SIDE {
        img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok((Image::from_rgba(rgba.width() as usize, rgba.height() as usize, rgba.as_raw()), orig))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_host() {
        static HOST: sc_api::Host = sc_api::Host {
            tr: |k| k,
            palette: || unreachable!(),
            layout: || unreachable!(),
            fmt_size: |n| n.to_string(),
            notify: || {},
            request_repaint: || {},
            mapped_drives: Vec::new,
            trash: |_| Ok(()),
            config_file: |n| std::env::temp_dir().join(n),
            players: |_| Vec::new(),
        };
        sc_api::set_host(&HOST);
    }

    /// A PNG whose header claims 60000 x 60000 (14 GB of pixels) is refused
    /// before anything is allocated; junk with an image name is just an error.
    #[test]
    fn hostile_files() {
        test_host();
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
        assert_eq!(decode(&big).err().as_deref(), Some("image_too_large"));
        let junk = dir.join("junk.jpg");
        std::fs::write(&junk, b"\xff\xd8\xff\xe0 not really a jpeg").unwrap();
        assert!(decode(&junk).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
