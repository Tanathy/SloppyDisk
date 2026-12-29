//! The window: four steps, then the cloning itself and its report.

use crate::clone::{base, files, look, random, run, tied_to_sector, Done, Fail, Job, Look, Mode, Note, Place, Target};
use crate::device::{self, Info};
use crate::engine::Watch;
use crate::icons::{Icons, Kind};
use crate::map::{self, Block};
use crate::plan::{layout, shrink, TooSmall};
use crate::running::{self, lock, After, Running, Side, Task};
use crate::table::{Table as Parts, ALIGN};
use crate::used::Fs;
use crate::vdisk::{self, Format, Why};
use crate::is_image;
use guirust::dialog::FileDialog;
use guirust::geom::{pos, vec2, Rect};
use guirust::text::Family;
use guirust::ui::{Button, Column, RichText, Table, TextEdit, Ui, Window};
use sc_api::{fmt_size, look, tr, trf, Pane};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// Inside a card with a map.
const PAD: f32 = 8.0;
/// Height of a map that is not the page's main thing.
const MAP: f32 = 118.0;
/// The least height of one that is.
const LEAST_MAP: f32 = 83.0;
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
    /// Whether to stop is being asked.
    asking_stop: bool,
    /// What a page needs besides its map, as it was in the frame before.
    beside: f32,
}

impl Drop for View {
    fn drop(&mut self) {
        self.leave();
    }
}

fn read(p: &Place) -> Result<Look, String> {
    p.open().and_then(|mut d| look(&mut *d)).map_err(|e| said(&Fail::from(e)))
}

