//! Native extension (sc_api): recovery from a drive, opened from the drive's context
//! menu in a window of its own. Scan: a source (the whole physical disk, a
//! partition, or a lost partition found on it) read quickly (its file systems) or
//! deeply (every sector: lost volumes, stray MFT records, file signatures).
//! Results: the finds as a folder tree that grows while the scan runs, filtered,
//! saved to another drive or opened in a panel. Partitions: the table, rebuilt
//! with the partitions found on the disk. Nothing is written to the scanned disk.

mod btrfs;
mod carve;
mod disk;
mod erofs;
mod ext;
mod fat;
mod guard;
mod info;
mod ldm;
mod lvm;
mod lznt1;
mod lzo;
mod apfs;
mod fuzzy;
mod hfs;
mod inflate;
mod meta;
mod verify;
mod ntfs;
mod preview;
mod repair;
mod scan;
mod sigs;
mod squashfs;
mod store;
mod vdisk;
mod map;
mod passes;
mod snapshot;
mod vfs;
mod vss;
mod xfs;
mod zstd;

use guirust::geom::{pos, vec2, Color, Rect};
use guirust::ui::{Cell, Column, LineChart, RichText, ScrollArea, Series, Sort, Table, TextEdit, Ui};
use sc_api::{look, tr, trf, Command, Ctx, JobProgress, Outcome, Pane, Plugin, RemoteFs, VEntry};
use scan::{lock, Job, Origin, Search, Vol};
use sigs::{sigs, Group};
use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use store::{Data, State, Store, NONE};

/// Least width of a disk's tile.
const DISK_W: f32 = 220.0;
/// Label column, less in a narrow window.
const LW: f32 = 170.0;

pub struct Recovery;

sc_api::export!(Recovery);

fn is_image(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| disk::IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str())) && p.is_file()
}

impl Plugin for Recovery {
    fn id(&self) -> &'static str {
        "recovery"
    }
    fn name(&self) -> String {
        tr("rec_name").into()
    }
    fn description(&self) -> String {
        tr("rec_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "rec_open", keys: "" }]
    }
    fn context_items(&self, targets: &[PathBuf]) -> Vec<usize> {
        if targets.len() == 1 && (disk::is_root(&targets[0]) || is_image(&targets[0])) { vec![0] } else { Vec::new() }
    }
    fn run(&self, _cmd: &str, ctx: &Ctx) -> Outcome {
        // Every physical disk is offered: a damaged one often has no drive left.
        let mut disks = disk::list_disks();
        // An image file under the cursor is read as a disk, first of all.
        let image = ctx.file.or(ctx.selected.first().map(PathBuf::as_path)).filter(|p| is_image(p));
        if let Some(p) = image {
            match disk::add_image(p) {
                Ok(d) => disks.insert(0, d),
                Err(e) => return Outcome::Message(e.to_string()),
            }
        }
        let Some(first) = disks.first().map(|d| d.n) else { return Outcome::Message(tr("rec_no_disk").into()) };
        // A drive clicked (or open) only picks the disk to start with.
        let drive = ctx.selected.first().and_then(|p| disk::drive_of(p)).or_else(|| disk::drive_of(ctx.dir));
        let n = if image.is_some() { first } else { drive.as_deref().and_then(disk::disk_of).filter(|n| disks.iter().any(|d| d.n == *n)).unwrap_or(first) };
        let mut v = View::new(disks, drive, disk::drive_of(ctx.other), disk::drives());
        v.load(n);
        Outcome::Window(Box::new(v))
    }
    fn list(&self, path: &Path) -> Option<io::Result<Vec<VEntry>>> {
        vfs::list(path)
    }
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        vfs::parent(path)
    }
    fn remote(&self, path: &Path) -> Option<Arc<dyn RemoteFs>> {
        vfs::fs(path)
    }
}

/// Access denied on a raw device: the app needs administrator rights.
fn denied(e: &io::Error) -> String {
    if disk::denied(e) { tr("rec_admin").into() } else { e.to_string() }
}

/// A part of the disk to scan: offsets on the physical disk.
#[derive(Clone, PartialEq, Debug)]
struct Source {
    name: String,
    kind: String,
    base: u64,
    len: u64,
}

struct DiskInfo {
    n: u32,
    size: u64,
    scheme: &'static str,
    parts: Vec<(disk::Part, Option<String>)>,
    /// Drives on this disk: never a target.
    drives: Vec<String>,
    facts: info::Facts,
}

impl DiskInfo {
    fn read(n: u32) -> io::Result<DiskInfo> {
        let (size, t) = disk::disk_table(n)?;
        let on = disk::drives_on(n);
        let (scheme, parts) = match t {
            disk::Table::Mbr(v) => ("MBR", v),
            disk::Table::Gpt(v) => ("GPT", v),
            disk::Table::None => ("", Vec::new()),
        };
        let parts = parts.into_iter().map(|p| {
            let l = on.iter().find(|o| o.1 == p.start).map(|o| o.0.clone());
            (p, l)
        });
        let facts = disk::open(n).ok().and_then(|d| info::disk(&mut disk::Src::new(d)).ok()).unwrap_or_default();
        Ok(DiskInfo { n, size, scheme, parts: parts.collect(), drives: on.iter().map(|o| o.0.clone()).collect(), facts })
    }
}

/// A scan the view shows: its job, source, and its folder in the panels.
struct Running {
    job: Arc<Job>,
    src: Source,
    session: u32,
}

type Sector = (u64, Result<Vec<String>, String>);

/// What the result table's rows were built from.
#[derive(PartialEq, Clone)]
struct RowsKey {
    gen: u64,
    cwd: u32,
    filter: String,
    deleted_only: bool,
    damaged_only: bool,
    kind: Option<Group>,
    min_size: u64,
    days: u64,
    sort: Option<Sort>,
}

pub struct View {
    disks: Vec<disk::DiskDesc>,
    /// The disk shown (its number), and what reading its table gave.
    n: u32,
    disk: Result<DiskInfo, String>,
    /// The drive the window was opened on, the other panel's, and every one.
    drive: Option<String>,
    other: Option<String>,
    all: Vec<String>,
    tab: usize,
    /// The disk's surface as far as read, and the pass running over it.
    surface: Arc<passes::Surface>,
    /// The scan started by "Recover a formatted drive": its bad stretches rescued after it.
    rescue_after: bool,
    /// When this disk's state was last kept, if it was.
    saved: Option<SystemTime>,
    source: usize,
    deep: bool,
    groups: [bool; Group::ALL.len()],
    /// A remembered fragment of a lost text, for the deep scan.
    text: String,
    /// Drives a find may be saved to (not on the scanned disk).
    targets: Vec<String>,
    target: Option<String>,
    folder: String,
    /// What is read from the disk also goes into this image file (`disk::Copy`).
    copy_on: bool,
    copy_path: String,
    run: Option<Running>,
    started: Instant,
    /// (when, bytes done) of the last speed sample, and the smoothed speed.
    sample: (Instant, u64),
    speed: f64,
    /// Speed samples (MB/s), one a second, for the graph.
    history: Vec<f32>,
    /// The results folder shown, its rows, and when they were built.
    cwd: u32,
    filter: String,
    deleted_only: bool,
    damaged_only: bool,
    /// Result filters: a kind of file, a least size, modified in the last days (0: any).
    kind: Option<Group>,
    min_size: u64,
    days: u64,
    sort: Option<Sort>,
    rows: Vec<u32>,
    rows_key: Option<RowsKey>,
    rows_at: Instant,
    sel: BTreeSet<u32>,
    /// The item under the cursor (a row of the list, or a folder of the tree).
    cursor: Option<u32>,
    /// The file whose preview is shown, and the preview (None while it is read).
    focus: Option<u32>,
    preview: Arc<Mutex<Option<Shown>>>,
    /// The release after a double click lands on the opened folder's rows: no click.
    eat_click: bool,
    search: Option<Arc<Search>>,
    /// A search started here reads what it found with a quick scan when it ends.
    then_quick: bool,
    part_sel: Option<usize>,
    /// The volume-by-hand form: offset, size, cluster size, MFT / FAT / heap place.
    manual: [String; 4],
    manual_fs: &'static str,
    /// Volumes given by hand on this disk, and their made boot sectors.
    manual_vols: Vec<(Vol, Vec<u8>)>,
    /// The sector view: the offset typed, and the sector shown (its offset, hex lines or the error).
    sector_at: String,
    sector: Arc<Mutex<Option<Sector>>>,
    /// Labels, serials and dates of the volumes by their start, read off the UI thread.
    facts: Arc<Mutex<HashMap<u64, info::Facts>>>,
    asking: Arc<AtomicBool>,
    /// Per volume start: (files, deleted, folder), for the store generation counted.
    counts: (u64, HashMap<u64, (usize, usize, u32)>),
    out: Option<Outcome>,
    msg: String,
}

/// A scan and a surface pass that end together save one after the other: the later one
/// sees whether the other has finished.
static SAVING: Mutex<()> = Mutex::new(());

