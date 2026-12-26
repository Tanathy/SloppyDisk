//! Goes through a folder on threads and counts its files by kind; nothing is opened but folders.

use guirust::RepaintHandle;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::kinds;

/// The cursor may run over many folders; one is read when it stays this long. A held key
/// repeats every 33 ms or slower, so stepping through a list reads nothing.
const SETTLE: Duration = Duration::from_millis(120);
/// Between two looks at what is counted so far.
const GROW: Duration = Duration::from_millis(100);
/// Folders waiting on the disk at a time.
const THREADS: usize = 4;
/// Finished counts kept.
const KEPT: usize = 16;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Totals {
    pub files: [u64; kinds::COUNT],
    pub bytes: [u64; kinds::COUNT],
    pub folders: u64,
    pub unreadable: u64,
}

impl Totals {
    fn add(&mut self, o: &Totals) {
        for i in 0..kinds::COUNT {
            self.files[i] += o.files[i];
            self.bytes[i] += o.bytes[i];
        }
        self.folders += o.folders;
        self.unreadable += o.unreadable;
    }
}

#[derive(Default)]
struct Queue {
    waiting: Vec<PathBuf>,
    /// Folders being read.
    busy: usize,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    queue: Mutex<Queue>,
    more: Condvar,
    ended: Condvar,
    totals: Mutex<Totals>,
    done: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The last finished counts, newest last: shown at once when the cursor comes back,
/// until the folder is counted again.
static LAST: Mutex<VecDeque<(PathBuf, Totals)>> = Mutex::new(VecDeque::new());

/// Counting of one folder; dropping it stops it.
pub struct Scan {
    shared: Arc<Shared>,
    before: Option<Totals>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        // Under the lock, so that no reader is just about to wait.
        let _q = lock(&self.shared.queue);
        self.shared.more.notify_all();
        self.shared.ended.notify_all();
    }
}

impl Scan {
    pub fn start(root: &Path, repaint: &RepaintHandle) -> Self {
        let shared = Arc::new(Shared::default());
        let before = lock(&LAST).iter().find(|l| l.0 == root).map(|l| l.1);
        let (s, root, rp) = (shared.clone(), root.to_path_buf(), repaint.clone());
        std::thread::spawn(move || {
            std::thread::sleep(SETTLE);
            if s.stop.load(Relaxed) {
                return;
            }
            count(&s, &root, &rp);
            if !s.stop.load(Relaxed) {
                let mut last = lock(&LAST);
                last.retain(|l| l.0 != root);
                last.push_back((root, *lock(&s.totals)));
                if last.len() > KEPT {
                    last.pop_front();
                }
                drop(last);
                s.done.store(true, Relaxed);
                rp.request();
            }
        });
        Scan { shared, before }
    }

    /// What is known so far, and whether that is all.
    pub fn totals(&self) -> (Totals, bool) {
        let done = self.shared.done.load(Relaxed);
        match self.before {
            Some(t) if !done => (t, false),
            _ => (*lock(&self.shared.totals), done),
        }
    }
}

/// Folders that are no files on a disk (Linux): sizes there mean nothing.
const SYSTEM: [&str; 4] = ["/proc", "/sys", "/dev", "/run"];

fn count(s: &Shared, root: &Path, rp: &RepaintHandle) {
    lock(&s.queue).waiting.push(root.to_path_buf());
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| read(s));
        }
        let (mut shown, mut q) = (Totals::default(), lock(&s.queue));
        while !(s.stop.load(Relaxed) || q.waiting.is_empty() && q.busy == 0) {
            q = s.ended.wait_timeout(q, GROW).unwrap_or_else(|e| e.into_inner()).0;
            let now = *lock(&s.totals);
            if now != shown {
                shown = now;
                rp.request();
            }
        }
    });
}

