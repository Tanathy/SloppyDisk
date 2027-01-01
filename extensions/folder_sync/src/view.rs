//! The window: two folders, how to compare them, and the list of what to do.

use crate::compare::{self, Act, Found, Item, Opts, Run, State};
use crate::settings::{Pair, Settings};
use guirust::keyboard::{Key, NamedKey};
use guirust::ui::{Cell, Column, RichText, Selection, Table, TextEdit, Ui};
use sc_api::{fmt_size, grouped, look, tr, trf, Outcome, Pane};
use sc_base::pick;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// The kinds of rows that can be hidden.
const KINDS: [&str; 4] = ["→", "=", "≠", "←"];

enum Row {
    Dir(PathBuf),
    Item(usize),
}

#[derive(Default)]
pub struct View {
    pub pair: Pair,
    saved: Settings,
    file: Option<PathBuf>,
    run: Option<Arc<Run>>,
    /// Folders and options the list was made with.
    done: Option<Pair>,
    pub found: Option<Found>,
    hidden: [bool; 4],
    rows: Vec<Row>,
    pub sel: Selection,
    /// Name for the settings about to be saved.
    naming: Option<String>,
    /// What is about to be carried out: to the right, to the left, removals.
    asking: Option<[bool; 3]>,
    working: Option<Arc<AtomicBool>>,
    picking: Option<(bool, Arc<Mutex<Option<PathBuf>>>)>,
    out: Option<Outcome>,
}

/// Tells that the work is over, also when the job was dropped before it began.
struct Over(Arc<AtomicBool>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
        (sc_api::host().request_repaint)();
    }
}

/// Files and bytes each way, and files to remove.
#[derive(Default, PartialEq, Debug)]
pub struct Sum {
    pub right: (usize, u64),
    pub left: (usize, u64),
    pub trash: usize,
}

fn kind(i: &Item, mirror: bool) -> usize {
    match (i.state, i.suggested(mirror)) {
        (State::Equal, _) => 1,
        (_, Act::ToRight | Act::TrashRight) => 0,
        (_, Act::ToLeft | Act::TrashLeft) => 3,
        _ => 2,
    }
}

fn sign(a: Act, s: State) -> &'static str {
    match a {
        Act::None if s == State::Equal => "=",
        Act::None => "≠",
        Act::ToRight => "→",
        Act::ToLeft => "←",
        Act::TrashRight => "→ ×",
        Act::TrashLeft => "× ←",
    }
}

fn date(t: Option<SystemTime>) -> String {
    t.map_or(String::new(), |t| sc_base::time::Local::at(t).format("%Y-%m-%d %H:%M:%S"))
}

fn is_dir(text: &str) -> bool {
    !text.trim().is_empty() && Path::new(text.trim()).is_dir()
}

impl View {
    pub fn open(left: &Path, right: &Path) -> View {
        let file = (sc_api::host().config_file)("folder_sync.ini");
        let saved = Settings::read(&std::fs::read_to_string(&file).unwrap_or_default());
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let mut v = View::default();
        v.pair = Pair { left: text(left), right: text(right), opts: saved.last.clone() };
        (v.saved, v.file) = (saved, Some(file));
        v
    }

    fn save(&mut self) {
        self.saved.last = self.pair.opts.clone();
        if let Some(f) = &self.file {
            // A read-only folder: the choices last as long as the window.
            let _ = std::fs::write(f, self.saved.write());
        }
    }

    fn ready(&self) -> bool {
        is_dir(&self.pair.left) && is_dir(&self.pair.right) && self.pair.left.trim() != self.pair.right.trim()
    }

    fn roots(&self) -> Option<(PathBuf, PathBuf)> {
        self.done.as_ref().map(|d| (d.left.trim().into(), d.right.trim().into()))
    }

