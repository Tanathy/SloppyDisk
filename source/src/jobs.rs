//! Background job queue: every copy/move/delete/archive job is queued. Copy and
//! move jobs are admitted per device (Smart Queue): each holds the physical disks
//! (or network share) it reads and writes, and a device takes only as many jobs
//! as suits its kind (one job on HDD, USB and network, several on NVMe). A job whose devices are
//! free starts even if an earlier one waits; a move within one volume (a rename)
//! never waits. Other jobs: at most `PARALLEL` at once. The queue shows as one small tile in the toolbar; a click
//! opens the details in their own window (progress, speed graph of the last
//! 60 s), closing it leaves the tile. The tile's × stops every job.
//! Repaints run (every 100 ms) only while a job is alive; idle stays at 0 frames.

use crate::i18n::{tr, trf};
use crate::ops::{JobKind, Progress};
use crate::{gfx, theme, util};
use guirust::geom::{pos, vec2, Rect};
use guirust::ui::{RichText, ScrollArea, Sense, Ui, Window};
use guirust::{Frame, RepaintHandle, ViewportOptions};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Smallest width of the toolbar job tile.
pub const TILE_W: f32 = 220.0;
/// Tile: inner padding, gap between title and bar, shortest bar, side of the × square.
const TILE_PAD: f32 = 10.0;
const TILE_GAP: f32 = 10.0;
const TILE_BAR: f32 = 100.0;
const TILE_X: f32 = 24.0;

pub const PARALLEL: usize = 2;
/// The details window's viewport id.
pub const VIEWPORT: &str = "jobs";
const GRAPH_SECS: usize = 60;
/// A device with a learned speed takes another job only below this utilization.
const UTIL_LIMIT: f64 = 0.85;
/// A new job's speed is known after this long; until then its device takes no more.
const MEASURE: Duration = Duration::from_secs(3);

type Work = Box<dyn FnOnce(&Progress) -> io::Result<()> + Send>;

/// The devices a copy/move job uses: (device key, kind, shown name).
#[derive(Default)]
struct Route {
    devices: Vec<(String, crate::volume::Kind, String)>,
    /// A move inside one volume: renames only, no data moves.
    instant: bool,
}

/// Found on a helper thread: volume queries can be slow on a network share.
type RouteSlot = Arc<std::sync::Mutex<Option<Route>>>;

/// How many copy jobs a device takes at once.
fn capacity(k: crate::volume::Kind) -> usize {
    use crate::volume::Kind::*;
    match k {
        Nvme | Ram => 4,
        Ssd => 2,
        // One at a time: parallel streams only share the same line, bridge or head.
        _ => 1,
    }
}

fn route_of(sources: &[PathBuf], dest: &Path, mv: bool) -> Route {
    use crate::volume;
    let mut vols: Vec<volume::Volume> = Vec::new();
    let mut parents: Vec<&Path> = sources.iter().filter_map(|s| s.parent()).collect();
    parents.dedup();
    for p in parents.into_iter().chain(Some(dest)) {
        if let Some(v) = volume::of(p) {
            if !vols.iter().any(|x| x.id == v.id) {
                vols.push(v);
            }
        }
    }
    let instant = mv && vols.len() == 1;
    let mut devices: Vec<(String, volume::Kind, String)> = Vec::new();
    for v in &vols {
        // With a learned speed: "D:\ (USB, ~38 MB/s)".
        let learned = v.disks.first().and_then(|d| volume::speed(&format!("disk{d}"))).filter(|s| s.large > 0.0);
        let name = match learned {
            Some(s) => format!("{} ({}, ~{}/s)", v.root.display(), v.kind.label(), crate::util::fmt_size(s.large as u64)),
            None => format!("{} ({})", v.root.display(), v.kind.label()),
        };
        let keys: Vec<String> = if v.disks.is_empty() { vec![v.id.clone()] } else { v.disks.iter().map(|d| format!("disk{d}")).collect() };
        for k in keys {
            if !devices.iter().any(|d| d.0 == k) {
                devices.push((k, v.kind, name.clone()));
            }
        }
    }
    Route { devices, instant }
}

/// The drive or share of a path: `C:\a\b` -> `C:\`, `\\host\share\x` -> `\\host\share\`.
fn root(p: &str) -> String {
    Path::new(p).components().take_while(|c| matches!(c, std::path::Component::Prefix(_) | std::path::Component::RootDir)).collect::<PathBuf>().display().to_string()
}

fn tree_size(p: &Path) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::read_dir(p).map_or(0, |rd| rd.flatten().map(|e| tree_size(&e.path())).sum()),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

