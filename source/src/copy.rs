//! Copy / move engine (F5 / F6), after .develop/docs/copy-engine.md.
//! Plan first, then execute. Conflicts and errors never stop the other items: a
//! conflicting file waits for its answer while the rest goes on; failures are
//! retried, then listed in the report.

use crate::cache::{Feed, Take};
use crate::i18n::{tr, trf};
use crate::ops::Progress;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// What to do with a file that already exists at the target.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Overwrite,
    Skip,
    /// Overwrite only when the existing file is older.
    OverwriteOlder,
    /// Copy under a free name: "name (2).ext".
    Rename,
}

/// Which timestamp the overwrite rules compare.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DateKind {
    Modified,
    Created,
    Accessed,
}

/// One cell of the rule grid.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Do {
    Ask,
    Overwrite,
    Skip,
    Rename,
}

/// What to do with an existing file, by date (rows: newer, older, same date) and
/// size (columns: larger, smaller, same size) of the new file. Same date and size
/// first compares the content; equal files are skipped, different ones use [2][2].
#[derive(Clone, PartialEq, Debug)]
pub struct Grid {
    pub date: DateKind,
    pub cells: [[Do; 3]; 3],
}

impl Default for Grid {
    fn default() -> Self {
        Grid { date: DateKind::Modified, cells: [[Do::Ask; 3]; 3] }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct ExtRule {
    /// "*.tmp *.log"
    pub patterns: String,
    pub grid: Grid,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Ignore {
    /// File or folder name pattern; a trailing `\` or `/` matches folders only.
    pub pattern: String,
    /// Leave an empty placeholder (same name, date and attributes) on the target.
    pub dummy: bool,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct RuleSet {
    pub name: String,
    pub grid: Grid,
    pub ext: Vec<ExtRule>,
    pub ignore: Vec<Ignore>,
}

impl RuleSet {
    pub fn new(name: &str) -> Self {
        RuleSet { name: name.into(), grid: Grid::default(), ext: Vec::new(), ignore: Vec::new() }
    }

    /// The grid of the first extension rule matching `name`, else the general one.
    fn grid_for(&self, name: &str) -> &Grid {
        let name = name.to_lowercase();
        self.ext
            .iter()
            .find(|r| r.patterns.split([' ', ';', ',']).filter(|p| !p.is_empty()).any(|p| crate::util::wild_match(&p.to_lowercase(), &name)))
            .map_or(&self.grid, |r| &r.grid)
    }

    fn ignored(&self, name: &str, dir: bool) -> Option<&Ignore> {
        let name = name.to_lowercase();
        self.ignore.iter().find(|i| {
            let p = i.pattern.trim();
            let dir_only = p.ends_with(['\\', '/']);
            let p = p.trim_end_matches(['\\', '/']).to_lowercase();
            !p.is_empty() && (dir || !dir_only) && crate::util::wild_match(&p, &name)
        })
    }
}

/// All saved rule sets (`config/copyrules.ini`); the last used is the default.
pub struct RuleBook {
    pub sets: Vec<RuleSet>,
    pub current: usize,
}

fn rules_path() -> PathBuf {
    crate::util::config_file("copyrules.ini")
}

const DO: [(Do, char); 4] = [(Do::Ask, 'A'), (Do::Overwrite, 'O'), (Do::Skip, 'S'), (Do::Rename, 'R')];
const DATE: [(DateKind, char); 3] = [(DateKind::Modified, 'M'), (DateKind::Created, 'C'), (DateKind::Accessed, 'A')];

/// "M:AOA,SSA,AAA"
fn grid_str(g: &Grid) -> String {
    let d = DATE.iter().find(|x| x.0 == g.date).map_or('M', |x| x.1);
    let rows: Vec<String> = g.cells.iter().map(|r| r.iter().map(|c| DO.iter().find(|x| x.0 == *c).map_or('A', |x| x.1)).collect()).collect();
    format!("{d}:{}", rows.join(","))
}

fn parse_grid(s: &str) -> Grid {
    let mut g = Grid::default();
    let (d, rest) = s.split_once(':').unwrap_or(("M", s));
    g.date = DATE.iter().find(|x| d.starts_with(x.1)).map_or(DateKind::Modified, |x| x.0);
    for (r, row) in rest.split(',').take(3).enumerate() {
        for (c, ch) in row.chars().take(3).enumerate() {
            g.cells[r][c] = DO.iter().find(|x| x.1 == ch).map_or(Do::Ask, |x| x.0);
        }
    }
    g
}

impl RuleBook {
    pub fn load() -> Self {
        let mut book = RuleBook { sets: Vec::new(), current: 0 };
        let mut current = String::new();
        if let Ok(text) = fs::read_to_string(rules_path()) {
            for line in text.lines().map(str::trim) {
                if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                    book.sets.push(RuleSet::new(name));
                    continue;
                }
                let Some((k, v)) = line.split_once('=') else { continue };
                let (k, v) = (k.trim(), v.trim());
                if k == "current" {
                    current = v.into();
                    continue;
                }
                let Some(set) = book.sets.last_mut() else { continue };
                match k {
                    "grid" => set.grid = parse_grid(v),
                    "ext" => {
                        let (g, pats) = v.split_once('|').unwrap_or((v, ""));
                        set.ext.push(ExtRule { patterns: pats.into(), grid: parse_grid(g) });
                    }
                    "ignore" => {
                        let (d, pat) = v.split_once('|').unwrap_or(("0", v));
                        set.ignore.push(Ignore { pattern: pat.into(), dummy: d == "1" });
                    }
                    _ => {}
                }
            }
        }
        if book.sets.is_empty() {
            book.sets.push(RuleSet::new("Default"));
        }
        book.current = book.sets.iter().position(|s| s.name == current).unwrap_or(0);
        book
    }

    pub fn save(&self) {
        let mut t = format!("current={}\n", self.current().name);
        for s in &self.sets {
            t.push_str(&format!("\n[{}]\ngrid={}\n", s.name, grid_str(&s.grid)));
            for e in &s.ext {
                t.push_str(&format!("ext={}|{}\n", grid_str(&e.grid), e.patterns));
            }
            for i in &s.ignore {
                t.push_str(&format!("ignore={}|{}\n", u8::from(i.dummy), i.pattern));
            }
        }
        let _ = fs::write(rules_path(), t);
    }

    pub fn current(&self) -> &RuleSet {
        &self.sets[self.current.min(self.sets.len() - 1)]
    }
}

/// Checking a copied file.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Verify {
    Off,
    /// The copy is read back and compared with the source.
    #[default]
    Normal,
    /// As Normal, but the copy is flushed to the disk first, so the read-back does
    /// not come only from the write cache.
    Strict,
}

/// Preferences → Copy. Kept in `sloppydisk.ini` (`copy_*` keys).
#[derive(Clone, PartialEq, Debug)]
pub struct Tuning {
    /// MB/s per job; 0 = no limit. Changeable per job in the progress window.
    pub speed_limit: u32,
    pub verify: Verify,
    /// Files above this size (MB) are not verified; 0 = all.
    pub verify_max_mb: u32,
    /// Smart Cache: bucket size (0: off) and largest file through it, in MB.
    pub cache_mb: u32,
    pub cache_file_mb: u32,
    /// A drive counts as slow by its measured speed against the target's, not by its type.
    pub cache_by_speed: bool,
    /// From the job's options (not a preference): copy the ACL.
    pub permissions: bool,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning { speed_limit: 0, verify: Verify::Off, verify_max_mb: 0, cache_mb: 4000, cache_file_mb: 16, cache_by_speed: false, permissions: false }
    }
}

const VERIFY: [(Verify, &str); 3] = [(Verify::Off, "off"), (Verify::Normal, "normal"), (Verify::Strict, "strict")];

impl Tuning {
    /// One `key=value` line of the ini; false if the key is not ours.
    pub fn load_kv(&mut self, k: &str, v: &str) -> bool {
        let n = || v.trim().parse::<u32>().unwrap_or(0);
        match k {
            "copy_speed_limit" => self.speed_limit = n(),
            "copy_verify" => self.verify = VERIFY.iter().find(|x| x.1 == v.trim()).map_or(Verify::Off, |x| x.0),
            "copy_verify_max_mb" => self.verify_max_mb = n(),
            "copy_cache_mb" => self.cache_mb = n(),
            "copy_cache_file_mb" => self.cache_file_mb = n(),
            "copy_cache_by_speed" => self.cache_by_speed = n() == 1,
            _ => return false,
        }
        true
    }