    pub fn start(&mut self) {
        if !self.ready() || self.run.is_some() || self.working.is_some() {
            return;
        }
        self.save();
        (self.found, self.asking) = (None, None);
        self.rows.clear();
        self.sel.clear();
        self.done = Some(self.pair.clone());
        let run = Arc::new(Run::default());
        let (r, p) = (run.clone(), self.pair.clone());
        std::thread::spawn(move || {
            compare::run(Path::new(p.left.trim()), Path::new(p.right.trim()), &p.opts, &r);
            (sc_api::host().request_repaint)();
        });
        self.run = Some(run);
    }

    fn stop(&mut self) {
        if let Some(r) = self.run.take() {
            r.cancel.store(true, Relaxed);
            self.done = None;
        }
    }

    fn mirror(&self) -> bool {
        self.done.as_ref().is_some_and(|d| d.opts.mirror)
    }

    fn poll(&mut self) {
        let found = self.run.as_ref().and_then(|r| r.found.lock().unwrap_or_else(|e| e.into_inner()).take());
        if let Some(f) = found {
            self.run = None;
            self.found = Some(f);
            self.arrange();
        }
        if self.working.as_ref().is_some_and(|w| w.load(Relaxed)) {
            self.working = None;
            // What really came of it, from the disk.
            if let Some(d) = self.done.take() {
                let now = std::mem::replace(&mut self.pair, d);
                self.start();
                self.pair = now;
            }
        }
        let picked = self.picking.as_ref().and_then(|p| p.1.lock().unwrap_or_else(|e| e.into_inner()).take().map(|d| (p.0, d)));
        if let Some((left, dir)) = picked {
            self.picking = None;
            let to = if left { &mut self.pair.left } else { &mut self.pair.right };
            *to = dir.to_string_lossy().into_owned();
        }
    }

    fn arrange(&mut self) {
        let mirror = self.mirror();
        self.sel.clear();
        self.rows.clear();
        let Some(f) = &self.found else { return };
        let mut dir: Option<&Path> = None;
        for (k, i) in f.items.iter().enumerate().filter(|(_, i)| !self.hidden[kind(i, mirror)]) {
            if dir != Some(&i.dir) {
                dir = Some(&i.dir);
                if !i.dir.as_os_str().is_empty() {
                    self.rows.push(Row::Dir(i.dir.clone()));
                }
            }
            self.rows.push(Row::Item(k));
        }
    }

    /// Of the rows that are shown: what is hidden is not touched.
    pub fn sum(&self) -> Sum {
        let mut s = Sum::default();
        for i in self.shown() {
            let len = |side: &Option<(String, compare::Side)>| side.as_ref().map_or(0, |s| s.1.len);
            match i.act {
                Act::None => {}
                Act::ToRight => s.right = (s.right.0 + 1, s.right.1 + len(&i.left)),
                Act::ToLeft => s.left = (s.left.0 + 1, s.left.1 + len(&i.right)),
                Act::TrashLeft | Act::TrashRight => s.trash += 1,
            }
        }
        s
    }

    fn shown(&self) -> impl Iterator<Item = &Item> {
        let items = self.found.as_ref().map_or(&[][..], |f| &f.items);
        self.rows.iter().filter_map(move |r| if let Row::Item(k) = r { items.get(*k) } else { None })
    }

    fn go(&mut self, [right, left, trash]: [bool; 3]) {
        let Some((l, r)) = self.roots() else { return };
        let (mut copies, mut gone) = (Vec::new(), Vec::new());
        for i in self.shown() {
            let (a, b) = (i.path(&l, true), i.path(&r, false));
            // A file new on one side keeps its name; one that is replaced, that of its place.
            let there = |root: &Path, own: &Option<PathBuf>, other: &Option<PathBuf>, from: &Path| own.clone().or_else(|| other.as_ref().and_then(|o| o.strip_prefix(from).ok()).map(|rel| root.join(rel)));
            match i.act {
                Act::ToRight if right => copies.extend(a.clone().zip(there(&r, &b, &a, &l))),
                Act::ToLeft if left => copies.extend(b.clone().zip(there(&l, &a, &b, &r))),
                Act::TrashLeft if trash => gone.extend(a),
                Act::TrashRight if trash => gone.extend(b),
                _ => {}
            }
        }
        if copies.is_empty() && gone.is_empty() {
            return;
        }
        let prune = if self.mirror() && trash { self.found.as_ref().map_or(Vec::new(), |f| f.right_dirs.clone()) } else { Vec::new() };
        let done = Arc::new(AtomicBool::new(false));
        self.working = Some(done.clone());
        let over = Over(done);
        let then = Box::new(move || drop(over));
        self.out = Some(Outcome::Sync { label: tr("fs_name").into(), copies, trash: gone, prune, then });
    }

