//! The window: its state, and what connects the pages.

use crate::act::{self, Answer, Class, Report, Summary};
use crate::groups::{Group, Index, Kind, Skipped, Wanted};
use crate::overview::Matrix;
use crate::pair::Pair;
use crate::scan::{self, lock, Found, Opts, Phase, State};
use crate::settings::{Order, Settings};
use crate::start::{Count, Samples};
use guirust::image::Image;
use guirust::ui::Ui;
use sc_api::{look, tr, trf, Outcome, Pane};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Folders,
    Results,
    Overview,
    Unreadable,
}

/// Where the settings and the skipped groups are kept.
pub struct Store {
    pub settings: PathBuf,
    pub skipped: PathBuf,
}

/// The finished search and what was done with it.
pub struct Search {
    pub found: Found,
    pub index: Index,
    pub thumbs: Vec<Option<Arc<Image>>>,
    pub roots: Vec<PathBuf>,
    across: bool,
    /// Marked or unmarked by hand.
    by_hand: HashMap<usize, bool>,
    /// Kept by hand.
    pinned: HashSet<usize>,
    gone: HashSet<usize>,
}

/// What came of the last action.
pub struct Outcomes {
    pub n: usize,
    pub bytes: u64,
    pub to_folder: bool,
    pub failed: Vec<(PathBuf, String)>,
    pub open: bool,
}

pub enum PickFor {
    Folder(usize),
    Rule(usize),
    Target,
}

pub struct View {
    pub set: Settings,
    pub store: Option<Store>,
    pub skipped: Skipped,
    pub tab: Tab,
    pub st: Option<Arc<State>>,
    /// Of the running search: its folders, and whether only between them.
    asked: (Vec<PathBuf>, bool),
    pub search: Option<Search>,
    pub all: Vec<Group>,
    /// Indices in `all`: those of the chosen folders, in the chosen order.
    pub shown: Vec<usize>,
    pub marked: HashSet<usize>,
    /// Two folders picked in the overview.
    pub filter: Option<(PathBuf, PathBuf)>,
    /// The group (in `shown`) and the picture in it (0: the one kept).
    pub at: (usize, usize),
    /// Bring the chosen rows into view.
    pub reveal: bool,
    pub pair: Pair,
    pub matrix: Matrix,
    pub samples: Samples,
    pub count: Count,
    pub drag_rule: Option<usize>,
    answer: Option<Answer>,
    report: Option<(Arc<Mutex<Report>>, bool)>,
    pub outcomes: Option<Outcomes>,
    /// The open folder dialog: what it is for, and its answer.
    picking: Option<(PickFor, Arc<Mutex<Option<PathBuf>>>)>,
    pub out: Option<Outcome>,
}

impl View {
    /// With the folders that were marked; without any, those of the last time, else `here`.
    pub fn open(marked: &[PathBuf], here: &Path) -> View {
        let file = sc_api::host().config_file;
        let store = Store { settings: file("image_dupes.ini"), skipped: file("image_dupes_skipped.txt") };
        let mut set = Settings::read(&std::fs::read_to_string(&store.settings).unwrap_or_default());
        let text = |p: &Path| p.to_string_lossy().into_owned();
        if !marked.is_empty() {
            set.folders = marked.iter().map(|p| text(p)).collect();
            set.primary = None;
        } else if set.dirs().is_empty() {
            set.folders = vec![text(here)];
            set.primary = None;
        }
        let mut v = View::with(set);
        v.skipped = Skipped::read(&std::fs::read_to_string(&store.skipped).unwrap_or_default());
        v.store = Some(store);
        v
    }