impl Drop for View {
    fn drop(&mut self) {
        if let Some(r) = &self.run {
            r.job.stop.store(true, Ordering::Relaxed);
            vfs::remove(r.session);
        }
        if let Some(s) = &self.search {
            s.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// A file's preview, or why it could not be read.
type Shown = (u32, Result<preview::Preview, String>);

/// A row of the partition list: a partition in the table or one found on the disk.
struct PartRow {
    origin: Origin,
    fs: &'static str,
    kind: String,
    start: u64,
    size: u64,
    drive: Option<String>,
}

impl View {
    fn new(disks: Vec<disk::DiskDesc>, drive: Option<String>, other: Option<String>, all: Vec<String>) -> View {
        let now = Instant::now();
        View {
            disks,
            n: 0,
            disk: Err(String::new()),
            drive,
            other,
            all,
            tab: 0,
            surface: Arc::new(passes::Surface::new(0)),
            rescue_after: false,
            saved: None,
            source: 0,
            deep: false,
            groups: [true; Group::ALL.len()],
            text: String::new(),
            targets: Vec::new(),
            target: None,
            folder: String::new(),
            copy_on: false,
            copy_path: String::new(),
            run: None,
            started: now,
            sample: (now, 0),
            speed: 0.0,
            history: Vec::new(),
            cwd: 0,
            filter: String::new(),
            deleted_only: false,
            damaged_only: false,
            kind: None,
            min_size: 0,
            days: 0,
            sort: None,
            rows: Vec::new(),
            rows_key: None,
            rows_at: now,
            sel: BTreeSet::new(),
            cursor: None,
            focus: None,
            preview: Arc::default(),
            eat_click: false,
            search: None,
            then_quick: false,
            part_sel: None,
            manual: Default::default(),
            manual_fs: "NTFS",
            manual_vols: Vec::new(),
            sector_at: String::new(),
            sector: Arc::default(),
            facts: Arc::default(),
            asking: Arc::default(),
            counts: (u64::MAX, HashMap::new()),
            out: None,
            msg: String::new(),
        }
    }

    fn load(&mut self, n: u32) {
        self.set_disk(n, DiskInfo::read(n).map_err(|e| denied(&e)));
    }

    /// Shows another disk: what was found on the last one is dropped.
    fn set_disk(&mut self, n: u32, disk: Result<DiskInfo, String>) {
        if let Some(r) = self.run.take() {
            r.job.stop.store(true, Ordering::Relaxed);
            vfs::remove(r.session);
        }
        if let Some(s) = self.search.take() {
            s.stop.store(true, Ordering::Relaxed);
        }
        let listed = self.disks.iter().find(|d| d.n == n).map(|d| d.drives.clone());
        let mine = listed.or_else(|| disk.as_ref().ok().map(|d| d.drives.clone())).unwrap_or_default();
        self.targets = self.all.iter().filter(|c| !mine.contains(c)).cloned().collect();
        self.target = self.other.clone().filter(|c| self.targets.contains(c)).or_else(|| self.targets.first().cloned());
        // The clicked drive's partition is the first choice of source.
        self.source = disk.as_ref().ok().and_then(|d| d.parts.iter().position(|p| p.1.is_some() && p.1 == self.drive).map(|i| i + 1)).unwrap_or(0);
        self.folder = match self.drive.as_ref().filter(|c| mine.contains(c)).map(|c| c.rsplit('/').next().unwrap_or_default().trim_end_matches(':')).filter(|c| !c.is_empty()) {
            Some(c) => format!("Recovered_{c}"),
            None if n >= disk::IMAGE => format!("Recovered_{}", self.disks.iter().find(|d| d.n == n).map_or("Image", |d| d.model.split('.').next().unwrap_or("Image"))),
            None => format!("Recovered_Disk{n}"),
        };
        disk::set_copy(self.n, None);
        self.copy_on = false;
        self.n = n;
        self.copy_path = self.target_dir().map(|d| d.join(format!("{}.img", self.folder)).display().to_string()).unwrap_or_default();
        self.disk = disk;
        self.part_sel = None;
        self.manual_vols.clear();
        self.surface.stop.store(true, Ordering::Relaxed);
        self.surface = Arc::new(passes::Surface::new(self.disk.as_ref().map_or(0, |d| d.size)));
        self.saved = std::fs::metadata(snapshot::file(&self.key())).and_then(|m| m.modified()).ok();
        self.sector = Arc::default();
        self.facts = Arc::default();
        self.asking = Arc::default();
        self.then_quick = false;
        self.sel.clear();
        self.cursor = None;
        self.cwd = 0;
        self.rows_key = None;
        self.msg.clear();
    }

    /// The drives on the disk shown: nothing is written there.
    fn drives_here(&self) -> Vec<String> {
        let listed = self.disks.iter().find(|d| d.n == self.n).map(|d| d.drives.clone()).unwrap_or_default();
        listed.into_iter().chain(self.disk.iter().flat_map(|d| d.drives.clone())).collect()
    }

    /// Partitions found on the disk that are not in its table: by the partition
    /// search and by a deep scan.
    fn lost(&self) -> Vec<Vol> {
        let known: Vec<u64> = self.disk.as_ref().map(|d| d.parts.iter().map(|p| p.0.start).collect()).unwrap_or_default();
        let mut v: Vec<Vol> = Vec::new();
        let searched = self.search.as_ref().map(|s| lock(&s.found).clone()).unwrap_or_default();
        let scanned = self.run.as_ref().map(|r| lock(&r.job.vols).clone()).unwrap_or_default();
        let manual = self.manual_vols.iter().map(|m| m.0.clone());
        for f in manual.chain(searched).chain(scanned) {
            if !known.contains(&f.start) && !v.iter().any(|x| x.start == f.start) {
                v.push(f);
            }
        }
        v.sort_by_key(|x| x.start);
        v
    }

    fn part_rows(&self) -> Vec<PartRow> {
        let Ok(d) = &self.disk else { return Vec::new() };
        let mut v: Vec<PartRow> = d.parts.iter().map(|(p, l)| PartRow { origin: Origin::Table, fs: p.fs, kind: p.kind.clone(), start: p.start, size: p.size, drive: l.clone() }).collect();
        v.extend(self.lost().into_iter().map(|f| PartRow { origin: f.origin, fs: f.fs, kind: String::new(), start: f.start, size: f.size, drive: None }));
        v.sort_by_key(|r| r.start);
        v
    }

    /// Whole disk, its partitions, then lost partitions.
    fn sources(&self) -> Vec<Source> {
        let Ok(d) = &self.disk else { return Vec::new() };
        let mut v = vec![Source { name: trf("rec_whole_disk", &[&d.n.to_string()]), kind: d.scheme.into(), base: 0, len: d.size }];
        for (i, (p, l)) in d.parts.iter().enumerate() {
            let name = match l {
                Some(c) => trf("rec_part_letter", &[&(i + 1).to_string(), c]),
                None => trf("rec_part_n", &[&(i + 1).to_string()]),
            };
            let kind = if p.fs.is_empty() { p.kind.clone() } else { format!("{} · {}", p.fs, p.kind) };
            v.push(Source { name, kind, base: p.start, len: p.size });
        }
        for f in self.lost() {
            v.push(Source { name: tr("rec_lost_part").into(), kind: f.fs.into(), base: f.start, len: f.size });
        }
        v
    }

    fn scanning(&self) -> bool {
        self.run.as_ref().is_some_and(|r| !r.job.finished.load(Ordering::Relaxed))
    }

    fn searching(&self) -> bool {
        self.search.as_ref().is_some_and(|s| !s.finished.load(Ordering::Relaxed))
    }

    /// Another reader on the disk: a failing drive is not read from two places at once.
    fn other_reader(&mut self, me: &str) -> bool {
        let other = (me != "scan" && self.scanning()) || (me != "search" && self.searching()) || (me != "surface" && self.surfacing());
        if other {
            self.msg = tr("rec_one_reader").into();
        }
        other
    }

    fn start_scan(&mut self) {
        if self.other_reader("scan") {
            return;
        }
        let Ok(d) = &self.disk else { return };
        let Some(src) = self.sources().get(self.source).cloned() else { return };
        let want: Vec<bool> = sigs().iter().map(|s| self.groups[Group::ALL.iter().position(|g| *g == s.group).unwrap()]).collect();
        if let Err(e) = disk::open(d.n) {
            self.msg = denied(&e);
            return;
        }
        // Quick on the whole disk: each partition in the table and each found one.
        let parts: Vec<(u64, u64)> = if src.base == 0 && src.len == d.size {
            d.parts.iter().map(|p| (p.0.start, p.0.size)).chain(self.lost().iter().map(|f| (f.start, f.size))).collect()
        } else {
            vec![(src.base, src.len)]
        };
        let table: Vec<(u64, u64)> = d.parts.iter().map(|p| (p.0.start, p.0.size)).chain(self.lost().iter().map(|f| (f.start, f.size))).collect();
        let job = Arc::new(Job { text: if self.deep { self.text.clone() } else { String::new() }, ..Job::new(self.deep, src.base, src.base + src.len) });
        self.run_scan(job, src, want, parts, table);
    }

    /// The disk's kept state: its surface map, the last scan's finds, the volumes given by hand.
    fn load_saved(&mut self) {
        let Some(snap) = snapshot::load(&snapshot::file(&self.key())) else {
            self.msg = tr("rec_saved_bad").into();
            return;
        };
        self.saved = None;
        let surface = passes::Surface::new(snap.map.size);
        *lock(&surface.map) = snap.map;
        self.surface = Arc::new(surface);
        self.manual_vols = snap.manual;
        if let Some((job, (name, kind, base, len))) = snap.scan {
            let job = Arc::new(job);
            if let Some(old) = self.run.take() {
                vfs::remove(old.session);
            }
            let session = vfs::add(job.clone(), self.n);
            self.run = Some(Running { job, src: Source { name, kind, base, len }, session });
            self.rows_key = None;
            self.counts.0 = u64::MAX;
            self.cwd = 0;
            self.tab = 1;
        }
    }

    /// A deep scan saved part way goes on from where it stopped, with what it found.
    fn continue_scan(&mut self) {
        let Ok(d) = &self.disk else { return };
        let Some(old) = &self.run else { return };
        let o = &old.job;
        let at = (o.from + o.done.load(Ordering::Relaxed)) / 512 * 512;
        if !o.deep || at >= o.to {
            return;
        }
        let job = Arc::new(Job { text: o.text.clone(), base: o.base, ..Job::new(true, at, o.to) });
        *lock(&job.store) = std::mem::take(&mut *lock(&o.store));
        *lock(&job.vols) = std::mem::take(&mut *lock(&o.vols));
        *lock(&job.nodes) = std::mem::take(&mut *lock(&o.nodes));
        *lock(&job.bad_at) = std::mem::take(&mut *lock(&o.bad_at));
        *lock(&job.zeros) = std::mem::take(&mut *lock(&o.zeros));
        *lock(&job.kept) = std::mem::take(&mut *lock(&o.kept));
        let want: Vec<bool> = sigs().iter().map(|s| self.groups[Group::ALL.iter().position(|g| *g == s.group).unwrap()]).collect();
        let table: Vec<(u64, u64)> = d.parts.iter().map(|p| (p.0.start, p.0.size)).chain(self.lost().iter().map(|f| (f.start, f.size))).collect();
        let src = old.src.clone();
        self.run_scan(job, src, want, Vec::new(), table);
    }

    /// The disk's state is kept after every scan and pass, under its identity.
    fn key(&self) -> String {
        match disk::image_path(self.n) {
            Some(p) => format!("img_{}", p.display()),
            None => self.disks.iter().find(|d| d.n == self.n).map_or_else(|| format!("disk{}", self.n), |d| format!("{}_{}", d.model, d.size)),
        }
    }

    fn keep_state(&self) -> impl Fn(Option<(&Job, &Source)>) + Send + 'static {
        let (path, surf, manual) = (snapshot::file(&self.key()), self.surface.clone(), self.manual_vols.clone());
        move |scan| {
            let part = scan.map(|(_, s)| (s.name.clone(), s.kind.clone(), s.base, s.len));
            let map = lock(&surf.map).clone();
            let _ = snapshot::save(&path, &snapshot::encode(&map, scan.map(|x| x.0).zip(part.as_ref()), &manual));
        }
    }

    fn run_scan(&mut self, job: Arc<Job>, src: Source, want: Vec<bool>, parts: Vec<(u64, u64)>, table: Vec<(u64, u64)>) {
        let Ok(d) = &self.disk else { return };
        *lock(&job.boots) = self.manual_vols.iter().map(|m| (m.0.start, m.1.clone())).collect();
        let size = d.size;
        let j = job.clone();
        let (deep, n, surf, rescue) = (job.deep, d.n, self.surface.clone(), std::mem::take(&mut self.rescue_after));
        let (keep, part) = (self.keep_state(), src.clone());
        std::thread::spawn(move || {
            let r = disk::Reopen::disk(n, Box::new(|| j.stop.load(Ordering::Relaxed)), Box::new(|w| wait_flag(&j.waiting, w))).and_then(|r| {
                let mut s = guard::Guard::new(r, size);
                if deep { scan::deep(&j, &mut s, &want, &table) } else { scan::quick(&j, &mut s, &parts) }
            });
            let bad = lock(&j.bad_at).clone();
            {
                let mut m = lock(&surf.map);
                // What a deep scan read in order is read; its unreadable sectors go on top.
                if deep {
                    m.set_where(j.from, (j.from + j.done.load(Ordering::Relaxed)) / 512 * 512, map::St::Good, |s| s == map::St::Untried);
                }
                for &(at, len) in &bad {
                    m.set_where(at, at + len, map::St::Bad, |s| !s.read());
                }
            }
            if rescue && !bad.is_empty() && !j.stop.load(Ordering::Relaxed) {
                *lock(&j.phase) = tr("rec_rescue_after").into();
                let r = disk::Reopen::disk(n, Box::new(|| j.stop.load(Ordering::Relaxed)), Box::new(|w| wait_flag(&j.waiting, w))).and_then(|mut r| passes::rescue(&surf, &mut r));
                if let Err(e) = r {
                    *lock(&j.error) = Some(denied(&e));
                }
            }
            let m = lock(&surf.map).clone();
            lock(&j.store).assess(&m);
            if let Err(e) = r {
                *lock(&j.error) = Some(denied(&e));
            }
            *lock(&j.phase) = String::new();
            // Saved first: once finished, the app may close, or Continue take the finds.
            let saving = lock(&SAVING);
            keep(Some((&j, &part)));
            j.finished.store(true, Ordering::Relaxed);
            drop(saving);
            (sc_api::host().request_repaint)();
        });
        if let Some(old) = self.run.take() {
            old.job.stop.store(true, Ordering::Relaxed);
            vfs::remove(old.session);
        }
        let session = vfs::add(job.clone(), d.n);
        self.msg.clear();
        self.sel.clear();
        self.cursor = None;
        self.cwd = 0;
        self.rows_key = None;
        self.started = Instant::now();
        self.sample = (self.started, 0);
        self.speed = 0.0;
        self.history.clear();
        self.counts.0 = u64::MAX;
        self.focus = None;
        self.run = Some(Running { job, src, session });
        self.tab = 1;
    }

    fn start_search(&mut self) {
        if self.other_reader("search") {
            return;
        }
        let Ok(d) = &self.disk else { return };
        if let Err(e) = disk::open(d.n) {
            self.msg = denied(&e);
            return;
        }
        let s = Arc::new(Search { total: d.size, ..Search::default() });
        let (s2, n) = (s.clone(), d.n);
        std::thread::spawn(move || {
            let r = disk::Reopen::disk(n, Box::new(|| s2.stop.load(Ordering::Relaxed)), Box::new(|w| wait_flag(&s2.waiting, w)));
            if let Err(e) = r.and_then(|r| scan::search(&mut disk::Src::new(r), &s2)) {
                *lock(&s2.error) = Some(denied(&e));
            }
            s2.finished.store(true, Ordering::Relaxed);
            (sc_api::host().request_repaint)();
        });
        self.part_sel = None;
        self.then_quick = true;
        self.search = Some(s);
    }

    /// After a search: what the table and the found partitions hold, at once. A deep
    /// scan's results are worth more and are kept.
    fn after_search(&mut self) {
        if !self.then_quick || self.searching() || self.scanning() {
            return;
        }
        self.then_quick = false;
        let Some(s) = &self.search else { return };
        if s.stop.load(Ordering::Relaxed) || lock(&s.error).is_some() || self.run.as_ref().is_some_and(|r| r.job.deep && lock(&r.job.store).files > 0) {
            return;
        }
        let tab = self.tab;
        self.source = 0;
        self.deep = false;
        self.start_scan();
        self.tab = tab;
    }

    /// Reads the facts of volumes not asked about yet, one thread at a time.
    fn ask_facts(&self, rows: &[PartRow]) {
        let want: Vec<(u64, &'static str)> = {
            let f = lock(&self.facts);
            rows.iter().filter(|r| !r.fs.is_empty() && !f.contains_key(&r.start)).map(|r| (r.start, r.fs)).collect()
        };
        if want.is_empty() || self.asking.swap(true, Ordering::Relaxed) {
            return;
        }
        let (facts, asking, n) = (self.facts.clone(), self.asking.clone(), self.n);
        std::thread::spawn(move || {
            let mut src = disk::open(n).ok().map(|d| disk::Src::new(disk::Timed::new(d)));
            for (at, fs) in want {
                let f = src.as_mut().and_then(|s| info::volume(s, at, fs).ok()).unwrap_or_default();
                lock(&facts).insert(at, f);
            }
            asking.store(false, Ordering::Relaxed);
            (sc_api::host().request_repaint)();
        });
    }

    /// Per volume read by the current scan: its files, deleted files and folder.
    fn counts(&mut self) -> &HashMap<u64, (usize, usize, u32)> {
        let Some(r) = &self.run else {
            self.counts = (u64::MAX, HashMap::new());
            return &self.counts.1;
        };
        let st = lock(&r.job.store);
        if self.counts.0 != st.gen {
            let mut m = HashMap::new();
            for &(start, node) in lock(&r.job.nodes).iter() {
                let (mut f, mut d) = (0, 0);
                let mut stack = vec![node];
                while let Some(i) = stack.pop() {
                    for &k in &st.kids[i as usize] {
                        let e = &st.e[k as usize];
                        if e.dir {
                            stack.push(k);
                        } else {
                            f += 1;
                            d += e.deleted as usize;
                        }
                    }
                }
                m.insert(start, (f, d, node));
            }
            self.counts = (st.gen, m);
        }
        &self.counts.1
    }

    fn target_dir(&self) -> Option<PathBuf> {
        // Always below the chosen drive: a path of its own could lead to the disk being read.
        let below = Path::new(self.folder.trim()).components().filter(|c| matches!(c, std::path::Component::Normal(_)));
        Some(disk::root_dir(self.target.as_ref()?).join(below.collect::<PathBuf>()))
    }

    /// The selection as files to save: (path under the target, data, size, time);
    /// a folder brings everything under it. Paths keep the volume and folders.
    fn items(&self, s: &Store) -> Vec<Item> {
        let mut names: HashMap<u32, Vec<(u32, String)>> = HashMap::new();
        let mut dirs: HashMap<u32, PathBuf> = HashMap::from([(0, PathBuf::new())]);
        fn dir_path(s: &Store, i: u32, names: &mut HashMap<u32, Vec<(u32, String)>>, dirs: &mut HashMap<u32, PathBuf>) -> Option<PathBuf> {
            if let Some(p) = dirs.get(&i) {
                return Some(p.clone());
            }
            let parent = s.e[i as usize].parent;
            if parent == NONE {
                return None;
            }
            let mut p = dir_path(s, parent, names, dirs)?;
            let n = names.entry(parent).or_insert_with(|| s.names(parent));
            p.push(&n.iter().find(|x| x.0 == i)?.1);
            dirs.insert(i, p.clone());
            Some(p)
        }
        let mut out = Vec::new();
        let mut stack: Vec<u32> = self.picked().into_iter().rev().collect();
        let mut seen = std::collections::HashSet::new();
        while let Some(i) = stack.pop() {
            if !seen.insert(i) {
                continue;
            }
            let e = &s.e[i as usize];
            if e.dir {
                stack.extend(s.kids[i as usize].iter().rev());
            } else if let Some(p) = dir_path(s, i, &mut names, &mut dirs) {
                out.push(Item { path: p, data: e.data.clone(), size: e.size, modified: e.modified, broken: e.state == State::Broken, bad: s.bad[i as usize] });
            }
        }
        out
    }

    /// What a recovery takes: the marked items, else the one under the cursor.
    fn picked(&self) -> Vec<u32> {
        if self.sel.is_empty() { self.cursor.into_iter().collect() } else { self.sel.iter().copied().collect() }
    }

    fn recover(&mut self) {
        let (Some(dir), Ok(d), Some(r)) = (self.target_dir(), &self.disk, &self.run) else { return };
        let items = self.items(&lock(&r.job.store));
        if items.is_empty() {
            return;
        }
        self.msg.clear();
        let n = d.n;
        let label = trf("rec_job", &[&r.src.name]);
        self.out = Some(Outcome::Job { label, open: Some(dir.clone()), work: Box::new(move |p| save(n, &dir, &items, p)) });
    }

    /// Speed from samples a second apart; the estimate is the average of the last
    /// 10, as one sample swings too much.
    fn tick(&mut self, done: u64) {
        let dt = self.sample.0.elapsed().as_secs_f64();
        if dt >= 1.0 {
            let now = (done.saturating_sub(self.sample.1)) as f64 / dt;
            self.sample = (Instant::now(), done);
            self.history.push((now / 1e6) as f32);
            let last = &self.history[self.history.len().saturating_sub(10)..];
            self.speed = last.iter().map(|&v| v as f64).sum::<f64>() / last.len() as f64 * 1e6;
        }
    }

    /// The physical disks: recovery works on a disk, not on a drive.
    fn disk_picker(&mut self, ui: &mut Ui) {
        let fmt = sc_api::host().fmt_size;
        look::heading(ui, tr("rec_disk"), |_| {});
        let disks = self.disks.clone();
        let (cur, locked) = (self.n, self.scanning() || self.searching());
        let across = ((ui.available_width() / DISK_W) as usize).clamp(1, 4).min(disks.len().max(1));
        let pick = look::tile_grid(ui, &disks, across, |d| d.n == cur, |ui, d| {
            let n = trf("rec_whole_disk", &[&d.n.to_string()]);
            let drives = d.drives.join(" ");
            let bus = if d.trim { format!("{}, {}", d.bus, tr("rec_trim")) } else { d.bus.to_string() };
            look::tile_title(ui, if drives.is_empty() { &n } else { &drives }, &bus, |_| {});
            ui.label_wrapped_color(&d.model, sc_api::palette().text_dim);
            ui.horizontal(|ui| {
                let size = (ui.style().font_size * 1.2).round();
                ui.label(RichText::new(fmt(d.size)).size(size).strong());
                if !drives.is_empty() {
                    ui.label_dim(&n);
                }
            });
        });
        if let Some(n) = pick.map(|i| disks[i].n).filter(|&n| n != cur && !locked) {
            self.load(n);
        }
    }

    /// A volume whose boot sectors are all gone, from what the user knows of it;
    /// added to the found ones, read like them.
    fn manual_form(&mut self, ui: &mut Ui, disk: u64, busy: bool) {
        let add = look::heading(ui, tr("rec_manual"), |ui| {
            ui.set_enabled(!busy);
            ui.button(tr("rec_manual_add")).clicked
        });
        look::card(ui, |ui| {
            field(ui, tr("rec_col_fs"), |ui| {
                ui.horizontal(|ui| {
                    for fs in ["NTFS", "FAT32", "exFAT"] {
                        ui.radio_value(&mut self.manual_fs, fs, fs);
                    }
                });
            });
            let at = match self.manual_fs {
                "FAT32" => "rec_manual_fat",
                "exFAT" => "rec_manual_heap",
                _ => "rec_manual_mft",
            };
            for (i, l) in ["rec_part_start", "rec_part_size", "rec_manual_cluster", at].into_iter().enumerate() {
                field(ui, tr(l), |ui| {
                    TextEdit::new(&mut self.manual[i]).width(160.0).show(ui);
                });
            }
        });
        if add {
            self.msg = self.add_manual(disk).map_or_else(|k| tr(k).to_string(), |_| String::new());
        }
    }

    /// Any sector of the disk in hex, read off the UI thread.
    fn sector_view(&mut self, ui: &mut Ui, size: u64) {
        look::heading(ui, tr("rec_sectors"), |_| {});
        let shown = lock(&self.sector).as_ref().map(|x| x.0);
        let mut go = None;
        let mut bad = false;
        look::card(ui, |ui| {
            field(ui, tr("rec_part_start"), |ui| {
                ui.horizontal(|ui| {
                    TextEdit::new(&mut self.sector_at).width(160.0).show(ui);
                    if ui.button(tr("rec_show_sector")).clicked {
                        go = parse_size(&self.sector_at);
                        bad = go.is_none();
                    }
                });
            });
            if let Some(at) = shown {
                field(ui, "", |ui| {
                    ui.horizontal(|ui| {
                        if ui.button(tr("rec_prev")).clicked && at >= 512 {
                            go = Some(at - 512);
                        }
                        if ui.button(tr("rec_next")).clicked && at + 512 < size {
                            go = Some(at + 512);
                        }
                    });
                });
            }
            match lock(&self.sector).as_ref() {
                Some((_, Ok(lines))) => look::full(ui, |ui| {
                    for l in lines {
                        ui.label(RichText::new(l.as_str()).monospace());
                    }
                }),
                Some((_, Err(e))) => look::full(ui, |ui| look::value_color(ui, e, sc_api::palette().error)),
                None => {}
            }
        });
        if bad {
            self.msg = tr("rec_offset_give").into();
        }
        if let Some(at) = go {
            let at = (at / 512 * 512).min(size.saturating_sub(1) / 512 * 512);
            self.sector_at = at.to_string();
            let (n, out) = (self.n, self.sector.clone());
            std::thread::spawn(move || {
                let mut b = vec![0u8; 512.min((size - at) as usize)];
                let r = disk::open(n).and_then(|d| disk::ReadAt::read_at(&mut disk::Src::new(disk::Timed::new(d)), at, &mut b)).map(|_| preview::hex(&b, 16, at)).map_err(|e| denied(&e));
                *lock(&out) = Some((at, r));
                (sc_api::host().request_repaint)();
            });
        }
    }

    fn add_manual(&mut self, disk: u64) -> Result<(), &'static str> {
        let v: Vec<Option<u64>> = self.manual.iter().map(|x| parse_size(x)).collect();
        let (Some(start), Some(len), Some(cluster), Some(at)) = (v[0], v[1], v[2], v[3]) else { return Err("rec_manual_give") };
        if !start.is_multiple_of(512) || start.checked_add(len).is_none_or(|e| e > disk) {
            return Err("rec_manual_give");
        }
        let fs = self.manual_fs;
        let boot = match fs {
            "FAT32" => fat::manual_boot(len, cluster, at).ok_or("rec_manual_bad_fat"),
            "exFAT" => fat::manual_exfat(len, cluster, at).ok_or("rec_manual_bad_exfat"),
            _ => scan::manual_boot(len, cluster, at).ok_or("rec_manual_bad_ntfs"),
        }?;
        self.manual_vols.retain(|m| m.0.start != start);
        self.manual_vols.push((Vol { fs, start, size: len, origin: Origin::Manual }, boot));
        Ok(())
    }

    fn surfacing(&self) -> bool {
        !self.surface.finished.load(Ordering::Relaxed)
    }

    fn start_pass(&mut self, pass: fn(&passes::Surface, &mut disk::Reopen<'_>) -> io::Result<()>) {
        if self.other_reader("surface") {
            return;
        }
        let (s, n) = (self.surface.clone(), self.n);
        s.stop.store(false, Ordering::Relaxed);
        s.finished.store(false, Ordering::Relaxed);
        *lock(&s.error) = None;
        let job = self.run.as_ref().map(|r| (r.job.clone(), r.src.clone()));
        let keep = self.keep_state();
        std::thread::spawn(move || {
            let r = disk::Reopen::disk(n, Box::new(|| s.stop.load(Ordering::Relaxed)), Box::new(|w| wait_flag(&s.waiting, w))).and_then(|mut r| pass(&s, &mut r));
            if let Err(e) = r.filter_stop() {
                *lock(&s.error) = Some(denied(&e));
            }
            // What the rescue made readable, or found unreadable, marks the files found.
            if let Some((j, _)) = &job {
                let m = lock(&s.map).clone();
                lock(&j.store).assess(&m);
            }
            *lock(&s.phase) = String::new();
            // The finished pass's results are kept; a scan still running keeps its own.
            let saving = lock(&SAVING);
            keep(job.as_ref().filter(|j| j.0.finished.load(Ordering::Relaxed)).map(|(j, s)| (&**j, s)));
            s.finished.store(true, Ordering::Relaxed);
            drop(saving);
            (sc_api::host().request_repaint)();
        });
    }

    /// The all-zero stretches the last deep scan met, sorted.
    fn zeros(&self) -> Vec<(u64, u64)> {
        let mut v: Vec<(u64, u64)> = self.run.as_ref().map(|r| lock(&r.job.zeros).iter().copied().filter(|z| z.1 - z.0 >= 64 << 10).collect()).unwrap_or_default();
        v.sort_unstable();
        v
    }

    fn surface_tab(&mut self, ui: &mut Ui) {
        let fmt = sc_api::host().fmt_size;
        let s = self.surface.clone();
        let busy = self.surfacing();
        let other = self.scanning() || self.searching();
        let (totals, map) = {
            let m = lock(&s.map);
            (m.totals(), m.clone())
        };
        let zeros = self.zeros();
        let pal = sc_api::palette();
        look::section(ui, tr("rec_surface"), |ui| {
            look::full(ui, |ui| surface_map(ui, &map, &zeros));
            for st in map::St::ALL {
                let b = totals[st as usize];
                if b > 0 {
                    let (label, color) = st_text(st, &pal);
                    field(ui, label, |ui| look::value_color(ui, &fmt(b), color));
                }
            }
            let z: u64 = zeros.iter().map(|z| z.1 - z.0).sum();
            if z > 0 {
                let line = format!("{} ({}%)", fmt(z), z * 100 / s.size.max(1));
                field(ui, tr("rec_s_zeros"), |ui| look::value_color(ui, &line, zero_color(&pal)));
            }
            if busy {
                let (done, total) = (s.done.load(Ordering::Relaxed), s.total.load(Ordering::Relaxed));
                let phase = if s.waiting.load(Ordering::Relaxed) { tr("rec_waiting").to_string() } else { lock(&s.phase).clone() };
                field(ui, tr("rec_progress"), |ui| ui.progress_bar(if total > 0 { done as f32 / total as f32 } else { 0.0 }, None));
                field(ui, tr("rec_phase"), |ui| look::value(ui, &phase));
            }
            if let Some(e) = lock(&s.error).as_deref() {
                look::full(ui, |ui| look::value_color(ui, e, pal.error));
            }
        });
        let failed = totals.iter().zip(map::St::ALL).any(|(b, st)| *b > 0 && st.failed());
        let mut pass: Option<fn(&passes::Surface, &mut disk::Reopen<'_>) -> io::Result<()>> = None;
        let mut export = false;
        if busy {
            if look::buttons(ui, &[(tr("rec_stop"), true)]).is_some() {
                s.stop.store(true, Ordering::Relaxed);
            }
        } else {
            match look::buttons(ui, &[(tr("rec_pass_full_b"), !other), (tr("rec_pass_sample_b"), !other), (tr("rec_pass_rescue_b"), !other && failed), (tr("rec_mapfile"), self.target.is_some())]) {
                Some(0) => pass = Some(|s, r| passes::full(s, r)),
                Some(1) => pass = Some(|s, r| passes::sampled(s, r)),
                Some(2) => pass = Some(|s, r| passes::rescue(s, r)),
                Some(_) => export = true,
                None => {}
            }
        }
        if let Some(p) = pass {
            self.start_pass(p);
        }
        if export {
            self.msg = match self.target_dir() {
                Some(d) => {
                    let p = d.join("ddrescue.map");
                    match std::fs::create_dir_all(&d).and_then(|_| std::fs::write(&p, lock(&s.map).ddrescue())) {
                        Ok(()) => trf("rec_mapfile_done", &[&p.display().to_string()]),
                        Err(e) => e.to_string(),
                    }
                }
                None => String::new(),
            };
        }
        if self.n < disk::IMAGE {
            self.copy_section(ui, busy || other);
        }
        msg_row(ui, &self.msg);
    }

    /// Copying what is read into an image file: once read, a stretch is read from
    /// the file, not from the failing drive again.
    fn copy_section(&mut self, ui: &mut Ui, busy: bool) {
        look::section(ui, tr("rec_copy"), |ui| {
            ui.set_enabled(!busy);
            look::full(ui, |ui| ui.checkbox(&mut self.copy_on, tr("rec_copy_on")));
            if !self.copy_on {
                disk::set_copy(self.n, None);
                return;
            }
            field(ui, tr("rec_copy_file"), |ui| {
                let w = ui.available_width();
                TextEdit::new(&mut self.copy_path).width(w).show(ui);
            });
            ui.set_enabled(true);
            let path = self.copy_path.trim().trim_matches('"');
            if disk::drive_of(Path::new(path)).is_some_and(|c| self.drives_here().contains(&c)) {
                look::full(ui, |ui| look::value_color(ui, tr("rec_copy_on_source"), sc_api::palette().error));
                disk::set_copy(self.n, None);
                return;
            }
            disk::set_copy(self.n, (!path.is_empty()).then(|| PathBuf::from(path)));
            if let Some(b) = disk::copied(self.n) {
                field(ui, tr("rec_copied"), |ui| look::value(ui, &(sc_api::host().fmt_size)(b)));
            }
        });
    }

    fn scan_tab(&mut self, ui: &mut Ui) {
        let fmt = sc_api::host().fmt_size;
        let busy = self.scanning();
        let sources = self.sources();
        if sources.is_empty() {
            if let Err(e) = &self.disk {
                ui.add_space(look::GAP);
                ui.label_wrapped(e);
            }
            return;
        }
        look::heading(ui, tr("rec_source"), |_| {});
        let cols = [Column::new(tr("rec_col_name"), 160.0), Column::new(tr("rec_part_type"), 260.0).stretch(), Column::new(tr("rec_part_size"), 110.0).right()];
        let cur = self.source;
        let mut pick = None;
        table_box(ui, "rec_src", sources.len().min(8), |ui| {
            let out = Table::new("rec_src", &cols).inset(look::INSET).show(ui, sources.len(), |i| i == cur, |i| {
                let s = &sources[i];
                vec![s.name.clone().into(), s.kind.clone().into(), fmt(s.len).into()]
            });
            pick = out.clicked;
        });
        if let Some(i) = pick.filter(|_| !busy) {
            self.source = i;
        }

        let mut load = false;
        look::section(ui, tr("rec_mode"), |ui| {
            look::full(ui, |ui| {
                ui.set_enabled(!busy);
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.deep, false, tr("rec_quick"));
                    ui.radio_value(&mut self.deep, true, tr("rec_deep"));
                });
            });
            if let Some(t) = self.saved.filter(|_| self.run.is_none()) {
                field(ui, tr("rec_saved"), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(disk::local_time(t));
                        load = ui.button(tr("rec_saved_load")).clicked;
                    });
                });
            }
        });
        if self.deep {
            look::section(ui, tr("rec_types"), |ui| {
                ui.set_enabled(!busy);
                look::full(ui, |ui| {
                    // Side by side, wrapped to the row's width.
                    const ITEM: f32 = 150.0;
                    let per_row = ((ui.available_width() / ITEM) as usize).max(1);
                    let mut it = Group::ALL.iter().zip(self.groups.iter_mut()).peekable();
                    while it.peek().is_some() {
                        ui.horizontal(|ui| {
                            for (g, on) in it.by_ref().take(per_row) {
                                let x = ui.cursor().x;
                                ui.checkbox(on, tr(g.key()));
                                let used = ui.cursor().x - x;
                                ui.allocate(vec2((ITEM - used).max(8.0), 1.0));
                            }
                        });
                    }
                });
                field(ui, tr("rec_text_find"), |ui| {
                    let w = ui.available_width();
                    TextEdit::new(&mut self.text).hint(tr("rec_text_sep")).width(w).show(ui);
                });
            });
        }
        if load {
            self.load_saved();
        }
        if busy {
            if look::buttons(ui, &[(tr("rec_stop"), true)]).is_some() {
                if let Some(r) = &self.run {
                    r.job.stop.store(true, Ordering::Relaxed);
                }
            }
        } else {
            match look::buttons(ui, &[(tr("rec_scan"), true), (tr("rec_formatted"), true)]) {
                Some(0) => self.start_scan(),
                // The usual case in one step: what a format left lies anywhere on
                // the disk, in any kind.
                Some(_) => {
                    self.source = 0;
                    self.deep = true;
                    self.groups = [true; Group::ALL.len()];
                    self.rescue_after = true;
                    self.start_scan();
                }
                None => {}
            }
        }
        msg_row(ui, &self.msg);

        let Some(run) = &self.run else { return };
        let (job, name) = (run.job.clone(), run.src.name.clone());
        let done = job.done.load(Ordering::Relaxed);
        if busy && job.deep {
            self.tick(done);
        }
        let stopped = !busy && job.deep && job.stop.load(Ordering::Relaxed) && job.from + done < job.to;
        if look::heading(ui, &name, |ui| stopped && ui.button(tr("rec_continue")).clicked) {
            self.continue_scan();
        }
        look::card(ui, |ui| self.scan_rows(ui, &job, busy));
    }

    /// How far the scan is, its speed and what it met.
    fn scan_rows(&self, ui: &mut Ui, job: &Job, busy: bool) {
        let fmt = sc_api::host().fmt_size;
        let done = job.done.load(Ordering::Relaxed);
        progress_rows(ui, job, busy);
        if job.deep {
            let total = job.to - job.from;
            field(ui, tr("rec_scanned"), |ui| look::value(ui, &format!("{} / {}", fmt(done), fmt(total))));
            field(ui, tr("rec_speed"), |ui| look::value(ui, &if self.speed > 0.0 { format!("{}/s", fmt(self.speed as u64)) } else { "–".into() }));
            let left = if busy && self.speed > 0.0 { hms((total.saturating_sub(done) as f64 / self.speed) as u64) } else { "–".into() };
            field(ui, tr("rec_elapsed"), |ui| look::value(ui, &format!("{} · {} {left}", hms(self.started.elapsed().as_secs()), tr("rec_left"))));
            if self.history.len() > 1 {
                let pal = sc_api::palette();
                let mbs = |v: f32| format!("{v:.0} MB/s");
                let h = &self.history;
                let now = h[h.len() - 1];
                let peak = h.iter().copied().fold(0.0f32, f32::max);
                let avg = h.iter().sum::<f32>() / h.len() as f32;
                let one = |v: f32| format!("{v:.1}");
                field(ui, tr("rec_graph"), |ui| {
                    ui.label_wrapped(&format!("{} · {} · {}", trf("rec_speed_now", &[&one(now)]), trf("rec_speed_peak", &[&one(peak)]), trf("rec_speed_avg", &[&one(avg)])));
                    LineChart::new("rec_speed", 180.0).y_range(0.0, (peak * 1.1).max(1.0)).format(&mbs).show(ui, &[Series { name: tr("rec_speed"), color: pal.accent, values: h, area: true }]);
                });
            }
            field(ui, tr("rec_map"), |ui| sector_map(ui, job, done));
        } else {
            field(ui, tr("rec_elapsed"), |ui| look::value(ui, &hms(self.started.elapsed().as_secs())));
        }
        let vols = lock(&job.vols).len();
        field(ui, tr("rec_vols_n"), |ui| look::value(ui, &vols.to_string()));
        field(ui, tr("rec_bad"), |ui| look::value(ui, &fmt(job.bad.load(Ordering::Relaxed))));
        let later: u64 = lock(&job.later).iter().map(|r| r.1 - r.0).sum();
        let slow = job.slow.load(Ordering::Relaxed);
        if later > 0 || slow > 0 {
            let warn = sc_api::palette().warn;
            field(ui, tr("rec_later"), |ui| look::value_color(ui, &trf("rec_later_v", &[&fmt(later), &slow.to_string()]), warn));
        }
        let head = job.head.load(Ordering::Relaxed);
        if head > 0 {
            let warn = sc_api::palette().warn;
            look::full(ui, |ui| look::value_color(ui, &trf("rec_head", &[&fmt(head)]), warn));
        }
    }

    /// Rebuilds the rows when the store, the folder or the filter changed;
    /// while a scan adds to the store, at most twice a second.
    fn rows(&mut self, s: &Store, busy: bool) {
        let key = RowsKey { gen: s.gen, cwd: self.cwd, filter: self.filter.trim().to_lowercase(), deleted_only: self.deleted_only, damaged_only: self.damaged_only, kind: self.kind, min_size: self.min_size, days: self.days, sort: self.sort };
        if let Some(k) = &self.rows_key {
            let only_gen = RowsKey { gen: key.gen, ..k.clone() } == key;
            if k == &key || (only_gen && busy && self.rows_at.elapsed() < Duration::from_millis(500)) {
                return;
            }
        }
        let since = (self.days > 0).then(|| SystemTime::now() - Duration::from_secs(self.days * 86400));
        let keep = |i: u32| {
            let e = &s.e[i as usize];
            e.dir || ((!self.deleted_only || e.deleted) && (!self.damaged_only || s.bad[i as usize] > 0) && e.size >= self.min_size && since.is_none_or(|t| e.modified.is_some_and(|m| m >= t)) && self.kind.is_none_or(|k| sigs::group_of(e.name.rsplit_once('.').map_or("", |x| x.1)) == k))
        };
        let mut rows: Vec<u32> = if !self.flat() {
            s.kids[self.cwd as usize].iter().copied().filter(|&i| keep(i)).collect()
        } else {
            // A filter searches every file found, wherever it is.
            (1..s.e.len() as u32).filter(|&i| {
                let e = &s.e[i as usize];
                !e.dir && e.parent != NONE && keep(i) && e.name.to_lowercase().contains(&key.filter)
            }).collect()
        };
        let sort = self.sort.unwrap_or(Sort { column: 0, ascending: true });
        rows.sort_by(|&a, &b| {
            let (x, y) = (&s.e[a as usize], &s.e[b as usize]);
            let o = match sort.column {
                1 => (x.state as u8).cmp(&(y.state as u8)),
                2 => x.size.cmp(&y.size),
                3 => x.modified.cmp(&y.modified),
                _ => x.name.to_lowercase().cmp(&y.name.to_lowercase()),
            };
            let o = if sort.ascending { o } else { o.reverse() };
            y.dir.cmp(&x.dir).then(o)
        });
        self.rows = rows;
        self.rows_key = Some(key);
        self.rows_at = Instant::now();
    }

    /// A filter lists the matching files from every folder, without the folders.
    fn flat(&self) -> bool {
        !self.filter.trim().is_empty() || self.damaged_only || self.kind.is_some() || self.min_size > 0 || self.days > 0
    }

    fn results_tab(&mut self, ui: &mut Ui) {
        let Some(run) = &self.run else {
            ui.add_space(look::GAP);
            ui.label(tr("rec_no_results"));
            return;
        };
        let (job, session) = (run.job.clone(), run.session);
        let busy = self.scanning();
        if !ui.input().down[0] && !ui.input().released[0] {
            self.eat_click = false;
        }
        let ctrl = ui.input().mods.ctrl;
        let fmt = sc_api::host().fmt_size;
        let pal = sc_api::palette();
        ui.add_space(look::GAP);
        let s = lock(&job.store);
        let flat = self.flat();
        let here = if flat { tr("rec_search_all").to_string() } else { format!("\\{}", s.path(self.cwd).join("\\")) };
        look::card(ui, |ui| {
            if busy {
                progress_rows(ui, &job, true);
            }
            field(ui, tr("rec_found_n"), |ui| {
                let damaged = s.bad.iter().zip(&s.e).filter(|(b, e)| **b > 0 && !e.dir && e.parent != NONE).count();
                look::value(ui, &trf("rec_found_of", &[&s.files.to_string(), &s.deleted.to_string(), &damaged.to_string()]))
            });
            field(ui, tr("rec_folder"), |ui| look::value(ui, &here));
            field(ui, tr("rec_filter"), |ui| {
                let w = ui.available_width();
                TextEdit::new(&mut self.filter).width(w).show(ui);
            });
            look::full(ui, |ui| {
                const SIZES: [u64; 5] = [10 << 10, 100 << 10, 1 << 20, 10 << 20, 100 << 20];
                const DAYS: [u64; 4] = [1, 7, 30, 365];
                let size = |b: u64| if b == 0 { tr("rec_any_size").to_string() } else { trf("rec_at_least", &[&fmt(b)]) };
                let days = |d: u64| if d == 0 { tr("rec_any_time").to_string() } else { trf("rec_last_days", &[&d.to_string()]) };
                let kind = |g: Option<Group>| g.map_or(tr("rec_all_kinds"), |g| tr(g.key()));
                let texts: Vec<String> = SIZES.map(size).into_iter().chain(DAYS.map(days)).chain([size(0), days(0), kind(None).into()]).chain(Group::ALL.iter().map(|g| kind(Some(*g)).into())).collect();
                let (w, beside) = thirds(ui, &texts);
                let mut boxes = |ui: &mut Ui| {
                    ui.combo_box("rec_kind", kind(self.kind), w, |ui| {
                        ui.selectable_value(&mut self.kind, None, kind(None));
                        for g in Group::ALL {
                            ui.selectable_value(&mut self.kind, Some(g), kind(Some(g)));
                        }
                    });
                    ui.combo_box("rec_min_size", &size(self.min_size), w, |ui| {
                        for b in std::iter::once(0).chain(SIZES) {
                            ui.selectable_value(&mut self.min_size, b, size(b));
                        }
                    });
                    ui.combo_box("rec_days", &days(self.days), w, |ui| {
                        for d in std::iter::once(0).chain(DAYS) {
                            ui.selectable_value(&mut self.days, d, days(d));
                        }
                    });
                };
                if beside {
                    ui.horizontal(boxes);
                } else {
                    boxes(ui);
                }
            });
            look::full(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.deleted_only, tr("rec_deleted_only"));
                    ui.checkbox(&mut self.damaged_only, tr("rec_damaged_only"));
                });
            });
        });
        self.rows(&s, busy);
        let up = !flat && self.cwd != 0;
        let damaged = trf("rec_st_damaged", &["100.0"]);
        let states = ["rec_st_live", "rec_st_good", "rec_st_partial", "rec_st_overwritten", "rec_st_carved", "rec_st_broken", "rec_st_checked", "rec_st_deleted_dir"].map(tr);
        let state_w = look::column_width(ui, &states, look::column_width(ui, &[&damaged], 170.0));
        let mut cols = vec![Column::new(tr("rec_col_name"), 240.0), Column::new(tr("rec_col_state"), state_w).min(state_w), Column::new(tr("rec_part_size"), 90.0).right(), Column::new(tr("rec_col_modified"), 130.0)];
        if flat {
            cols.push(Column::new(tr("rec_folder"), 300.0));
        }
        let n = self.rows.len() + up as usize;
        let (rows, sel, cursor, cwd) = (&self.rows, &self.sel, self.cursor, self.cwd);
        let row = |i: usize| (!up || i > 0).then(|| rows[i - up as usize]);

        // Folder tree beside the list; under it when the window is narrow.
        let st = ui.style().clone();
        let list_rows = if self.focus.is_some() { 10.0 } else { 16.0 };
        let list_h = list_rows * st.table_row_height + st.scrollbar_width.max(2.0) + st.spacing.y + 2.0;
        let w = ui.available_width();
        let side = w >= 640.0;
        let tree_w = if side { (w * 0.34).clamp(200.0, 340.0) } else { w };
        let tree_h = if side { list_h + st.row_height } else { 200.0 };
        let gap = sc_api::layout().gap;
        let area = ui.allocate(vec2(w, if side { tree_h } else { tree_h + gap + list_h + st.row_height }));
        let tree_r = Rect::from_min_size(area.min, vec2(tree_w, tree_h));
        let list_r = if side {
            Rect::from_min_max(pos(tree_r.right() + gap, area.top()), area.max)
        } else {
            Rect::from_min_max(pos(area.left(), tree_r.bottom() + gap), area.max)
        };
        let mut tree_pick = None;
        ui.scope_at(tree_r, "rec_tree", |ui| {
            look::card_fill(ui, 0.0, 6.0, |ui| ScrollArea::vertical().id("rec_tree_scroll").show(ui, |ui| folder_tree(ui, &s, 0, cwd, &pal, &mut tree_pick)));
        });
        let mut out = None;
        ui.scope_at(list_r, "rec_list", |ui| {
            out = Some(look::card_fill(ui, 0.0, 0.0, |ui| Table::new("rec_found", &cols).inset(look::INSET).default_sort(0, true).show(ui, n, |i| row(i) == cursor.filter(|_| i > 0 || !up), |i| {
                let Some(k) = row(i) else { return vec!["..".into()] };
                let e = &s.e[k as usize];
                let (text, color) = state_text(&s, k, &pal);
                let base = if sel.contains(&k) { pal.marked } else if e.dir { pal.dir } else { pal.text };
                let mut v: Vec<Cell> = vec![RichText::new(e.name.clone()).color(base).into(), RichText::new(text).color(color).into(), if e.dir { String::new().into() } else { fmt(e.size).into() }, e.modified.map(disk::local_time).unwrap_or_default().into()];
                if flat {
                    v.push(format!("\\{}", s.path(e.parent).join("\\")).into());
                }
                v
            })));
        });
        let files = s.files;
        drop(s);
        if let Some(k) = tree_pick {
            self.cwd = k;
            self.cursor = Some(k);
            self.filter.clear();
            (self.damaged_only, self.kind, self.min_size, self.days) = (false, None, 0, 0);
        }
        if let Some(o) = out {
            if o.sort != self.sort {
                self.sort = o.sort;
            }
            match (o.double_clicked.map(row), o.clicked.map(row)) {
                (Some(None), _) => {
                    self.eat_click = true;
                    self.go_up(&job);
                }
                (Some(Some(k)), _) if lock(&job.store).e[k as usize].dir => {
                    self.eat_click = true;
                    self.cwd = k;
                    self.cursor = None;
                    self.filter.clear();
                    (self.damaged_only, self.kind, self.min_size, self.days) = (false, None, 0, 0);
                }
                (_, Some(_)) if self.eat_click => self.eat_click = false,
                // Ctrl+click marks; a click moves the cursor.
                (_, Some(Some(k))) if ctrl => {
                    if !self.sel.remove(&k) {
                        self.sel.insert(k);
                    }
                }
                (_, Some(Some(k))) => self.cursor = Some(k),
                _ => {}
            }
        }
        look::on_page(ui, |ui| ui.horizontal(|ui| {
            if up && ui.button(tr("rec_up")).clicked {
                self.go_up(&job);
            }
            if ui.button(tr("rec_all")).clicked {
                self.sel.extend(self.rows.iter().copied());
            }
            if ui.button(tr("rec_none")).clicked {
                self.sel.clear();
            }
            if ui.button(tr("rec_open_panel")).clicked {
                self.out = Some(Outcome::Navigate(vfs::path_of(session, &lock(&job.store).path(self.cwd))));
            }
        }));
        if (files == 0 || job.deep) && !busy {
            if let Some(e) = lock(&job.error).as_deref() {
                ui.label_wrapped(e);
            }
        }
        self.preview_ui(ui, &job);

        look::section(ui, tr("rec_target"), |ui| {
            if self.targets.is_empty() {
                look::full(ui, |ui| look::value(ui, tr("rec_no_target")));
                return;
            }
            let shown = self.target.clone().unwrap_or_default();
            field(ui, tr("rec_target_drive"), |ui| {
                let w = ui.available_width();
                ui.combo_box("rec_target", &shown, w, |ui| {
                    for c in &self.targets {
                        ui.selectable_value(&mut self.target, Some(c.clone()), c.as_str());
                    }
                });
            });
            field(ui, tr("rec_target_folder"), |ui| {
                let w = ui.available_width();
                TextEdit::new(&mut self.folder).width(w).show(ui)
            });
        });
        msg_row(ui, &self.msg);
        let mut label = match (self.sel.len(), self.cursor) {
            (0, Some(k)) => trf("rec_recover_one", &[&lock(&job.store).e[k as usize].name]),
            (n, _) => trf("rec_recover", &[&n.to_string()]),
        };
        // A name too long for the button gives way to the count.
        if ui.text_size(&label.as_str().into()).0 + 24.0 > ui.available_width() {
            label = trf("rec_recover", &["1"]);
        }
        let can = !self.picked().is_empty() && self.target.is_some();
        if look::buttons(ui, &[(&label, can)]).is_some() {
            self.recover();
        }
    }

    /// Reads the cursor's file for its preview, off the UI thread, once per file.
    fn ask_preview(&mut self, job: &Arc<Job>) {
        let file = self.cursor.filter(|&k| lock(&job.store).e.get(k as usize).is_some_and(|e| !e.dir));
        if file == self.focus {
            return;
        }
        self.focus = file;
        let Some(k) = file else { return };
        let (job, out, n) = (job.clone(), self.preview.clone(), self.n);
        *lock(&out) = None;
        std::thread::spawn(move || {
            let (name, data, len) = {
                let st = lock(&job.store);
                let e = &st.e[k as usize];
                (e.name.clone(), e.data.clone(), e.size)
            };
            let r = match &data {
                Data::Runs(_) | Data::Lznt1 { .. } => disk::open(n).map_err(|e| denied(&e)).and_then(|d| preview::make(&mut guard::Guard::new(disk::Timed::new(d), u64::MAX), &name, &data, len).map_err(|e| denied(&e))),
                _ => preview::make(&mut disk::Src::new(io::Cursor::new(Vec::new())), &name, &data, len).map_err(|e| e.to_string()),
            };
            let mut o = lock(&out);
            // A later click may have asked for another file meanwhile.
            if o.is_none() {
                *o = Some((k, r));
            }
            drop(o);
            (sc_api::host().request_repaint)();
        });
    }

    fn preview_ui(&mut self, ui: &mut Ui, job: &Arc<Job>) {
        self.ask_preview(job);
        let Some(k) = self.focus else { return };
        let pal = sc_api::palette();
        let name = lock(&job.store).e[k as usize].name.clone();
        let p = lock(&self.preview);
        look::section(ui, &trf("rec_preview", &[&name]), |ui| match p.as_ref().filter(|p| p.0 == k) {
            None => look::full(ui, |ui| look::value(ui, tr("rec_reading_file"))),
            Some((_, Err(e))) => look::full(ui, |ui| look::value_color(ui, e, pal.error)),
            Some((_, Ok(v))) => {
                if let Some(img) = &v.img {
                    look::full(ui, |ui| {
                        // At most 240 px high and as wide as the row: the controls stay in view.
                        let f = (240.0 / img.h as f32).min(ui.available_width() / img.w as f32).min(1.0);
                        ui.image(img, vec2(img.w as f32 * f, img.h as f32 * f));
                    });
                }
                if let Some(n) = &v.note {
                    field(ui, tr("rec_picture"), |ui| look::value_color(ui, &trf("rec_bad_picture", &[n]), pal.warn));
                }
                if let Some(t) = &v.text {
                    field(ui, tr("rec_text"), |ui| {
                        for l in t.lines().take(16) {
                            ui.label_wrapped_color(l, pal.text);
                        }
                    });
                }
                field(ui, tr("rec_first_bytes"), |ui| {
                    // As many bytes a line as fit: 16, 8 or 4.
                    let cw = ui.text_size(&RichText::new("0").monospace()).0.max(1.0);
                    let per = [16, 8, 4].into_iter().find(|&n| (8 + 4 * n + 1) as f32 * cw <= ui.available_width()).unwrap_or(4);
                    for l in preview::hex(&v.head, per, 0).iter().take(128 / per) {
                        ui.label(RichText::new(l.as_str()).monospace().color(pal.text_dim));
                    }
                });
            }
        });
    }

    fn go_up(&mut self, job: &Job) {
        let p = lock(&job.store).e[self.cwd as usize].parent;
        self.cwd = if p == NONE { 0 } else { p };
    }

    fn partitions_tab(&mut self, ui: &mut Ui) {
        let fmt = sc_api::host().fmt_size;
        let (size, scheme, disk_facts) = match &self.disk {
            Err(e) => {
                ui.add_space(look::GAP);
                ui.label_wrapped(e);
                return;
            }
            Ok(d) => (d.size, d.scheme, d.facts.clone()),
        };
        ui.add_space(look::GAP);
        look::card(ui, |ui| {
            field(ui, tr("rec_scheme"), |ui| look::value(ui, if scheme.is_empty() { tr("rec_no_table") } else { scheme }));
            for (k, v) in &disk_facts {
                field(ui, tr(k), |ui| look::value(ui, v));
            }
        });
        let rows = self.part_rows();
        self.ask_facts(&rows);
        let facts = lock(&self.facts).clone();
        let counts = self.counts().clone();
        let busy = self.searching();
        let search = look::heading(ui, &trf("rec_layout", &[&rows.len().to_string()]), |ui| ui.button(tr(if busy { "rec_stop" } else { "rec_search" })).clicked);
        look::card(ui, |ui| {
            look::full(ui, |ui| layout_bar(ui, size, &rows, self.part_sel));
            let Some(s) = self.search.as_ref().filter(|_| busy) else { return };
            let (done, n) = (s.done.load(Ordering::Relaxed), rows.iter().filter(|r| r.origin != Origin::Table).count());
            let line = if s.waiting.load(Ordering::Relaxed) { tr("rec_waiting").to_string() } else { trf("rec_searching", &[&n.to_string(), &fmt(done)]) };
            look::full(ui, |ui| look::value(ui, &line));
            field(ui, tr("rec_progress"), |ui| ui.progress_bar(if s.total > 0 { done as f32 / s.total as f32 } else { 0.0 }, None));
            field(ui, tr("rec_scanned"), |ui| look::value(ui, &format!("{} / {}", fmt(done), fmt(s.total))));
        });
        let label = |start: u64| facts.get(&start).and_then(|f| f.iter().find(|x| x.0 == "rec_f_label")).map(|x| x.1.clone()).unwrap_or_default();
        if !rows.is_empty() {
            let states: Vec<&str> = rows.iter().map(|r| origin_text(r.origin, &sc_api::palette()).0).collect();
            let state_w = look::column_width(ui, &states, 230.0);
            let cols = [
                Column::new(tr("rec_col_state"), state_w).min(state_w),
                Column::new(tr("rec_col_fs"), 100.0),
                Column::new(tr("rec_col_label"), 120.0),
                Column::new(tr("rec_part_type"), 170.0),
                Column::new(tr("rec_drive"), 80.0),
                Column::new(tr("rec_part_start"), 90.0).right(),
                Column::new(tr("rec_part_size"), 100.0).right(),
                Column::new(tr("rec_col_files"), 120.0).right(),
            ];
            let cur = self.part_sel;
            let mut pick = None;
            let pal = sc_api::palette();
            table_box(ui, "rec_parts", rows.len().min(10), |ui| {
                pick = Table::new("rec_parts", &cols).inset(look::INSET)
                    .show(ui, rows.len(), |i| cur == Some(i), |i| {
                        let r = &rows[i];
                        let (t, c) = origin_text(r.origin, &pal);
                        let n = counts.get(&r.start).map(|c| trf("rec_files_short", &[&c.0.to_string(), &c.1.to_string()])).unwrap_or_default();
                        vec![RichText::new(t).color(c).into(), r.fs.into(), label(r.start).into(), r.kind.clone().into(), r.drive.clone().unwrap_or_default().into(), fmt(r.start).into(), fmt(r.size).into(), n.into()]
                    })
                    .clicked;
            });
            if pick.is_some() {
                self.part_sel = pick;
            }
        }
        if let Some(s) = self.search.clone().filter(|_| !busy) {
            if let Some(e) = lock(&s.error).as_deref() {
                ui.label_wrapped(e);
            } else if self.lost().is_empty() {
                ui.label_wrapped(tr("rec_no_lost"));
            }
        }
        if search && busy {
            if let Some(s) = &self.search {
                s.stop.store(true, Ordering::Relaxed);
            }
        } else if search {
            self.start_search();
        }
        let scanning = self.scanning();
        if let Some(r) = self.part_sel.and_then(|i| rows.get(i)) {
            let pal = sc_api::palette();
            let title = trf("rec_part_at", &[&fmt(r.start)]);
            let actions = |ui: &mut Ui| {
                ui.set_enabled(!scanning);
                let deep = ui.button(tr("rec_deep")).clicked;
                (ui.button(tr("rec_quick")).clicked, deep)
            };
            let buttons = [tr("rec_deep"), tr("rec_quick")].iter().map(|t| ui.text_size(&(*t).into()).0 + ui.style().padding.x * 2.0 + ui.style().spacing.x).sum::<f32>();
            // Strong and larger than the texts of the page.
            let title_w = ui.text_size(&RichText::new(title.as_str()).size((ui.style().font_size * 1.2).round()).strong()).0;
            let (quick, deep) = if title_w + buttons <= ui.available_width() {
                look::heading(ui, &title, actions)
            } else {
                look::heading(ui, &title, |_| {});
                look::on_page(ui, |ui| ui.horizontal(actions))
            };
            let mut open = None;
            look::card(ui, |ui| {
                let (o, c) = origin_text(r.origin, &pal);
                field(ui, tr("rec_col_state"), |ui| look::value_color(ui, o, c));
                field(ui, tr("rec_col_fs"), |ui| look::value(ui, if r.fs.is_empty() { tr("rec_unknown") } else { r.fs }));
                if !r.kind.is_empty() {
                    field(ui, tr("rec_part_type"), |ui| look::value(ui, &r.kind));
                }
                field(ui, tr("rec_place"), |ui| look::value(ui, &trf("rec_place_v", &[&fmt(r.start), &fmt(r.start + r.size), &fmt(r.size)])));
                for (k, v) in facts.get(&r.start).into_iter().flatten() {
                    field(ui, tr(k), |ui| look::value(ui, v));
                }
                let bad = lock(&self.surface.map).failed_in(r.start, r.start + r.size);
                if bad > 0 {
                    field(ui, tr("rec_damage"), |ui| look::value_color(ui, &trf("rec_unreadable", &[&fmt(bad)]), pal.error));
                }
                field(ui, tr("rec_contents"), |ui| match counts.get(&r.start) {
                    Some(&(f, d, node)) => {
                        ui.horizontal(|ui| {
                            ui.label(trf("rec_files_of", &[&f.to_string(), &d.to_string()]));
                            if ui.button(tr("rec_show")).clicked {
                                open = Some(node);
                            }
                        });
                    }
                    None => {
                        ui.label_wrapped_color(tr("rec_not_read"), pal.text_dim);
                    }
                });
            });
            if let Some(node) = open {
                self.cwd = node;
                self.cursor = None;
                self.tab = 1;
            }
            if quick || deep {
                if let Some(i) = self.sources().iter().skip(1).position(|s| s.base == r.start) {
                    self.source = i + 1;
                    self.deep = deep;
                    self.start_scan();
                }
            }
        }
        self.manual_form(ui, size, scanning);
        msg_row(ui, &self.msg);
        self.sector_view(ui, size);
    }
}

