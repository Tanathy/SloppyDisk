//! Alt+F7: find files. Name mask and depth; date, size and attributes; content
//! (text, regular expression or hex; whole words, UTF-16, NOT containing); inside
//! archives; duplicates; or only within the last results. One thread walks the
//! folders and filters by metadata, a few worker threads read the contents.
//! The window repaints only while a search runs (throttled). Saved searches:
//! `config/find.ini`.

use crate::i18n::{tr, trf};
use crate::util::{self, Mask};
use crate::{archive, theme};
use guirust::geom::vec2;
use guirust::ui::{Column, Id, RichText, Table, TextEdit, Ui, Window};
use guirust::keyboard::{Key, NamedKey};
use guirust::RepaintHandle;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub enum Out {
    None,
    Close,
    /// Show the file in the active panel (its folder, cursor on it).
    Goto(PathBuf),
    /// Results as a list in the active panel ("Feed to listbox").
    Feed(Vec<PathBuf>),
}

#[derive(Clone)]
struct Hit {
    path: PathBuf,
    is_dir: bool,
    size: u64,
    mtime: Option<SystemTime>,
    /// Duplicate group (1-based); 0 outside a duplicate search.
    group: u32,
}

/// A result with its texts, made once when it arrives.
struct Row {
    hit: Hit,
    name: String,
    folder: String,
    size: String,
    date: String,
}

impl Row {
    fn new(hit: Hit) -> Row {
        Row {
            name: hit.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            folder: hit.path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            size: if hit.is_dir { tr("dir").to_string() } else { util::fmt_size(hit.size) },
            date: util::fmt_date(hit.mtime, &theme::date_format()),
            hit,
        }
    }
}

// ---------------------------------------------------------------- the form

const UNITS_TIME: [(&str, u64); 6] = [("find_minutes", 60), ("find_hours", 3600), ("find_days", 86400), ("find_weeks", 7 * 86400), ("find_months", 30 * 86400), ("find_years", 365 * 86400)];
const UNITS_SIZE: [(&str, u64); 4] = [("B", 1), ("KB", 1 << 10), ("MB", 1 << 20), ("GB", 1 << 30)];
const SIZE_OPS: [&str; 3] = ["=", "\u{2265}", "\u{2264}"];
const ATTRS: [&str; 4] = ["find_hidden", "find_system", "find_readonly", "find_folder"];
const DEPTHS: usize = 7;

/// Everything the user sets; a saved search stores all of it.
#[derive(Clone, PartialEq)]
struct Form {
    dir: String,
    mask: String,
    /// 0 all levels, 1 this folder only, n: n-1 levels below.
    depth: usize,
    archives: bool,
    in_results: bool,
    text: String,
    case: bool,
    words: bool,
    regex: bool,
    hex: bool,
    utf16: bool,
    not: bool,
    newer: bool,
    newer_n: String,
    newer_unit: usize,
    older: bool,
    older_n: String,
    older_unit: usize,
    between: bool,
    from: String,
    to: String,
    size: bool,
    size_op: usize,
    size_n: String,
    size_unit: usize,
    /// Per `ATTRS`: 0 any, 1 yes, 2 no.
    attrs: [usize; 4],
    dups: bool,
    dup_name: bool,
    dup_size: bool,
    dup_content: bool,
}

impl Form {
    fn new(dir: &Path) -> Form {
        Form {
            dir: dir.to_string_lossy().into_owned(),
            mask: "*.*".into(),
            depth: 0,
            archives: false,
            in_results: false,
            text: String::new(),
            case: false,
            words: false,
            regex: false,
            hex: false,
            utf16: false,
            not: false,
            newer: false,
            newer_n: "1".into(),
            newer_unit: 2,
            older: false,
            older_n: "1".into(),
            older_unit: 2,
            between: false,
            from: String::new(),
            to: String::new(),
            size: false,
            size_op: 1,
            size_n: "1".into(),
            size_unit: 2,
            attrs: [0; 4],
            dups: false,
            dup_name: true,
            dup_size: true,
            dup_content: false,
        }
    }

    fn to_ini(&self) -> String {
        let b = |v: bool| u8::from(v).to_string();
        let kv: [(&str, String); 29] = [
            ("dir", self.dir.clone()),
            ("mask", self.mask.clone()),
            ("depth", self.depth.to_string()),
            ("archives", b(self.archives)),
            ("text", self.text.clone()),
            ("case", b(self.case)),
            ("words", b(self.words)),
            ("regex", b(self.regex)),
            ("hex", b(self.hex)),
            ("utf16", b(self.utf16)),
            ("not", b(self.not)),
            ("newer", b(self.newer)),
            ("newer_n", self.newer_n.clone()),
            ("newer_unit", self.newer_unit.to_string()),
            ("older", b(self.older)),
            ("older_n", self.older_n.clone()),
            ("older_unit", self.older_unit.to_string()),
            ("between", b(self.between)),
            ("from", self.from.clone()),
            ("to", self.to.clone()),
            ("size", b(self.size)),
            ("size_op", self.size_op.to_string()),
            ("size_n", self.size_n.clone()),
            ("size_unit", self.size_unit.to_string()),
            ("attrs", self.attrs.map(|a| a.to_string()).join(",")),
            ("dups", b(self.dups)),
            ("dup_name", b(self.dup_name)),
            ("dup_size", b(self.dup_size)),
            ("dup_content", b(self.dup_content)),
        ];
        kv.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
    }

