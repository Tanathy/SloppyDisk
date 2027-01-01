//! Tells when something in a folder changes, so that the panel showing it rereads it.
//! Disks that stay in the machine report by themselves; the others (sticks, external
//! disks, the network) would be held by that, so their listing is compared now and then,
//! only while the window is the active one.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
#[path = "watch_windows.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "watch_linux.rs"]
mod imp;

const COMPARE_EVERY: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 3 });
/// The first change is told after this long; a folder written all the time at most
/// every `SLOWEST`.
const SETTLE: Duration = Duration::from_millis(200);
const SLOWEST: Duration = Duration::from_secs(2);

/// Is the window active; the threads that compare wait on it.
static ACTIVE: (Mutex<bool>, Condvar) = (Mutex::new(true), Condvar::new());

#[cfg_attr(test, allow(dead_code))]
pub fn set_active(on: bool) {
    let mut a = ACTIVE.0.lock().unwrap_or_else(|e| e.into_inner());
    if *a != on {
        *a = on;
        ACTIVE.1.notify_all();
    }
}

/// How a system watch ended.
enum End {
    Stopped,
    /// The folder cannot be opened any more.
    Gone,
    /// This file system does not report.
    Unable,
}

pub struct Watch {
    pub dir: PathBuf,
    changed: Arc<AtomicBool>,
    stop: Arc<Stop>,
}

struct Stop {
    flag: AtomicBool,
    event: imp::Event,
}