    pub fn with(set: Settings) -> View {
        View {
            set,
            store: None,
            skipped: Skipped::default(),
            tab: Tab::Folders,
            st: None,
            asked: Default::default(),
            search: None,
            all: Vec::new(),
            shown: Vec::new(),
            marked: HashSet::new(),
            filter: None,
            at: (0, 1),
            reveal: false,
            pair: Pair::default(),
            matrix: Matrix::default(),
            samples: Samples::default(),
            count: Count::default(),
            drag_rule: None,
            answer: None,
            report: None,
            outcomes: None,
            picking: None,
            out: None,
        }
    }

    fn save(&self) {
        if let Some(s) = &self.store {
            // A read-only folder: the choices last as long as the window.
            let _ = std::fs::write(&s.settings, self.set.write());
        }
    }

    pub fn start(&mut self) {
        self.save();
        let roots = self.set.dirs();
        let across = self.set.across && roots.len() > 1;
        let o = Opts { roots: roots.clone(), recursive: self.set.recursive, min_side: self.set.min_side, turned: self.set.turned, crops: self.set.crops, across };
        let st = Arc::new(State::default());
        let s2 = st.clone();
        std::thread::spawn(move || {
            scan::run(o, s2);
            (sc_api::host().request_repaint)();
        });
        self.st = Some(st);
        self.asked = (roots, across);
        self.search = None;
        self.outcomes = None;
        self.filter = None;
        self.regroup();
    }

    pub fn stop(&mut self) {
        if let Some(st) = self.st.take() {
            st.cancel.store(true, Relaxed);
        }
    }

    /// Takes the finished search.
    fn collect(&mut self) {
        let Some(mut found) = self.st.as_ref().and_then(|st| lock(&st.found).take()) else { return };
        self.st = None;
        let (roots, across) = std::mem::take(&mut self.asked);
        self.show(&mut found, roots, across);
    }

    pub fn show(&mut self, found: &mut Found, roots: Vec<PathBuf>, across: bool) {
        let mut found = std::mem::take(found);
        // Taken: the pixels live in the image only.
        let thumbs = found.pics.iter_mut().map(|p| p.thumb.take().filter(|t| t.0 > 0).map(|(w, h, px)| Arc::new(Image::from_rgba(w as usize, h as usize, &px)))).collect();
        let index = Index::new(&found);
        self.search = Some(Search { found, index, thumbs, roots, across, by_hand: HashMap::new(), pinned: HashSet::new(), gone: HashSet::new() });
        self.tab = Tab::Results;
        (self.all, self.shown, self.at) = (Vec::new(), Vec::new(), (0, 1));
        self.regroup();
    }

    /// The root whose pictures all stay.
    fn primary(&self) -> Option<usize> {
        let s = self.search.as_ref()?;
        let p = self.set.folders.get(self.set.primary?)?;
        s.roots.iter().position(|r| r == Path::new(p.trim()))
    }

    /// The picture that is chosen, and the one that stays in its group.
    pub fn chosen(&self) -> Option<(usize, Option<usize>)> {
        let g = &self.all[*self.shown.get(self.at.0)?];
        Some((g.kept, self.at.1.checked_sub(1).and_then(|k| g.members.get(k)).map(|m| m.pic)))
    }

    /// Makes the groups anew after anything they depend on changed.
    pub fn regroup(&mut self) {
        let was = self.chosen();
        let Some(s) = &self.search else {
            (self.all, self.shown, self.marked) = Default::default();
            return;
        };
        let primary = self.primary();
        let w = Wanted { score: self.set.score, rules: &self.set.rules, primary, across: s.across, pinned: &s.pinned, skipped: &self.skipped, gone: &s.gone };
        self.all = s.index.groups(&s.found, &w);
        self.marked.clear();
        for m in self.all.iter().flat_map(|g| &g.members) {
            if primary != Some(s.found.pics[m.pic].root) && s.by_hand.get(&m.pic).copied().unwrap_or(m.rel.kind.is_copy()) {
                self.marked.insert(m.pic);
            }
        }
        self.arrange();
        // The same picture stays chosen while it is there.
        if let Some((kept, pic)) = was {
            let pic = pic.unwrap_or(kept);
            let place = self.shown.iter().enumerate().find_map(|(k, &g)| {
                let g = &self.all[g];
                if g.kept == pic { Some((k, 0)) } else { g.members.iter().position(|m| m.pic == pic).map(|m| (k, m + 1)) }
            });
            if let Some(p) = place {
                self.at = p;
            }
        }
        self.clamp();
        self.reveal = true;
        self.matrix.clear();
    }

