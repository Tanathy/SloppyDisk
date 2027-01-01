//! Background job queue: every copy/move/delete/archive job is queued. Copy, move
//! and delete jobs are admitted per device (Smart Queue): each holds the physical
//! disks (or network share) it works on. On Auto a flash drive takes readers and
//! writers until their measured limit, and `DELETES` deletes; any other device takes
//! one job. A count set by hand replaces that for new jobs. A device on Auto with
//! too many sends the newest jobs back to the queue; they go on where they stopped.
//! While the write limit is not known, writers start one by one: the one that brings
//! no more speed shows it.
//! A job whose devices are free starts even if an earlier one waits; a move within
//! one volume (a rename) never waits; a job that has only questions left holds no
//! device. Other jobs: at most `PARALLEL` at once. The queue shows as one tile in
//! the toolbar; a click opens the window (`view`), putting it away leaves the tile.
//! Repaints run (every 100 ms) only while a job is alive; idle stays at 0 frames.

mod view;

use crate::i18n::{tr, trf};
use crate::ops::{JobKind, Progress};
use crate::volume::Kind;
use crate::{gfx, theme, util};
use guirust::geom::{pos, vec2, Rect};
use guirust::ui::{Sense, Ui};
use guirust::RepaintHandle;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Smallest width of the toolbar job tile, its inner padding and the gap between its texts.
pub const TILE_W: f32 = 220.0;
const TILE_PAD: f32 = 10.0;
const TILE_GAP: f32 = 10.0;

pub const PARALLEL: usize = 2;
/// The window's viewport id.
pub const VIEWPORT: &str = "jobs";
const GRAPH_SECS: usize = 60;
/// On Auto, a drive whose limit is known takes another reader (or writer) only below this share of it.
const UTIL_LIMIT: f64 = 0.85;
/// A new job's speed is known after this long; until then an estimate stands for it.
const MEASURE: Duration = Duration::from_secs(3);
/// The same jobs must run this long on a drive before their speeds are compared.
const STEADY: Duration = Duration::from_secs(4);
/// A running job without progress for so many samples (seconds) stands still.
const STILL: usize = 5;
/// Samples of the real speed behind a learned one.
const MOVED: usize = 4;
/// Below this share of the speed without the added job, the added job hurts.
const SLOWED_BY: f64 = 0.85;
/// Deletes a flash drive takes at once on Auto, beside its copies.
const DELETES: usize = 2;
/// Several jobs that together stay below this share of the device's own speed slow each other.
const SLOW: f64 = 0.6;
/// Most jobs running at once on all devices, and the largest count that can be set by hand.
const MAX_OPS: usize = 20;
/// How long the drive strip tells why jobs went back to the queue.
const NOTE: Duration = Duration::from_secs(12);

type Work = Box<dyn FnOnce(&Progress) -> io::Result<()> + Send>;

/// One device of a copy/move job.
#[derive(Clone)]
struct Dev {
    key: String,
    kind: Kind,
    /// Mount point shown for it: "D:\", "\\host\share\".
    root: String,
    read: bool,
    write: bool,
}

/// The devices a copy/move job uses.
#[derive(Default)]
struct Route {
    devices: Vec<Dev>,
    /// A move inside one volume: renames only, no data moves.
    instant: bool,
    /// The target is a fast drive whose file system keeps all a file has.
    twins: bool,
}

/// Found on a helper thread: volume queries can be slow on a network share.
type RouteSlot = Arc<Mutex<Option<Arc<Route>>>>;

/// The job count a device starts with when its Auto is switched off; more than this
/// by hand can overload it.
fn capacity(k: Kind) -> usize {
    match k {
        Kind::Nvme | Kind::Ram => 4,
        Kind::Ssd => 2,
        // One at a time: parallel streams only share the same line, bridge or head.
        _ => 1,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Limit {
    /// Set by hand: only the count matters.
    Hand(usize),
    /// It depends on the device's kind and its measured limits.
    Auto,
}

fn limit_of(kind: Kind, manual: Option<usize>) -> Limit {
    match manual {
        Some(n) if !crate::volume::fixed(kind) => Limit::Hand(n),
        _ => Limit::Auto,
    }
}

/// The jobs of one device in one role over a while, to see whether they slow each other.
#[derive(Clone, Default)]
struct Period {
    /// (job, its bytes per second), by job.
    jobs: Vec<(u64, f64)>,
}

impl Period {
    fn total(&self) -> f64 {
        self.jobs.iter().map(|j| j.1).sum()
    }
    fn has(&self, id: u64) -> bool {
        self.jobs.iter().any(|j| j.0 == id)
    }
    fn same_jobs(&self, o: &Period) -> bool {
        self.jobs.len() == o.jobs.len() && self.jobs.iter().all(|j| o.has(j.0))
    }
}

/// Two periods as (fewer jobs, more jobs), if the second is the first plus others.
fn nested<'a>(a: &'a Period, b: &'a Period) -> Option<(&'a Period, &'a Period)> {
    let (few, many) = if a.jobs.len() < b.jobs.len() { (a, b) } else { (b, a) };
    (!few.jobs.is_empty() && few.jobs.len() < many.jobs.len() && few.jobs.iter().all(|j| many.has(j.0))).then_some((few, many))
}

/// The jobs of `few` run clearly slower beside the others of `many`.
fn slowed_by(few: &Period, many: &Period) -> bool {
    let beside: f64 = many.jobs.iter().filter(|j| few.has(j.0)).map(|j| j.1).sum();
    beside < few.total() * SLOWED_BY
}

/// While all of `jobs` run, another writer to the device `key` does not help. `with`:
/// only one that also uses this device (the running ones meet there too, so either
/// may be the one that is full).
struct Full {
    key: String,
    with: Option<String>,
    jobs: Vec<u64>,
}

struct Watch {
    now: Period,
    since: Instant,
    /// The last period that was long enough.
    before: Option<Period>,
    judged: bool,
}

/// `dest`: None for a delete.
fn route_of(sources: &[PathBuf], dest: Option<&Path>, mv: bool) -> Route {
    use crate::volume;
    let mut vols: Vec<(volume::Volume, bool, bool)> = Vec::new();
    let mut parents: Vec<&Path> = sources.iter().filter_map(|s| s.parent()).collect();
    parents.dedup();
    for (p, write) in parents.into_iter().map(|p| (p, false)).chain(dest.map(|d| (d, true))) {
        if let Some(v) = volume::of(p) {
            match vols.iter_mut().find(|x| x.0.id == v.id) {
                Some(x) => {
                    x.1 |= !write;
                    x.2 |= write;
                }
                None => vols.push((v, !write, write)),
            }
        }
    }
    let instant = mv && vols.len() == 1;
    let mut devices: Vec<Dev> = Vec::new();
    for (v, read, write) in &vols {
        for key in v.keys() {
            match devices.iter_mut().find(|d| d.key == key) {
                Some(d) => {
                    d.read |= read;
                    d.write |= write;
                }
                None => devices.push(Dev { key, kind: v.kind, root: v.root.display().to_string(), read: *read, write: *write }),
            }
        }
    }
    let twins = vols.iter().any(|(v, _, write)| *write && crate::volume::flash(v.kind) && matches!(v.fs.as_str(), "NTFS" | "ReFS"));
    Route { devices, instant, twins }
}

/// The drive or share of a path: `C:\a\b` -> `C:\`, `\\host\share\x` -> `\\host\share\`.
fn root(p: &str) -> String {
    if cfg!(not(windows)) {
        return crate::drives::root_of(Path::new(p)).map_or(String::new(), |r| r.display().to_string());
    }
    Path::new(p).components().take_while(|c| matches!(c, std::path::Component::Prefix(_) | std::path::Component::RootDir)).collect::<PathBuf>().display().to_string()
}

/// "C:\" -> "C:"; a share stays as it is.
fn letter(root: &str) -> &str {
    match root.strip_suffix('\\') {
        Some(r) if r.len() == 2 => r,
        _ => root,
    }
}

fn tree_size(p: &Path) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::read_dir(p).map_or(0, |rd| rd.flatten().map(|e| tree_size(&e.path())).sum()),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// Where a job stands in the queue.
#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    /// Not started and held back by the user.
    Held,
    /// Waits for its devices (or a slot): not started yet, or sent back to the queue.
    Waiting,
    Running,
    Paused,
    /// Everything else is done: only its questions are left.
    Ask,
}

/// A conflict's answer picked in the window, not applied yet.
struct Pick {
    id: u64,
    act: crate::copy::Act,
    /// What will happen, shown under the file's name.
    note: String,
}

