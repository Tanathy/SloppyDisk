//! The window: four steps, then the cloning itself and its report.

use crate::clone::{base, files, look, random, run, tied_to_sector, Done, Fail, Job, Look, Mode, Note, Place, Target};
use crate::device::{self, Info};
use crate::engine::{Phase, Step, Watch};
use crate::icons::{Icons, Kind};
use crate::plan::{layout, shrink, TooSmall};
use crate::table::{Table as Parts, ALIGN};
use crate::used::Fs;
use crate::vdisk::{self, Format, Why};
use crate::is_image;
use guirust::dialog::FileDialog;
use guirust::geom::{pos, vec2, Color, Rect};
use guirust::ui::{Column, RichText, ScrollArea, Table, TextEdit, Ui};
use sc_api::{fmt_size, look, tr, trf, Pane};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A disk or an image, and what was found on it; None: still being read.
#[derive(Clone)]
struct Found {
    place: Place,
    look: Option<Result<Look, String>>,
}

impl Found {
    fn look(&self) -> Option<&Look> {
        self.look.as_ref()?.as_ref().ok()
    }
    fn info(&self) -> Option<&Info> {
        match &self.place {
            Place::Disk(i) => Some(i),
            Place::Image(_) => None,
        }
    }
    fn name(&self) -> String {
        match &self.place {
            Place::Disk(i) if i.model.is_empty() => i.path.clone(),
            Place::Disk(i) => i.model.clone(),
            Place::Image(p) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        }
    }
    fn size(&self) -> u64 {
        self.info().map(|i| i.size).or(self.look().map(|l| l.size)).unwrap_or(0)
    }
    /// Where partition `n` is mounted.
    fn mounted(&self, n: usize) -> String {
        let Some(p) = self.look().and_then(|l| l.parts.get(n)) else { return String::new() };
        let at: Vec<&str> = self.info().into_iter().flat_map(|i| &i.vols).filter(|v| v.start == p.start && !v.at.is_empty()).map(|v| v.at.as_str()).collect();
        at.join(", ")
    }
    fn part_name(&self, n: usize) -> String {
        [trf("dcl_part", &[&(n + 1).to_string()]), self.mounted(n)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
    }
}

/// A disk of the list, or a partition on it.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Pick {
    disk: usize,
    part: Option<usize>,
}

/// A tile of the disks, or of what is on the open one.
struct Tile {
    pick: Pick,
    kind: Kind,
    title: String,
    lines: Vec<String>,
    /// Lighter: the open disk, the chosen part of it.
    on: bool,
    /// No target.
    dim: bool,
}

/// The least widths of a disk's tile and of one beneath it.
const DISK_TILE: f32 = 170.0;
const PART_TILE: f32 = 140.0;

struct Plan {
    table: Option<Parts>,
    /// What each partition gets, in the source's order.
    lens: Vec<u64>,
    /// Partitions of `table` that can take what is left over.
    growing: Vec<usize>,
}

struct Running {
    step: Mutex<Step>,
    phase: Mutex<Phase>,
    done: AtomicU64,
    total: AtomicU64,
    since: Mutex<Instant>,
    stop: AtomicBool,
    out: Mutex<Option<Result<Done, Fail>>>,
}

impl Watch for Running {
    fn step(&self, s: Step) {
        *lock(&self.step) = s;
        (sc_api::host().request_repaint)();
    }
    fn at(&self, phase: Phase, done: u64, total: u64) {
        if done == 0 || *lock(&self.phase) != phase {
            *lock(&self.phase) = phase;
            *lock(&self.since) = Instant::now();
        }
        self.done.store(done, Relaxed);
        self.total.store(total, Relaxed);
    }
    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }
}

impl Running {
    fn new() -> Running {
        Running { step: Mutex::new(Step::Prepare), phase: Mutex::new(Phase::Copy), done: AtomicU64::new(0), total: AtomicU64::new(0), since: Mutex::new(Instant::now()), stop: AtomicBool::new(false), out: Mutex::new(None) }
    }
}

/// The least sizes asked from the system: per partition of the source.
type Least = Arc<Mutex<Option<Result<Vec<(usize, u64)>, String>>>>;

pub struct View {
    found: Arc<Mutex<Vec<Found>>>,
    page: usize,
    from: Option<Pick>,
    to: Option<Pick>,
    /// The disk open on the target page while nothing on it is chosen.
    shown: Option<usize>,
    icons: Icons,
    /// 0: a disk or partition, 1: a new file.
    onto: usize,
    file: String,
    format: Format,
    dynamic: bool,
    raw: bool,
    verify: bool,
    grow: Option<usize>,
    tidy: bool,
    asking: Option<Least>,
    least: Vec<(usize, u64)>,
    msg: String,
    sure: bool,
    /// Identifier of a new disk with one partition of the source.
    id: [u8; 16],
    running: Option<Arc<Running>>,
}

impl Drop for View {
    fn drop(&mut self) {
        if let Some(r) = &self.running {
            r.stop.store(true, Relaxed);
        }
    }
}

fn read(p: &Place) -> Result<Look, String> {
    p.open().and_then(|mut d| look(&mut *d)).map_err(|e| said(&Fail::from(e)))
}

impl View {
    pub fn open(at: Option<&Path>, other: &Path) -> View {
        let mut v = View::new(Vec::new());
        v.file = other.join(format!("disk.{}", v.format.extension())).to_string_lossy().into_owned();
        let image = at.filter(|p| is_image(p));
        if let Some(p) = image {
            lock(&v.found).push(Found { place: Place::Image(p.into()), look: None });
            v.from = Some(Pick { disk: 0, part: None });
        }
        v.load(at.filter(|_| image.is_none()).map(Path::to_path_buf));
        v
    }

    fn new(found: Vec<Found>) -> View {
        View {
            found: Arc::new(Mutex::new(found)),
            page: 0,
            from: None,
            to: None,
            shown: None,
            icons: Icons::default(),
            onto: 0,
            file: String::new(),
            format: Format::Vhdx,
            dynamic: true,
            raw: false,
            verify: true,
            grow: None,
            tidy: false,
            asking: None,
            least: Vec::new(),
            msg: String::new(),
            sure: false,
            id: random(),
            running: None,
        }
    }

    /// Lists the disks again and reads what is on each, one after the other on a thread.
    fn load(&mut self, root: Option<PathBuf>) {
        let mut found: Vec<Found> = lock(&self.found).iter().filter(|f| f.info().is_none()).map(|f| Found { look: None, ..f.clone() }).collect();
        found.extend(device::list().into_iter().map(|i| Found { place: Place::Disk(i), look: None }));
        if let Some(r) = root {
            let at = r.to_string_lossy();
            let at = if at.len() > 1 { at.trim_end_matches(['\\', '/']) } else { &at };
            self.from = found.iter().position(|f| f.info().is_some_and(|i| i.vols.iter().any(|v| v.at.eq_ignore_ascii_case(at)))).map(|disk| Pick { disk, part: None });
        }
        // A list of its own: a reader of the one before does not write into it.
        self.found = Arc::new(Mutex::new(found));
        let found = self.found.clone();
        std::thread::spawn(move || {
            let n = lock(&found).len();
            for i in 0..n {
                let place = lock(&found)[i].place.clone();
                let l = read(&place);
                lock(&found)[i].look = Some(l);
                (sc_api::host().request_repaint)();
            }
        });
    }