struct Item {
    path: PathBuf,
    data: Data,
    size: u64,
    modified: Option<SystemTime>,
    broken: bool,
    /// Bytes on unreadable parts of the disk: saved as zeros.
    bad: u64,
}

fn save(n: u32, dir: &Path, items: &[Item], p: &(dyn JobProgress + 'static)) -> io::Result<()> {
    let r = disk::Reopen::disk(n, Box::new(|| p.cancelled()), Box::new(|w| if w { p.set_current(tr("rec_waiting")) })).map_err(|e| io::Error::other(denied(&e)))?;
    let mut src = disk::Src::new(r);
    p.set_total(items.iter().map(|i| i.size).sum());
    for it in items {
        if p.cancelled() {
            break;
        }
        let to = dir.join(&it.path);
        p.set_current(&it.path.to_string_lossy());
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d)?;
        }
        let f = std::fs::File::create(&to)?;
        let mut w = io::BufWriter::new(f);
        store::copy(&mut src, &it.data, it.size, &mut w)?;
        if it.broken {
            repair::close_jpeg(&to, &mut w)?;
        }
        w.flush()?;
        drop(w);
        if it.broken {
            repair::fix_zip(&to)?;
            repair::fix_sqlite(&to)?;
        }
        if let (Some(t), Ok(f)) = (it.modified, std::fs::File::options().write(true).open(&to)) {
            let _ = f.set_modified(t);
        }
        p.advance(it.size);
    }
    report(dir, items)
}