struct Task {
    id: u64,
    kind: JobKind,
    label: String,
    /// Copy/move/delete: source folder and destination, for the queue table.
    from: String,
    to: String,
    /// Copy/move: the names of the sources, and their sizes once the route thread
    /// has summed them (empty until then).
    names: Vec<String>,
    sizes: Arc<Mutex<Vec<u64>>>,
    open: Option<PathBuf>,
    progress: Arc<Progress>,
    /// Some while queued; taken when the worker starts.
    work: Option<Work>,
    rx: Option<Receiver<Result<(), String>>>,
    /// The last start: of the worker, or after the queue let it go on.
    started: Option<Instant>,
    /// Units per second, one sample per second, newest last.
    speed: VecDeque<f32>,
    /// Samples without progress, one after the other, while it had no reason to wait.
    still: usize,
    /// `stands_for` at the start of the poll: one answer for all that is counted in it.
    stands: Option<String>,
    /// At the last sample: (time, units done).
    last: (Instant, u64),
    /// Bytes per second really copied, the last samples (see `Shared::copied`), and the
    /// count at the last one.
    moved: VecDeque<f64>,
    moved_at: u64,
    /// Copy/move: what to queue again for "Retry failed".
    retry: Option<Retry>,
    /// Delete: whether to the recycle bin.
    trash: Option<bool>,
    /// Copy/move: the job's rules being edited in the window.
    rules_edit: Option<crate::copy::RuleSet>,
    /// Copy/move/delete: the devices it uses (None: another kind of job), and the answer once it is there.
    route: Option<RouteSlot>,
    path: Option<Arc<Route>>,
    /// The slow drive it reads through the Smart Cache, by device key.
    cached: Option<String>,
    held: bool,
    /// Why it waits.
    why: String,
    /// Paused, sent back or asked a question while running: its speed says nothing about the devices.
    disturbed: bool,
    /// The window's fields: speed limit of the job and of each source (MB/s, as typed).
    limit_text: String,
    item_limits: Vec<String>,
    /// The row is open: conflicts, rules, sources.
    expanded: bool,
    picks: Vec<Pick>,
    /// The answer picked for all goes for the job's later conflicts too.
    later: bool,
}

#[derive(Clone)]
pub struct Retry {
    pub kind: JobKind,
    pub dest: PathBuf,
    pub rules: crate::copy::RuleSet,
    /// The dialog's rename mask and filter, kept for the retry.
    pub opts: crate::copy::Opts,
}

/// How the failed sources of a job are run again.
pub enum Redo {
    Transfer(Retry),
    Delete { trash: bool },
}

impl Task {
    fn bytes(&self) -> bool {
        self.kind != JobKind::Delete
    }
    /// It reads `d` through the Smart Cache.
    fn shares(&self, d: &Dev) -> bool {
        self.cached.as_ref() == Some(&d.key)
    }
    /// The device it stands still for: the slow source it is in line for, else its target.
    fn stands_for(&self) -> Option<&Dev> {
        let e = &self.progress.engine;
        if self.state() != State::Running || !self.bytes() || self.rate() > 0.0 || e.checking.load(Ordering::Relaxed) || e.limited() {
            return None;
        }
        if e.in_line.load(Ordering::Relaxed) {
            return self.devices().iter().find(|d| self.shares(d));
        }
        self.devices().iter().find(|d| d.write).filter(|_| self.still >= STILL)
    }
    /// It uses `d` but stands still for another device.
    fn idle_on(&self, d: &Dev) -> bool {
        self.stands.as_ref().is_some_and(|k| *k != d.key)
    }
    /// Its worker can wait: a job on devices, or one not started.
    fn pausable(&self) -> bool {
        self.route.is_some() || self.work.is_some()
    }
    fn title(&self) -> &'static str {
        match self.kind {
            JobKind::Copy => tr("copying"),
            JobKind::Move => tr("moving"),
            JobKind::Delete => tr("deleting"),
            JobKind::Extract => tr("extracting"),
            JobKind::Pack => tr("packing"),
            JobKind::Update => tr("updating"),
            JobKind::Test => tr("testing"),
            JobKind::Attributes => tr("attributes"),
        }
    }
    fn state(&self) -> State {
        let e = &self.progress.engine;
        if self.work.is_some() || e.parked.load(Ordering::Relaxed) {
            if self.held { State::Held } else { State::Waiting }
        } else if e.asking.load(Ordering::Relaxed) {
            State::Ask
        } else if e.paused.load(Ordering::Relaxed) {
            State::Paused
        } else {
            State::Running
        }
    }
    /// Running or paused: it has a card in the window and counts on its devices.
    fn live(&self) -> bool {
        matches!(self.state(), State::Running | State::Paused)
    }
    /// Units to do: what the worker has planned once it knows, else the summed sources.
    fn total(&self) -> u64 {
        let p = self.progress.total.load(Ordering::Relaxed);
        if self.rx.is_some() && p > 0 && !self.progress.engine.planning.load(Ordering::Relaxed) {
            return p;
        }
        let s: u64 = self.sizes.lock().map(|v| v.iter().sum()).unwrap_or(0);
        s.max(p)
    }
    fn done(&self) -> u64 {
        self.progress.done.load(Ordering::Relaxed).min(self.total())
    }
    fn frac(&self) -> f32 {
        let t = self.total();
        if t == 0 { 0.0 } else { (self.done() as f64 / t as f64) as f32 }
    }
    fn amount(&self, n: f64) -> String {
        if self.bytes() { util::fmt_size(n as u64) } else { format!("{n:.0}") }
    }
    /// Units per second now: the last 3 s, so the number does not jump.
    fn rate(&self) -> f64 {
        let n = self.speed.len().min(3);
        if n == 0 { 0.0 } else { self.speed.iter().rev().take(n).sum::<f32>() as f64 / n as f64 }
    }
    /// Bytes per second its devices really moved; None: not measured yet, or not told by
    /// the job (the data may not travel within one device: block clone, copy on the server).
    fn moving(&self) -> Option<f64> {
        (self.moved.len() >= MOVED && !self.devices().iter().any(|d| d.read && d.write)).then(|| self.moved.iter().sum::<f64>() / MOVED as f64)
    }
    /// Seconds left, from the last 60 s with newer samples weighing more; None: not known.
    fn eta(&self) -> Option<u64> {
        let (ws, wn) = self.speed.iter().enumerate().fold((0.0_f64, 0.0_f64), |(s, n), (i, v)| (s + *v as f64 * (i + 1) as f64, n + (i + 1) as f64));
        let rate = if wn > 0.0 { ws / wn } else { 0.0 };
        let left = self.total().saturating_sub(self.done());
        (rate > 0.0 && left > 0).then(|| (left as f64 / rate).ceil() as u64)
    }
    fn conflicts(&self) -> usize {
        self.progress.engine.conflicts.lock().map(|v| v.len()).unwrap_or(0)
    }
    /// The devices that count for the queue (none for a move inside one volume).
    fn devices(&self) -> &[Dev] {
        match &self.path {
            Some(r) if !r.instant => &r.devices,
            _ => &[],
        }
    }
}

/// A finished job, for the app to report and refresh after.
pub struct Done {
    pub kind: JobKind,
    pub result: Result<(), String>,
    /// Stopped by the user.
    pub cancelled: bool,
    pub open: Option<PathBuf>,
    /// Copy/move/delete: items not done with the reason, the programs that hold them,
    /// the top-level sources they belong to, and how to run those again.
    pub report: Vec<(PathBuf, String)>,
    pub holders: Vec<crate::locks::Program>,
    pub failed: Vec<PathBuf>,
    pub redo: Option<Redo>,
}

/// One device with jobs in the queue, as the drive strip shows it.
#[derive(Clone)]
struct Drive {
    key: String,
    kind: Kind,
    /// Every mount point seen on it.
    roots: Vec<String>,
    /// Jobs on it: running or paused, and of those the ones moving data.
    n: usize,
    active: usize,
    /// Of `n`: jobs that stand still for another device. They leave their place to others.
    idle: usize,
    reads: usize,
    writes: usize,
    deletes: usize,
    /// Readers through the Smart Cache: together they are one reader of the drive.
    shared: usize,
    /// Bytes per second its readers take, young ones estimated, and the most it can (0: not known).
    reading: f64,
    read_max: f64,
    /// The same for its writers.
    writing: f64,
    write_max: f64,
    /// A writer started too lately to tell what it did to the others.
    settling: bool,
    /// The job to send back to the queue: with it the drive writes less than without.
    back: Option<u64>,
    /// Just switched to Auto: only the oldest writer stays, the others are let in again
    /// one by one, by what they bring.
    afresh: bool,
    /// Bytes per second of its active jobs, and its learned speed (0: none yet).
    rate: f64,
    learned: f64,
    /// A job on it started less than `MEASURE` ago.
    young: bool,
    /// A job waits for it.
    waiting: bool,
    limit: Limit,
    /// Set by hand to more jobs than Auto would run, and they slow each other.
    over: bool,
}

impl Drive {
    fn letters(&self) -> String {
        self.roots.iter().map(|r| letter(r)).collect::<Vec<_>>().join(" ")
    }