    fn add_image(&mut self, p: PathBuf) {
        let place = Place::Image(p);
        let mut v = lock(&self.found);
        let disk = v.iter().position(|f| f.place == place).unwrap_or(v.len());
        if disk == v.len() {
            v.push(Found { look: Some(read(&place)), place });
        }
        drop(v);
        self.choose(Pick { disk, part: None });
    }

    fn choose(&mut self, p: Pick) {
        if self.from != Some(p) {
            (self.from, self.to, self.shown) = (Some(p), None, None);
            self.changed();
        }
    }

    /// What was worked out for another choice goes.
    fn changed(&mut self) {
        (self.grow, self.asking, self.sure) = (None, None, false);
        self.least.clear();
        self.msg.clear();
    }

    /// The source: (its disk, what is on it, the partition). The only partition of a disk
    /// without a table is the disk.
    fn source(&self) -> Option<(Found, Look, Option<usize>)> {
        let p = self.from?;
        let f = lock(&self.found).get(p.disk)?.clone();
        let l = f.look()?.clone();
        let part = p.part.filter(|_| l.table.is_some());
        Some((f, l, part))
    }

    /// Why this cannot be the target; empty: it can.
    fn refused(&self, f: &Found, p: Pick) -> &'static str {
        let (Some(i), Some((sf, sl, part))) = (f.info(), self.source()) else { return "dcl_no_image" };
        let own = sf.place == f.place;
        if i.read_only {
            return "dcl_read_only";
        }
        match p.part {
            None if own => "dcl_is_source",
            None if i.system => "dcl_system",
            None => "",
            Some(_) if part.is_none() && sl.table.is_some() => "dcl_whole_only",
            Some(n) if own && (part.is_none() || part == Some(n)) => "dcl_is_source",
            // Partitions without a drive there are the system's own.
            Some(n) if i.system && (f.mounted(n).is_empty() || on_system(&f.mounted(n))) => "dcl_system",
            Some(_) if f.look().is_none_or(|l| l.table.is_none()) => "dcl_whole_only",
            _ => "",
        }
    }

    fn allowed(&self, p: Pick) -> bool {
        let f = lock(&self.found).get(p.disk).cloned();
        f.is_some_and(|f| self.refused(&f, p).is_empty())
    }

    /// (size, sector, physical sector) of the target.
    fn room(&self) -> Option<(u64, u32, u32)> {
        let (_, l, part) = self.source()?;
        if self.onto == 1 {
            let size = part.map_or(l.size, |n| (l.parts[n].len + 2 * ALIGN).next_multiple_of(ALIGN));
            return Some((size, l.sector, l.physical));
        }
        let p = self.to?;
        let v = lock(&self.found);
        let f = v.get(p.disk)?;
        let i = f.info()?;
        Some((p.part.map_or(Some(i.size), |n| f.look()?.parts.get(n).map(|p| p.len))?, i.sector, i.physical))
    }

    /// Whether the target has heads to move; None: it does not say, or is a file.
    fn spins(&self) -> Option<bool> {
        let p = self.to.filter(|_| self.onto == 0)?;
        lock(&self.found).get(p.disk)?.info()?.spins
    }

    /// Whether the files can be put in one piece each on the target, and it is of use there.
    fn tidies(&self) -> bool {
        let Some((_, l, part)) = self.source() else { return false };
        self.onto == 0 && !self.raw && self.spins() != Some(false) && l.parts.iter().enumerate().any(|(n, p)| part.is_none_or(|q| q == n) && p.fs.is_some_and(device::tidies))
    }

    fn in_part(&self) -> bool {
        self.onto == 0 && self.to.is_some_and(|p| p.part.is_some())
    }

    /// The target laid out as it is chosen now; Err: so many bytes are missing.
    fn plan(&self) -> Option<Result<Plan, TooSmall>> {
        let (_, l, part) = self.source()?;
        let (size, sector, physical) = self.room()?;
        let which: Vec<usize> = part.map_or((0..l.parts.len()).collect(), |n| vec![n]);
        let least: Vec<u64> = which.iter().map(|n| self.least.iter().find(|x| x.0 == *n).map_or(l.parts[*n].needs, |x| x.1.next_multiple_of(ALIGN).min(l.parts[*n].needs))).collect();
        let base = base(&l, part, self.id).filter(|_| !self.in_part());
        let Some(t) = base else {
            let (len, least) = (l.parts[which[0]].len, least[0]);
            return Some(if least > size { Err(TooSmall(least - size)) } else { Ok(Plan { table: None, lens: vec![if len > size { size.min(size / ALIGN * ALIGN).max(least) } else { len }], growing: Vec::new() }) });
        };
        let go = || {
            let lens = shrink(&t, &least, size, sector, physical)?;
            let plain = layout(&t, &lens, size, sector, physical, None)?;
            let end = plain.room(size, sector).1;
            let left = end.saturating_sub(plain.parts.last().map_or(0, |p| p.end()));
            let growing: Vec<usize> = if self.onto == 1 || left < ALIGN { Vec::new() } else { (0..which.len()).filter(|i| lens[*i] >= l.parts[which[*i]].len && l.parts[which[*i]].fs.is_some_and(|fs| device::resizes(fs).1)).collect() };
            let grow = self.grow.filter(|g| growing.contains(g));
            Ok(Plan { table: Some(layout(&t, &lens, size, sector, physical, grow)?), lens, growing })
        };
        Some(go())
    }

    /// Partitions of the source the system makes smaller first: (partition, bytes).
    fn shrinks(&self, p: &Plan) -> Vec<(usize, u64)> {
        let Some((_, l, part)) = self.source() else { return Vec::new() };
        p.lens.iter().enumerate().map(|(i, len)| (part.unwrap_or(i), *len)).filter(|(n, len)| *len < l.parts[*n].needs).collect()
    }

    fn job(&self) -> Option<Job> {
        let (f, seen, part) = self.source()?;
        let plan = self.plan()?.ok()?;
        let to = if self.onto == 1 {
            let (size, sector, _) = self.room()?;
            Target::File { path: self.file.trim().into(), format: self.format, dynamic: self.dynamic, size, sector }
        } else {
            let p = self.to?;
            let v = lock(&self.found);
            let i = v.get(p.disk)?.info()?.clone();
            match p.part {
                None => Target::Disk(i),
                Some(n) => Target::Part(i, v[p.disk].look()?.parts.get(n)?.start),
            }
        };
        let grow = self.grow.filter(|g| plan.growing.contains(g));
        Some(Job { from: f.place, seen, part: part.or(self.in_part().then_some(0)), to, shrink: self.shrinks(&plan), table: plan.table, grow, tidy: self.tidy && self.tidies(), mode: Mode { raw: self.raw, verify: self.verify } })
    }

    fn file_fault(&self) -> Option<String> {
        let (f, l, _) = self.source()?;
        let (size, ..) = self.room()?;
        let p = Path::new(self.file.trim());
        if !p.is_absolute() || p.file_name().is_none() || !p.parent().is_some_and(Path::is_dir) {
            return Some(tr("dcl_no_folder").into());
        }
        if f.place == Place::Image(p.into()) {
            return Some(tr("dcl_is_source").into());
        }
        if !self.format.supports_sector(l.sector) || size > self.format.max_size(self.dynamic) {
            return Some(trf("dcl_format_size", &[self.format.name()]));
        }
        None
    }

    /// Whether the page shown is filled in.
    fn ready(&self) -> bool {
        match self.page {
            0 => self.source().is_some_and(|s| !s.1.parts.is_empty()),
            1 if self.onto == 1 => self.file_fault().is_none(),
            1 => self.to.is_some_and(|p| self.allowed(p)),
            2 => self.plan().is_some_and(|p| p.is_ok()),
            _ => self.sure,
        }
    }

    fn ask_least(&mut self) {
        let Some((Found { place: Place::Disk(i), .. }, l, part)) = self.source() else { return };
        let out: Least = Arc::default();
        self.asking = Some(out.clone());
        std::thread::spawn(move || {
            let which = l.parts.iter().enumerate().filter(|(n, _)| part.is_none_or(|p| p == *n)).filter_map(|(n, p)| Some((n, p.start, p.fs.filter(|fs| device::resizes(*fs).0)?)));
            let r = which.map(|(n, start, fs)| device::least(&i, start, fs).map(|b| (n, b))).collect::<io::Result<Vec<_>>>();
            *lock(&out) = Some(r.map_err(|e| said(&Fail::from(e))));
            (sc_api::host().request_repaint)();
        });
    }

    fn poll(&mut self) {
        let Some(r) = self.asking.as_ref().and_then(|a| lock(a).take()) else { return };
        self.asking = None;
        match r {
            Ok(v) => {
                self.least = v;
                if matches!(self.plan(), Some(Err(_))) {
                    self.msg = tr("dcl_never_fits").into();
                }
            }
            Err(e) => self.msg = e,
        }
    }

    fn start(&mut self) {
        let Some(job) = self.job() else { return };
        let r = Arc::new(Running::new());
        self.running = Some(r.clone());
        std::thread::spawn(move || {
            // Said to go, together with everything on the target.
            let old = match &job.to {
                Target::File { path, format, dynamic, .. } => files(path, *format, *dynamic),
                _ => Vec::new(),
            };
            let gone = old.iter().filter(|p| p.exists()).try_for_each(std::fs::remove_file);
            let out = gone.map_err(Fail::Io).and_then(|()| run(&job, &*r));
            *lock(&r.out) = Some(out);
            (sc_api::host().request_repaint)();
        });
    }

    fn working(&self) -> bool {
        self.running.as_ref().is_some_and(|r| lock(&r.out).is_none())
    }

    /// The disks as tiles, and beneath them what is on the open one: all of it, then its
    /// partitions; `target`: with what speaks against each. Returns the one clicked, and
    /// whether it is one of those beneath.
    fn disks(&self, ui: &mut Ui, target: bool) -> Option<(Pick, bool)> {
        let found = lock(&self.found).clone();
        let now = if target { self.to } else { self.from };
        let open = now.map(|p| p.disk).or(self.shown.filter(|_| target));
        // All of a disk with a table goes onto no partition.
        let parts = !target || self.source().is_some_and(|(_, l, part)| part.is_some() || l.table.is_none());
        let inside = |disk: usize| {
            let n = found[disk].look().filter(|l| l.table.is_some() && parts).map_or(0, |l| l.parts.len());
            std::iter::once(None).chain((0..n).map(Some)).map(move |part| Pick { disk, part })
        };
        let why = |p: Pick| if target { self.refused(&found[p.disk], p) } else { "" };
        let sizes = |used: Option<u64>, all: u64| used.map_or(fmt_size(all), |u| format!("{} / {}", fmt_size(u), fmt_size(all)));
        let words = |v: Vec<String>| v.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>();

        let above: Vec<Tile> = found
            .iter()
            .enumerate()
            .filter(|(_, f)| !target || f.info().is_some())
            .map(|(disk, f)| {
                let pick = Pick { disk, part: None };
                let dim = inside(disk).all(|p| !why(p).is_empty());
                let state = match &f.look {
                    None => tr("dcl_reading").to_string(),
                    Some(Err(e)) => e.clone(),
                    Some(Ok(_)) if dim => tr(why(pick)).into(),
                    Some(Ok(_)) => String::new(),
                };
                let lines = words(vec![format!("{} · {}", f.info().map_or(tr("dcl_image"), |i| i.bus), fmt_size(f.size())), state]);
                Tile { pick, kind: Kind::of(f.info()), title: f.name(), lines, on: open == Some(disk), dim }
            })
            .collect();
        let n = ((ui.available_width() / DISK_TILE) as usize).clamp(1, 6);
        let mut clicked = ui.vertical(|ui| look::tile_grid(ui, &above, n, |t| t.on, |ui, t| self.tile(ui, t, 32.0))).map(|i| (above[i].pick, false));

        let Some((f, l)) = open.and_then(|d| Some((found.get(d)?, found.get(d)?.look()?))) else { return clicked };
        let beneath: Vec<Tile> = inside(open.unwrap_or(0))
            .map(|pick| {
                let no = why(pick);
                let (kind, title, q) = match pick.part {
                    Some(n) => (Kind::Part, f.part_name(n), Some(&l.parts[n])),
                    None => (Kind::of(f.info()), tr("dcl_whole").to_string(), l.parts.first().filter(|_| l.table.is_none())),
                };
                let fs = q.and_then(|q| q.fs).map(Fs::name).unwrap_or_default();
                let lines = words(vec![fs.into(), sizes(q.and_then(|q| q.used), q.map_or(f.size(), |q| q.len)), tr(no).into()]);
                Tile { pick, kind, title, lines, on: now == Some(pick), dim: !no.is_empty() }
            })
            .collect();
        ui.add_space(look::GAP);
        let serial = f.info().map(|i| i.serial.clone()).unwrap_or_default();
        ui.label_dim(words(vec![f.name(), serial]).join(" · "));
        let all: Vec<(u64, u64)> = l.parts.iter().map(|p| (p.start, p.len)).collect();
        bar(ui, l.size, l.size, &all, now.filter(|p| open == Some(p.disk)).and_then(|p| p.part).filter(|_| l.table.is_some()));
        let n = ((ui.available_width() / PART_TILE) as usize).clamp(1, 6);
        if let Some(i) = ui.vertical(|ui| look::tile_grid(ui, &beneath, n, |t| t.on, |ui, t| self.tile(ui, t, 20.0))) {
            clicked = Some((beneath[i].pick, true));
        }
        clicked
    }

    fn tile(&self, ui: &mut Ui, t: &Tile, icon: f32) {
        let pal = sc_api::palette();
        let c = if t.dim { pal.text_dim } else { pal.text };
        let r = ui.allocate(vec2(icon, icon));
        ui.painter().image_tinted(r, &self.icons.get(t.kind, (icon * ui.scale()).round() as u32), c);
        ui.label(RichText::new(t.title.as_str()).medium().color(c));
        for l in &t.lines {
            ui.label(RichText::new(l.as_str()).color(pal.text_dim));
        }
    }

    /// All of a disk or one partition of it, in words.
    fn what(&self, p: Pick) -> String {
        let v = lock(&self.found);
        let Some(f) = v.get(p.disk) else { return String::new() };
        let part = p.part.filter(|_| f.look().is_some_and(|l| l.table.is_some()));
        let size = part.and_then(|n| f.look()?.parts.get(n)).map_or(f.size(), |q| q.len);
        format!("{} · {} · {}", part.map_or(tr("dcl_whole").to_string(), |n| f.part_name(n)), f.name(), fmt_size(size))
    }

    fn source_page(&mut self, ui: &mut Ui) {
        let (add, again) = look::heading(ui, tr("dcl_source"), |ui| {
            let again = ui.button(tr("dcl_refresh")).clicked;
            (ui.button(tr("dcl_add_image")).clicked, again)
        });
        if let Some((p, beneath)) = self.disks(ui, false) {
            // The tile of the open disk leaves what is chosen on it.
            if beneath || self.from.map(|f| f.disk) != Some(p.disk) {
                self.choose(p);
            }
        }
        if let Some(p) = self.from {
            ui.label(self.what(p));
        }
        // What was read of the chosen one, if it could not be.
        let fault = self.from.and_then(|p| lock(&self.found).get(p.disk).and_then(|f| f.look.clone()?.err()));
        if let Some(e) = fault {
            ui.label_wrapped(&e);
        }
        if add {
            let exts: Vec<&str> = Format::ALL.iter().map(|f| f.extension()).collect();
            if let Some(p) = FileDialog::new().filter(tr("dcl_image"), &exts).pick_file() {
                self.add_image(p);
            }
        }
        if again {
            (self.from, self.to, self.shown) = (None, None, None);
            self.changed();
            self.load(None);
        }
    }

    fn target_page(&mut self, ui: &mut Ui) {
        ui.add_space(look::GAP);
        if look::sub_tabs(ui, "dcl_onto", &mut self.onto, &[tr("dcl_onto_disk"), tr("dcl_onto_file")]) {
            self.changed();
        }
        let from = self.from.map(|p| self.what(p)).unwrap_or_default();
        if self.onto == 0 {
            // No card follows the tabs here: the tiles stand apart from them.
            ui.add_space(look::GAP);
            if let Some((p, beneath)) = self.disks(ui, true) {
                let other = self.to.map_or(self.shown, |t| Some(t.disk)) != Some(p.disk);
                let fine = Some(p).filter(|p| self.allowed(*p));
                // Another disk is opened even if all of it is no target; what cannot be one is not chosen.
                if (beneath && fine.is_some() || !beneath && other) && fine != self.to {
                    self.to = fine;
                    self.tidy = self.spins() == Some(true);
                    self.changed();
                }
                if other {
                    self.shown = Some(p.disk);
                }
            }
            ui.label(format!("{from} → {}", self.to.map(|p| self.what(p)).unwrap_or_default()).trim_end());
            return;
        }
        let before = (self.format, self.dynamic, self.file.clone());
        look::card(ui, |ui| {
            look::row(ui, tr("dcl_file"), |ui| {
                ui.right_to_left(|ui| {
                    if ui.button(tr("dcl_browse")).clicked {
                        let p = Path::new(self.file.trim());
                        let mut d = FileDialog::new().filter(self.format.name(), &[self.format.extension()]).file_name(&p.file_name().unwrap_or_default().to_string_lossy());
                        if let Some(dir) = p.parent().filter(|d| d.is_dir()) {
                            d = d.directory(dir);
                        }
                        if let Some(p) = d.save_file() {
                            self.file = p.to_string_lossy().into_owned();
                        }
                    }
                    let w = ui.available_width();
                    TextEdit::new(&mut self.file).width(w).show(ui);
                });
            });
            look::row(ui, tr("dcl_format"), |ui| {
                ui.horizontal(|ui| Format::ALL.iter().for_each(|f| _ = ui.radio_value(&mut self.format, *f, f.name())));
            });
            look::row(ui, tr("dcl_kind"), |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.dynamic, true, tr("dcl_dynamic"));
                    ui.radio_value(&mut self.dynamic, false, tr("dcl_fixed"));
                });
            });
        });
        if before.0 != self.format {
            self.file = Path::new(self.file.trim()).with_extension(self.format.extension()).to_string_lossy().into_owned();
        }
        if before != (self.format, self.dynamic, self.file.clone()) {
            self.changed();
        }
        match self.file_fault() {
            Some(e) => ui.label_wrapped(&e),
            None => _ = ui.label(format!("{from} → {}", self.file.trim())),
        }
    }

    fn layout_page(&mut self, ui: &mut Ui) {
        let (Some((f, l, part)), Some(plan), Some((size, ..))) = (self.source(), self.plan(), self.room()) else { return };
        look::section(ui, tr("dcl_copy"), |ui| {
            look::row(ui, tr("dcl_what"), |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.raw, false, tr("dcl_used_only"));
                    ui.radio_value(&mut self.raw, true, tr("dcl_all"));
                });
            });
            look::row(ui, tr("dcl_verify"), |ui| ui.checkbox(&mut self.verify, tr("dcl_verify_v")));
            if self.tidies() {
                look::row(ui, tr("dcl_files"), |ui| ui.checkbox(&mut self.tidy, tr("dcl_tidy")));
            }
            let Ok(p) = &plan else { return };
            if p.growing.is_empty() {
                return;
            }
            let name = |g: usize| f.part_name(part.unwrap_or(g));
            look::row(ui, tr("dcl_left"), |ui| {
                let w = ui.available_width().min(320.0);
                let now = self.grow.filter(|g| p.growing.contains(g)).map_or(tr("dcl_left_free").to_string(), name);
                ui.combo_box("dcl_grow", &now, w, |ui| {
                    ui.selectable_value(&mut self.grow, None, tr("dcl_left_free"));
                    for g in &p.growing {
                        ui.selectable_value(&mut self.grow, Some(*g), name(*g));
                    }
                });
            });
        });
        let old: Vec<(u64, u64)> = l.parts.iter().map(|p| (p.start, p.len)).collect();
        match &plan {
            Ok(p) => {
                let new: Vec<(u64, u64)> = p.table.as_ref().map_or(vec![(0, p.lens[0])], |t| t.parts.iter().map(|p| (p.start, p.len)).collect());
                look::section(ui, tr("dcl_layout"), |ui| {
                    // Both on one scale, so that a larger target looks larger.
                    let most = l.size.max(size);
                    look::row(ui, tr("dcl_source"), |ui| bar(ui, most, l.size, &old, part));
                    look::row(ui, tr("dcl_target"), |ui| bar(ui, most, size, &new, None));
                });
                ui.add_space(look::GAP);
                look::card_m(ui, 0.0, |ui| {
                    let cols = [Column::new(tr("dcl_partition"), 150.0).fill(1.0).min(130.0), Column::new(tr("dcl_fs"), 90.0), Column::new(tr("dcl_start"), 90.0).right(), Column::new(tr("dcl_size_old"), 110.0).right(), Column::new(tr("dcl_size_new"), 110.0).right()];
                    let cols = cols.map(Column::fixed_order);
                    table_box(ui, "dcl_new", new.len().clamp(1, 10), |ui| {
                        Table::new("dcl_new", &cols).inset(look::INSET).show(ui, new.len(), |_| false, |i| {
                            let n = part.unwrap_or(i);
                            vec![f.part_name(n).into(), l.parts[n].fs.map(Fs::name).unwrap_or_default().into(), fmt_size(new[i].0).into(), fmt_size(l.parts[n].len).into(), fmt_size(new[i].1).into()]
                        });
                    });
                });
            }
            Err(TooSmall(missing)) => {
                let able = f.info().is_some() && self.least.is_empty() && l.parts.iter().enumerate().any(|(n, p)| part.is_none_or(|q| q == n) && p.fs.is_some_and(|fs| device::resizes(fs).0));
                let mut ask = false;
                look::section(ui, tr("dcl_layout"), |ui| {
                    look::full(ui, |ui| look::value(ui, &trf("dcl_missing", &[&fmt_size(*missing)])));
                    if self.asking.is_some() {
                        look::full(ui, |ui| look::value(ui, tr("dcl_reading")));
                    } else if able {
                        look::full(ui, |ui| ask = ui.button(tr("dcl_shrink")).clicked);
                    }
                });
                if ask {
                    self.ask_least();
                }
            }
        }
        if !self.msg.is_empty() {
            ui.label_wrapped(&self.msg);
        }
    }

    /// What is on the target and goes.
    fn erased(&self) -> String {
        if self.onto == 1 {
            let old = files(Path::new(self.file.trim()), self.format, self.dynamic);
            return old.iter().filter(|p| p.exists()).map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n");
        }
        let Some(p) = self.to else { return String::new() };
        let v = lock(&self.found);
        let Some(f) = v.get(p.disk) else { return String::new() };
        let Some(l) = f.look() else { return tr("dcl_everything").into() };
        let line = |n: usize| {
            let q = &l.parts[n];
            let used = q.used.map(|u| trf("dcl_in_use", &[&fmt_size(u)])).unwrap_or_default();
            [f.part_name(n), q.fs.map(Fs::name).unwrap_or_default().into(), fmt_size(q.len), used].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ")
        };
        match p.part {
            Some(n) => line(n),
            None if l.table.is_none() && l.parts[0].fs.is_none() => tr("dcl_everything").into(),
            None => (0..l.parts.len()).map(line).collect::<Vec<_>>().join("\n"),
        }
    }

    fn warnings(&self, job: &Job) -> Vec<String> {
        let parts = job.part.map_or(&job.seen.parts[..], |n| &job.seen.parts[n..=n]);
        let mut v: Vec<String> = Vec::new();
        for &(n, len) in &job.shrink {
            v.push(trf("dcl_w_shrink", &[&(n + 1).to_string(), &fmt_size(job.seen.parts[n].len), &fmt_size(len)]));
        }
        if self.room().is_some_and(|r| r.1 != job.seen.sector) {
            let mut fs: Vec<&str> = parts.iter().filter_map(|p| p.fs).filter(|fs| tied_to_sector(*fs)).map(Fs::name).collect();
            fs.dedup();
            if !fs.is_empty() {
                v.push(trf("dcl_w_sector", &[&fs.join(", ")]));
            }
        }
        let held: Vec<String> = self.source().map(|(f, _, part)| (0..job.seen.parts.len()).filter(|n| part.is_none_or(|p| p == *n)).map(|n| f.mounted(n)).filter(|m| !m.is_empty()).collect()).unwrap_or_default();
        if !held.is_empty() {
            v.push(trf("dcl_w_held", &[&held.join(", ")]));
        }
        if job.part.is_some() && matches!(job.to, Target::Disk(_)) {
            v.push(tr("dcl_w_boot").into());
        }
        v
    }

    fn summary_page(&mut self, ui: &mut Ui) {
        let Some(job) = self.job() else { return };
        let facts = |ui: &mut Ui, f: &Found, part: Option<usize>| {
            look::row(ui, tr("dcl_disk"), |ui| look::value(ui, &f.name()));
            if let Some(n) = part {
                look::row(ui, tr("dcl_partition"), |ui| look::value(ui, &f.part_name(n)));
            }
            match &f.place {
                Place::Disk(i) => {
                    if !i.serial.is_empty() {
                        look::row(ui, tr("dcl_serial"), |ui| look::value(ui, &i.serial));
                    }
                    look::row(ui, tr("dcl_path"), |ui| look::value(ui, &i.path));
                    look::row(ui, tr("dcl_bus"), |ui| look::value(ui, i.bus));
                    look::row(ui, tr("dcl_sector"), |ui| look::value(ui, &format!("{} / {}", i.sector, i.physical)));
                }
                Place::Image(p) => look::row(ui, tr("dcl_path"), |ui| look::value(ui, &p.to_string_lossy())),
            }
            let size = part.and_then(|n| f.look()?.parts.get(n)).map_or(f.size(), |p| p.len);
            look::row(ui, tr("dcl_size"), |ui| look::value(ui, &fmt_size(size)));
        };
        let from = self.source().map(|s| (s.0, s.2));
        let to = self.to.filter(|_| self.onto == 0).and_then(|p| Some((lock(&self.found).get(p.disk)?.clone(), p.part)));
        look::sections(ui, &[tr("dcl_source"), tr("dcl_target")], |ui, i| match (i, &from, &to) {
            (0, Some((f, part)), _) | (1, _, Some((f, part))) => facts(ui, f, *part),
            (1, ..) => {
                look::row(ui, tr("dcl_file"), |ui| look::value(ui, self.file.trim()));
                look::row(ui, tr("dcl_format"), |ui| look::value(ui, &format!("{}, {}", self.format.name(), tr(if self.dynamic { "dcl_dynamic" } else { "dcl_fixed" }))));
                look::row(ui, tr("dcl_size"), |ui| look::value(ui, &fmt_size(self.room().map_or(0, |r| r.0))));
            }
            _ => {}
        });
        let warn = self.warnings(&job);
        if !warn.is_empty() {
            look::section(ui, tr("dcl_warnings"), |ui| warn.iter().for_each(|w| look::full(ui, |ui| look::value(ui, w))));
        }
        let erased = self.erased();
        look::section(ui, tr("dcl_erased"), |ui| {
            for l in if erased.is_empty() { tr("dcl_nothing") } else { &erased }.lines() {
                look::full(ui, |ui| look::value(ui, l));
            }
            look::line(ui, |ui| ui.checkbox(&mut self.sure, tr(if erased.is_empty() { "dcl_sure_new" } else { "dcl_sure" })));
        });
    }

    fn run_page(&mut self, ui: &mut Ui, r: &Running) {
        let (step, phase) = (*lock(&r.step), *lock(&r.phase));
        let (done, total) = (r.done.load(Relaxed), r.total.load(Relaxed));
        let text = match (step, phase) {
            (Step::Shrink, _) => "dcl_s_shrink",
            (Step::Prepare, _) => "dcl_s_prepare",
            (Step::Copy, Phase::Copy) => "dcl_s_copy",
            (Step::Copy, Phase::Verify) => "dcl_s_verify",
            (Step::Finish, _) => "dcl_s_finish",
            (Step::Tidy, _) => "dcl_s_tidy",
        };
        look::section(ui, tr(text), |ui| {
            if step == Step::Copy {
                let secs = lock(&r.since).elapsed().as_secs_f64();
                look::full(ui, |ui| ui.progress_bar(if total > 0 { done as f32 / total as f32 } else { 0.0 }, None));
                look::row(ui, tr("dcl_done_bytes"), |ui| look::value(ui, &format!("{} / {}", fmt_size(done), fmt_size(total))));
                if secs > 1.0 {
                    look::row(ui, tr("dcl_speed"), |ui| look::value(ui, &format!("{}/s", fmt_size((done as f64 / secs) as u64))));
                }
            }
            if r.stopped() {
                look::full(ui, |ui| look::value(ui, tr("dcl_stopping")));
            }
        });
    }

    fn report_page(&self, ui: &mut Ui, out: &Result<Done, Fail>) {
        let d = match out {
            Ok(d) => d,
            Err(e) => {
                look::section(ui, tr(if matches!(e, Fail::Stopped) { "dcl_r_stopped" } else { "dcl_r_failed" }), |ui| {
                    if !matches!(e, Fail::Stopped) {
                        look::full(ui, |ui| look::value(ui, &said(e)));
                    }
                    look::full(ui, |ui| look::value(ui, tr("dcl_r_useless")));
                });
                return;
            }
        };
        let (r, sum) = (&d.report, |v: &[std::ops::Range<u64>]| v.iter().map(|r| r.end - r.start).sum::<u64>());
        look::section(ui, tr(if r.whole() { "dcl_r_whole" } else { "dcl_r_partial" }), |ui| {
            look::row(ui, tr("dcl_copied"), |ui| look::value(ui, &fmt_size(r.copied)));
            look::row(ui, tr("dcl_verify"), |ui| look::value(ui, tr(if !r.verified { "dcl_r_unverified" } else if r.differs.is_empty() { "dcl_r_same" } else { "dcl_r_differs" })));
            if !r.unread.is_empty() {
                look::row(ui, tr("dcl_unread_n"), |ui| look::value(ui, &fmt_size(sum(&r.unread))));
            }
            for n in &d.notes {
                let s = match n {
                    Note::Grow(e) => trf("dcl_n_grow", &[e]),
                    Note::Tidy(e) if e.is_empty() => tr("dcl_n_tidy_stopped").into(),
                    Note::Tidy(e) => trf("dcl_n_tidy", &[e]),
                    Note::Offline => tr("dcl_n_offline").into(),
                    Note::Twins => tr("dcl_n_twins").into(),
                };
                look::full(ui, |ui| look::value(ui, &s));
            }
        });
        let bad: Vec<(&str, &std::ops::Range<u64>)> = r.unread.iter().map(|x| ("dcl_unread", x)).chain(r.differs.iter().map(|x| ("dcl_differs", x))).collect();
        if bad.is_empty() {
            return;
        }
        let sector = self.source().map_or(512, |s| s.1.sector as u64);
        look::heading(ui, tr("dcl_places"), |_| {});
        look::card_m(ui, 0.0, |ui| {
            let fault_w = look::column_width(ui, &[tr("dcl_unread"), tr("dcl_differs")], 190.0);
            let cols = [Column::new(tr("dcl_fault"), fault_w).fill(1.0).min(fault_w), Column::new(tr("dcl_partition"), 150.0), Column::new(tr("dcl_first_sector"), 130.0).right(), Column::new(tr("dcl_sectors"), 100.0).right()];
            let cols = cols.map(Column::fixed_order);
            let parts = self.source().map(|s| (s.0, s.1.parts));
            table_box(ui, "dcl_bad", bad.len().clamp(1, 12), |ui| {
                Table::new("dcl_bad", &cols).inset(look::INSET).show(ui, bad.len(), |_| false, |i| {
                    let (what, x) = bad[i];
                    // Unread ones are places on the source, the others on the target.
                    let part = parts.as_ref().filter(|_| what == "dcl_unread").and_then(|(f, p)| Some(f.part_name(p.iter().position(|p| (p.start..p.start + p.len).contains(&x.start))?))).unwrap_or_default();
                    vec![tr(what).into(), part.into(), sc_api::grouped(x.start / sector).into(), sc_api::grouped((x.end - x.start) / sector).into()]
                });
            });
        });
    }
}

