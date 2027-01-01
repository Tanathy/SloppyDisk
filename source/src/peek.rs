//! Files inside archives for the quick view: the one under the cursor is extracted into a
//! temp folder of its own, on a thread that also removes it once the cursor is elsewhere.

use crate::archive;
use crate::panel::{ArcView, Entry};
use guirust::RepaintHandle;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

/// The cursor stays this long before anything is extracted: running through a list costs nothing.
const REST: Duration = Duration::from_millis(120);

/// Larger entries are not extracted just for a look.
const LARGEST: u64 = 512 << 20;

pub fn fits(size: u64) -> bool {
    size <= LARGEST
}

/// The same for files that are not known to be shown by anything.
const LARGEST_UNKNOWN: u64 = 32 << 20;

pub fn worth(size: u64) -> bool {
    size <= LARGEST_UNKNOWN
}

pub enum Found<'a> {
    File(&'a Path),
    Working,
    /// Too large, damaged, or locked with a password the panel does not have.
    Nothing,
}

#[derive(Default)]
struct Look {
    left: AtomicBool,
    total: AtomicU64,
    done: AtomicU64,
    /// Set at the end: whether the file is there.
    ready: OnceLock<bool>,
}

impl sc_api::JobProgress for Look {
    fn set_total(&self, n: u64) {
        self.total.store(n, Ordering::Relaxed);
    }
    fn advance(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }
    /// Also when there is more than was announced: a crafted archive must not fill the disk.
    fn cancelled(&self) -> bool {
        self.left.load(Ordering::Relaxed) || self.done.load(Ordering::Relaxed) > self.total.load(Ordering::Relaxed)
    }
    fn set_current(&self, _: &str) {}
}

struct Job {
    /// The archive's size and date.
    stamp: (u64, Option<SystemTime>),
    password: Option<String>,
    path: PathBuf,
    file: PathBuf,
    look: Arc<Look>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
pub struct Peek {
    now: Option<Job>,
    /// Threads still removing their files.
    leaving: Vec<JoinHandle<()>>,
}

impl Peek {
    /// The file to show for the entry `e` of the archive in a panel.
    pub fn at(&mut self, arc: &ArcView, e: &Entry, repaint: &RepaintHandle) -> Found<'_> {
        if !self.now.as_ref().is_some_and(|j| j.path == e.path && j.stamp == arc.stamp && j.password == arc.password) {
            self.leave();
            if !fits(e.size) {
                return Found::Nothing;
            }
            self.now = Some(start(arc, e, repaint.clone()));
        }
        match self.now.as_ref().map(|j| (j.look.ready.get(), &j.file)) {
            Some((None, _)) => Found::Working,
            Some((Some(true), file)) => Found::File(file),
            _ => Found::Nothing,
        }
    }

    /// The cursor is elsewhere: stops what runs, and the file goes.
    pub fn leave(&mut self) {
        self.leaving.retain(|t| !t.is_finished());
        if let Some(j) = self.now.take() {
            j.look.left.store(true, Ordering::Relaxed);
            j.thread.thread().unpark();
            self.leaving.push(j.thread);
        }
    }

    /// Leaves nothing behind when the app ends; the view must be gone by then.
    pub fn close(&mut self) {
        self.leave();
        for t in self.leaving.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
impl Peek {
    pub fn file(&self) -> Option<&Path> {
        self.now.as_ref().filter(|j| j.look.ready.get() == Some(&true)).map(|j| j.file.as_path())
    }

    pub fn file_to_be(&self) -> Option<PathBuf> {
        self.now.as_ref().map(|j| j.file.clone())
    }
}

fn root() -> PathBuf {
    crate::util::temp_root().join("peek")
}

fn start(arc: &ArcView, e: &Entry, repaint: RepaintHandle) -> Job {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = root().join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let look = Arc::new(Look::default());
    let file = dir.join(&e.name);
    let job = (arc.file.clone(), e.path.clone(), arc.password.clone(), file.clone(), look.clone());
    let thread = std::thread::spawn(move || {
        let (archive, path, password, file, look) = job;
        let gone = || look.left.load(Ordering::Relaxed);
        std::thread::park_timeout(REST);
        if gone() {
            return;
        }
        let res = make(&dir).and_then(|()| archive::extract_one(&archive, &path, &dir, password.as_deref(), &*look));
        let _ = look.ready.set(res.is_ok() && file.is_file());
        repaint.request();
        while !gone() {
            std::thread::park();
        }
        // The view may hold the file for a moment longer.
        for _ in 0..40 {
            match fs::remove_dir_all(&dir) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(50)),
                _ => return,
            }
        }
    });
    Job { stamp: arc.stamp, password: arc.password.clone(), path: e.path.clone(), file, look, thread }
}

fn make(dir: &Path) -> io::Result<()> {
    static SWEPT: Once = Once::new();
    SWEPT.call_once(sweep);
    fs::create_dir_all(dir)
}

/// Removes what a run that did not end properly left: its own number means an earlier
/// process, another's may still be in use on the same day.
fn sweep() {
    let own = format!("{}-", std::process::id());
    for e in fs::read_dir(root()).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d > Duration::from_secs(86_400)));
        if old || e.file_name().to_string_lossy().starts_with(&own) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}