    /// Room for one more job that uses it as `d`.
    fn room(&self, d: &Dev, delete: bool, shares: bool) -> bool {
        if let Limit::Hand(n) = self.limit {
            return self.n - self.idle < n;
        }
        if !crate::volume::flash(self.kind) {
            let n = self.n - self.idle;
            return n == 0 || (shares && n == self.shared);
        }
        if delete {
            return self.deletes < DELETES;
        }
        let line = shares || self.reads == 0 || self.read_max <= 0.0 || self.reading < self.read_max * UTIL_LIMIT;
        let write = self.writes == 0 || if self.write_max > 0.0 { self.writing < self.write_max * UTIL_LIMIT } else { !self.settling };
        (!d.write || write) && (!d.read || line)
    }

    /// Counts a job in (`by` 1) or out (-1).
    fn count(&mut self, d: &Dev, delete: bool, shares: bool, by: isize) {
        let add = |n: &mut usize, on: bool| *n = n.saturating_add_signed(if on { by } else { 0 });
        add(&mut self.n, true);
        add(&mut self.deletes, delete);
        add(&mut self.shared, shares);
        add(&mut self.reads, d.read && !delete);
        add(&mut self.writes, d.write && !delete);
    }

    /// On Auto: this job (`id`) is of a sort the device has too many of.
    fn excess(&self, id: u64, d: &Dev, delete: bool) -> bool {
        match self.limit {
            Limit::Hand(_) => false,
            Limit::Auto if !crate::volume::flash(self.kind) => self.n - self.idle > 1 && self.n - self.idle != self.shared,
            Limit::Auto => (delete && self.deletes > DELETES) || self.back == Some(id) || (self.afresh && d.write && !delete && self.writes > 1),
        }
    }
}

/// The toolbar tile's content.
struct Summary {
    frac: f32,
    text: String,
    eta: String,
    /// Something needs the user: an overloaded drive, a question.
    hot: bool,
}

#[derive(Default)]
pub struct Jobs {
    tasks: Vec<Task>,
    next: u64,
    window: bool,
    /// Units of the jobs finished since the queue was last empty: (bytes, items).
    finished: (u64, u64),
    drives: Vec<Drive>,
    full: Vec<Full>,
    /// Per slow drive read through the Smart Cache: when, and the bytes read until then.
    seen: HashMap<String, (Instant, u64)>,
    /// Devices switched to Auto since the last poll.
    afresh: Vec<String>,
    /// Per device key, for its readers (false) and its writers (true).
    watch: HashMap<(String, bool), Watch>,
    /// Why jobs of a device went back to the queue: (device key, text, shown until).
    notes: Vec<(String, String, Instant)>,
    /// The queue table is folded.
    folded: bool,
}

impl Jobs {
    /// Queues a job; `label` names it on the tile, `open` is opened when it succeeds.
    pub fn add(&mut self, kind: JobKind, label: String, open: Option<PathBuf>, work: impl FnOnce(&Progress) -> io::Result<()> + Send + 'static) {
        self.next += 1;
        self.tasks.push(Task {
            id: self.next,
            kind,
            label,
            from: String::new(),
            to: String::new(),
            names: Vec::new(),
            sizes: Arc::default(),
            open,
            progress: Arc::new(Progress::default()),
            work: Some(Box::new(work)),
            rx: None,
            started: None,
            speed: VecDeque::new(),
            still: 0,
            stands: None,
            last: (Instant::now(), 0),
            moved: VecDeque::new(),
            moved_at: 0,
            retry: None,
            trash: None,
            rules_edit: None,
            route: None,
            path: None,
            cached: None,
            held: false,
            why: String::new(),
            disturbed: false,
            limit_text: String::new(),
            item_limits: Vec::new(),
            expanded: false,
            picks: Vec::new(),
            later: false,
        });
    }

    /// Queues a copy or move through the copy engine.
    pub fn add_transfer(&mut self, kind: JobKind, label: String, sources: Vec<PathBuf>, dest: PathBuf, rules: crate::copy::RuleSet) {
        self.add_transfer_opts(kind, label, sources, dest, rules, crate::copy::Opts::default());
    }

    /// `add_transfer` with the F5/F6 dialog's rename mask and "only these" filter.
    pub fn add_transfer_opts(&mut self, kind: JobKind, label: String, sources: Vec<PathBuf>, dest: PathBuf, rules: crate::copy::RuleSet, opts: crate::copy::Opts) {
        let retry = Retry { kind, dest: dest.clone(), rules: rules.clone(), opts: opts.clone() };
        let slot: RouteSlot = Arc::default();
        let from = sources.first().and_then(|s| s.parent()).map(|p| p.display().to_string()).unwrap_or_default();
        let to = dest.display().to_string();
        let names: Vec<String> = sources.iter().map(|s| s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let sizes: Arc<Mutex<Vec<u64>>> = Arc::default();
        let (s2, srcs, d2, mv, z2) = (slot.clone(), sources.clone(), dest.clone(), kind == JobKind::Move, sizes.clone());
        std::thread::spawn(move || {
            let r = route_of(&srcs, Some(&d2), mv);
            *s2.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(r));
            let z: Vec<u64> = srcs.iter().map(|s| tree_size(s)).collect();
            *z2.lock().unwrap_or_else(|e| e.into_inner()) = z;
        });
        self.add(kind, label, None, crate::copy::job_with(sources, dest, kind == JobKind::Move, rules, opts));
        if let Some(t) = self.tasks.last_mut() {
            t.retry = Some(retry);
            t.route = Some(slot);
            t.from = from;
            t.to = to;
            t.item_limits = vec![String::new(); names.len()];
            t.names = names;
            t.sizes = sizes;
        }
    }

    /// Queues a delete: to the recycle bin, or for good.
    pub fn add_delete(&mut self, label: String, sources: Vec<PathBuf>, trash: bool) {
        let slot: RouteSlot = Arc::default();
        let from = sources.first().and_then(|s| s.parent()).map(|p| p.display().to_string()).unwrap_or_default();
        let names: Vec<String> = sources.iter().map(|s| s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let (s2, srcs) = (slot.clone(), sources.clone());
        // The sizes are not summed: an open folder listing would hold up its removal.
        std::thread::spawn(move || {
            let r = route_of(&srcs, None, false);
            *s2.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(r));
        });
        if trash {
            self.add(JobKind::Delete, label, None, crate::ops::trash(sources));
        } else {
            self.add(JobKind::Delete, label, None, crate::ops::delete(sources));
        }
        if let Some(t) = self.tasks.last_mut() {
            t.route = Some(slot);
            t.from = from;
            t.trash = Some(trash);
            t.to = tr(if trash { "job_trash" } else { "job_permanent" }).into();
            t.names = names;
        }
    }

    /// The devices with jobs on them, counted from the tasks as they stand.
    fn loads(&self, now: Instant) -> Vec<Drive> {
        let mut out: Vec<Drive> = Vec::new();
        for t in &self.tasks {
            let st = t.state();
            if st == State::Ask {
                continue;
            }
            let delete = t.kind == JobKind::Delete;
            for d in t.devices() {
                let i = out.iter().position(|x| x.key == d.key).unwrap_or_else(|| {
                    let speed = crate::volume::speed(&d.key).unwrap_or_default();
                    let limit = limit_of(d.kind, crate::volume::manual(&d.key));
                    out.push(Drive { key: d.key.clone(), kind: d.kind, roots: Vec::new(), n: 0, active: 0, idle: 0, reads: 0, writes: 0, deletes: 0, shared: 0, reading: 0.0, read_max: speed.read, writing: 0.0, write_max: speed.write, settling: false, back: None, afresh: self.afresh.contains(&d.key), rate: 0.0, learned: if speed.large > 0.0 { speed.large } else { speed.peak }, young: false, waiting: false, limit, over: false });
                    out.len() - 1
                });
                let x = &mut out[i];
                if !x.roots.contains(&d.root) {
                    x.roots.push(d.root.clone());
                    x.roots.sort();
                }
                match st {
                    State::Running if t.idle_on(d) => {
                        x.n += 1;
                        x.idle += 1;
                    }
                    State::Running | State::Paused => {
                        x.count(d, delete, t.shares(d), 1);
                        if st == State::Running {
                            let age = t.started.map_or(MEASURE, |s| now.duration_since(s));
                            let young = age < MEASURE;
                            x.active += 1;
                            x.young |= young;
                            if t.bytes() {
                                x.rate += t.rate();
                                if d.read {
                                    x.reading += if young { t.rate().max(expected(t, d, x.read_max)) } else { t.rate() };
                                }
                                if d.write {
                                    x.writing += if young { t.rate().max(expected(t, d, x.write_max)) } else { t.rate() };
                                    x.settling |= age < STEADY + MEASURE;
                                }
                            }
                        }
                    }
                    State::Waiting => x.waiting = true,
                    State::Held | State::Ask => {}
                }
            }
        }
        for x in &mut out {
            x.learned = x.learned.min(self.fed(&x.key));
            x.over = matches!(x.limit, Limit::Hand(_)) && x.active > capacity(x.kind) && slowed(x);
        }
        out
    }