    fn set_act(&mut self, a: Option<Act>) {
        let mirror = self.mirror();
        let Some(f) = &mut self.found else { return };
        for r in self.sel.rows() {
            if let Some(Row::Item(k)) = self.rows.get(r) {
                let i = &mut f.items[*k];
                let a = a.unwrap_or_else(|| i.suggested(mirror));
                if i.choices().contains(&a) {
                    i.act = a;
                }
            }
        }
    }

    fn compare_files(&mut self, row: usize) {
        let (Some(Row::Item(k)), Some((l, r)), Some(f)) = (self.rows.get(row), self.roots(), &self.found) else { return };
        let i = &f.items[*k];
        self.out = match (i.path(&l, true), i.path(&r, false)) {
            (Some(a), Some(b)) => Some(Outcome::Command { id: "file_compare.open", selected: vec![a, b] }),
            (a, b) => a.or(b).map(Outcome::View),
        };
    }

    fn folders(&mut self, ui: &mut Ui) {
        look::card(ui, |ui| {
            for left in [true, false] {
                look::row(ui, tr(if left { "fs_left" } else { "fs_right" }), |ui| {
                    let text = if left { &mut self.pair.left } else { &mut self.pair.right };
                    ui.right_to_left(|ui| {
                        if pick::available() && ui.button(tr("fs_browse")).clicked {
                            let answer = Arc::new(Mutex::new(None));
                            pick::folder(Path::new(text.trim()), answer.clone(), sc_api::host().request_repaint);
                            self.picking = Some((left, answer));
                        }
                        let w = ui.available_width();
                        TextEdit::new(text).id(ui.make_id(("fs_ui_folder", left))).width(w).show(ui);
                    });
                });
            }
            look::row(ui, tr("fs_mask"), |ui| {
                let w = ui.available_width();
                TextEdit::new(&mut self.pair.opts.mask).id(ui.make_id("fs_ui_mask")).hint("*.* | *.bak .git").width(w).show(ui);
            });
            let Opts { subfolders, content, ignore_date, mirror, .. } = &mut self.pair.opts;
            for [a, b] in [[(subfolders, "fs_subfolders"), (content, "fs_content")], [(ignore_date, "fs_ignore_date"), (mirror, "fs_mirror")]] {
                look::line(ui, |ui| {
                    ui.columns(2, |c| {
                        c[0].checkbox(a.0, tr(a.1));
                        c[1].checkbox(b.0, tr(b.1));
                    });
                });
            }
            self.saved_row(ui);
        });
    }

