//! The window: the two files side by side.

use crate::bytes::{self, Scan};
use crate::diff::Row;
use crate::pair::{self, Ids, Opts, Pair};
use crate::text::Text;
use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::keyboard::{Key, NamedKey};
use guirust::text::Family;
use guirust::ui::{Button, RichText, ScrollArea, Sense, TextEdit, Ui};
use sc_api::{fmt_size, grouped, look, tr, trf, Pane};
use sc_base::pick;
use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Larger files are compared byte by byte.
const LARGEST_TEXT: u64 = 64 << 20;
const TAB: usize = 4;
const BYTES_A_ROW: u64 = 16;
/// Rows of bytes that can be scrolled at once; the rest follows at the ends. A coordinate
/// (f32) stays exact to the pixel.
const WINDOW: u64 = 400_000;

struct Hex {
    files: [File; 2],
    len: [u64; 2],
    scan: Arc<Scan>,
    /// First row that can be scrolled to now.
    base: u64,
    /// The place shown by previous and next.
    at: Option<usize>,
}

enum Body {
    Text(Box<Pair>),
    Hex(Hex),
}

/// What a thread came back with.
enum Done {
    Loaded(Result<Body, String>),
    Compared(Ids, Vec<Row>, Opts),
}

/// What waits for an answer about unsaved edits.
#[derive(Clone, Copy, PartialEq)]
enum After {
    Close,
    Load,
}

#[derive(Default)]
pub struct View {
    pub paths: [String; 2],
    /// Where the file dialogs open without a path.
    dirs: [PathBuf; 2],
    /// The paths `body` was made of.
    done: Option<[String; 2]>,
    work: Option<Arc<Mutex<Option<Done>>>>,
    body: Option<Body>,
    error: Option<String>,
    opts: Opts,
    only: bool,
    as_bytes: bool,
    /// Rows shown when only differences are.
    shown: Vec<usize>,
    /// Selected rows: where the selection began, and where it is.
    sel: (usize, usize),
    side: usize,
    editing: Option<(usize, usize, String)>,
    reveal: bool,
    asking: Option<After>,
    closed: bool,
    picking: Option<(usize, Arc<Mutex<Option<PathBuf>>>)>,
}

fn load(paths: [PathBuf; 2], opts: Opts, as_bytes: bool) -> Result<Body, String> {
    let told = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let [a, b] = &paths;
    let mut len = [0; 2];
    for (p, l) in paths.iter().zip(&mut len) {
        let m = std::fs::metadata(p).map_err(|e| told(p, e))?;
        if m.is_dir() {
            return Err(trf("fc_folder", &[&p.display().to_string()]));
        }
        *l = m.len();
    }
    if !as_bytes && len.iter().all(|l| *l <= LARGEST_TEXT) {
        if let (Some(a), Some(b)) = (Text::load(a).map_err(|e| told(a, e))?, Text::load(b).map_err(|e| told(b, e))?) {
            return Ok(Body::Text(Box::new(Pair::new([a, b], opts))));
        }
    }
    let open = |p: &Path| File::open(p).map_err(|e| told(p, e));
    let scan = Arc::new(Scan::default());
    let body = Hex { files: [open(a)?, open(b)?], len, scan: scan.clone(), base: 0, at: None };
    std::thread::spawn(move || {
        if let Err(e) = bytes::scan(&paths[0], &paths[1], &scan) {
            *scan.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
        }
        scan.finished.store(true, Relaxed);
        (sc_api::host().request_repaint)();
    });
    Ok(Body::Hex(body))
}

/// A line as it is drawn: tabs up to the next stop.
fn drawn(s: &str) -> String {
    let (mut out, mut n) = (String::with_capacity(s.len()), 0);
    for c in s.chars() {
        let k = if c == '\t' { TAB - n % TAB } else { 1 };
        out.extend(std::iter::repeat_n(if c.is_control() { ' ' } else { c }, k));
        n += k;
    }
    out
}