    fn set(&mut self, k: &str, v: &str) {
        let b = v == "1";
        let n = |max: usize| v.parse::<usize>().unwrap_or(0).min(max);
        match k {
            "dir" => self.dir = v.into(),
            "mask" => self.mask = v.into(),
            "depth" => self.depth = n(DEPTHS - 1),
            "archives" => self.archives = b,
            "text" => self.text = v.into(),
            "case" => self.case = b,
            "words" => self.words = b,
            "regex" => self.regex = b,
            "hex" => self.hex = b,
            "utf16" => self.utf16 = b,
            "not" => self.not = b,
            "newer" => self.newer = b,
            "newer_n" => self.newer_n = v.into(),
            "newer_unit" => self.newer_unit = n(UNITS_TIME.len() - 1),
            "older" => self.older = b,
            "older_n" => self.older_n = v.into(),
            "older_unit" => self.older_unit = n(UNITS_TIME.len() - 1),
            "between" => self.between = b,
            "from" => self.from = v.into(),
            "to" => self.to = v.into(),
            "size" => self.size = b,
            "size_op" => self.size_op = n(SIZE_OPS.len() - 1),
            "size_n" => self.size_n = v.into(),
            "size_unit" => self.size_unit = n(UNITS_SIZE.len() - 1),
            "attrs" => {
                for (a, x) in self.attrs.iter_mut().zip(v.split(',')) {
                    *a = x.parse::<usize>().unwrap_or(0).min(2);
                }
            }
            "dups" => self.dups = b,
            "dup_name" => self.dup_name = b,
            "dup_size" => self.dup_size = b,
            "dup_content" => self.dup_content = b,
            _ => {}
        }
    }
}

fn saved_file() -> PathBuf {
    util::config_file("find.ini")
}

fn load_saved() -> Vec<(String, Form)> {
    let text = std::fs::read_to_string(saved_file()).unwrap_or_default();
    let mut v: Vec<(String, Form)> = Vec::new();
    for line in text.lines() {
        if let Some(n) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            v.push((n.to_string(), Form::new(Path::new(""))));
        } else if let (Some((_, f)), Some((k, val))) = (v.last_mut(), line.split_once('=')) {
            f.set(k, val);
        }
    }
    v
}

fn save_saved(v: &[(String, Form)]) {
    let s: String = v.iter().map(|(n, f)| format!("[{n}]\n{}", f.to_ini())).collect();
    let _ = std::fs::write(saved_file(), s);
}

// ---------------------------------------------------------------- the query

/// What the content must hold.
enum Pattern {
    /// Raw bytes (hex, or text compared byte for byte; lower-cased when `!case`).
    Bytes(Box<memchr::memmem::Finder<'static>>),
    /// Non-ASCII text without case: compared on lower-cased decoded text.
    Text(String),
    Regex(regex_lite::Regex),
}

struct Content {
    pat: Pattern,
    case: bool,
    words: bool,
    /// Also as UTF-16 (little endian) text.
    utf16: bool,
    not: bool,
    /// The needle as text, for the UTF-16 pass (lower-cased when `!case`).
    text: Option<String>,
}

struct Query {
    root: PathBuf,
    /// Search only these (the last results) instead of walking `root`.
    within: Option<Vec<PathBuf>>,
    mask: Mask,
    max_depth: Option<usize>,
    archives: bool,
    content: Option<Content>,
    newer: Option<SystemTime>,
    older: Option<SystemTime>,
    size: Option<(usize, u64, u64)>,
    attrs: [usize; 4],
    /// (same name, same size, same content)
    dups: Option<(bool, bool, bool)>,
}

fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let h: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if h.is_empty() || h.len() % 2 == 1 {
        return None;
    }
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok()).collect()
}

fn parse_day(s: &str, end: bool) -> Option<SystemTime> {
    let d = chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()?;
    let t = if end { d.and_hms_opt(23, 59, 59)? } else { d.and_hms_opt(0, 0, 0)? };
    use chrono::TimeZone;
    chrono::Local.from_local_datetime(&t).earliest().map(SystemTime::from)
}

impl Form {
    /// The search the form describes, or what is wrong with it.
    fn query(&self, last: &[Row]) -> Result<Query, String> {
        let mask = Mask::new(&self.mask);
        if mask.is_bad() {
            return Err(tr("bad_regex").into());
        }
        let content = if self.text.is_empty() {
            None
        } else {
            let case = self.case || self.hex;
            let pat = if self.hex {
                Pattern::Bytes(Box::new(memchr::memmem::Finder::new(&parse_hex(&self.text).ok_or_else(|| tr("find_bad_hex").to_string())?).into_owned()))
            } else if self.regex {
                let mut re = self.text.clone();
                if self.words {
                    re = format!(r"\b(?:{re})\b");
                }
                if !case {
                    re = format!("(?i){re}");
                }
                Pattern::Regex(regex_lite::Regex::new(&re).map_err(|_| tr("bad_regex").to_string())?)
            } else if !case && !self.text.is_ascii() {
                Pattern::Text(self.text.to_lowercase())
            } else {
                let n = if case { self.text.clone() } else { self.text.to_ascii_lowercase() };
                Pattern::Bytes(Box::new(memchr::memmem::Finder::new(n.as_bytes()).into_owned()))
            };
            let text = (!self.hex && !self.regex).then(|| if case { self.text.clone() } else { self.text.to_lowercase() });
            Some(Content { pat, case, words: self.words && !self.hex, utf16: self.utf16 && !self.hex, not: self.not, text })
        };
        let num = |s: &str| s.trim().replace(',', ".").parse::<f64>().ok().filter(|n| *n >= 0.0).ok_or_else(|| tr("find_bad_number").to_string());
        let now = SystemTime::now();
        let ago = |n: &str, unit: usize| -> Result<SystemTime, String> { Ok(now - Duration::from_secs_f64(num(n)? * UNITS_TIME[unit].1 as f64)) };
        let mut newer = if self.newer { Some(ago(&self.newer_n, self.newer_unit)?) } else { None };
        let mut older = if self.older { Some(ago(&self.older_n, self.older_unit)?) } else { None };
        if self.between {
            let bad = || tr("find_bad_date").to_string();
            let from = parse_day(&self.from, false).ok_or_else(bad)?;
            let to = parse_day(&self.to, true).ok_or_else(bad)?;
            newer = Some(newer.map_or(from, |n| n.max(from)));
            older = Some(older.map_or(to, |o| o.min(to)));
        }
        let size = if self.size {
            let unit = UNITS_SIZE[self.size_unit].1;
            Some((self.size_op, (num(&self.size_n)? * unit as f64) as u64, unit))
        } else {
            None
        };
        let dups = self.dups.then_some((self.dup_name, self.dup_size || self.dup_content, self.dup_content));
        if dups.is_some_and(|(n, s, _)| !n && !s) {
            return Err(tr("find_dup_none").into());
        }
        Ok(Query {
            root: PathBuf::from(self.dir.trim()),
            within: (self.in_results && !last.is_empty()).then(|| last.iter().map(|r| r.hit.path.clone()).collect()),
            mask,
            max_depth: (self.depth > 0).then(|| self.depth - 1),
            archives: self.archives,
            content,
            newer,
            older,
            size,
            attrs: self.attrs,
            dups,
        })
    }
}

