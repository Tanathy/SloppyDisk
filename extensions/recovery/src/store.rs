//! What a scan found: one tree of entries (volumes, folders, files) that grows
//! while the scan runs, and reading a find's data back from the disk.

use crate::disk::ReadAt;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::time::SystemTime;

/// No parent (yet): not shown.
pub const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Not deleted (a lost or damaged volume's files).
    Live,
    /// Deleted, its clusters still free.
    Good,
    /// Deleted, some of its clusters used again.
    Partial,
    /// Deleted, all its clusters used again.
    Overwritten,
    /// Found by its signature, without a name.
    Carved,
    /// Found by its signature, but its structure does not hold together.
    Broken,
    /// Found by its signature, its structure checked whole.
    Checked,
}

impl State {
    pub fn carved(self) -> bool {
        matches!(self, State::Carved | State::Broken | State::Checked)
    }
}

/// A stretch of a file: `len` bytes at file offset `pos`, at disk offset `at`
/// (None: sparse, reads as zeros).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Run {
    pub pos: u64,
    pub at: Option<u64>,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    None,
    Bytes(Box<[u8]>),
    Runs(Vec<Run>),
    /// NTFS-compressed: units of `unit` bytes, each stored raw, LZNT1-coded or not at all.
    Lznt1 { runs: Vec<Run>, unit: u64 },
}

pub struct Entry {
    pub name: String,
    pub parent: u32,
    pub dir: bool,
    pub deleted: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub state: State,
    pub data: Data,
}

impl Entry {
    pub fn folder(name: String) -> Entry {
        Entry { name, parent: NONE, dir: true, deleted: false, size: 0, modified: None, state: State::Live, data: Data::None }
    }
}

pub struct Store {
    pub e: Vec<Entry>,
    pub kids: Vec<Vec<u32>>,
    /// Files (not folders) shown, and how many of them are deleted.
    pub files: usize,
    pub deleted: usize,
    /// Bumped on every change: views rebuild their rows when it moves.
    pub gen: u64,
    /// Per entry: its bytes on unreadable parts of the disk.
    pub bad: Vec<u64>,
    /// Disk offsets where a named file starts: a signature find there is no new file.
    starts: HashSet<u64>,
    /// Signature finds by start: a named file found there later takes their place.
    carved: HashMap<u64, u32>,
}

impl Default for Store {
    fn default() -> Self {
        Store { e: vec![Entry::folder(String::new())], kids: vec![Vec::new()], files: 0, deleted: 0, gen: 0, bad: vec![0], starts: HashSet::new(), carved: HashMap::new() }
    }
}

impl Store {
    /// Marks each file's bytes that lie on failed parts of the disk.
    pub fn assess(&mut self, map: &crate::map::Map) {
        for i in 0..self.e.len() {
            let e = &self.e[i];
            let b = match &e.data {
                Data::Runs(r) | Data::Lznt1 { runs: r, .. } => r.iter().filter_map(|r| r.at.map(|at| map.failed_in(at, at + r.len.min(e.size.saturating_sub(r.pos))))).sum(),
                _ => 0,
            };
            if b != self.bad[i] {
                self.bad[i] = b;
                self.gen += 1;
            }
        }
    }

    pub fn add(&mut self, e: Entry) -> u32 {
        let i = self.e.len() as u32;
        let parent = e.parent;
        let start = match &e.data {
            Data::Runs(r) | Data::Lznt1 { runs: r, .. } => r.first().and_then(|r| r.at),
            _ => None,
        };
        if let Some(at) = start {
            if e.state.carved() {
                self.carved.insert(at, i);
            } else {
                self.starts.insert(at);
                if let Some(c) = self.carved.remove(&at) {
                    self.detach(c);
                }
            }
        }
        self.e.push(Entry { parent: NONE, ..e });
        self.kids.push(Vec::new());
        self.bad.push(0);
        if parent != NONE {
            self.attach(i, parent);
        }
        self.gen += 1;
        i
    }

    /// Hangs an entry (and the subtree under it) into the tree.
    pub fn attach(&mut self, i: u32, parent: u32) {
        self.e[i as usize].parent = parent;
        self.kids[parent as usize].push(i);
        self.gen += 1;
        if !self.rooted(parent) {
            return;
        }
        let mut stack = vec![i];
        while let Some(j) = stack.pop() {
            let e = &self.e[j as usize];
            if !e.dir {
                self.files += 1;
                self.deleted += e.deleted as usize;
            }
            stack.extend(&self.kids[j as usize]);
        }
    }