struct Task {
    id: u64,
    kind: JobKind,
    label: String,
    /// Copy/move: source folder and destination, for the queue table.
    from: String,
    to: String,
    /// Copy/move: bytes to transfer, summed on the route thread (`u64::MAX`: not yet).
    size: Arc<std::sync::atomic::AtomicU64>,
    open: Option<PathBuf>,
    progress: Arc<Progress>,
    /// Some while queued; taken when the worker starts.
    work: Option<Work>,
    rx: Option<Receiver<Result<(), String>>>,
    started: Option<Instant>,
    /// Units per second, one sample per second, newest last.
    speed: VecDeque<f32>,
    /// Copy/move, sampled with `speed`: files per second, and what happened in that
    /// second (a mark on the graph).
    files: VecDeque<f32>,
    marks: VecDeque<Mark>,
    /// At the last sample: (time, bytes done, files done, report entries).
    last: (Instant, u64),
    last_files: (u64, usize),
    /// Copy/move: what to queue again for "Retry failed".
    retry: Option<Retry>,
    /// Copy/move: the job's rules being edited in the details window.
    rules_edit: Option<crate::copy::RuleSet>,
    /// Copy/move: the devices it uses (None: not a transfer).
    route: Option<RouteSlot>,
    /// Waiting: started by hand ("Start now"), held back ("Pause"), and why it waits.
    force: bool,
    held: bool,
    why: String,
    /// Paused or asked a question while running: its speed says nothing about the devices.
    disturbed: bool,
}

#[derive(Clone)]
pub struct Retry {
    pub kind: JobKind,
    pub dest: PathBuf,
    pub rules: crate::copy::RuleSet,
    /// The dialog's rename mask and filter, kept for the retry.
    pub opts: crate::copy::Opts,
}

impl Task {
    fn bytes(&self) -> bool {
        self.kind != JobKind::Delete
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
        }
    }
    fn frac(&self) -> f32 {
        let t = self.progress.total.load(Ordering::Relaxed);
        let d = self.progress.done.load(Ordering::Relaxed);
        if t == 0 {
            0.0
        } else {
            (d as f64 / t as f64).min(1.0) as f32
        }
    }
    fn amount(&self, n: f64) -> String {
        if self.bytes() {
            util::fmt_size(n as u64)
        } else {
            format!("{n:.0}")
        }
    }
}

/// A finished job, for the app to report and refresh after.
pub struct Done {
    pub kind: JobKind,
    pub result: Result<(), String>,
    pub open: Option<PathBuf>,
    /// Copy/move: items not done with the reason, the top-level sources they belong
    /// to, and how to run those again.
    pub report: Vec<(PathBuf, String)>,
    pub failed: Vec<PathBuf>,
    pub retry: Option<Retry>,
}