/// Columns a line takes at most: wide characters take two.
fn columns(s: &str) -> usize {
    s.chars().map(|c| if c == '\t' { TAB } else if c.is_ascii() { 1 } else { 2 }).sum()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Backgrounds: of a row that differs, of the part of it that does, of a missing line, of the selection.
struct Tints([Color; 4]);

impl Tints {
    fn now(ui: &Ui) -> Tints {
        let c = sc_api::palette();
        Tints([c.warn.with_alpha(36), c.warn.with_alpha(96), c.bg, ui.style().surface[3]])
    }
}

impl View {
    pub fn open(files: [PathBuf; 2], dirs: [PathBuf; 2]) -> View {
        let mut v = View::default();
        v.paths = files.map(|f| f.to_string_lossy().into_owned());
        v.dirs = dirs;
        v.start();
        v
    }

    fn ready(&self) -> bool {
        self.paths.iter().all(|p| !p.trim().is_empty())
    }

    fn spawn(&mut self, f: impl FnOnce() -> Done + Send + 'static) {
        let to = Arc::new(Mutex::new(None));
        self.work = Some(to.clone());
        std::thread::spawn(move || {
            let r = f();
            *lock(&to) = Some(r);
            (sc_api::host().request_repaint)();
        });
    }

    fn start(&mut self) {
        self.stop();
        (self.body, self.error, self.editing, self.asking) = (None, None, None, None);
        self.done = Some(self.paths.clone());
        if self.ready() {
            let (paths, opts, as_bytes) = (self.paths.clone().map(|p| PathBuf::from(p.trim())), self.opts, self.as_bytes);
            self.spawn(move || Done::Loaded(load(paths, opts, as_bytes)));
        }
    }

    fn stop(&mut self) {
        if let Some(Body::Hex(h)) = &self.body {
            h.scan.cancel.store(true, Relaxed);
        }
    }

    fn changed(&self) -> bool {
        matches!(&self.body, Some(Body::Text(p)) if p.changed())
    }

    /// Loads the paths anew, unless there is something to save first.
    fn reload(&mut self) {
        if self.changed() { self.asking = Some(After::Load) } else { self.start() }
    }

    fn poll(&mut self) {
        let done = self.work.as_ref().and_then(|w| lock(w).take());
        if let Some(d) = done {
            self.work = None;
            match d {
                Done::Loaded(Ok(b)) => {
                    self.body = Some(b);
                    self.sel = (0, 0);
                    self.arrange();
                    if matches!(self.body, Some(Body::Text(_))) {
                        self.step(true, true);
                    }
                }
                Done::Loaded(Err(e)) => self.error = Some(e),
                Done::Compared(ids, rows, opts) => {
                    if let Some(Body::Text(p)) = &mut self.body {
                        p.take((ids, rows), opts);
                    }
                    self.arrange();
                    self.reveal = true;
                }
            }
        }
        let picked = self.picking.as_ref().and_then(|p| lock(&p.1).take().map(|f| (p.0, f)));
        if let Some((k, f)) = picked {
            self.picking = None;
            self.paths[k] = f.to_string_lossy().into_owned();
            self.reload();
        }
    }

    /// After anything that changed the rows.
    fn arrange(&mut self) {
        let Some(Body::Text(p)) = &self.body else { return };
        self.shown = if self.only { p.blocks.iter().cloned().flatten().collect() } else { Vec::new() };
        let last = p.rows.len().saturating_sub(1);
        self.sel = (self.sel.0.min(last), self.sel.1.min(last));
    }

    fn rows(&self) -> Range<usize> {
        self.sel.0.min(self.sel.1)..self.sel.0.max(self.sel.1) + 1
    }

    /// The run of differences the selection is in.
    fn block(&self) -> Option<usize> {
        let Some(Body::Text(p)) = &self.body else { return None };
        p.blocks.iter().position(|b| b.contains(&self.sel.1))
    }

    /// To the next or previous difference; `here`: also the one it stands on.
    fn step(&mut self, next: bool, here: bool) {
        match &mut self.body {
            Some(Body::Text(p)) => {
                let at = self.sel.1;
                let to = if next { p.blocks.iter().find(|b| b.start > at || here && b.contains(&at)) } else { p.blocks.iter().rev().find(|b| b.end <= at) };
                if let Some(b) = to {
                    self.sel = (b.start, b.start);
                    self.reveal = true;
                }
            }
            Some(Body::Hex(h)) => {
                let n = lock(&h.scan.places).len();
                let at = h.at.unwrap_or(0);
                let to = if next { at + 1 } else { at.wrapping_sub(1) };
                if to < n {
                    h.at = Some(to);
                    self.reveal = true;
                }
            }
            None => {}
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut Pair)) {
        if let (Some(Body::Text(p)), None) = (&mut self.body, &self.work) {
            f(p);
            self.arrange();
        }
    }

    fn copy_block(&mut self, to: usize) {
        if let (Some(Body::Text(p)), Some(b)) = (&self.body, self.block()) {
            let rows = p.blocks[b].clone();
            self.sel = (rows.start, rows.start);
            self.edit(|p| p.copy(rows, to));
            self.step(true, true);
        }
    }

    fn undo(&mut self, again: bool) {
        let mut at = None;
        self.edit(|p| at = p.undo(again).and_then(|(side, line)| (0..p.rows.len()).find(|r| p.line(*r, side).is_some_and(|l| l >= line))));
        if let Some(r) = at {
            self.sel = (r, r);
            self.reveal = true;
        }
    }

    /// False: something stayed unsaved.
    fn save(&mut self, side: usize) -> bool {
        let Some(Body::Text(p)) = &mut self.body else { return true };
        let t = &mut p.text[side];
        if !t.changed() {
            return true;
        }
        self.error = if t.fresh() { t.save().err().map(|e| format!("{}: {e}", t.path.display())) } else { Some(trf("fc_changed_outside", &[&t.path.display().to_string()])) };
        self.error.is_none()
    }

    fn start_edit(&mut self, row: usize, side: usize) {
        let Some(Body::Text(p)) = &self.body else { return };
        if self.work.is_none() && !p.text[side].fixed && row < p.rows.len() {
            self.editing = Some((row, side, p.line(row, side).map_or(String::new(), |l| p.text[side].lines[l].text.clone())));
        }
    }

    fn end_edit(&mut self, keep: bool) {
        if let (Some((row, side, text)), true) = (self.editing.take(), keep) {
            self.edit(|p| p.write(row, side, text));
        }
    }

    fn header(&mut self, ui: &mut Ui) {
        let (mut load, mut save) = (false, None);
        look::bar(ui, |ui| {
            let enter = ui.input().key_pressed(&Key::Named(NamedKey::Enter));
            let was = std::mem::replace(&mut ui.style_mut().gutter, 1.0);
            ui.columns(2, |c| {
                for (k, ui) in c.iter_mut().enumerate() {
                    let changed = matches!(&self.body, Some(Body::Text(p)) if p.text[k].changed());
                    ui.right_to_left(|ui| {
                        if changed && ui.button(tr("fc_save")).clicked {
                            save = Some(k);
                        }
                        if pick::available() && ui.button(tr("fc_browse")).clicked {
                            let (answer, now) = (Arc::new(Mutex::new(None)), Path::new(self.paths[k].trim()));
                            let dir = now.parent().filter(|d| d.is_dir()).unwrap_or(&self.dirs[k]);
                            pick::file(dir, answer.clone(), sc_api::host().request_repaint);
                            self.picking = Some((k, answer));
                        }
                        let w = ui.available_width();
                        let r = TextEdit::new(&mut self.paths[k]).id(ui.make_id(("fc_ui_path", k))).width(w).show(ui);
                        load |= r.lost_focus && (enter || self.done.as_ref().is_some_and(|d| d[k] != self.paths[k]));
                    });
                }
            });
            ui.style_mut().gutter = was;
        });
        if let Some(k) = save {
            self.save(k);
        }
        if load {
            self.reload();
        }
    }

    fn tools(&mut self, ui: &mut Ui) {
        let Some(body) = &self.body else { return };
        let (n, at, text) = match body {
            Body::Text(p) => (p.blocks.len(), self.block(), Some((self.block().is_some(), p.text[1].fixed, p.text[0].fixed, p.can_undo()))),
            Body::Hex(h) => (lock(&h.scan.places).len(), h.at, None),
        };
        let count = match at {
            Some(k) => format!("{} / {}", grouped(k as u64 + 1), grouped(n as u64)),
            None => grouped(n as u64),
        };
        let (mut go, mut copy, mut undo) = (None, None, false);
        let (mut opts, mut only, mut as_bytes) = (self.opts, self.only, self.as_bytes);
        look::bar(ui, |ui| {
            let button = |ui: &mut Ui, t: String, on: bool| Button::new(t).enabled(on).show(ui).clicked;
            if button(ui, format!("↑ {}", tr("fc_previous")), n > 0) {
                go = Some(false);
            }
            if button(ui, format!("↓ {}", tr("fc_next")), n > 0) {
                go = Some(true);
            }
            if let Some((block, right, left, back)) = text {
                if button(ui, format!("{} →", tr("fc_copy")), block && !right) {
                    copy = Some(1);
                }
                if button(ui, format!("← {}", tr("fc_copy")), block && !left) {
                    copy = Some(0);
                }
                undo = button(ui, tr("fc_undo").into(), back);
            }
            let (dim, ink, ground, lit) = (ui.style().text_dim, ui.style().text, ui.style().active_bg, ui.style().surface[3]);
            ui.style_mut().active_bg = lit;
            let mut toggle = |on: &mut bool, key: &'static str| {
                if ui.toggle_button(*on, RichText::new(tr(key)).color(if *on { ink } else { dim })).clicked {
                    *on = !*on;
                }
            };
            if text.is_some() {
                toggle(&mut only, "fc_only");
                toggle(&mut opts.ignore_case, "fc_ignore_case");
                toggle(&mut opts.ignore_space, "fc_ignore_space");
            }
            toggle(&mut as_bytes, "fc_bytes");
            ui.style_mut().active_bg = ground;
            ui.add_space(look::GAP);
            ui.label_dim(count);
        });
        if let Some(next) = go {
            self.step(next, false);
        }
        if let Some(side) = copy {
            self.copy_block(side);
        }
        if undo {
            self.undo(false);
        }
        if only != self.only {
            self.only = only;
            self.arrange();
            self.reveal = true;
        }
        if opts != self.opts && self.work.is_none() {
            self.opts = opts;
            if let Some(Body::Text(p)) = &self.body {
                let [a, b] = [p.text[0].lines.clone(), p.text[1].lines.clone()];
                self.spawn(move || {
                    let (ids, rows) = pair::compare([&a, &b], opts);
                    Done::Compared(ids, rows, opts)
                });
            }
        }
        if as_bytes != self.as_bytes {
            self.as_bytes = as_bytes;
            self.reload();
            if self.asking.is_some() {
                self.as_bytes = !as_bytes;
            }
        }
    }

    /// Encoding, line ends and size of both files, or that nothing differs.
    fn facts(&mut self, ui: &mut Ui) {
        let (side, same): ([String; 2], Option<&str>) = match &self.body {
            Some(Body::Text(p)) => {
                let of = |t: &Text| {
                    let end = match t.end() {
                        "\n" => "LF",
                        "\r" => "CR",
                        _ => "CRLF",
                    };
                    let mut s = format!("{}   {end}   {}", t.encoding.name(), fmt_size(t.len()));
                    if t.fixed {
                        s = format!("{s}   {}", tr("fc_fixed"));
                    }
                    s
                };
                ([of(&p.text[0]), of(&p.text[1])], p.blocks.is_empty().then(|| tr("fc_same")))
            }
            Some(Body::Hex(h)) => {
                let none = h.scan.finished.load(Relaxed) && lock(&h.scan.places).is_empty() && lock(&h.scan.error).is_none();
                (h.len.map(fmt_size), none.then(|| tr("fc_same")))
            }
            None => return,
        };
        look::strip(ui, |ui| {
            ui.columns(2, |c| {
                for (c, t) in c.iter_mut().zip(side) {
                    c.label_dim(t);
                }
            });
            if let Some(t) = same {
                ui.label(t);
            }
        });
    }

    fn texts(&mut self, ui: &mut Ui) {
        let (fs, tints, c) = (ui.style().font_size, Tints::now(ui), sc_api::palette());
        let (row_h, bar) = ((ui.painter().line_height(fs, Family::Monospace) + 2.0).ceil(), ui.style().scrollbar_width);
        let cw = ui.painter().text_width(&"0".repeat(100), fs, Family::Monospace) / 100.0;
        let Some(Body::Text(p)) = &mut self.body else { return };
        let n = if self.only { self.shown.len() } else { p.rows.len() };
        let most = p.text.iter().map(|t| t.lines.len()).max().unwrap_or(0);
        let gutter = (most.max(100).to_string().len() as f32 + 2.0) * cw;
        let widest = p.text.iter().flat_map(|t| t.lines.iter()).map(|l| l.text.len()).max().unwrap_or(0);
        // Bytes are no fewer than columns, save for tabs: counting those needs the line itself.
        let widest = if widest > 4096 { widest } else { p.text.iter().flat_map(|t| t.lines.iter()).map(|l| columns(&l.text)).max().unwrap_or(0) };
        let view = ui.available_rect();
        let half = ((view.width() - 1.0) * 0.5).floor();
        let room = half - gutter - cw;
        let mut area = ScrollArea::vertical().id("fc_ui_rows");
        if std::mem::take(&mut self.reveal) {
            let at = |r: usize| if self.only { self.shown.partition_point(|s| *s < r) } else { r };
            let end = p.blocks.iter().find(|b| b.contains(&self.sel.1)).map_or(self.sel.1 + 1, |b| b.end);
            // A few lines around it, the beginning first.
            let (y0, y1) = (at(self.sel.1) as f32 - 3.0, at(end) as f32 + 3.0);
            let rows = (view.height() / row_h - 1.0).max(1.0);
            area = area.keep_visible((y0 * row_h).max(0.0), y1.min(y0 + rows).min(n as f32 + 1.0) * row_h);
        }
        let (sel, shown, only) = (self.sel.0.min(self.sel.1)..self.sel.0.max(self.sel.1) + 1, &self.shown, self.only);
        let editing = &mut self.editing;
        let (mut hit, mut menu, mut double, mut ended) = (None, None, None, None);
        area.show_rows(ui, row_h, n + 1, |ui, seen| {
            let top = ui.cursor().y - seen.start as f32 * row_h;
            ui.hscroll(view, "fc_ui_sideways", |ui, off| {
                for v in seen.filter(|v| *v < n) {
                    let (r, y) = (if only { shown[v] } else { v }, top + v as f32 * row_h);
                    let same = p.rows[r].same;
                    for side in 0..2 {
                        let x = view.left() + side as f32 * (half + 1.0);
                        let cell = Rect::from_min_size(pos(x, y), vec2(half, row_h));
                        let resp = ui.interact(cell, ui.make_id(("fc_ui_cell", r, side)), Sense::CLICK);
                        if resp.clicked {
                            hit = Some((r, side));
                        }
                        if resp.double_clicked {
                            double = Some((r, side));
                        }
                        if resp.secondary_clicked {
                            menu = Some((r, side));
                        }
                        let paint = ui.painter().with_clip(cell);
                        let line = p.line(r, side);
                        if !same {
                            paint.rect(cell, 0.0, tints.0[if line.is_some() { 0 } else { 2 }]);
                        }
                        if sel.contains(&r) {
                            paint.rect(Rect::from_min_size(cell.min, vec2(gutter, row_h)), 0.0, tints.0[3]);
                        }
                        let text_at = Rect::from_min_max(pos(x + gutter, y), cell.max);
                        if let Some((er, es, t)) = editing.as_mut().filter(|e| (e.0, e.1) == (r, side)) {
                            let id = ui.make_id(("fc_ui_edit", *er, *es));
                            let resp = ui.scope_at(text_at, "fc_ui_edit_at", |ui| {
                                ui.style_mut().row_height = row_h;
                                TextEdit::new(t).id(id).monospace().compact().width(text_at.width()).show(ui)
                            });
                            if resp.lost_focus {
                                ended = Some(!ui.input().key_pressed(&Key::Named(NamedKey::Escape)));
                            } else if !resp.has_focus {
                                ui.memory().request_focus(id);
                                ui.request_repaint();
                            }
                            continue;
                        }
                        let Some(l) = line else { continue };
                        let number = (l + 1).to_string();
                        paint.text(pos(x + gutter - cw * (number.len() as f32 + 1.0), y + 1.0), &number, fs, Family::Monospace, c.text_dim);
                        let paint = ui.painter().with_clip(text_at);
                        let x0 = x + gutter - off;
                        let parts = if same { Vec::new() } else { p.inside(r)[side].clone() };
                        let raw = &p.text[side].lines[l].text;
                        let plain = raw.is_ascii();
                        let text = drawn(raw);
                        if !parts.is_empty() && p.line(r, 1 - side).is_some() {
                            for part in parts {
                                let to = |k: usize| {
                                    let head: String = raw.chars().take(k).collect();
                                    let head = drawn(&head);
                                    if plain { head.len() as f32 * cw } else { paint.text_width(&head, fs, Family::Monospace) }
                                };
                                paint.rect(Rect::from_min_max(pos(x0 + to(part.start), y), pos(x0 + to(part.end), y + row_h)), 0.0, tints.0[1]);
                            }
                        }
                        // Of a very long line only what can be seen.
                        let (skip, take) = if plain { ((off / cw) as usize, (half / cw) as usize + 2) } else { (0, usize::MAX) };
                        let skip = skip.min(text.len());
                        paint.text(pos(x0 + skip as f32 * cw, y + 1.0), &text[skip..skip.saturating_add(take).min(text.len())], fs, Family::Monospace, c.text);
                    }
                }
                ((), view.width() + (widest as f32 * cw - room + bar).max(0.0))
            });
        });
        ui.painter().vline(view.left() + half + 0.5, view.top(), view.bottom(), 1.0, ui.style().border);
        if let Some(keep) = ended {
            self.end_edit(keep);
        }
        let shift = ui.input().mods.shift;
        if let Some((r, side)) = hit {
            self.sel = (if shift { self.sel.0 } else { r }, r);
            self.side = side;
        }
        if let Some((r, side)) = double {
            self.start_edit(r, side);
        }
        if let Some((r, side)) = menu {
            if !self.rows().contains(&r) {
                self.sel = (r, r);
            }
            self.side = side;
        }
        let at = menu.and(ui.input().pointer);
        self.menu(ui, at);
    }

    fn menu(&mut self, ui: &mut Ui, at: Option<Pos>) {
        let Some(Body::Text(p)) = &self.body else { return };
        let (rows, side) = (self.rows(), self.side);
        let open = |s: usize| !p.text[s].fixed && self.work.is_none();
        let differ = rows.clone().any(|r| p.rows.get(r).is_some_and(|r| !r.same));
        let any = !p.lines(rows.clone(), side).is_empty();
        let mut act = 0;
        ui.context_menu("fc_ui_menu", at, |ui| {
            let mut item = |on: bool, t: String, key: &str, n: i32| {
                if on && ui.menu_item(&t, key).clicked {
                    act = n;
                }
            };
            item(differ && open(1), format!("{} →", tr("fc_copy")), "", 1);
            item(differ && open(0), format!("← {}", tr("fc_copy")), "", 2);
            item(open(side), tr("fc_edit").into(), "Enter", 3);
            item(open(side), tr("fc_insert").into(), "Ins", 4);
            item(open(side) && any, tr("fc_delete").into(), "Del", 5);
            item(any, tr("fc_clipboard").into(), "Ctrl+C", 6);
        });
        self.act(ui, act);
    }

    fn act(&mut self, ui: &mut Ui, act: i32) {
        let (rows, side) = (self.rows(), self.side);
        match act {
            1 | 2 => self.edit(|p| p.copy(rows, if act == 1 { 1 } else { 0 })),
            3 => self.start_edit(self.sel.1, side),
            4 => {
                self.edit(|p| p.insert(rows.start, side));
                // The new line may have paired up elsewhere.
                if let Some(Body::Text(p)) = &self.body {
                    let line = p.lines(rows.start..rows.start + 1, side).start;
                    self.sel = (rows.start, rows.start);
                    if p.text[side].lines.get(line).is_some_and(|l| l.text.is_empty()) {
                        self.start_edit(rows.start, side);
                    }
                }
            }
            5 => {
                self.sel = (rows.start, rows.start);
                self.edit(|p| p.delete(rows, side));
            }
            6 => {
                if let Some(Body::Text(p)) = &self.body {
                    let t: Vec<&str> = p.text[side].lines[p.lines(rows, side)].iter().map(|l| l.text.as_str()).collect();
                    ui.memory().clipboard_set(&t.join("\n"));
                }
            }
            _ => {}
        }
    }

    fn hex(&mut self, ui: &mut Ui) {
        let (fs, tints, c) = (ui.style().font_size, Tints::now(ui), sc_api::palette());
        let (row_h, bar) = ((ui.painter().line_height(fs, Family::Monospace) + 2.0).ceil(), ui.style().scrollbar_width);
        let cw = ui.painter().text_width(&"0".repeat(100), fs, Family::Monospace) / 100.0;
        let view = ui.available_rect();
        let Some(Body::Hex(h)) = &mut self.body else { return };
        let total = h.len[0].max(h.len[1]).div_ceil(BYTES_A_ROW);
        let mut area = ScrollArea::vertical().id("fc_ui_bytes");
        let places = lock(&h.scan.places).clone();
        if h.at.is_none() && !places.is_empty() {
            (h.at, self.reveal) = (Some(0), true);
        }
        if let (true, Some(r)) = (std::mem::take(&mut self.reveal), h.at.and_then(|k| places.get(k))) {
            let row = r.start / BYTES_A_ROW;
            if row < h.base + WINDOW / 8 || row >= h.base + WINDOW * 7 / 8 {
                h.base = row.saturating_sub(WINDOW / 2).min(total.saturating_sub(WINDOW));
                area = area.offset((row - h.base) as f32 * row_h);
            }
            let y = (row - h.base) as f32 * row_h;
            area = area.keep_visible((y - 3.0 * row_h).max(0.0), y + 4.0 * row_h);
        }
        let n = (total - h.base).min(WINDOW);
        let digits = format!("{:X}", h.len[0].max(h.len[1])).len().max(8) as f32;
        let half = ((view.width() - 1.0) * 0.5).floor();
        // Offset, the bytes, and their characters.
        let (hex_x, text_x) = ((digits + 2.0) * cw, (digits + 2.0 + 3.0 * BYTES_A_ROW as f32 + 1.0) * cw);
        let whole = text_x + (BYTES_A_ROW as f32 + 1.0) * cw;
        let (base, files) = (h.base, &mut h.files);
        let out = area.show_rows(ui, row_h, n as usize + 1, |ui, seen| {
            let top = ui.cursor().y - seen.start as f32 * row_h;
            ui.hscroll(view, "fc_ui_sideways_bytes", |ui, off| {
                let first = (base + seen.start as u64) * BYTES_A_ROW;
                for (side, f) in files.iter_mut().enumerate() {
                    let data = bytes::piece(f, first, seen.len() * BYTES_A_ROW as usize);
                    let pane = Rect::from_min_size(pos(view.left() + side as f32 * (half + 1.0), view.top()), vec2(half, view.height()));
                    let paint = ui.painter().with_clip(pane);
                    let x0 = pane.left() + cw - off;
                    for (k, row) in data.chunks(BYTES_A_ROW as usize).enumerate() {
                        let (at, y) = (first + k as u64 * BYTES_A_ROW, top + (seen.start + k) as f32 * row_h);
                        let to = at + row.len() as u64;
                        for r in places[places.partition_point(|r| r.end <= at)..].iter().take_while(|r| r.start < to) {
                            let (a, b) = ((r.start.max(at) - at) as f32, (r.end.min(to) - at) as f32);
                            for (x, w, cut) in [(hex_x, 3.0, cw), (text_x, 1.0, 0.0)] {
                                paint.rect(Rect::from_min_max(pos(x0 + x + a * w * cw, y), pos(x0 + x + b * w * cw - cut, y + row_h)), 0.0, tints.0[1]);
                            }
                        }
                        let hex: String = row.iter().map(|b| format!("{b:02X} ")).collect();
                        let text: String = row.iter().map(|b| if (b' '..0x7f).contains(b) { *b as char } else { '.' }).collect();
                        paint.text(pos(x0, y + 1.0), &format!("{at:0w$X}", w = digits as usize), fs, Family::Monospace, c.text_dim);
                        paint.text(pos(x0 + hex_x, y + 1.0), &hex, fs, Family::Monospace, c.text);
                        paint.text(pos(x0 + text_x, y + 1.0), &text, fs, Family::Monospace, c.text);
                    }
                }
                ((), view.width() + (whole + cw + bar - half).max(0.0))
            });
        });
        ui.painter().vline(view.left() + half + 0.5, view.top(), view.bottom(), 1.0, ui.style().border);
        // At an end of what can be scrolled: the next part, with the same rows in view.
        let (row, room) = ((out.offset / row_h) as u64, (view.height() / row_h) as u64 + 2);
        let to = if row < 8 && h.base > 0 { h.base.saturating_sub(WINDOW / 2) } else if row + room + 8 > n && h.base + n < total { (h.base + WINDOW / 2).min(total - WINDOW) } else { h.base };
        if to != h.base {
            let y = out.offset + (h.base as f32 - to as f32) * row_h;
            h.base = to;
            ScrollArea::vertical().id("fc_ui_bytes").offset(y).show_rows(ui, row_h, WINDOW as usize + 1, |_, _| ());
            ui.request_repaint();
        }
    }

    fn keys(&mut self, ui: &mut Ui) {
        if ui.memory().wants_keyboard() || self.asking.is_some() {
            return;
        }
        let keys: Vec<_> = ui.input().keys.iter().map(|k| (k.key.clone(), k.mods)).collect();
        let n = match &self.body {
            Some(Body::Text(p)) => p.rows.len(),
            _ => 0,
        };
        for (k, m) in keys {
            let to = |v: &mut View, by: isize| {
                let all: isize = if v.only { v.shown.len() } else { n } as isize;
                let at = if v.only { v.shown.partition_point(|s| *s < v.sel.1) } else { v.sel.1 } as isize;
                let r = at.saturating_add(by).clamp(0, (all - 1).max(0)) as usize;
                let r = if v.only { v.shown.get(r).copied().unwrap_or(0) } else { r };
                v.sel = (if m.shift { v.sel.0 } else { r }, r);
                v.reveal = true;
            };
            match k {
                Key::Named(NamedKey::F8) => self.step(true, false),
                Key::Named(NamedKey::F7) => self.step(false, false),
                Key::Named(NamedKey::ArrowDown) if m.alt => self.step(true, false),
                Key::Named(NamedKey::ArrowUp) if m.alt => self.step(false, false),
                Key::Named(NamedKey::ArrowRight) if m.alt => self.copy_block(1),
                Key::Named(NamedKey::ArrowLeft) if m.alt => self.copy_block(0),
                Key::Named(NamedKey::ArrowDown) if n > 0 => to(self, 1),
                Key::Named(NamedKey::ArrowUp) if n > 0 => to(self, -1),
                Key::Named(NamedKey::PageDown) if n > 0 => to(self, 30),
                Key::Named(NamedKey::PageUp) if n > 0 => to(self, -30),
                Key::Named(NamedKey::Home) if n > 0 => to(self, isize::MIN),
                Key::Named(NamedKey::End) if n > 0 => to(self, isize::MAX),
                Key::Named(NamedKey::Tab) if n > 0 => self.side = 1 - self.side,
                Key::Named(NamedKey::Enter) => self.act(ui, 3),
                Key::Named(NamedKey::Insert) => self.act(ui, 4),
                Key::Named(NamedKey::Delete) => self.act(ui, 5),
                Key::Character(c) if m.ctrl => match c.to_lowercase().as_str() {
                    "c" => self.act(ui, 6),
                    "z" => self.undo(m.shift),
                    "y" => self.undo(true),
                    "s" => {
                        let _ = self.save(0) && self.save(1);
                    }
                    "a" if n > 0 => self.sel = (0, n - 1),
                    _ => continue,
                },
                _ => continue,
            }
            ui.request_repaint();
        }
    }

    fn ask(&mut self, ui: &mut Ui) {
        let Some(after) = self.asking else { return };
        let names: Vec<String> = match &self.body {
            Some(Body::Text(p)) => p.text.iter().filter(|t| t.changed()).map(|t| t.path.display().to_string()).collect(),
            _ => Vec::new(),
        };
        look::strip(ui, |ui| {
            ui.label(tr("fc_unsaved"));
            names.iter().for_each(|n| ui.label_wrapped(n));
        });
        let go = match look::buttons(ui, &[(tr("fc_save"), true), (tr("fc_discard"), true), (tr("fc_cancel"), true)]) {
            Some(0) => {
                self.asking = None;
                self.save(0) && self.save(1)
            }
            Some(1) => true,
            Some(_) => {
                self.asking = None;
                if let Some(d) = &self.done {
                    self.paths = d.clone();
                }
                false
            }
            None => false,
        };
        if go {
            match after {
                After::Close => self.closed = true,
                After::Load => self.start(),
            }
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Pane for View {
    fn title(&self) -> String {
        tr("fc_name").into()
    }
    fn size(&self) -> (f32, f32) {
        (1200.0, 760.0)
    }
    fn closed(&self) -> bool {
        self.closed
    }
    fn busy(&self) -> bool {
        self.changed()
    }
    fn closing(&mut self) -> bool {
        self.end_edit(true);
        if self.changed() {
            self.asking = Some(After::Close);
        }
        self.asking.is_none()
    }
    fn ui(&mut self, ui: &mut Ui) {
        self.poll();
        self.keys(ui);
        self.header(ui);
        self.tools(ui);
        if let Some(e) = self.error.clone() {
            look::strip(ui, |ui| ui.label_wrapped(&e));
        }
        self.ask(ui);
        self.facts(ui);
        if let Some(Body::Hex(h)) = &self.body {
            if let Some(e) = lock(&h.scan.error).clone() {
                look::strip(ui, |ui| ui.label_wrapped(&e));
            } else if !h.scan.finished.load(Relaxed) {
                ui.repaint_handle().request_after(Duration::from_millis(150));
                let (read, all) = (h.scan.done.load(Relaxed), h.len[0].min(h.len[1]).max(1));
                look::strip(ui, |ui| ui.progress_bar(read as f32 / all as f32, None));
            }
        }
        look::card_fill(ui, 0.0, 0.0, |ui| match &self.body {
            Some(Body::Text(_)) => self.texts(ui),
            Some(Body::Hex(_)) => self.hex(ui),
            None => {}
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::input::Mods;
    use guirust::testing::Harness;

    struct A(View);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.style().spacing = vec2(6.0, 6.0);
            fr.style().control_gap = Some(1.0);
            fr.style().tile_gap = 1.0;
            fr.central_panel(1.0, |ui| self.0.ui(ui));
        }
    }

    fn settle(h: &mut Harness<A>) {
        for _ in 0..300 {
            h.step();
            if h.app.0.work.is_none() && !matches!(&h.app.0.body, Some(Body::Hex(x)) if !x.scan.finished.load(Relaxed)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        h.step();
        h.step();
    }

    fn window(name: &str, a: &[u8], b: &[u8]) -> (Harness<A>, PathBuf) {
        sc_net::testing::host();
        let dir = std::env::temp_dir().join(format!("sc_compare_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = [dir.join("a.txt"), dir.join("b.txt")];
        std::fs::write(&files[0], a).unwrap();
        std::fs::write(&files[1], b).unwrap();
        let mut h = Harness::new(A(View::open(files, [dir.clone(), dir.clone()])), (1200.0, 760.0));
        settle(&mut h);
        (h, dir)
    }

    fn pair(h: &Harness<A>) -> &Pair {
        match &h.app.0.body {
            Some(Body::Text(p)) => p,
            _ => panic!("no texts: {:?}", h.app.0.error),
        }
    }

    fn on(h: &Harness<A>, text: &str) -> Pos {
        h.text_rects(text).last().unwrap_or_else(|| panic!("{text}: {:?}", h.texts())).center()
    }

    fn press(h: &mut Harness<A>, text: &str) {
        h.click(on(h, text));
        h.step();
        h.step();
    }

    const CTRL: fn() -> Mods = || Mods { ctrl: true, ..Default::default() };

    #[test]
    fn parts_go_over_and_are_saved() {
        let (mut h, dir) = window("copy", b"one\ntwo\nthree\nfour\n", b"one\r\n2\r\nthree\r\n");
        assert_eq!((pair(&h).blocks.len(), h.app.0.sel), (2, (1, 1)));
        press(&mut h, &format!("{} →", tr("fc_copy")));
        // It went on to the next one.
        assert_eq!((pair(&h).blocks.len(), h.app.0.sel), (1, (3, 3)));
        press(&mut h, &format!("{} →", tr("fc_copy")));
        assert!(pair(&h).text[1].lines[1].text == "two" && h.texts().iter().any(|t| t == tr("fc_same")));
        press(&mut h, tr("fc_undo"));
        assert_eq!(pair(&h).blocks.len(), 1);
        // Closing asks, and saves.
        assert!(h.app.0.busy() && !h.app.0.closing());
        h.step();
        assert!(h.texts().iter().any(|t| t == tr("fc_unsaved")));
        let save = h.text_rects(tr("fc_save")).into_iter().max_by(|a, b| a.min.y.total_cmp(&b.min.y)).unwrap();
        h.click(save.center());
        h.step();
        assert!(h.app.0.closed() && !h.app.0.busy());
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"one\r\ntwo\r\nthree\r\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lines_are_edited_in_place() {
        let (mut h, dir) = window("edit", b"alpha\nbeta\n", b"alpha\ngamma\n");
        h.double_click(on(&h, "gamma"));
        h.step();
        h.step();
        h.key(Key::Character("a".into()), CTRL());
        h.type_text("beta");
        h.named(NamedKey::Enter);
        h.step();
        assert!(pair(&h).blocks.is_empty(), "{:?}", pair(&h).text[1].lines);
        // Escape leaves it as it was.
        h.double_click(on(&h, "alpha"));
        h.step();
        h.step();
        h.type_text("x");
        h.named(NamedKey::Escape);
        h.step();
        assert!(h.app.0.editing.is_none() && pair(&h).text[1].lines[0].text == "alpha");
        h.right_click(on(&h, "alpha"));
        h.step();
        h.step();
        press(&mut h, tr("fc_delete"));
        assert_eq!(pair(&h).text[1].lines.len(), 1);
        h.key(Key::Character("z".into()), CTRL());
        h.key(Key::Character("z".into()), CTRL());
        assert!(!pair(&h).changed());
        // Changed by someone else in the meantime.
        h.key(Key::Character("y".into()), CTRL());
        std::fs::write(dir.join("b.txt"), "something else").unwrap();
        h.key(Key::Character("s".into()), CTRL());
        assert!(h.app.0.error.is_some() && h.app.0.busy());
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"something else");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn differences_are_stepped_and_filtered() {
        let text = |odd: &str| (0..500).map(|i| if i % 100 == 50 { format!("{odd} {i}\n") } else { format!("line {i}\n") }).collect::<String>();
        let (mut h, dir) = window("step", text("Left").as_bytes(), text("left").as_bytes());
        assert_eq!((pair(&h).blocks.len(), h.app.0.sel.1), (5, 50));
        assert!(h.texts().iter().any(|t| t == "Left 50"));
        press(&mut h, &format!("↓ {}", tr("fc_next")));
        h.named(NamedKey::F8);
        h.step();
        assert_eq!(h.app.0.sel.1, 250);
        assert!(h.texts().iter().any(|t| t == "Left 250") && h.texts().iter().any(|t| t == "3 / 5"));
        h.named(NamedKey::F7);
        assert_eq!(h.app.0.sel.1, 150);
        press(&mut h, tr("fc_only"));
        assert!(h.texts().iter().any(|t| t == "left 450") && !h.texts().iter().any(|t| t == "line 149"));
        press(&mut h, tr("fc_ignore_case"));
        settle(&mut h);
        assert!(pair(&h).blocks.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bytes_side_by_side() {
        let mut a: Vec<u8> = (0..=255).cycle().take(300_000).collect();
        a[1] = 0;
        let mut b = a.clone();
        b[200_000] ^= 1;
        b.truncate(299_990);
        let (h, dir) = window("bytes", &a, &b);
        assert!(matches!(h.app.0.body, Some(Body::Hex(_))));
        let at = format!("{:08X}", 200_000 / 16 * 16);
        assert_eq!(h.text_rects(&at).len(), 2, "{:?}", h.texts());
        assert!(h.texts().iter().any(|t| t == "1 / 2"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn large_bytes_are_reached() {
        let len = WINDOW * 3 * BYTES_A_ROW;
        let (mut h, dir) = window("large", b"\0", b"\0");
        for f in ["a.txt", "b.txt"] {
            File::options().write(true).open(dir.join(f)).unwrap().set_len(len).unwrap();
        }
        let f = File::options().write(true).open(dir.join("b.txt")).unwrap();
        {
            use std::io::{Seek, SeekFrom, Write};
            (&f).seek(SeekFrom::Start(len - 5)).unwrap();
            (&f).write_all(b"x").unwrap();
        }
        h.app.0.as_bytes = true;
        h.app.0.start();
        settle(&mut h);
        let at = format!("{:08X}", len - 16);
        assert_eq!(h.text_rects(&at).len(), 2, "{:?}", h.texts());
        // Up to the top, one part after the other.
        h.move_to(pos(600.0, 400.0));
        for _ in 0..10 {
            h.scroll(1e9);
            h.step();
        }
        assert_eq!(h.text_rects("00000000").len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_cannot_be_compared() {
        let (mut h, dir) = window("none", b"a", b"b");
        h.app.0.paths[1] = dir.to_string_lossy().into_owned();
        h.app.0.reload();
        settle(&mut h);
        assert!(h.app.0.body.is_none() && h.app.0.error.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `SC_PICTURES=<folder>`: what it looks like.
    #[test]
    #[ignore]
    fn pictures() {
        let to = PathBuf::from(std::env::var("SC_PICTURES").unwrap());
        let a = "fn main() {\n\tlet name = \"world\";\n\tprintln!(\"Hello {name}\");\n}\n\n// one more\nfn other() {}\n";
        let b = "fn main() {\n\tlet name = \"there\";\n\tlet n = 3;\n\tprintln!(\"Hello {name}\");\n}\n\nfn other() {}\n";
        let (h, dir) = window("picture", a.as_bytes(), b.as_bytes());
        h.save_png(&to.join("texts.png"));
        std::fs::remove_dir_all(dir).unwrap();
        let (h, dir) = window("picture", &a.bytes().chain([0, 1, 2, 3, 0]).collect::<Vec<_>>(), &b.bytes().chain([0, 1, 2, 3, 0]).collect::<Vec<_>>());
        h.save_png(&to.join("bytes.png"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
