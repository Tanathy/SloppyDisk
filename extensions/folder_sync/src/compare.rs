//! Two folder trees side by side: what differs, and what would make them the same.

use sc_base::mask::Mask;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

#[derive(Clone, PartialEq, Debug)]
pub struct Opts {
    pub mask: String,
    pub subfolders: bool,
    pub content: bool,
    pub ignore_date: bool,
    /// The right folder becomes what the left one is.
    pub mirror: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { mask: String::new(), subfolders: true, content: false, ignore_date: false, mirror: false }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Side {
    pub len: u64,
    pub time: Option<SystemTime>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Equal,
    LeftNewer,
    RightNewer,
    /// Not the same, and no date tells which one is newer.
    Differs,
    OnlyLeft,
    OnlyRight,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    None,
    ToRight,
    ToLeft,
    TrashLeft,
    TrashRight,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    /// Folder below the two roots; empty: in the roots themselves.
    pub dir: PathBuf,
    /// Its name on each side: on Windows they may differ in case.
    pub left: Option<(String, Side)>,
    pub right: Option<(String, Side)>,
    pub state: State,
    pub act: Act,
}

impl Item {
    pub fn suggested(&self, mirror: bool) -> Act {
        match self.state {
            State::Equal => Act::None,
            State::LeftNewer | State::OnlyLeft => Act::ToRight,
            State::RightNewer | State::Differs if mirror => Act::ToRight,
            State::OnlyRight if mirror => Act::TrashRight,
            State::RightNewer | State::OnlyRight => Act::ToLeft,
            State::Differs => Act::None,
        }
    }

    /// What can be done with it, in the order a click goes through.
    pub fn choices(&self) -> Vec<Act> {
        match (&self.left, &self.right) {
            (Some(_), Some(_)) => vec![Act::None, Act::ToRight, Act::ToLeft, Act::TrashRight, Act::TrashLeft],
            (Some(_), None) => vec![Act::None, Act::ToRight, Act::TrashLeft],
            _ => vec![Act::None, Act::ToLeft, Act::TrashRight],
        }
    }

    pub fn path(&self, root: &Path, left: bool) -> Option<PathBuf> {
        let side = if left { &self.left } else { &self.right };
        side.as_ref().map(|s| root.join(&self.dir).join(&s.0))
    }
}

#[derive(Default)]
pub struct Run {
    pub cancel: AtomicBool,
    pub files: AtomicU64,
    /// Bytes compared, of how many.
    pub read: AtomicU64,
    pub total: AtomicU64,
    pub found: Mutex<Option<Found>>,
}

#[derive(Default)]
pub struct Found {
    pub items: Vec<Item>,
    /// Folders only the right side has, the deepest first.
    pub right_dirs: Vec<PathBuf>,
    /// Not compared, and why.
    pub failed: Vec<(PathBuf, String)>,
}

/// Dates this close are the same: FAT keeps even seconds only.
const SAME: Duration = Duration::from_secs(2);

fn newer(a: Option<SystemTime>, b: Option<SystemTime>) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering::*;
    let (a, b) = (a?, b?);
    Some(match a.duration_since(b) {
        Ok(d) if d > SAME => Greater,
        Err(e) if e.duration() > SAME => Less,
        _ => Equal,
    })
}

fn by_date(l: &Side, r: &Side, o: &Opts) -> State {
    use std::cmp::Ordering::*;
    match newer(l.time, r.time).filter(|_| !o.ignore_date) {
        Some(Greater) => State::LeftNewer,
        Some(Less) => State::RightNewer,
        _ if l.len == r.len => State::Equal,
        _ => State::Differs,
    }
}

/// A folder's content by the names that are the same file here.
#[derive(Default)]
struct Listed {
    files: BTreeMap<String, (String, Side)>,
    dirs: BTreeMap<String, String>,
    links: BTreeSet<String>,
}

fn list(dir: &Path, mask: &Mask) -> io::Result<Listed> {
    let mut v = Listed::default();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        let low = name.to_lowercase();
        let key = if cfg!(windows) { low.clone() } else { name.clone() };
        let kind = e.file_type()?;
        if kind.is_symlink() {
            // It may lead out of the tree or back into it.
            v.links.insert(key);
        } else if kind.is_dir() {
            if !mask.excludes(&low) {
                v.dirs.insert(key, name);
            }
        } else if mask.matches(&low) {
            let md = e.metadata()?;
            v.files.insert(key, (name, Side { len: md.len(), time: md.modified().ok() }));
        }
    }
    Ok(v)
}