/// Carved finds whose structure does not hold together are listed next to the saved files.
fn report(dir: &Path, items: &[Item]) -> io::Result<()> {
    let broken: Vec<_> = items.iter().filter(|i| i.broken).collect();
    let damaged: Vec<_> = items.iter().filter(|i| i.bad > 0).collect();
    if broken.is_empty() && damaged.is_empty() {
        return Ok(());
    }
    let mut r = String::new();
    if !damaged.is_empty() {
        r += &format!("{}\r\n", tr("rec_report_damaged"));
        for it in damaged {
            r += &format!("  {}  {}\r\n", it.path.display(), trf("rec_st_damaged", &[&readable(it.bad, it.size)]));
        }
    }
    if !broken.is_empty() {
        r += &format!("{}\r\n", tr("rec_report_broken"));
        for it in broken {
            r += &format!("  {}\r\n", it.path.display());
        }
    }
    std::fs::write(dir.join(format!("{}.txt", tr("rec_report"))), r)
}

/// The folders under `i` as a tree (only open nodes are drawn); a click picks one.
fn folder_tree(ui: &mut Ui, s: &Store, i: u32, cwd: u32, pal: &sc_api::Palette, pick: &mut Option<u32>) {
    let mut dirs: Vec<u32> = s.kids[i as usize].iter().copied().filter(|&k| s.e[k as usize].dir).collect();
    dirs.sort_by_cached_key(|&k| s.e[k as usize].name.to_lowercase());
    for k in dirs {
        let e = &s.e[k as usize];
        let text = RichText::new(e.name.clone()).color(if e.deleted { pal.warn } else { pal.dir });
        let salt = format!("rt{k}");
        let has = s.kids[k as usize].iter().any(|&c| s.e[c as usize].dir);
        let r = if has { ui.tree_node(&salt, text, None, k == cwd, |ui| folder_tree(ui, s, k, cwd, pal, pick)) } else { ui.tree_leaf(&salt, text, None, k == cwd) };
        if r.clicked && !r.changed {
            *pick = Some(k);
        }
    }
}