#[derive(Default)]
pub struct Jobs {
    tasks: Vec<Task>,
    next: u64,
    window: bool,
    /// Jobs finished since the queue was last empty (for "3/7" on the tile).
    finished: usize,
    /// Devices in use: (shown name, key, utilization 0..1 if the speed is known, jobs).
    loads: Vec<(String, String, f32, usize)>,
    /// Job counts lowered after a step back, per device key (this session only).
    cap: HashMap<String, usize>,
    /// The conflict answer goes to every following conflict of the job.
    conflict_all: bool,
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
            size: Arc::new(u64::MAX.into()),
            open,
            progress: Arc::new(Progress::default()),
            work: Some(Box::new(work)),
            rx: None,
            started: None,
            speed: VecDeque::new(),
            files: VecDeque::new(),
            marks: VecDeque::new(),
            last: (Instant::now(), 0),
            last_files: (0, 0),
            retry: None,
            rules_edit: None,
            route: None,
            force: false,
            held: false,
            why: String::new(),
            disturbed: false,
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
        let size: Arc<std::sync::atomic::AtomicU64> = Arc::new(u64::MAX.into());
        let (s2, srcs, d2, mv, z2) = (slot.clone(), sources.clone(), dest.clone(), kind == JobKind::Move, size.clone());
        std::thread::spawn(move || {
            let r = route_of(&srcs, &d2, mv);
            *s2.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            z2.store(srcs.iter().map(|s| tree_size(s)).sum(), Ordering::Relaxed);
        });
        self.add(kind, label, None, crate::copy::job_with(sources, dest, kind == JobKind::Move, rules, opts));
        if let Some(t) = self.tasks.last_mut() {
            t.retry = Some(retry);
            t.route = Some(slot);
            t.from = from;
            t.to = to;
            t.size = size;
        }
    }

    /// Starts queued jobs, samples speeds and collects finished ones.
    pub fn poll(&mut self, repaint: &RepaintHandle) -> Vec<Done> {
        let now = Instant::now();
        // Per device among the running jobs: count, bytes/s now, youngest start.
        // Plus the running non-transfer jobs.
        let mut busy: HashMap<String, usize> = HashMap::new();
        let mut rate: HashMap<String, f64> = HashMap::new();
        let mut young: HashMap<String, bool> = HashMap::new();
        let mut others = 0;
        self.loads.clear();
        for t in self.tasks.iter().filter(|t| t.rx.is_some()) {
            match &t.route {
                Some(slot) => {
                    if let Some(r) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|r| !r.instant) {
                        let now_rate = t.speed.iter().rev().take(3).sum::<f32>() as f64 / t.speed.len().clamp(1, 3) as f64;
                        let fresh = t.started.is_some_and(|s| s.elapsed() < MEASURE);
                        for d in &r.devices {
                            *busy.entry(d.0.clone()).or_default() += 1;
                            *rate.entry(d.0.clone()).or_default() += now_rate;
                            *young.entry(d.0.clone()).or_default() |= fresh;
                            if !self.loads.iter().any(|l| l.0 == d.2) {
                                self.loads.push((d.2.clone(), d.0.clone(), 0.0, 0));
                            }
                        }
                    }
                }
                None => others += 1,
            }
        }
        // Utilization per device, and the step back: several jobs on one device that
        // together are clearly slower than it alone (a seeking HDD, a thrashing
        // USB stick) lower its job count for this session.
        for l in &mut self.loads {
            let n = busy.get(&l.1).copied().unwrap_or(0);
            let r = rate.get(&l.1).copied().unwrap_or(0.0);
            let learned = crate::volume::speed(&l.1).map_or(0.0, |s| s.large);
            l.2 = if learned > 0.0 { (r / learned) as f32 } else { 0.0 };
            l.3 = n;
            if n > 1 && learned > 0.0 && !young.get(&l.1).copied().unwrap_or(false) && r < learned * 0.6 {
                let cap = self.cap.entry(l.1.clone()).or_insert(n);
                *cap = (*cap).min(n - 1).max(1);
            }
        }
        for t in self.tasks.iter_mut() {
            if t.work.is_none() {
                continue;
            }
            let go = if t.force {
                true
            } else if t.held {
                t.why = tr("queue_held").into();
                false
            } else {
                match &t.route {
                    None => {
                        t.why = tr("queue_waits").into();
                        others < PARALLEL
                    }
                    Some(slot) => match slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                        None => {
                            t.why = tr("queue_route").into();
                            false
                        }
                        Some(r) if r.instant => true,
                        Some(r) => {
                            let full: Vec<&str> = r.devices.iter().filter(|d| device_full(&d.0, d.1, &busy, &young, &rate, &self.cap)).map(|d| d.2.as_str()).collect();
                            t.why = trf("queue_busy", &[&full.join(", ")]);
                            full.is_empty()
                        }
                    },
                }
            };
            if !go {
                continue;
            }
            match &t.route {
                Some(slot) => {
                    if let Some(r) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|r| !r.instant) {
                        for d in &r.devices {
                            *busy.entry(d.0.clone()).or_default() += 1;
                            // Not measured yet: nothing more on this device until it is.
                            young.insert(d.0.clone(), true);
                        }
                    }
                }
                None => others += 1,
            }
            if let Some(work) = t.work.take() {
                let (tx, rx) = channel();
                let (p, rp) = (t.progress.clone(), repaint.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(work(&p).map_err(|e| e.to_string()));
                    rp.request();
                });
                t.rx = Some(rx);
                t.started = Some(now);
                t.last = (now, 0);
                t.why.clear();
            }
        }
        let mut done = Vec::new();
        self.tasks.retain_mut(|t| {
            let Some(rx) = &t.rx else { return true };
            let e = &t.progress.engine;
            if e.paused.load(Ordering::Relaxed) || !e.conflicts.lock().map(|c| c.is_empty()).unwrap_or(true) {
                t.disturbed = true;
            }
            let dt = now.duration_since(t.last.0).as_secs_f32();
            if dt >= 1.0 {
                let d = t.progress.done.load(Ordering::Relaxed);
                t.speed.push_back(d.saturating_sub(t.last.1) as f32 / dt);
                let f = e.files_done.load(Ordering::Relaxed);
                let errors = e.report.lock().map(|r| r.len()).unwrap_or(0);
                t.files.push_back(f.saturating_sub(t.last_files.0) as f32 / dt);
                t.marks.push_back(if errors > t.last_files.1 {
                    Mark::Error
                } else if !e.conflicts.lock().map(|c| c.is_empty()).unwrap_or(true) {
                    Mark::Question
                } else if e.paused.load(Ordering::Relaxed) {
                    Mark::Paused
                } else {
                    Mark::None
                });
                for q in [&mut t.speed, &mut t.files] {
                    if q.len() > GRAPH_SECS {
                        q.pop_front();
                    }
                }
                if t.marks.len() > GRAPH_SECS {
                    t.marks.pop_front();
                }
                t.last = (now, d);
                t.last_files = (f, errors);
            }
            match rx.try_recv() {
                Ok(result) => {
                    self.finished += 1;
                    learn(t);
                    let e = &t.progress.engine;
                    let report = std::mem::take(&mut *e.report.lock().unwrap_or_else(|x| x.into_inner()));
                    let failed = std::mem::take(&mut *e.failed.lock().unwrap_or_else(|x| x.into_inner()));
                    done.push(Done { kind: t.kind, result, open: t.open.take(), report, failed, retry: t.retry.take() });
                    false
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => true,
                Err(_) => {
                    done.push(Done { kind: t.kind, result: Ok(()), open: None, report: Vec::new(), failed: Vec::new(), retry: None });
                    false
                }
            }
        });
        if self.tasks.is_empty() {
            self.window = false;
            self.finished = 0;
        } else {
            repaint.request_after(Duration::from_millis(100));
        }
        done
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
        self.tasks.iter().map(|t| format!("{} {}", t.title(), t.label)).collect()
    }

    /// What the tile names: the kind of the jobs, or "jobs" when they differ.
    fn tile_title(&self) -> &'static str {
        let first = &self.tasks[0];
        if self.tasks.iter().all(|t| t.kind == first.kind) { first.title() } else { tr("jobs") }
    }

    /// Overall progress: finished jobs count as whole, queued ones as zero.
    fn tile_frac(&self) -> f32 {
        let n = self.tasks.len() + self.finished;
        (self.finished as f32 + self.tasks.iter().map(Task::frac).sum::<f32>()) / n.max(1) as f32
    }

    /// Title, bar and × always fit: the tile grows with a long title.
    pub fn tile_width(&self, p: &guirust::paint::Painter) -> f32 {
        if self.tasks.is_empty() {
            return 0.0;
        }
        TILE_W.max(gfx::width(p, self.tile_title()) + TILE_BAR + 2.0 * TILE_PAD + TILE_GAP + TILE_X).ceil()
    }

    /// One toolbar tile for the whole queue: the title, a progress bar and a × that
    /// stops every job. A click opens the details window.
    pub fn tiles(&mut self, ui: &mut Ui, h: f32) {
        if self.tasks.is_empty() {
            return;
        }
        let c = theme::p();
        let w = self.tile_width(ui.painter());
        let th = (gfx::line_height(ui.painter()) + 12.0).min(h);
        let slot = ui.allocate(vec2(w, h));
        let r = Rect::from_min_size(pos(slot.left(), slot.center().y - th * 0.5), vec2(w, th));
        let x_rect = Rect::from_min_max(pos(r.right() - TILE_X, r.top()), r.max);
        let x = ui.interact(x_rect, ui.make_id("job_tile_x"), Sense::CLICK);
        let resp = ui.interact(r, ui.make_id("job_tile"), Sense::CLICK);
        let p = ui.painter().with_clip(r);
        p.rect(r, 0.0, if resp.hovered && !x.hovered { theme::over(c.button, c.hover) } else { c.button });
        if x.hovered {
            p.rect(x_rect.shrink(3.0), 0.0, c.cursor_inactive);
        }
        // Drawn cross: crisp at any size, no font glyph.
        let (m, d) = (x_rect.center(), 4.0);
        let xc = if x.hovered { c.text } else { c.text_dim };
        p.polyline(vec![pos(m.x - d, m.y - d), pos(m.x + d, m.y + d)], 1.2, xc);
        p.polyline(vec![pos(m.x - d, m.y + d), pos(m.x + d, m.y - d)], 1.2, xc);
        let title = self.tile_title();
        let cy = r.center().y;
        gfx::text_left(&p, r.left() + TILE_PAD, cy, title, c.text);
        let bar = Rect::from_min_max(pos(r.left() + TILE_PAD + gfx::width(&p, title) + TILE_GAP, cy - 2.0), pos(x_rect.left() - 2.0, cy + 2.0));
        p.rect(bar, 0.0, c.cursor_inactive);
        p.rect(Rect::from_min_size(bar.min, vec2(bar.width() * self.tile_frac(), bar.height())), 0.0, c.text);
        ui.tooltip(&x, tr("abort_all"));
        if x.clicked {
            let ids: Vec<u64> = self.tasks.iter().map(|t| t.id).collect();
            for id in ids {
                self.cancel(id);
            }
        } else if resp.clicked {
            self.window = !self.window;
        }
    }

    /// Opens (true: [OK] in the F5/F6 dialog) or keeps closed (false: [Background])
    /// the details window; the toolbar tile shows either way.
    pub fn set_window(&mut self, open: bool) {
        self.window = open;
    }

    /// Call at the start of every frame of every window. In the details window it
    /// draws the content and returns true (the caller draws nothing else there); in
    /// the main window it keeps the details window open while wanted.
    pub fn viewport(&mut self, f: &mut Frame) -> bool {
        if f.viewport() == VIEWPORT {
            theme::apply(&mut f.style());
            if crate::chrome::title_bar(f, tr("jobs")) {
                self.window = false;
            }
            f.central_panel_m(guirust::Margins { left: 8.0, top: 8.0, right: 1.0, bottom: 8.0 }, |ui| {
                ScrollArea::vertical().id("jobs_scroll").edge(8.0).show(ui, |ui| self.details(ui));
            });
            crate::chrome::frame(f);
            return true;
        }
        if f.viewport_closed(VIEWPORT) {
            self.window = false;
        }
        if self.window && !self.tasks.is_empty() {
            f.show_viewport(VIEWPORT, ViewportOptions { title: tr("jobs").into(), size: (720.0, 460.0), min_size: Some((420.0, 260.0)), resizable: true, placement: if theme::l().popup_center { guirust::Placement::OverMain } else { guirust::Placement::Os }, decorations: false, modal: false, ..Default::default() });
        }
        false
    }

    /// Details: one section per job, speed graph for the running ones.
    fn details(&mut self, ui: &mut Ui) {
        let c = theme::p();
        let mut cancel = None;
        let mut swap = None;
        {
            // Running jobs: full details.
            for (i, t) in self.tasks.iter_mut().filter(|t| t.work.is_none()).enumerate() {
                if i > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.title()).strong());
                    ui.label_dim(t.label.as_str());
                });
                let current = t.progress.current.lock().map(|s| s.clone()).unwrap_or_default();
                if !current.is_empty() {
                    ui.label_dim(current);
                }
                let e = &t.progress.engine;
                let ld = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
                let notice = e.notice.lock().map(|s| s.clone()).unwrap_or_default();
                if !notice.is_empty() {
                    ui.label(RichText::new(notice).color(c.error));
                }
                // Two bars side by side: the file in work, and the whole job.
                if t.retry.is_some() && ld(&e.file_total) > 0 {
                    let mut files = trf("job_total_files", &[&ld(&e.files_done).to_string(), &ld(&e.files_total).to_string()]);
                    // Copying already runs while the tree is walked; the totals still grow.
                    if e.planning.load(Ordering::Relaxed) {
                        files = format!("{files}  ({})", tr("still_counting"));
                    }
                    bars(ui, &[(tr("job_file").to_string(), ld(&e.file_done) as f32 / ld(&e.file_total).max(1) as f32), (files, t.frac())]);
                } else {
                    bars(ui, &[(String::new(), t.frac())]);
                }
                let total = t.progress.total.load(Ordering::Relaxed) as f64;
                let done = t.progress.done.load(Ordering::Relaxed) as f64;
                let secs = t.started.map_or(0.0, |s| s.elapsed().as_secs_f64()).max(0.001);
                let avg = done / secs;
                // "Now": the last 3 s, so the number does not jump.
                let recent: Vec<f32> = t.speed.iter().rev().take(3).copied().collect();
                let now = if recent.is_empty() { avg } else { (recent.iter().sum::<f32>() / recent.len() as f32) as f64 };
                // Remaining time from the last 60 s, newer samples weigh more: adapts fast.
                let (ws, wn) = t.speed.iter().enumerate().fold((0.0_f64, 0.0_f64), |(s, n), (i, v)| (s + *v as f64 * (i + 1) as f64, n + (i + 1) as f64));
                let rate = if wn > 0.0 { ws / wn } else { avg };
                let eta = if rate > 0.0 { ((total - done).max(0.0) / rate) as u64 } else { 0 };
                graph(ui, &t.speed, t.retry.is_some().then_some((&t.files, &t.marks)), (now as f32, &format!("{}/s", t.amount(now))));
                // No speed yet, or nothing left: a "0:00:00" would mislead.
                if eta > 0 {
                    ui.label(trf("job_stats3", &[&t.amount(done), &t.amount(total), &fmt_secs(eta)]));
                } else {
                    ui.label(trf("job_stats2", &[&t.amount(done), &t.amount(total)]));
                }
                ui.horizontal(|ui| {
                    let paused = e.paused.load(Ordering::Relaxed);
                    if t.retry.is_some() && ui.button(tr(if paused { "resume" } else { "pause" })).clicked {
                        e.paused.store(!paused, Ordering::Relaxed);
                    }
                    // Abort: the job stops at once and removes its half-written file.
                    if ui.button(tr("abort")).clicked {
                        cancel = Some(t.id);
                    }
                    if t.retry.is_some() {
                        // Speed limit for this job only; the preference is the start value.
                        let mut mb = (e.limit.load(Ordering::Relaxed) / 1_000_000) as u32;
                        let old = mb;
                        ui.combo_box(&format!("job_speed{}", t.id), &crate::rules_ui::speed_label(mb), 120.0, |ui| {
                            for v in crate::rules_ui::SPEEDS {
                                ui.selectable_value(&mut mb, v, crate::rules_ui::speed_label(v).as_str());
                            }
                        });
                        if mb != old {
                            e.limit.store(mb as u64 * 1_000_000, Ordering::Relaxed);
                        }
                    }
                    if t.retry.is_some() && ui.button(tr("conflict_rules")).clicked {
                        t.rules_edit = if t.rules_edit.is_some() { None } else { Some(e.rules()) };
                    }
                });
                // Edited rules apply to what is left and to the open questions; the
                // rule book in the preferences stays as it was.
                if let Some(r) = &mut t.rules_edit {
                    if crate::rules_ui::overwrite_ui(ui, &format!("job{}", t.id), r) {
                        t.progress.engine.set_rules(r.clone());
                        if let Some(rt) = &mut t.retry {
                            rt.rules = r.clone();
                        }
                    }
                }
            }
            // Device utilization: how much of each device's learned speed is in use.
            if !self.loads.is_empty() {
                ui.separator();
                for (name, _, util, n) in &self.loads {
                    ui.horizontal(|ui| {
                        ui.label_dim(trf("device_jobs", &[name, &n.to_string()]));
                    });
                    if *util > 0.0 {
                        ui.progress_bar(util.min(1.0), Some(&format!("{:.0}%", util * 100.0)));
                    }
                }
            }
        }
        // The queue, under the running jobs' details: every job in order with its state.
        ui.separator();
        ui.label(RichText::new(tr("queue_title")).strong());
        let waiting: Vec<usize> = (0..self.tasks.len()).filter(|&i| self.tasks[i].work.is_some()).collect();
        ui.grid("queue_grid", |ui| {
            for key in ["queue_col_op", "queue_col_route", "queue_col_what", "queue_col_size"] {
                ui.label_dim(tr(key));
            }
            ui.label("");
            ui.end_row();
            for i in 0..self.tasks.len() {
                let t = &mut self.tasks[i];
                let n = waiting.iter().position(|&w| w == i);
                ui.vertical(|ui| {
                    ui.label(format!("{}. {}", i + 1, t.title()));
                    if n.is_some() {
                        ui.label_dim(if t.why.is_empty() { tr("queued") } else { t.why.as_str() });
                    }
                });
                if t.from.is_empty() {
                    ui.label("");
                } else {
                    // Drives only: full paths would not fit the table; they are in the tooltip.
                    let r = ui.label(format!("{} → {}", root(&t.from), root(&t.to)));
                    ui.tooltip(&r, &format!("{}\n→ {}", t.from, t.to));
                }
                ui.label(t.label.as_str());
                let total = match t.size.load(Ordering::Relaxed) {
                    u64::MAX => t.progress.total.load(Ordering::Relaxed),
                    n => n,
                };
                let size = if total > 0 { t.amount(total as f64) } else { String::new() };
                ui.vertical(|ui| {
                    ui.label(size);
                    if n.is_none() {
                        ui.label_dim(format!("{:.0}%", t.frac() * 100.0));
                    }
                });
                ui.horizontal(|ui| {
                    let btn = |ui: &mut Ui, text: &str, tip: &str| {
                        let b = ui.small_button(text);
                        ui.tooltip(&b, tip);
                        b.clicked
                    };
                    match n {
                        Some(n) => {
                            if btn(ui, "▶", tr("queue_start_now")) {
                                t.force = true;
                            }
                            if btn(ui, if t.held { "⏵" } else { "⏸" }, tr(if t.held { "resume" } else { "pause" })) {
                                t.held = !t.held;
                            }
                            if n > 0 && btn(ui, "▲", tr("queue_up")) {
                                swap = Some((i, waiting[n - 1]));
                            }
                            if n + 1 < waiting.len() && btn(ui, "▼", tr("queue_down")) {
                                swap = Some((i, waiting[n + 1]));
                            }
                        }
                        None if t.retry.is_some() => {
                            let e = &t.progress.engine;
                            let paused = e.paused.load(Ordering::Relaxed);
                            if btn(ui, if paused { "⏵" } else { "⏸" }, tr(if paused { "resume" } else { "pause" })) {
                                e.paused.store(!paused, Ordering::Relaxed);
                            }
                        }
                        None => {}
                    }
                    if btn(ui, "×", tr("abort")) {
                        cancel = Some(t.id);
                    }
                });
                ui.end_row();
            }
        });
        if let Some(id) = cancel {
            self.cancel(id);
        }
        if let Some((a, b)) = swap {
            self.tasks.swap(a, b);
        }
    }

    /// Answers the first open conflict (headless walk-through).
    pub fn answer_first(&mut self, act: crate::copy::Act, all: bool) {
        for t in &self.tasks {
            let e = &t.progress.engine;
            let id = e.conflicts.lock().ok().and_then(|v| v.first().map(|c| c.id));
            if let Some(id) = id {
                e.answer(id, act, all);
                if let Ok(mut v) = e.conflicts.lock() {
                    v.clear();
                }
                return;
            }
        }
    }

    /// "File already exists": the oldest open question of any copy job. The job goes
    /// on with the other files meanwhile.
    /// A copy waits for an answer to a conflict.
    pub fn has_conflict(&self) -> bool {
        self.tasks.iter().any(|t| !t.progress.engine.conflicts.lock().map(|v| v.is_empty()).unwrap_or(true))
    }

    pub fn conflict_ui(&mut self, ui: &mut Ui) {
        let c = theme::p();
        let Some(t) = self.tasks.iter().find(|t| !t.progress.engine.conflicts.lock().map(|v| v.is_empty()).unwrap_or(true)) else { return };
        let e = &t.progress.engine;
        let Some((id, src, dst, new, old)) = e.conflicts.lock().ok().and_then(|v| v.first().map(|k| (k.id, k.src.clone(), k.dst.clone(), k.new, k.old))) else { return };
        let pending = e.conflicts.lock().map(|v| v.len()).unwrap_or(0);
        let mut answer = None;
        let mut cancel = false;
        let mut edit_rules = false;
        Window::new(tr("exists_title")).id("conflict_window").detached(crate::detached()).width(520.0).show(ui, |ui| {
            let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            ui.label(RichText::new(name).strong());
            ui.label_dim(dst.to_string_lossy().as_ref());
            let date = |t: Option<std::time::SystemTime>| util::fmt_date(t, &theme::date_format());
            // 2 s tolerance (FAT): closer dates count as equal.
            let tol = std::time::Duration::from_secs(2);
            let newer = matches!((new.1, old.1), (Some(a), Some(b)) if a > b + tol);
            let older = matches!((new.1, old.1), (Some(a), Some(b)) if a + tol < b);
            ui.grid("conflict_grid", |ui| {
                ui.label(tr("existing"));
                ui.label(format!("{}   {}", util::fmt_size(old.0), date(old.1)));
                ui.end_row();
                ui.label(tr("conflict_new"));
                let mut what = Vec::new();
                if newer {
                    what.push(tr("newer"));
                } else if older {
                    what.push(tr("older"));
                }
                if new.0 > old.0 {
                    what.push(tr("larger"));
                } else if new.0 < old.0 {
                    what.push(tr("smaller"));
                }
                let extra = if what.is_empty() { String::new() } else { format!("   ({})", what.join(", ")) };
                ui.label(RichText::new(format!("{}   {}{extra}", util::fmt_size(new.0), date(new.1))).color(if newer { c.accent } else { c.text }));
                ui.end_row();
            });
            ui.label_dim(src.to_string_lossy().as_ref());
            if pending > 1 {
                ui.label_dim(trf("conflicts_waiting", &[&(pending - 1).to_string()]));
            }
            use crate::copy::Act;
            let all = &mut self.conflict_all;
            ui.horizontal(|ui| {
                for (key, act) in [("overwrite", Act::Overwrite), ("skip", Act::Skip), ("rename_new", Act::Rename), ("overwrite_older", Act::OverwriteOlder)] {
                    if ui.button(tr(key)).clicked {
                        // "Overwrite older" only makes sense as a rule for the rest.
                        answer = Some((act, *all || act == Act::OverwriteOlder));
                    }
                }
                if ui.button(tr("cancel")).clicked {
                    cancel = true;
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(all, tr("apply_all"));
                if ui.button(tr("conflict_rules")).clicked {
                    edit_rules = true;
                }
            });
        });
        let tid = t.id;
        let job_rules = edit_rules.then(|| t.progress.engine.rules());
        if let Some((act, all)) = answer {
            t.progress.engine.answer(id, act, all);
            // Taken off at once so the next question shows; the worker uses the answer.
            if let Ok(mut v) = t.progress.engine.conflicts.lock() {
                v.retain(|k| k.id != id);
                if all {
                    v.clear();
                }
            }
        }
        if cancel {
            self.cancel(tid);
        }
        if let Some(r) = job_rules {
            self.window = true;
            if let Some(t) = self.tasks.iter_mut().find(|t| t.id == tid) {
                t.rules_edit = Some(r);
            }
        }
    }
}