    /// The ini lines, newline-terminated.
    pub fn ini(&self) -> String {
        let v = VERIFY.iter().find(|x| x.0 == self.verify).map_or("off", |x| x.1);
        format!(
            "copy_speed_limit={}\ncopy_verify={v}\ncopy_verify_max_mb={}\ncopy_cache_mb={}\ncopy_cache_file_mb={}\ncopy_cache_by_speed={}\n",
            self.speed_limit, self.verify_max_mb, self.cache_mb, self.cache_file_mb, self.cache_by_speed as u8
        )
    }

}

static TUNING: Mutex<Option<Tuning>> = Mutex::new(None);

/// The app's current copy preferences; new jobs take them at start.
pub fn set_tuning(t: Tuning) {
    crate::cache::set_limits(t.cache_mb, t.cache_file_mb);
    *lock(&TUNING) = Some(t);
}

pub fn tuning() -> Tuning {
    lock(&TUNING).clone().unwrap_or_default()
}

pub struct Conflict {
    pub id: u64,
    pub src: PathBuf,
    pub dst: PathBuf,
    /// (size, modified) of the new and of the existing file.
    pub new: (u64, Option<SystemTime>),
    pub old: (u64, Option<SystemTime>),
}

/// State shared between a copy job and the UI.
#[derive(Default)]
pub struct Shared {
    pub paused: AtomicBool,
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
    pub file_total: AtomicU64,
    pub file_done: AtomicU64,
    /// Bytes really copied: skipped and identical files count in `Progress::done` only.
    pub copied: AtomicU64,
    /// The system may copy on the server or clone blocks: that needs its cached copy.
    cloning: AtomicBool,
    /// Answer for every remaining conflict; None: ask each one.
    pub policy: Mutex<Option<Act>>,
    /// Conflicts waiting for the user, oldest first.
    pub conflicts: Mutex<Vec<Conflict>>,
    pub answers: Mutex<Vec<(u64, Act)>>,
    /// Items not done, with the reason; shown in the summary.
    pub report: Mutex<Vec<(PathBuf, String)>>,
    /// Top-level sources with any item not done: they stay marked in the panel.
    pub failed: Mutex<Vec<PathBuf>>,
    /// Delete: the programs that hold items not done.
    pub holders: Mutex<Vec<crate::locks::Program>>,
    /// Set while the job waits for something only the user can fix (disk full).
    pub notice: Mutex<String>,
    /// The job's rules; editable while it runs (remaining items, waiting questions).
    pub rules: Mutex<RuleSet>,
    pub rules_gen: AtomicU64,
    /// The tree is still being walked: totals still grow.
    pub planning: AtomicBool,
    /// Bytes per second; 0 = no limit. Changeable while the job runs.
    pub limit: AtomicU64,
    /// Held back by the queue (its device takes fewer jobs now): waits like a pause.
    pub parked: AtomicBool,
    /// Set by the queue before the start: the job shares its slow source drive.
    pub cache: Mutex<Option<CacheUse>>,
    feed: Mutex<Option<Arc<Feed>>>,
    /// It stands in line for its slow source drive.
    pub in_line: AtomicBool,
    /// It compares or checks files: no progress, but no standstill.
    pub checking: AtomicBool,
    /// Everything else is done: only unanswered conflicts are left.
    pub asking: AtomicBool,
    /// Per top-level source: bytes done and its own speed limit.
    pub roots: Mutex<Vec<Root>>,
    /// The source the executor works on, and the one the file in transfer belongs to
    /// (they differ while a late answer is carried out).
    pub root_now: AtomicU64,
    file_root: AtomicU64,
    /// Token bucket for the limit: (last refill, bytes allowed now).
    bucket: Mutex<Option<(Instant, f64)>>,
    tuning: Mutex<Tuning>,
    /// Largest file the target file system takes (FAT32: 4 GB - 1); 0 = no limit.
    max_file: AtomicU64,
}

/// How a job joins the Smart Cache.
pub struct CacheUse {
    /// The slow drive's device key, and the job's id.
    pub key: String,
    pub id: u64,
    /// The finished copies may serve other jobs (fast target).
    pub twins: bool,
    /// The slow drive is a network share.
    pub network: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Root {
    pub done: u64,
    /// Bytes per second; 0 = no limit. The stricter of this and the job's limit applies.
    pub limit: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    pub fn answer(&self, id: u64, act: Act, all: bool) {
        if all {
            *lock(&self.policy) = Some(act);
        }
        lock(&self.answers).push((id, act));
    }
    /// The speed limit of source `root`, for the files of it not copied yet.
    pub fn set_root_limit(&self, root: usize, limit: u64) {
        let mut r = lock(&self.roots);
        if r.len() <= root {
            r.resize(root + 1, Root::default());
        }
        r[root].limit = limit;
    }
    /// Any speed limit is set: the job's pace says nothing about its devices.
    pub fn limited(&self) -> bool {
        self.limit.load(Ordering::Relaxed) > 0 || lock(&self.roots).iter().any(|r| r.limit > 0)
    }
    fn root_done(&self, root: usize, add: u64, sub: u64) {
        let mut r = lock(&self.roots);
        if r.len() <= root {
            r.resize(root + 1, Root::default());
        }
        r[root].done = (r[root].done + add).saturating_sub(sub);
    }
    fn feed(&self) -> Option<Arc<Feed>> {
        lock(&self.feed).clone()
    }
    /// Waits as long as the speed limit asks after `n` bytes were written.
    fn throttle(&self, n: u64) {
        let own = lock(&self.roots).get(self.file_root.load(Ordering::Relaxed) as usize).map_or(0, |r| r.limit);
        let limit = match (self.limit.load(Ordering::Relaxed), own) {
            (0, l) | (l, 0) => l,
            (a, b) => a.min(b),
        } as f64;
        if limit <= 0.0 {
            *lock(&self.bucket) = None;
            return;
        }
        let wait = {
            let mut b = lock(&self.bucket);
            let now = Instant::now();
            let (t, tokens) = b.get_or_insert((now, limit));
            // At most one second of burst.
            *tokens = (*tokens + now.duration_since(*t).as_secs_f64() * limit).min(limit) - n as f64;
            *t = now;
            if *tokens < 0.0 { -*tokens / limit } else { 0.0 }
        };
        if wait > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait.min(5.0)));
        }
    }

    pub fn rules(&self) -> RuleSet {
        lock(&self.rules).clone()
    }
    /// New rules for the rest of the job; open questions they decide are answered.
    pub fn set_rules(&self, r: RuleSet) {
        *lock(&self.rules) = r;
        self.rules_gen.fetch_add(1, Ordering::Relaxed);
    }
    /// Listed in the summary, but not a failure (ignored by a pattern).
    fn note(&self, path: &Path, why: String) {
        lock(&self.report).push((path.to_path_buf(), why));
    }

    pub fn held_by(&self, programs: Vec<crate::locks::Program>) {
        crate::locks::merge(&mut lock(&self.holders), programs);
    }

    pub fn problem(&self, path: &Path, root: &Path, why: String) {
        lock(&self.report).push((path.to_path_buf(), why));
        let mut f = lock(&self.failed);
        if !f.iter().any(|r| r == root) {
            f.push(root.to_path_buf());
        }
    }
}

struct Item {
    src: PathBuf,
    dst: PathBuf,
    dir: bool,
    size: u64,
    root: usize,
    /// Ignored with a placeholder: an empty file/folder with the source's date.
    dummy: bool,
    /// A symbolic link (or junction): recreated as a link, never followed.
    link: bool,
}

/// F5/F6 dialog choices beyond the target folder.
#[derive(Clone, Default, Debug)]
pub struct Opts {
    /// New name for a single source ("report.txt"), or a mask for every file name
    /// ("*.bak": new extension, "old_*.*": prefix; `?` keeps one character).
    pub rename: Option<String>,
    /// "Only these": file masks ("*.jpg *.png"); empty = all. Folders are always walked.
    pub only: String,
    /// Verification for this job; None = the preference.
    pub verify: Option<Verify>,
    /// Copy what links point to instead of the links. A link back into its own
    /// ancestors is not followed (it would never end).
    pub follow_links: bool,
    /// Copy the access rights (Windows ACL) too; otherwise the copy inherits the
    /// target folder's rights, as Explorer does.
    pub permissions: bool,
}

impl Opts {
    fn mask(&self) -> Option<&str> {
        self.rename.as_deref().filter(|r| r.contains(['*', '?']))
    }
    fn wanted(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        let mut pats = self.only.split([' ', ';', ',']).filter(|p| !p.is_empty()).peekable();
        pats.peek().is_none() || pats.any(|p| crate::util::wild_match(&p.to_lowercase(), &name))
    }
}

/// Total Commander style rename mask: the parts before and after the last dot are
/// applied to the name's stem and extension; `*` is the whole original part, `?`
/// its character at that position.
pub fn apply_mask(mask: &str, name: &str) -> String {
    let split = |s: &str| -> (String, Option<String>) {
        match s.rfind('.') {
            Some(i) if i > 0 => (s[..i].to_string(), Some(s[i + 1..].to_string())),
            _ => (s.to_string(), None),
        }
    };
    let part = |m: &str, orig: &str| -> String {
        let oc: Vec<char> = orig.chars().collect();
        let mut out = String::new();
        for (i, c) in m.chars().enumerate() {
            match c {
                '*' => out.push_str(orig),
                '?' => out.extend(oc.get(i)),
                c => out.push(c),
            }
        }
        out
    };
    // Without a dot the mask covers the whole name, extension included.
    if !mask.contains('.') {
        return part(mask, name);
    }
    let (ms, me) = split(mask);
    let (ns, ne) = split(name);
    let stem = part(&ms, &ns);
    match me {
        Some(me) => {
            let ext = part(&me, ne.as_deref().unwrap_or(""));
            if ext.is_empty() { stem } else { format!("{stem}.{ext}") }
        }
        None => stem,
    }
}

/// Job body for copy (move = false) or move of `sources` into the folder `dest`,
/// with the dialog's rename and filter.
pub fn job_with(sources: Vec<PathBuf>, dest: PathBuf, mv: bool, rules: RuleSet, opts: Opts) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
    move |p| {
        run(&sources, &dest, mv, &rules, &opts, p);
        let s = &p.engine;
        if p.cancel.load(Ordering::Relaxed) && lock(&s.report).is_empty() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")));
        }
        Ok(())
    }
}