    fn clamp(&mut self) {
        self.at.0 = self.at.0.min(self.shown.len().saturating_sub(1));
        let n = self.shown.get(self.at.0).map_or(0, |&g| self.all[g].members.len());
        self.at.1 = self.at.1.min(n);
    }

    /// Which groups are shown, in which order.
    pub fn arrange(&mut self) {
        let Some(s) = &self.search else { return };
        let pics = |g: &Group| std::iter::once(g.kept).chain(g.members.iter().map(|m| m.pic)).map(|i| &s.found.pics[i]).collect::<Vec<_>>();
        let has = |g: &Group, (a, b): &(PathBuf, PathBuf)| {
            let dirs: Vec<Option<&Path>> = pics(g).iter().map(|p| p.path.parent()).collect();
            let n = |d: &Path| dirs.iter().filter(|x| **x == Some(d)).count();
            if a == b { n(a) > 1 } else { n(a) > 0 && n(b) > 0 }
        };
        let mut v: Vec<usize> = (0..self.all.len()).filter(|&g| self.filter.as_ref().is_none_or(|f| has(&self.all[g], f))).collect();
        let bytes = |g: usize| std::cmp::Reverse(self.space(&self.all[g]));
        match self.set.order {
            Order::Space => v.sort_by_key(|&g| bytes(g)),
            Order::Count => v.sort_by_key(|&g| (std::cmp::Reverse(self.all[g].members.len()), bytes(g))),
            Order::Folder => v.sort_by(|&a, &b| s.found.pics[self.all[a].kept].path.cmp(&s.found.pics[self.all[b].kept].path)),
            // The newest first.
            Order::Date => v.sort_by_key(|&g| std::cmp::Reverse(pics(&self.all[g]).iter().filter_map(|p| p.modified).max())),
        }
        self.shown = v;
        self.clamp();
    }

    /// Size of a group without the picture that stays.
    pub fn space(&self, g: &Group) -> u64 {
        self.search.as_ref().map_or(0, |s| g.members.iter().map(|m| s.found.pics[m.pic].bytes).sum())
    }

    pub fn stays(&self, pic: usize) -> bool {
        self.search.as_ref().is_some_and(|s| self.primary() == Some(s.found.pics[pic].root))
    }

    pub fn mark(&mut self, pic: usize, on: bool) {
        if self.stays(pic) {
            return;
        }
        if let Some(s) = &mut self.search {
            s.by_hand.insert(pic, on);
        }
        if on {
            self.marked.insert(pic);
        } else {
            self.marked.remove(&pic);
        }
    }

    pub fn unmark_all(&mut self) {
        for i in std::mem::take(&mut self.marked) {
            self.mark(i, false);
        }
    }

    pub fn keep(&mut self, pic: usize) {
        // One picture of a group is kept: those kept by hand before make room.
        let group: Vec<usize> = self.all.iter().find(|g| g.kept == pic || g.members.iter().any(|m| m.pic == pic)).map(|g| std::iter::once(g.kept).chain(g.members.iter().map(|m| m.pic)).collect()).unwrap_or_default();
        if let Some(s) = &mut self.search {
            s.pinned.retain(|i| !group.contains(i));
            s.pinned.insert(pic);
        }
        self.regroup();
    }

