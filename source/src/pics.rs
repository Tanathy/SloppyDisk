//! Pictures of one panel's files: thumbnails, and the icons programs carry. A few threads
//! make them, only those on the screen; what was scrolled past before its turn is left out.
//! A folder has its own queue, so a drive that hangs holds up nothing else.

use guirust::image::Image;
use guirust::RepaintHandle;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// Threads a panel: each may hold a whole decoded photo.
const THREADS: usize = 4;
/// Pictures kept in memory; the others come back from the icon cache.
const KEEP: usize = 600;
/// Largest side of a thumbnail.
pub const THUMB: u32 = 96;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Icon,
    Thumb,
}

type Make = fn(&Path, Kind) -> Option<Image>;

#[derive(Default)]
struct Work {
    wanted: VecDeque<(PathBuf, Kind)>,
    making: Vec<PathBuf>,
    made: Vec<(PathBuf, Option<Image>)>,
    threads: usize,
}

struct Slot {
    /// The last frame that showed it.
    seen: u64,
    /// None: the file has no picture.
    img: Option<Arc<Image>>,
}

pub struct Pics {
    make: Make,
    work: Arc<Mutex<Work>>,
    have: HashMap<PathBuf, Slot>,
    /// Asked for in this frame and not there yet, top to bottom.
    missing: VecDeque<(PathBuf, Kind)>,
    /// Something is queued.
    queued: bool,
    frame: u64,
}

impl Default for Pics {
    fn default() -> Self {
        Pics::new(make)
    }
}

fn lock(w: &Mutex<Work>) -> MutexGuard<'_, Work> {
    w.lock().unwrap_or_else(|e| e.into_inner())
}

impl Pics {
    fn new(make: Make) -> Self {
        Pics { make, work: Default::default(), have: Default::default(), missing: Default::default(), queued: false, frame: 0 }
    }

    /// Before the list is drawn: takes over what was made.
    pub fn begin(&mut self) {
        self.frame += 1;
        self.missing.clear();
        for (path, img) in std::mem::take(&mut lock(&self.work).made) {
            self.have.insert(path, Slot { seen: self.frame, img: img.map(Arc::new) });
        }
    }

    /// The picture of a file on the screen; None: it has none, or not yet.
    pub fn get(&mut self, path: &Path, kind: Kind) -> Option<Arc<Image>> {
        if let Some(s) = self.have.get_mut(path) {
            s.seen = self.frame;
            return s.img.clone();
        }
        self.missing.push_back((path.to_path_buf(), kind));
        None
    }

    /// After the list is drawn: what it missed replaces what was still queued.
    pub fn end(&mut self, repaint: &RepaintHandle) {
        self.forget();
        if self.missing.is_empty() && !self.queued {
            return;
        }
        let mut w = lock(&self.work);
        let mut want = std::mem::take(&mut self.missing);
        want.retain(|(p, _)| !w.making.contains(p) && !w.made.iter().any(|m| m.0 == *p));
        self.queued = !want.is_empty();
        let start = THREADS.saturating_sub(w.threads).min(want.len());
        w.wanted = want;
        w.threads += start;
        drop(w);
        for _ in 0..start {
            let (work, make, repaint) = (self.work.clone(), self.make, repaint.clone());
            std::thread::spawn(move || run(&work, make, &repaint));
        }
    }

    /// Another folder is shown.
    pub fn clear(&mut self) {
        lock(&self.work).wanted.clear();
        *self = Pics::new(self.make);
    }

    /// Over the limit, the pictures not seen for the longest time go; never one on the screen.
    fn forget(&mut self) {
        if self.have.len() <= KEEP {
            return;
        }
        let mut seen: Vec<u64> = self.have.values().filter(|s| s.img.is_some()).map(|s| s.seen).collect();
        if seen.len() <= KEEP {
            return;
        }
        seen.sort_unstable();
        let oldest = seen[seen.len() - KEEP * 3 / 4].min(self.frame);
        self.have.retain(|_, s| s.img.is_none() || s.seen >= oldest);
    }
}