fn run(sources: &[PathBuf], dest: &Path, mv: bool, rules: &RuleSet, opts: &Opts, p: &Progress) {
    let s = &p.engine;
    *lock(&s.rules) = rules.clone();
    let mut t = tuning();
    t.verify = opts.verify.unwrap_or(t.verify);
    t.permissions = opts.permissions;
    // A limit set in the progress window before the start wins.
    if s.limit.load(Ordering::Relaxed) == 0 {
        s.limit.store(t.speed_limit as u64 * 1_000_000, Ordering::Relaxed);
    }
    *lock(&s.tuning) = t;
    *lock(&s.feed) = lock(&s.cache).take().map(|c| {
        let f = Feed::join(&c.key, c.id, c.twins);
        if c.network {
            f.network();
        }
        Arc::new(f)
    });
    let to = crate::volume::of(dest);
    s.max_file.store(to.as_ref().and_then(|v| v.max_file()).unwrap_or(0), Ordering::Relaxed);
    let clones = to.is_some_and(|v| (v.kind == crate::volume::Kind::Network || v.fs == "ReFS") && sources.iter().any(|s| crate::volume::of(s).is_some_and(|f| f.id == v.id)));
    s.cloning.store(clones, Ordering::Relaxed);
    // A target that takes no files fails here once, not once per file.
    if let Err(e) = writable(dest) {
        for src in sources {
            s.problem(src, src, trf("err_not_writable", &[&dest.to_string_lossy(), &e.to_string()]));
        }
        lock(&s.feed).take();
        return;
    }
    s.planning.store(true, Ordering::Relaxed);
    // The tree is walked on its own thread and copying starts with the first item:
    // a big tree does not wait for the whole walk. Totals grow while it walks.
    let (tx, rx) = std::sync::mpsc::channel::<Item>();
    std::thread::scope(|sc| {
        sc.spawn(move || {
            walk(sources, dest, mv, rules, opts, p, &tx);
            s.planning.store(false, Ordering::Relaxed);
            // The size is known now: warn (not stop) when it will not fit. Only the
            // data still to write counts; a move within the volume needs no room.
            let need = p.total.load(Ordering::Relaxed).saturating_sub(p.done.load(Ordering::Relaxed));
            if let Some((free, _)) = crate::util::disk_space(dest) {
                let mut n = lock(&s.notice);
                if need > free && n.is_empty() {
                    *n = trf("low_space", &[&crate::util::fmt_size(need), &crate::util::fmt_size(free)]);
                }
            }
        });
        execute(rx, sources, mv, p);
    });
    lock(&s.feed).take();
    s.planning.store(false, Ordering::Relaxed);
    p.total.fetch_max(1, Ordering::Relaxed);
}

fn walk(sources: &[PathBuf], dest: &Path, mv: bool, rules: &RuleSet, opts: &Opts, p: &Progress, tx: &std::sync::mpsc::Sender<Item>) {
    let s = &p.engine;
    // Compared in canonical form: "C:\Foo" and "c:\foo" are the same folder on
    // Windows, and a file must never be compared with (and then deleted as) itself.
    let dest_canon = fs::canonicalize(dest).unwrap_or_else(|_| dest.to_path_buf());
    for (root, src) in sources.iter().enumerate() {
        let Some(name) = src.file_name() else { continue };
        // A plain new name applies to a single source (rename while copying).
        let name = match &opts.rename {
            Some(r) if sources.len() == 1 && opts.mask().is_none() && !r.trim().is_empty() => std::ffi::OsString::from(r.trim()),
            _ => name.to_os_string(),
        };
        let dst = dest.join(&name);
        let Ok(md) = fs::symlink_metadata(src) else {
            s.problem(src, src, tr("err_missing").into());
            continue;
        };
        // Copy onto itself (F5 into its own folder): a copy under a free name, as
        // Explorer does. A move onto itself has nothing to do.
        let dst = if dst == *src || same_file(src, &dst) {
            if mv {
                s.problem(src, src, trf("err_same", &[&src.to_string_lossy()]));
                continue;
            }
            free_name(&dst)
        } else {
            dst
        };
        let src_canon = fs::canonicalize(src).unwrap_or_else(|_| src.clone());
        if md.is_dir() && (dst.starts_with(src) || dest_canon.join(&name).starts_with(&src_canon)) {
            s.problem(src, src, trf("err_into_self", &[&src.to_string_lossy()]));
            continue;
        }
        // Same volume: one rename moves the whole tree, no data moves (not with an
        // ignore list: ignored items must stay behind).
        // Not with a filter or a mask over a folder: those decide file by file.
        let whole = rules.ignore.is_empty() && opts.only.trim().is_empty() && (md.is_file() || opts.mask().is_none());
        let target = match opts.mask() {
            Some(m) if md.is_file() => dst.with_file_name(apply_mask(m, &name.to_string_lossy())),
            _ => dst.clone(),
        };
        if mv && whole && win::rename_new(src, &target).is_ok() {
            continue;
        }
        if !plan(src, &dst, root, rules, opts, p, tx) {
            return;
        }
    }
}

fn execute(rx: std::sync::mpsc::Receiver<Item>, sources: &[PathBuf], mv: bool, p: &Progress) {
    let s = &p.engine;
    let mut items: Vec<Item> = Vec::new();
    // Folders that could not be created: their content is skipped silently.
    let mut dead: Vec<PathBuf> = Vec::new();
    let mut waiting: Vec<(u64, usize)> = Vec::new();
    let mut gen = s.rules_gen.load(Ordering::Relaxed);
    for it in rx {
        if p.cancel.load(Ordering::Relaxed) {
            break;
        }
        items.push(it);
        let idx = items.len() - 1;
        step(&items, idx, &mut dead, &mut waiting, sources, mv, p);
        if let Some(f) = s.feed() {
            f.release(&items[idx].src);
        }
        // Answers given meanwhile are carried out now, not after the last file.
        if !waiting.is_empty() {
            settle(&items, &mut waiting, &mut gen, sources, mv, p);
        }
    }

    // The open questions: wait for the answers (or a new "all" answer, or edited rules).
    while !waiting.is_empty() && !p.cancel.load(Ordering::Relaxed) {
        s.asking.store(true, Ordering::Relaxed);
        // The answers are carried out once the queue lets the job back on its devices.
        if !s.parked.load(Ordering::Relaxed) {
            settle(&items, &mut waiting, &mut gen, sources, mv, p);
        }
        if !waiting.is_empty() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    s.asking.store(false, Ordering::Relaxed);
    lock(&s.conflicts).clear();

    // Folder dates last (writing the content changes them); a moved folder goes
    // only when it is empty, so whatever was left out stays with its folder.
    for it in items.iter().rev().filter(|i| i.dir) {
        if let Ok(t) = fs::metadata(&it.src).and_then(|m| m.modified()) {
            set_dir_time(&it.dst, t);
        }
        if mv {
            let _ = fs::remove_dir(&it.src);
        }
    }
}

/// Copies one planned item, or queues it as a question when its target exists.
fn step(items: &[Item], idx: usize, dead: &mut Vec<PathBuf>, waiting: &mut Vec<(u64, usize)>, sources: &[PathBuf], mv: bool, p: &Progress) {
    let s = &p.engine;
    let it = &items[idx];
    s.root_now.store(it.root as u64, Ordering::Relaxed);
    if dead.iter().any(|d| it.dst.starts_with(d)) {
        return;
    }
    if it.dummy {
        make_dummy(it);
        return;
    }
    if let Some(why) = bad_name(&it.dst) {
        s.problem(&it.src, &sources[it.root], why);
        if it.dir {
            dead.push(it.dst.clone());
        } else {
            done_file(it, p);
        }
        return;
    }
    if it.dir {
        if let Err(e) = fs::create_dir_all(&it.dst) {
            s.problem(&it.src, &sources[it.root], e.to_string());
            dead.push(it.dst.clone());
        }
        return;
    }
    let max = s.max_file.load(Ordering::Relaxed);
    if max > 0 && it.size > max {
        s.problem(&it.src, &sources[it.root], tr("err_fat32").into());
        done_file(it, p);
        return;
    }
    let old = match fs::symlink_metadata(&it.dst) {
        Ok(old) => old,
        Err(_) => {
            if transfer(it, &it.dst, true, mv, sources, p) {
                return;
            }
            // Something else made the target meanwhile: a conflict like any other.
            match fs::symlink_metadata(&it.dst) {
                Ok(old) => old,
                Err(e) => {
                    s.problem(&it.src, &sources[it.root], e.to_string());
                    done_file(it, p);
                    return;
                }
            }
        }
    };
    let new = (it.size, fs::metadata(&it.src).and_then(|m| m.modified()).ok());
    let old = (old.len(), old.modified().ok());
    // Same size and date: compare the content; equal files need no copy.
    if new.0 == old.0 && same_time(new.1, old.1) && {
        let turn = my_turn(p);
        if let Some(t) = &turn {
            t.check();
        }
        let _busy = Checking::on(p);
        same_content(&it.src, &it.dst)
    } {
        done_file(it, p);
        if mv {
            remove_src(it, sources, p);
        }
        return;
    }
    let policy = *lock(&s.policy);
    let rule = policy.or_else(|| rule_act(&lock(&s.rules), it));
    match rule {
        Some(act) => resolve(it, act, mv, sources, p),
        None => {
            let id = idx as u64;
            lock(&s.conflicts).push(Conflict { id, src: it.src.clone(), dst: it.dst.clone(), new, old });
            waiting.push((id, idx));
        }
    }
}

/// Carries out the waiting questions decided since the last call.
fn settle(items: &[Item], waiting: &mut Vec<(u64, usize)>, gen: &mut u64, sources: &[PathBuf], mv: bool, p: &Progress) {
    let s = &p.engine;
    let answers = std::mem::take(&mut *lock(&s.answers));
    let policy = *lock(&s.policy);
    // Rules are checked again only when they changed (each check stats both files).
    let now_gen = s.rules_gen.load(Ordering::Relaxed);
    let rules = (now_gen != *gen).then(|| s.rules());
    *gen = now_gen;
    if answers.is_empty() && policy.is_none() && rules.is_none() {
        return;
    }
    s.asking.store(false, Ordering::Relaxed);
    waiting.retain(|&(id, idx)| {
        let act = answers.iter().find(|a| a.0 == id).map(|a| a.1).or(policy);
        let act = act.or_else(|| rules.as_ref().and_then(|r| rule_act(r, &items[idx])));
        let Some(act) = act else { return true };
        lock(&s.conflicts).retain(|c| c.id != id);
        resolve(&items[idx], act, mv, sources, p);
        false
    });
}

/// Walks one source into the channel; false when the job was cancelled or the
/// copying side is gone.
fn plan(src: &Path, dst: &Path, root: usize, rules: &RuleSet, opts: &Opts, p: &Progress, tx: &std::sync::mpsc::Sender<Item>) -> bool {
    if p.cancel.load(Ordering::Relaxed) {
        return false;
    }
    let s = &p.engine;
    let Ok(mut md) = fs::symlink_metadata(src) else { return true };
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if opts.follow_links && md.file_type().is_symlink() {
        // A broken link stays a link.
        if let Ok(real) = fs::metadata(src) {
            if real.is_dir() && link_loop(src) {
                s.note(src, tr("link_loop").into());
                return true;
            }
            md = real;
        }
    }
    let send = |it: Item| {
        if !it.dir && !it.dummy {
            p.total.fetch_add(it.size, Ordering::Relaxed);
            s.files_total.fetch_add(1, Ordering::Relaxed);
            if let Some(f) = s.feed().filter(|_| !it.link) {
                f.plan(&it.src, it.size);
            }
        }
        tx.send(it).is_ok()
    };
    // An ignored folder is not even walked.
    if let Some(ig) = rules.ignored(&name, md.is_dir()) {
        s.note(src, trf("ignored_by", &[&ig.pattern]));
        return !ig.dummy || send(Item { src: src.into(), dst: dst.into(), dir: md.is_dir(), size: 0, root, dummy: true, link: false });
    }
    if md.file_type().is_symlink() {
        send(Item { src: src.into(), dst: dst.into(), dir: false, size: 0, root, dummy: false, link: true })
    } else if md.is_dir() {
        if !send(Item { src: src.into(), dst: dst.into(), dir: true, size: 0, root, dummy: false, link: false }) {
            return false;
        }
        if let Ok(rd) = fs::read_dir(src) {
            let mut names: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
            names.sort();
            for n in names {
                if !plan(&src.join(&n), &dst.join(&n), root, rules, opts, p, tx) {
                    return false;
                }
            }
        }
        true
    } else {
        let src_name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !opts.wanted(&src_name) {
            return true;
        }
        let dst = opts.mask().map_or(dst.to_path_buf(), |m| dst.with_file_name(apply_mask(m, &name)));
        send(Item { src: src.into(), dst, dir: false, size: md.len(), root, dummy: false, link: false })
    }
}

/// The rule grid's answer for an existing target; None: ask the user.
fn rule_act(rules: &RuleSet, it: &Item) -> Option<Act> {
    let name = it.src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let g = rules.grid_for(&name);
    let (a, b) = (fs::symlink_metadata(&it.src).ok()?, fs::symlink_metadata(&it.dst).ok()?);
    let t = |m: &fs::Metadata| match g.date {
        DateKind::Modified => m.modified(),
        DateKind::Created => m.created(),
        DateKind::Accessed => m.accessed(),
    }
    .ok();
    let tol = Duration::from_secs(2);
    let row = match (t(&a), t(&b)) {
        (Some(x), Some(y)) if x > y + tol => 0,
        (Some(x), Some(y)) if x + tol < y => 1,
        _ => 2,
    };
    let col = match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Greater => 0,
        std::cmp::Ordering::Less => 1,
        std::cmp::Ordering::Equal => 2,
    };
    match g.cells[row][col] {
        Do::Ask => None,
        Do::Overwrite => Some(Act::Overwrite),
        Do::Skip => Some(Act::Skip),
        Do::Rename => Some(Act::Rename),
    }
}

