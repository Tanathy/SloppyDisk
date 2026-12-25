//! Native extension (sc_api): duplicate pictures. Finds copies whatever their size,
//! format or noise, tells them from look-alikes whose content differs (the changed
//! part framed), finds cut-outs, and keeps the best of each group (most pixels).

mod compare;
mod pick;
mod scan;

use compare::Verdict;
use guirust::geom::{pos, vec2, Color, Rect};
use guirust::image::Image;
use guirust::paint::Painter;
use guirust::ui::{RichText, ScrollArea, Sense, TextEdit, Ui};
use sc_api::{look, tr, trf, Command, Ctx, JobProgress, Outcome, Pane, Plugin};
use scan::{Phase, State};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Dupes;

sc_api::export!(Dupes);

impl Plugin for Dupes {
    fn id(&self) -> &'static str {
        "dupes"
    }
    fn name(&self) -> String {
        tr("dup_name").into()
    }
    fn description(&self) -> String {
        tr("dup_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "dup_open", keys: "" }]
    }
    fn context_items(&self, targets: &[PathBuf]) -> Vec<usize> {
        if !targets.is_empty() && targets.iter().all(|t| t.is_dir()) { vec![0] } else { Vec::new() }
    }
    fn run(&self, _cmd: &str, ctx: &Ctx) -> Outcome {
        // Marked folders, else the panel's folder.
        let dirs: Vec<PathBuf> = ctx.selected.iter().filter(|p| p.is_dir()).cloned().collect();
        let roots = if dirs.is_empty() { vec![ctx.dir.to_path_buf()] } else { dirs };
        Outcome::Window(Box::new(View::new(roots)))
    }
}

/// Grouping strictness: largest hash distance, label.
const LEVELS: [(u32, &str); 3] = [(3, "dup_level_exact"), (8, "dup_level_close"), (14, "dup_level_loose")];

/// Gallery: a tile is a picture square with a caption strip under it.
const TILE: f32 = 152.0;
const CAPTION: f32 = 24.0;
const GAP: f32 = 8.0;
const HEADER: f32 = 30.0;
/// Height kept under the large picture for its details.
const INFO: f32 = 150.0;
/// Longest side of the large picture's decode.
const BIG: u32 = 1600;

struct Row {
    m: scan::Member,
    img: Option<Arc<Image>>,
    marked: bool,
}

struct View {
    /// 0: where to search, 1: results.
    tab: usize,
    /// Folders to search, editable; starts with the panel's.
    roots: Vec<String>,
    /// A search has finished: the results tab has something to say.
    searched: bool,
    recursive: bool,
    crops: bool,
    level: usize,
    st: Option<Arc<State>>,
    groups: Vec<Vec<Row>>,
    out: Option<Outcome>,
    failed: usize,
    rules: Rules,
    /// 0: recycle bin, 1: move to `target`.
    action: usize,
    target: String,
    /// The answer of the open question window: include the renamed copies?
    asked: Option<Arc<Mutex<Option<bool>>>>,
    /// The picture shown large beside the gallery.
    sel: Option<PathBuf>,
    /// Its full decode: asked for, arrived from the thread, shown.
    big_for: Option<PathBuf>,
    big_in: Arc<Mutex<Option<Decoded>>>,
    big: Option<(PathBuf, Arc<Image>)>,
    /// The open folder dialog: the row it fills, and its answer.
    picking: Option<(usize, Arc<Mutex<Option<PathBuf>>>)>,
}

/// A decoded picture from a thread: path, width, height, RGBA.
type Decoded = (PathBuf, u32, u32, Vec<u8>);

/// What is marked on its own.
#[derive(Clone, Copy, PartialEq)]
struct Rules {
    smaller: bool,
    same: bool,
    ask_renamed: bool,
}

impl View {
    fn new(roots: Vec<PathBuf>) -> Self {
        let target = roots.first().map(|r| r.join("Duplicates").to_string_lossy().into_owned()).unwrap_or_default();
        let rules = Rules { smaller: true, same: true, ask_renamed: true };
        let roots = roots.iter().map(|r| r.to_string_lossy().into_owned()).collect();
        View { tab: 0, roots, searched: false, recursive: true, crops: false, level: 1, st: None, groups: Vec::new(), out: None, failed: 0, rules, action: 0, target, asked: None, sel: None, big_for: None, big_in: Arc::default(), big: None, picking: None }
    }