/// Bytes, or with K, M, G or T (binary).
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_uppercase();
    let s = s.trim_end_matches("IB").trim_end_matches('B').trim();
    let (num, shift) = match s.chars().last()? {
        'K' => (&s[..s.len() - 1], 10),
        'M' => (&s[..s.len() - 1], 20),
        'G' => (&s[..s.len() - 1], 30),
        'T' => (&s[..s.len() - 1], 40),
        _ => (s, 0),
    };
    num.trim().parse::<u64>().ok()?.checked_mul(1 << shift)
}

fn wait_flag(f: &AtomicBool, on: bool) {
    f.store(on, Ordering::Relaxed);
    (sc_api::host().request_repaint)();
}

/// Phase, progress bar and the error of a scan.
fn progress_rows(ui: &mut Ui, job: &Job, busy: bool) {
    let (done, total) = (job.done.load(Ordering::Relaxed), job.total.load(Ordering::Relaxed));
    let frac = if !busy { 1.0 } else if total > 0 { done as f32 / total as f32 } else { 0.0 };
    let phase = lock(&job.phase).clone();
    let state = if !busy {
        tr(if job.stop.load(Ordering::Relaxed) { "rec_stopped" } else { "rec_done" }).to_string()
    } else if job.waiting.load(Ordering::Relaxed) {
        tr("rec_waiting").to_string()
    } else if phase.is_empty() {
        tr(if job.deep { "rec_deep" } else { "rec_quick" }).to_string()
    } else {
        phase
    };
    field(ui, tr("rec_progress"), |ui| ui.progress_bar(frac.min(1.0), None));
    field(ui, tr("rec_phase"), |ui| look::value(ui, &state));
    if let Some(e) = lock(&job.error).as_deref() {
        look::full(ui, |ui| look::value(ui, e));
    }
}