/// Empty file (or folder) in place of an ignored one, with its date and attributes.
fn make_dummy(it: &Item) {
    let Ok(md) = fs::metadata(&it.src) else { return };
    if it.dir {
        let _ = fs::create_dir_all(&it.dst);
        if let Ok(t) = md.modified() {
            set_dir_time(&it.dst, t);
        }
        return;
    }
    if fs::symlink_metadata(&it.dst).is_ok() {
        return;
    }
    if let Ok(f) = fs::File::create(&it.dst) {
        if let Ok(t) = md.modified() {
            let _ = f.set_modified(t);
        }
        drop(f);
        let _ = fs::set_permissions(&it.dst, md.permissions());
    }
}

fn resolve(it: &Item, act: Act, mv: bool, sources: &[PathBuf], p: &Progress) {
    let newer = || {
        let t = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
        match (t(&it.src), t(&it.dst)) {
            (Some(a), Some(b)) => a > b + Duration::from_secs(2),
            _ => false,
        }
    };
    match act {
        Act::Overwrite => {
            transfer(it, &it.dst, false, mv, sources, p);
        }
        Act::OverwriteOlder if newer() => {
            transfer(it, &it.dst, false, mv, sources, p);
        }
        Act::Rename => {
            // Another job may take the free name first.
            if !(0..10).any(|_| transfer(it, &free_name(&it.dst), true, mv, sources, p)) {
                p.engine.problem(&it.src, &sources[it.root], io::Error::from_raw_os_error(ERROR_ALREADY_EXISTS).to_string());
                done_file(it, p);
            }
        }
        Act::Skip | Act::OverwriteOlder => {
            p.engine.problem(&it.src, &sources[it.root], tr("skipped").into());
            done_file(it, p);
        }
    }
}

const ERROR_ALREADY_EXISTS: i32 = 183;

/// Copies one file (retrying transient errors), then on move removes the source.
/// `fresh`: `dst` did not exist; false if it does by the end, then nothing is done.
fn transfer(it: &Item, dst: &Path, mut fresh: bool, mv: bool, sources: &[PathBuf], p: &Progress) -> bool {
    let s = &p.engine;
    set_current(p, &it.src);
    s.file_root.store(it.root as u64, Ordering::Relaxed);
    // Same volume: a rename is instant (also works into an existing folder).
    if mv && win::rename_new(&it.src, dst).is_ok() {
        done_file(it, p);
        return true;
    }
    let mut tries = 0;
    loop {
        let before = p.done.load(Ordering::Relaxed);
        let r = if it.link { copy_link(&it.src, dst, fresh) } else { copy_file(&it.src, dst, it.size, &mut fresh, p) };
        match r {
            Ok(()) => break,
            Err(e) if p.cancel.load(Ordering::Relaxed) => {
                let _ = e;
                return true;
            }
            Err(e) => {
                // Undo the partial progress of this attempt.
                let now = p.done.load(Ordering::Relaxed);
                p.done.fetch_sub(now.saturating_sub(before), Ordering::Relaxed);
                s.root_done(it.root, 0, now.saturating_sub(before));
                if fresh && e.kind() == io::ErrorKind::AlreadyExists {
                    return false;
                }
                if e.kind() == io::ErrorKind::StorageFull {
                    // Every later write would fail too: wait for the user to make room.
                    *lock(&s.notice) = trf("disk_full", &[&dst.to_string_lossy()]);
                    s.paused.store(true, Ordering::Relaxed);
                    wait_paused(p);
                    lock(&s.notice).clear();
                    continue;
                }
                tries += 1;
                if tries > 2 {
                    s.problem(&it.src, &sources[it.root], e.to_string());
                    s.files_done.fetch_add(1, Ordering::Relaxed);
                    return true;
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    }
    s.files_done.fetch_add(1, Ordering::Relaxed);
    if mv {
        remove_src(it, sources, p);
    }
    true
}

fn done_file(it: &Item, p: &Progress) {
    p.done.fetch_add(it.size, Ordering::Relaxed);
    p.engine.root_done(it.root, it.size, 0);
    p.engine.files_done.fetch_add(1, Ordering::Relaxed);
}

fn remove_src(it: &Item, sources: &[PathBuf], p: &Progress) {
    if let Err(e) = remove_file(&it.src) {
        p.engine.problem(&it.src, &sources[it.root], e.to_string());
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(|e| {
        let Ok(md) = fs::symlink_metadata(path) else { return Err(e) };
        // A directory link on Windows goes with remove_dir (the target stays).
        if md.file_type().is_symlink() && fs::remove_dir(path).is_ok() {
            return Ok(());
        }
        let mut perm = md.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = fs::set_permissions(path, perm);
        fs::remove_file(path)
    })
}

/// `Shared::checking` while it lives.
struct Checking<'a>(&'a Progress);

impl Checking<'_> {
    fn on(p: &Progress) -> Checking<'_> {
        p.engine.checking.store(true, Ordering::Relaxed);
        Checking(p)
    }
}

impl Drop for Checking<'_> {
    fn drop(&mut self) {
        self.0.engine.checking.store(false, Ordering::Relaxed);
    }
}