    fn phase(&self) -> Option<Phase> {
        self.st.as_ref().and_then(|s| *s.phase.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn running(&self) -> bool {
        self.st.is_some() && self.phase() != Some(Phase::Done)
    }

    /// The listed folders that exist.
    fn dirs(&self) -> Vec<PathBuf> {
        self.roots.iter().map(|r| PathBuf::from(r.trim())).filter(|p| p.is_dir()).collect()
    }

    fn start(&mut self) {
        let st = Arc::new(State::default());
        let o = scan::Opts { roots: self.dirs(), recursive: self.recursive, max_dist: LEVELS[self.level].0, crops: self.crops };
        let s2 = st.clone();
        std::thread::spawn(move || scan::run(o, s2));
        self.st = Some(st);
        self.groups.clear();
    }

    /// Takes the finished groups: copies are marked, look-alikes and cut-outs are not.
    fn collect(&mut self) {
        let Some(st) = &self.st else { return };
        let groups = std::mem::take(&mut *st.groups.lock().unwrap_or_else(|e| e.into_inner()));
        self.failed = st.failed.load(Ordering::Relaxed);
        self.groups = groups
            .into_iter()
            .map(|g| {
                g.members
                    .into_iter()
                    .map(|mut m| {
                        // Taken: the pixels live in the image only.
                        let img = m.thumb.take().map(|(w, h, px)| Arc::new(Image::from_rgba(w as usize, h as usize, &px)));
                        Row { m, img, marked: false }
                    })
                    .collect()
            })
            .collect();
        self.st = None;
        self.searched = true;
        self.tab = 1;
        self.remark();
        self.keep_selection();
    }

    /// The selection follows the list: the first picture when its own is gone.
    fn keep_selection(&mut self) {
        let here = self.sel.as_ref().is_some_and(|s| self.groups.iter().flatten().any(|r| &r.m.path == s));
        if !here {
            self.sel = self.groups.first().map(|g| g[0].m.path.clone());
        }
    }

    /// Decodes the selected picture large on a thread; the thumbnail stands in until it arrives.
    fn load_big(&mut self) {
        if let Some((p, w, h, px)) = self.big_in.lock().unwrap_or_else(|e| e.into_inner()).take() {
            if self.sel.as_ref() == Some(&p) {
                self.big = Some((p, Arc::new(Image::from_rgba(w as usize, h as usize, &px))));
            }
        }
        if self.big_for == self.sel {
            return;
        }
        self.big_for = self.sel.clone();
        self.big = None;
        let Some(p) = self.sel.clone() else { return };
        let slot = self.big_in.clone();
        std::thread::spawn(move || {
            let Some(img) = scan::open(&p) else { return };
            let t = img.thumbnail(BIG, BIG).to_rgba8();
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((p, t.width(), t.height(), t.into_raw()));
            (sc_api::host().request_repaint)();
        });
    }

    fn remark(&mut self) {
        let r = self.rules;
        for g in &mut self.groups {
            for x in g.iter_mut() {
                x.marked = match x.m.verdict {
                    Some(Verdict::Worse) => r.smaller,
                    Some(Verdict::Same) => r.same,
                    _ => false,
                };
            }
        }
    }

    /// Marked copies of the same size under another name than their original's.
    fn renamed(&self) -> Vec<PathBuf> {
        let mut v = Vec::new();
        for g in &self.groups {
            for x in g.iter().filter(|x| x.marked && matches!(x.m.verdict, Some(Verdict::Same))) {
                let o = &g[x.m.dup_of.unwrap_or(0)].m;
                if (o.w, o.h) == (x.m.w, x.m.h) && o.path.file_name() != x.m.path.file_name() {
                    v.push(x.m.path.clone());
                }
            }
        }
        v
    }

    fn run_action(&mut self) {
        let marked = self.marked();
        if marked.is_empty() {
            return;
        }
        let n = marked.len().to_string();
        self.out = Some(if self.action == 0 {
            Outcome::Job { label: trf("dup_job", &[&n]), open: None, work: Box::new(move |p| trash(&marked, p)) }
        } else {
            let to = PathBuf::from(self.target.trim());
            Outcome::Job { label: trf("dup_move_job", &[&n]), open: None, work: Box::new(move |p| move_to(&marked, &to, p)) }
        });
        for g in &mut self.groups {
            g.retain(|r| !r.marked);
        }
        self.groups.retain(|g| g.len() > 1);
        self.keep_selection();
    }

    /// Runs the action, first asking about renamed copies when the rules say so.
    fn act(&mut self) {
        let renamed = self.renamed();
        if !self.rules.ask_renamed || renamed.is_empty() {
            return self.run_action();
        }
        let answer = Arc::new(Mutex::new(None));
        self.asked = Some(answer.clone());
        self.out = Some(Outcome::Window(Box::new(Ask { files: renamed, answer, done: false })));
    }

    /// The folder dialog answered: its folder goes into the row it was opened for.
    fn poll_pick(&mut self) {
        let Some((i, a)) = &self.picking else { return };
        let Some(dir) = a.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        if let Some(r) = self.roots.get_mut(*i) {
            *r = dir.to_string_lossy().into_owned();
        }
        self.picking = None;
    }

    /// The question window answered: renamed copies stay marked or not, then the action runs.
    fn poll_answer(&mut self) {
        let Some(a) = &self.asked else { return };
        let Some(yes) = *a.lock().unwrap_or_else(|e| e.into_inner()) else { return };
        self.asked = None;
        if !yes {
            let renamed = self.renamed();
            self.groups.iter_mut().flatten().filter(|r| renamed.contains(&r.m.path)).for_each(|r| r.marked = false);
        }
        self.run_action();
    }

    fn marked(&self) -> Vec<PathBuf> {
        self.groups.iter().flatten().filter(|r| r.marked).map(|r| r.m.path.clone()).collect()
    }

    fn search_tab(&mut self, ui: &mut Ui) {
        let running = self.running();
        let (mut drop, mut browse) = (None, None);
        let add = look::heading(ui, tr("dup_folders"), |ui| {
            ui.set_enabled(!running);
            ui.button(tr("dup_add_folder")).clicked
        });
        if !self.roots.is_empty() {
            look::card(ui, |ui| {
                ui.set_enabled(!running);
                for (i, r) in self.roots.iter_mut().enumerate() {
                    look::line(ui, |ui| {
                        ui.right_to_left(|ui| {
                            if ui.small_button("×").clicked {
                                drop = Some(i);
                            }
                            if ui.button(tr("dup_browse")).clicked {
                                browse = Some(i);
                            }
                            let w = ui.available_width();
                            TextEdit::new(r).width(w).show(ui);
                        });
                    });
                }
            });
        }
        if let Some(i) = drop {
            self.roots.remove(i);
            self.picking = None;
        }
        if let Some(i) = browse {
            let answer = Arc::new(Mutex::new(None));
            self.picking = Some((i, answer.clone()));
            pick::folder(Path::new(self.roots[i].trim()), answer, sc_api::host().request_repaint);
        }
        if add {
            self.roots.push(String::new());
        }
        look::section(ui, tr("dup_compare"), |ui| {
            ui.set_enabled(!running);
            look::row(ui, tr("dup_match"), |ui| {
                let w = ui.available_width();
                ui.combo_box("dup_level", tr(LEVELS[self.level].1), w, |ui| {
                    for (i, l) in LEVELS.iter().enumerate() {
                        ui.selectable_value(&mut self.level, i, tr(l.1));
                    }
                });
            });
            look::row(ui, "", |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.recursive, tr("dup_subfolders"));
                    ui.checkbox(&mut self.crops, tr("dup_crops"));
                });
            });
        });
        let ready = !self.dirs().is_empty();
        let (state, part) = self.progress();
        look::footer(ui, |ui| {
            if running {
                if ui.button(tr("dup_stop")).clicked {
                    if let Some(st) = &self.st {
                        st.cancel.store(true, Ordering::Relaxed);
                    }
                    self.st = None;
                }
                beside(ui, |ui| {
                    ui.label_dim(&state);
                    if let Some(p) = part {
                        ui.progress_bar(p, None);
                    }
                });
            } else if look::main_button(ui, tr("dup_start"), ready).clicked {
                self.start();
            }
        });
        if running {
            ui.repaint_handle().request_after(Duration::from_millis(150));
        }
    }

    /// What the search is doing, and how far it is where that is known.
    fn progress(&self) -> (String, Option<f32>) {
        let Some(st) = &self.st else { return Default::default() };
        let (d, t) = (st.done.load(Ordering::Relaxed), st.total.load(Ordering::Relaxed));
        let key = match self.phase() {
            Some(Phase::Listing) | None => return (format!("{}  {}", tr("dup_listing"), trf("dup_found_files", &[&t.to_string()])), None),
            Some(Phase::Hashing) => "dup_hashing",
            Some(Phase::Crops) => "dup_searching_crops",
            Some(Phase::Comparing) | Some(Phase::Done) => "dup_comparing",
        };
        (format!("{}  {d} / {t}", tr(key)), Some(d as f32 / t.max(1) as f32))
    }

    fn results(&mut self, ui: &mut Ui) {
        if !self.searched {
            return;
        }
        ui.add_space(look::GAP);
        if self.failed > 0 {
            ui.label_wrapped(&trf("dup_failed", &[&self.failed.to_string()]));
        }
        if self.groups.is_empty() {
            ui.label(tr("dup_none"));
            return;
        }
        let before = self.rules;
        look::card(ui, |ui| {
            for (on, key) in [(&mut self.rules.smaller, "dup_rule_smaller"), (&mut self.rules.same, "dup_rule_same"), (&mut self.rules.ask_renamed, "dup_rule_ask")] {
                look::line(ui, |ui| ui.checkbox(on, tr(key)));
            }
        });
        if self.rules != before {
            self.remark();
        }
        let marked = self.marked();
        let bytes: u64 = self.groups.iter().flatten().filter(|r| r.marked).map(|r| r.m.bytes).sum();
        let sum = trf("dup_summary", &[&self.groups.len().to_string(), &marked.len().to_string(), &(sc_api::host().fmt_size)(bytes)]);
        let unmark = look::heading(ui, &sum, |ui| {
            ui.set_enabled(!marked.is_empty());
            ui.button(tr("dup_unmark")).clicked
        });
        if unmark {
            self.groups.iter_mut().flatten().for_each(|r| r.marked = false);
        }
        // The rest of the window: the gallery, and beside it the selected picture large.
        let mut area = ui.available_rect();
        area.max.y = (area.max.y - look::footer_height(ui)).max(area.min.y + TILE);
        let side = if area.width() >= 720.0 { (area.width() * 0.42).clamp(300.0, 900.0) } else { 0.0 };
        let split = if side > 0.0 { area.right() - side - sc_api::layout().gap } else { area.right() };
        ui.scope_at(Rect::from_min_max(area.min, pos(split, area.bottom())), "dup_gallery", |ui| look::card_fill(ui, 0.0, GAP, |ui| self.gallery(ui)));
        if side > 0.0 {
            self.load_big();
            ui.scope_at(Rect::from_min_max(pos(area.right() - side, area.top()), area.max), "dup_preview", |ui| look::card_fill(ui, 0.0, GAP, |ui| self.preview(ui)));
        }
        ui.allocate(area.size());
        look::footer(ui, |ui| {
            let ready = !marked.is_empty() && self.asked.is_none() && (self.action == 0 || !self.target.trim().is_empty());
            if look::main_button(ui, tr("dup_run"), ready).clicked {
                self.act();
            }
            beside(ui, |ui| {
                let names = ["dup_act_trash", "dup_act_move"];
                ui.combo_box("dup_action", tr(names[self.action]), 200.0, |ui| {
                    for (i, k) in names.iter().enumerate() {
                        ui.selectable_value(&mut self.action, i, tr(k));
                    }
                });
                if self.action == 1 {
                    let w = ui.available_width();
                    TextEdit::new(&mut self.target).width(w).show(ui);
                }
            });
        });
    }

    /// Every group as a row of tiles; a click picks the picture shown large.
    fn gallery(&mut self, ui: &mut Ui) {
        let (c, lay) = (sc_api::palette(), sc_api::layout());
        let sel = self.sel.clone();
        let mut pick = None;
        ScrollArea::vertical().id("dup_list").show(ui, |ui| {
            let w = ui.available_width();
            let cols = (((w + GAP) / (TILE + GAP)) as usize).max(1);
            let clip = ui.clip_rect();
            // Only what is in view is drawn; the rest just takes its room.
            let seen = |ui: &Ui, h: f32| ui.cursor().y + h >= clip.top() && ui.cursor().y <= clip.bottom();
            for (gi, g) in self.groups.iter_mut().enumerate() {
                let head = seen(ui, HEADER);
                let hr = ui.allocate(vec2(w, HEADER));
                if head {
                    let keep = &g[0].m;
                    let text = trf("dup_group", &[&(gi + 1).to_string(), &format!("{} × {}", keep.w, keep.h)]);
                    ui.scope_at(hr, ("dup_head", gi), |ui| {
                        ui.label(RichText::new(text).strong());
                    });
                }
                let crops = crop_frames(g);
                for start in (0..g.len()).step_by(cols) {
                    let vis = seen(ui, TILE + CAPTION + GAP);
                    let row = ui.allocate(vec2(w, TILE + CAPTION + GAP));
                    if !vis {
                        continue;
                    }
                    for ri in start..(start + cols).min(g.len()) {
                        let r = &mut g[ri];
                        let x = row.left() + (ri - start) as f32 * (TILE + GAP);
                        let sq = Rect::from_min_size(pos(x, row.top()), vec2(TILE, TILE));
                        let resp = ui.interact(sq, ui.make_id(("dup_tile", gi, ri)), Sense::CLICK);
                        let p = ui.painter().clone();
                        if sel.as_ref() == Some(&r.m.path) {
                            p.rect(sq, lay.radius, ui.style().active_bg);
                        } else if resp.hovered {
                            p.rect(sq, lay.radius, ui.style().hover);
                        }
                        if let Some(img) = &r.img {
                            picture(&p, sq.shrink(6.0), img, &frames(r, &crops), c.error);
                        }
                        if resp.clicked {
                            pick = Some(r.m.path.clone());
                        }
                        let col = verdict_color(&r.m.verdict, &c);
                        let dims = format!("{} × {}", r.m.w, r.m.h);
                        ui.scope_at(Rect::from_min_size(pos(x, sq.bottom()), vec2(TILE, CAPTION)), ("dup_cap", gi, ri), |ui| {
                            ui.horizontal(|ui| {
                                if ri > 0 {
                                    ui.checkbox(&mut r.marked, "");
                                }
                                ui.label(RichText::new(dims).color(col));
                            });
                        });
                    }
                }
            }
        });
        if pick.is_some() {
            self.sel = pick;
        }
    }

    /// The selected picture large, with what the gallery has no room for.
    fn preview(&mut self, ui: &mut Ui) {
        let c = sc_api::palette();
        let Some(sel) = self.sel.clone() else { return };
        let Some((gi, ri)) = self.groups.iter().enumerate().find_map(|(gi, g)| g.iter().position(|r| r.m.path == sel).map(|ri| (gi, ri))) else { return };
        let g = &self.groups[gi];
        let of = g[ri].m.dup_of.filter(|k| *k > 0).and_then(|k| g.get(k)).map(|o| file_name(&o.m.path));
        let fr = frames(&g[ri], &crop_frames(g));
        let img = self.big.as_ref().filter(|(p, _)| *p == sel).map(|(_, i)| i.clone()).or_else(|| g[ri].img.clone());
        let r = ui.allocate(vec2(ui.available_width(), (ui.available_height() - INFO).max(TILE)));
        if let Some(img) = &img {
            picture(ui.painter(), r, img, &fr, c.error);
        }
        let row = &mut self.groups[gi][ri];
        ui.label_wrapped_color(&file_name(&row.m.path), c.text);
        ui.label_wrapped_color(&row.m.path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(), c.text_dim);
        ui.label(format!("{} × {}   {}", row.m.w, row.m.h, (sc_api::host().fmt_size)(row.m.bytes)));
        let text = match (&row.m.verdict, of) {
            (None, _) => tr("dup_keep").to_string(),
            (Some(Verdict::Same | Verdict::Worse), Some(of)) => trf("dup_copy_of", &[&of]),
            (Some(Verdict::Same), _) => tr("dup_same").to_string(),
            (Some(Verdict::Worse), _) => tr("dup_worse").to_string(),
            (Some(Verdict::Differs(_)), _) => tr("dup_differs").to_string(),
            (Some(Verdict::Crop(_)), _) => tr("dup_crop").to_string(),
        };
        ui.label_wrapped_color(&text, verdict_color(&row.m.verdict, &c));
        let mut go = false;
        ui.horizontal(|ui| {
            if ri > 0 {
                ui.checkbox(&mut row.marked, tr("dup_mark"));
            }
            go = ui.button(tr("dup_show")).clicked;
        });
        if go {
            self.out = row.m.path.parent().map(|d| Outcome::Navigate(d.to_path_buf()));
        }
    }
}