/// No room for another job on a device: at its job count, a job there not measured
/// yet, or (with a learned speed) at the utilization limit.
fn device_full(key: &str, kind: crate::volume::Kind, busy: &HashMap<String, usize>, young: &HashMap<String, bool>, rate: &HashMap<String, f64>, cap: &HashMap<String, usize>) -> bool {
    let n = busy.get(key).copied().unwrap_or(0);
    if n == 0 {
        return false;
    }
    if n >= cap.get(key).copied().unwrap_or_else(|| capacity(kind)) || young.get(key).copied().unwrap_or(false) {
        return true;
    }
    let learned = crate::volume::speed(key).map_or(0.0, |s| s.large);
    learned > 0.0 && rate.get(key).copied().unwrap_or(0.0) >= learned * UTIL_LIMIT
}

/// A finished copy teaches its devices their speed; not when anything else set
/// the pace (pause, speed limit, waiting for answers, an error, a cancel).
fn learn(t: &Task) {
    let (Some(slot), Some(start)) = (&t.route, t.started) else { return };
    let p = &t.progress;
    let e = &p.engine;
    let clean = !t.disturbed && !p.cancel.load(Ordering::Relaxed) && e.limit.load(Ordering::Relaxed) == 0 && e.report.lock().map(|r| r.is_empty()).unwrap_or(false);
    if !clean {
        return;
    }
    let guard = slot.lock().unwrap_or_else(|x| x.into_inner());
    let Some(r) = guard.as_ref().filter(|r| !r.instant) else { return };
    let (bytes, files) = (p.done.load(Ordering::Relaxed), e.files_done.load(Ordering::Relaxed));
    let secs = start.elapsed().as_secs_f64();
    for d in &r.devices {
        crate::volume::learn(&d.0, d.1, bytes, files, secs);
    }
}