/// Room for `rows` rows of a table, its heading and a bar for scrolling sideways.
fn table_box(ui: &mut Ui, salt: &str, rows: usize, f: impl FnOnce(&mut Ui)) {
    let st = ui.style().clone();
    let r = ui.allocate(vec2(ui.available_width(), (rows + 1) as f32 * st.table_row_height + st.scrollbar_width * 2.0 + 8.0));
    ui.scope_at(r, salt, f);
}

/// The volume of the running system.
fn on_system(at: &str) -> bool {
    let home = std::env::var("SystemDrive").unwrap_or("/".into());
    at.split(", ").any(|a| a.eq_ignore_ascii_case(&home) || a.starts_with("/boot") || a == "/usr")
}

fn said(e: &Fail) -> String {
    match e {
        Fail::Stopped => tr("dcl_r_stopped").into(),
        Fail::Busy(v) => trf("dcl_e_busy", &[v]),
        Fail::Changed => tr("dcl_e_changed").into(),
        Fail::Gone => tr("dcl_e_gone").into(),
        Fail::Admin => tr("dcl_e_admin").into(),
        Fail::Shrink(n) => trf("dcl_e_shrink", &[&(n + 1).to_string()]),
        Fail::Io(e) => match vdisk::why(e) {
            Some(Why::Unknown) => tr("dcl_v_unknown").into(),
            Some(Why::Parent) => tr("dcl_v_parent").into(),
            Some(Why::Variant) => tr("dcl_v_variant").into(),
            Some(Why::Damaged) => tr("dcl_v_damaged").into(),
            Some(Why::Outside) => tr("dcl_v_outside").into(),
            Some(Why::Suspended) => tr("dcl_v_suspended").into(),
            Some(Why::Size) => tr("dcl_v_size").into(),
            Some(Why::ReadOnly) => tr("dcl_read_only").into(),
            None => e.to_string(),
        },
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::rgb(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b))
}