/// Holds the worker while its job is paused or sent back to the queue.
pub fn wait_paused(p: &Progress) {
    while held(p) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn held(p: &Progress) -> bool {
    let s = &p.engine;
    (s.paused.load(Ordering::Relaxed) || s.parked.load(Ordering::Relaxed)) && !p.cancel.load(Ordering::Relaxed)
}

/// `wait_paused` for a job at a slow drive: it never stands with the turn in hand.
/// `owed`: it had one and gave it up already.
fn wait_with_turn(turn: &mut Option<crate::cache::Turn>, mut owed: bool, p: &Progress) {
    loop {
        if held(p) {
            owed |= turn.take().is_some();
            wait_paused(p);
        }
        if !owed {
            return;
        }
        // Another pause may have come while it stood in line.
        *turn = my_turn(p);
        owed = false;
    }
}

/// The temporary name of a target, used by one copy at a time. One left behind by a
/// crash is used again.
struct Part(PathBuf);

/// The names in use, in lower case.
static PARTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

impl Part {
    fn of(dst: &Path) -> Part {
        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut used = lock(&PARTS);
        let mut n = 1;
        loop {
            let path = dst.with_file_name(if n == 1 { format!("{name}.sc-part") } else { format!("{name}.{n}.sc-part") });
            let key = path.to_string_lossy().to_lowercase();
            if !used.contains(&key) {
                used.push(key);
                return Part(path);
            }
            n += 1;
        }
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let key = self.0.to_string_lossy().to_lowercase();
        lock(&PARTS).retain(|p| *p != key);
    }
}

fn set_current(p: &Progress, path: &Path) {
    if let Ok(mut c) = p.current.lock() {
        c.clear();
        c.push_str(&path.to_string_lossy());
    }
}

/// Files from this size go past the system's write cache. All drives share that, so a
/// slow target fills it and stops the copies to fast ones; and from here on the data
/// is on the disk sooner without it (measured on NVMe and USB SSD).
const UNBUFFERED: u64 = 16_000_000;

/// Writes under a temporary name and renames at the end, so an interrupted copy
/// never leaves a half file under the real name. With verification on, the
/// temporary file is read back and compared before it gets the real name.
/// `fresh`: a target that exists by then is an error, not replaced; cleared once the
/// target is this copy, which a retry may replace.
fn copy_file(src: &Path, dst: &Path, len: u64, fresh: &mut bool, p: &Progress) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    let s = &p.engine;
    let t = lock(&s.tuning).clone();
    s.file_total.store(len, Ordering::Relaxed);
    s.file_done.store(0, Ordering::Relaxed);
    let part = Part::of(dst);
    let tmp = &part.0;
    let feed = s.feed();
    let res = (|| -> io::Result<()> {
        wait_paused(p);
        s.in_line.store(feed.is_some(), Ordering::Relaxed);
        let from = feed.as_ref().map(|f| f.take(src, &|| p.cancel.load(Ordering::Relaxed)));
        s.in_line.store(false, Ordering::Relaxed);
        let md = fs::metadata(src)?;
        // The CRC of what was read from the slow drive, and the file to compare with.
        let (mut crc, mut like, mut turn, mut checked) = (None, src.to_path_buf(), None, false);
        let unbuffered = len >= UNBUFFERED && !s.cloning.load(Ordering::Relaxed);
        let mut _twin = None;
        let mut from_drive = false;
        match from {
            Some(Take::Stopped) => return Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled"))),
            Some(Take::Memory(l)) if l.modified == md.modified().ok() && l.bytes.len() as u64 == md.len() => {
                checked = write_bytes(&l, tmp, p)?;
                if !checked || t.verify == Verify::Strict {
                    crc = Some(l.crc);
                }
            }
            Some(Take::Twin(t)) => {
                crc = t.crc;
                like = t.path.clone();
                win::copy(&t.path, tmp, unbuffered, p, &mut turn)?;
                _twin = Some(t);
            }
            other => {
                // Changed since it was loaded: from the drive, in turn.
                from_drive = true;
                turn = match other {
                    Some(Take::Drive(t)) => Some(t),
                    _ => my_turn(p),
                };
                // The system copier keeps alternate data streams and attributes, copies on the
                // server within one SMB share and clones blocks on ReFS / Dev Drive. Progress,
                // pause, Abort and the speed limit go through its callback.
                win::copy(src, tmp, unbuffered, p, &mut turn)?;
            }
        }
        let mut id = None;
        // Attribute access only: a read-only file gives that too.
        if let Ok(f) = fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES).open(tmp) {
            if let Ok(mt) = md.modified() {
                let _ = f.set_modified(mt);
            }
            id = crate::cache::file_id(&f);
        }
        let suspect = feed.as_ref().is_some_and(|f| f.suspect(src));
        let check = crc.is_some() || suspect || !checked && t.verify != Verify::Off && (t.verify_max_mb == 0 || len <= t.verify_max_mb as u64 * 1_000_000);
        if check {
            if let Some(t) = &turn {
                t.check();
            }
            let _busy = Checking::on(p);
            if t.verify == Verify::Strict {
                // A read-only file does not open for writing; the target gets the flag at the end.
                let mut perm = fs::metadata(tmp)?.permissions();
                if perm.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perm.set_readonly(false);
                    fs::set_permissions(tmp, perm)?;
                }
                fs::OpenOptions::new().write(true).open(tmp)?.sync_all()?;
            }
            let ok = match crc {
                // Past the OS cache only on Strict: that makes every small file wait for the disk.
                Some(c) => file_crc(tmp, t.verify == Verify::Strict)? == c,
                None if t.verify == Verify::Strict || suspect => same_content_from_disk(&like, tmp),
                None => same_content(&like, tmp),
            };
            if !ok {
                if let Some(f) = &feed {
                    f.distrust(src);
                }
                return Err(io::Error::other(tr("err_verify")));
            }
        }
        drop(turn);
        if *fresh {
            win::rename_new(tmp, dst)?;
            *fresh = false;
        } else {
            // A read-only target cannot be replaced until the flag is off.
            if let Ok(old) = fs::metadata(dst) {
                if old.permissions().readonly() {
                    let mut perm = old.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    perm.set_readonly(false);
                    let _ = fs::set_permissions(dst, perm);
                }
            }
            fs::rename(tmp, dst)?;
        }
        #[cfg(test)]
        if tests::FAIL_AFTER_RENAME.get() {
            return Err(io::Error::other("injected"));
        }
        fs::set_permissions(dst, md.permissions())?;
        if lock(&s.tuning).permissions {
            copy_acl(src, dst)?;
        }
        if let Some(f) = &feed {
            f.copied(src, dst, id, from_drive);
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(tmp);
    }
    res
}

/// The job's turn on its slow source drive; None: it has none, or was cancelled.
fn my_turn(p: &Progress) -> Option<crate::cache::Turn> {
    let feed = p.engine.feed()?;
    p.engine.in_line.store(true, Ordering::Relaxed);
    let turn = feed.turn(&|| p.cancel.load(Ordering::Relaxed));
    p.engine.in_line.store(false, Ordering::Relaxed);
    turn
}

/// Writes a file from memory, with the same progress, pause and limit as the system
/// copier; true if it reads back with its CRC. Read on the same handle: opening a
/// new file again starts a virus scan, which takes longer than the copy.
fn write_bytes(from: &crate::cache::Loaded, dst: &Path, p: &Progress) -> io::Result<bool> {
    use std::io::{Seek, Write};
    let mut f = fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dst)?;
    for part in from.bytes.chunks(1 << 20) {
        wait_paused(p);
        if p.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")));
        }
        f.write_all(part)?;
        advance(part.len() as u64, p);
    }
    f.rewind()?;
    Ok(stream_crc(&mut f, &mut vec![0; from.bytes.len().clamp(1, 1 << 20)])? == from.crc)
}

/// Counts `n` written bytes, then waits as the speed limit asks.
fn advance(n: u64, p: &Progress) {
    let s = &p.engine;
    p.done.fetch_add(n, Ordering::Relaxed);
    s.copied.fetch_add(n, Ordering::Relaxed);
    s.file_done.fetch_add(n, Ordering::Relaxed);
    s.root_done(s.file_root.load(Ordering::Relaxed) as usize, n, 0);
    s.throttle(n);
}

/// The CRC of a file; `from_disk`: read past the OS cache.
fn file_crc(path: &Path, from_disk: bool) -> io::Result<u32> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    // Unbuffered reads need a sector-aligned buffer and length; 4 KB covers every
    // common sector size.
    const ALIGN: usize = 4096;
    const CHUNK: usize = 1 << 20;
    let mut f = fs::OpenOptions::new().read(true).custom_flags(if from_disk { FILE_FLAG_NO_BUFFERING } else { 0 }).open(path)?;
    let chunk = (f.metadata()?.len() as usize + 1).next_multiple_of(ALIGN).min(CHUNK);
    let mut raw = vec![0u8; chunk + ALIGN];
    let off = raw.as_ptr().align_offset(ALIGN);
    let buf = &mut raw[off..off + chunk];
    stream_crc(&mut f, buf)
}

/// The CRC of what is left of `f`, read in pieces of `buf`.
fn stream_crc(f: &mut fs::File, buf: &mut [u8]) -> io::Result<u32> {
    let mut crc = crc32fast::Hasher::new();
    loop {
        let n = f.read(buf)?;
        if n == 0 {
            return Ok(crc.finalize());
        }
        crc.update(&buf[..n]);
    }
}

/// Copies the access rights (DACL) of `src` onto `dst`. Owner and audit entries
/// need privileges a normal user lacks, so only the DACL goes.
fn copy_acl(src: &Path, dst: &Path) -> io::Result<()> {
    win::copy_dacl(src, dst)
}

pub use win::wide;

mod win {
    use super::Progress;
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::atomic::Ordering;

    type Routine = unsafe extern "system" fn(i64, i64, i64, i64, u32, u32, *mut c_void, *mut c_void, *mut c_void) -> u32;