fn state_text(s: &Store, i: u32, c: &sc_api::Palette) -> (String, Color) {
    let e = &s.e[i as usize];
    if e.dir {
        return ((if e.deleted { tr("rec_st_deleted_dir") } else { "" }).into(), c.text_dim);
    }
    let bad = s.bad[i as usize];
    if bad > 0 {
        return (trf("rec_st_damaged", &[&readable(bad, e.size)]), c.error);
    }
    let (t, color) = match e.state {
        State::Live => (tr("rec_st_live"), c.text_dim),
        State::Good => (tr("rec_st_good"), c.accent_text()),
        State::Partial => (tr("rec_st_partial"), c.warn),
        State::Overwritten => (tr("rec_st_overwritten"), c.error),
        State::Carved => (tr("rec_st_carved"), c.text),
        State::Broken => (tr("rec_st_broken"), c.error),
        State::Checked => (tr("rec_st_checked"), c.accent_text()),
    };
    (t.into(), color)
}

/// The readable share of a file with `bad` of its `size` bytes unreadable: "97.5".
fn readable(bad: u64, size: u64) -> String {
    format!("{:.1}", (100.0 - bad as f64 * 100.0 / size.max(1) as f64).clamp(0.0, 100.0))
}

fn origin_text(o: Origin, c: &sc_api::Palette) -> (&'static str, Color) {
    match o {
        Origin::Table => (tr("rec_o_table"), c.text_dim),
        Origin::Boot => (tr("rec_o_boot"), c.accent_text()),
        Origin::Backup => (tr("rec_o_backup"), c.warn),
        Origin::BackupGpt => (tr("rec_o_gpt"), c.warn),
        Origin::Mft => (tr("rec_o_mft"), c.warn),
        Origin::Trace => (tr("rec_o_trace"), c.error),
        Origin::Rebuilt => (tr("rec_o_rebuilt"), c.warn),
        Origin::OldTable => (tr("rec_o_old_table"), c.warn),
        Origin::Manual => (tr("rec_o_manual"), c.warn),
    }
}

/// "1:02:03" / "2:03".
fn hms(s: u64) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

impl Pane for View {
    fn title(&self) -> String {
        trf("rec_title", &[&trf("rec_whole_disk", &[&self.n.to_string()])])
    }

    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }

    /// One reader at a time: a failing drive is not read from two places at once.
    fn busy(&self) -> bool {
        self.scanning() || self.searching() || self.surfacing()
    }

    fn ui(&mut self, ui: &mut Ui) {
        self.after_search();
        if self.busy() {
            // Live numbers and finds while working, at a calm rate.
            ui.repaint_handle().request_after(Duration::from_millis(250));
        }
        let found = self.run.as_ref().map_or(0, |r| lock(&r.job.store).files);
        let results = trf("rec_tab_results", &[&found.to_string()]);
        ScrollArea::vertical().id("rec").show(ui, |ui| {
            self.disk_picker(ui);
            let gap = look::GAP - ui.style().spacing.y;
            ui.add_space(gap);
            look::tabs(ui, "rec_tabs", &mut self.tab, &[tr("rec_tab_scan"), &results, tr("rec_tab_parts"), tr("rec_tab_surface")]);
            match self.tab {
                0 => self.scan_tab(ui),
                1 => self.results_tab(ui),
                2 => self.partitions_tab(ui),
                _ => self.surface_tab(ui),
            }
        });
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::rgb(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b))
}

/// The disk as a bar: each partition where it lies, found ones in their state's tint.
fn layout_bar(ui: &mut Ui, size: u64, rows: &[PartRow], sel: Option<usize>) {
    let c = sc_api::palette();
    let r = ui.allocate(vec2(ui.available_width(), 26.0));
    let p = ui.painter();
    p.rect(r, 3.0, c.button);
    if size == 0 {
        return;
    }
    let x = |at: u64| r.left() + (at as f64 / size as f64 * r.width() as f64) as f32;
    for (i, row) in rows.iter().enumerate() {
        let (x0, x1) = (x(row.start), x(row.start + row.size).min(r.right()));
        let tint = match row.origin {
            Origin::Table => mix(c.button, c.text, 0.25),
            Origin::Boot => mix(c.button, c.accent, 0.45),
            _ => mix(c.button, c.warn, 0.45),
        };
        let fill = if sel == Some(i) { mix(tint, c.text, 0.3) } else { tint };
        p.rect(Rect::from_min_max(pos(x0, r.top() + 2.0), pos((x1 - 1.0).max(x0 + 2.0), r.bottom() - 2.0)), 2.0, fill);
    }
}

/// The parts of the range a scan has gone through: the deep scan up to where it
/// is, merged with the volumes read.
fn scanned(job: &Job, done: u64) -> Vec<(u64, u64)> {
    let mut v: Vec<(u64, u64)> = lock(&job.vols).iter().map(|v| (v.start, v.start + v.size)).collect();
    v.push((job.from, job.from + done));
    v.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for r in v {
        match out.last_mut() {
            Some(l) if r.0 <= l.1 => l.1 = l.1.max(r.1),
            _ => out.push(r),
        }
    }
    out
}

/// The source as a grid of squares, each a slice of it: not yet scanned, scanned,
/// something found in it, unreadable, or being read now.
fn sector_map(ui: &mut Ui, job: &Job, done: u64) {
    const CELL: f32 = 10.0;
    const GAP: f32 = 2.0;
    const ROWS: usize = 10;
    let c = sc_api::palette();
    let cols = ((ui.available_width() + GAP) / (CELL + GAP)).floor().max(1.0) as usize;
    let n = cols * ROWS;
    let total = (job.to - job.from).max(1);
    let slice = total.div_ceil(n as u64).max(1);
    let hits = lock(&job.hits).clone();
    let mut hit = vec![false; n];
    for (i, _) in hits.iter().enumerate().filter(|x| *x.1) {
        hit[(i * n / hits.len()).min(n - 1)] = true;
    }
    let mut later = vec![false; n];
    for &(a, b) in lock(&job.later).iter() {
        let a = a.saturating_sub(job.from);
        let b = b.saturating_sub(job.from).max(a + 1);
        for l in &mut later[((a / slice) as usize).min(n - 1)..=(((b - 1) / slice) as usize).min(n - 1)] {
            *l = true;
        }
    }
    let mut bad = vec![false; n];
    for &(at, len) in lock(&job.bad_at).iter() {
        let at = at.saturating_sub(job.from);
        for b in &mut bad[((at / slice) as usize).min(n - 1)..=(((at + len.max(1) - 1) / slice) as usize).min(n - 1)] {
            *b = true;
        }
    }
    let done_at = scanned(job, done);
    let current = (done < total && !job.finished.load(Ordering::Relaxed)).then(|| (done / slice) as usize);
    let r = ui.allocate(vec2(cols as f32 * (CELL + GAP) - GAP, ROWS as f32 * (CELL + GAP) - GAP));
    let p = ui.painter();
    for i in 0..n {
        let x = r.left() + (i % cols) as f32 * (CELL + GAP);
        let y = r.top() + (i / cols) as f32 * (CELL + GAP);
        let (a, b) = (job.from + i as u64 * slice, job.from + (i as u64 + 1) * slice);
        let scanned = done_at.iter().any(|r| r.0 <= a && b <= r.1);
        let fill = if current == Some(i) {
            mix(c.button, c.warn, 0.55)
        } else if bad[i] {
            mix(c.button, c.error, 0.45)
        } else if later[i] {
            mix(c.button, c.warn, 0.35)
        } else if hit[i] {
            mix(c.button, c.accent, 0.85)
        } else if scanned {
            mix(c.button, c.accent, 0.35)
        } else {
            c.button
        };
        p.rect(Rect::from_min_size(pos(x, y), vec2(CELL, CELL)), 2.0, fill);
    }
}

/// Width of each of three combo boxes that show any of `texts` whole, and whether the three
/// fit beside each other; if not, each takes a line.
fn thirds(ui: &Ui, texts: &[String]) -> (f32, bool) {
    let (room, gap) = (ui.available_width(), ui.style().spacing.x);
    let third = ((room - gap * 2.0) / 3.0).floor();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    if look::combo_width(ui, &texts, 0.0) <= third { (third, true) } else { (room, false) }
}

/// Label and value or control on a card, every label in the same column.
fn field<R>(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    let inner = ui.available_width() - ui.style().padding.x * 2.0;
    ui.form_row(label, LW.min(inner * 0.4), f)
}

/// A long reason wraps on its own line instead of running off the row.
fn msg_row(ui: &mut Ui, msg: &str) {
    if !msg.is_empty() {
        ui.label_wrapped(msg);
    }
}

/// A stopped pass is no error.
trait FilterStop {
    fn filter_stop(self) -> Result<(), io::Error>;
}

impl FilterStop for io::Result<()> {
    fn filter_stop(self) -> Result<(), io::Error> {
        self.or_else(|e| if e.kind() == io::ErrorKind::Interrupted { Ok(()) } else { Err(e) })
    }
}

fn st_text(st: map::St, c: &sc_api::Palette) -> (&'static str, Color) {
    match st {
        map::St::Untried => (tr("rec_s_untried"), c.text_dim),
        map::St::Good => (tr("rec_s_good"), c.accent_text()),
        map::St::Slow => (tr("rec_s_slow"), c.warn),
        map::St::Deferred => (tr("rec_s_deferred"), c.warn),
        map::St::NonTrimmed => (tr("rec_s_nontrimmed"), c.warn),
        map::St::NonScraped => (tr("rec_s_nonscraped"), c.warn),
        map::St::Bad => (tr("rec_s_bad"), c.error),
    }
}

/// The surface as a grid of squares, each a slice of the disk in its worst state.
fn zero_color(c: &sc_api::Palette) -> Color {
    mix(c.button, c.text, 0.3)
}

/// A readable cell that lies wholly in an all-zero stretch shows that: a wipe
/// or a format got there, nothing is to be found.
fn surface_map(ui: &mut Ui, m: &map::Map, zeros: &[(u64, u64)]) {
    const CELL: f32 = 10.0;
    const GAP: f32 = 2.0;
    const ROWS: usize = 16;
    let c = sc_api::palette();
    let cols = ((ui.available_width() + GAP) / (CELL + GAP)).floor().max(1.0) as usize;
    let n = cols * ROWS;
    let cells = m.cells(0, m.size, n);
    let slice = m.size.div_ceil(n as u64).max(1);
    let zero = |i: usize| {
        let (a, b) = (i as u64 * slice, ((i as u64 + 1) * slice).min(m.size));
        let k = zeros.partition_point(|z| z.1 <= a);
        zeros.get(k).is_some_and(|z| z.0 <= a && b <= z.1)
    };
    let r = ui.allocate(vec2(cols as f32 * (CELL + GAP) - GAP, ROWS as f32 * (CELL + GAP) - GAP));
    let p = ui.painter();
    for (i, st) in cells.into_iter().enumerate() {
        let x = r.left() + (i % cols) as f32 * (CELL + GAP);
        let y = r.top() + (i / cols) as f32 * (CELL + GAP);
        let fill = match st {
            map::St::Untried => c.button,
            map::St::Good if zero(i) => zero_color(&c),
            map::St::Good => mix(c.button, c.accent, 0.85),
            map::St::Slow | map::St::Deferred => mix(c.button, c.warn, 0.35),
            map::St::NonTrimmed | map::St::NonScraped => mix(c.button, c.warn, 0.7),
            map::St::Bad => mix(c.button, c.error, 0.8),
        };
        p.rect(Rect::from_min_size(pos(x, y), vec2(CELL, CELL)), 2.0, fill);
    }
}