impl View {
    pub fn open(at: Option<&Path>, other: &Path) -> View {
        if let Some(r) = running::unseen() {
            return View::of(r);
        }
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

    /// The window of a cloning that has begun already.
    pub fn of(r: Arc<Running>) -> View {
        let mut v = View::new(Vec::new());
        v.show(r);
        v
    }

    fn show(&mut self, r: Arc<Running>) {
        self.asking_stop = r.shown();
        self.running = Some(r);
    }

    /// The cloning goes on without this window.
    fn leave(&mut self) {
        if let Some(r) = self.running.take() {
            r.hidden();
        }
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
            asking_stop: false,
            beside: 200.0,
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
        let (Some(job), Some(task)) = (self.job(), self.task()) else { return };
        let r = Running::new(task);
        self.show(r.clone());
        r.start(move |r| {
            // Said to go, together with everything on the target.
            let old = match &job.to {
                Target::File { path, format, dynamic, .. } => files(path, *format, *dynamic),
                _ => Vec::new(),
            };
            old.iter().filter(|p| p.exists()).try_for_each(std::fs::remove_file).map_err(Fail::Io)?;
            run(&job, r)
        });
    }

    fn working(&self) -> bool {
        self.running.as_ref().is_some_and(|r| !r.over())
    }

    /// Source and target as they are chosen, without what is on them.
    fn sides(&self) -> Option<[Side; 2]> {
        let (f, l, part) = self.source()?;
        let of = |f: &Found, part: Option<usize>| {
            let q = part.and_then(|n| f.look()?.parts.get(n));
            let size = q.map_or(f.size(), |q| q.len);
            let all = part.map_or(tr("dcl_whole").to_string(), |n| f.part_name(n));
            let mut facts = vec![("dcl_disk", f.name()), ("dcl_partition", part.map(|n| f.part_name(n)).unwrap_or_default())];
            match &f.place {
                Place::Disk(i) => facts.extend([("dcl_serial", i.serial.clone()), ("dcl_path", i.path.clone()), ("dcl_bus", i.bus.into()), ("dcl_sector", format!("{} / {}", i.sector, i.physical))]),
                Place::Image(p) => facts.push(("dcl_path", p.to_string_lossy().into_owned())),
            }
            facts.push(("dcl_size", fmt_size(size)));
            facts.retain(|f| !f.1.is_empty());
            Side { name: f.name(), what: format!("{all} · {}", fmt_size(size)), facts, base: q.map_or(0, |q| q.start), size, ..Side::disk(f.info()) }
        };
        let mut from = of(&f, part);
        if part.is_none() {
            from.borders = l.parts.iter().map(|p| p.start).collect();
        }
        let size = self.room()?.0;
        let to = if self.onto == 1 {
            let p = Path::new(self.file.trim());
            let kind = format!("{}, {}", self.format.name(), tr(if self.dynamic { "dcl_dynamic" } else { "dcl_fixed" }));
            let facts = vec![("dcl_file", p.to_string_lossy().into_owned()), ("dcl_format", kind.clone()), ("dcl_size", fmt_size(size))];
            Side { name: p.file_name().unwrap_or_default().to_string_lossy().into_owned(), what: format!("{kind} · {}", fmt_size(size)), facts, size, ..Side::disk(None) }
        } else {
            let p = self.to?;
            of(lock(&self.found).get(p.disk)?, p.part)
        };
        Some([from, to])
    }

    /// The target as `plan` lays it out: its partitions' beginnings, and where the data will be.
    fn laid_out(&self, plan: &Plan) -> Option<(Vec<u64>, Vec<Range<u64>>)> {
        let (_, l, part) = self.source()?;
        let starts: Vec<u64> = plan.table.as_ref().map_or(vec![0], |t| t.parts.iter().map(|p| p.start).collect());
        let mut data = Vec::new();
        for (i, (start, len)) in starts.iter().zip(&plan.lens).enumerate() {
            let q = &l.parts[part.unwrap_or(i)];
            let own = if self.raw { std::iter::once(0..q.len.min(*len)).collect() } else { fit(&q.map, *len) };
            data.extend(own.into_iter().map(|r| r.start + start..r.end + start));
        }
        Some((starts, data))
    }

    fn task(&self) -> Option<Task> {
        let (f, l, part) = self.source()?;
        let plan = self.plan()?.ok()?;
        let (borders, soon) = self.laid_out(&plan)?;
        let mut sides = self.sides()?;
        sides[1].borders = borders;
        let tidy = self.tidy && self.tidies();
        let steps = [("dcl_s_shrink", !self.shrinks(&plan).is_empty()), ("dcl_s_prepare", true), ("dcl_s_copy", true), ("dcl_s_verify", self.verify), ("dcl_s_finish", true), ("dcl_s_tidy", tidy)];
        let parts = l.parts.iter().enumerate().filter(|(n, _)| part.is_none_or(|p| p == *n)).map(|(n, p)| (p.start..p.start + p.len, f.part_name(n))).collect();
        Some(Task { sides, soon, steps: steps.into_iter().filter(|s| s.1).map(|s| s.0).collect(), verify: self.verify, sector: l.sector as u64, parts })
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
        look::follow(ui);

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
        let serial = f.info().map(|i| i.serial.clone()).unwrap_or_default();
        let name = words(vec![f.name(), serial]).join(" · ");
        let chosen = now.filter(|p| open == Some(p.disk)).and_then(|p| p.part).filter(|_| l.table.is_some());
        if target {
            let all: Vec<(u64, u64)> = l.parts.iter().map(|p| (p.start, p.len)).collect();
            look::card_m(ui, PAD, |ui| {
                ends(ui, &name, "", false);
                bar(ui, &all, l.size, chosen);
            });
        } else {
            let used = in_use(&l.parts).map(|u| trf("dcl_in_use", &[&fmt_size(u)])).unwrap_or_default();
            look::card_m(ui, PAD, |ui| {
                ends(ui, &name, &used, false);
                let n = map::count(ui.available_width(), MAP);
                let of = |only: Option<usize>| map::filled(n, l.size, l.parts.iter().enumerate().filter(|(i, _)| only.is_none_or(|o| o == *i)).flat_map(|(_, p)| p.map.iter().map(|r| r.start + p.start..r.end + p.start)));
                let (any, own) = (of(None), of(chosen));
                let borders: Vec<u64> = l.parts.iter().map(|p| p.start).collect();
                map::show(ui, MAP, l.size, &borders, |i| if own[i] { Block::Copied } else if any[i] { Block::Waiting } else { Block::Free }.color());
            });
        }
        let n = ((ui.available_width() / PART_TILE) as usize).clamp(1, 6);
        if let Some(i) = ui.vertical(|ui| look::tile_grid(ui, &beneath, n, |t| t.on, |ui, t| self.tile(ui, t, 20.0))) {
            clicked = Some((beneath[i].pick, true));
        }
        look::follow(ui);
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
        // What was read of the chosen one, if it could not be.
        let fault = self.from.and_then(|p| lock(&self.found).get(p.disk).and_then(|f| f.look.clone()?.err()));
        if let Some(e) = fault {
            look::strip(ui, |ui| ui.label_wrapped(&e));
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
        if look::sub_tabs(ui, "dcl_onto", &mut self.onto, &[tr("dcl_onto_disk"), tr("dcl_onto_file")]) {
            self.changed();
        }
        let from = self.from.map(|p| self.what(p)).unwrap_or_default();
        if self.onto == 0 {
            // No card follows the tabs here: the tiles stand apart from them.
            let gap = ui.style().tile_gap;
            ui.add_space(gap);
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
            look::strip(ui, |ui| ui.label_wrapped(format!("{from} → {}", self.to.map(|p| self.what(p)).unwrap_or_default()).trim_end()));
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
        let line = self.file_fault().unwrap_or_else(|| format!("{from} → {}", self.file.trim()));
        look::strip(ui, |ui| ui.label_wrapped(&line));
    }

    fn layout_page(&mut self, ui: &mut Ui) {
        let (Some((f, l, part)), Some(plan)) = (self.source(), self.plan()) else { return };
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
        match &plan {
            Ok(p) => {
                let new: Vec<(u64, u64)> = p.table.as_ref().map_or(vec![(0, p.lens[0])], |t| t.parts.iter().map(|p| (p.start, p.len)).collect());
                let (Some([from, mut to]), Some((borders, data))) = (self.sides(), self.laid_out(p)) else { return };
                to.borders = borders;
                let own = l.parts.iter().enumerate().filter(|(n, _)| part.is_none_or(|q| q == *n));
                let old: Vec<Range<u64>> = own.flat_map(|(_, q)| q.map.iter().map(|r| r.start + q.start - from.base..r.end + q.start - from.base)).collect();
                look::heading(ui, tr("dcl_layout"), |_| {});
                look::tile_grid(ui, &[(tr("dcl_source"), from, old), (tr("dcl_target"), to, data)], 2, |_| false, |ui, (title, side, data)| {
                    ends(ui, title, &fmt_size(side.size), true);
                    let v = map::filled(map::count(ui.available_width(), MAP), side.size, data.iter().cloned());
                    map::show(ui, MAP, side.size, &side.borders, |i| if v[i] { Block::Copied } else { Block::Free }.color());
                });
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
            look::strip(ui, |ui| ui.label_wrapped(&self.msg));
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
        let Some(sides) = self.sides() else { return };
        look::tile_grid(ui, &sides, 2, |_| false, |ui, s| {
            let of = |key: &str| s.facts.iter().find(|f| f.0 == key).map(|f| f.1.clone()).unwrap_or_default();
            let place = if s.facts.iter().any(|f| f.0 == "dcl_file") { of("dcl_file") } else { words(vec![of("dcl_serial"), of("dcl_path"), of("dcl_bus")]).join(" · ") };
            self.tile(ui, &Tile { pick: Pick { disk: 0, part: None }, kind: s.icon(), title: s.name.clone(), lines: vec![s.what.clone(), place], on: false, dim: false }, 32.0);
        });
        let erased = self.erased();
        look::section(ui, tr("dcl_erased"), |ui| {
            for l in if erased.is_empty() { tr("dcl_nothing") } else { &erased }.lines() {
                look::full(ui, |ui| look::value(ui, l));
            }
            look::line(ui, |ui| ui.checkbox(&mut self.sure, tr(if erased.is_empty() { "dcl_sure_new" } else { "dcl_sure" })));
        });
        let warn = self.warnings(&job);
        if !warn.is_empty() {
            look::section(ui, tr("dcl_warnings"), |ui| warn.iter().for_each(|w| look::full(ui, |ui| look::value(ui, w))));
        }
    }

    fn run_page(&self, ui: &mut Ui, r: &Running, h: f32) {
        let step = r.now();
        let state = if r.stopped() { tr("dcl_stopping") } else if r.paused() { tr("job_paused") } else { "" };
        match step {
            // No percentage for these: the system does them, or they are short.
            "dcl_s_shrink" | "dcl_s_prepare" => {
                titled(ui, tr("dcl_name"), state);
                steps(ui, r);
                let to = &r.task.sides[1];
                look::card_m(ui, PAD, |ui| {
                    let v = map::filled(map::count(ui.available_width(), h), to.size, r.task.soon.iter().cloned());
                    map::show(ui, h, to.size, &to.borders, |i| if v[i] { Block::Waiting } else { Block::Free }.color());
                });
            }
            "dcl_s_tidy" => {
                titled(ui, tr(step), &if state.is_empty() { clock(r.took(step).unwrap_or_default()) } else { state.into() });
                look::card_m(ui, PAD, |ui| target_map(ui, r, h));
                legend(ui, r);
            }
            _ => {
                let (done, total) = r.bytes();
                let part = format!("{}%", (done as f64 / total.max(1) as f64 * 100.0) as u32);
                titled(ui, tr(step), &if state.is_empty() { part } else { format!("{state} · {part}") });
                look::tile_grid(ui, &[0, 1], 2, |_| false, |ui, &i| {
                    let s = &r.task.sides[i];
                    who(ui, &self.icons, s, i == 1);
                    let v = r.blocks(i, map::count(ui.available_width(), h));
                    // The source runs empty while the target fills.
                    let turned = |b: Block| match b {
                        Block::Waiting => Block::Copied,
                        Block::Copied | Block::Verified => Block::Free,
                        b => b,
                    };
                    map::show(ui, h, s.size, &s.borders, |n| if i == 0 { turned(v[n]) } else { v[n] }.color());
                });
                let left = r.left().map_or("–".to_string(), clock);
                let speed = r.speed().map_or("–".to_string(), |v| format!("{}/s", fmt_size(v as u64)));
                let unread = r.state().unread;
                let all = [(left, "dcl_time_left"), (speed, "dcl_speed"), (format!("{} / {}", fmt_size(done), fmt_size(total)), "dcl_done_bytes"), (fmt_size(unread), "dcl_unread_n")];
                let n = if ui.available_width() < 560.0 { 2 } else { 4 };
                look::tile_grid(ui, &all, n, |_| false, |ui, (v, label)| {
                    ui.label(RichText::new(v.as_str()).medium());
                    ui.label_dim(tr(label));
                });
                legend(ui, r);
            }
        }
    }

    fn run_buttons(&mut self, ui: &mut Ui, r: &Arc<Running>) {
        let copying = matches!(r.now(), "dcl_s_copy" | "dcl_s_verify");
        let free = !r.stopped();
        look::footer(ui, |ui| {
            if Button::new(tr("dcl_stop")).enabled(free).show(ui).clicked {
                // Without the last step it is a clone all the same.
                if r.now() == "dcl_s_tidy" { r.stop() } else { self.asking_stop = true }
            }
            let on = r.paused();
            if Button::new(tr(if on { "resume" } else { "pause" })).enabled(free && copying).show(ui).clicked {
                r.pause(!on);
            }
            let now = r.state().after;
            let names = After::ALL.map(After::name);
            let mut new = now;
            let w = look::combo_width(ui, &names, 0.0);
            ui.combo_box("dcl_after", now.name(), w, |ui| {
                for a in After::ALL {
                    ui.selectable_value(&mut new, a, a.name());
                }
            });
            if new != now {
                r.state().after = new;
            }
        });
    }

    fn stop_dialog(&mut self, ui: &mut Ui) {
        let Some(r) = self.running.clone().filter(|r| self.asking_stop && !r.over() && !r.stopped()) else {
            self.asking_stop = false;
            return;
        };
        let (mut open, mut answer) = (true, None);
        look::dialog(ui, Window::new(tr("dcl_stop_title")).id("dcl_stop").open(&mut open).width(360.0), |ui| {
            look::body(ui, |ui| ui.label_wrapped(tr("dcl_stop_ask")));
            answer = look::buttons(ui, &[(tr("dcl_stop"), true), (tr("resume"), true)]);
        });
        if answer == Some(0) {
            r.stop();
        }
        self.asking_stop = open && answer.is_none();
    }

    /// What is known of the end, in lines: label, value.
    fn told(r: &Running, d: &Done) -> Vec<(&'static str, String)> {
        let rep = &d.report;
        let mut v = vec![("dcl_copied", fmt_size(rep.copied)), ("dcl_verify", tr(if !rep.verified { "dcl_r_unverified" } else if rep.differs.is_empty() { "dcl_r_same" } else { "dcl_r_differs" }).to_string())];
        if !rep.unread.is_empty() {
            v.push(("dcl_unread_n", fmt_size(rep.unread.iter().map(|r| r.end - r.start).sum())));
        }
        v.push(("dcl_took", clock(r.took_all())));
        v
    }

    fn title_of(out: &Result<Done, Fail>) -> &'static str {
        tr(match out {
            Ok(d) if d.report.whole() => "dcl_r_whole",
            Ok(_) => "dcl_r_partial",
            Err(Fail::Stopped) => "dcl_r_stopped",
            Err(_) => "dcl_r_failed",
        })
    }

    fn report_page(&self, ui: &mut Ui, r: &Running, out: &Result<Done, Fail>, h: f32) {
        let d = match out {
            Ok(d) => d,
            Err(e) => {
                look::section(ui, Self::title_of(out), |ui| {
                    if !matches!(e, Fail::Stopped) {
                        look::full(ui, |ui| look::value(ui, &said(e)));
                    }
                    look::full(ui, |ui| look::value(ui, tr("dcl_r_useless")));
                });
                return;
            }
        };
        look::section(ui, Self::title_of(out), |ui| {
            for (label, value) in Self::told(r, d) {
                look::row(ui, tr(label), |ui| look::value(ui, &value));
            }
            for n in &d.notes {
                look::full(ui, |ui| look::value(ui, &note(n)));
            }
        });
        let bad = faults(r, d);
        if !bad.is_empty() {
            look::heading(ui, tr("dcl_places"), |_| {});
        }
        look::card_m(ui, PAD, |ui| target_map(ui, r, h));
        if bad.is_empty() {
            return;
        }
        look::card_m(ui, 0.0, |ui| {
            let fault_w = look::column_width(ui, &[tr("dcl_unread"), tr("dcl_differs")], 190.0);
            let cols = [Column::new(tr("dcl_fault"), fault_w).fill(1.0).min(fault_w), Column::new(tr("dcl_partition"), 150.0), Column::new(tr("dcl_first_sector"), 130.0).right(), Column::new(tr("dcl_sectors"), 100.0).right()];
            let cols = cols.map(Column::fixed_order);
            table_box(ui, "dcl_bad", bad.len().clamp(1, 12), |ui| {
                Table::new("dcl_bad", &cols).inset(look::INSET).show(ui, bad.len(), |_| false, |i| bad[i].clone().map(Into::into).into());
            });
        });
    }

    fn save_report(&mut self, r: &Running) {
        let Some(p) = FileDialog::new().filter("TXT", &["txt"]).file_name(&format!("{}.txt", r.task.sides[0].name.replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_"))).save_file() else { return };
        self.msg.clear();
        let text = lock(&r.out).as_ref().map(|out| report_text(r, out)).unwrap_or_default();
        if let Err(e) = std::fs::write(&p, text) {
            self.msg = e.to_string();
        }
    }
}

fn words(v: Vec<String>) -> Vec<String> {
    v.into_iter().filter(|s| !s.is_empty()).collect()
}

/// `used` put into `len` bytes: what lies beyond goes into the first gaps, as a system
/// that makes a partition smaller moves it.
fn fit(used: &[Range<u64>], len: u64) -> Vec<Range<u64>> {
    let mut beyond: u64 = used.iter().map(|r| r.end.max(len) - r.start.max(len)).sum();
    let mut v = Vec::new();
    let mut at = 0;
    for r in used.iter().map(|r| r.start.min(len)..r.end.min(len)).chain(std::iter::once(len..len)) {
        let gap = (r.start - at).min(beyond);
        beyond -= gap;
        v.extend([at..at + gap, r.clone()].into_iter().filter(|r| r.start < r.end));
        at = r.end;
    }
    v
}

/// Hours only if there are any.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// Heading of a running step with how it stands at the right.
fn titled(ui: &mut Ui, title: &str, state: &str) {
    look::heading_text(ui, title, state);
}

/// Bytes in use on all of `parts`, if known of any; one of unknown use counts whole, as
/// it is copied whole.
fn in_use(parts: &[crate::clone::Piece]) -> Option<u64> {
    parts.iter().any(|p| p.used.is_some()).then(|| parts.iter().map(|p| p.used.unwrap_or(p.len)).sum())
}

/// A line with a text at each end.
fn ends(ui: &mut Ui, left: &str, right: &str, strong: bool) {
    let c = sc_api::palette();
    let (fs, h) = (ui.style().font_size, ui.style().row_height);
    let r = ui.allocate(vec2(ui.available_width(), h));
    let p = ui.painter();
    let (family, color) = if strong { (Family::Strong, c.text) } else { (Family::Proportional, c.text_dim) };
    let y = r.center().y - p.line_height(fs, family) * 0.5;
    p.text(pos(r.left(), y), left, fs, family, color);
    p.text(pos(r.right() - p.text_width(right, fs, family), y), right, fs, family, color);
}

/// A side of the cloning: its picture, its name, how much of it; `arrow` before the target.
fn who(ui: &mut Ui, icons: &Icons, s: &Side, arrow: bool) {
    const ICON: f32 = 24.0;
    let c = sc_api::palette();
    let r = ui.available_rect();
    let fs = ui.style().font_size;
    let mut x = r.left();
    if arrow {
        let y = r.top() + (ICON - ui.painter().line_height(fs, Family::Strong)) * 0.5;
        x = ui.painter().text(pos(x, y), "→", fs, Family::Strong, c.text).right() + 8.0;
    }
    let icon = Rect::from_min_size(pos(x, r.top()), vec2(ICON, ICON));
    ui.painter().image_tinted(icon, &icons.get(s.icon(), (ICON * ui.scale()).round() as u32), c.text);
    let (x, mut y) = (icon.right() + 8.0, r.top());
    for (text, family, color) in [(&s.name, Family::Medium, c.text), (&s.what, Family::Proportional, c.text_dim)] {
        for l in ui.wrap_family(text, fs, r.right() - x, family) {
            ui.painter().text(pos(x, y), &l, fs, family, color);
            y += ui.painter().line_height(fs, family);
        }
    }
    ui.allocate(vec2(r.width(), (y - r.top()).max(ICON).ceil()));
}

/// The steps of the cloning, each with a block of the map: done, at work, to come.
fn steps(ui: &mut Ui, r: &Running) {
    let c = sc_api::palette();
    let (fs, h) = (ui.style().font_size, ui.style().table_row_height);
    let now = r.now();
    let at = r.task.steps.iter().position(|s| *s == now).unwrap_or(0);
    look::card_m(ui, 0.0, |ui| {
        ui.style_mut().spacing.y = 0.0;
        for (i, s) in r.task.steps.iter().enumerate() {
            let row = ui.allocate(vec2(ui.available_width(), h));
            let p = ui.painter();
            let (block, color) = match i.cmp(&at) {
                std::cmp::Ordering::Less => (Block::Copied, c.text_dim),
                std::cmp::Ordering::Equal => (Block::Now, c.text),
                std::cmp::Ordering::Greater => (Block::Waiting, c.text_dim),
            };
            if i == at {
                p.rect(row, 0.0, ui.style().active_bg);
            }
            let y = row.center().y - p.line_height(fs, Family::Proportional) * 0.5;
            let x = row.left() + look::INSET;
            map::sample(ui, x, row.center().y, block.color());
            p.text(pos(x + map::SAMPLE, y), tr(s), fs, Family::Proportional, color);
            if let Some(t) = r.took(s).filter(|_| i <= at) {
                let t = clock(t);
                p.text(pos(row.right() - look::INSET - p.text_width(&t, fs, Family::Proportional), y), &t, fs, Family::Proportional, color);
            }
        }
        ui.style_mut().spacing.y = 6.0;
    });
}

fn target_map(ui: &mut Ui, r: &Running, h: f32) {
    let to = &r.task.sides[1];
    let v = r.blocks(1, map::count(ui.available_width(), h));
    map::show(ui, h, to.size, &to.borders, |i| v[i].color());
}

fn legend(ui: &mut Ui, r: &Running) {
    let c = sc_api::palette();
    look::strip(ui, |ui| ui.horizontal(|ui| {
        for b in Block::ALL.into_iter().filter(|b| *b != Block::Verified || r.task.verify) {
            let text = tr(match b {
                Block::Free => "dcl_b_free",
                Block::Waiting => "dcl_b_waiting",
                Block::Now => "dcl_b_now",
                Block::Copied => "dcl_copied",
                Block::Verified => "dcl_b_verified",
                Block::Faulty => "dcl_b_faulty",
            });
            let fs = ui.style().font_size;
            let (w, h) = (ui.painter().text_width(text, fs, Family::Proportional), ui.painter().line_height(fs, Family::Proportional));
            let at = ui.allocate(vec2((map::SAMPLE + w + 8.0).ceil(), h));
            map::sample(ui, at.left(), at.center().y, b.color());
            ui.painter().text(pos(at.left() + map::SAMPLE, at.top()), text, fs, Family::Proportional, c.text_dim);
        }
    }));
}

fn note(n: &Note) -> String {
    match n {
        Note::Grow(e) => trf("dcl_n_grow", &[e]),
        Note::Tidy(e) if e.is_empty() => tr("dcl_n_tidy_stopped").into(),
        Note::Tidy(e) => trf("dcl_n_tidy", &[e]),
        Note::Offline => tr("dcl_n_offline").into(),
        Note::Twins => tr("dcl_n_twins").into(),
    }
}

/// Each fault in words: what, the source's partition, first sector, how many.
fn faults(r: &Running, d: &Done) -> Vec<[String; 4]> {
    // Unread ones are places on the source, the others on the target.
    let part = |x: &Range<u64>| r.task.parts.iter().find(|p| p.0.contains(&x.start)).map(|p| p.1.clone()).unwrap_or_default();
    let unread = d.report.unread.iter().map(|x| ("dcl_unread", part(x), x));
    let differs = d.report.differs.iter().map(|x| ("dcl_differs", String::new(), x));
    let s = r.task.sector.max(1);
    unread.chain(differs).map(|(what, part, x)| [tr(what).into(), part, sc_api::grouped(x.start / s), sc_api::grouped((x.end - x.start) / s)]).collect()
}

fn report_text(r: &Running, out: &Result<Done, Fail>) -> String {
    let mut v = vec![format!("{}: {}", tr("dcl_name"), View::title_of(out))];
    let line = |(k, x): &(&'static str, String)| format!("{}: {x}", tr(k));
    for (title, s) in ["dcl_source", "dcl_target"].into_iter().zip(&r.task.sides) {
        v.extend([String::new(), tr(title).to_string()]);
        v.extend(s.facts.iter().map(line));
    }
    v.push(String::new());
    match out {
        Ok(d) => {
            v.extend(View::told(r, d).iter().map(line));
            v.extend(d.notes.iter().map(note));
            let bad = faults(r, d);
            if !bad.is_empty() {
                v.extend([String::new(), tr("dcl_places").to_string(), ["dcl_fault", "dcl_partition", "dcl_first_sector", "dcl_sectors"].map(tr).join("\t")]);
                v.extend(bad.iter().map(|b| b.join("\t")));
            }
        }
        Err(Fail::Stopped) => v.push(tr("dcl_r_useless").into()),
        Err(e) => v.extend([said(e), tr("dcl_r_useless").into()]),
    }
    v.join(if cfg!(windows) { "\r\n" } else { "\n" }) + if cfg!(windows) { "\r\n" } else { "\n" }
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

/// A disk of `size` bytes: its partitions where they lie, `sel` lighter.
fn bar(ui: &mut Ui, parts: &[(u64, u64)], size: u64, sel: Option<usize>) {
    let c = sc_api::palette();
    let h = ui.style().row_height;
    let r = ui.allocate(vec2(ui.available_width(), h));
    let x = |at: u64| r.left() + (at as f64 / size.max(1) as f64 * r.width() as f64) as f32;
    let p = ui.painter();
    p.rect(r, 2.0, map::mix(c.button, c.text, 0.08));
    for (i, (start, len)) in parts.iter().enumerate() {
        let fill = map::mix(c.button, c.text, if sel.is_none_or(|s| s == i) { 0.45 } else { 0.22 });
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
            look::scroll(ui, &format!("dcl{}", self.page), |ui| {
                if let Some(r) = &running {
                    let top = ui.available_rect().top();
                    let map = map::whole((page.height() - self.beside).max(LEAST_MAP));
                    match &*lock(&r.out) {
                        None => self.run_page(ui, r, map),
                        Some(out) => self.report_page(ui, r, out, map),
                    }
                    if !self.msg.is_empty() {
                        look::strip(ui, |ui| ui.label_wrapped(&self.msg));
                    }
                    let beside = ui.min_rect().bottom() - top - map;
                    if (beside - self.beside).abs() > 0.5 {
                        self.beside = beside;
                        ui.request_repaint();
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
            let gap = ui.style().tile_gap;
            ui.add_space(gap);
            if let Some(r) = &running {
                if self.working() {
                    self.run_buttons(ui, r);
                } else {
                    match look::buttons(ui, &[(tr("dcl_again"), true), (tr("dcl_save"), true)]) {
                        Some(0) => {
                            self.leave();
                            (self.page, self.from, self.to, self.shown) = (0, None, None, None);
                            self.changed();
                            self.load(None);
                        }
                        Some(_) => self.save_report(r),
                        None => {}
                    }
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
        self.stop_dialog(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clone::Piece;
    use crate::device::Vol;
    use crate::engine::{Phase, Report, Run, Step};
    use crate::running::tests::{at_work, fine};
    use crate::table::tests::gpt_table;
    use guirust::testing::Harness;

    const GB: u64 = 1 << 30;

    struct A(View);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(1.0, |ui| self.0.ui(ui));
        }
    }

    fn disk(n: usize, model: &str, size: u64, system: bool, parts: &[(u64, u64, Option<Fs>, &str)]) -> Found {
        let places: Vec<(u64, u64)> = parts.iter().map(|p| (p.0, p.1)).collect();
        let vols = parts.iter().filter(|p| !p.3.is_empty()).map(|p| Vol { start: p.0, len: p.1, at: p.3.into() }).collect();
        let info = Info { path: format!(r"\\.\PhysicalDrive{n}"), model: model.into(), serial: format!("S4EV-00{n}"), bus: "SATA", size, sector: 512, physical: 4096, spins: Some(n == 2), read_only: false, system, vols };
        let mut look = Look { size, sector: 512, physical: 4096, table: None, parts: vec![Piece { start: 0, len: size, fs: None, used: None, needs: size, map: Arc::default() }] };
        if !parts.is_empty() {
            look.table = Some(gpt_table(&places));
            look.parts = parts.iter().map(|p| Piece { start: p.0, len: p.1, fs: p.2, used: p.2.map(|_| p.1 / 3), needs: p.1, map: vec![0..p.1 / 5, p.1 / 4..p.1 / 4 + p.1 / 3 - p.1 / 5].into() }).collect();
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
        press(&mut h, "Beta 500GB");
        assert_eq!(h.app.0.from, Some(Pick { disk: 1, part: None }));
        let second = lock(&h.app.0.found)[1].part_name(1);
        press(&mut h, &second);
        assert_eq!(h.app.0.from, Some(Pick { disk: 1, part: Some(1) }));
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

    /// "Beta" onto "Gamma", chosen in the window.
    fn chosen() -> View {
        let mut v = view();
        (v.from, v.to, v.page) = (Some(Pick { disk: 1, part: None }), Some(Pick { disk: 2, part: None }), 3);
        v
    }

    /// The data of both partitions, copied up to `done`.
    fn at(v: &View, phase: Phase, done: u64) -> Arc<Running> {
        let task = v.task().unwrap();
        let runs = task.soon.iter().map(|r| Run { from: r.start, to: r.start, len: r.end - r.start }).collect();
        at_work(task, runs, phase, done, 60)
    }

    fn ended(v: &View, unread: Vec<Range<u64>>) -> Arc<Running> {
        let r = at(v, Phase::Verify, u64::MAX);
        for u in &unread {
            r.fault(Phase::Copy, u.start, u.end - u.start);
        }
        r.end(Ok(Done { report: Report { copied: 163 * GB, unread, differs: Vec::new(), verified: true }, notes: vec![Note::Offline] }));
        r
    }

    fn has(h: &Harness<A>, text: &str) -> bool {
        h.texts().iter().any(|t| t == text)
    }

    #[test]
    fn unread_places_are_no_success() {
        let mut v = chosen();
        let r = ended(&v, std::iter::once(3 * GB..3 * GB + 1024).collect());
        v.show(r.clone());
        let h = window(v);
        assert!(has(&h, tr("dcl_r_partial")) && !has(&h, tr("dcl_r_whole")));
        assert!(has(&h, &sc_api::grouped(3 * GB / 512)), "{:?}", h.texts());
        let text = report_text(&r, lock(&r.out).as_ref().unwrap());
        for t in ["Beta 500GB", "S4EV-001", "Gamma 2TB", tr("dcl_r_partial"), &sc_api::grouped(3 * GB / 512), tr("dcl_n_offline")] {
            assert!(text.contains(t), "{t}: {text}");
        }
    }

    #[test]
    fn stopping_has_to_be_said_twice() {
        let mut v = chosen();
        let r = at(&v, Phase::Copy, 20 * GB);
        v.show(r.clone());
        let mut h = window(v);
        press(&mut h, tr("dcl_stop"));
        assert!(has(&h, tr("dcl_stop_ask")) && !r.stopped());
        press(&mut h, tr("resume"));
        assert!(!has(&h, tr("dcl_stop_ask")) && !r.stopped());
        press(&mut h, tr("dcl_stop"));
        press(&mut h, tr("dcl_stop"));
        assert!(r.stopped());
        h.step();
        assert!(!has(&h, tr("dcl_stop_ask")));

        // The clone is complete before the files are put in order.
        let mut v = chosen();
        let r = at(&v, Phase::Copy, 163 * GB);
        r.step(Step::Tidy);
        v.show(r.clone());
        let mut h = window(v);
        press(&mut h, tr("dcl_stop"));
        assert!(r.stopped());
    }

    #[test]
    fn it_rests_and_goes_on() {
        let mut v = chosen();
        let r = at(&v, Phase::Copy, 20 * GB);
        v.show(r.clone());
        let mut h = window(v);
        press(&mut h, tr("pause"));
        assert!(r.paused());
        press(&mut h, tr("resume"));
        assert!(!r.paused());
        // Nothing to pause while the table is written.
        r.step(Step::Finish);
        h.step();
        press(&mut h, tr("pause"));
        assert!(!r.paused());
        press(&mut h, After::Stay.name());
        press(&mut h, After::Off.name());
        assert_eq!(r.state().after, After::Off);
    }

    #[test]
    fn the_window_goes_the_cloning_stays() {
        let mut v = chosen();
        let r = at(&v, Phase::Copy, 20 * GB);
        v.show(r.clone());
        drop(window(v));
        assert!(!r.stopped() && !r.over());
        let mut h = window(View::of(r.clone()));
        assert!(has(&h, tr("dcl_s_copy")));
        r.end(fine());
        h.step();
        assert!(has(&h, tr("dcl_r_whole")));
    }

    #[test]
    fn what_is_beyond_the_end_moves_into_the_gaps() {
        assert_eq!(fit(&[0..10, 20..30, 90..100], 50), [0..10, 10..20, 20..30]);
        assert_eq!(fit(&[5..10, 40..70], 50), [0..5, 5..10, 10..25, 40..50]);
        assert_eq!(fit(&[5..10, 20..30], 50), [5..10, 20..30]);
    }

    /// A partition of unknown use counts whole; with none known there is no sum.
    #[test]
    fn what_is_in_use_is_known_with_an_unread_partition() {
        let p = |used| Piece { start: 0, len: 16, fs: None, used, needs: 16, map: Arc::default() };
        assert_eq!(in_use(&[p(Some(5)), p(None)]), Some(21));
        assert_eq!(in_use(&[p(None)]), None);
    }

    /// Pictures of the window: SC_PICS=<folder> cargo test -p ext_disk_clone pictures -- --ignored
    #[test]
    #[ignore]
    fn pictures() {
        let dir = PathBuf::from(std::env::var_os("SC_PICS").unwrap());
        sc_net::testing::host();
        for (w, height) in [(900.0, 640.0), (760.0, 560.0), (420.0, 320.0)] {
            let mut h = Harness::new(A(view()), (w, height));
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
            h.app.0.to = Some(Pick { disk: 2, part: None });
            h.app.0.tidy = true;
            let v = &h.app.0;
            let r = at(v, Phase::Copy, 40 * GB);
            r.fault(Phase::Copy, 30 * GB, 4096);
            let begun = Running::new(v.task().unwrap());
            begun.step(Step::Prepare);
            let tidy = at(v, Phase::Verify, u64::MAX);
            tidy.step(Step::Tidy);
            let (again, fine, bad) = (at(v, Phase::Verify, 40 * GB), ended(v, Vec::new()), ended(v, vec![3 * GB..3 * GB + 1024, 70 * GB..70 * GB + 4096]));
            let failed = Running::new(v.task().unwrap());
            failed.end(Err(Fail::Gone));
            for (r, name) in [(begun, "5a"), (r, "5"), (again, "5v"), (tidy, "5t"), (fine, "6"), (bad, "6bad"), (failed, "6fail")] {
                h.app.0.running = Some(r);
                (0..4).for_each(|_| h.step());
                shot(&mut h, name);
            }
            h.app.0.running = Some(at(&h.app.0, Phase::Copy, 40 * GB));
            h.app.0.asking_stop = true;
            h.step();
            shot(&mut h, "5stop");
        }
    }
}