    /// Takes an entry (and the subtree under it) out of the tree.
    pub fn detach(&mut self, i: u32) {
        let p = self.e[i as usize].parent;
        if p == NONE {
            return;
        }
        self.kids[p as usize].retain(|&k| k != i);
        self.e[i as usize].parent = NONE;
        self.gen += 1;
        if !self.rooted(p) {
            return;
        }
        let mut stack = vec![i];
        while let Some(j) = stack.pop() {
            let e = &self.e[j as usize];
            if !e.dir {
                self.files -= 1;
                self.deleted -= e.deleted as usize;
            }
            stack.extend(&self.kids[j as usize]);
        }
    }

    /// Whether `i` is `top` or below it.
    pub fn within(&self, mut i: u32, top: u32) -> bool {
        while i != NONE {
            if i == top {
                return true;
            }
            if i == 0 {
                return false;
            }
            i = self.e[i as usize].parent;
        }
        false
    }

    /// Moves an entry under another folder.
    pub fn reparent(&mut self, i: u32, parent: u32) {
        self.detach(i);
        self.attach(i, parent);
    }

    fn rooted(&self, mut i: u32) -> bool {
        while i != 0 {
            if i == NONE {
                return false;
            }
            i = self.e[i as usize].parent;
        }
        true
    }

    /// The child folder with this name, made if missing.
    pub fn folder(&mut self, parent: u32, name: &str) -> u32 {
        if let Some(&i) = self.kids[parent as usize].iter().find(|&&i| self.e[i as usize].dir && self.e[i as usize].name == name) {
            return i;
        }
        self.add(Entry { parent, ..Entry::folder(name.into()) })
    }

    pub fn known(&self, at: u64) -> bool {
        self.starts.contains(&at) || self.carved.contains_key(&at)
    }

    /// Children with names a Windows folder can hold: forbidden characters
    /// replaced, the same name twice numbered ("a (2).txt").
    pub fn names(&self, parent: u32) -> Vec<(u32, String)> {
        let mut seen: HashMap<String, usize> = HashMap::new();
        self.kids[parent as usize]
            .iter()
            .map(|&i| {
                let n = clean(&self.e[i as usize].name);
                let k = seen.entry(n.to_lowercase()).or_insert(0);
                *k += 1;
                let n = if *k == 1 {
                    n
                } else {
                    match n.rfind('.').filter(|&p| p > 0) {
                        Some(p) => format!("{} ({}){}", &n[..p], k, &n[p..]),
                        None => format!("{n} ({k})"),
                    }
                };
                (i, n)
            })
            .collect()
    }

    /// The entry at a path of `names` below `from`.
    pub fn find(&self, from: u32, path: &[&str]) -> Option<u32> {
        path.iter().try_fold(from, |at, part| self.names(at).into_iter().find(|(_, n)| n.eq_ignore_ascii_case(part)).map(|(i, _)| i))
    }

    /// Names from the root to `i` (as `names` gives them).
    pub fn path(&self, i: u32) -> Vec<String> {
        let mut v = Vec::new();
        let mut at = i;
        while at != 0 && at != NONE {
            let p = self.e[at as usize].parent;
            if p == NONE {
                return Vec::new();
            }
            v.push(self.names(p).into_iter().find(|x| x.0 == at).map(|x| x.1).unwrap_or_default());
            at = p;
        }
        v.reverse();
        v
    }
}