    /// The chosen group is no group of duplicates, now and in later searches.
    pub fn skip(&mut self) {
        let (Some(s), Some(&g)) = (&self.search, self.shown.get(self.at.0)) else { return };
        let g = &self.all[g];
        let paths: Vec<PathBuf> = std::iter::once(g.kept).chain(g.members.iter().map(|m| m.pic)).map(|i| s.found.pics[i].path.clone()).collect();
        if let Some(st) = &self.store {
            use std::io::Write;
            let line = Skipped::line(paths.iter().map(PathBuf::as_path));
            // Not written: skipped until the window closes.
            let _ = std::fs::OpenOptions::new().create(true).append(true).open(&st.skipped).and_then(|mut f| f.write_all(line.as_bytes()));
        }
        self.skipped.add(paths.into_iter());
        self.at.1 = 1;
        self.regroup();
    }

    pub fn forget_skipped(&mut self) {
        if let Some(st) = &self.store {
            let _ = std::fs::remove_file(&st.skipped);
        }
        self.skipped = Skipped::default();
        self.regroup();
    }

    /// The marked pictures, each with what it is to the one that stays.
    pub fn plan(&self) -> Vec<(usize, Class)> {
        let Some(s) = &self.search else { return Vec::new() };
        let px = |i: usize| u64::from(s.found.pics[i].w) * u64::from(s.found.pics[i].h);
        let mut out = Vec::new();
        for g in &self.all {
            for m in g.members.iter().filter(|m| self.marked.contains(&m.pic)) {
                let of = m.of.unwrap_or(g.kept);
                let class = if !m.rel.kind.is_copy() {
                    Class::Similar
                } else if px(m.pic) > px(of) {
                    Class::Higher
                } else if px(m.pic) < px(of) || m.rel.kind == Kind::Worse {
                    Class::Lower
                } else if s.found.pics[m.pic].path.file_name() != s.found.pics[of].path.file_name() {
                    Class::Renamed
                } else {
                    Class::Duplicate
                };
                out.push((m.pic, class));
            }
        }
        out
    }

    pub fn idle(&self) -> bool {
        self.answer.is_none() && self.report.is_none()
    }

    fn target(&self) -> Option<PathBuf> {
        self.set.to_folder.then(|| self.set.target.trim().into())
    }

    /// Asks before the marked pictures go.
    pub fn ask(&mut self) {
        let Some(s) = &self.search else { return };
        let mut sums = [(0, 0); 5];
        for (i, class) in self.plan() {
            let k = act::CLASSES.iter().position(|c| c.0 == class).unwrap_or(0);
            sums[k].0 += 1;
            sums[k].1 += s.found.pics[i].bytes;
        }
        let answer = Answer::default();
        self.out = Some(Outcome::Window(Box::new(Summary { sums, to: self.target(), renamed: true, answer: answer.clone() })));
        self.answer = Some(answer);
    }

    fn poll_answer(&mut self) {
        let Some((go, renamed)) = self.answer.as_ref().and_then(|a| *lock(a)) else { return };
        self.answer = None;
        let Some(s) = &self.search else { return };
        if go {
            let files = self.plan().into_iter().filter(|p| renamed || p.1 != Class::Renamed).map(|p| s.found.pics[p.0].path.clone()).collect();
            self.go(files);
        }
    }

    pub fn go(&mut self, files: Vec<PathBuf>) {
        let report = Arc::new(Mutex::new(Report::default()));
        let label = trf(if self.set.to_folder { "dup_move_job" } else { "dup_job" }, &[&sc_api::grouped(files.len() as u64)]);
        self.out = Some(Outcome::Job { label, open: None, work: act::work(files, self.target(), report.clone()) });
        self.report = Some((report, self.set.to_folder));
        self.outcomes = None;
    }