    fn saved_row(&mut self, ui: &mut Ui) {
        look::row(ui, tr("fs_saved"), |ui| {
            ui.right_to_left(|ui| {
                if let Some(name) = &mut self.naming {
                    let enter = ui.input().key_pressed(&Key::Named(NamedKey::Enter));
                    let ok = ui.button(tr("fs_save")).clicked;
                    let cancel = ui.button(tr("fs_cancel")).clicked;
                    let w = ui.available_width();
                    let r = TextEdit::new(name).id(ui.make_id("fs_ui_name")).width(w).show(ui);
                    if (ok || r.lost_focus && enter) && !name.trim().is_empty() {
                        let name = name.clone();
                        self.saved.save(&name, self.pair.clone());
                        self.naming = None;
                        self.save();
                    } else if cancel {
                        self.naming = None;
                    }
                    return;
                }
                let now = self.saved.saved.iter().position(|s| s.1 == self.pair);
                if let Some(k) = now {
                    if ui.button(tr("fs_forget")).clicked {
                        self.saved.saved.remove(k);
                        self.save();
                        return;
                    }
                } else if ui.button(tr("fs_save")).clicked {
                    self.naming = Some(String::new());
                }
                let w = ui.available_width();
                let mut take = None;
                ui.combo_box("fs_ui_saved", now.map_or("", |k| &self.saved.saved[k].0), w, |ui| {
                    for (k, s) in self.saved.saved.iter().enumerate() {
                        if ui.selectable(now == Some(k), s.0.as_str()).clicked {
                            take = Some(s.1.clone());
                            ui.close_popup();
                        }
                    }
                });
                if let Some(p) = take {
                    self.pair = p;
                }
            });
        });
    }

    fn filters(&mut self, ui: &mut Ui) {
        let Some(f) = &self.found else { return };
        let mirror = self.mirror();
        let mut n = [0usize; 4];
        f.items.iter().for_each(|i| n[kind(i, mirror)] += 1);
        let failed = f.failed.len();
        let mut turned = None;
        look::bar(ui, |ui| {
            for k in 0..4 {
                let t = RichText::new(format!("{}  {}", KINDS[k], grouped(n[k] as u64)));
                let (dim, ground, lit) = (ui.style().text_dim, ui.style().active_bg, ui.style().surface[3]);
                let t = if self.hidden[k] { t.color(dim) } else { t.color(ui.style().text) };
                ui.style_mut().active_bg = lit;
                if ui.toggle_button(!self.hidden[k], t).clicked {
                    turned = Some(k);
                }
                ui.style_mut().active_bg = ground;
            }
        });
        if let Some(k) = turned {
            self.hidden[k] = !self.hidden[k];
            self.arrange();
        }
        if failed > 0 {
            look::strip(ui, |ui| {
                ui.label(trf("fs_failed", &[&grouped(failed as u64)]));
                let (dim, h) = (ui.style().text_dim, ui.style().row_height * 4.0);
                let lines: Vec<String> = self.found.iter().flat_map(|f| &f.failed).map(|(p, why)| format!("{}: {why}", p.display())).collect();
                guirust::ui::ScrollArea::vertical().id("fs_ui_failed").max_height(h).show(ui, |ui| lines.iter().for_each(|l| {
                    ui.label_wrapped_color(l, dim);
                }));
            });
        }
    }