/// Progress bars sharing one row: over each its label (left) and percentage
/// (right), under them a thin bar.
fn bars(ui: &mut Ui, items: &[(String, f32)]) {
    let c = theme::p();
    let (w, gap) = (ui.available_width(), 16.0);
    let lh = gfx::line_height(ui.painter());
    let r = ui.allocate(vec2(w, lh + 7.0));
    let p = ui.painter().with_clip(r);
    let each = (w - gap * (items.len() as f32 - 1.0)) / items.len() as f32;
    for (k, (label, frac)) in items.iter().enumerate() {
        let x0 = r.left() + k as f32 * (each + gap);
        let frac = frac.clamp(0.0, 1.0);
        gfx::text_top(&p, pos(x0, r.top()), label, c.text_dim);
        gfx::text_right(&p, x0 + each, r.top() + lh * 0.5, &format!("{:.0}%", frac * 100.0), c.text);
        let bar = Rect::from_min_max(pos(x0, r.bottom() - 3.0), pos(x0 + each, r.bottom()));
        p.rect(bar, 0.0, c.cursor_inactive);
        p.rect(Rect::from_min_size(bar.min, vec2(each * frac, 3.0)), 0.0, c.text);
    }
}

fn fmt_secs(s: u64) -> String {
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    None,
    Paused,
    Question,
    Error,
}