fn attr_bits(md: &std::fs::Metadata) -> [bool; 3] {
    use std::os::windows::fs::MetadataExt;
    let a = md.file_attributes();
    [a & 0x2 != 0, a & 0x4 != 0, a & 0x1 != 0]
}

impl Query {
    /// The filters that need no file contents. `attrs` = hidden, system, read-only
    /// (None inside archives, where they are unknown).
    fn meta_ok(&self, lname: &str, h: &Hit, attrs: Option<[bool; 3]>) -> bool {
        if !self.mask.matches(lname) {
            return false;
        }
        if (self.content.is_some() || self.dups.is_some()) && h.is_dir {
            return false;
        }
        if self.newer.is_some() || self.older.is_some() {
            let Some(t) = h.mtime else { return false };
            if self.newer.is_some_and(|n| t < n) || self.older.is_some_and(|o| t > o) {
                return false;
            }
        }
        if let Some((op, v, unit)) = self.size {
            if h.is_dir {
                return false;
            }
            let ok = match op {
                // "=" within the unit: 1 MB = anything that shows as 1 MB.
                0 => h.size / unit == v / unit,
                1 => h.size >= v,
                _ => h.size <= v,
            };
            if !ok {
                return false;
            }
        }
        let want = |i: usize, have: bool| self.attrs[i] == 0 || (self.attrs[i] == 1) == have;
        if !want(3, h.is_dir) {
            return false;
        }
        match attrs {
            Some(a) => (0..3).all(|i| want(i, a[i])),
            None => (0..3).all(|i| self.attrs[i] == 0),
        }
    }
}

// ---------------------------------------------------------------- content

/// Inside a word: letters, digits, '_' and any non-ASCII byte.
fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn text_hit(hay: &str, needle: &str, words: bool) -> bool {
    hay.match_indices(needle).any(|(i, m)| {
        !words || (!hay[..i].chars().next_back().is_some_and(word_char) && !hay[i + m.len()..].chars().next().is_some_and(word_char))
    })
}

impl Content {
    /// The longest stretch a match can span, kept from one chunk to the next.
    fn overlap(&self) -> usize {
        let n = match &self.pat {
            Pattern::Bytes(f) => f.needle().len(),
            Pattern::Text(t) => t.len(),
            // A regular expression's match has no known length: matches longer than this can be missed at a chunk edge.
            Pattern::Regex(_) => 4096,
        };
        // UTF-16 doubles the bytes; one more for the word boundary on each side.
        n * 2 + 8
    }

    /// `fresh` = where the bytes not seen before start (the rest is carried over).
    fn chunk_hit(&self, buf: &mut [u8], fresh: usize, lower: &mut Vec<u8>, even_from: usize) -> bool {
        let hit = match &self.pat {
            Pattern::Bytes(f) => {
                let hay: &[u8] = if self.case {
                    buf
                } else if !self.utf16 {
                    // In place: the carried-over bytes are lower-case already.
                    buf[fresh..].make_ascii_lowercase();
                    buf
                } else {
                    // The UTF-16 pass below needs the original bytes.
                    lower.clear();
                    lower.extend_from_slice(buf);
                    lower.make_ascii_lowercase();
                    &lower[..]
                };
                let n = f.needle().len();
                f.find_iter(hay).any(|i| !self.words || ((i == 0 || !word_byte(hay[i - 1])) && hay.get(i + n).is_none_or(|b| !word_byte(*b))))
            }
            Pattern::Text(t) => text_hit(&String::from_utf8_lossy(buf).to_lowercase(), t, self.words),
            Pattern::Regex(re) => re.is_match(&String::from_utf8_lossy(buf)),
        };
        if hit || !self.utf16 {
            return hit;
        }
        // UTF-16 LE, aligned to even file offsets.
        let s = &buf[even_from.min(buf.len())..];
        let units: Vec<u16> = s.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let text = String::from_utf16_lossy(&units);
        match (&self.pat, &self.text) {
            (Pattern::Regex(re), _) => re.is_match(&text),
            (_, Some(t)) if self.case => text_hit(&text, t, self.words),
            (_, Some(t)) => text_hit(&text.to_lowercase(), t, self.words),
            _ => false,
        }
    }