/// A disk of `size` bytes where `most` fill the width: its partitions where they lie, `sel` lighter.
fn bar(ui: &mut Ui, most: u64, size: u64, parts: &[(u64, u64)], sel: Option<usize>) {
    let c = sc_api::palette();
    let h = ui.style().row_height;
    let r = ui.allocate(vec2(ui.available_width(), h));
    let x = |at: u64| r.left() + (at as f64 / most.max(1) as f64 * r.width() as f64) as f32;
    let p = ui.painter();
    p.rect(Rect::from_min_max(r.min, pos(x(size), r.bottom())), 2.0, mix(c.button, c.text, 0.08));
    for (i, (start, len)) in parts.iter().enumerate() {
        let fill = mix(c.button, c.text, if sel.is_none_or(|s| s == i) { 0.45 } else { 0.22 });
        let (x0, x1) = (x(*start), x(start + len));
        p.rect(Rect::from_min_max(pos(x0, r.top()), pos((x1 - 1.0).max(x0 + 1.0), r.bottom())), 0.0, fill);
    }
}

impl Pane for View {
    fn title(&self) -> String {
        tr("dcl_name").into()
    }

    fn busy(&self) -> bool {
        self.working()
    }

    fn ui(&mut self, ui: &mut Ui) {
        self.poll();
        if self.working() {
            ui.repaint_handle().request_after(Duration::from_millis(250));
        }
        let below = look::footer_height(ui);
        let area = ui.available_rect();
        let page = Rect::from_min_max(area.min, pos(area.right(), area.bottom() - below));
        let running = self.running.clone();
        ui.scope_at(page, "dcl_page", |ui| {
            ScrollArea::vertical().id(&format!("dcl{}", self.page)).show(ui, |ui| {
                if let Some(r) = &running {
                    match &*lock(&r.out) {
                        None => self.run_page(ui, r),
                        Some(out) => self.report_page(ui, out),
                    }
                    return;
                }
                let mut to = self.page;
                // Back to any step; forward only step by step.
                if look::tabs(ui, "dcl_steps", &mut to, &[tr("dcl_source"), tr("dcl_target"), tr("dcl_layout"), tr("dcl_summary")]) && to < self.page {
                    (self.page, self.sure) = (to, false);
                }
                match self.page {
                    0 => self.source_page(ui),
                    1 => self.target_page(ui),
                    2 => self.layout_page(ui),
                    _ => self.summary_page(ui),
                }
            });
        });
        let foot = Rect::from_min_max(pos(area.left(), area.bottom() - below), area.max);
        ui.scope_at(foot, "dcl_foot", |ui| {
            let gap = ui.style().spacing.y;
            ui.add_space(gap);
            if let Some(r) = &running {
                if self.working() {
                    if look::buttons(ui, &[(tr("dcl_stop"), !r.stopped())]).is_some() {
                        r.stop.store(true, Relaxed);
                    }
                } else if look::buttons(ui, &[(tr("dcl_again"), true)]).is_some() {
                    (self.running, self.page, self.from, self.to, self.shown) = (None, 0, None, None, None);
                    self.changed();
                    self.load(None);
                }
                return;
            }
            let next = tr(if self.page == 3 { "dcl_begin" } else { "dcl_next" });
            match look::buttons(ui, &[(next, self.ready()), (tr("dcl_back"), self.page > 0)]) {
                Some(0) if self.page == 3 => self.start(),
                Some(0) => self.page += 1,
                Some(_) => (self.page, self.sure) = (self.page - 1, false),
                None => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clone::Piece;
    use crate::device::Vol;
    use crate::engine::Report;
    use crate::table::tests::gpt_table;
    use guirust::testing::Harness;

    const GB: u64 = 1 << 30;

    struct A(View);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(8.0, |ui| self.0.ui(ui));
        }
    }

    fn disk(n: usize, model: &str, size: u64, system: bool, parts: &[(u64, u64, Option<Fs>, &str)]) -> Found {
        let places: Vec<(u64, u64)> = parts.iter().map(|p| (p.0, p.1)).collect();
        let vols = parts.iter().filter(|p| !p.3.is_empty()).map(|p| Vol { start: p.0, len: p.1, at: p.3.into() }).collect();
        let info = Info { path: format!(r"\\.\PhysicalDrive{n}"), model: model.into(), serial: format!("S4EV-00{n}"), bus: "SATA", size, sector: 512, physical: 4096, spins: Some(n == 2), read_only: false, system, vols };
        let mut look = Look { size, sector: 512, physical: 4096, table: None, parts: vec![Piece { start: 0, len: size, fs: None, used: None, needs: size }] };
        if !parts.is_empty() {
            look.table = Some(gpt_table(&places));
            look.parts = parts.iter().map(|p| Piece { start: p.0, len: p.1, fs: p.2, used: p.2.map(|_| p.1 / 3), needs: p.1 }).collect();
        }
        Found { place: Place::Disk(info), look: Some(Ok(look)) }
    }

    fn view() -> View {
        let home = std::env::var("SystemDrive").unwrap_or("/".into());
        View::new(vec![
            disk(0, "Alpha 1TB", 1000 * GB, true, &[(ALIGN, GB, Some(Fs::Fat), ""), (2 * GB, 900 * GB, Some(Fs::Ntfs), &home)]),
            disk(1, "Beta 500GB", 500 * GB, false, &[(ALIGN, GB, Some(Fs::Fat), ""), (2 * GB, 490 * GB, Some(Fs::Ntfs), "E:")]),
            disk(2, "Gamma 2TB", 2000 * GB, false, &[]),
            disk(3, "Delta 250GB", 250 * GB, false, &[(ALIGN, 200 * GB, Some(Fs::ExFat), "F:")]),
        ])
    }

    fn window(v: View) -> Harness<A> {
        sc_net::testing::host();
        let mut h = Harness::new(A(v), (900.0, 640.0));
        h.step();
        h
    }

    fn press(h: &mut Harness<A>, text: &str) {
        let r = h.text_rects(text);
        assert!(!r.is_empty(), "{text}: {:?}", h.texts());
        // The last one: a button at the bottom, not the heading of the same name.
        h.click(r[r.len() - 1].center());
        h.step();
    }

    #[test]
    fn four_steps_to_a_larger_disk() {
        let mut h = window(view());
        press(&mut h, tr("dcl_next"));
        assert_eq!(h.app.0.page, 0, "nothing chosen yet");
        press(&mut h, "Beta 500GB");
        press(&mut h, tr("dcl_next"));
        // The system's disk, the source and the partitions are no target for a whole disk.
        for no in ["Alpha 1TB", "Beta 500GB"] {
            press(&mut h, no);
            assert_eq!(h.app.0.to, None, "{no}");
        }
        press(&mut h, "Gamma 2TB");
        press(&mut h, tr("dcl_next"));
        assert_eq!(h.app.0.page, 2);
        let p = h.app.0.plan().unwrap().unwrap();
        assert_eq!(p.table.unwrap().parts[1].len, 490 * GB);
        if !p.growing.is_empty() {
            h.app.0.grow = Some(1);
            h.step();
            assert!(h.app.0.plan().unwrap().unwrap().table.unwrap().parts[1].len > 1990 * GB);
        }
        press(&mut h, tr("dcl_next"));
        // Nothing starts before it is said that the target may go.
        press(&mut h, tr("dcl_begin"));
        assert!(h.app.0.running.is_none());
        press(&mut h, tr("dcl_sure"));
        assert!(h.app.0.sure && h.app.0.ready());
        let job = h.app.0.job().unwrap();
        // Defragmenting is on by itself for a disk with heads.
        assert_eq!(job.tidy, h.app.0.tidies());
        assert!(h.app.0.tidy);
        assert!(matches!(&job.to, Target::Disk(i) if i.model == "Gamma 2TB") && job.part.is_none() && job.mode.verify);
        // A step back takes the word back.
        press(&mut h, tr("dcl_back"));
        assert!(h.app.0.page == 2 && !h.app.0.sure);
    }

    #[test]
    fn all_of_a_disk_or_one_partition() {
        let mut h = window(view());
        let said = |h: &Harness<A>, what: &str| h.texts().iter().any(|t| t.starts_with(what) && t.contains("Beta 500GB"));
        press(&mut h, "Beta 500GB");
        assert_eq!(h.app.0.from, Some(Pick { disk: 1, part: None }));
        assert!(said(&h, tr("dcl_whole")), "{:?}", h.texts());
        let second = lock(&h.app.0.found)[1].part_name(1);
        press(&mut h, &second);
        assert_eq!(h.app.0.from, Some(Pick { disk: 1, part: Some(1) }));
        assert!(said(&h, &second) && !said(&h, tr("dcl_whole")));
        // The disk's own tile leaves the partition chosen; the tile beneath takes all of it.
        press(&mut h, "Beta 500GB");
        assert_eq!(h.app.0.from, Some(Pick { disk: 1, part: Some(1) }));
        press(&mut h, tr("dcl_whole"));
        assert_eq!(h.app.0.from, Some(Pick { disk: 1, part: None }));

        press(&mut h, &second);
        press(&mut h, tr("dcl_next"));
        // The source's disk opens though all of it is no target: its other partition is one.
        press(&mut h, "Beta 500GB");
        assert_eq!((h.app.0.to, h.app.0.shown), (None, Some(1)));
        press(&mut h, &second);
        assert_eq!(h.app.0.to, None, "the source itself");
        let first = lock(&h.app.0.found)[1].part_name(0);
        press(&mut h, &first);
        assert_eq!(h.app.0.to, Some(Pick { disk: 1, part: Some(0) }));
        // Another disk: all of it, as long as nothing else is chosen there.
        press(&mut h, "Gamma 2TB");
        assert_eq!(h.app.0.to, Some(Pick { disk: 2, part: None }));
        assert!(h.texts().iter().any(|t| t.starts_with(&second) && t.contains('→') && t.contains("Gamma 2TB")), "{:?}", h.texts());
        // Nothing of the system's disk can be chosen.
        press(&mut h, "Alpha 1TB");
        assert_eq!((h.app.0.to, h.app.0.shown), (None, Some(0)));
        let system = lock(&h.app.0.found)[0].part_name(1);
        press(&mut h, &system);
        assert_eq!(h.app.0.to, None);
    }

    #[test]
    fn a_smaller_target_needs_the_source_shrunk() {
        let mut v = view();
        (v.from, v.to, v.page) = (Some(Pick { disk: 1, part: None }), Some(Pick { disk: 3, part: None }), 2);
        let mut h = window(v);
        assert!(matches!(h.app.0.plan(), Some(Err(TooSmall(n))) if n > 241 * GB) && !h.app.0.ready());
        // The system says how far it can go.
        h.app.0.asking = Some(Arc::new(Mutex::new(Some(Ok(vec![(1, 170 * GB + 5)])))));
        h.step();
        let p = h.app.0.plan().unwrap().unwrap();
        assert!(p.lens[0] == GB && p.lens[1] >= 170 * GB && p.lens[1] < 249 * GB, "{:?}", p.lens);
        assert_eq!(h.app.0.shrinks(&p), [(1, p.lens[1])]);
        assert_eq!(h.app.0.job().unwrap().shrink.len(), 1);
        h.app.0.asking = Some(Arc::new(Mutex::new(Some(Ok(vec![(1, 300 * GB)])))));
        h.step();
        assert!(!h.app.0.msg.is_empty() && !h.app.0.ready());
    }

    #[test]
    fn partitions_as_source_and_target() {
        let mut v = view();
        v.from = Some(Pick { disk: 3, part: Some(0) });
        v.to = Some(Pick { disk: 1, part: Some(1) });
        let why = |v: &View, disk: usize, part| {
            let f = lock(&v.found)[disk].clone();
            v.refused(&f, Pick { disk, part })
        };
        assert_eq!([why(&v, 3, None), why(&v, 3, Some(0)), why(&v, 0, None), why(&v, 0, Some(0)), why(&v, 0, Some(1)), why(&v, 1, Some(0)), why(&v, 2, None)], ["dcl_is_source", "dcl_is_source", "dcl_system", "dcl_system", "dcl_system", "", ""]);
        let job = v.job().unwrap();
        assert!(job.table.is_none() && job.part == Some(0) && matches!(job.to, Target::Part(_, start) if start == 2 * GB));
        assert!(!v.tidies() && !job.tidy, "of no use on flash");
        v.to = Some(Pick { disk: 1, part: Some(0) });
        assert!(matches!(v.plan(), Some(Err(TooSmall(n))) if n == 199 * GB));
        // The whole disk only onto whole disks.
        v.from = Some(Pick { disk: 3, part: None });
        assert_eq!(why(&v, 1, Some(1)), "dcl_whole_only");
    }

    /// From an image into a new one, by the window alone.
    #[test]
    fn image_to_image() {
        let dir = std::env::temp_dir().join(format!("sc_clone_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.vhd"), dir.join("b.vmdk"));
        {
            let mut d = vdisk::create(&a, Format::Vhd, 16 << 20, 512, true).unwrap();
            gpt_table(&[(ALIGN, 4 << 20)]).write(&mut *d).unwrap();
            d.write(3 << 20, &[7; 4096]).unwrap();
            d.flush().unwrap();
        }
        let mut h = window(View::new(Vec::new()));
        h.app.0.add_image(a);
        (h.app.0.onto, h.app.0.format, h.app.0.file) = (1, Format::Vmdk, b.to_string_lossy().into_owned());
        h.step();
        for _ in 0..3 {
            press(&mut h, tr("dcl_next"));
        }
        press(&mut h, tr("dcl_sure_new"));
        press(&mut h, tr("dcl_begin"));
        while h.app.0.working() {
            std::thread::sleep(Duration::from_millis(20));
        }
        h.step();
        assert!(h.texts().iter().any(|t| t == tr("dcl_r_whole")), "{:?}", h.texts());
        let mut d = vdisk::open(&b, false).unwrap();
        let mut buf = [0; 4096];
        d.read(3 << 20, &mut buf).unwrap();
        assert!(buf == [7; 4096] && look(&mut *d).unwrap().parts.len() == 1);
        drop((d, h));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn report(unread: Vec<std::ops::Range<u64>>) -> Arc<Running> {
        let r = Running::new();
        *lock(&r.out) = Some(Ok(Done { report: Report { copied: 163 * GB, unread, differs: Vec::new(), verified: true }, notes: vec![Note::Offline] }));
        Arc::new(r)
    }

    #[test]
    fn unread_places_are_no_success() {
        let mut v = view();
        v.from = Some(Pick { disk: 1, part: None });
        v.running = Some(report(std::iter::once(3 * GB..3 * GB + 1024).collect()));
        let h = window(v);
        let t = h.texts();
        assert!(t.iter().any(|t| t == tr("dcl_r_partial")) && !t.iter().any(|t| t == tr("dcl_r_whole")));
        assert!(t.contains(&sc_api::grouped(3 * GB / 512)), "{t:?}");
    }

    /// Pictures of the window: SC_PICS=<folder> cargo test -p ext_disk_clone pictures -- --ignored
    #[test]
    #[ignore]
    fn pictures() {
        let dir = PathBuf::from(std::env::var_os("SC_PICS").unwrap());
        sc_net::testing::host();
        for w in [900.0, 560.0] {
            let mut h = Harness::new(A(view()), (w, 640.0));
            let shot = |h: &mut Harness<A>, name: &str| {
                h.step();
                h.save_png(&dir.join(format!("dcl_{name}_{w}.png")));
            };
            h.app.0.from = Some(Pick { disk: 1, part: None });
            shot(&mut h, "1");
            h.app.0.from = Some(Pick { disk: 1, part: Some(1) });
            shot(&mut h, "1part");
            (h.app.0.page, h.app.0.shown) = (1, Some(1));
            shot(&mut h, "2part");
            (h.app.0.from, h.app.0.shown) = (Some(Pick { disk: 1, part: None }), None);
            (h.app.0.page, h.app.0.to) = (1, Some(Pick { disk: 2, part: None }));
            shot(&mut h, "2");
            (h.app.0.onto, h.app.0.file) = (1, std::env::temp_dir().join("disk.vhdx").to_string_lossy().into_owned());
            shot(&mut h, "2file");
            (h.app.0.onto, h.app.0.page, h.app.0.grow) = (0, 2, Some(1));
            shot(&mut h, "3");
            h.app.0.to = Some(Pick { disk: 3, part: None });
            shot(&mut h, "3small");
            h.app.0.least = vec![(1, 170 * GB)];
            h.app.0.page = 3;
            shot(&mut h, "4");
            let r = Running::new();
            (*lock(&r.step), *lock(&r.since)) = (Step::Copy, Instant::now() - Duration::from_secs(60));
            r.at(Phase::Copy, 20 * GB, 163 * GB);
            h.app.0.running = Some(Arc::new(r));
            shot(&mut h, "5");
            h.app.0.running = Some(report(vec![3 * GB..3 * GB + 1024, 70 * GB..70 * GB + 4096]));
            shot(&mut h, "6");
        }
    }
}