impl Stop {
    fn is_set(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

impl Watch {
    /// `wake` is called from a thread after each change.
    pub fn new(dir: &Path, wake: impl Fn() + Send + 'static) -> Option<Watch> {
        let w = Watch { dir: dir.into(), changed: Default::default(), stop: Arc::new(Stop { flag: AtomicBool::new(false), event: imp::Event::new()? }) };
        let (dir, changed, stop) = (w.dir.clone(), w.changed.clone(), w.stop.clone());
        std::thread::spawn(move || {
            let tell = || {
                changed.store(true, Ordering::Relaxed);
                wake();
            };
            let end = if crate::volume::of(&dir).is_some_and(|v| imp::reports(v.kind)) { imp::run(&dir, &stop, &tell) } else { End::Unable };
            match end {
                End::Stopped => {}
                End::Gone => tell(),
                End::Unable => compare(&dir, &stop, &tell),
            }
        });
        Some(w)
    }

    /// Something changed since the last call.
    pub fn take(&self) -> bool {
        self.changed.swap(false, Ordering::Relaxed)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.flag.store(true, Ordering::Relaxed);
        self.stop.event.set();
        // Under the lock: a thread about to wait has either seen the flag or gets this.
        let _a = ACTIVE.0.lock().unwrap_or_else(|e| e.into_inner());
        ACTIVE.1.notify_all();
    }
}

/// The pause before a change is told; `last`: the change before it and its pause.
fn pause(last: &mut Option<(Instant, Duration)>) -> Duration {
    let p = match last {
        Some((t, p)) if t.elapsed() < SLOWEST * 2 => (*p * 2).min(SLOWEST),
        _ => SETTLE,
    };
    *last = Some((Instant::now(), p));
    p
}

fn compare(dir: &Path, stop: &Stop, tell: &dyn Fn()) {
    let look = || {
        let mut all: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().map(|e| (e.file_name(), e.metadata().ok().map(|m| (m.len(), m.modified().ok())))).collect();
        all.sort();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        all.hash(&mut h);
        Some(h.finish())
    };
    let t = Instant::now();
    let Some(mut was) = look() else { return };
    let mut took = t.elapsed();
    loop {
        let wait = COMPARE_EVERY.max(took * 20).max(Duration::from_millis(50));
        let mut active = ACTIVE.0.lock().unwrap_or_else(|e| e.into_inner());
        // Coming back to the window looks at once; away from it nothing is read.
        if *active {
            active = ACTIVE.1.wait_timeout_while(active, wait, |a| *a && !stop.is_set()).unwrap_or_else(|e| e.into_inner()).0;
        }
        active = ACTIVE.1.wait_while(active, |a| !*a && !stop.is_set()).unwrap_or_else(|e| e.into_inner());
        drop(active);
        if stop.is_set() {
            return;
        }
        let t = Instant::now();
        let now = look();
        took = t.elapsed();
        match now {
            None => return tell(),
            Some(n) if n != was => {
                was = n;
                tell();
            }
            Some(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_watch_{name}_{}", std::process::id())).join("in").join("here");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn told(w: &Watch, ms: u64) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(ms) {
            if w.take() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// Long enough for the threads to be listening.
    fn ready() {
        std::thread::sleep(Duration::from_millis(400));
    }

    #[test]
    fn every_change_is_told_and_nothing_else() {
        let d = folder("all");
        // Both panels on one folder: one must not wake the other.
        let (a, b) = (Watch::new(&d, || {}).unwrap(), Watch::new(&d, || {}).unwrap());
        ready();
        std::fs::read_dir(&d).unwrap().count();
        assert!(!told(&a, 900) && !told(&b, 1), "nothing happened");
        for (what, step) in [
            ("new", Box::new(|| std::fs::write(d.join("x"), "1").unwrap()) as Box<dyn Fn()>),
            ("longer", Box::new(|| std::fs::write(d.join("x"), "12345").unwrap())),
            ("renamed", Box::new(|| std::fs::rename(d.join("x"), d.join("y")).unwrap())),
            ("deleted", Box::new(|| std::fs::remove_file(d.join("y")).unwrap())),
        ] {
            step();
            assert!(told(&a, 6000) && told(&b, 6000), "{what}");
            // Until the last of its changes is told.
            while told(&a, 2500) {}
            b.take();
        }
        assert!(!told(&b, 300), "quiet again");
        drop((a, b));
        let _ = std::fs::remove_dir_all(d.ancestors().nth(2).unwrap());
    }

    /// The folder, and one above it, can be renamed and deleted by anyone.
    #[test]
    fn nothing_is_held() {
        let d = folder("held");
        let base = d.ancestors().nth(2).unwrap().to_path_buf();
        let w = Watch::new(&d, || {}).unwrap();
        ready();
        std::fs::rename(base.join("in"), base.join("out")).expect("a folder above is free");
        assert!(told(&w, 6000), "it is gone from here");
        let d = base.join("out").join("here");
        let w = Watch::new(&d, || {}).unwrap();
        ready();
        std::fs::remove_dir(&d).expect("the folder is free");
        assert!(told(&w, 6000) && !d.exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn listings_are_compared() {
        let d = folder("compared");
        let (stop, n) = (Arc::new(Stop { flag: AtomicBool::new(false), event: imp::Event::new().unwrap() }), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let (s, m, dir) = (stop.clone(), n.clone(), d.clone());
        let t = std::thread::spawn(move || {
            compare(&dir, &s, &|| {
                m.fetch_add(1, Ordering::Relaxed);
            })
        });
        ready();
        assert_eq!(n.load(Ordering::Relaxed), 0);
        std::fs::write(d.join("x"), "1").unwrap();
        assert!((0..600).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            n.load(Ordering::Relaxed) > 0
        }));
        std::fs::remove_dir_all(d.ancestors().nth(2).unwrap()).unwrap();
        t.join().unwrap();
    }

    #[test]
    fn busy_folders_are_told_less_often() {
        let mut last = None;
        let all: Vec<u128> = (0..6).map(|_| pause(&mut last).as_millis()).collect();
        assert_eq!(all, [200, 400, 800, 1600, 2000, 2000]);
        last = Some((Instant::now() - Duration::from_secs(10), SLOWEST));
        assert_eq!(pause(&mut last), SETTLE);
    }
}