/// A thread: makes what is wanted until nothing is.
fn run(work: &Mutex<Work>, make: Make, repaint: &RepaintHandle) {
    loop {
        let (path, kind) = {
            let mut w = lock(work);
            let Some(next) = w.wanted.pop_front() else {
                w.threads -= 1;
                return;
            };
            w.making.push(next.0.clone());
            next
        };
        // A decoder that panics costs its picture, not the thread's place.
        let img = std::panic::catch_unwind(|| make(&path, kind)).unwrap_or(None);
        let shows = img.is_some();
        let mut w = lock(work);
        w.making.retain(|p| *p != path);
        w.made.push((path, img));
        drop(w);
        if shows {
            repaint.request();
        }
    }
}

/// From the icon cache, else from the file itself.
fn make(path: &Path, kind: Kind) -> Option<Image> {
    use crate::iconcache::{self, Pic};
    let pic = match kind {
        Kind::Icon => iconcache::get_or(iconcache::Kind::Icon, path, || iconcache::extract_icon(path)),
        Kind::Thumb => iconcache::get_or(iconcache::Kind::Thumb, path, || {
            let (rgba, w, h) = crate::plugin::thumbnail(path, THUMB)?;
            Some(Pic { w: w as usize, h: h as usize, rgba })
        }),
    }?;
    Some(Image::from_rgba(pic.w, pic.h, &pic.rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::{Duration, Instant};

    fn dot() -> Option<Image> {
        Some(Image::from_rgba(1, 1, &[9; 4]))
    }

    fn name(i: usize) -> PathBuf {
        format!("{i}").into()
    }

    /// One frame that shows the files in `rows`; the number of pictures there.
    fn frame(p: &mut Pics, rows: std::ops::Range<usize>) -> usize {
        p.begin();
        let n = rows.filter(|&i| p.get(&name(i), Kind::Thumb).is_some()).count();
        p.end(&RepaintHandle::headless());
        n
    }

    fn until(mut done: impl FnMut() -> bool) {
        let t = Instant::now();
        while !done() {
            assert!(t.elapsed() < Duration::from_secs(20), "too long");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_few_at_a_time_and_only_what_is_on_the_screen() {
        static NOW: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        static MADE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        static OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let mut p = Pics::new(|path, _| {
            MOST.fetch_max(NOW.fetch_add(1, SeqCst) + 1, SeqCst);
            while !OPEN.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            MADE.lock().unwrap().push(path.into());
            NOW.fetch_sub(1, SeqCst);
            dot()
        });
        // Paged on before the first ones are ready.
        for page in 0..10 {
            frame(&mut p, page * 30..page * 30 + 30);
            until(|| NOW.load(SeqCst) == THREADS);
        }
        OPEN.store(true, SeqCst);
        until(|| frame(&mut p, 270..300) == 30);
        // The first ones may still be on their way.
        until(|| NOW.load(SeqCst) == 0);
        assert_eq!(MOST.load(SeqCst), THREADS);
        let made = MADE.lock().unwrap();
        assert_eq!(made.len(), THREADS + 30, "the first ones and the last page, each once");
    }

    #[test]
    fn memory_keeps_what_was_seen_last() {
        let mut p = Pics::new(|_, _| dot());
        for page in 0..60 {
            until(|| frame(&mut p, page * 30..page * 30 + 30) == 30);
            assert!(p.have.len() <= KEEP + 30);
        }
        assert_eq!(frame(&mut p, 1770..1800), 30, "the page on the screen stays");
        assert_eq!(frame(&mut p, 0..30), 0, "the first one is gone");
        until(|| frame(&mut p, 0..30) == 30);
    }

    /// No picture, or a decoder that panics: asked once, and the others still get their turn.
    #[test]
    fn a_failure_is_not_tried_again() {
        static TRIED: AtomicUsize = AtomicUsize::new(0);
        let mut p = Pics::new(|path, _| {
            let i: usize = path.to_str()?.parse().ok()?;
            TRIED.fetch_add(1, SeqCst);
            assert!(i % 3 != 1, "expected by the test");
            if i.is_multiple_of(3) { dot() } else { None }
        });
        until(|| frame(&mut p, 0..60) == 20 && TRIED.load(SeqCst) == 60);
        until(|| {
            frame(&mut p, 0..60);
            p.have.len() == 60
        });
        assert_eq!(TRIED.load(SeqCst), 60);
        p.clear();
        assert_eq!(frame(&mut p, 0..60), 0, "another folder");
    }
}