/// Speed over the last 60 s, scaled to its own peak; newest sample on the right.
/// Copy/move also draws files per second (thin line, own scale) and marks each
/// second with a pause, an open question or a new error at the top edge.
/// The current speed is a solid line across, labelled with its value.
fn graph(ui: &mut Ui, v: &VecDeque<f32>, extra: Option<(&VecDeque<f32>, &VecDeque<Mark>)>, (now, now_text): (f32, &str)) {
    let (c, lay) = (theme::p(), theme::l());
    let w = ui.available_width();
    let r = ui.allocate(vec2(w, 70.0));
    let p = ui.painter().with_clip(r);
    p.rect(r, lay.radius, c.button);
    let step = r.width() / (GRAPH_SECS - 1) as f32;
    for i in 1..4 {
        let y = r.top() + r.height() * i as f32 / 4.0;
        p.hline(r.left(), r.right(), y, 1.0, c.cursor_inactive);
    }
    if v.len() < 2 {
        return;
    }
    let x0 = r.right() - step * (v.len() - 1) as f32;
    let curve = |q: &VecDeque<f32>| {
        let max = q.iter().copied().fold(1.0_f32, f32::max);
        q.iter().enumerate().map(|(i, s)| pos(x0 + step * i as f32, r.bottom() - 2.0 - (r.height() - 6.0) * s / max)).collect::<Vec<_>>()
    };
    let pts = curve(v);
    p.area(pts.clone(), r.bottom(), c.accent.with_alpha(80));
    p.polyline(pts, 1.5, c.accent);
    let max = v.iter().copied().fold(1.0_f32, f32::max);
    let y = (r.bottom() - 2.0 - (r.height() - 6.0) * now / max).clamp(r.top() + 1.0, r.bottom() - 1.0);
    p.hline(r.left(), r.right(), y, 1.0, c.text);
    let lh = gfx::line_height(&p);
    let ty = if y - lh - 2.0 >= r.top() { y - lh * 0.5 - 2.0 } else { y + lh * 0.5 + 2.0 };
    gfx::text_right(&p, r.right() - 4.0, ty, now_text, c.text);
    let Some((files, marks)) = extra else { return };
    if files.len() >= 2 {
        p.polyline(curve(files), 1.0, c.text_dim);
    }
    for (i, m) in marks.iter().enumerate() {
        let col = match m {
            Mark::None => continue,
            Mark::Paused => c.text_dim,
            Mark::Question => c.accent,
            Mark::Error => c.error,
        };
        let x = x0 + step * i as f32;
        p.rect(Rect::from_min_max(pos(x - step / 2.0, r.top()), pos(x + step / 2.0, r.top() + 4.0)), 0.0, col);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::Kind;

    fn m<T: Copy>(v: &[(&str, T)]) -> HashMap<String, T> {
        v.iter().map(|(k, x)| (k.to_string(), *x)).collect()
    }

    #[test]
    fn route_shows_the_drive() {
        assert_eq!(root(r"C:\a\b"), r"C:\");
        assert_eq!(root(r"\\10.0.0.150\DEV\x\y"), r"\\10.0.0.150\DEV\");
    }

    #[test]
    fn admission_per_device() {
        let (nu, nb, nf): (HashMap<String, usize>, HashMap<String, bool>, HashMap<String, f64>) = Default::default();
        let one = m(&[("d", 1usize)]);
        // Free device; HDD full with one job; NVMe takes more once measured.
        assert!(!device_full("d", Kind::Hdd, &nu, &nb, &nf, &nu));
        assert!(device_full("d", Kind::Hdd, &one, &nb, &nf, &nu));
        assert!(!device_full("d", Kind::Nvme, &one, &nb, &nf, &nu));
        // A job not measured yet blocks the device.
        assert!(device_full("d", Kind::Nvme, &one, &m(&[("d", true)]), &nf, &nu));
        // A step back lowered the count.
        let two = m(&[("d", 2usize)]);
        assert!(device_full("d", Kind::Nvme, &two, &nb, &nf, &two));
    }
}