    #[link(name = "kernel32")]
    extern "system" {
        fn CopyFileExW(existing: *const u16, new: *const u16, progress: Option<Routine>, data: *mut c_void, cancel: *mut i32, flags: u32) -> i32;
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn GetNamedSecurityInfoW(name: *const u16, kind: u32, info: u32, owner: *mut *mut c_void, group: *mut *mut c_void, dacl: *mut *mut c_void, sacl: *mut *mut c_void, sd: *mut *mut c_void) -> u32;
        fn SetNamedSecurityInfoW(name: *const u16, kind: u32, info: u32, owner: *mut c_void, group: *mut c_void, dacl: *mut c_void, sacl: *mut c_void) -> u32;
    }

    const PROGRESS_CONTINUE: u32 = 0;
    const PROGRESS_CANCEL: u32 = 1;
    const COPY_FILE_NO_BUFFERING: u32 = 0x1000;
    const ERROR_REQUEST_ABORTED: i32 = 1235;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 4;
    /// The copy keeps the source's inheritance setting instead of the target's.
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    /// NUL-terminated; a long path in the form that has no 260 character limit.
    pub fn wide(p: &Path) -> Vec<u16> {
        // Folders end at 248.
        const LONG: usize = 248;
        let plain = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().collect() };
        let mut w = plain(p);
        if w.len() >= LONG && !p.as_os_str().to_string_lossy().starts_with(r"\\?\") {
            if let Ok(full) = std::path::absolute(p) {
                let full = plain(&full);
                let unc = full.starts_with(&[b'\\' as u16; 2]);
                let (prefix, rest) = if unc { (r"\\?\UNC\", &full[2..]) } else { (r"\\?\", &full[..]) };
                w = prefix.encode_utf16().chain(rest.iter().copied()).collect();
            }
        }
        w.push(0);
        w
    }

    struct Ctx<'a> {
        p: &'a Progress,
        last: u64,
        turn: &'a mut Option<crate::cache::Turn>,
    }

    unsafe extern "system" fn on_progress(_total: i64, _done: i64, _ss: i64, stream_done: i64, stream: u32, _reason: u32, _h1: *mut c_void, _h2: *mut c_void, data: *mut c_void) -> u32 {
        // SAFETY: `data` is the &mut Ctx passed to CopyFileExW, alive for the call.
        let c = unsafe { &mut *(data as *mut Ctx) };
        // Only the main stream (1) counts: the planned size is the file's length,
        // alternate streams come on top of it.
        let n = if stream == 1 {
            let done = stream_done.max(0) as u64;
            let n = done.saturating_sub(c.last);
            c.last = done;
            n
        } else {
            0
        };
        // A copy slowed by its limit lets the others at the drive meanwhile, and so does
        // the second of two streams that were no faster than one.
        let over = c.turn.as_ref().is_some_and(|t| !t.read(n));
        let owed = (over || c.p.engine.limited()) && c.turn.take().is_some();
        super::advance(n, c.p);
        super::wait_with_turn(c.turn, owed, c.p);
        if c.p.cancel.load(Ordering::Relaxed) { PROGRESS_CANCEL } else { PROGRESS_CONTINUE }
    }

    /// Renames within a volume; an error if `dst` exists.
    pub fn rename_new(src: &Path, dst: &Path) -> io::Result<()> {
        #[cfg(test)]
        if super::tests::FAIL_AFTER_RENAME.get() && src.extension().is_none_or(|e| e != "sc-part") {
            // The test's source is on another volume.
            return Err(io::Error::other("injected"));
        }
        let (a, b) = (wide(src), wide(dst));
        // SAFETY: NUL-terminated paths.
        if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) } != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// `turn`: the job's turn on a shared slow drive, given up while the copy stands.
    pub fn copy(src: &Path, dst: &Path, unbuffered: bool, p: &Progress, turn: &mut Option<crate::cache::Turn>) -> io::Result<()> {
        super::wait_with_turn(turn, false, p);
        let (a, b) = (wide(src), wide(dst));
        let mut c = Ctx { p, last: 0, turn };
        // SAFETY: NUL-terminated paths; the callback only touches `c`, which
        // outlives the synchronous call.
        let ok = unsafe { CopyFileExW(a.as_ptr(), b.as_ptr(), Some(on_progress), (&mut c as *mut Ctx).cast(), std::ptr::null_mut(), if unbuffered { COPY_FILE_NO_BUFFERING } else { 0 }) };
        if ok != 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        // The partial progress of a failed copy is taken back by the caller's retry.
        if e.raw_os_error() == Some(ERROR_REQUEST_ABORTED) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, crate::i18n::tr("err_cancelled")));
        }
        Err(e)
    }

    pub fn copy_dacl(src: &Path, dst: &Path) -> io::Result<()> {
        let (a, b) = (wide(src), wide(dst));
        let (mut dacl, mut sd) = (std::ptr::null_mut(), std::ptr::null_mut());
        let none = std::ptr::null_mut();
        // SAFETY: out-pointers are valid; `sd` owns `dacl` and is freed below.
        let r = unsafe { GetNamedSecurityInfoW(a.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, none, none, &mut dacl, none, &mut sd) };
        if r != 0 {
            return Err(io::Error::from_raw_os_error(r as i32));
        }
        // SAFETY: `dacl` points into `sd`, still alive.
        let null = std::ptr::null_mut();
        let w = unsafe { SetNamedSecurityInfoW(b.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, null, null, dacl, null) };
        // SAFETY: allocated by GetNamedSecurityInfoW.
        unsafe { LocalFree(sd) };
        if w != 0 {
            return Err(io::Error::from_raw_os_error(w as i32));
        }
        Ok(())
    }
}

/// Recreates a link with the same target (relative stays relative), under a
/// temporary name first. A link to itself or to a missing target is copied as is.
fn copy_link(src: &Path, dst: &Path, fresh: bool) -> io::Result<()> {
    let target = fs::read_link(src)?;
    let part = Part::of(dst);
    let tmp = &part.0;
    if fs::symlink_metadata(tmp).is_ok() {
        remove_file(tmp)?;
    }
    {
        // The link kind must match its target; a broken link is taken as a file link.
        let abs = src.parent().map_or(target.clone(), |d| d.join(&target));
        if fs::metadata(&abs).is_ok_and(|m| m.is_dir()) {
            std::os::windows::fs::symlink_dir(&target, tmp)?;
        } else {
            std::os::windows::fs::symlink_file(&target, tmp)?;
        }
    }
    if !fresh && fs::symlink_metadata(dst).is_ok() {
        remove_file(dst)?;
    }
    win::rename_new(tmp, dst).inspect_err(|_| {
        let _ = remove_file(tmp);
    })
}

/// The link at `link` points to one of its own ancestor folders (or itself).
fn link_loop(link: &Path) -> bool {
    let Ok(target) = fs::canonicalize(link) else { return true };
    let parent = link.parent().and_then(|p| fs::canonicalize(p).ok());
    parent.is_some_and(|p| p.starts_with(&target))
}

/// Creates and removes a probe file in `dir`.
fn writable(dir: &Path) -> io::Result<()> {
    let probe = dir.join(format!(".sc-probe-{}", std::process::id()));
    fs::File::create(&probe)?;
    fs::remove_file(&probe)
}

/// Both paths name one existing file (other case, other spelling, hard link).
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Why a name cannot be created on this system (Windows rules), if it cannot.
pub fn bad_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    const DEV: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let dev = DEV.contains(&stem.as_str())
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0');
    let bad = dev || name.ends_with(['.', ' ']) || name.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c));
    bad.then(|| trf("err_bad_name", &[&name]))
}

/// Modification times equal within 2 s (FAT resolution).
pub fn same_time(a: Option<SystemTime>, b: Option<SystemTime>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.duration_since(b).or_else(|e| Ok::<_, ()>(e.duration())).is_ok_and(|d| d <= Duration::from_secs(2)),
        _ => false,
    }
}

/// `same_content`, with `b` read past the OS cache (Windows: unbuffered I/O), so
/// what is compared is what reached the disk.
fn same_content_from_disk(a: &Path, b: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    // Unbuffered reads need a sector-aligned buffer and length; 4 KB covers every
    // common sector size.
    const ALIGN: usize = 4096;
    const CHUNK: usize = 1 << 20;
    let Ok(mut fa) = fs::File::open(a) else { return false };
    let Ok(mut fb) = fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(b) else { return false };
    let mut raw = vec![0u8; CHUNK + ALIGN];
    let off = raw.as_ptr().align_offset(ALIGN);
    let bb = &mut raw[off..off + CHUNK];
    let mut ba = vec![0u8; CHUNK];
    loop {
        // One read per chunk: a short read means the end of the file.
        let Ok(nb) = fb.read(bb) else { return false };
        let Ok(na) = read_full(&mut fa, &mut ba[..nb.clamp(1, CHUNK)]) else { return false };
        if nb == 0 {
            return na == 0;
        }
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if nb < CHUNK {
            // The source must end here too.
            return read_full(&mut fa, &mut ba[..1]).is_ok_and(|n| n == 0);
        }
    }
}

fn same_content(a: &Path, b: &Path) -> bool {
    let (Ok(mut fa), Ok(mut fb)) = (fs::File::open(a), fs::File::open(b)) else { return false };
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let Ok(na) = read_full(&mut fa, &mut ba) else { return false };
        let Ok(nb) = read_full(&mut fb, &mut bb) else { return false };
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if na == 0 {
            return true;
        }
    }
}