fn clean(n: &str) -> String {
    let s: String = n.chars().map(|c| if c < ' ' || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    let s = s.trim_end_matches(['.', ' ']);
    if s.is_empty() { "_".into() } else { s.into() }
}

/// Fills `buf` with the file's bytes at `pos` (zeros where it has none); the
/// count, short only at the end of the file.
pub fn read_data(src: &mut dyn ReadAt, data: &Data, size: u64, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
    let n = (size.saturating_sub(pos)).min(buf.len() as u64) as usize;
    let buf = &mut buf[..n];
    buf.fill(0);
    match data {
        Data::None => {}
        Data::Bytes(b) => {
            if let Some(s) = b.get(pos as usize..) {
                let k = s.len().min(n);
                buf[..k].copy_from_slice(&s[..k]);
            }
        }
        Data::Runs(runs) => read_runs(src, runs, pos, buf)?,
        Data::Lznt1 { runs, unit } => {
            let unit = (*unit).max(1);
            let end = pos + n as u64;
            let mut u = pos / unit * unit;
            while u < end {
                let span = runs.iter().filter(|r| r.pos < u + unit && r.pos + r.len > u);
                let stored: u64 = span.clone().filter(|r| r.at.is_some()).map(|r| (r.pos + r.len).min(u + unit) - r.pos.max(u)).sum();
                let (s, e) = (u.max(pos), (u + unit).min(end));
                let dst = &mut buf[(s - pos) as usize..(e - pos) as usize];
                if stored >= unit {
                    // Not compressible: kept as it is.
                    read_runs(src, runs, s, dst)?;
                } else if stored > 0 {
                    let mut packed = vec![0u8; unit as usize];
                    read_runs(src, runs, u, &mut packed)?;
                    let mut plain = Vec::with_capacity(unit as usize);
                    crate::lznt1::decompress(&packed[..stored as usize], &mut plain);
                    let from = (s - u) as usize;
                    if let Some(x) = plain.get(from..) {
                        let k = x.len().min(dst.len());
                        dst[..k].copy_from_slice(&x[..k]);
                    }
                }
                u += unit;
            }
        }
    }
    Ok(n)
}

/// The bytes of a run list at `pos`: zeros where it has no clusters.
fn read_runs(src: &mut dyn ReadAt, runs: &[Run], pos: u64, buf: &mut [u8]) -> io::Result<()> {
    let end = pos + buf.len() as u64;
    let first = runs.partition_point(|r| r.pos + r.len <= pos);
    for r in runs[first..].iter().take_while(|r| r.pos < end) {
        let (s, e) = (r.pos.max(pos), (r.pos + r.len).min(end));
        if let (Some(d), true) = (r.at, s < e) {
            src.read_at(d + (s - r.pos), &mut buf[(s - pos) as usize..(e - pos) as usize])?;
        }
    }
    Ok(())
}

/// Saves a file's bytes into `w`.
pub fn copy(src: &mut dyn ReadAt, data: &Data, size: u64, w: &mut dyn Write) -> io::Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    let mut pos = 0;
    while pos < size {
        let k = read_data(src, data, size, pos, &mut buf)?;
        w.write_all(&buf[..k])?;
        pos += k as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::Src;

    #[test]
    fn tree_names_and_paths() {
        let mut s = Store::default();
        let v = s.folder(0, "Vol");
        let f = |name: &str, deleted| Entry { name: name.into(), parent: v, dir: false, deleted, size: 1, modified: None, state: State::Good, data: Data::None };
        s.add(f("a.txt", true));
        let b = s.add(f("A.txt", false));
        s.add(f("x:y", true));
        let held = s.add(Entry::folder("late".into()));
        s.add(Entry { parent: held, ..f("in.txt", true) });
        assert_eq!((s.files, s.deleted), (3, 2), "a parentless folder's files are not counted yet");
        s.attach(held, v);
        assert_eq!((s.files, s.deleted), (4, 3));
        let names: Vec<String> = s.names(v).into_iter().map(|x| x.1).collect();
        assert_eq!(names, ["a.txt", "A (2).txt", "x_y", "late"]);
        assert_eq!(s.find(0, &["Vol", "a (2).txt"]), Some(b));
        assert_eq!(s.path(b), ["Vol", "A (2).txt"]);
        assert_eq!(s.folder(0, "Vol"), v);
    }

    #[test]
    fn runs_read_back() {
        let disk: Vec<u8> = (0..=255u8).cycle().take(8192).collect();
        let mut src = Src::new(io::Cursor::new(disk.clone()));
        let data = Data::Runs(vec![Run { pos: 0, at: Some(4096), len: 10 }, Run { pos: 10, at: None, len: 5 }, Run { pos: 15, at: Some(100), len: 10 }]);
        let mut out = Vec::new();
        copy(&mut src, &data, 22, &mut out).unwrap();
        let want: Vec<u8> = disk[4096..4106].iter().copied().chain([0; 5]).chain(disk[100..107].iter().copied()).collect();
        assert_eq!(out, want);
        let mut b = [0u8; 4];
        assert_eq!(read_data(&mut src, &data, 22, 13, &mut b).unwrap(), 4);
        assert_eq!(b, [0, 0, disk[100], disk[101]]);
    }

    /// Compressed units: one coded into half its clusters, one stored raw.
    #[test]
    fn compressed_units_read_back() {
        let mut disk = vec![0u8; 64 << 10];
        disk[4096..4104].copy_from_slice(&[0x05, 0xB0, 0x08, b'a', b'b', b'c', 0x06, 0x20]);
        disk[16384..16384 + 8192].fill(b'r');
        let mut src = Src::new(io::Cursor::new(disk));
        let runs = vec![Run { pos: 0, at: Some(4096), len: 4096 }, Run { pos: 4096, at: None, len: 4096 }, Run { pos: 8192, at: Some(16384), len: 8192 }];
        let data = Data::Lznt1 { runs, unit: 8192 };
        let mut out = Vec::new();
        copy(&mut src, &data, 8192 + 100, &mut out).unwrap();
        assert_eq!(&out[..12], b"abcabcabcabc");
        assert!(out[12..8192].iter().all(|&b| b == 0));
        assert!(out[8192..].iter().all(|&b| b == b'r'));
        let mut b = [0u8; 3];
        read_data(&mut src, &data, 8292, 6, &mut b).unwrap();
        assert_eq!(&b, b"abc", "a read inside a unit");
    }
}