    fn list(&mut self, ui: &mut Ui) {
        let name = |t| Column::new(tr(t), 200.0).stretch().min(120.0).fixed_order();
        let (size, when) = (look::column_width(ui, &["999.9 MB", tr("fs_size")], 60.0), look::column_width(ui, &["2000-00-00 00:00:00", tr("fs_date")], 90.0));
        let columns = [
            name("fs_left"),
            Column::new(tr("fs_size"), size).right().fixed_order(),
            Column::new(tr("fs_date"), when).fixed_order(),
            Column::new("", 56.0).fixed_order(),
            Column::new(tr("fs_date"), when).fixed_order(),
            Column::new(tr("fs_size"), size).right().fixed_order(),
            name("fs_right"),
        ];
        let (text, dim, dir) = (ui.style().text, ui.style().text_dim, sc_api::palette().dir);
        let (rows, found) = (&self.rows, self.found.as_ref());
        let cells = |r: usize| -> Vec<Cell> {
            let i = match (&rows[r], found) {
                (Row::Item(k), Some(f)) => &f.items[*k],
                (Row::Dir(d), _) => return std::iter::once(Cell::Text(RichText::new(d.to_string_lossy()).color(dir))).chain((0..6).map(|_| Cell::from(""))).collect(),
                _ => return (0..7).map(|_| Cell::from("")).collect(),
            };
            let c = if i.act == Act::None { dim } else { text };
            let cell = |t: String| Cell::Text(RichText::new(t).color(c));
            let side = |s: &Option<(String, compare::Side)>| s.as_ref().map_or_else(Default::default, |(n, s)| (n.clone(), fmt_size(s.len), date(s.time)));
            let (l, r) = (side(&i.left), side(&i.right));
            let all = i.choices();
            let options = all.iter().map(|a| (sign(*a, i.state).to_string(), c)).collect();
            vec![cell(l.0), cell(l.1), cell(l.2), Cell::State { options, selected: all.iter().position(|a| *a == i.act).unwrap_or(0) }, cell(r.2), cell(r.1), cell(r.0)]
        };
        let out = Table::new("fs_ui_list", &columns).inset(look::INSET).multi_select(&mut self.sel).show(ui, rows.len(), |_| false, cells);
        if let Some((r, _, k)) = out.chosen {
            if let (Row::Item(n), Some(f)) = (&self.rows[r], &mut self.found) {
                let i = &mut f.items[*n];
                i.act = i.choices()[k];
            }
        } else if let Some(r) = out.double_clicked {
            self.compare_files(r);
        }
        let mut at = None;
        if let Some(r) = out.secondary_clicked {
            if !self.sel.contains(r) {
                self.sel.click(r, false, false);
            }
            at = ui.input().pointer;
        }
        self.menu(ui, at);
        self.keys(ui);
    }

    fn menu(&mut self, ui: &mut Ui, at: Option<guirust::geom::Pos>) {
        let one = match self.sel.rows()[..] {
            [r] if matches!(self.rows[r], Row::Item(_)) => Some(r),
            _ => None,
        };
        let (mut act, mut compare) = (None, false);
        ui.context_menu("fs_ui_menu", at, |ui| {
            if one.is_some() {
                compare = ui.menu_item(tr("fs_compare_files"), "").clicked;
                ui.separator();
            }
            for (key, a) in [("fs_to_right", Some(Act::ToRight)), ("fs_to_left", Some(Act::ToLeft)), ("fs_trash_left", Some(Act::TrashLeft)), ("fs_trash_right", Some(Act::TrashRight)), ("fs_leave", Some(Act::None)), ("fs_suggested", None)] {
                if ui.menu_item(tr(key), "").clicked {
                    act = Some(a);
                }
            }
        });
        if let Some(a) = act {
            self.set_act(a);
        }
        if let (true, Some(r)) = (compare, one) {
            self.compare_files(r);
        }
    }

    fn keys(&mut self, ui: &Ui) {
        if ui.memory().wants_keyboard() {
            return;
        }
        let keys: Vec<(Key, bool)> = ui.input().keys.iter().map(|k| (k.key.clone(), k.mods.ctrl)).collect();
        for (k, ctrl) in keys {
            match k {
                Key::Named(NamedKey::ArrowRight) if ctrl => self.set_act(Some(Act::ToRight)),
                Key::Named(NamedKey::ArrowLeft) if ctrl => self.set_act(Some(Act::ToLeft)),
                Key::Character(c) if ctrl && c.eq_ignore_ascii_case("a") && !self.rows.is_empty() => {
                    self.sel.click(0, false, false);
                    self.sel.click(self.rows.len() - 1, false, true);
                }
                Key::Named(NamedKey::Enter) => {
                    if let [r] = self.sel.rows()[..] {
                        self.compare_files(r);
                    }
                }
                _ => continue,
            }
            ui.request_repaint();
        }
    }