    /// Whether the file matches (NOT applied). Unreadable files never match.
    /// `buf` and `lower` are the worker's own, reused from file to file.
    fn file_hit(&self, path: &Path, stop: &AtomicBool, buf: &mut [u8], lower: &mut Vec<u8>) -> Option<bool> {
        let mut f = std::fs::File::open(path).ok()?;
        let keep = self.overlap().min(buf.len() / 2);
        // `have` bytes carried over; `pos` = file offset of buf[0].
        let (mut have, mut pos) = (0usize, 0u64);
        loop {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let n = match f.read(&mut buf[have..]) {
                Ok(0) => return Some(false),
                Ok(n) => n,
                Err(_) => return None,
            };
            let end = have + n;
            if self.chunk_hit(&mut buf[..end], have, lower, (pos % 2) as usize) {
                return Some(true);
            }
            let tail = keep.min(end);
            buf.copy_within(end - tail..end, 0);
            pos += (end - tail) as u64;
            have = tail;
        }
    }

    fn matches(&self, path: &Path, stop: &AtomicBool, buf: &mut [u8], lower: &mut Vec<u8>) -> bool {
        self.file_hit(path, stop, buf, lower).is_some_and(|hit| hit != self.not)
    }
}

// ---------------------------------------------------------------- the search

/// Files read at once, at most. Measured on 5.3 GB / 15k files (warm cache):
/// 1 reader 3.2 GB/s, 4: 8.4, 8: 14.4, 16: 15.2; the old single loop 1.5.
const WORKERS: usize = 8;

/// Parallel reads pay off only on internal flash (NVMe, SATA SSD); on a spinning
/// disk, USB, a card or the network they fight over one device: one reader there.
fn readers(kind: Option<crate::volume::Kind>) -> usize {
    use crate::volume::Kind;
    match kind {
        Some(Kind::Nvme | Kind::Ssd) => std::thread::available_parallelism().map_or(4, |n| n.get()).min(WORKERS),
        _ => 1,
    }
}

/// Read size per call; 64 KB..1 MB measured within a few percent.
const CHUNK: usize = 256 << 10;

struct Job {
    found: Arc<Mutex<Vec<Hit>>>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    scanned: Arc<AtomicU64>,
}

fn hit_of(path: PathBuf, md: &std::fs::Metadata) -> Hit {
    Hit { is_dir: md.is_dir(), size: if md.is_dir() { 0 } else { md.len() }, mtime: md.modified().ok(), path, group: 0 }
}

fn lname(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Runs the query; results go to `found` as they come (all at once for duplicates).
fn search(q: &Query, found: &Mutex<Vec<Hit>>, stop: &AtomicBool, scanned: &AtomicU64, notify: &(dyn Fn() + Sync)) {
    let last = Mutex::new(Instant::now());
    // Duplicates need the whole list: collected here, grouped at the end.
    let collected = Mutex::new(Vec::new());
    let emit = |h: Hit| {
        if q.dups.is_some() {
            collected.lock().unwrap_or_else(|e| e.into_inner()).push(h);
            return;
        }
        found.lock().unwrap_or_else(|e| e.into_inner()).push(h);
        // At most ~7 repaints a second while results stream in.
        let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
        if l.elapsed() > Duration::from_millis(150) {
            *l = Instant::now();
            notify();
        }
    };
    let (tx, rx) = mpsc::sync_channel::<Hit>(256);
    let rx = Mutex::new(rx);
    std::thread::scope(|s| {
        if let Some(c) = &q.content {
            let first = q.within.as_ref().and_then(|w| w.first()).unwrap_or(&q.root);
            for _ in 0..readers(crate::volume::of(first).map(|v| v.kind)) {
                s.spawn(|| {
                    let (mut buf, mut lower) = (vec![0u8; CHUNK], Vec::new());
                    loop {
                        // The lock only for the receive: the reads run side by side.
                        let Ok(h) = rx.lock().unwrap_or_else(|e| e.into_inner()).recv() else { break };
                        if c.matches(&h.path, stop, &mut buf, &mut lower) {
                            emit(h);
                        }
                    }
                });
            }
        }
        let take = |h: Hit| {
            if q.content.is_some() {
                let _ = tx.send(h);
            } else {
                emit(h);
            }
        };
        let in_archive = |path: &Path| {
            let Ok(entries) = archive::list(path, None) else { return };
            for e in entries {
                let h = Hit { path: path.join(e.name.replace('/', "\\")), is_dir: e.is_dir, size: e.size, mtime: e.modified, group: 0 };
                scanned.fetch_add(1, Ordering::Relaxed);
                // Contents inside archives are not read.
                if q.content.is_none() && q.meta_ok(&lname(&h.path), &h, None) {
                    emit(h);
                }
            }
        };
        if let Some(list) = &q.within {
            for p in list {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(md) = std::fs::metadata(p) else { continue };
                scanned.fetch_add(1, Ordering::Relaxed);
                let h = hit_of(p.clone(), &md);
                if q.meta_ok(&lname(p), &h, Some(attr_bits(&md))) {
                    take(h);
                }
            }
        } else {
            let mut stack = vec![(q.root.clone(), 0usize)];
            while let Some((dir, depth)) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else { continue };
                for de in rd.flatten() {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    // On Windows the listing carries the metadata: no extra disk access.
                    let Ok(md) = de.metadata() else { continue };
                    let path = de.path();
                    // Links to folders are not followed (no loops).
                    let real_dir = de.file_type().is_ok_and(|t| t.is_dir());
                    if real_dir && q.max_depth.is_none_or(|m| depth < m) {
                        stack.push((path.clone(), depth + 1));
                    }
                    scanned.fetch_add(1, Ordering::Relaxed);
                    let h = hit_of(path, &md);
                    if q.archives && !h.is_dir && archive::is_archive(&h.path) {
                        in_archive(&h.path);
                    }
                    if q.meta_ok(&de.file_name().to_string_lossy().to_lowercase(), &h, Some(attr_bits(&md))) {
                        take(h);
                    }
                }
            }
        }
        drop(tx);
    });
    if let Some(d) = q.dups {
        let groups = duplicates(collected.into_inner().unwrap_or_else(|e| e.into_inner()), d, stop);
        *found.lock().unwrap_or_else(|e| e.into_inner()) = groups;
    }
}