    fn poll_report(&mut self) {
        let Some((r, to_folder)) = &self.report else { return };
        if !lock(r).finished {
            return;
        }
        let Report { done, failed, .. } = std::mem::take(&mut *lock(r));
        let to_folder = *to_folder;
        self.report = None;
        let Some(s) = &mut self.search else { return };
        let done: HashSet<PathBuf> = done.into_iter().collect();
        let gone: Vec<usize> = (0..s.found.pics.len()).filter(|&i| done.contains(&s.found.pics[i].path)).collect();
        let bytes = gone.iter().map(|&i| s.found.pics[i].bytes).sum();
        self.outcomes = Some(Outcomes { n: gone.len(), bytes, to_folder, failed, open: false });
        s.gone.extend(gone);
        self.regroup();
    }

    pub fn browse(&mut self, what: PickFor) {
        let from = match &what {
            PickFor::Folder(i) => self.set.folders.get(*i).cloned(),
            PickFor::Target => Some(self.set.target.clone()),
            PickFor::Rule(i) => match self.set.rules.get(*i) {
                Some(crate::groups::Rule::Folder(d)) => Some(d.to_string_lossy().into_owned()),
                _ => None,
            },
        };
        let answer = Arc::new(Mutex::new(None));
        sc_base::pick::folder(Path::new(from.unwrap_or_default().trim()), answer.clone(), sc_api::host().request_repaint);
        self.picking = Some((what, answer));
    }

    /// The rows of the folders or the rules changed: an open dialog's answer has no place.
    pub fn forget_pick(&mut self) {
        self.picking = None;
    }

    /// The folder dialog answered.
    fn poll_pick(&mut self) {
        let Some(dir) = self.picking.as_ref().and_then(|p| lock(&p.1).take()) else { return };
        let text = dir.to_string_lossy().into_owned();
        match self.picking.take() {
            Some((PickFor::Folder(i), _)) => {
                if let Some(f) = self.set.folders.get_mut(i) {
                    *f = text;
                }
            }
            Some((PickFor::Rule(i), _)) => {
                if let Some(crate::groups::Rule::Folder(d)) = self.set.rules.get_mut(i) {
                    *d = dir;
                    self.regroup();
                }
            }
            Some((PickFor::Target, _)) => self.set.target = text,
            None => {}
        }
    }

    fn tabs(&mut self, ui: &mut Ui) {
        let Some(s) = &self.search else {
            self.tab = Tab::Folders;
            return;
        };
        let n = |key: &'static str, n: usize| format!("{} {}", tr(key), sc_api::grouped(n as u64));
        let mut tabs = vec![(Tab::Folders, tr("dup_folders").to_string()), (Tab::Results, n("dup_results", self.all.len())), (Tab::Overview, tr("dup_overview").into())];
        if !s.found.unreadable.is_empty() {
            tabs.push((Tab::Unreadable, n("dup_unreadable", s.found.unreadable.len())));
        }
        let mut k = tabs.iter().position(|t| t.0 == self.tab).unwrap_or(0);
        let titles: Vec<&str> = tabs.iter().map(|t| t.1.as_str()).collect();
        look::tabs(ui, "dup_ui_tabs", &mut k, &titles);
        self.tab = tabs[k].0;
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.stop();
        self.save();
    }
}

impl Pane for View {
    fn title(&self) -> String {
        tr("dup_title").into()
    }
    fn size(&self) -> (f32, f32) {
        (1100.0, 720.0)
    }
    fn ui(&mut self, ui: &mut Ui) {
        if self.st.as_ref().is_some_and(|s| *lock(&s.phase) == Phase::Done) {
            self.collect();
        }
        self.poll_answer();
        self.poll_report();
        self.poll_pick();
        if self.st.is_some() {
            self.progress_page(ui);
            ui.repaint_handle().request_after(Duration::from_millis(150));
            return;
        }
        self.tabs(ui);
        match self.tab {
            Tab::Folders => self.start_page(ui),
            Tab::Results => self.results_page(ui),
            Tab::Overview => self.overview_page(ui),
            Tab::Unreadable => self.unreadable_page(ui),
        }
    }
    fn busy(&self) -> bool {
        self.st.is_some()
    }
    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
}
