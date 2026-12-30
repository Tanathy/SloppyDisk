//! Which programs hold a file or folder open, and closing them (/proc).

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// The start time tells a reused process id apart.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Process {
    pub pid: u32,
    start: u64,
}

fn process(pid: u32) -> Option<Process> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name in parentheses may hold anything; the start time is the 22nd field, the 20th after it.
    let start = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
    Some(Process { pid, start })
}

/// Processes with `path` open or as their current folder. Those of other users cannot be told.
pub fn holders(path: &Path) -> io::Result<Vec<u32>> {
    let want = std::fs::metadata(path).map(|m| (m.dev(), m.ino()))?;
    let is = |p: &Path| std::fs::metadata(p).is_ok_and(|m| (m.dev(), m.ino()) == want);
    let holds = |pid: u32| {
        let dir = Path::new("/proc").join(pid.to_string());
        is(&dir.join("cwd")) || std::fs::read_dir(dir.join("fd")).is_ok_and(|rd| rd.flatten().any(|e| is(&e.path())))
    };
    let ids = std::fs::read_dir("/proc")?.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
    Ok(ids.filter(|&pid| pid != std::process::id() && holds(pid)).collect())
}

pub fn programs(path: &Path, known: &[super::Program]) -> Vec<super::Program> {
    let mut out = Vec::new();
    for x in holders(path).unwrap_or_default().into_iter().filter_map(process) {
        let p = known.iter().find(|k| k.processes.contains(&x)).cloned().unwrap_or_else(|| {
            let dir = Path::new("/proc").join(x.pid.to_string());
            // SAFETY: no arguments, never fails.
            let own = std::fs::metadata(&dir).is_ok_and(|m| m.uid() == unsafe { sc_base::sys::geteuid() });
            super::Program { name: std::fs::read_to_string(dir.join("comm")).unwrap_or_default().trim().into(), closable: own, processes: Vec::new() }
        });
        super::merge(&mut out, vec![super::Program { processes: vec![x], ..p }]);
    }
    out
}

/// Asks the processes to end and waits for them; nothing is killed.
pub fn close(p: &super::Program) -> io::Result<()> {
    let alive = |x: &&Process| process(x.pid) == Some(**x) && !ended(x.pid);
    for x in p.processes.iter().filter(alive) {
        // SAFETY: a signal to a process whose start time was just checked.
        if unsafe { sc_base::sys::kill(x.pid as i32, sc_base::sys::SIGTERM) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let t = Instant::now();
    while p.processes.iter().any(|x| alive(&x)) {
        if t.elapsed() > Duration::from_secs(30) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Ended, but its parent has not asked for it yet: it holds nothing.
fn ended(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.rsplit_once(')').is_some_and(|(_, r)| r.trim_start().starts_with('Z')))
}