/// Groups of two or more alike files, numbered; `d` = (name, size, content).
fn duplicates(hits: Vec<Hit>, d: (bool, bool, bool), stop: &AtomicBool) -> Vec<Hit> {
    let mut by: HashMap<(String, u64), Vec<Hit>> = HashMap::new();
    for h in hits {
        let key = (if d.0 { lname(&h.path) } else { String::new() }, if d.1 { h.size } else { 0 });
        by.entry(key).or_default().push(h);
    }
    let mut groups: Vec<Vec<Hit>> = by.into_values().filter(|g| g.len() > 1).collect();
    if d.2 {
        let mut buf = vec![0u8; CHUNK];
        groups = groups
            .into_iter()
            .flat_map(|g| {
                let mut same: HashMap<u64, Vec<Hit>> = HashMap::new();
                for h in g {
                    if let Some(k) = content_hash(&h.path, stop, &mut buf) {
                        same.entry(k).or_default().push(h);
                    }
                }
                same.into_values().filter(|g| g.len() > 1).collect::<Vec<_>>()
            })
            .collect();
    }
    groups.sort_by(|a, b| b[0].size.cmp(&a[0].size).then_with(|| a[0].path.cmp(&b[0].path)));
    groups
        .into_iter()
        .enumerate()
        .flat_map(|(i, g)| g.into_iter().map(move |h| Hit { group: i as u32 + 1, ..h }))
        .collect()
}

fn content_hash(path: &Path, stop: &AtomicBool, buf: &mut [u8]) -> Option<u64> {
    use std::hash::Hasher;
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    loop {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        match f.read(buf).ok()? {
            0 => return Some(h.finish()),
            n => h.write(&buf[..n]),
        }
    }
}

// ---------------------------------------------------------------- the window

pub struct Find {
    f: Form,
    pub(crate) tab: usize,
    job: Option<Job>,
    results: Vec<Row>,
    sel: usize,
    first: bool,
    error: Option<String>,
    saved: Vec<(String, Form)>,
    saved_name: String,
    /// Arrow keys moved the selection: the list scrolls to it.
    reveal: bool,
}

const LABEL_W: f32 = 130.0;

impl Find {
    pub fn new(dir: &Path) -> Self {
        Find { f: Form::new(dir), tab: 0, job: None, results: Vec::new(), sel: 0, first: true, error: None, saved: load_saved(), saved_name: String::new(), reveal: false }
    }

    #[cfg(test)]
    pub fn found(&self) -> Vec<PathBuf> {
        self.results.iter().map(|r| r.hit.path.clone()).collect()
    }