    /// What is about to happen, each part to be left out.
    fn ask(&mut self, ui: &mut Ui) {
        let Some(mut want) = self.asking else { return };
        let s = self.sum();
        look::strip(ui, |ui| {
            let n = |k: (usize, u64)| [grouped(k.0 as u64), fmt_size(k.1)];
            let (r, l) = (n(s.right), n(s.left));
            for (on, any, t) in [(0, s.right.0 > 0, trf("fs_ask_right", &[&r[0], &r[1]])), (1, s.left.0 > 0, trf("fs_ask_left", &[&l[0], &l[1]])), (2, s.trash > 0, trf("fs_ask_trash", &[&grouped(s.trash as u64)]))] {
                if any {
                    ui.checkbox(&mut want[on], t);
                }
            }
        });
        self.asking = Some(want);
    }

    fn footer(&mut self, ui: &mut Ui) {
        let s = self.sum();
        let any = s != Sum::default();
        if let Some(want) = self.asking {
            match look::buttons(ui, &[(tr("fs_start"), any), (tr("fs_cancel"), true)]) {
                Some(0) => {
                    self.asking = None;
                    self.go(want);
                }
                Some(_) => self.asking = None,
                None => {}
            }
            return;
        }
        // What was compared is not what is set now: the list would mislead.
        let same = self.done.as_ref() == Some(&self.pair);
        match look::buttons(ui, &[(tr("fs_sync"), any && same), (tr("fs_compare"), self.ready())]) {
            Some(0) => self.asking = Some([true; 3]),
            Some(_) => self.start(),
            None => {}
        }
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
        tr("fs_name").into()
    }
    fn size(&self) -> (f32, f32) {
        (1100.0, 720.0)
    }
    fn ui(&mut self, ui: &mut Ui) {
        self.poll();
        if let Some(r) = self.run.clone() {
            ui.repaint_handle().request_after(Duration::from_millis(150));
            let (read, total) = (r.read.load(Relaxed), r.total.load(Relaxed));
            look::card(ui, |ui| {
                look::full(ui, |ui| ui.label(trf("fs_files", &[&grouped(r.files.load(Relaxed))])));
                look::full(ui, |ui| ui.progress_bar(read as f32 / total.max(1) as f32, None));
            });
            if look::buttons(ui, &[(tr("fs_cancel"), true)]).is_some() {
                self.stop();
            }
            return;
        }
        if self.working.is_some() {
            look::strip(ui, |ui| ui.label(tr("fs_working")));
            return;
        }
        self.folders(ui);
        self.filters(ui);
        self.ask(ui);
        let mut area = ui.available_rect();
        area.max.y = (area.max.y - look::footer_height(ui)).max(area.min.y + 120.0);
        ui.scope_at(area, "fs_ui_area", |ui| {
            look::card_fill(ui, 0.0, 0.0, |ui| {
                if self.found.is_some() {
                    self.list(ui);
                }
            })
        });
        ui.allocate(area.size());
        look::follow(ui);
        self.footer(ui);
    }
    fn busy(&self) -> bool {
        self.run.is_some()
    }
    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::tests::trees;
    use guirust::geom::Pos;
    use guirust::testing::Harness;
    use std::fs;