    /// The most the other devices of its running jobs can move to or from device `key`:
    /// a fast drive beside slow ones is not overloaded. Infinite when not known.
    fn fed(&self, key: &str) -> f64 {
        let mut others: Vec<(&str, f64)> = Vec::new();
        for t in self.tasks.iter().filter(|t| t.state() == State::Running && t.devices().iter().any(|d| d.key == key)) {
            let speed = |d: &Dev| crate::volume::speed(&d.key).map_or(0.0, |s| s.peak);
            let slowest = t.devices().iter().filter(|d| d.key != key).map(|d| (d.key.as_str(), speed(d))).filter(|o| o.1 > 0.0).min_by(|a, b| a.1.total_cmp(&b.1));
            let Some(o) = slowest else { return f64::INFINITY };
            if !others.iter().any(|x| x.0 == o.0) {
                others.push(o);
            }
        }
        if others.is_empty() { f64::INFINITY } else { others.iter().map(|o| o.1).sum() }
    }

    /// Starts queued jobs, sends the excess of a device back to the queue, samples
    /// speeds and collects finished jobs.
    pub fn poll(&mut self, repaint: &RepaintHandle) -> Vec<Done> {
        let now = Instant::now();
        for t in self.tasks.iter_mut().filter(|t| t.path.is_none()) {
            if let Some(slot) = &t.route {
                t.path = slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
                t.cached = cache_source(t).map(|d| d.key.clone());
            }
        }
        for t in &mut self.tasks {
            t.stands = t.stands_for().map(|d| d.key.clone());
        }
        let mut drives = self.loads(now);
        self.compare(&mut drives, now);
        self.learn_speeds(&drives, now);
        self.park(&mut drives, now);
        self.afresh.clear();
        self.admit(&mut drives, now, repaint);
        let mut done = Vec::new();
        let finished = &mut self.finished;
        self.tasks.retain_mut(|t| {
            let Some(rx) = &t.rx else { return true };
            let st = t.state();
            // Beside others it only had a share of the device.
            if st != State::Running || t.devices().iter().any(|d| drives.iter().any(|x| x.key == d.key && x.active > 1)) {
                t.disturbed = true;
            }
            let dt = now.duration_since(t.last.0).as_secs_f32();
            // A job sent back to the queue has no speed: its graph starts again.
            if dt >= 1.0 && st != State::Waiting {
                let d = t.progress.done.load(Ordering::Relaxed);
                t.speed.push_back(d.saturating_sub(t.last.1) as f32 / dt);
                if t.speed.len() > GRAPH_SECS {
                    t.speed.pop_front();
                }
                let e = &t.progress.engine;
                // While it walks the source it may have nothing to copy yet.
                let waits = st != State::Running || [&e.in_line, &e.checking, &e.planning].iter().any(|w| w.load(Ordering::Relaxed));
                t.still = if d > t.last.1 || waits { 0 } else { t.still + 1 };
                t.last = (now, d);
                let copied = e.copied.load(Ordering::Relaxed);
                t.moved.push_back(copied.saturating_sub(t.moved_at) as f64 / dt as f64);
                t.moved_at = copied;
                if t.moved.len() > MOVED {
                    t.moved.pop_front();
                }
            }
            match rx.try_recv() {
                Ok(result) => {
                    if t.bytes() {
                        finished.0 += t.total();
                    } else {
                        finished.1 += t.total();
                    }
                    learn(t);
                    let e = &t.progress.engine;
                    let report = std::mem::take(&mut *e.report.lock().unwrap_or_else(|x| x.into_inner()));
                    let holders = std::mem::take(&mut *e.holders.lock().unwrap_or_else(|x| x.into_inner()));
                    let redo = t.retry.take().map(Redo::Transfer).or(t.trash.map(|trash| Redo::Delete { trash }));
                    let failed = std::mem::take(&mut *e.failed.lock().unwrap_or_else(|x| x.into_inner()));
                    done.push(Done { kind: t.kind, result, cancelled: t.progress.cancel.load(Ordering::Relaxed), open: t.open.take(), report, holders, failed, redo });
                    false
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => true,
                Err(_) => {
                    done.push(Done { kind: t.kind, result: Ok(()), cancelled: t.progress.cancel.load(Ordering::Relaxed), open: None, report: Vec::new(), holders: Vec::new(), failed: Vec::new(), redo: None });
                    false
                }
            }
        });
        self.notes.retain(|n| n.2 > now);
        self.drives = self.loads(now);
        crate::speedtest::set_busy(self.drives.iter().filter(|d| d.active > 0).map(|d| d.key.clone()).collect());
        if self.tasks.is_empty() {
            self.window = false;
            self.finished = (0, 0);
            self.notes.clear();
            self.watch.clear();
            self.full.clear();
        } else {
            repaint.request_after(Duration::from_millis(100));
        }
        done
    }

    /// The best speed seen of every drive with jobs, from what they really copy; of one
    /// read through the Smart Cache, from what was read of it.
    fn learn_speeds(&mut self, drives: &[Drive], now: Instant) {
        self.seen.retain(|k, _| drives.iter().any(|x| x.key == *k && x.shared > 0));
        for x in drives {
            if x.shared > 0 {
                let Some(n) = crate::cache::read_from(&x.key) else { continue };
                let (since, from) = *self.seen.entry(x.key.clone()).or_insert((now, n));
                let dt = now.duration_since(since);
                if n < from || dt >= STEADY {
                    self.seen.insert(x.key.clone(), (now, n));
                    crate::volume::learn_peak(&x.key, n.saturating_sub(from) as f64 / dt.as_secs_f64().max(STEADY.as_secs_f64()));
                }
                continue;
            }
            let jobs = self.tasks.iter().filter(|t| t.bytes() && t.state() == State::Running && t.devices().iter().any(|d| d.key == x.key));
            crate::volume::learn_peak(&x.key, jobs.filter_map(Task::moving).sum());
        }
    }

    /// Learns from jobs that came or went on a flash drive on Auto. Readers that slow
    /// each other show the most it can read, a writer that brings no more speed the
    /// most it can write; one that makes the whole slower goes back to the queue.
    fn compare(&mut self, drives: &mut [Drive], now: Instant) {
        let tasks = &self.tasks;
        self.full.retain(|f| f.jobs.iter().all(|id| tasks.iter().any(|t| t.id == *id && t.state() == State::Running)));
        for x in drives.iter_mut() {
            if x.limit != Limit::Auto || !crate::volume::flash(x.kind) {
                continue;
            }
            for write in [false, true] {
                let on = |t: &Task, w: bool| t.bytes() && t.state() == State::Running && t.devices().iter().any(|d| d.key == x.key && if w { d.write } else { d.read });
                let jobs: Vec<&Task> = self.tasks.iter().filter(|t| on(t, write)).collect();
                // Other work on the drive, or a speed limit, would set the pace.
                let mixed = self.tasks.iter().any(|t| on(t, !write) && !(write && on(t, true)));
                let id = (x.key.clone(), write);
                if jobs.is_empty() || mixed || x.shared > 0 || x.deletes > 0 || jobs.iter().any(|t| t.progress.engine.limited()) {
                    self.watch.remove(&id);
                    continue;
                }
                let period = Period { jobs: jobs.iter().map(|t| (t.id, t.rate())).collect() };
                let w = self.watch.entry(id).or_insert_with(|| Watch { now: period.clone(), since: now, before: None, judged: false });
                if !w.now.same_jobs(&period) {
                    if now.duration_since(w.since) >= STEADY {
                        w.before = Some(std::mem::take(&mut w.now));
                    }
                    (w.now, w.since, w.judged) = (period, now, false);
                    continue;
                }
                w.now = period;
                if now.duration_since(w.since) < STEADY {
                    continue;
                }
                if !write && x.read_max > 0.0 && w.now.total() > x.read_max * 1.05 {
                    x.read_max = w.now.total();
                    crate::volume::learn_read(&x.key, x.read_max);
                }
                if write && x.write_max > 0.0 && w.now.total() > x.write_max * 1.05 {
                    x.write_max = 0.0;
                    crate::volume::learn_write(&x.key, None);
                }
                if w.judged {
                    continue;
                }
                w.judged = true;
                let Some((few, many)) = w.before.as_ref().and_then(|b| nested(b, &w.now)) else { continue };
                if write {
                    // More in total: the drive had room, even if the others got less.
                    if !slowed_by(few, many) || many.total() * SLOWED_BY > few.total() {
                        continue;
                    }
                    let find = |id: u64| self.tasks.iter().find(|t| t.id == id);
                    let old: Vec<&Task> = few.jobs.iter().filter_map(|j| find(j.0)).collect();
                    let added: Vec<&Task> = many.jobs.iter().filter(|j| !few.has(j.0)).filter_map(|j| find(j.0)).collect();
                    // The task that left is gone: nothing tells where else it met the others.
                    if old.len() + added.len() < many.jobs.len() {
                        continue;
                    }
                    let other = added.iter().flat_map(|t| t.devices()).find(|d| d.key != x.key && old.iter().any(|o| o.devices().iter().any(|e| e.key == d.key)));
                    // Copies from one slow drive share its pace, that is what the Smart Cache is for.
                    if other.is_some_and(|d| added.iter().all(|t| t.shares(d))) {
                        continue;
                    }
                    if other.is_none() {
                        x.write_max = few.total().max(many.total());
                        crate::volume::learn_write(&x.key, Some(x.write_max));
                    }
                    let mut jobs: Vec<u64> = w.now.jobs.iter().map(|j| j.0).collect();
                    if many.total() < few.total() * SLOWED_BY {
                        x.back = added.iter().filter(|t| t.live()).max_by_key(|t| t.started).map(|t| t.id);
                        jobs.retain(|id| Some(*id) != x.back);
                    }
                    self.full.push(Full { key: x.key.clone(), with: other.map(|d| d.key.clone()), jobs });
                } else if slowed_by(few, many) && !self.tasks.iter().any(|t| many.has(t.id) && !few.has(t.id) && self.tasks.iter().any(|o| few.has(o.id) && shares_other(t, o, &x.key))) {
                    crate::volume::learn_read(&x.key, few.total().max(many.total()));
                }
            }
        }
    }

    /// A device on Auto with more jobs than it may have: the newest go back to the
    /// queue. Their workers wait where they are; the half-done file stays.
    fn park(&mut self, drives: &mut [Drive], now: Instant) {
        for i in 0..drives.len() {
            let key = drives[i].key.clone();
            let mut moved = 0;
            let was = drives[i].clone();
            loop {
                let x = &drives[i];
                let newest = self.tasks.iter_mut().filter(|t| t.live() && t.devices().iter().any(|d| d.key == key && !t.idle_on(d) && x.excess(t.id, d, t.kind == JobKind::Delete))).max_by_key(|t| t.started);
                let Some(t) = newest else { break };
                let id = t.id;
                // Asked while it still runs: a parked job stands for nothing.
                let idle: Vec<bool> = t.devices().iter().map(|d| t.idle_on(d)).collect();
                t.progress.engine.parked.store(true, Ordering::Relaxed);
                t.speed.clear();
                t.disturbed = true;
                for (d, idle) in t.devices().iter().zip(idle) {
                    if let Some(x) = drives.iter_mut().find(|x| x.key == d.key) {
                        if idle {
                            x.n -= 1;
                            x.idle -= 1;
                        } else {
                            x.count(d, t.kind == JobKind::Delete, t.shares(d), -1);
                            x.active = x.active.saturating_sub(1);
                        }
                        x.back = x.back.filter(|b| *b != id);
                        x.waiting = true;
                    }
                }
                moved += 1;
            }
            if moved > 0 {
                let mut text = String::new();
                if was.active > 1 && was.learned > 0.0 && was.rate < was.learned {
                    let loss = ((1.0 - was.rate / was.learned) * 100.0).round();
                    text = trf("drive_slower", &[&was.reads.to_string(), &was.writes.to_string(), &format!("{loss:.0}")]) + " ";
                }
                text += &trf("drive_moved", &[&moved.to_string()]);
                self.notes.retain(|n| n.0 != key);
                self.notes.push((key, text, now + NOTE));
            }
        }
    }

    /// Starts (or lets go on) every waiting job whose devices have room, in order.
    fn admit(&mut self, drives: &mut [Drive], now: Instant, repaint: &RepaintHandle) {
        let mut others = self.tasks.iter().filter(|t| t.rx.is_some() && t.route.is_none()).count();
        let mut running = self.tasks.iter().filter(|t| t.live() && !t.devices().is_empty()).count();
        let full_of = &self.full;
        for t in self.tasks.iter_mut() {
            if t.state() != State::Waiting {
                continue;
            }
            let go = match (&t.route, &t.path) {
                (None, _) => {
                    t.why = tr("queue_waits").into();
                    others < PARALLEL
                }
                (Some(_), None) => {
                    t.why = tr("queue_route").into();
                    false
                }
                (Some(_), Some(_)) => {
                    let delete = t.kind == JobKind::Delete;
                    let full: Vec<&str> = t.devices().iter().filter(|d| {
                        let full = d.write && !delete && full_of.iter().any(|f| f.key == d.key && f.with.as_ref().is_none_or(|k| t.devices().iter().any(|o| o.key == *k)));
                        drives.iter().any(|x| x.key == d.key && (!x.room(d, delete, t.shares(d)) || (full && x.limit == Limit::Auto)))
                    }).map(|d| letter(&d.root)).collect();
                    let slot = running < MAX_OPS || t.devices().is_empty();
                    let why = if full.is_empty() { tr("queue_waits").into() } else { trf("queue_busy", &[&full.join(" ")]) };
                    let free = full.is_empty() && slot;
                    t.why = why;
                    free
                }
            };
            if !go {
                continue;
            }
            if t.route.is_none() {
                others += 1;
            }
            running += !t.devices().is_empty() as usize;
            for d in t.devices() {
                if let Some(x) = drives.iter_mut().find(|x| x.key == d.key) {
                    x.count(d, t.kind == JobKind::Delete, t.shares(d), 1);
                    if d.read && t.bytes() {
                        x.reading += expected(t, d, x.read_max);
                    }
                    if d.write && t.bytes() {
                        x.writing += expected(t, d, x.write_max);
                        x.settling = true;
                    }
                }
            }
            t.why.clear();
            t.started = Some(now);
            t.still = 0;
            t.moved.clear();
            t.moved_at = t.progress.engine.copied.load(Ordering::Relaxed);
            t.last = (now, t.progress.done.load(Ordering::Relaxed));
            match t.work.take() {
                Some(work) => {
                    if let (Some(key), Some(r)) = (&t.cached, &t.path) {
                        *t.progress.engine.cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::copy::CacheUse { key: key.clone(), id: t.id, twins: r.twins, network: r.devices.iter().any(|d| d.key == *key && d.kind == Kind::Network) });
                    }
                    let (tx, rx) = channel();
                    let (p, rp) = (t.progress.clone(), repaint.clone());
                    std::thread::spawn(move || {
                        let _ = tx.send(work(&p).map_err(|e| e.to_string()));
                        rp.request();
                    });
                    t.rx = Some(rx);
                }
                None => t.progress.engine.parked.store(false, Ordering::Relaxed),
            }
        }
    }