    fn running(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.done.load(Ordering::Relaxed))
    }

    fn start(&mut self, rp: &RepaintHandle) {
        let q = match self.f.query(&self.results) {
            Ok(q) => q,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        self.error = None;
        self.stop();
        self.results.clear();
        self.sel = 0;
        let job = Job { found: Arc::default(), stop: Arc::default(), done: Arc::default(), scanned: Arc::default() };
        let (found, stop, done, scanned) = (job.found.clone(), job.stop.clone(), job.done.clone(), job.scanned.clone());
        let rp = rp.clone();
        std::thread::spawn(move || {
            search(&q, &found, &stop, &scanned, &|| rp.request());
            done.store(true, Ordering::Relaxed);
            rp.request();
        });
        self.job = Some(job);
    }

    fn stop(&mut self) {
        if let Some(j) = &self.job {
            j.stop.store(true, Ordering::Relaxed);
        }
    }

    fn status(&self, running: bool) -> String {
        let Some(j) = &self.job else { return String::new() };
        if running {
            return trf("find_searching", &[&j.scanned.load(Ordering::Relaxed).to_string()]);
        }
        let dirs = self.results.iter().filter(|r| r.hit.is_dir).count();
        let files = self.results.len() - dirs;
        match self.results.last().map(|r| r.hit.group) {
            Some(g) if g > 0 => trf("find_found_dups", &[&files.to_string(), &g.to_string()]),
            _ => trf("find_found", &[&files.to_string(), &dirs.to_string()]),
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, rp: &RepaintHandle) -> Out {
        if let Some(j) = &self.job {
            let new = std::mem::take(&mut *j.found.lock().unwrap_or_else(|e| e.into_inner()));
            if new.first().is_some_and(|h| h.group > 0) {
                self.results.clear();
            }
            self.results.extend(new.into_iter().map(Row::new));
        }
        let running = self.running();
        let first = std::mem::take(&mut self.first);
        let mut out = Out::None;
        let mut open = true;
        let (mut start, mut goto, mut feed) = (false, false, false);
        let c = theme::p();
        let typing = ui.memory().wants_keyboard();
        let enter = ui.input().key_pressed(&Key::Named(NamedKey::Enter));
        if !typing && !self.results.is_empty() {
            // Arrow keys move in the result list when no field has the keyboard.
            let n = self.results.len();
            let inp = ui.input();
            if inp.key_pressed(&Key::Named(NamedKey::ArrowDown)) {
                self.sel = (self.sel + 1).min(n - 1);
                self.reveal = true;
            }
            if inp.key_pressed(&Key::Named(NamedKey::ArrowUp)) {
                self.sel = self.sel.saturating_sub(1);
                self.reveal = true;
            }
            goto |= enter;
        }
        let has_archiver = crate::plugin::enabled().any(|p| p.archiver().is_some());
        Window::new(tr("find_title")).id("find_window").detached(crate::detached()).open(&mut open).width(780.0).show(ui, |ui| {
            let f = &mut self.f;
            let field = |ui: &mut Ui, s: &mut String, salt: &str| {
                let w = ui.available_width();
                TextEdit::new(s).id(Id::new(("find", salt))).width(w).show(ui).lost_focus && enter
            };
            let tabs = [tr("find_tab_general"), tr("find_tab_advanced")];
            ui.tabs("find_tabs", &mut self.tab, &tabs);
            if self.tab == 0 {
                ui.form_row(tr("find_mask"), LABEL_W, |ui| {
                    start |= field(ui, &mut f.mask, "mask");
                    if first {
                        ui.memory().request_focus(Id::new(("find", "mask")));
                    }
                });
                ui.form_row(tr("find_in"), LABEL_W, |ui| start |= field(ui, &mut f.dir, "dir"));
                ui.form_row(tr("find_depth"), LABEL_W, |ui| {
                    let name = |d: usize| match d {
                        0 => tr("find_depth_all").to_string(),
                        1 => tr("find_depth_here").to_string(),
                        n => trf("find_depth_n", &[&(n - 1).to_string()]),
                    };
                    ui.combo_box("find_depth", &name(f.depth), 220.0, |ui| {
                        for d in 0..DEPTHS {
                            ui.selectable_value(&mut f.depth, d, name(d));
                        }
                    });
                });
                ui.form_row("", LABEL_W, |ui| {
                    ui.horizontal(|ui| {
                        // Nothing to search within before a first search.
                        ui.set_enabled(!self.results.is_empty());
                        ui.checkbox(&mut f.in_results, tr("find_in_results"));
                        ui.set_enabled(true);
                        if has_archiver {
                            ui.checkbox(&mut f.archives, tr("find_archives"));
                        }
                    });
                });
                ui.form_row(tr("find_text"), LABEL_W, |ui| {
                    start |= field(ui, &mut f.text, "text");
                    let mut opts = [(&mut f.case, "find_case"), (&mut f.words, "find_words"), (&mut f.regex, "find_regex"), (&mut f.hex, "find_hex"), (&mut f.utf16, "find_utf16"), (&mut f.not, "find_not")];
                    // As many columns as the longest label (box + gap + text) allows in this language.
                    let widest = opts.iter().map(|(_, k)| crate::gfx::width(ui.painter(), tr(k))).fold(0.0, f32::max) + 22.0;
                    let gap = ui.style().gutter;
                    let n = (1..=3).rev().find(|&n| n as f32 * widest + (n - 1) as f32 * gap <= ui.available_width()).unwrap_or(1);
                    let per = opts.len().div_ceil(n);
                    ui.columns(n, |cols| {
                        for (i, (on, k)) in opts.iter_mut().enumerate() {
                            cols[i / per].checkbox(on, tr(k));
                        }
                    });
                });
            } else {
                let time = |ui: &mut Ui, on: &mut bool, n: &mut String, unit: &mut usize, salt: &str| {
                    ui.horizontal(|ui| {
                        ui.checkbox(on, "");
                        ui.set_enabled(*on);
                        TextEdit::new(n).id(Id::new(("find", salt))).width(60.0).show(ui);
                        ui.combo_box(&format!("find_{salt}_unit"), tr(UNITS_TIME[*unit].0), 120.0, |ui| {
                            for (i, (k, _)) in UNITS_TIME.iter().enumerate() {
                                ui.selectable_value(unit, i, tr(k));
                            }
                        });
                        ui.set_enabled(true);
                    });
                };
                ui.form_row(tr("find_newer"), LABEL_W, |ui| time(ui, &mut f.newer, &mut f.newer_n, &mut f.newer_unit, "newer"));
                ui.form_row(tr("find_older"), LABEL_W, |ui| time(ui, &mut f.older, &mut f.older_n, &mut f.older_unit, "older"));
                ui.form_row(tr("find_between"), LABEL_W, |ui| {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut f.between, "");
                        ui.set_enabled(f.between);
                        TextEdit::new(&mut f.from).id(Id::new(("find", "from"))).hint("YYYY-MM-DD").width(120.0).show(ui);
                        ui.label_dim("\u{2013}");
                        TextEdit::new(&mut f.to).id(Id::new(("find", "to"))).hint("YYYY-MM-DD").width(120.0).show(ui);
                        ui.set_enabled(true);
                    });
                });
                ui.form_row(tr("find_size"), LABEL_W, |ui| {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut f.size, "");
                        ui.set_enabled(f.size);
                        ui.combo_box("find_size_op", SIZE_OPS[f.size_op], 56.0, |ui| {
                            for (i, o) in SIZE_OPS.iter().enumerate() {
                                ui.selectable_value(&mut f.size_op, i, *o);
                            }
                        });
                        TextEdit::new(&mut f.size_n).id(Id::new(("find", "size"))).width(80.0).show(ui);
                        ui.combo_box("find_size_unit", UNITS_SIZE[f.size_unit].0, 70.0, |ui| {
                            for (i, (u, _)) in UNITS_SIZE.iter().enumerate() {
                                ui.selectable_value(&mut f.size_unit, i, *u);
                            }
                        });
                        ui.set_enabled(true);
                    });
                });
                ui.form_row(tr("find_attrs"), LABEL_W, |ui| {
                    let states = [tr("find_any"), tr("find_yes"), tr("find_no")];
                    ui.grid("find_attrs", |ui| {
                        for (i, a) in ATTRS.iter().enumerate() {
                            ui.label_dim(tr(a));
                            ui.combo_box(&format!("find_attr_{i}"), states[f.attrs[i]], 100.0, |ui| {
                                for (k, s) in states.iter().enumerate() {
                                    ui.selectable_value(&mut f.attrs[i], k, *s);
                                }
                            });
                            if i % 2 == 1 {
                                ui.end_row();
                            }
                        }
                    });
                });
                ui.form_row(tr("find_dups"), LABEL_W, |ui| {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut f.dups, "");
                        ui.set_enabled(f.dups);
                        ui.checkbox(&mut f.dup_name, tr("find_dup_name"));
                        ui.checkbox(&mut f.dup_size, tr("find_dup_size"));
                        ui.checkbox(&mut f.dup_content, tr("find_dup_content"));
                        ui.set_enabled(true);
                    });
                });
            }
            ui.form_row(tr("find_saved"), LABEL_W, |ui| {
                ui.horizontal(|ui| {
                    let (saved, name) = (&mut self.saved, &mut self.saved_name);
                    let mut load = None;
                    ui.combo_box("find_saved", name.as_str(), 180.0, |ui| {
                        for (i, (n, _)) in saved.iter().enumerate() {
                            if ui.selectable(n == name, n.as_str()).clicked {
                                load = Some(i);
                            }
                        }
                    });
                    if let Some(i) = load {
                        *name = saved[i].0.clone();
                        *f = saved[i].1.clone();
                    }
                    TextEdit::new(name).id(Id::new(("find", "saved_name"))).width(160.0).show(ui);
                    let key = name.trim().replace(['[', ']'], "");
                    ui.set_enabled(!key.is_empty());
                    if ui.button(tr("save")).clicked {
                        match saved.iter_mut().find(|(n, _)| *n == key) {
                            Some(s) => s.1 = f.clone(),
                            None => saved.push((key.clone(), f.clone())),
                        }
                        save_saved(saved);
                    }
                    ui.set_enabled(saved.iter().any(|(n, _)| *n == key));
                    if ui.button(tr("delete")).clicked {
                        saved.retain(|(n, _)| *n != key);
                        save_saved(saved);
                        name.clear();
                    }
                    ui.set_enabled(true);
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if running {
                    if ui.button(tr("find_stop")).clicked {
                        self.stop();
                    }
                } else if ui.button(tr("find_start")).clicked {
                    start = true;
                }
                match &self.error {
                    Some(e) => ui.label(e.as_str()),
                    None => ui.label_dim(self.status(running)),
                };
            });
            let dups = self.results.first().is_some_and(|r| r.hit.group > 0);
            let mut cols = vec![Column::new(tr("name"), 220.0), Column::new(tr("mr_location"), 300.0), Column::new(tr("size"), 90.0).right(), Column::new(tr("modified"), 140.0)];
            if dups {
                cols.insert(0, Column::new("#", 44.0).right());
            }
            let st = ui.style().clone();
            let rows = 12;
            let h = (rows + 1) as f32 * st.row_height + st.spacing.y * 2.0 + st.scrollbar_width.max(2.0) + 2.0;
            let area = ui.allocate(vec2(ui.available_width(), h));
            let (results, sel, reveal) = (&mut self.results, &mut self.sel, std::mem::take(&mut self.reveal));
            ui.scope_at(area, "find_results", |ui| {
                let t = Table::new("find_results", &cols).reveal(reveal.then_some(*sel)).show(ui, results.len(), |i| i == *sel, |i| {
                    let r = &results[i];
                    let mut v: Vec<guirust::ui::Cell> = vec![r.name.as_str().into(), RichText::new(r.folder.as_str()).color(c.text_dim).into(), r.size.as_str().into(), r.date.as_str().into()];
                    if dups {
                        v.insert(0, r.hit.group.to_string().into());
                    }
                    v
                });
                if let Some(i) = t.clicked {
                    *sel = i;
                }
                if let Some(i) = t.double_clicked {
                    *sel = i;
                    goto = true;
                }
                if t.sort_changed {
                    if let Some(s) = t.sort {
                        let k = s.column - usize::from(dups);
                        results.sort_by(|a, b| {
                            let o = match k {
                                0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                                1 => a.folder.to_lowercase().cmp(&b.folder.to_lowercase()),
                                2 => a.hit.size.cmp(&b.hit.size),
                                3 => a.hit.mtime.cmp(&b.hit.mtime),
                                _ => a.hit.group.cmp(&b.hit.group),
                            };
                            if s.ascending { o } else { o.reverse() }
                        });
                    }
                }
            });
            ui.horizontal(|ui| {
                let any = !self.results.is_empty();
                ui.set_enabled(any);
                goto |= ui.button(tr("find_goto")).clicked;
                feed |= ui.button(tr("find_feed")).clicked;
                ui.set_enabled(true);
                if ui.button(tr("close")).clicked {
                    out = Out::Close;
                }
            });
        });
        if start && !self.f.dir.trim().is_empty() {
            self.start(rp);
        } else if goto {
            if let Some(r) = self.results.get(self.sel) {
                out = Out::Goto(r.hit.path.clone());
            }
        } else if feed {
            self.stop();
            out = Out::Feed(self.results.iter().map(|r| r.hit.path.clone()).collect());
        }
        // Esc stops a running search first, then closes.
        let esc = ui.input().key_pressed(&Key::Named(NamedKey::Escape)) && !first;
        if esc && running {
            self.stop();
        } else if esc || !open {
            out = Out::Close;
        }
        if matches!(out, Out::Close | Out::Goto(_) | Out::Feed(_)) {
            self.stop();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(dir: &Path) -> Form {
        Form::new(dir)
    }

    /// Runs a search to the end and returns the file names found, sorted.
    fn run(f: &Form) -> Vec<String> {
        let q = f.query(&[]).unwrap_or_else(|e| panic!("{e}"));
        let found = Mutex::new(Vec::new());
        search(&q, &found, &AtomicBool::new(false), &AtomicU64::new(0), &|| {});
        let mut v: Vec<String> = found.into_inner().unwrap().iter().map(|h| h.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn content_options() {
        let dir = std::env::temp_dir().join(format!("sc_find_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
        // A match across the 1 MB read boundary.
        let mut big = vec![b' '; (1 << 20) - 3];
        big.extend(b"HeLLo world");
        std::fs::write(dir.join("big.bin"), &big).unwrap();
        std::fs::write(dir.join("a.txt"), "say hello there").unwrap();
        std::fs::write(dir.join("b.txt"), "othello").unwrap();
        std::fs::write(dir.join("sub/c.txt"), "xx ÁRVÍZTŰRŐ yy").unwrap();
        let utf16: Vec<u8> = "\u{feff}Hello UTF-16".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        std::fs::write(dir.join("sub/deep/d.txt"), utf16).unwrap();
        std::fs::write(dir.join("e.dat"), [0u8, 0xDE, 0xAD, 0xBE, 0xEF, 1]).unwrap();
        let mut f = form(&dir);
        f.text = "hello".into();
        assert_eq!(run(&f), ["a.txt", "b.txt", "big.bin"]);
        f.words = true;
        assert_eq!(run(&f), ["a.txt", "big.bin"], "whole words");
        f.words = false;
        f.case = true;
        assert_eq!(run(&f), ["a.txt", "b.txt"], "case sensitive");
        f.case = false;
        f.utf16 = true;
        assert_eq!(run(&f), ["a.txt", "b.txt", "big.bin", "d.txt"], "UTF-16");
        f.utf16 = false;
        f.text = "árvíztűrő".into();
        assert_eq!(run(&f), ["c.txt"], "non-ASCII without case");
        f.text = r"h[a-z]+o\b".into();
        f.regex = true;
        assert_eq!(run(&f), ["a.txt", "b.txt", "big.bin"], "regex");
        f.regex = false;
        f.text = "de ad be ef".into();
        f.hex = true;
        assert_eq!(run(&f), ["e.dat"], "hex");
        f.hex = false;
        f.text = "hello".into();
        f.not = true;
        f.mask = "*.txt".into();
        assert_eq!(run(&f), ["c.txt", "d.txt"], "NOT containing");
        f.not = false;
        f.text.clear();
        f.depth = 1;
        assert_eq!(run(&f), ["a.txt", "b.txt"], "this folder only");
        f.depth = 2;
        assert_eq!(run(&f), ["a.txt", "b.txt", "c.txt"], "one level below");
        f.text = "zz[".into();
        f.regex = true;
        assert!(f.query(&[]).is_err(), "a bad regex is reported");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_reads_only_on_internal_flash() {
        use crate::volume::Kind;
        assert!(readers(Some(Kind::Nvme)) > 1 || std::thread::available_parallelism().map_or(1, |n| n.get()) == 1);
        assert_eq!(readers(Some(Kind::Nvme)), readers(Some(Kind::Ssd)));
        for k in [Kind::Hdd, Kind::ExtNvme, Kind::ExtSsd, Kind::ExtHdd, Kind::Usb, Kind::Card, Kind::Optical, Kind::Network, Kind::Virtual, Kind::Unknown] {
            assert_eq!(readers(Some(k)), 1, "{k:?}");
        }
        assert_eq!(readers(None), 1);
    }

    #[test]
    fn metadata_filters_and_duplicates() {
        let dir = std::env::temp_dir().join(format!("sc_find_meta_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("x")).unwrap();
        std::fs::create_dir_all(dir.join("y")).unwrap();
        std::fs::write(dir.join("x/same.txt"), "12345").unwrap();
        std::fs::write(dir.join("y/same.txt"), "12345").unwrap();
        std::fs::write(dir.join("y/other.txt"), "54321").unwrap();
        std::fs::write(dir.join("big.bin"), vec![0u8; 3 << 20]).unwrap();
        let old = dir.join("old.txt");
        std::fs::write(&old, "1").unwrap();
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(SystemTime::now() - Duration::from_secs(10 * 86400)).unwrap();
        let mut f = form(&dir);
        f.size = true;
        f.size_op = 1;
        f.size_n = "2".into();
        assert_eq!(run(&f), ["big.bin"], "at least 2 MB");
        f.size_op = 0;
        f.size_n = "3".into();
        assert_eq!(run(&f), ["big.bin"], "= 3 MB");
        f.size = false;
        f.older = true;
        f.older_n = "5".into();
        assert_eq!(run(&f), ["old.txt"], "older than 5 days");
        f.older = false;
        f.newer = true;
        assert!(!run(&f).contains(&"old.txt".to_string()), "newer than 5 days");
        f.newer = false;
        f.attrs[3] = 1;
        assert_eq!(run(&f), ["x", "y"], "folders only");
        f.attrs[3] = 0;
        // Same size: three files; same content too: the two copies.
        f.mask = "*.txt".into();
        f.dups = true;
        f.dup_name = false;
        assert_eq!(run(&f), ["other.txt", "same.txt", "same.txt"]);
        f.dup_content = true;
        assert_eq!(run(&f), ["same.txt", "same.txt"]);
        f.size_n = "x".into();
        f.size = true;
        assert!(f.query(&[]).is_err(), "a bad number is reported");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
