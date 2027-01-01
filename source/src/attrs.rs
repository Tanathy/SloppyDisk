//! Attributes and dates of files: what the dialog asks, and the job that sets it.

use crate::ops::Progress;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::SystemTime;

#[cfg_attr(windows, path = "attrs_windows.rs")]
#[cfg_attr(not(windows), path = "attrs_linux.rs")]
mod sys;
pub use sys::{label, mark_hidden, BITS};

#[derive(Clone, Default)]
pub struct Form {
    pub sources: Vec<PathBuf>,
    /// For each of `BITS`; None: stays as it is.
    pub bits: Vec<Option<bool>>,
    pub date: String,
    pub deep: bool,
}

impl Form {
    pub fn new(sources: Vec<PathBuf>) -> Form {
        Form { sources, bits: vec![None; BITS.len()], ..Form::default() }
    }

    /// The date typed: None while it is not one.
    fn when(&self) -> Option<Option<SystemTime>> {
        if self.date.trim().is_empty() { Some(None) } else { parse_time(&self.date).map(Some) }
    }

    pub fn ready(&self) -> bool {
        self.when().is_some_and(|w| w.is_some()) || self.when().is_some() && self.bits.iter().any(Option::is_some)
    }

    pub fn job(self) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
        let of = |on: bool| self.bits.iter().zip(BITS).filter(|(b, _)| **b == Some(on)).map(|(_, b)| b.1).sum::<u32>();
        let (on, off, when) = (of(true), of(false), self.when().flatten());
        move |p| {
            p.total.store(self.sources.iter().map(|s| if self.deep { crate::ops::count(s) } else { 1 }).sum::<u64>().max(1), Ordering::Relaxed);
            for s in &self.sources {
                change(s, s, (on, off, when), self.deep, p)?;
            }
            Ok(())
        }
    }
}

pub fn now() -> String {
    show_time(SystemTime::now())
}

pub fn show_time(t: SystemTime) -> String {
    sc_base::time::Local::at(t).format("%Y-%m-%d %H:%M:%S")
}

/// "2026-12-29 8:05:30"; the time or its end may be missing.
pub fn parse_time(s: &str) -> Option<SystemTime> {
    let (day, time) = s.trim().split_once([' ', 'T']).unwrap_or((s.trim(), ""));
    let (y, m, d) = sc_base::time::parse_date(day)?;
    let mut hms = [0; 3];
    let parts: Vec<&str> = time.trim().split(':').filter(|_| !time.trim().is_empty()).collect();
    if parts.len() > 3 {
        return None;
    }
    for (v, t) in hms.iter_mut().zip(parts) {
        *v = t.parse().ok()?;
    }
    sc_base::time::Local::when(y, m, d, hms[0], hms[1], hms[2])
}

fn change(path: &Path, root: &Path, what: (u32, u32, Option<SystemTime>), deep: bool, p: &Progress) -> io::Result<()> {
    crate::ops::cancelled(p)?;
    crate::ops::set_current(p, path);
    let (on, off, when) = what;
    let failed = |e: io::Error| p.engine.problem(path, root, e.to_string());
    let md = match fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(e) => {
            failed(e);
            return Ok(());
        }
    };
    // A link's target lies elsewhere: it is not what was chosen.
    if !md.file_type().is_symlink() {
        // A folder gets new rights before its content is read, and loses them after.
        let inside = deep && md.is_dir();
        let mut r = sys::set(path, &md, on, if inside { 0 } else { off });
        if inside {
            match fs::read_dir(path) {
                Ok(rd) => {
                    for e in rd.flatten() {
                        change(&e.path(), root, what, deep, p)?;
                    }
                }
                Err(e) => r = r.and(Err(e)),
            }
            r = r.and_then(|()| fs::symlink_metadata(path)).and_then(|md| sys::set(path, &md, 0, off));
        }
        if let (Ok(()), Some(t)) = (&r, when) {
            r = sys::set_time(path, t);
        }
        if let Err(e) = r {
            failed(e);
        }
    }
    p.done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_read() {
        let t = parse_time("2024-02-29 08:05:30").unwrap();
        assert_eq!(show_time(t), "2024-02-29 08:05:30");
        assert_eq!(show_time(parse_time(" 2024-02-29 8:05 ").unwrap()), "2024-02-29 08:05:00");
        assert_eq!(show_time(parse_time("2024-02-29").unwrap()), "2024-02-29 00:00:00");
        for bad in ["2023-02-29", "2024-1", "x", "2024-02-29 25:00", "2024-02-29 1:2:3:4", "2024-02-29 a"] {
            assert!(parse_time(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_tree_is_changed() {
        let top = std::env::temp_dir().join(format!("sc_attrs_{}", std::process::id()));
        fs::create_dir_all(top.join("sub")).unwrap();
        for f in ["a", "sub/b"] {
            fs::write(top.join(f), "x").unwrap();
        }
        // The first bit that takes writing away, and that it can be given back.
        let (bit, lock) = if cfg!(windows) { (1, true) } else { (1, false) };
        let writable = |f: &str| !fs::metadata(top.join(f)).unwrap().permissions().readonly();
        let run = |on: bool, deep: bool| {
            let mut f = Form::new(vec![top.clone()]);
            f.bits[bit] = Some(on);
            f.date = "2001-02-03 04:05:06".into();
            f.deep = deep;
            assert!(f.ready());
            let p = Progress::default();
            f.job()(&p).unwrap();
            assert!(p.engine.report.lock().unwrap().is_empty(), "{:?}", p.engine.report.lock().unwrap());
            (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed))
        };
        assert_eq!(run(lock, true), (4, 4));
        assert!(!writable("a") && !writable("sub/b"));
        let when = parse_time("2001-02-03 04:05:06").unwrap();
        assert!(["a", "sub/b", "sub", ""].iter().all(|f| fs::metadata(top.join(f)).unwrap().modified().unwrap() == when));
        assert_eq!(run(!lock, false), (1, 1));
        assert!(!writable("a"), "not without the subfolders");
        run(!lock, true);
        assert!(writable("a") && writable("sub/b"));
        fs::remove_dir_all(top).unwrap();
        let mut f = Form::new(Vec::new());
        assert!(!f.ready());
        (f.bits[0], f.date) = (Some(true), "nonsense".into());
        assert!(!f.ready());
    }
}