/// Fills `r.found` unless it is cancelled.
pub fn run(left: &Path, right: &Path, o: &Opts, r: &Run) {
    let (mask, mut f) = (Mask::new(&o.mask), Found::default());
    let mut todo = vec![(PathBuf::new(), true, true)];
    while let Some((dir, on_left, on_right)) = todo.pop() {
        if r.cancel.load(Relaxed) {
            return;
        }
        let of = |root: &Path, there: bool| if there { list(&root.join(&dir), &mask).map_err(|e| (root.join(&dir), e.to_string())) } else { Ok(Listed::default()) };
        let (mut a, mut b) = match (of(left, on_left), of(right, on_right)) {
            (Ok(a), Ok(b)) => (a, b),
            // What cannot be listed is not taken for empty: the other side would look like the only one.
            (a, b) => {
                f.failed.extend(a.err().into_iter().chain(b.err()));
                continue;
            }
        };
        if !on_left {
            f.right_dirs.push(right.join(&dir));
        }
        let odd = |k: &String| a.links.contains(k) || b.links.contains(k) || (a.files.contains_key(k) && b.dirs.contains_key(k)) || (a.dirs.contains_key(k) && b.files.contains_key(k));
        let odd: Vec<String> = a.files.keys().chain(a.dirs.keys()).chain(b.files.keys()).chain(b.dirs.keys()).filter(|k| odd(k)).cloned().collect();
        for k in odd {
            a.dirs.remove(&k);
            b.dirs.remove(&k);
            if let Some((name, _)) = a.files.remove(&k).or(b.files.remove(&k)) {
                f.failed.push((left.join(&dir).join(name), sc_api::tr("fs_other_kind").into()));
            }
        }
        let names: BTreeSet<String> = a.files.keys().chain(b.files.keys()).cloned().collect();
        for k in names {
            let (left, right) = (a.files.remove(&k), b.files.remove(&k));
            let state = match (&left, &right) {
                (Some(l), Some(r)) => by_date(&l.1, &r.1, o),
                (Some(_), None) => State::OnlyLeft,
                _ => State::OnlyRight,
            };
            f.items.push(Item { dir: dir.clone(), left, right, state, act: Act::None });
            r.files.fetch_add(1, Relaxed);
        }
        if o.subfolders {
            let names: BTreeMap<&String, &String> = a.dirs.iter().chain(&b.dirs).collect();
            todo.extend(names.into_iter().map(|(k, n)| (dir.join(n), a.dirs.contains_key(k), b.dirs.contains_key(k))));
        }
    }
    if o.content {
        contents(left, right, r, &mut f);
    }
    if r.cancel.load(Relaxed) {
        return;
    }
    f.items.sort_by_cached_key(|i| (i.dir.clone(), i.left.as_ref().or(i.right.as_ref()).map(|s| s.0.to_lowercase())));
    f.right_dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for i in &mut f.items {
        i.act = i.suggested(o.mirror);
    }
    *r.found.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

/// The same size says nothing of the content: reads both files.
fn contents(left: &Path, right: &Path, r: &Run, f: &mut Found) {
    let both = |i: &Item| matches!((&i.left, &i.right), (Some(l), Some(r)) if l.1.len == r.1.len);
    r.total.store(f.items.iter().filter(|i| both(i)).map(|i| i.left.as_ref().map_or(0, |l| l.1.len)).sum(), Relaxed);
    let mut lost = Vec::new();
    for (k, i) in f.items.iter_mut().enumerate().filter(|(_, i)| both(i)) {
        let (Some(a), Some(b)) = (i.path(left, true), i.path(right, false)) else { continue };
        match same(&a, &b, r) {
            Ok(true) => i.state = State::Equal,
            Ok(false) => i.state = if i.state == State::Equal { State::Differs } else { i.state },
            Err(_) if r.cancel.load(Relaxed) => return,
            Err(e) => {
                f.failed.push((a, e.to_string()));
                lost.push(k);
            }
        }
    }
    for k in lost.into_iter().rev() {
        f.items.remove(k);
    }
}

fn same(a: &Path, b: &Path, r: &Run) -> io::Result<bool> {
    const BLOCK: usize = 1 << 20;
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (mut x, mut y) = (Vec::with_capacity(BLOCK), Vec::with_capacity(BLOCK));
    loop {
        if r.cancel.load(Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        x.clear();
        y.clear();
        (&mut a).take(BLOCK as u64).read_to_end(&mut x)?;
        (&mut b).take(BLOCK as u64).read_to_end(&mut y)?;
        r.read.fetch_add(x.len() as u64, Relaxed);
        if x != y {
            return Ok(false);
        }
        if x.is_empty() {
            return Ok(true);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Two trees: (path, content, age in minutes), a path starting with `l/`, `r/` or `b/` (both).
    pub fn trees(name: &str, files: &[(&str, &str, u64)]) -> (PathBuf, PathBuf) {
        let top = std::env::temp_dir().join(format!("sc_sync_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let (l, r) = (top.join("l"), top.join("r"));
        fs::create_dir_all(&l).unwrap();
        fs::create_dir_all(&r).unwrap();
        for (path, text, age) in files {
            let (side, path) = path.split_once('/').unwrap();
            for root in [&l, &r] {
                if side == "b" || root.ends_with(side) {
                    let f = root.join(path);
                    fs::create_dir_all(f.parent().unwrap()).unwrap();
                    fs::write(&f, text).unwrap();
                    File::options().write(true).open(&f).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age * 60)).unwrap();
                }
            }
        }
        (l, r)
    }

    fn told(l: &Path, r: &Path, o: &Opts) -> (Vec<String>, Found) {
        sc_net::testing::host();
        let run_ = Run::default();
        run(l, r, o, &run_);
        let f = run_.found.into_inner().unwrap().unwrap();
        let sign = |a| match a {
            Act::None => "-",
            Act::ToRight => ">",
            Act::ToLeft => "<",
            Act::TrashLeft => "x<",
            Act::TrashRight => ">x",
        };
        let v = f.items.iter().map(|i| format!("{} {:?} {}", i.dir.join(&i.left.as_ref().or(i.right.as_ref()).unwrap().0).to_string_lossy().replace('\\', "/"), i.state, sign(i.act))).collect();
        (v, f)
    }

    const FILES: [(&str, &str, u64); 9] = [
        ("b/same.txt", "x", 9),
        ("l/left newer.txt", "xx", 1),
        ("r/left newer.txt", "x", 9),
        ("l/sub/old.txt", "x", 9),
        ("r/sub/old.txt", "x", 1),
        ("l/only/l.txt", "x", 1),
        ("r/gone/deep/r.txt", "x", 1),
        ("l/size.txt", "xx", 5),
        ("r/size.txt", "x", 5),
    ];

    #[test]
    fn dates_sizes_and_sides() {
        let (l, r) = trees("dates", &FILES);
        let (v, f) = told(&l, &r, &Opts::default());
        assert_eq!(v, ["left newer.txt LeftNewer >", "same.txt Equal -", "size.txt Differs -", "gone/deep/r.txt OnlyRight <", "only/l.txt OnlyLeft >", "sub/old.txt RightNewer <"]);
        assert_eq!(f.right_dirs, [r.join("gone").join("deep"), r.join("gone")]);
        let (v, _) = told(&l, &r, &Opts { mirror: true, ..Default::default() });
        assert_eq!(v, ["left newer.txt LeftNewer >", "same.txt Equal -", "size.txt Differs >", "gone/deep/r.txt OnlyRight >x", "only/l.txt OnlyLeft >", "sub/old.txt RightNewer >"]);
        let (v, _) = told(&l, &r, &Opts { ignore_date: true, subfolders: false, ..Default::default() });
        assert_eq!(v, ["left newer.txt Differs -", "same.txt Equal -", "size.txt Differs -"]);
        let (v, _) = told(&l, &r, &Opts { mask: "*.txt | gone s*".into(), ..Default::default() });
        assert_eq!(v, ["left newer.txt LeftNewer >", "only/l.txt OnlyLeft >"]);
        fs::remove_dir_all(l.parent().unwrap()).unwrap();
    }

    #[test]
    fn content_decides() {
        let (l, r) = trees("content", &[("l/touched", "abc", 1), ("r/touched", "abc", 9), ("l/hidden", "abc", 5), ("r/hidden", "abd", 5), ("l/newer", "abc", 1), ("r/newer", "xyz", 9), ("b/empty", "", 3)]);
        let (v, _) = told(&l, &r, &Opts { content: true, ..Default::default() });
        assert_eq!(v, ["empty Equal -", "hidden Differs -", "newer LeftNewer >", "touched Equal -"]);
        fs::remove_dir_all(l.parent().unwrap()).unwrap();
    }

    /// Nothing is suggested where one side could not be told.
    #[test]
    fn what_cannot_be_compared_is_named() {
        let (l, r) = trees("odd", &[("l/a/x", "1", 1), ("r/a", "1", 1), ("b/ok", "1", 1)]);
        let (v, f) = told(&l, &r, &Opts { mirror: true, ..Default::default() });
        assert_eq!((v, f.failed.len()), (vec!["ok Equal -".to_string()], 1));
        let (v, f) = told(&l, &r.join("missing"), &Opts { mirror: true, ..Default::default() });
        assert_eq!((v.len(), f.failed.len()), (0, 1));
        fs::remove_dir_all(l.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_are_left_alone() {
        let (l, r) = trees("links", &[("l/real", "1", 1), ("r/sub/x", "1", 1)]);
        std::os::unix::fs::symlink("/etc", l.join("sub")).unwrap();
        std::os::unix::fs::symlink(l.join("real"), r.join("real")).unwrap();
        let (v, f) = told(&l, &r, &Opts { mirror: true, ..Default::default() });
        assert_eq!((v.len(), f.failed.len()), (0, 1));
        fs::remove_dir_all(l.parent().unwrap()).unwrap();
    }
}