fn read_full(f: &mut fs::File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let k = f.read(&mut buf[n..])?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

/// "name (2).ext", the first one that does not exist.
pub fn free_name(dst: &Path) -> PathBuf {
    let stem = dst.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = dst.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|i| dst.with_file_name(format!("{stem} ({i}){ext}")))
        .find(|p| fs::symlink_metadata(p).is_err())
        .unwrap_or_else(|| dst.to_path_buf())
}

fn set_dir_time(dir: &Path, t: SystemTime) {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_BACKUP_SEMANTICS: needed to open a directory handle.
    if let Ok(f) = fs::OpenOptions::new().write(true).custom_flags(0x0200_0000).open(dir) {
        let _ = f.set_modified(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(sources: Vec<PathBuf>, dest: PathBuf, mv: bool, rules: RuleSet) -> impl FnOnce(&Progress) -> io::Result<()> + Send + 'static {
        job_with(sources, dest, mv, rules, Opts::default())
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_copy_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copy_tree_and_conflict_skip_all() {
        let base = tmp("tree");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::write(src.join("a/b/x.txt"), b"new").unwrap();
        fs::write(src.join("a/y.txt"), b"yy").unwrap();
        fs::create_dir_all(dst.join("a")).unwrap();
        fs::write(dst.join("a/y.txt"), b"old!").unwrap();
        let p = Progress::default();
        *p.engine.policy.lock().unwrap() = Some(Act::Skip);
        job(vec![src.join("a")], dst.clone(), false, RuleSet::new("t"))(&p).unwrap();
        assert_eq!(fs::read(dst.join("a/b/x.txt")).unwrap(), b"new");
        assert_eq!(fs::read(dst.join("a/y.txt")).unwrap(), b"old!");
        assert_eq!(p.engine.report.lock().unwrap().len(), 1);
        assert_eq!(*p.engine.failed.lock().unwrap(), vec![src.join("a")]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn move_keeps_skipped_and_identical_is_silent() {
        let base = tmp("move");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(src.join("d")).unwrap();
        fs::create_dir_all(dst.join("d")).unwrap();
        fs::write(src.join("d/same.txt"), b"same").unwrap();
        fs::copy(src.join("d/same.txt"), dst.join("d/same.txt")).unwrap();
        fs::write(src.join("d/diff.txt"), b"one").unwrap();
        fs::write(dst.join("d/diff.txt"), b"two").unwrap();
        fs::write(src.join("d/fresh.txt"), b"f").unwrap();
        let p = Progress::default();
        *p.engine.policy.lock().unwrap() = Some(Act::Rename);
        job(vec![src.join("d")], dst.clone(), true, RuleSet::new("t"))(&p).unwrap();
        assert!(dst.join("d/fresh.txt").exists());
        assert!(dst.join("d/diff (2).txt").exists());
        assert!(!src.join("d/same.txt").exists(), "identical: source removed on move");
        assert!(!src.join("d").exists(), "all moved: folder removed");
        assert!(p.engine.report.lock().unwrap().is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn grid_ext_rules_and_ignore_list() {
        let base = tmp("rules");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(src.join("node_modules/x")).unwrap();
        fs::write(src.join("node_modules/x/big.js"), b"js").unwrap();
        fs::write(src.join("a.log"), b"new log").unwrap();
        fs::write(src.join("b.txt"), b"new text").unwrap();
        fs::write(src.join("Thumbs.db"), b"thumbs").unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(dst.join("a.log"), b"old").unwrap();
        fs::write(dst.join("b.txt"), b"old").unwrap();
        let mut r = RuleSet::new("t");
        r.grid.cells = [[Do::Skip; 3]; 3];
        r.ext.push(ExtRule { patterns: "*.log *.tmp".into(), grid: Grid { date: DateKind::Modified, cells: [[Do::Overwrite; 3]; 3] } });
        r.ignore.push(Ignore { pattern: "node_modules\\".into(), dummy: false });
        r.ignore.push(Ignore { pattern: "thumbs.db".into(), dummy: true });
        let srcs = ["node_modules", "a.log", "b.txt", "Thumbs.db"].iter().map(|n| src.join(n)).collect();
        job(srcs, dst.clone(), false, r)(&p_new()).unwrap();
        assert!(!dst.join("node_modules").exists());
        assert_eq!(fs::read(dst.join("a.log")).unwrap(), b"new log");
        assert_eq!(fs::read(dst.join("b.txt")).unwrap(), b"old");
        assert_eq!(fs::metadata(dst.join("Thumbs.db")).unwrap().len(), 0);
        let _ = fs::remove_dir_all(&base);
    }

    fn p_new() -> Progress {
        Progress::default()
    }

    #[test]
    fn rules_round_trip() {
        let mut r = RuleSet::new("Backup");
        r.grid.cells[0][1] = Do::Rename;
        r.grid.date = DateKind::Created;
        let g = parse_grid(&grid_str(&r.grid));
        assert_eq!(g, r.grid);
    }

    /// The target folder spelled in another case is the source folder itself: a move
    /// must not compare the file with itself and then delete it.
    #[test]
    fn move_onto_itself_in_other_case_keeps_file() {
        let base = tmp("case");
        fs::create_dir_all(base.join("Foo")).unwrap();
        fs::write(base.join("Foo/x.txt"), b"keep").unwrap();
        let p = Progress::default();
        let other = PathBuf::from(base.join("FOO").to_string_lossy().to_string());
        job(vec![base.join("Foo/x.txt")], other, true, RuleSet::new("t"))(&p).unwrap();
        assert_eq!(fs::read(base.join("Foo/x.txt")).unwrap(), b"keep");
        assert_eq!(p.engine.report.lock().unwrap().len(), 1);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn reserved_names() {
        assert!(bad_name(Path::new("C:/x/con.txt")).is_some());
        assert!(bad_name(Path::new("C:/x/COM3")).is_some());
        assert!(bad_name(Path::new("C:/x/a.")).is_some());
        assert!(bad_name(Path::new("C:/x/a:b")).is_some());
        assert!(bad_name(Path::new("C:/x/console.txt")).is_none());
        assert!(bad_name(Path::new("C:/x/COM0")).is_none());
    }

    /// A question left open is decided by rules edited while the job runs.
    #[test]
    fn edited_rules_answer_waiting_conflict() {
        let base = tmp("live");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), b"new!").unwrap();
        fs::write(dst.join("a.txt"), b"old").unwrap();
        let p = std::sync::Arc::new(Progress::default());
        let p2 = p.clone();
        let h = std::thread::spawn(move || job(vec![src.join("a.txt")], dst, false, RuleSet::new("t"))(&p2));
        while p.engine.conflicts.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut r = RuleSet::new("t");
        r.grid.cells = [[Do::Overwrite; 3]; 3];
        p.engine.set_rules(r);
        h.join().unwrap().unwrap();
        assert_eq!(fs::read(base.join("dst/a.txt")).unwrap(), b"new!");
        assert!(p.engine.conflicts.lock().unwrap().is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    /// With only a question left the job says so; parked, it carries out the answer
    /// only once it is let go again.
    #[test]
    fn asking_job_waits_while_parked() {
        let base = tmp("ask");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a.txt"), b"new!").unwrap();
        fs::write(src.join("b.txt"), b"free").unwrap();
        fs::write(dst.join("a.txt"), b"old").unwrap();
        let p = std::sync::Arc::new(Progress::default());
        let p2 = p.clone();
        let h = std::thread::spawn(move || job(vec![src.join("a.txt"), src.join("b.txt")], dst, false, RuleSet::new("t"))(&p2));
        let e = &p.engine;
        while !e.asking.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fs::read(base.join("dst/b.txt")).unwrap(), b"free");
        assert_eq!(e.root_now.load(Ordering::Relaxed), 1);
        assert_eq!(e.roots.lock().unwrap()[1].done, 4);
        e.parked.store(true, Ordering::Relaxed);
        e.answer(0, Act::Overwrite, false);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(fs::read(base.join("dst/a.txt")).unwrap(), b"old");
        e.parked.store(false, Ordering::Relaxed);
        h.join().unwrap().unwrap();
        assert_eq!(fs::read(base.join("dst/a.txt")).unwrap(), b"new!");
        assert!(!e.asking.load(Ordering::Relaxed));
        let _ = fs::remove_dir_all(&base);
    }

    /// A source's own limit slows only that source.
    #[test]
    fn root_limit_slows_its_own_source() {
        let base = tmp("rootlimit");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let data = vec![7u8; 600_000];
        fs::write(src.join("slow.bin"), &data).unwrap();
        fs::write(src.join("fast.bin"), &data).unwrap();
        let time = |name: &str, limit: u64| {
            let p = Progress::default();
            p.engine.set_root_limit(0, limit);
            assert_eq!(p.engine.limited(), limit > 0);
            let t = Instant::now();
            run(&[src.join(name)], &dst, false, &RuleSet::new("t"), &Opts::default(), &p);
            assert_eq!(fs::read(dst.join(name)).unwrap(), data);
            t.elapsed()
        };
        // 0.3 MB/s with a 1 s burst: the second 0.3 MB has to wait about a second.
        assert!(time("slow.bin", 300_000) >= Duration::from_millis(700));
        assert!(time("fast.bin", 0) < Duration::from_millis(700));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn tuning_round_trip_and_verified_limited_copy() {
        let t = Tuning { speed_limit: 3, verify: Verify::Strict, verify_max_mb: 100, cache_mb: 500, cache_file_mb: 8, cache_by_speed: true, permissions: false };
        let mut u = Tuning::default();
        for line in t.ini().lines() {
            let (k, v) = line.split_once('=').unwrap();
            assert!(u.load_kv(k, v));
        }
        assert_eq!(u, t);

        let base = tmp("tune");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let data: Vec<u8> = (0..600_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(src.join("f.bin"), &data).unwrap();
        let p = Progress::default();
        // 2 MB/s with a 1 s burst: 0.6 MB goes through at once; just checks the path.
        p.engine.limit.store(2_000_000, Ordering::Relaxed);
        // Global; harmless for the other tests (verification only reads).
        set_tuning(Tuning { verify: Verify::Normal, ..Tuning::default() });
        run(&[src.join("f.bin")], &dst, false, &RuleSet::new("t"), &Opts::default(), &p);
        assert_eq!(fs::read(dst.join("f.bin")).unwrap(), data);
        assert!(!dst.join("f.bin.sc-part").exists());
        let _ = fs::remove_dir_all(&base);
    }

    /// A large file keeps its alternate data stream (Zone.Identifier and the like),
    /// and the ACL copy runs.
    #[test]
    fn large_file_keeps_streams_and_acl() {
        let base = tmp("ads");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let data = vec![7u8; UNBUFFERED as usize + 12_345];
        fs::write(src.join("big.bin"), &data).unwrap();
        fs::write(src.join("big.bin:note"), b"side").unwrap();
        let o = Opts { permissions: true, ..Opts::default() };
        let p = Progress::default();
        job_with(vec![src.join("big.bin")], dst.clone(), false, RuleSet::new("t"), o)(&p).unwrap();
        assert!(p.engine.report.lock().unwrap().is_empty(), "{:?}", p.engine.report.lock().unwrap());
        assert_eq!(fs::read(dst.join("big.bin")).unwrap().len(), data.len());
        assert_eq!(fs::read(dst.join("big.bin:note")).unwrap(), b"side");
        assert_eq!(p.done.load(Ordering::Relaxed), data.len() as u64);
        let _ = fs::remove_dir_all(&base);
    }

    /// Two copies to one name at once: own temporary files, and the later one asks.
    #[test]
    fn a_target_that_appears_meanwhile_is_a_conflict() {
        let d = tmp("appears");
        let (src, dst) = (d.join("f.bin"), d.join("dst"));
        fs::create_dir_all(&dst).unwrap();
        fs::write(&src, vec![1; 3_000_000]).unwrap();
        let to = dst.join("f.bin");
        let (a, b) = (Part::of(&to), Part::of(&d.join("DST").join("F.BIN")));
        assert_ne!(a.0, b.0);
        drop((a, b));
        assert_eq!(Part::of(&to).0, dst.join("f.bin.sc-part"));

        let p = p_new();
        p.engine.paused.store(true, Ordering::Relaxed);
        std::thread::scope(|s| {
            let job = s.spawn(|| job(vec![src.clone()], dst.clone(), false, RuleSet::new("t"))(&p));
            // The copy has started: it found no target.
            let end = Instant::now() + Duration::from_secs(10);
            let key = to.to_string_lossy().to_lowercase();
            while lock(&PARTS).iter().all(|x| !x.starts_with(&key)) {
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(5));
            }
            fs::write(&to, b"other").unwrap();
            p.engine.paused.store(false, Ordering::Relaxed);
            while lock(&p.engine.conflicts).is_empty() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(fs::read(&to).unwrap(), b"other");
            p.engine.answer(0, Act::Rename, false);
            job.join().unwrap().unwrap();
        });
        assert_eq!(fs::read(&to).unwrap(), b"other");
        assert_eq!(fs::metadata(dst.join("f (2).bin")).unwrap().len(), 3_000_000);
        assert_eq!(fs::read_dir(&dst).unwrap().count(), 2);
        assert_eq!(p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
        fs::remove_dir_all(&d).unwrap();
    }

    thread_local! {
        /// The copies of this thread fail once the target has its name.
        pub static FAIL_AFTER_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// An error after the rename is reported; the retries replace their own copy.
    #[test]
    fn a_late_error_is_not_a_conflict() {
        let d = tmp("late");
        let (src, dst) = (d.join("f"), d.join("dst"));
        fs::create_dir_all(&dst).unwrap();
        fs::write(&src, b"abc").unwrap();
        let copies = || fs::read_dir(&dst).unwrap().count();
        let p = p_new();
        let it = Item { src: src.clone(), dst: dst.join("f"), dir: false, size: 3, root: 0, dummy: false, link: false };
        let sources = [src.clone()];
        FAIL_AFTER_RENAME.set(true);
        step(std::slice::from_ref(&it), 0, &mut Vec::new(), &mut Vec::new(), &sources, true, &p);
        assert_eq!((lock(&p.engine.report).len(), copies()), (1, 1));
        resolve(&it, Act::Rename, true, &sources, &p);
        assert_eq!((lock(&p.engine.report).len(), copies()), (2, 2));
        FAIL_AFTER_RENAME.set(false);
        assert!(src.exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_read_only_file_keeps_its_date() {
        let d = tmp("readonly");
        let (src, dst) = (d.join("f"), d.join("dst"));
        fs::create_dir_all(&dst).unwrap();
        fs::write(&src, b"abc").unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::OpenOptions::new().write(true).open(&src).unwrap().set_modified(time).unwrap();
        let mut perm = fs::metadata(&src).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&src, perm).unwrap();
        for verify in [Verify::Off, Verify::Strict] {
            let p = p_new();
            job_with(vec![src.clone()], dst.clone(), false, RuleSet::new("t"), Opts { verify: Some(verify), ..Default::default() })(&p).unwrap();
            assert!(lock(&p.engine.report).is_empty());
            let md = fs::metadata(dst.join("f")).unwrap();
            assert!(md.permissions().readonly());
            assert_eq!(md.modified().unwrap(), time);
            remove_file(&dst.join("f")).unwrap();
        }
        remove_file(&src).unwrap();
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn long_paths_are_copied_and_moved() {
        let d = tmp("long");
        let deep = (0..6).fold(d.clone(), |d, _| d.join("x".repeat(60)));
        let (src, to) = (d.join("f.txt"), deep.join("to"));
        fs::create_dir_all(&to).unwrap();
        fs::write(&src, b"abc").unwrap();
        job(vec![src], deep.clone(), false, RuleSet::new("t"))(&p_new()).unwrap();
        assert_eq!(fs::read(deep.join("f.txt")).unwrap(), b"abc");
        job(vec![deep.join("f.txt")], to.clone(), true, RuleSet::new("t"))(&p_new()).unwrap();
        assert_eq!(fs::read(to.join("f.txt")).unwrap(), b"abc");
        assert!(!deep.join("f.txt").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unbuffered_compare() {
        let base = tmp("nobuf");
        for len in [0usize, 5, 4096, (1 << 20) + 7] {
            let data: Vec<u8> = (0..len).map(|i| (i % 253) as u8).collect();
            fs::write(base.join("a"), &data).unwrap();
            fs::write(base.join("b"), &data).unwrap();
            assert!(same_content_from_disk(&base.join("a"), &base.join("b")), "len {len}");
            let mut other = data.clone();
            other.push(1);
            fs::write(base.join("b"), &other).unwrap();
            assert!(!same_content_from_disk(&base.join("a"), &base.join("b")), "longer, len {len}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rename_masks() {
        assert_eq!(apply_mask("*.bak", "photo.jpg"), "photo.bak");
        assert_eq!(apply_mask("old_*.*", "a.txt"), "old_a.txt");
        assert_eq!(apply_mask("*", "a.txt"), "a.txt");
        assert_eq!(apply_mask("??.*", "abcdef.txt"), "ab.txt");
        assert_eq!(apply_mask("*.bak", "README"), "README.bak");
    }

    #[test]
    fn dialog_rename_and_only_filter() {
        let base = tmp("opts");
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(src.join("d/sub")).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("d/a.jpg"), b"1").unwrap();
        fs::write(src.join("d/b.txt"), b"2").unwrap();
        fs::write(src.join("d/sub/c.jpg"), b"3").unwrap();
        fs::write(src.join("one.txt"), b"x").unwrap();
        let only = Opts { rename: Some("*.bak".into()), only: "*.jpg".into(), ..Opts::default() };
        job_with(vec![src.join("d")], dst.clone(), false, RuleSet::new("t"), only)(&Progress::default()).unwrap();
        assert!(dst.join("d/a.bak").exists() && dst.join("d/sub/c.bak").exists());
        assert!(!dst.join("d/b.txt").exists() && !dst.join("d/b.bak").exists());
        let one = Opts { rename: Some("two.txt".into()), ..Opts::default() };
        job_with(vec![src.join("one.txt")], dst.clone(), true, RuleSet::new("t"), one)(&Progress::default()).unwrap();
        assert_eq!(fs::read(dst.join("two.txt")).unwrap(), b"x");
        assert!(!src.join("one.txt").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn copy_into_own_folder_makes_a_copy() {
        let base = tmp("dup");
        fs::write(base.join("a.txt"), b"x").unwrap();
        job(vec![base.join("a.txt")], base.clone(), false, RuleSet::new("t"))(&Progress::default()).unwrap();
        assert_eq!(fs::read(base.join("a (2).txt")).unwrap(), b"x");
        let p = Progress::default();
        job(vec![base.join("a.txt")], base.clone(), true, RuleSet::new("t"))(&p).unwrap();
        assert!(base.join("a.txt").exists());
        assert_eq!(p.engine.report.lock().unwrap().len(), 1);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn into_itself_is_refused() {
        let base = tmp("self");
        fs::create_dir_all(base.join("a")).unwrap();
        let p = Progress::default();
        job(vec![base.join("a")], base.join("a"), false, RuleSet::new("t"))(&p).unwrap();
        assert_eq!(p.engine.report.lock().unwrap().len(), 1);
        let _ = fs::remove_dir_all(&base);
    }
}