/// What is left of the footer's line, from its left edge.
fn beside(ui: &mut Ui, f: impl FnOnce(&mut Ui)) {
    let r = ui.available_rect();
    ui.scope_at(r, "beside", |ui| ui.horizontal(f));
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn verdict_color(v: &Option<Verdict>, c: &sc_api::Palette) -> Color {
    match v {
        None => c.accent_text(),
        Some(Verdict::Same | Verdict::Worse) => c.text_dim,
        Some(Verdict::Differs(_)) => c.error,
        Some(Verdict::Crop(_)) => c.warn,
    }
}

/// Where the group's cut-outs come from on the kept picture (0..1).
fn crop_frames(g: &[Row]) -> Vec<[f32; 4]> {
    g.iter().filter_map(|r| match r.m.verdict { Some(Verdict::Crop(a)) if a != [0.0, 0.0, 1.0, 1.0] => Some(a), _ => None }).collect()
}

/// The regions framed on a picture: the cut-outs on the kept one, the changed part on a look-alike.
fn frames(r: &Row, crops: &[[f32; 4]]) -> Vec<[f32; 4]> {
    match &r.m.verdict {
        None => crops.to_vec(),
        Some(Verdict::Differs(a)) => a.clone(),
        _ => Vec::new(),
    }
}

/// A picture fitted into `r`, with hairline frames around regions (0..1).
fn picture(p: &Painter, r: Rect, img: &Arc<Image>, frames: &[[f32; 4]], col: Color) {
    let k = (r.width() / img.w as f32).min(r.height() / img.h as f32);
    let (w, h) = (img.w as f32 * k, img.h as f32 * k);
    let ir = Rect::from_min_size(pos(r.center().x - w / 2.0, r.center().y - h / 2.0), vec2(w, h));
    p.image(ir, img, 255);
    for f in frames {
        let fr = Rect::from_min_max(pos(ir.left() + f[0] * w, ir.top() + f[1] * h), pos(ir.left() + f[2] * w, ir.top() + f[3] * h));
        p.stroke(fr, 0.0, 1.0, col);
    }
}

impl Pane for View {
    fn title(&self) -> String {
        tr("dup_title").into()
    }
    fn ui(&mut self, ui: &mut Ui) {
        if self.phase() == Some(Phase::Done) {
            self.collect();
        }
        self.poll_answer();
        self.poll_pick();
        let results = if self.searched { format!("{} {}", tr("dup_results"), self.groups.len()) } else { tr("dup_results").to_string() };
        look::tabs(ui, "dup_tabs", &mut self.tab, &[tr("dup_where"), &results]);
        if self.tab == 0 {
            self.search_tab(ui);
        } else {
            self.results(ui);
        }
    }
    fn busy(&self) -> bool {
        self.running()
    }
    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
}

/// Asks whether copies under another name go too.
struct Ask {
    files: Vec<PathBuf>,
    answer: Arc<Mutex<Option<bool>>>,
    done: bool,
}

impl Pane for Ask {
    fn title(&self) -> String {
        tr("dup_ask_title").into()
    }
    fn ui(&mut self, ui: &mut Ui) {
        ui.label_wrapped(&trf("dup_ask", &[&self.files.len().to_string()]));
        ui.add_space(4.0);
        look::card(ui, |ui| {
            ScrollArea::vertical().id("dup_ask_list").max_height(240.0).show(ui, |ui| {
                for f in &self.files {
                    ui.label_wrapped(&f.to_string_lossy());
                }
            });
        });
        look::footer(ui, |ui| {
            let mut say = |yes| {
                *self.answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(yes);
                self.done = true;
            };
            if look::main_button(ui, tr("dup_ask_yes"), true).clicked {
                say(true);
            }
            if ui.button(tr("dup_ask_no")).clicked {
                say(false);
            }
        });
    }
    fn closed(&self) -> bool {
        self.done
    }
}

/// Into one folder; a taken name gets " (2)", " (3)"...
fn move_to(paths: &[PathBuf], to: &Path, p: &(dyn JobProgress + 'static)) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    p.set_total(paths.len().max(1) as u64);
    for path in paths {
        if p.cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("dup_cancelled")));
        }
        p.set_current(&path.to_string_lossy());
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let mut dst = to.join(format!("{stem}{ext}"));
        let mut n = 2;
        while dst.exists() {
            dst = to.join(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        // Another drive: rename fails, copy then remove.
        if std::fs::rename(path, &dst).is_err() {
            std::fs::copy(path, &dst)?;
            std::fs::remove_file(path)?;
        }
        p.advance(1);
    }
    (sc_api::host().notify)();
    Ok(())
}

/// To the recycle bin, one by one (progress and cancel per file).
fn trash(paths: &[PathBuf], p: &(dyn JobProgress + 'static)) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[repr(C)]
    struct ShFileOp {
        hwnd: isize,
        func: u32,
        from: *const u16,
        to: *const u16,
        flags: u16,
        aborted: i32,
        mappings: *mut std::ffi::c_void,
        title: *const u16,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHFileOperationW(op: *mut ShFileOp) -> i32;
    }
    const FO_DELETE: u32 = 3;
    // Undo (= recycle bin), no dialogs of its own: the job shows progress.
    const FLAGS: u16 = 0x40 | 0x10 | 0x4 | 0x400;
    p.set_total(paths.len().max(1) as u64);
    for path in paths {
        if p.cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("dup_cancelled")));
        }
        p.set_current(&path.to_string_lossy());
        let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
        from.extend([0, 0]);
        let mut op = ShFileOp { hwnd: 0, func: FO_DELETE, from: from.as_ptr(), to: std::ptr::null(), flags: FLAGS, aborted: 0, mappings: std::ptr::null_mut(), title: std::ptr::null() };
        // SAFETY: `op` and the buffer it points to live for the whole call.
        let r = unsafe { SHFileOperationW(&mut op) };
        if r != 0 || op.aborted != 0 {
            return Err(std::io::Error::other(trf("dup_trash_failed", &[&path.to_string_lossy(), &format!("0x{r:X}")])));
        }
        p.advance(1);
    }
    (sc_api::host().notify)();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Quiet;
    impl JobProgress for Quiet {
        fn set_total(&self, _: u64) {}
        fn advance(&self, _: u64) {}
        fn cancelled(&self) -> bool {
            false
        }
        fn set_current(&self, _: &str) {}
    }

    #[test]
    fn move_keeps_both_of_a_taken_name() {
        sc_net::testing::host();
        let d = std::env::temp_dir().join("sc_dupes_move");
        let _ = std::fs::remove_dir_all(&d);
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("x.png"), "1").unwrap();
        std::fs::write(b.join("x.png"), "2").unwrap();
        let to = d.join("Duplicates");
        move_to(&[a.join("x.png"), b.join("x.png")], &to, &Quiet).unwrap();
        assert_eq!(std::fs::read_to_string(to.join("x.png")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(to.join("x (2).png")).unwrap(), "2");
        assert!(!a.join("x.png").exists() && !b.join("x.png").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn row(name: &str, w: u32, verdict: Option<Verdict>, dup_of: Option<usize>) -> Row {
        let m = scan::Member { path: PathBuf::from(name), w, h: w, bytes: 1, thumb: None, verdict, dup_of };
        Row { m, img: None, marked: false }
    }

    struct A(View);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }

    /// Three groups of flat-colour pictures, results shown.
    fn gallery_view() -> View {
        let pic = |w: usize, h: usize, rgb: [u8; 3]| Some(Arc::new(Image::from_rgba(w, h, &[rgb[0], rgb[1], rgb[2], 255].repeat(w * h))));
        let mut v = View::new(vec![PathBuf::from("C:/p")]);
        v.groups = (0..3u8)
            .map(|g| {
                let mut rows = vec![row(&format!("C:/p/keep{g}.png"), 3347, None, None)];
                for i in 0..4 {
                    let verdict = if i == 3 { Verdict::Differs(vec![[0.2, 0.2, 0.6, 0.7]]) } else { Verdict::Worse };
                    rows.push(row(&format!("C:/p/sub/copy{g}_{i}.png"), 1452, Some(verdict), (i < 3).then_some(0)));
                }
                rows.iter_mut().enumerate().for_each(|(i, r)| r.img = pic(144, 96 + 12 * i, [60 + 60 * g, 90, 40 + 40 * i as u8]));
                rows
            })
            .collect();
        v.searched = true;
        v.tab = 1;
        v.remark();
        v.keep_selection();
        v
    }

    #[test]
    fn a_tile_click_shows_that_picture_large_and_its_box_marks_it() {
        sc_net::testing::host();
        let mut h = guirust::testing::Harness::new(A(gallery_view()), (1400.0, 800.0));
        h.step();
        assert_eq!(h.app.0.sel, Some(PathBuf::from("C:/p/keep0.png")), "the first picture is selected");
        // The first copy of the first group, above its size; then the checkbox left of it.
        let size = h.text_rects("1452 × 1452")[0];
        h.click(pos(size.center().x, size.top() - TILE / 2.0));
        assert_eq!(h.app.0.sel, Some(PathBuf::from("C:/p/sub/copy0_0.png")));
        assert!(h.app.0.groups[0][1].marked);
        h.click(pos(size.left() - 12.0, size.center().y));
        assert!(!h.app.0.groups[0][1].marked, "the caption's box unmarks it");
        // The tabs: back to the folders.
        h.click(h.text_rects(tr("dup_where"))[0].center());
        assert_eq!(h.app.0.tab, 0);
    }

    #[test]
    fn the_chosen_folder_goes_into_its_row() {
        let answer = Arc::new(Mutex::new(Some(PathBuf::from("D:/pictures"))));
        let mut v = View::new(vec![PathBuf::from("C:/p")]);
        v.picking = Some((0, answer));
        v.poll_pick();
        assert_eq!(v.roots, ["D:/pictures"]);
        assert!(v.picking.is_none());
    }

    /// Pictures of the window: SC_PICS=<folder> cargo test -p ext_dupes pictures -- --ignored
    #[test]
    #[ignore]
    fn pictures() {
        let Some(dir) = std::env::var_os("SC_PICS") else { return };
        let dir = PathBuf::from(dir);
        sc_net::testing::host();
        for (w, hh) in [(1400.0, 800.0), (640.0, 700.0)] {
            let mut h = guirust::testing::Harness::new(A(gallery_view()), (w, hh));
            h.step();
            h.save_png(&dir.join(format!("dupes_results_{w}.png")));
            h.app.0.tab = 0;
            h.app.0.roots.push(String::new());
            h.step();
            h.save_png(&dir.join(format!("dupes_search_{w}.png")));
        }
    }

    #[test]
    fn rules_mark_and_renamed_copies_are_asked() {
        sc_net::testing::host();
        let mut v = View::new(vec![PathBuf::from("C:/p")]);
        v.groups = vec![vec![
            row("C:/p/a.png", 800, None, None),
            row("C:/q/a.png", 800, Some(Verdict::Same), Some(0)),
            row("C:/p/b.png", 800, Some(Verdict::Same), Some(0)),
            row("C:/p/small.png", 200, Some(Verdict::Worse), Some(0)),
            row("C:/p/var.png", 800, Some(Verdict::Differs(vec![[0.0; 4]])), None),
        ]];
        v.remark();
        let m: Vec<bool> = v.groups[0].iter().map(|r| r.marked).collect();
        assert_eq!(m, [false, true, true, true, false]);
        v.rules.smaller = false;
        v.remark();
        assert!(!v.groups[0][3].marked);
        assert_eq!(v.renamed(), [PathBuf::from("C:/p/b.png")]);

        // Asked, answered "leave them": only the same-named copy goes.
        v.act();
        assert!(matches!(v.take_outcome(), Some(Outcome::Window(_))));
        *v.asked.as_ref().unwrap().lock().unwrap() = Some(false);
        v.poll_answer();
        assert!(matches!(v.take_outcome(), Some(Outcome::Job { .. })));
        let left: Vec<String> = v.groups[0].iter().map(|r| r.m.path.to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["C:/p/a.png", "C:/p/b.png", "C:/p/small.png", "C:/p/var.png"]);
    }
}