/// A table on a card, as tall as `rows` rows (a table fills what it is given), with room for
/// the sideways scrollbar of a narrow window.
fn table_box(ui: &mut Ui, salt: &str, rows: usize, f: impl FnOnce(&mut Ui)) {
    let st = ui.style().clone();
    let h = (rows + 1) as f32 * st.table_row_height + st.spacing.y + st.scrollbar_width.max(2.0) + 2.0;
    let r = ui.allocate(vec2(ui.available_width(), h));
    ui.scope_at(r, salt, |ui| look::card_fill(ui, 0.0, 0.0, f));
    ui.add_space(st.tile_gap - st.spacing.y);
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::{Entry, Run};

    #[test]
    fn offered_on_drive_roots_only() {
        let r = Recovery;
        let root = PathBuf::from(if cfg!(windows) { "E:\\" } else { "/" });
        assert_eq!(r.context_items(std::slice::from_ref(&root)), [0]);
        assert!(r.context_items(&[root.join("x.txt")]).is_empty());
        assert!(r.context_items(&[root, PathBuf::from("F:\\")]).is_empty());
    }

    struct App<'a>(&'a mut View);
    impl guirust::App for App<'_> {
        fn update(&mut self, f: &mut guirust::Frame) {
            f.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }

    /// Three drives as this system names them; the last is the one read, and the first there.
    const D: [&str; 3] = if cfg!(windows) { ["C:", "D:", "E:"] } else { ["/dev/shm", "/data/D", "/"] };
    /// The folder offered for what is found on it.
    const FOLDER: &str = if cfg!(windows) { "Recovered_E" } else { "Recovered_Disk1" };

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn view() -> View {
        let part = disk::Part { kind: "Data (Basic data)".into(), fs: "NTFS", start: 1 << 20, size: 499 << 30 };
        let info = DiskInfo { n: 1, size: 500 << 30, scheme: "GPT", parts: vec![(part, Some(D[2].into()))], drives: strings(&D[2..]), facts: vec![("rec_f_disk_guid", "12345678-9ABC-DEF0-0102-030405060708".into())] };
        let disks = vec![
            disk::DiskDesc { n: 0, size: 1 << 40, model: "NVMe SSD".into(), bus: "NVMe", drives: strings(&D[..2]), trim: true },
            disk::DiskDesc { n: 1, size: 500 << 30, model: "USB HDD".into(), bus: "USB", drives: strings(&D[2..]), trim: false },
        ];
        let mut v = View::new(disks, Some(D[2].into()), Some(D[1].into()), strings(&D));
        v.set_disk(1, Ok(info));
        v
    }

    #[test]
    fn sources_and_targets() {
        sc_net::testing::host();
        let mut v = view();
        let s = v.sources();
        assert_eq!(s.len(), 2, "whole disk + partition");
        assert_eq!((s[1].base, s[1].len), (1 << 20, 499 << 30));
        assert_eq!(v.source, 1, "the clicked drive's partition is chosen");
        assert_eq!(v.targets, D[..2], "the scanned disk is no target");
        assert_eq!(v.target.as_deref(), Some(D[1]), "the other panel's drive first");
        assert_eq!(v.folder, FOLDER);
        // Never out of the chosen drive.
        v.folder = format!("{}/x/../y", D[2]);
        assert!(v.target_dir().unwrap().starts_with(D[1]) && v.target_dir().unwrap().ends_with("x/y"));
        // Another disk, e.g. one with no drive: its own targets, nothing carried over.
        v.disks.push(disk::DiskDesc { n: 2, size: 64 << 30, model: String::new(), bus: "SD", drives: Vec::new(), trim: false });
        v.set_disk(2, Err("damaged".into()));
        assert_eq!((v.n, v.targets.as_slice(), v.folder.as_str(), v.source), (2, &strings(&D)[..], "Recovered_Disk2", 0));
    }

    /// A finished deep scan with a volume tree and signature finds, as the view gets it.
    fn with_results(v: &mut View) {
        let mut job = Job::new(true, 1 << 20, 500 << 30);
        job.done.store(120 << 30, Ordering::Relaxed);
        job.total.store((500 << 30) - (1 << 20), Ordering::Relaxed);
        job.vols.get_mut().unwrap().push(Vol { fs: "FAT32", start: 600 << 20, size: 30 << 30, origin: Origin::Backup });
        {
            let s = job.store.get_mut().unwrap();
            let vol = s.folder(0, "Partition at 1 MB (NTFS, 499 GB)");
            job.nodes.get_mut().unwrap().push((1 << 20, vol));
            let photos = s.add(Entry { parent: vol, deleted: true, ..Entry::folder("Photos".into()) });
            let states = [State::Good, State::Partial, State::Overwritten, State::Live];
            for i in 0..30u64 {
                let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i * 86_400);
                s.add(Entry { name: format!("IMG_{i:04}.jpg"), parent: photos, dir: false, deleted: i % 4 != 3, size: 2_000_000 + i, modified: Some(t), state: states[i as usize % 4], data: Data::Runs(vec![Run { pos: 0, at: Some(i << 20), len: 2_000_000 + i }]) });
            }
            s.add(Entry { name: "notes.txt".into(), parent: vol, dir: false, deleted: true, size: 5, modified: None, state: State::Good, data: Data::Bytes(b"hello".to_vec().into()) });
            let carved = s.folder(0, "Found by signature");
            let jpg = s.folder(carved, "jpg");
            for i in 0..5u64 {
                s.add(Entry { name: format!("{:06}.jpg", i + 1), parent: jpg, dir: false, deleted: true, size: 50_000, modified: None, state: State::Carved, data: Data::Runs(vec![Run { pos: 0, at: Some(9 << 30), len: 50_000 }]) });
            }
        }
        job.hits.get_mut().unwrap()[100] = true;
        job.bad_at.get_mut().unwrap().push((300 << 30, 8 << 30));
        job.later.get_mut().unwrap().extend([(60 << 30, 62 << 30), (100 << 30, 101 << 30)]);
        job.slow.store(3, Ordering::Relaxed);
        job.head.store(20 << 30, Ordering::Relaxed);
        let src = v.sources()[1].clone();
        let job = Arc::new(job);
        let session = vfs::add(job.clone(), 1);
        v.run = Some(Running { job, src, session });
        v.deep = true;
        v.speed = 85e6;
        v.sample = (Instant::now() + Duration::from_secs(3600), 120 << 30);
        v.history = (0..60).map(|i| 70.0 + (i as f32 * 0.4).sin() * 15.0).collect();
    }

    #[test]
    fn report_lists_broken_finds() {
        sc_net::testing::host();
        let dir = std::env::temp_dir().join(format!("sc_rec_report_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let item = |p: &str, broken| Item { path: PathBuf::from(p), data: Data::Runs(Vec::new()), size: 0, modified: None, broken, bad: 0 };
        report(&dir, &[item("Vol/a.txt", false)]).unwrap();
        let file = dir.join(format!("{}.txt", tr("rec_report")));
        assert!(!file.exists(), "nothing broken: no report");
        report(&dir, &[item("Vol/a.txt", false), item("png/000001.png", true)]).unwrap();
        let r = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(r.contains("000001.png") && !r.contains("a.txt"), "{r}");
    }

    /// The deep scan takes a remembered text fragment typed into its field.
    /// Clicks what shows the text of `key`, the last one when there are several.
    fn press(h: &mut guirust::testing::Harness<App>, key: &'static str) {
        let at = h.text_rects(tr(key)).last().unwrap_or_else(|| panic!("{key} is not shown")).center();
        h.click(at);
    }

    #[test]
    fn deep_scan_takes_a_text_fragment() {
        sc_net::testing::host();
        let mut v = view();
        v.deep = true;
        let mut h = guirust::testing::Harness::new(App(&mut v), (1100.0, 1500.0));
        h.step();
        let y = h.text_rects(tr("rec_text_find"))[0].center().y;
        h.click(pos(600.0, y));
        h.type_text("q");
        h.type_text("uarterly budget");
        h.step();
        assert_eq!(h.app.0.text, "quarterly budget");
    }

    /// Results: a click moves the cursor, Ctrl+click marks, double click opens a
    /// folder, ".." goes back, the tree opens a folder; recovery takes the marked
    /// items, else the cursor's; the filter searches everywhere.
    #[test]
    fn results_browse_select_and_recover() {
        sc_net::testing::host();
        let mut v = view();
        with_results(&mut v);
        v.tab = 1;
        let vol = lock(&v.run.as_ref().unwrap().job.store).find(0, &["Partition at 1 MB (NTFS, 499 GB)"]).unwrap();
        let mut h = guirust::testing::Harness::new(App(&mut v), (1100.0, 1500.0));
        h.step();
        // The list is right of the tree: its first row is under the header.
        let x = 520.0;
        let row = guirust::ui::Style::default().table_row_height;
        let y = h.text_rects("Found by signature").iter().find(|r| r.left() > 345.0).expect("the list shows the folder").center().y;
        // Folders by name: "Found by signature", then the volume.
        h.double_click(pos(x, y + row));
        h.step();
        assert_eq!(h.app.0.cwd, vol, "double click opens the volume");
        // ".." first, then Photos (folders first), then notes.txt.
        h.click(pos(x, y + 2.0 * row));
        let notes = h.app.0.cursor.unwrap();
        // The cursor's file is read for its preview, off the UI thread.
        let shown = (0..200).find_map(|_| {
            h.step();
            std::thread::sleep(Duration::from_millis(10));
            lock(&h.app.0.preview).as_ref().and_then(|p| p.1.as_ref().ok().map(|v| (p.0, v.text.clone())))
        });
        assert_eq!(shown, Some((notes, Some("hello".into()))));
        assert_eq!(h.app.0.focus, Some(notes));
        assert_eq!(h.app.0.picked(), [notes], "nothing marked: the cursor's item");
        assert!(h.app.0.sel.is_empty());
        h.click_with(pos(x, y + row), guirust::input::Mods { ctrl: true, ..Default::default() });
        let photos = *h.app.0.sel.iter().next().expect("Ctrl+click marks");
        assert_eq!(lock(&h.app.0.run.as_ref().unwrap().job.store).e[photos as usize].name, "Photos");
        assert_eq!(h.app.0.picked(), [photos], "marked items over the cursor");
        h.double_click(pos(x, y));
        h.step();
        assert_eq!(h.app.0.cwd, 0, "\"..\" goes back");
        // The tree: a click on a folder opens it and puts the cursor on it.
        let tx = 60.0;
        let hit = (y as i32..900).step_by(4).map(|y| y as f32).find(|&ty| {
            h.click(pos(tx, ty));
            h.app.0.cwd != 0
        });
        assert!(hit.is_some(), "a tree row takes a click");
        assert_eq!(h.app.0.cursor, Some(h.app.0.cwd));
        h.app.0.sel.clear();
        h.app.0.filter = "img_000".into();
        h.step();
        assert_eq!(h.app.0.rows.len(), 10, "the filter finds files in every folder");
        h.app.0.deleted_only = true;
        h.step();
        assert_eq!(h.app.0.rows.len(), 8, "existing files hidden");
        drop(h);
        v.filter.clear();
        v.deleted_only = false;
        v.sel.insert(vol);
        let items = v.items(&lock(&v.run.as_ref().unwrap().job.store));
        assert_eq!(items.len(), 31, "a folder brings all its files");
        assert!(items.iter().any(|i| i.path == Path::new("Partition at 1 MB (NTFS, 499 GB)").join("Photos").join("IMG_0007.jpg")));
        v.recover();
        assert!(matches!(v.out, Some(Outcome::Job { .. })), "recover starts a job");
    }

    /// The window at several widths, all tabs, before and during work: nothing
    /// sticks out (`SC_PICS=<dir>`). Found partitions join the table and the sources.
    #[test]
    fn window_pictures_and_partitions() {
        sc_net::testing::host();
        let mut v = view();
        let pics = std::env::var_os("SC_PICS").map(PathBuf::from);
        let shoot = |v: &mut View, name: &str, h: f32| {
            if let Some(dir) = &pics {
                for w in [420.0, 900.0] {
                    sc_net::testing::shoot(dir, &format!("{name}_{w}"), (w, h), &mut |ui| v.ui(ui));
                }
            }
        };
        shoot(&mut v, "rec_idle", 760.0);
        v.deep = true;
        shoot(&mut v, "rec_idle_deep", 900.0);
        with_results(&mut v);
        v.tab = 0;
        shoot(&mut v, "rec_scan", 1500.0);
        v.tab = 1;
        shoot(&mut v, "rec_results", 1100.0);
        v.cwd = lock(&v.run.as_ref().unwrap().job.store).find(0, &["Partition at 1 MB (NTFS, 499 GB)", "Photos"]).unwrap();
        shoot(&mut v, "rec_results_photos", 1100.0);
        v.cwd = 0;
        v.filter = "img".into();
        shoot(&mut v, "rec_results_filter", 1100.0);
        v.filter.clear();
        let notes = lock(&v.run.as_ref().unwrap().job.store).find(0, &["Partition at 1 MB (NTFS, 499 GB)", "notes.txt"]).unwrap();
        v.cwd = lock(&v.run.as_ref().unwrap().job.store).e[notes as usize].parent;
        v.cursor = Some(notes);
        v.ask_preview(&v.run.as_ref().unwrap().job.clone());
        for _ in 0..200 {
            if lock(&v.preview).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        shoot(&mut v, "rec_results_preview", 1300.0);
        v.cursor = None;
        v.cwd = 0;

        let s = Search { total: 500 << 30, ..Search::default() };
        s.done.store(500 << 30, Ordering::Relaxed);
        s.finished.store(true, Ordering::Relaxed);
        s.found.lock().unwrap().extend([Vol { fs: "NTFS", start: 1 << 20, size: 499 << 30, origin: Origin::Boot }, Vol { fs: "exFAT", start: 450 << 30, size: 40 << 30, origin: Origin::Boot }]);
        v.search = Some(Arc::new(s));
        v.tab = 2;
        v.facts.lock().unwrap().extend([
            (1 << 20, vec![("rec_f_serial", "1234-ABCD".into()), ("rec_f_label", "Data".into()), ("rec_f_cluster", "4 KiB".into())]),
            (600 << 20, Vec::new()),
            (450 << 30, Vec::new()),
        ]);
        v.part_sel = Some(0);
        shoot(&mut v, "rec_parts", 1300.0);
        assert_eq!(v.counts().get(&(1 << 20)).map(|c| (c.0, c.1)), Some((31, 24)), "files and deleted files under the volume");
        // The scan buttons beside the partition's name, or under it where they would cover it.
        for w in [420.0, 900.0] {
            let mut h = guirust::testing::Harness::new(App(&mut v), (w, 1300.0));
            h.step();
            let title = h.text_rects(&trf("rec_part_at", &[&sc_api::fmt_size(1 << 20)]))[0];
            for key in ["rec_deep", "rec_quick"] {
                let r = *h.text_rects(tr(key)).last().expect("a scan button");
                assert!(r.left() >= 0.0 && r.right() <= w && r.top() - title.top() < 60.0, "{key} at {w}: {r:?}");
                assert!(r.left() >= title.right() || r.top() >= title.bottom(), "{key} at {w} covers the name");
            }
        }
        // "Show in Results" opens the volume's folder.
        {
            let mut h = guirust::testing::Harness::new(App(&mut v), (900.0, 1300.0));
            h.step();
            press(&mut h, "rec_show");
            assert_eq!(h.app.0.tab, 1, "Show in Results opens the results");
        }
        assert_eq!(lock(&v.run.as_ref().unwrap().job.store).e[v.cwd as usize].name, "Partition at 1 MB (NTFS, 499 GB)");
        v.tab = 2;
        v.part_sel = Some(1);
        shoot(&mut v, "rec_parts_unread", 1300.0);
        // A finished search does not replace a deep scan's finds with a quick scan.
        v.then_quick = true;
        v.after_search();
        assert!(v.then_quick, "waits for the scan running");
        v.run.as_ref().unwrap().job.finished.store(true, Ordering::Relaxed);
        let job = v.run.as_ref().map(|r| Arc::as_ptr(&r.job));
        v.after_search();
        assert_eq!(v.run.as_ref().map(|r| Arc::as_ptr(&r.job)), job);
        assert!(!v.then_quick);
        let lost = v.lost();
        assert_eq!(lost.iter().map(|l| l.start).collect::<Vec<_>>(), [600 << 20, 450 << 30], "the partition in the table is not lost; deep scan finds count");
        assert_eq!(v.part_rows().len(), 3);
        assert_eq!(v.sources().last().map(|s| (s.kind.as_str(), s.base)), Some(("exFAT", 450 << 30)));
        if let Some(r) = &v.run {
            vfs::remove(r.session);
        }
    }

    /// A volume given by hand: bad input says what is wrong, good input adds it
    /// to the found volumes, as a source of its own.
    #[test]
    fn volume_given_by_hand() {
        sc_net::testing::host();
        let mut v = view();
        v.tab = 2;
        v.manual = ["600G".into(), "1G".into(), "4K".into(), "16K".into()];
        let mut h = guirust::testing::Harness::new(App(&mut v), (1100.0, 1500.0));
        h.step();
        let add = |h: &mut guirust::testing::Harness<App>| {
            press(h, "rec_manual_add");
            h.app.0.msg.clone()
        };
        assert_eq!(add(&mut h), tr("rec_manual_give"), "past the disk's end");
        h.app.0.manual[0] = "600M".into();
        h.app.0.manual[2] = "3000".into();
        assert_eq!(add(&mut h), tr("rec_manual_bad_ntfs"));
        h.app.0.manual[2] = "4K".into();
        assert_eq!(add(&mut h), "");
        let src = h.app.0.sources();
        assert!(src.iter().any(|s| s.base == 600 << 20 && s.len == 1 << 30 && s.kind == "NTFS"), "{:?}", src.iter().map(|s| (s.base, &s.kind)).collect::<Vec<_>>());
        assert_eq!(h.app.0.manual_vols[0].0.origin, Origin::Manual);
    }

    /// The kind, size and time filters list matching files from every folder.
    #[test]
    fn results_filtered_by_kind_size_and_time() {
        sc_net::testing::host();
        let mut v = view();
        with_results(&mut v);
        let job = v.run.as_ref().unwrap().job.clone();
        let count = |v: &mut View| {
            v.rows_key = None;
            v.rows(&lock(&job.store), false);
            v.rows.len()
        };
        assert!(!v.flat());
        v.kind = Some(sigs::group_of("jpg"));
        assert_eq!(count(&mut v), 35, "all pictures, carved ones too; not notes.txt");
        v.min_size = 1 << 20;
        assert_eq!(count(&mut v), 30);
        v.days = 7;
        assert_eq!(count(&mut v), 0, "all from 2023");
        (v.kind, v.min_size, v.days) = (None, 0, 0);
        assert!(!v.flat());
    }

    /// A sector shown in hex by its offset; Next steps one sector on.
    #[test]
    fn sector_in_hex() {
        sc_net::testing::host();
        let mut d = vec![0u8; 1 << 20];
        d[0x400..0x406].copy_from_slice(b"MARKER");
        d[0x600..0x603].copy_from_slice(b"NXT");
        let p = std::env::temp_dir().join(format!("sc_rec_sector_{}.img", std::process::id()));
        std::fs::write(&p, &d).unwrap();
        let desc = disk::add_image(&p).unwrap();
        let mut v = view();
        v.disks.insert(0, desc.clone());
        v.load(desc.n);
        v.tab = 2;
        v.sector_at = "1K".into();
        let sector = v.sector.clone();
        let wait = |h: &mut guirust::testing::Harness<App>| {
            for _ in 0..200 {
                if lock(&sector).is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            h.step();
            lock(&sector).take()
        };
        let mut h = guirust::testing::Harness::new(App(&mut v), (1100.0, 1500.0));
        h.step();
        press(&mut h, "rec_show_sector");
        let (off, lines) = wait(&mut h).unwrap();
        assert_eq!(off, 1024);
        assert!(lines.unwrap()[0].starts_with("000400  4D 41 52 4B 45 52"));
        *lock(&sector) = Some((1024, Ok(Vec::new())));
        h.step();
        press(&mut h, "rec_next");
        for _ in 0..200 {
            if lock(&sector).as_ref().is_some_and(|s| s.0 == 1536) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_file(&p).unwrap();
        assert_eq!(lock(&sector).as_ref().unwrap().0, 1536, "Next steps one sector");
        assert!(lock(&sector).as_ref().unwrap().1.as_ref().unwrap()[0].starts_with("000600  4E 58 54"));
    }

    /// Files with parts on unreadable sectors: their readable share shown, the
    /// damaged-only filter lists them, the report names them.
    #[test]
    fn files_on_bad_sectors_marked_damaged() {
        sc_net::testing::host();
        let mut v = view();
        with_results(&mut v);
        let job = v.run.as_ref().unwrap().job.clone();
        // IMG_0001.jpg lies at 1 MiB, 2 MB long: its first 500000 bytes unreadable;
        // IMG_0000.jpg (at 0, 2 MB long) has its last 500000 bytes there too.
        let mut m = map::Map::new(500 << 30);
        m.set(1 << 20, (1 << 20) + 500_000, map::St::Bad);
        lock(&job.store).assess(&m);
        let s = lock(&job.store);
        let i = s.e.iter().position(|e| e.name == "IMG_0001.jpg").unwrap() as u32;
        assert_eq!(s.bad[i as usize], 500_000);
        assert_eq!(state_text(&s, i, &sc_api::palette()).0, trf("rec_st_damaged", &["75.0"]));
        drop(s);
        v.damaged_only = true;
        v.rows_key = None;
        v.rows(&lock(&job.store), false);
        assert_eq!(v.rows, [i - 1, i]);
        let dir = std::env::temp_dir().join(format!("sc_rec_damaged_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let it = Item { path: PathBuf::from("Vol/IMG_0001.jpg"), data: Data::Runs(Vec::new()), size: 2_000_001, modified: None, broken: false, bad: 500_000 };
        report(&dir, &[it]).unwrap();
        let r = std::fs::read_to_string(dir.join(format!("{}.txt", tr("rec_report")))).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(r.contains("IMG_0001.jpg") && r.starts_with(tr("rec_report_damaged")));
    }

    /// One click: the whole disk, deep, every kind of file.
    #[test]
    fn formatted_drive_in_one_click() {
        sc_net::testing::host();
        let p = std::env::temp_dir().join(format!("sc_rec_formatted_{}.img", std::process::id()));
        std::fs::write(&p, vec![0u8; 4 << 20]).unwrap();
        let desc = disk::add_image(&p).unwrap();
        let mut v = view();
        v.disks.insert(0, desc.clone());
        v.load(desc.n);
        v.groups = [false; Group::ALL.len()];
        let mut h = guirust::testing::Harness::new(App(&mut v), (1100.0, 1500.0));
        h.step();
        press(&mut h, "rec_formatted");
        let r = h.app.0.run.as_ref().unwrap();
        assert!(r.job.deep && r.src.base == 0 && r.src.len == 4 << 20);
        assert!(h.app.0.groups.iter().all(|&g| g));
        let job = r.job.clone();
        while !job.finished.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(h.app.0.zeros(), [(0, 4 << 20)], "an empty disk: all zeros");
        assert_eq!(lock(&h.app.0.surface.map).totals()[map::St::Good as usize], 4 << 20, "read by the scan");
        h.app.0.tab = 3;
        h.step();
        let _ = std::fs::remove_file(snapshot::file(&h.app.0.key()));
        std::fs::remove_file(&p).unwrap();
    }

    /// The surface tab: Read all reads the whole disk, the map shows it read.
    #[test]
    fn surface_read_all() {
        sc_net::testing::host();
        let p = std::env::temp_dir().join(format!("sc_rec_surface_{}.img", std::process::id()));
        std::fs::write(&p, vec![0u8; 8 << 20]).unwrap();
        let desc = disk::add_image(&p).unwrap();
        let mut v = view();
        v.disks.insert(0, desc.clone());
        v.load(desc.n);
        v.tab = 3;
        let surface = v.surface.clone();
        let mut h = guirust::testing::Harness::new(App(&mut v), (1100.0, 1500.0));
        h.step();
        press(&mut h, "rec_pass_full_b");
        while !surface.finished.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
        h.step();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(lock(&surface.map).totals()[map::St::Good as usize], 8 << 20);
    }

    /// The image copy: offered for a disk, on a drive other than the one read;
    /// the scanned disk's own drive is refused.
    #[test]
    fn image_copy_set_in_the_surface_tab() {
        sc_net::testing::host();
        let mut v = view();
        // A number of its own: other tests' views reset the copy of disk 1.
        let info = std::mem::replace(&mut v.disk, Err(String::new()));
        v.set_disk(7, info);
        v.tab = 3;
        let name = FOLDER.replace("Disk1", "Disk7");
        assert_eq!(Path::new(&v.copy_path), disk::root_dir(D[1]).join(&name).join(format!("{name}.img")));
        let mut h = guirust::testing::Harness::new(App(&mut v), (1100.0, 1500.0));
        h.step();
        press(&mut h, "rec_copy_on");
        assert!(h.app.0.copy_on);
        h.step();
        h.app.0.copy_path = format!("{}/copy.img", D[2]);
        h.step();
        assert!(!lock(&disk::COPIES).iter().any(|x| x.0 == 7), "not on the disk read");
        h.app.0.copy_path = format!("{}/copy.img", D[0]);
        h.step();
        assert!(lock(&disk::COPIES).iter().any(|x| x.0 == 7 && x.1 == Path::new(&format!("{}/copy.img", D[0]))));
        disk::set_copy(7, None);
    }

    /// A stopped deep scan is kept; opened again, the disk offers it, Load brings
    /// back its finds, Continue goes on from where it stopped to the end.
    #[test]
    fn stopped_scan_kept_loaded_and_continued() {
        sc_net::testing::host();
        let mut d = vec![0u8; 16 << 20];
        let jpg = [&b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00"[..], &[0x11; 3000], b"\xFF\xD9"].concat();
        d[1 << 20..(1 << 20) + jpg.len()].copy_from_slice(&jpg);
        let p = std::env::temp_dir().join(format!("sc_rec_keep_{}.img", std::process::id()));
        std::fs::write(&p, &d).unwrap();
        let desc = disk::add_image(&p).unwrap();
        let open = || {
            let mut v = view();
            v.disks.insert(0, desc.clone());
            v.load(desc.n);
            v
        };
        let wait = |j: &Arc<Job>| {
            while !j.finished.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let mut v = open();
        let _ = std::fs::remove_file(snapshot::file(&v.key()));
        v.saved = None;
        v.deep = true;
        v.start_scan();
        let j = v.run.as_ref().unwrap().job.clone();
        // Stopped once the first megabytes are read.
        while j.done.load(Ordering::Relaxed) < 2 << 20 && !j.finished.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        j.stop.store(true, Ordering::Relaxed);
        wait(&j);
        let (files, done) = (lock(&j.store).files, j.done.load(Ordering::Relaxed));
        assert!(files >= 1 && done < 16 << 20, "{files} files, {done} read");
        drop(v);

        let mut v = open();
        assert!(v.saved.is_some(), "the disk offers what was kept");
        let mut h = guirust::testing::Harness::new(App(&mut v), (1100.0, 1500.0));
        h.step();
        press(&mut h, "rec_saved_load");
        let j = h.app.0.run.as_ref().unwrap().job.clone();
        assert_eq!((lock(&j.store).files, j.done.load(Ordering::Relaxed)), (files, done));
        h.app.0.tab = 0;
        h.step();
        press(&mut h, "rec_continue");
        assert!(!Arc::ptr_eq(&h.app.0.run.as_ref().unwrap().job, &j));
        let k = h.app.0.run.as_ref().unwrap().job.clone();
        wait(&k);
        assert_eq!(k.from + k.done.load(Ordering::Relaxed), 16 << 20, "read to the end");
        assert!(lock(&k.store).files >= files);
        let _ = std::fs::remove_file(snapshot::file(&h.app.0.key()));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn the_result_filters_fit_in_every_language() {
        sc_net::testing::host();
        for (code, t) in sc_net::testing::langs(env!("CARGO_MANIFEST_DIR")) {
            let mut texts: Vec<String> = Group::ALL.iter().map(|g| t[g.key()].clone()).chain(["rec_all_kinds", "rec_any_size", "rec_any_time"].map(|k| t[k].clone())).collect();
            texts.push(t["rec_at_least"].replace("{0}", "100.0 MB"));
            texts.push(t["rec_last_days"].replace("{0}", "365"));
            for room in [300.0, 700.0, 1400.0] {
                sc_net::testing::draw((room, 200.0), &mut |ui| {
                    let (w, beside) = thirds(ui, &texts);
                    let all: Vec<&str> = texts.iter().map(String::as_str).collect();
                    let need = look::combo_width(ui, &all, 0.0);
                    assert!(need <= w && (!beside || w * 3.0 <= ui.available_width()), "{code} {room}: {need} in {w}");
                    assert!(need < ui.available_width(), "{code} {room}: cut");
                });
            }
        }
    }
}