    fn cancel(&mut self, id: u64) {
        // Queued: just drop it. Running: the worker stops at its next check.
        self.tasks.retain(|t| !(t.id == id && t.work.is_some()));
        if let Some(t) = self.tasks.iter().find(|t| t.id == id) {
            t.progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Jobs running or waiting (copy, move, delete, remote, extension jobs).
    /// "Copying file.txt" per job, for the quit warning.
    pub fn labels(&self) -> Vec<String> {
        let ask = |t: &Task| match t.conflicts() {
            0 => String::new(),
            n => format!(" ({})", trf("conflicts_decide", &[&n.to_string()])),
        };
        self.tasks.iter().map(|t| format!("{} {}{}", t.title(), t.label, ask(t))).collect()
    }

    /// Open conflicts of all jobs.
    fn conflicts(&self) -> usize {
        self.tasks.iter().map(Task::conflicts).sum()
    }

    /// The tile: progress over the jobs measured in bytes (finished ones count, held
    /// ones do not); items only when no job has bytes.
    fn summary(&self) -> Summary {
        let counted = |bytes: bool| self.tasks.iter().filter(move |t| t.bytes() == bytes && t.state() != State::Held);
        let bytes = self.finished.0 > 0 || counted(true).next().is_some();
        let fin = if bytes { self.finished.0 } else { self.finished.1 };
        let all = fin + counted(bytes).map(Task::total).sum::<u64>();
        let ok = fin + counted(bytes).map(Task::done).sum::<u64>();
        let live: Vec<&Task> = self.tasks.iter().filter(|t| t.live()).collect();
        let run: Vec<&&Task> = live.iter().filter(|t| t.state() == State::Running).collect();
        let mut text = match (run.len(), live.len()) {
            (0, 0) => tr("jobs_idle").to_string(),
            (0, n) => trf("jobs_paused", &[&n.to_string()]),
            (1, 1) => live[0].title().to_string(),
            (n, _) => trf("jobs_running", &[&n.to_string()]),
        };
        let over: Vec<String> = self.drives.iter().filter(|d| d.over).map(Drive::letters).collect();
        if !over.is_empty() {
            text += &format!(", {}", trf("drive_over", &[&over.join(" ")]));
        }
        let ask = self.conflicts();
        if ask > 0 {
            text += &format!(", {}", trf("conflicts_decide", &[&ask.to_string()]));
        }
        let rate: f64 = run.iter().filter(|t| t.bytes() == bytes).map(|t| t.speed.iter().rev().take(10).sum::<f32>() as f64 / t.speed.len().clamp(1, 10) as f64).sum();
        let eta = match run.is_empty() {
            true => String::new(),
            false if rate > 0.0 => trf("job_eta", &[&fmt_secs((all.saturating_sub(ok) as f64 / rate).ceil() as u64)]),
            false => trf("job_eta", &["--:--"]),
        };
        Summary { frac: if all == 0 { 0.0 } else { (ok as f64 / all as f64).min(1.0) as f32 }, text, eta, hot: !over.is_empty() || ask > 0 }
    }

    /// Percentage, text and time always fit: the tile grows with them.
    pub fn tile_width(&self, p: &guirust::paint::Painter) -> f32 {
        if self.tasks.is_empty() {
            return 0.0;
        }
        let s = self.summary();
        let eta = if s.eta.is_empty() { 0.0 } else { gfx::width(p, &s.eta) + TILE_GAP };
        TILE_W.max(gfx::width(p, "100%") + TILE_GAP + gfx::width(p, &s.text) + eta + 2.0 * TILE_PAD).ceil()
    }

    /// One toolbar tile for the whole queue: percentage, what runs, time left, a bar
    /// under them. A click opens or closes the window.
    pub fn tiles(&mut self, ui: &mut Ui, h: f32) {
        if self.tasks.is_empty() {
            return;
        }
        let c = theme::p();
        let s = self.summary();
        let w = self.tile_width(ui.painter());
        let lh = gfx::line_height(ui.painter());
        let th = (lh + 16.0).min(h);
        let slot = ui.allocate(vec2(w, h));
        let r = Rect::from_min_size(pos(slot.left(), slot.center().y - th * 0.5), vec2(w, th));
        let resp = ui.interact(r, ui.make_id("job_tile"), Sense::CLICK);
        let p = ui.painter().with_clip(r);
        p.rect(r, 0.0, if resp.hovered { theme::over(c.button, c.hover) } else { c.button });
        let (x0, x1, cy) = (r.left() + TILE_PAD, r.right() - TILE_PAD, r.top() + 4.0 + lh * 0.5);
        let mark = if s.hot { c.warn } else { c.accent };
        gfx::text_left(&p, x0, cy, &format!("{:.0}%", (s.frac * 100.0).floor()), c.text);
        gfx::text_left(&p, x0 + gfx::width(&p, "100%") + TILE_GAP, cy, &s.text, if s.hot { c.warn } else { c.text_dim });
        gfx::text_right(&p, x1, cy, &s.eta, c.text_dim);
        let bar = Rect::from_min_max(pos(x0, r.bottom() - 7.0), pos(x1, r.bottom() - 4.0));
        p.rect(bar, 0.0, c.cursor_inactive);
        p.rect(Rect::from_min_size(bar.min, vec2(bar.width() * s.frac, bar.height())), 0.0, mark);
        if resp.clicked {
            self.window = !self.window;
        }
    }

    /// Call after queueing a copy or move from a dialog: opens the window. Beside other
    /// jobs it stays as it is: the user has put it away, or sees it.
    pub fn placed(&mut self) {
        self.window |= self.tasks.len() == 1;
    }

    fn start_all(&mut self) {
        for t in &mut self.tasks {
            t.progress.engine.paused.store(false, Ordering::Relaxed);
            t.held = false;
        }
    }

    #[cfg(all(test, windows))]
    pub fn window_open(&self) -> bool {
        self.window
    }

    /// Answers the first open conflict.
    #[cfg(test)]
    pub fn answer_first(&mut self, act: crate::copy::Act, all: bool) {
        for t in &self.tasks {
            let e = &t.progress.engine;
            let id = e.conflicts.lock().ok().and_then(|v| v.first().map(|c| c.id));
            if let Some(id) = id {
                e.answer(id, act, all);
                return;
            }
        }
    }
}

/// The drive a copy reads through the Smart Cache: its only source, apart from the
/// target, and slow, by its type or by its measured speed as the preferences say.
fn cache_source(t: &Task) -> Option<&Dev> {
    let tuning = crate::copy::tuning();
    if tuning.cache_mb == 0 || !matches!(t.kind, JobKind::Copy | JobKind::Move) {
        return None;
    }
    let mut from = t.devices().iter().filter(|d| d.read);
    let (Some(d), None) = (from.next(), from.next()) else { return None };
    let speed = |d: &Dev| crate::volume::speed(&d.key).map_or(0.0, |s| s.peak);
    let slow = if tuning.cache_by_speed { speed(d) > 0.0 && t.devices().iter().filter(|o| o.write).any(|o| speed(d) < speed(o)) } else { !crate::volume::flash(d.kind) };
    (slow && !d.write).then_some(d)
}

/// What a job not measured yet will read from `d` (or write to it): the learned pace of the slowest
/// other device it uses, else all that `d` can.
fn expected(t: &Task, d: &Dev, max: f64) -> f64 {
    let others = t.devices().iter().filter(|o| o.key != d.key).filter_map(|o| crate::volume::speed(&o.key)).map(|s| s.peak).filter(|v| *v > 0.0);
    others.fold(max, f64::min)
}

/// Two jobs meet on a device other than `key`.
fn shares_other(a: &Task, b: &Task, key: &str) -> bool {
    a.devices().iter().any(|d| d.key != key && b.devices().iter().any(|e| e.key == d.key))
}

/// Its active jobs together are clearly slower than the device alone.
fn slowed(d: &Drive) -> bool {
    d.learned > 0.0 && !d.young && d.rate < d.learned * SLOW
}

/// A finished copy teaches its devices their speed; not when anything else set
/// the pace (pause, speed limit, waiting for answers, an error, a cancel).
fn learn(t: &Task) {
    let Some(start) = t.started else { return };
    let p = &t.progress;
    let e = &p.engine;
    let clean = t.bytes() && !t.disturbed && !p.cancel.load(Ordering::Relaxed) && !e.limited() && e.report.lock().map(|r| r.is_empty()).unwrap_or(false);
    if !clean {
        return;
    }
    let (bytes, files) = (p.done.load(Ordering::Relaxed), e.files_done.load(Ordering::Relaxed));
    // Skipped files took no time; within one device the data may not have travelled.
    if e.copied.load(Ordering::Relaxed) < bytes || t.devices().iter().any(|d| d.read && d.write) {
        return;
    }
    let secs = start.elapsed().as_secs_f64();
    for d in t.devices() {
        crate::volume::learn(&d.key, d.kind, bytes, files, secs);
    }
}

/// "4:07", "1:02:15".
fn fmt_secs(s: u64) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rp() -> RepaintHandle {
        RepaintHandle::headless()
    }

    #[test]
    fn route_shows_the_drive() {
        if cfg!(windows) {
            assert_eq!(root(r"C:\a\b"), r"C:\");
            assert_eq!(root(r"\\192.0.2.10\DEV\x\y"), r"\\192.0.2.10\DEV\");
        } else {
            assert_eq!(root("/proc/self/x"), "/proc");
        }
        assert_eq!(letter(r"C:\"), "C:");
        assert_eq!(letter(r"\\host\share\"), r"\\host\share\");
        assert_eq!(fmt_secs(247), "4:07");
        assert_eq!(fmt_secs(3735), "1:02:15");
    }

    fn drive(kind: Kind, limit: Limit) -> Drive {
        Drive { key: "x".into(), kind, roots: Vec::new(), n: 0, active: 0, idle: 0, reads: 0, writes: 0, deletes: 0, shared: 0, reading: 0.0, read_max: 0.0, writing: 0.0, write_max: 0.0, settling: false, back: None, afresh: false, rate: 0.0, learned: 0.0, young: false, waiting: false, limit, over: false }
    }

    #[test]
    fn admission_per_device() {
        let dev = |read, write| Dev { key: "x".into(), kind: Kind::Ssd, root: String::new(), read, write };
        let (r, w, del) = (dev(true, false), dev(false, true), dev(true, false));
        // One head: a single job of any sort, whatever was set by hand.
        assert_eq!(limit_of(Kind::Hdd, Some(5)), Limit::Auto);
        let mut x = drive(Kind::Hdd, Limit::Auto);
        assert!(x.room(&r, false, false) && x.room(&del, true, false));
        x.count(&r, false, false, 1);
        assert!(!x.room(&r, false, false) && !x.room(&w, false, false) && !x.room(&del, true, false));
        // Readers through the Smart Cache go together, and only with each other.
        let mut x = drive(Kind::Usb, Limit::Auto);
        for _ in 0..3 {
            assert!(x.room(&r, false, true));
            x.count(&r, false, true, 1);
        }
        assert!(!x.room(&r, false, false) && !x.room(&del, true, false) && !x.excess(1, &r, false));
        // Flash: readers until the known limit of the line.
        let mut x = drive(Kind::Nvme, Limit::Auto);
        for _ in 0..10 {
            assert!(x.room(&r, false, false));
            x.count(&r, false, false, 1);
        }
        (x.read_max, x.reading) = (100.0, 84.0);
        assert!(x.room(&r, false, false));
        x.reading = 85.0;
        assert!(!x.room(&r, false, false));
        // Its deletes are counted on their own.
        for _ in 0..2 {
            assert!(x.room(&w, false, false) && x.room(&del, true, false));
            x.count(&del, true, false, 1);
        }
        assert!(x.room(&w, false, false) && !x.room(&del, true, false));
        // Writers: one by one until the limit is known, then below it.
        let mut x = drive(Kind::Ssd, Limit::Auto);
        x.count(&w, false, false, 1);
        x.settling = true;
        assert!(!x.room(&w, false, false) && x.room(&r, false, false));
        x.settling = false;
        assert!(x.room(&w, false, false));
        (x.write_max, x.writing) = (100.0, 84.0);
        assert!(x.room(&w, false, false));
        x.writing = 85.0;
        assert!(!x.room(&w, false, false));
        // By hand only the count matters.
        let mut x = drive(Kind::Ssd, limit_of(Kind::Ssd, Some(2)));
        x.count(&w, false, false, 1);
        assert!(x.room(&w, false, false));
        x.count(&w, false, false, 1);
        assert!(!x.room(&r, false, false) && !x.excess(1, &w, false));
    }

    /// Only a job added to the same others tells whether it slows them.
    #[test]
    fn periods_are_compared() {
        let p = |v: &[(u64, f64)]| Period { jobs: v.to_vec() };
        let (one, two) = (p(&[(1, 100.0)]), p(&[(1, 60.0), (2, 60.0)]));
        for (a, b) in [(&one, &two), (&two, &one)] {
            let (few, many) = nested(a, b).unwrap();
            assert!(slowed_by(few, many));
        }
        // A slow second job beside a first one at full speed says nothing.
        assert!(!slowed_by(&one, &p(&[(1, 98.0), (2, 5.0)])));
        assert!(nested(&one, &p(&[(2, 60.0), (3, 60.0)])).is_none());
        assert!(nested(&one, &one).is_none());
    }

    /// Slower beside each other: the drive learns its limit, and the added writer goes back.
    #[test]
    fn jobs_that_slow_each_other_teach_the_drive() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        for write in [false, true] {
            let mut jobs = Jobs::default();
            let key = if write { "test-teach-w" } else { "test-teach-r" };
            for _ in 0..2 {
                fake(&mut jobs, &[(key, Kind::Nvme)], &stop);
            }
            for t in &mut jobs.tasks {
                let mut r = Route { devices: t.devices().to_vec(), instant: false, twins: false };
                (r.devices[0].read, r.devices[0].write) = (!write, write);
                t.path = Some(Arc::new(r));
            }
            jobs.tasks[1].held = true;
            jobs.poll(&rp());
            let t0 = Instant::now();
            let step = |jobs: &mut Jobs, rates: &[f32], after: u64| {
                for (t, r) in jobs.tasks.iter_mut().zip(rates) {
                    t.speed = [*r; 3].into();
                }
                let now = t0 + Duration::from_secs(after);
                let mut d = jobs.loads(now);
                jobs.compare(&mut d, now);
                d.remove(0)
            };
            step(&mut jobs, &[100e6], 0);
            step(&mut jobs, &[100e6], 5);
            jobs.tasks[1].held = false;
            jobs.tasks[0].started = Instant::now().checked_sub(STEADY + MEASURE);
            jobs.poll(&rp());
            assert_eq!(states(&jobs), [State::Running, State::Running]);
            step(&mut jobs, &[40e6, 40e6], 6);
            let d = step(&mut jobs, &[40e6, 40e6], 11);
            if write {
                assert_eq!(crate::volume::speed(key).unwrap().write, 100e6);
                assert_eq!(d.back, Some(jobs.tasks[1].id));
                let now = t0 + Duration::from_secs(11);
                jobs.park(&mut [d], now);
                assert_eq!(states(&jobs), [State::Running, State::Waiting]);
                // Not again beside the same job, however slow it gets.
                for t in &mut jobs.tasks {
                    t.speed = [1e6; 3].into();
                }
                let mut d = jobs.loads(now);
                jobs.admit(&mut d, now, &rp());
                assert_eq!(states(&jobs), [State::Running, State::Waiting]);
            } else {
                assert_eq!(crate::volume::speed(key).unwrap().read, 100e6);
            }
            for t in &jobs.tasks {
                t.progress.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Two copies from a slow share, one in line for it, leave room on a fast target.
    #[test]
    fn a_slow_source_does_not_fill_a_fast_target() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut jobs = Jobs::default();
        let (nas, ssd, to) = ("test-slow-z", "test-slow-d", "test-slow-c");
        for (from, kind) in [(nas, Kind::Network), (nas, Kind::Network), (ssd, Kind::ExtSsd)] {
            fake(&mut jobs, &[(from, kind), (to, Kind::Nvme)], &stop);
            let t = jobs.tasks.last_mut().unwrap();
            let mut devices = t.devices().to_vec();
            (devices[0].read, devices[0].write) = (true, false);
            t.path = Some(Arc::new(Route { devices, instant: false, twins: false }));
            t.cached = (kind == Kind::Network).then(|| from.to_string());
        }
        let rates = [104e6, 0.0, 400e6];
        // Each new writer is given time to show what it does.
        for running in 1..=3 {
            jobs.poll(&rp());
            assert_eq!(states(&jobs).iter().filter(|s| **s == State::Running).count(), running);
            for (t, r) in jobs.tasks.iter_mut().zip(rates) {
                t.speed = [r as f32; 3].into();
                t.started = t.started.and(Instant::now().checked_sub(STEADY + MEASURE));
            }
        }
        // With a known limit: by the speed, not by the count.
        for t in &jobs.tasks {
            t.progress.engine.parked.store(t.id == jobs.tasks[2].id, Ordering::Relaxed);
        }
        crate::volume::learn_write(to, Some(110e6));
        jobs.poll(&rp());
        assert_eq!(states(&jobs), [State::Running, State::Running, State::Waiting]);
        crate::volume::learn_write(to, Some(2000e6));
        jobs.poll(&rp());
        assert_eq!(states(&jobs), [State::Running; 3]);
        stop.store(true, Ordering::Relaxed);
        while !jobs.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            jobs.poll(&rp());
        }
    }

    /// A job that stands still for its target leaves its source disk to others.
    #[test]
    fn a_job_at_a_standstill_gives_way() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut jobs = Jobs::default();
        for to in ["test-still-d", "test-still-e"] {
            fake(&mut jobs, &[("test-still-h", Kind::Hdd), (to, Kind::ExtSsd)], &stop);
        }
        jobs.poll(&rp());
        assert_eq!(states(&jobs), [State::Running, State::Waiting]);
        jobs.tasks[0].still = STILL - 1;
        jobs.poll(&rp());
        assert_eq!(states(&jobs), [State::Running, State::Waiting], "not at once");
        // It checks a file: that is work too.
        let t = &mut jobs.tasks[0];
        let mut r = Route { devices: t.devices().to_vec(), instant: false, twins: false };
        (r.devices[0].read, r.devices[0].write) = (true, false);
        t.path = Some(Arc::new(r));
        t.still = STILL;
        t.progress.engine.checking.store(true, Ordering::Relaxed);
        jobs.poll(&rp());
        assert_eq!(states(&jobs), [State::Running, State::Waiting]);
        jobs.tasks[0].progress.engine.checking.store(false, Ordering::Relaxed);
        assert_eq!(jobs.tasks[0].stands_for().unwrap().key, "test-still-d");
        jobs.poll(&rp());
        assert_eq!(states(&jobs), [State::Running, State::Running]);
        // Sent back because of its target, it leaves the other's place on the source alone.
        let now = Instant::now();
        let mut d = jobs.loads(now);
        let at = |d: &[Drive], k: &str| d.iter().position(|x| x.key == k).unwrap();
        let (source, target) = (at(&d, "test-still-h"), at(&d, "test-still-d"));
        assert_eq!((d[source].n, d[source].idle), (2, 1));
        d[target].back = Some(jobs.tasks[0].id);
        jobs.park(&mut d, now);
        assert_eq!(states(&jobs), [State::Waiting, State::Running]);
        assert_eq!((d[source].n, d[source].idle, d[source].writes), (1, 0, 1));
        stop.store(true, Ordering::Relaxed);
        while !jobs.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            jobs.poll(&rp());
        }
    }

    /// A fast drive that slow ones feed is not overloaded.
    #[test]
    fn slow_sources_do_not_overload_a_fast_drive() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut jobs = Jobs::default();
        let (fast, a, b) = ("test-fed-f", "test-fed-a", "test-fed-b");
        for (k, v) in [(fast, 3000e6), (a, 100e6), (b, 150e6)] {
            crate::volume::set_tested(k, v, v);
        }
        for slow in [a, b] {
            fake(&mut jobs, &[(fast, Kind::Nvme), (slow, Kind::Hdd)], &stop);
        }
        jobs.poll(&rp());
        assert_eq!(states(&jobs), [State::Running; 2]);
        assert_eq!(jobs.fed(fast), 250e6);
        assert_eq!(jobs.loads(Instant::now()).iter().find(|d| d.key == fast).unwrap().learned, 250e6);
        assert_eq!(jobs.fed(a), 3000e6);
        stop.store(true, Ordering::Relaxed);
        while !jobs.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            jobs.poll(&rp());
        }
    }

    /// Only what was copied teaches a drive: not skipped files, nor work within one drive.
    #[test]
    fn skipped_files_teach_no_speed() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut jobs = Jobs::default();
        let key = "test-peak-p";
        fake(&mut jobs, &[(key, Kind::Nvme)], &stop);
        jobs.poll(&rp());
        let peak = || crate::volume::speed(key).map_or(0.0, |s| s.peak);
        let go = |jobs: &mut Jobs, copied: u64| {
            for _ in 0..MOVED {
                let t = &mut jobs.tasks[0];
                t.progress.done.fetch_add(500_000_000, Ordering::Relaxed);
                t.progress.engine.copied.fetch_add(copied, Ordering::Relaxed);
                t.last.0 = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
                jobs.poll(&rp());
            }
            jobs.poll(&rp());
        };
        go(&mut jobs, 0);
        assert_eq!(peak(), 0.0);
        go(&mut jobs, 100_000_000);
        assert!((90e6..=100e6).contains(&peak()), "{}", peak());
        let mut r = Route { devices: jobs.tasks[0].devices().to_vec(), instant: false, twins: false };
        r.devices[0].read = true;
        jobs.tasks[0].path = Some(Arc::new(r));
        go(&mut jobs, 900_000_000);
        assert!(peak() <= 100e6);
        stop.store(true, Ordering::Relaxed);
        while !jobs.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            jobs.poll(&rp());
        }
    }

    /// Real copies through the queue, for a look at the drives: SD_REAL="from>to|from>to",
    /// SD_SECS (30). Prints every job's state and MB/s each second, then cancels.
    #[test]
    #[ignore]
    fn real_copies_side_by_side() {
        let secs = std::env::var("SD_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(30);
        let mut jobs = Jobs::default();
        for c in std::env::var("SD_REAL").unwrap().split('|') {
            let (from, to) = c.split_once('>').unwrap();
            jobs.add_transfer(JobKind::Copy, from.into(), vec![from.into()], to.into(), crate::copy::RuleSet::new("t"));
        }
        for tick in 0..secs * 10 {
            jobs.poll(&rp());
            if tick % 10 == 9 {
                let line: Vec<String> = jobs.tasks.iter().map(|t| format!("{:?} {:.0}{}", t.state(), t.speed.back().unwrap_or(&0.0) / 1e6, t.stands_for().map(|d| format!(" waits {}", d.root)).unwrap_or_default())).collect();
                println!("{:3} s  {}", tick / 10 + 1, line.join("  |  "));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        for t in &jobs.tasks {
            t.progress.cancel.store(true, Ordering::Relaxed);
            println!("{} {:?}", t.label, t.progress.engine.report.lock().unwrap());
        }
        while !jobs.is_empty() {
            jobs.poll(&rp());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A delete holds its drive like the copies, pauses, and goes on.
    #[test]
    fn delete_pauses_and_goes_on() {
        let dir = std::env::temp_dir().join(format!("sc_jobdel_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("a"), b"x").unwrap();
        let rp = rp();
        let mut jobs = Jobs::default();
        jobs.add_delete("sub".into(), vec![dir.join("sub")], false);
        jobs.placed();
        jobs.tasks[0].progress.engine.paused.store(true, Ordering::Relaxed);
        for _ in 0..200 {
            jobs.poll(&rp);
            if jobs.tasks[0].work.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(states(&jobs), [State::Paused]);
        assert!(!jobs.tasks[0].devices().is_empty() && dir.join("sub").exists());
        jobs.start_all();
        for _ in 0..200 {
            if jobs.is_empty() {
                break;
            }
            jobs.poll(&rp);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(jobs.is_empty() && !dir.join("sub").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A transfer on made-up devices whose worker ends when `stop` is set.
    fn fake(jobs: &mut Jobs, devs: &[(&str, Kind)], stop: &Arc<std::sync::atomic::AtomicBool>) -> u64 {
        let stop = stop.clone();
        jobs.add(JobKind::Copy, "x".into(), None, move |p| {
            while !stop.load(Ordering::Relaxed) && !p.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        });
        let t = jobs.tasks.last_mut().unwrap();
        let devices = devs.iter().map(|(k, kind)| Dev { key: k.to_string(), kind: *kind, root: format!("{}:\\", k.chars().last().unwrap().to_ascii_uppercase()), read: false, write: true }).collect();
        t.route = Some(Arc::default());
        t.path = Some(Arc::new(Route { devices, instant: false, twins: false }));
        t.id
    }

    fn states(jobs: &Jobs) -> Vec<State> {
        jobs.tasks.iter().map(Task::state).collect()
    }

    /// A count set by hand holds back new jobs only; Auto sends the excess back to the
    /// queue, where it can be held, and a higher count lets it go on.
    #[test]
    fn excess_goes_back_to_the_queue() {
        let rp = rp();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut jobs = Jobs::default();
        let key = "test-excess-a";
        crate::volume::set_manual(key, Some(2));
        for _ in 0..3 {
            fake(&mut jobs, &[(key, Kind::Network)], &stop);
        }
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Running, State::Running, State::Waiting]);
        assert_eq!(jobs.tasks[2].why, trf("queue_busy", &["A:"]));
        crate::volume::set_manual(key, Some(1));
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Running, State::Running, State::Waiting]);
        // The second one started later: it is the one to go back.
        jobs.tasks[1].started = Some(Instant::now() + Duration::from_secs(1));
        crate::volume::set_manual(key, None);
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Running, State::Waiting, State::Waiting]);
        assert!(jobs.tasks[1].rx.is_some(), "its worker stays alive");
        assert_eq!(jobs.notes.len(), 1);
        assert_eq!(jobs.drives[0].n, 1);
        jobs.tasks[1].held = true;
        crate::volume::set_manual(key, Some(3));
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Running, State::Held, State::Running]);
        jobs.tasks[1].held = false;
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Running, State::Running, State::Running]);
        crate::volume::set_manual(key, None);
        stop.store(true, Ordering::Relaxed);
        for t in &jobs.tasks {
            t.progress.engine.parked.store(false, Ordering::Relaxed);
        }
        while !jobs.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            jobs.poll(&rp);
        }
    }

    /// A job with only questions left holds no device; answered, it queues for it again.
    #[test]
    fn asking_job_frees_its_device() {
        let rp = rp();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut jobs = Jobs::default();
        let key = "test-ask-b";
        fake(&mut jobs, &[(key, Kind::Hdd)], &stop);
        fake(&mut jobs, &[(key, Kind::Hdd)], &stop);
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Running, State::Waiting]);
        jobs.tasks[0].progress.engine.asking.store(true, Ordering::Relaxed);
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Ask, State::Running]);
        // The answer arrives: the job waits for the busy disk instead of running beside the other.
        jobs.tasks[0].progress.engine.parked.store(true, Ordering::Relaxed);
        jobs.tasks[0].progress.engine.asking.store(false, Ordering::Relaxed);
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Waiting, State::Running]);
        stop.store(true, Ordering::Relaxed);
        jobs.tasks[0].progress.engine.parked.store(false, Ordering::Relaxed);
        while !jobs.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            jobs.poll(&rp);
        }
    }

    /// The tile counts bytes: a held job is left out, a finished one stays in.
    #[test]
    fn tile_summary_counts_bytes() {
        let rp = rp();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut jobs = Jobs::default();
        let a = fake(&mut jobs, &[("test-sum-c", Kind::Nvme)], &stop);
        fake(&mut jobs, &[("test-sum-d", Kind::Nvme)], &stop);
        jobs.tasks[1].held = true;
        jobs.poll(&rp);
        assert_eq!(states(&jobs), [State::Running, State::Held]);
        jobs.finished.0 = 300;
        let p = &jobs.tasks.iter().find(|t| t.id == a).unwrap().progress;
        p.total.store(100, Ordering::Relaxed);
        p.done.store(100, Ordering::Relaxed);
        jobs.tasks[1].progress.total.store(1000, Ordering::Relaxed);
        let s = jobs.summary();
        assert_eq!(s.frac, 1.0);
        assert_eq!(s.text, tr("copying"));
        assert!(!s.hot);
        stop.store(true, Ordering::Relaxed);
        jobs.tasks.retain(|t| t.work.is_none());
        while !jobs.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            jobs.poll(&rp);
        }
    }
}