    struct A(View);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.style().spacing = guirust::geom::vec2(6.0, 6.0);
            fr.style().control_gap = Some(1.0);
            fr.style().tile_gap = 1.0;
            fr.central_panel(1.0, |ui| self.0.ui(ui));
        }
    }

    fn on(h: &Harness<A>, text: &str) -> Pos {
        h.text_rects(text).last().unwrap_or_else(|| panic!("{text}: {:?}", h.texts())).center()
    }

    fn settle(h: &mut Harness<A>) {
        for _ in 0..200 {
            h.step();
            if h.app.0.run.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        h.step();
        assert!(h.app.0.found.is_some());
    }

    fn window(files: &[(&str, &str, u64)], name: &str, mirror: bool) -> (Harness<A>, PathBuf, PathBuf) {
        sc_net::testing::host();
        let (l, r) = trees(name, files);
        let mut v = View::default();
        v.pair = Pair { left: l.to_string_lossy().into_owned(), right: r.to_string_lossy().into_owned(), opts: Opts { mirror, ..Default::default() } };
        let mut h = Harness::new(A(v), (1100.0, 720.0));
        h.step();
        h.click(on(&h, tr("fs_compare")));
        settle(&mut h);
        (h, l, r)
    }

    /// As the app does it.
    fn carry_out(h: &mut Harness<A>) -> (usize, usize) {
        let Some(Outcome::Sync { copies, trash, prune, then, .. }) = h.app.0.take_outcome() else { panic!("nothing asked") };
        for (a, b) in &copies {
            fs::create_dir_all(b.parent().unwrap()).unwrap();
            fs::copy(a, b).unwrap();
            fs::File::options().write(true).open(b).unwrap().set_modified(fs::metadata(a).unwrap().modified().unwrap()).unwrap();
        }
        trash.iter().for_each(|t| fs::remove_file(t).unwrap());
        prune.iter().for_each(|d| drop(fs::remove_dir(d)));
        then();
        settle(h);
        (copies.len(), trash.len())
    }

    const FILES: [(&str, &str, u64); 7] = [("b/same", "x", 9), ("l/new", "xx", 1), ("r/new", "x", 9), ("l/one/two/deep", "xyz", 1), ("r/own", "r", 4), ("r/gone/r", "r", 4), ("b/one/both", "1", 3)];

    #[test]
    fn both_sides_become_the_same() {
        let (mut h, l, r) = window(&FILES, "both", false);
        assert_eq!(h.app.0.sum(), Sum { right: (2, 5), left: (2, 2), trash: 0 });
        h.click(on(&h, tr("fs_sync")));
        h.step();
        h.step();
        h.click(on(&h, tr("fs_start")));
        h.step();
        assert_eq!(carry_out(&mut h), (4, 0));
        assert_eq!(h.app.0.sum(), Sum::default());
        assert!(l.join("gone/r").is_file() && r.join("one/two/deep").is_file());
        fs::remove_dir_all(l.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_right_becomes_a_copy() {
        let (mut h, l, r) = window(&FILES, "mirror", true);
        assert_eq!(h.app.0.sum(), Sum { right: (2, 5), left: (0, 0), trash: 2 });
        h.app.0.go([true; 3]);
        assert_eq!(carry_out(&mut h), (2, 2));
        assert!(!r.join("gone").exists() && !r.join("own").exists() && r.join("one/both").is_file());
        assert!(h.app.0.found.as_ref().unwrap().items.iter().all(|i| i.state == State::Equal));
        fs::remove_dir_all(l.parent().unwrap()).unwrap();
    }

    #[test]
    fn rows_are_turned_hidden_and_compared() {
        let (mut h, l, r) = window(&FILES, "rows", false);
        // A click on the sign goes on to the next choice.
        let row = on(&h, "new").y;
        let sign = h.text_rects("→").into_iter().find(|s| (s.center().y - row).abs() < 4.0).unwrap();
        h.click(sign.center());
        h.step();
        assert_eq!(h.app.0.sum().left, (3, 3));
        h.right_click(on(&h, "own"));
        h.step();
        h.click(on(&h, tr("fs_trash_right")));
        h.step();
        assert_eq!(h.app.0.sum().trash, 1);
        h.double_click(on(&h, "new"));
        let Some(Outcome::Command { id, selected }) = h.app.0.take_outcome() else { panic!() };
        assert_eq!((id, selected), ("file_compare.open", vec![l.join("new"), r.join("new")]));
        // What is hidden is not carried out.
        h.app.0.hidden[3] = true;
        h.app.0.arrange();
        assert_eq!(h.app.0.sum(), Sum { right: (1, 3), left: (1, 1), trash: 0 });
        // Another mask is set than the list was made with.
        h.app.0.pair.opts.mask = "*.x".into();
        h.step();
        h.click(on(&h, tr("fs_sync")));
        assert!(h.app.0.asking.is_none());
        fs::remove_dir_all(l.parent().unwrap()).unwrap();
    }
}
