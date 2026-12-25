//! Drives, named by their root (`C:\` or a mount point), and their health without blocking
//! the UI: the list needs no IO on the drives, each is probed on a thread of its own. A
//! probe still running after `SLOW_AFTER` marks the drive slow, a failed one dead;
//! navigation never waits for it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SLOW_AFTER: Duration = Duration::from_secs(15);
/// A finished probe is trusted this long; a new one runs when the drive bar asks after it.
const FRESH: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Ok,
    Slow,
    Dead,
}

struct Probe {
    started: Instant,
    /// None while running; Some(ok) when finished.
    result: Option<bool>,
    finished: Instant,
}

static PROBES: Mutex<BTreeMap<PathBuf, Probe>> = Mutex::new(BTreeMap::new());

#[cfg(windows)]
#[path = "drives_windows.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "drives_linux.rs"]
mod imp;

pub use imp::{no_medium, root_of, roots, watch};
#[cfg(not(windows))]
pub use imp::{mount_of, Mount};
#[cfg(all(test, not(windows)))]
pub use imp::mounts;

/// The drive's state; starts a probe when none is fresh. `wake` runs when the state
/// may have changed (the probe finished, or it just became slow).
pub fn state_or_probe(root: &Path, wake: impl Fn() + Send + Clone + 'static) -> State {
    let mut g = PROBES.lock().unwrap_or_else(|e| e.into_inner());
    let stale = g.get(root).is_none_or(|p| p.result.is_some() && p.finished.elapsed() > FRESH);
    if stale {
        g.insert(root.into(), Probe { started: Instant::now(), result: None, finished: Instant::now() });
        let (w, at) = (wake.clone(), root.to_path_buf());
        std::thread::spawn(move || {
            report(&at, imp::answers(&at));
            w();
        });
        // Wakes the idle UI once the probe would count as slow.
        let at = root.to_path_buf();
        std::thread::spawn(move || {
            std::thread::sleep(SLOW_AFTER + Duration::from_millis(50));
            if state(&at) == State::Slow {
                wake();
            }
        });
    }
    state_of(g.get(root))
}

fn state_of(p: Option<&Probe>) -> State {
    match p {
        Some(Probe { result: Some(false), .. }) => State::Dead,
        Some(Probe { result: None, started, .. }) if started.elapsed() >= SLOW_AFTER => State::Slow,
        _ => State::Ok,
    }
}

/// The last known state, without probing.
pub fn state(root: &Path) -> State {
    state_of(PROBES.lock().unwrap_or_else(|e| e.into_inner()).get(root))
}

/// A result seen elsewhere (a folder of the drive was read, or failed to be).
pub fn report(root: &Path, ok: bool) {
    let mut g = PROBES.lock().unwrap_or_else(|e| e.into_inner());
    let p = g.entry(root.into()).or_insert(Probe { started: Instant::now(), result: None, finished: Instant::now() });
    p.result = Some(ok);
    p.finished = Instant::now();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states() {
        assert_eq!(root_of(Path::new("net:")), None);
        let (x, y) = (Path::new("test-x"), Path::new("test-y"));
        report(y, false);
        assert_eq!(state(y), State::Dead);
        report(y, true);
        assert_eq!(state(y), State::Ok);
        PROBES.lock().unwrap().insert(x.into(), Probe { started: Instant::now() - SLOW_AFTER, result: None, finished: Instant::now() });
        assert_eq!(state(x), State::Slow);
    }
}