/// One reader: takes folders until none is left and none is being read.
fn read(s: &Shared) {
    let mut q = lock(&s.queue);
    loop {
        if s.stop.load(Relaxed) {
            return;
        }
        let Some(dir) = q.waiting.pop() else {
            if q.busy == 0 {
                s.more.notify_all();
                s.ended.notify_all();
                return;
            }
            q = s.more.wait(q).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        q.busy += 1;
        drop(q);
        let (t, inside) = folder(s, &dir);
        lock(&s.totals).add(&t);
        q = lock(&s.queue);
        q.busy -= 1;
        if inside.len() > 1 {
            s.more.notify_all();
        }
        q.waiting.extend(inside);
    }
}

/// The files of one folder, and its subfolders. Links are left out: what they show is elsewhere.
fn folder(s: &Shared, dir: &Path) -> (Totals, Vec<PathBuf>) {
    let (mut t, mut inside) = (Totals::default(), Vec::new());
    let Ok(entries) = std::fs::read_dir(dir) else {
        t.unreadable = 1;
        return (t, inside);
    };
    for e in entries {
        if s.stop.load(Relaxed) {
            break;
        }
        // The rest of the folder cannot be read.
        let Ok(e) = e else {
            t.unreadable = 1;
            break;
        };
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            t.folders += 1;
            let path = e.path();
            if cfg!(windows) || !SYSTEM.iter().any(|p| path == Path::new(p)) {
                inside.push(path);
            }
        } else {
            let k = kinds::of(&e.file_name());
            t.files[k] += 1;
            t.bytes[k] += e.metadata().map_or(0, |m| m.len());
        }
    }
    (t, inside)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::time::Instant;

    pub fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_overview_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    pub fn finish(s: &Scan) -> Totals {
        let from = Instant::now();
        while !s.totals().1 {
            assert!(from.elapsed() < Duration::from_secs(60), "does not end");
            std::thread::sleep(Duration::from_millis(2));
        }
        s.totals().0
    }

    fn link(to: &Path, at: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        // A junction needs no rights, a symbolic link does.
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).args([at, to]).output().unwrap().status.success());
    }

    #[test]
    fn counts_with_subfolders_and_without_links() {
        let d = dir("count");
        std::fs::create_dir_all(d.join("a/b/c")).unwrap();
        for (name, size) in [("x.txt", 10), ("a/y.TXT", 5), ("a/b/p.png", 7), ("a/b/c/main.rs", 3), ("a/b/c/noext", 2)] {
            std::fs::write(d.join(name), vec![0; size]).unwrap();
        }
        link(&d, &d.join("a").join("round"));
        let t = finish(&Scan::start(&d, &RepaintHandle::headless()));
        assert_eq!((t.files, t.bytes), ([0, 2, 1, 0, 0, 1, 0, 1], [0, 15, 7, 0, 0, 3, 0, 2]));
        assert_eq!((t.folders, t.unreadable), (3, 0));

        // Again: the earlier count is there at once, then the new one.
        std::fs::write(d.join("z.mp3"), b"1").unwrap();
        let again = Scan::start(&d, &RepaintHandle::headless());
        assert_eq!(again.totals(), (t, false));
        assert_eq!(finish(&again).files[4], 1);

        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(finish(&Scan::start(&d.join("gone"), &RepaintHandle::headless())), Totals { unreadable: 1, ..Default::default() });
    }

    /// Moving on ends it, whether it has begun or not.
    #[test]
    fn stops() {
        let d = dir("stop");
        for i in 0..300 {
            std::fs::create_dir_all(d.join(format!("{i}/s"))).unwrap();
        }
        for wait in [0, 122] {
            let s = Scan::start(&d, &RepaintHandle::headless());
            let shared = Arc::downgrade(&s.shared);
            std::thread::sleep(Duration::from_millis(wait));
            drop(s);
            let from = Instant::now();
            while shared.strong_count() > 0 {
                assert!(from.elapsed() < Duration::from_secs(5), "still runs");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// SC_DIR=<folder> cargo test --release real_folder -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_folder() {
        let from = Instant::now();
        let t = finish(&Scan::start(Path::new(&std::env::var("SC_DIR").unwrap()), &RepaintHandle::headless()));
        println!("{} ms, {t:?}", from.elapsed().as_millis());
    }
}
