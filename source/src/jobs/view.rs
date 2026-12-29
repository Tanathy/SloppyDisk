//! The jobs window. One running job alone: a narrow window with its details. Otherwise
//! the queue: a card per running job (fewer details the more there are), the drives
//! in use with their job counts, what needs the user (existing files, an overloaded
//! drive), and the table of all jobs. A row opens to the job's existing files, its
//! rules and its sources with their own speed limits. The cards and the table scroll
//! on their own; a window too low for that scrolls as a whole.

use super::*;
use crate::copy::Act;
use guirust::geom::{Color, Pos};
use guirust::paint::Painter;
use guirust::text::Family;
use guirust::ui::{Button, RichText, ScrollArea, TextEdit};
use guirust::keyboard::{Key, NamedKey};
use guirust::{Frame, ViewportOptions};
use std::hash::Hash;
use std::time::SystemTime;

/// Inner size of the window with one job, and with the queue.
const NARROW: (f32, f32) = (500.0, 444.0);
const WIDE: (f32, f32) = (980.0, 720.0);
/// Space left and right of the content.
const PAD: f32 = 14.0;
/// Narrowest card, tiny card and drive cell.
const CARD_W: f32 = 220.0;
const TINY_W: f32 = 165.0;
const DRIVE_W: f32 = 170.0;
/// Below this width the queue table stacks each job on two lines.
const STACK_W: f32 = 700.0;
/// Rows listed in an open job (existing files, sources); the rest is counted.
const LISTED: usize = 50;
/// The "MB" of `util::fmt_size`, so a limit is the speed the graph shows.
const MB: f64 = (1 << 20) as f64;
/// The table keeps this much of the window beside many cards, but only `LIST_MIN` where
/// the first row of cards would be cut; the cards keep `CARDS_H`.
const LIST_H: f32 = 240.0;
const LIST_MIN: f32 = 110.0;
const CARDS_H: f32 = 120.0;
/// Extra room before a window that scrolls as a whole splits again: its scroll bar
/// can wrap one more row of drives, and the two layouts must not alternate.
const SPLIT_SLACK: f32 = 150.0;
const ACTS: [(Act, &str); 4] = [(Act::Overwrite, "conf_replace"), (Act::OverwriteOlder, "conf_replace_older"), (Act::Skip, "skip"), (Act::Rename, "conf_keep_both")];

/// How much a card shows: alone in the window, among up to four, five or six, more.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Single,
    Wide,
    Low,
    Tiny,
}

enum Todo {
    Cancel(u64),
    /// A device's job count by hand; None: back to Auto.
    Ops(String, Option<usize>),
    Review(u64),
    StartAll,
    PauseAll,
}

#[derive(Clone, Copy)]
enum Icon {
    Play,
    Pause,
    Cross,
    Right,
    Down,
    Warn,
}

/// Heights of the last frame: the cards, the fixed parts between cards and table
/// rows, all rows of the table.
#[derive(Clone, Copy, Default, PartialEq)]
struct Heights {
    cards: f32,
    /// The first row of the cards.
    first: f32,
    fixed: f32,
    rows: f32,
    /// The window scrolled as a whole.
    whole: bool,
}

/// The job the table has to scroll to, and its place among the rows once drawn.
#[derive(Clone, Copy, Default)]
struct Reveal(Option<(u64, Option<f32>)>);

/// Up to `n` cells side by side on cards of one height, a gap between and under them;
/// `f` draws cell `k`.
fn cells(ui: &mut Ui, n: usize, used: usize, mut f: impl FnMut(&mut Ui, usize)) {
    let (gutter, spacing, gap) = (ui.style().gutter, ui.style().spacing.y, theme::l().gap);
    let (under, top) = (ui.painter().mark(), ui.cursor().y);
    ui.style_mut().gutter = gap;
    let spans = ui.columns(n, |cols| {
        for (k, c) in cols.iter_mut().enumerate().take(used) {
            f(c, k);
        }
        cols.iter().take(used).map(|c| (c.max_rect().left(), c.max_rect().right())).collect::<Vec<_>>()
    });
    ui.style_mut().gutter = gutter;
    ui.add_space(-spacing);
    let bottom = ui.cursor().y;
    for (x0, x1) in spans {
        behind(ui, under, Rect::from_min_max(pos(x0, top), pos(x1, bottom)));
    }
    ui.add_space(gap);
}

/// A card under what was drawn since `mark`.
fn behind(ui: &Ui, mark: usize, r: Rect) {
    let fill = ui.style().surface[1];
    ui.painter().surface_at(mark, r, 0.0, fill, None);
}

/// A conflict as the table shows it.
struct Clash {
    id: u64,
    dst: PathBuf,
    new: (u64, Option<SystemTime>),
    old: (u64, Option<SystemTime>),
}

fn fs() -> f32 {
    theme::l().font_size
}

fn strong_w(p: &Painter, s: &str) -> f32 {
    p.text_width(s, fs(), Family::Strong)
}

fn strong(p: &Painter, at: Pos, s: &str, c: Color) {
    p.text(at, s, fs(), Family::Strong, c);
}

fn draw_icon(p: &Painter, m: Pos, icon: Icon, c: Color) {
    match icon {
        Icon::Play => p.convex(vec![pos(m.x - 4.0, m.y - 5.0), pos(m.x + 5.0, m.y), pos(m.x - 4.0, m.y + 5.0)], c),
        Icon::Pause => {
            for x in [m.x - 4.0, m.x + 1.0] {
                p.rect(Rect::from_min_size(pos(x, m.y - 5.0), vec2(3.0, 10.0)), 0.0, c);
            }
        }
        Icon::Cross => gfx::cross(p, m, 4.0, 1.2, c),
        Icon::Right => p.convex(vec![pos(m.x - 2.5, m.y - 4.5), pos(m.x + 2.5, m.y), pos(m.x - 2.5, m.y + 4.5)], c),
        Icon::Down => p.convex(vec![pos(m.x - 4.5, m.y - 2.5), pos(m.x + 4.5, m.y - 2.5), pos(m.x, m.y + 2.5)], c),
        Icon::Warn => {
            let (a, b, d) = (pos(m.x, m.y - 6.0), pos(m.x + 7.0, m.y + 6.0), pos(m.x - 7.0, m.y + 6.0));
            p.polyline(vec![a, b, d, a], 1.2, c);
            p.line(pos(m.x, m.y - 1.5), pos(m.x, m.y + 2.0), 1.2, c);
            p.rect(Rect::from_center_size(pos(m.x, m.y + 4.0), vec2(1.2, 1.2)), 0.0, c);
        }
    }
}

fn button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    Button::new(text).enabled(enabled).show(ui).clicked
}

/// Width `button` takes.
fn button_w(ui: &Ui, text: &str) -> f32 {
    ui.text_size(&RichText::new(text)).0 + ui.style().padding.x * 2.0
}

/// Width of a speed limit field: its hint fits.
fn limit_w(ui: &Ui) -> f32 {
    (gfx::width(ui.painter(), tr("no_limit")) + 16.0).max(72.0).ceil()
}

/// Room for a drive's job count between its two buttons.
fn count_w(ui: &Ui) -> f32 {
    strong_w(ui.painter(), &MAX_OPS.to_string()) + 12.0
}

/// `icon_button` on the fill of a button.
fn icon_box(ui: &mut Ui, r: Rect, salt: impl Hash, icon: Icon, c: Color, tip: &str) -> bool {
    let fill = ui.style().surface[2];
    ui.painter().rect(r, theme::l().radius_button, fill);
    icon_button(ui, r, salt, icon, c, tip)
}

/// A drawn icon as a button at an exact rect; neutral fill under the pointer.
fn icon_button(ui: &mut Ui, r: Rect, salt: impl Hash, icon: Icon, c: Color, tip: &str) -> bool {
    let resp = ui.interact(r, ui.make_id(salt), Sense::CLICK);
    if resp.hovered {
        let fill = ui.style().hover;
        ui.painter().rect(r, theme::l().radius, fill);
    }
    draw_icon(ui.painter(), r.center(), icon, c);
    if !tip.is_empty() {
        ui.tooltip(&resp, tip);
    }
    resp.clicked
}

/// The page showing through a card.
fn hairline(ui: &Ui, x0: f32, x1: f32, y: f32) {
    let c = ui.style().surface[0];
    ui.painter().hline(x0, x1, y, 1.0, c);
}

/// Lines to keep for a text that changes (`n` now) in `room`: the most it has had, so
/// what is under it stays in place.
fn held(ui: &mut Ui, salt: impl Hash, room: f32, n: usize) -> usize {
    let id = ui.make_id(("held", salt));
    let mut memory = ui.memory();
    let (at, most) = memory.data::<(f32, usize)>(id);
    *most = if *at == room { n.max(*most) } else { n };
    *at = room;
    *most
}

/// Wrapped text between `x0` and `x1`, after a lead in its own face on the first
/// line; the following lines hang under the text. Returns the block's rect.
fn hang(ui: &mut Ui, x: (f32, f32), lead: (&str, Family, Color), text: &str, c: Color) -> Rect {
    hang_held(ui, x, lead, text, c, None::<()>)
}

/// `hang` for a text that changes while it is shown (see `held`).
fn hang_held(ui: &mut Ui, (x0, x1): (f32, f32), (lead, fam, lead_c): (&str, Family, Color), text: &str, c: Color, hold: Option<impl Hash>) -> Rect {
    let lh = gfx::line_height(ui.painter());
    let lw = if lead.is_empty() { 0.0 } else { ui.painter().text_width(lead, fs(), fam) + 8.0 };
    let lines = if text.is_empty() { Vec::new() } else { ui.wrap(text, fs(), (x1 - x0 - lw).max(40.0)) };
    let n = lines.len().max(1);
    let n = hold.map_or(n, |salt| held(ui, salt, x1 - x0, n));
    let r = ui.allocate(vec2(ui.available_width(), n as f32 * lh));
    let p = ui.painter();
    p.text(pos(x0, r.top()), lead, fs(), fam, lead_c);
    for (i, l) in lines.iter().enumerate() {
        gfx::text_top(p, pos(x0 + lw, r.top() + i as f32 * lh), l, c);
    }
    r
}

/// A label with its percentage at the right and a bar under them.
fn bar_row(ui: &mut Ui, (x0, x1): (f32, f32), salt: impl Hash, label: &str, frac: f32, fill: Color, thick: f32) {
    let c = theme::p();
    let frac = frac.clamp(0.0, 1.0);
    let pct = format!("{:.0}%", (frac * 100.0).floor());
    let pw = gfx::width(ui.painter(), "100%") + 8.0;
    let r = hang_held(ui, (x0, x1 - pw), ("", Family::Proportional, c.text), label, c.text, Some(salt));
    gfx::text_top(ui.painter(), pos(x1 - gfx::width(ui.painter(), &pct), r.top()), &pct, c.text);
    track(ui, (x0, x1), frac, fill, thick);
}

fn track(ui: &mut Ui, (x0, x1): (f32, f32), frac: f32, fill: Color, thick: f32) {
    let r = ui.allocate(vec2(ui.available_width(), thick));
    let bar = Rect::from_min_max(pos(x0, r.top()), pos(x1, r.bottom()));
    let p = ui.painter();
    p.rect(bar, 0.0, theme::p().cursor_inactive);
    p.rect(Rect::from_min_size(bar.min, vec2(bar.width() * frac.clamp(0.0, 1.0), thick)), 0.0, fill);
}

/// A speed limit field (MB/s as typed), `hint` in it while there is none; true when it changed.
fn limit_field(ui: &mut Ui, r: Rect, salt: impl Hash + Copy, hint: &str, text: &mut String) -> bool {
    let id = ui.make_id(("limit", salt));
    // Its fill comes from the card, which this scope is not known to be on.
    let fill = ui.style().surface[2];
    let input = std::mem::replace(&mut ui.style_mut().input, fill);
    let changed = ui.scope_at(r, ("limit-at", salt), |ui| TextEdit::new(text).id(id).width(r.width()).compact().lead(4.0).hint(hint).show(ui).changed);
    ui.style_mut().input = input;
    changed
}

/// "12,5" or "12.5" MB/s as bytes per second; anything else is no limit.
fn mbps(text: &str) -> u64 {
    (text.trim().replace(',', ".").parse::<f64>().unwrap_or(0.0).max(0.0) * MB) as u64
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// 2 s tolerance (FAT): closer dates count as equal.
fn newer(a: Option<SystemTime>, b: Option<SystemTime>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a > b + Duration::from_secs(2))
}

/// What an answer does to this file, in words.
fn outcome(k: &Clash, act: Option<Act>) -> String {
    let same = k.new.0 == k.old.0 && !newer(k.new.1, k.old.1) && !newer(k.old.1, k.new.1);
    match act {
        None if same => tr("conf_same").into(),
        None => String::new(),
        Some(Act::Overwrite) => tr("conf_will_replace").into(),
        Some(Act::Skip) => tr("conf_stays").into(),
        Some(Act::Rename) => trf("conf_saved_as", &[&crate::copy::free_name(&k.dst).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()]),
        Some(Act::OverwriteOlder) if newer(k.new.1, k.old.1) => tr("conf_will_replace").into(),
        Some(Act::OverwriteOlder) if same => tr("conf_same_skip").into(),
        Some(Act::OverwriteOlder) => tr("conf_newer_skip").into(),
    }
}

impl Task {
    fn toggle(&mut self) {
        let e = &self.progress.engine;
        match self.state() {
            State::Running => e.paused.store(true, Ordering::Relaxed),
            State::Paused => e.paused.store(false, Ordering::Relaxed),
            State::Held => self.held = false,
            State::Waiting => self.held = true,
            State::Ask => {}
        }
    }

    /// The highest speed on the graph, per second.
    fn peak(&self) -> f32 {
        self.speed.iter().copied().fold(0.0, f32::max)
    }

    /// `peak` in MB as the limit fields count; empty: none yet, or not measured in bytes.
    fn peak_mb(&self) -> String {
        if self.bytes() && self.peak() > 0.0 { format!("{:.1}", self.peak() as f64 / MB) } else { String::new() }
    }

    /// The open conflicts: all ids, and the first `LISTED` in full.
    fn clashes(&self) -> (Vec<u64>, Vec<Clash>) {
        let v = self.progress.engine.conflicts.lock().unwrap_or_else(|e| e.into_inner());
        (v.iter().map(|k| k.id).collect(), v.iter().take(LISTED).map(|k| Clash { id: k.id, dst: k.dst.clone(), new: k.new, old: k.old }).collect())
    }

    /// Hands the picked answers to the worker. A job that was only waiting for them
    /// queues for its devices again.
    fn apply_picks(&mut self, all: Option<Act>) {
        let e = &self.progress.engine;
        if self.state() == State::Ask {
            e.parked.store(true, Ordering::Relaxed);
        }
        let later = self.later && all.is_some();
        for (i, p) in self.picks.drain(..).enumerate() {
            e.answer(p.id, p.act, later && i == 0);
            // Taken off at once so the table shows what is left; the worker uses the answer.
            if let Ok(mut v) = e.conflicts.lock() {
                v.retain(|k| k.id != p.id);
            }
        }
    }
}

impl Jobs {
    /// The queue layout: more than one job, or one that waits. A job whose devices are
    /// still looked up is about to start.
    fn wide(&self) -> bool {
        self.tasks.len() > 1 || !self.tasks.iter().any(|t| t.live() || t.route.is_some() && t.path.is_none())
    }

    fn window_title(&self, wide: bool) -> String {
        let live = self.tasks.iter().filter(|t| t.live()).count();
        match (wide, live) {
            (false, _) => self.tasks[0].title().to_string(),
            (true, 0) => tr("jobs_idle").into(),
            (true, n) => trf("jobs_running", &[&n.to_string()]),
        }
    }

    /// Call at the start of every frame of every window. In the jobs window it
    /// draws the content and returns true (the caller draws nothing else there); in
    /// the main window it keeps the jobs window open while wanted.
    pub fn viewport(&mut self, f: &mut Frame) -> bool {
        if f.viewport() == VIEWPORT {
            theme::apply(&mut f.style());
            if self.tasks.is_empty() {
                return true;
            }
            let wide = self.wide();
            if crate::chrome::put_away_bar(f, &self.window_title(wide)) {
                self.window = false;
            }
            f.central_panel_m(guirust::Margins { left: 1.0, top: 1.0, right: 1.0, bottom: 1.0 }, |ui| {
                if ui.input().key_pressed(&Key::Named(NamedKey::Escape)) && !ui.memory().wants_keyboard() {
                    self.window = false;
                }
                sc_api::look::on_card(ui, |ui| self.content(ui, wide));
            });
            crate::chrome::frame(f);
            return true;
        }
        if f.viewport_closed(VIEWPORT) {
            self.window = false;
        }
        if self.window && !self.tasks.is_empty() {
            // Only where it opens: jobs that come and go do not resize it.
            let size = if self.tasks.len() > 1 { WIDE } else { NARROW };
            f.show_viewport(VIEWPORT, ViewportOptions { title: tr("jobs").into(), size, min_size: Some((420.0, 260.0)), resizable: true, placement: if theme::l().popup_center { guirust::Placement::OverMain } else { guirust::Placement::Os }, decorations: false, modal: false, ..Default::default() });
        }
        false
    }

    fn content(&mut self, ui: &mut Ui, wide: bool) {
        let live: Vec<usize> = (0..self.tasks.len()).filter(|&i| self.tasks[i].live()).collect();
        let mut todo = Vec::new();
        if wide {
            self.overview(ui, &live, &mut todo);
        } else {
            let (all, fill) = (ui.available_rect(), ui.style().surface[1]);
            ui.painter().rect(all, 0.0, fill);
            ScrollArea::vertical().id("jobs_scroll").show(ui, |ui| cells(ui, 1, 1, |ui, _| card(ui, &mut self.tasks[0], Look::Single, &mut todo)));
        }
        for t in todo {
            match t {
                Todo::Cancel(id) => self.cancel(id),
                Todo::Ops(key, n) => {
                    crate::volume::set_manual(&key, n.map(|n| n.clamp(1, MAX_OPS)));
                    if n.is_none() {
                        self.afresh.push(key);
                    }
                }
                Todo::Review(id) => {
                    self.folded = false;
                    if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
                        t.expanded = true;
                    }
                    let at = ui.make_id("jobs_reveal");
                    *ui.memory().data::<Reveal>(at) = Reveal(Some((id, None)));
                    ui.request_repaint();
                }
                Todo::StartAll => self.start_all(),
                Todo::PauseAll => {
                    for t in &mut self.tasks {
                        if matches!(t.state(), State::Running | State::Waiting) {
                            t.toggle();
                        }
                    }
                }
            }
        }
    }

    /// The queue layout: cards, drives and warnings, then the table. The cards give way
    /// to the table down to `CARDS_H`.
    fn overview(&mut self, ui: &mut Ui, live: &[usize], todo: &mut Vec<Todo>) {
        let id = ui.make_id("jobs_heights");
        let was = *ui.memory().data::<Heights>(id);
        let room = ui.available_height() - was.fixed;
        let split = room >= was.cards.min(CARDS_H) + was.rows.min(LIST_H) + if was.whole { SPLIT_SLACK } else { 0.0 };
        let mut now = Heights { whole: !split, ..Default::default() };
        if split {
            let max = (room - was.rows.min(LIST_H)).max(was.first.min(room - was.rows.min(LIST_MIN))).max(0.0);
            if !live.is_empty() {
                ScrollArea::vertical().id("jobs_cards").max_height(max).show(ui, |ui| (now.cards, now.first) = self.cards(ui, live, todo));
                let spacing = ui.style().spacing.y;
                ui.add_space(theme::l().gap - spacing);
            }
            // Its own area: as wide as the cards above and the rows below.
            let cols = ScrollArea::vertical().id("jobs_fixed").show(ui, |ui| {
                let top = ui.cursor().y;
                self.drive_strip(ui, todo);
                self.warnings(ui, todo);
                let cols = self.queue_head(ui, todo);
                now.fixed = ui.cursor().y - top;
                cols
            });
            let spacing = ui.style().spacing.y;
            ui.add_space(-spacing);
            if let Some(cols) = cols.inner {
                let at = ui.make_id("jobs_reveal");
                let mut area = ScrollArea::vertical().id("jobs_rows");
                let reveal = ui.memory().data::<Reveal>(at).0;
                if let Some((_, Some(y))) = reveal {
                    area = area.offset(y);
                    *ui.memory().data::<Reveal>(at) = Reveal(None);
                }
                area.show(ui, |ui| now.rows = self.rows(ui, &cols, at, todo));
            }
        } else {
            ScrollArea::vertical().id("jobs_scroll").show(ui, |ui| {
                (now.cards, now.first) = self.cards(ui, live, todo);
                let top = ui.cursor().y;
                self.drive_strip(ui, todo);
                self.warnings(ui, todo);
                let cols = self.queue_head(ui, todo);
                now.fixed = ui.cursor().y - top;
                if let Some(cols) = cols {
                    let at = ui.make_id("jobs_reveal");
                    now.rows = self.rows(ui, &cols, at, todo);
                }
            });
        }
        if now != was {
            *ui.memory().data::<Heights>(id) = now;
            ui.request_repaint();
        }
    }

    /// The running jobs side by side: up to four in one row, five or six in two,
    /// more as a grid of tiny cards. A narrow window takes fewer per row. Returns
    /// the height of all and of the first row.
    fn cards(&mut self, ui: &mut Ui, live: &[usize], todo: &mut Vec<Todo>) -> (f32, f32) {
        if live.is_empty() {
            return (0.0, 0.0);
        }
        let start = ui.cursor().y;
        let w = ui.available_width();
        let (look, min_w, want) = match live.len() {
            n @ 1..=4 => (Look::Wide, CARD_W, n),
            5 | 6 => (Look::Low, CARD_W, 3),
            _ => (Look::Tiny, TINY_W, usize::MAX),
        };
        let per_row = want.min(((w / min_w) as usize).max(1));
        let mut first = 0.0;
        for chunk in live.chunks(per_row) {
            // Tiny cards keep one width; otherwise a shorter last row is stretched.
            let n = if look == Look::Tiny { per_row } else { chunk.len() };
            cells(ui, n, chunk.len(), |ui, k| card(ui, &mut self.tasks[chunk[k]], look, todo));
            if first == 0.0 {
                first = ui.cursor().y - start;
            }
        }
        (ui.cursor().y - start, first)
    }

    /// The devices with jobs: what runs on each, and how many jobs it may run.
    /// Devices of a fixed kind share one cell per kind.
    fn drive_strip(&mut self, ui: &mut Ui, todo: &mut Vec<Todo>) {
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for (i, d) in self.drives.iter().enumerate() {
            match groups.iter_mut().find(|g| crate::volume::fixed(d.kind) && self.drives[g[0]].kind == d.kind) {
                Some(g) => g.push(i),
                None => groups.push(vec![i]),
            }
        }
        if groups.is_empty() {
            return;
        }
        let w = ui.available_width();
        // The label and the count with its buttons fit side by side.
        let label = |key| gfx::width(ui.painter(), tr(key));
        let min_w = (label("drive_max_ops") + ui.style().row_height * 2.0).max(label("drive_max_each")) + count_w(ui) + PAD * 2.0 + 8.0;
        let per_row = groups.len().min(((w / min_w.max(DRIVE_W)) as usize).max(1));
        for chunk in groups.chunks(per_row) {
            cells(ui, per_row, chunk.len(), |ui, k| self.drive_cell(ui, &chunk[k], todo));
        }
    }

    fn drive_cell(&self, ui: &mut Ui, group: &[usize], todo: &mut Vec<Todo>) {
        let c = theme::p();
        let d = &self.drives[group[0]];
        let all: Vec<&Drive> = group.iter().map(|&i| &self.drives[i]).collect();
        let (x0, x1) = (ui.max_rect().left() + PAD, ui.max_rect().right() - PAD);
        ui.add_space(8.0);
        let letters = match all.len() {
            n if n > 4 => format!("{} … {}", all[0].letters(), all[n - 1].letters()),
            _ => all.iter().map(|d| d.letters()).collect::<Vec<_>>().join(" "),
        };
        let kind = if all.len() > 1 { format!("{} × {}", all.len(), d.kind.label()) } else { d.kind.label().to_string() };
        hang(ui, (x0, x1), (&letters, Family::Strong, c.text), &kind, c.text_dim);
        let (n, rate, learned): (usize, f64, f64) = all.iter().fold((0, 0.0, 0.0), |a, d| (a.0 + d.n, a.1 + d.rate, a.2 + d.learned));
        let over = all.iter().any(|d| d.over);
        let state = if n > 0 && all.iter().all(|d| d.deletes == d.n) {
            trf("jobs_running", &[&n.to_string()])
        } else if n > 0 {
            format!("{}, {}/s", trf("jobs_running", &[&n.to_string()]), util::fmt_size(rate as u64))
        } else if all.iter().any(|d| d.waiting) {
            tr("waiting").into()
        } else {
            tr("not_started").into()
        };
        hang_held(ui, (x0, x1), ("", Family::Proportional, c.text), &state, if over { c.warn } else { c.text_dim }, Some(("state", &d.key)));
        track(ui, (x0, x1), if learned > 0.0 { (rate / learned) as f32 } else { 0.0 }, if over { c.warn } else { c.accent }, 3.0);
        let fixed = crate::volume::fixed(d.kind);
        let by_hand = matches!(d.limit, Limit::Hand(_));
        // Auto on a flash drive has no single count: it depends on what the jobs do.
        let counted = by_hand || !crate::volume::flash(d.kind);
        let count = if let Limit::Hand(n) = d.limit { n } else { capacity(d.kind) };
        // The count at the right edge, by hand between its two buttons.
        let ctl = ui.style().row_height;
        let r = ui.allocate(vec2(ui.available_width(), ctl));
        if counted {
            let cy = r.center().y;
            gfx::text_left(ui.painter(), x0, cy, tr(if all.len() > 1 { "drive_max_each" } else { "drive_max_ops" }), c.text_dim);
            let num = count.to_string();
            let nw = strong_w(ui.painter(), &num);
            let mut nx = x1 - nw;
            if by_hand {
                let slot = count_w(ui);
                nx = x1 - ctl - (slot + nw) * 0.5;
                let square = |x: f32| Rect::from_min_size(pos(x, r.top()), vec2(ctl, ctl));
                for (x, sign, on, n) in [(x1 - ctl * 2.0 - slot, "−", count > 1, count.saturating_sub(1)), (x1 - ctl, "+", count < MAX_OPS, count + 1)] {
                    let at = square(x);
                    if ui.scope_at(at, ("ops", sign, &d.key), |ui| Button::new(sign).min_size(ctl, ctl).enabled(on).show(ui).clicked) {
                        todo.push(Todo::Ops(d.key.clone(), Some(n)));
                    }
                }
            }
            strong(ui.painter(), pos(nx, cy - gfx::line_height(ui.painter()) * 0.5), &num, c.text);
        }
        ui.horizontal(|ui| {
            ui.add_space(PAD);
            if fixed {
                ui.label_dim(tr("drive_fixed"));
                return;
            }
            let mut auto = !by_hand;
            if ui.checkbox(&mut auto, tr("drive_auto")).changed {
                todo.push(Todo::Ops(d.key.clone(), (!auto).then_some(count)));
            }
        });
        ui.allocate(vec2(1.0, 4.0));
    }

    /// What needs the user: existing files to decide, overloaded drives; and why
    /// jobs went back to the queue.
    fn warnings(&mut self, ui: &mut Ui, todo: &mut Vec<Todo>) {
        let c = theme::p();
        let asking: Vec<&Task> = self.tasks.iter().filter(|t| t.conflicts() > 0).collect();
        if let Some(first) = asking.first() {
            let n: usize = asking.iter().map(|t| t.conflicts()).sum();
            let place = if asking.len() > 1 { trf("conflicts_in_jobs", &[&asking.len().to_string()]) } else { trf("conflicts_in", &[if first.to.is_empty() { &first.label } else { &first.to }]) };
            let rest = tr(if asking.iter().any(|t| t.state() != State::Ask) { "conflicts_rest_goes" } else { "conflicts_rest_done" });
            if banner(ui, Some(c.warn), &trf("conflicts_exist", &[&n.to_string()]), &format!("{place} {rest}"), Some(tr("review")), ("review", first.id)) {
                todo.push(Todo::Review(first.id));
            }
        }
        for d in self.drives.iter().filter(|d| d.over) {
            let speed = |v: f64| format!("{}/s", util::fmt_size(v as u64));
            let text = trf("drive_over_text", &[&d.reads.to_string(), &d.writes.to_string(), &speed(d.rate), &speed(d.learned), &capacity(d.kind).to_string()]);
            if banner(ui, Some(c.warn), &trf("drive_over", &[&d.letters()]), &text, Some(tr("drive_turn_auto")), ("auto", &d.key)) {
                todo.push(Todo::Ops(d.key.clone(), None));
            }
        }
        for (key, text, _) in &self.notes {
            if let Some(d) = self.drives.iter().find(|d| &d.key == key) {
                let (lead, n) = if crate::volume::flash(d.kind) { ("drive_writers", d.writes) } else { ("drive_limited", capacity(d.kind)) };
                banner(ui, None, &trf(lead, &[&d.letters(), &n.to_string()]), text, None, ("note", key));
            }
        }
    }

    /// Width of the operation column.
    fn act_w(&self, ui: &Ui) -> f32 {
        let w = |s: &str| (gfx::width(ui.painter(), s) + 12.0).ceil();
        self.tasks.iter().map(|t| w(t.title())).fold(w(tr("queue_col_op")).max(82.0), f32::max)
    }

    /// Title of the table with its counts and buttons, then the column names. Returns
    /// the columns; None: folded.
    fn queue_head(&mut self, ui: &mut Ui, todo: &mut Vec<Todo>) -> Option<Cols> {
        let c = theme::p();
        let lh = gfx::line_height(ui.painter());
        let w = ui.available_width();
        let left = ui.max_rect().left();
        let right = left + w;
        let count = |s: State| self.tasks.iter().filter(|t| t.state() == s).count().to_string();
        let mut sum = trf("queue_summary", &[&self.tasks.len().to_string(), &count(State::Waiting), &count(State::Held)]);
        let ask = self.tasks.iter().filter(|t| t.conflicts() > 0).count();
        if ask > 0 {
            sum += &format!(", {}", trf("queue_to_decide", &[&ask.to_string()]));
        }
        // Header: fold arrow, title, counts; the two buttons at the right.
        let bw = button_w(ui, tr("queue_start_all")) + button_w(ui, tr("queue_pause_all")) + sc_api::look::control_gap(ui);
        let size = (fs() * 1.2).round();
        let tw = ui.painter().text_width(tr("queue_title"), size, Family::Strong);
        let sx = left + PAD + 20.0 + tw + 10.0;
        let lines = ui.wrap(&sum, fs(), (right - bw - 10.0 - sx).max(60.0));
        let bh = ui.style().row_height + 10.0;
        let h = (lines.len() as f32 * lh + 14.0).max(bh);
        let (under, top) = (ui.painter().mark(), ui.cursor().y);
        let r = ui.allocate(vec2(w, h));
        let line_y = r.top() + 7.0;
        if icon_button(ui, Rect::from_min_size(pos(left + PAD - 4.0, line_y + lh * 0.5 - 10.0), vec2(20.0, 20.0)), "queue_fold", if self.folded { Icon::Right } else { Icon::Down }, c.text_dim, "") {
            self.folded = !self.folded;
        }
        let up = (ui.painter().line_height(size, Family::Strong) - lh) * 0.5;
        ui.painter().text(pos(left + PAD + 20.0, line_y - up), tr("queue_title"), size, Family::Strong, c.text);
        for (i, l) in lines.iter().enumerate() {
            gfx::text_top(ui.painter(), pos(sx, line_y + i as f32 * lh), l, c.text_dim);
        }
        ui.scope_at(Rect::from_min_size(pos(right - bw, r.top()), vec2(bw, bh)), "queue_buttons", |ui| {
            sc_api::look::of_height(ui, bh, |ui| ui.right_to_left(|ui| {
                if button(ui, tr("queue_pause_all"), true) {
                    todo.push(Todo::PauseAll);
                }
                if button(ui, tr("queue_start_all"), true) {
                    todo.push(Todo::StartAll);
                }
            }));
        });
        let spacing = ui.style().spacing.y;
        let end = |ui: &mut Ui| {
            ui.add_space(-spacing);
            behind(ui, under, Rect::from_min_max(pos(left, top), pos(left + w, ui.cursor().y)));
            ui.add_space(theme::l().gap);
        };
        if self.folded {
            end(ui);
            return None;
        }
        let cols = Cols::new(left, right, self.act_w(ui), limit_w(ui), ui.style().row_height, right - left < STACK_W);
        if !cols.stacked {
            let r = ui.allocate(vec2(w, lh + 6.0));
            let p = ui.painter();
            let y = r.top() + 3.0;
            gfx::text_top(p, pos(cols.act, y), tr("queue_col_op"), c.text_dim);
            gfx::text_top(p, pos(cols.from.0, y), tr("job_from"), c.text_dim);
            gfx::text_top(p, pos(cols.to.0, y), tr("job_to"), c.text_dim);
            gfx::text_top(p, pos(cols.size - gfx::width(p, tr("queue_col_size")), y), tr("queue_col_size"), c.text_dim);
            gfx::text_top(p, pos(cols.max.0, y), tr("queue_col_max"), c.text_dim);
            gfx::text_top(p, pos(cols.status.0, y), tr("queue_col_status"), c.text_dim);
        }
        end(ui);
        Some(cols)
    }

    /// The rows of the table; returns their height.
    fn rows(&mut self, ui: &mut Ui, cols: &Cols, reveal: guirust::ui::Id, todo: &mut Vec<Todo>) -> f32 {
        let (left, top) = (ui.max_rect().left(), ui.cursor().y);
        for i in 0..self.tasks.len() {
            let y = ui.cursor().y - top;
            if let Reveal(Some((id, at @ None))) = ui.memory().data::<Reveal>(reveal) {
                if *id == self.tasks[i].id {
                    *at = Some(y);
                    ui.request_repaint();
                }
            }
            let (status, hot) = self.status(&self.tasks[i]);
            let (under, y0) = (ui.painter().mark(), ui.cursor().y);
            row(ui, cols, &mut self.tasks[i], &status, hot, todo);
            if self.tasks[i].expanded {
                let indent = if cols.stacked { PAD } else { cols.from.0 - left };
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    ui.vertical(|ui| sub(ui, &mut self.tasks[i]));
                });
            }
            let spacing = ui.style().spacing.y;
            ui.add_space(-spacing);
            let r = Rect::from_min_max(pos(left, y0), pos(left + ui.available_width(), ui.cursor().y));
            behind(ui, under, r);
            ui.add_space(theme::l().gap);
        }
        ui.cursor().y - top
    }

    /// A job's state in words; true when it needs attention.
    fn status(&self, t: &Task) -> (String, bool) {
        let pct = format!("{:.0}", (t.frac() * 100.0).floor());
        match t.state() {
            State::Running => match t.stands_for() {
                Some(d) => (trf("queue_busy", &[letter(&d.root)]), false),
                None => match t.devices().iter().find(|d| self.drives.iter().any(|x| x.key == d.key && x.over)) {
                    Some(d) => (trf("status_slowed", &[letter(&d.root), &pct]), true),
                    None => (trf("status_running", &[&pct]), false),
                },
            },
            State::Paused => (trf("status_paused", &[&pct]), false),
            State::Ask => (trf("conflicts_decide", &[&t.conflicts().to_string()]), true),
            State::Held if t.work.is_some() => (tr("not_started").into(), false),
            State::Held => (trf("status_paused", &[&pct]), false),
            State::Waiting => (if t.why.is_empty() { tr("queued").to_string() } else { t.why.clone() }, false),
        }
    }
}

/// A line that needs the user (`mark`: its colour, with a warning sign) or tells
/// what happened: bold lead, wrapped text, an optional button at the right edge. True
/// when the button was clicked.
fn banner(ui: &mut Ui, mark: Option<Color>, lead: &str, text: &str, action: Option<&str>, salt: impl Hash) -> bool {
    let c = theme::p();
    let lh = gfx::line_height(ui.painter());
    let w = ui.available_width();
    let (left, right) = (ui.max_rect().left(), ui.max_rect().left() + w);
    let bw = action.map_or(0.0, |b| button_w(ui, b));
    let x0 = left + PAD + if mark.is_some() { 24.0 } else { 0.0 };
    let (under, top) = (ui.painter().mark(), ui.cursor().y);
    ui.add_space(6.0);
    let r = hang(ui, (x0, right - bw - PAD), (lead, Family::Strong, mark.unwrap_or(c.accent_text())), text, c.text);
    let spacing = ui.style().spacing.y;
    ui.add_space(6.0 - spacing);
    let bottom = ui.cursor().y;
    behind(ui, under, Rect::from_min_max(pos(left, top), pos(right, bottom)));
    ui.add_space(theme::l().gap);
    if let Some(m) = mark {
        draw_icon(ui.painter(), pos(left + PAD + 8.0, r.top() + lh * 0.5), Icon::Warn, m);
    }
    let Some(b) = action else { return false };
    let at = Rect::from_min_max(pos(right - bw, top), pos(right, bottom));
    ui.scope_at(at, ("banner", salt), |ui| sc_api::look::of_height(ui, at.height(), |ui| button(ui, b, true)))
}

/// One running job: what it does, the file in work, its speed over the last minute
/// with the whole job's progress filling the graph, time left and amount.
fn card(ui: &mut Ui, t: &mut Task, look: Look, todo: &mut Vec<Todo>) {
    let c = theme::p();
    let pad = if look == Look::Tiny { 10.0 } else { PAD };
    let (x0, x1) = (ui.max_rect().left() + pad, ui.max_rect().right() - pad);
    let e = &t.progress.engine;
    let ld = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let engine = t.retry.is_some();
    let fill = c.accent;
    ui.add_space(if look == Look::Single { 12.0 } else { 8.0 });
    if look != Look::Single {
        let route = if t.from.is_empty() { t.label.clone() } else { format!("{} → {}", letter(&root(&t.from)), t.to) };
        hang(ui, (x0, x1), (t.title(), Family::Strong, c.text), &route, c.text_dim);
    } else if t.from.is_empty() {
        hang(ui, (x0, x1), (t.title(), Family::Strong, c.text), &t.label, c.text);
    } else {
        // Both labels take the wider one's room, so the paths line up.
        let lw = gfx::width(ui.painter(), tr("job_from")).max(gfx::width(ui.painter(), tr("job_to"))) + 8.0;
        for (key, path) in [("job_from", &t.from), ("job_to", &t.to)] {
            let r = hang(ui, (x0 + lw, x1), ("", Family::Proportional, c.text), path, c.text);
            gfx::text_top(ui.painter(), pos(x0, r.top()), tr(key), c.text_dim);
        }
    }
    let notice = e.notice.lock().map(|s| s.clone()).unwrap_or_default();
    if !notice.is_empty() {
        hang(ui, (x0, x1), ("", Family::Proportional, c.text), &notice, c.text);
    }
    let current = t.progress.current.lock().map(|s| s.clone()).unwrap_or_default();
    let thick = if look == Look::Single { 8.0 } else { 6.0 };
    if engine {
        if look != Look::Tiny {
            ui.add_space(4.0);
            bar_row(ui, (x0, x1), ("file", t.id), file_name(&current), ld(&e.file_done) as f32 / ld(&e.file_total).max(1) as f32, fill, thick);
        }
        if look == Look::Single {
            ui.add_space(4.0);
            bar_row(ui, (x0, x1), ("items", t.id), &items_text(t), t.frac(), fill, thick);
        }
    } else if look != Look::Tiny || !t.bytes() {
        ui.add_space(4.0);
        bar_row(ui, (x0, x1), ("file", t.id), file_name(&current), t.frac(), fill, thick);
    }
    if !t.bytes() {
        not_deleted(ui, (x0, x1), t, look);
    }
    if t.bytes() {
        if look != Look::Tiny {
            ui.add_space(6.0);
            hang(ui, (x0, x1), ("", Family::Proportional, c.text), &trf("graph_max", &[&format!("{}/s", t.amount(t.peak() as f64))]), c.text_dim);
        }
        let h = match look {
            Look::Single => 130.0,
            Look::Wide => 96.0,
            Look::Low => 68.0,
            Look::Tiny => 46.0,
        };
        plot(ui, t, h, pad, look);
        if look == Look::Single {
            let r = ui.allocate(vec2(ui.available_width(), gfx::line_height(ui.painter())));
            let p = ui.painter();
            gfx::text_top(p, pos(x0, r.top()), &format!("{}/s", t.amount(0.0)), c.text_dim);
            gfx::text_top(p, pos(x1 - gfx::width(p, tr("graph_span")), r.top()), tr("graph_span"), c.text_dim);
        }
    }
    ui.add_space(4.0);
    let left = if t.state() == State::Paused { tr("job_paused").to_string() } else { trf("job_eta", &[&t.eta().map_or("--:--".into(), fmt_secs)]) };
    let amount = if look == Look::Tiny { String::new() } else { trf("job_stats2", &[&t.amount(t.done() as f64), &t.amount(t.total() as f64)]) };
    let lh = gfx::line_height(ui.painter());
    let (lw, aw) = (strong_w(ui.painter(), &left), gfx::width(ui.painter(), &amount));
    // Side by side while both fit; else the amount goes under the time.
    let two = held(ui, ("left", t.id), x1 - x0, if lw + aw + 10.0 > x1 - x0 { 2 } else { 1 }) == 2;
    let r = ui.allocate(vec2(ui.available_width(), if two { lh * 2.0 } else { lh }));
    strong(ui.painter(), pos(x0, r.top()), &left, c.text);
    gfx::text_top(ui.painter(), if two { pos(x0, r.top() + lh) } else { pos(x1 - aw, r.top()) }, &amount, c.text_dim);
    if look == Look::Single {
        ui.add_space(8.0);
        let sources = trf("job_sources", &[&t.names.len().to_string()]);
        let pause = tr(if t.state() == State::Paused { "resume" } else { "pause" });
        let gap = ui.style().spacing.x;
        let mut bw = button_w(ui, tr("abort"));
        if t.pausable() {
            bw += button_w(ui, &sources) + button_w(ui, pause) + sc_api::look::control_gap(ui) * 2.0;
        }
        // The limit at the left, the buttons at the right; on two lines if they do not fit on one.
        let left_w = if engine { gfx::width(ui.painter(), tr("job_max_speed")) + limit_w(ui) + gfx::width(ui.painter(), "MB/s") + gap * 3.0 } else { 0.0 };
        let limit = |ui: &mut Ui, t: &mut Task| {
            ui.label_dim(tr("job_max_speed"));
            let ctl = ui.style().row_height;
            let r = ui.allocate(vec2(limit_w(ui), ctl));
            limit_ui(ui, r, t);
            ui.label_dim("MB/s");
        };
        let one = left_w + bw <= x1 + PAD - x0;
        if engine && !one {
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                limit(ui, t);
            });
        }
        ui.horizontal(|ui| {
            ui.add_space(PAD);
            if engine && one {
                limit(ui, t);
            }
            ui.right_to_left(|ui| {
                // Abort: the job stops at once and removes its half-written file.
                if button(ui, tr("abort"), true) {
                    todo.push(Todo::Cancel(t.id));
                }
                if t.pausable() {
                    if button(ui, pause, true) {
                        t.toggle();
                    }
                    if button(ui, &sources, true) {
                        t.expanded = !t.expanded;
                    }
                }
            });
        });
        if t.expanded || t.conflicts() > 0 {
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                ui.vertical(|ui| sub(ui, t));
            });
        }
    }
    ui.allocate(vec2(1.0, if look == Look::Single { 8.0 } else { 6.0 }));
}

/// Delete: how many items stay, and in a card with room the newest of them with the reason.
fn not_deleted(ui: &mut Ui, x: (f32, f32), t: &Task, look: Look) {
    const NEWEST: usize = 6;
    let c = theme::p();
    let Ok(report) = t.progress.engine.report.lock() else { return };
    if report.is_empty() {
        return;
    }
    ui.add_space(6.0);
    hang(ui, x, ("", Family::Proportional, c.text), &trf("not_deleted", &[&report.len().to_string()]), c.warn);
    if matches!(look, Look::Single | Look::Wide) {
        for (path, why) in report.iter().rev().take(NEWEST) {
            let path = path.strip_prefix(&t.from).unwrap_or(path);
            hang(ui, x, ("", Family::Proportional, c.text), &path.to_string_lossy(), c.text);
            hang(ui, (x.0 + PAD, x.1), ("", Family::Proportional, c.text), why, c.text_dim);
        }
    }
}

/// "3 / 12 items", while the tree is still walked with a note that the total grows.
fn items_text(t: &Task) -> String {
    let e = &t.progress.engine;
    let total = e.files_total.load(Ordering::Relaxed);
    let s = trf("progress_items", &[&(e.files_done.load(Ordering::Relaxed) + 1).min(total).to_string(), &total.to_string()]);
    if e.planning.load(Ordering::Relaxed) { format!("{s}  ({})", tr("still_counting")) } else { s }
}

/// The job's own speed limit field, kept in step with the engine while not edited
/// (the preference sets the start value). Without a limit it shows the graph's peak.
fn limit_ui(ui: &mut Ui, r: Rect, t: &mut Task) {
    let e = &t.progress.engine;
    let id = ui.make_id(("limit", t.id));
    if !ui.memory().has_focus(id) && mbps(&t.limit_text) != e.limit.load(Ordering::Relaxed) {
        let mb = e.limit.load(Ordering::Relaxed) as f64 / MB;
        t.limit_text = if mb > 0.0 { format!("{mb}") } else { String::new() };
    }
    let peak = t.peak_mb();
    if limit_field(ui, r, t.id, if peak.is_empty() { tr("no_limit") } else { &peak }, &mut t.limit_text) {
        e.limit.store(mbps(&t.limit_text), Ordering::Relaxed);
    }
}

/// Speed over the last 60 s, scaled to its own peak; newest sample on the right.
/// The current speed is a line across, labelled with its value. Among several
/// cards the whole job's progress fills the plot from the bottom (its top is 100%).
fn plot(ui: &mut Ui, t: &Task, h: f32, pad: f32, look: Look) {
    let c = theme::p();
    let r = ui.allocate(vec2(ui.available_width(), h));
    let line = ui.style().border;
    let p = ui.painter().with_clip(r);
    for i in 1..4 {
        p.vline((r.left() + r.width() * i as f32 / 4.0).round(), r.top(), r.bottom(), 1.0, line);
    }
    let lh = gfx::line_height(&p);
    let frac = t.frac();
    if look != Look::Single {
        p.rect(Rect::from_min_max(pos(r.left(), r.bottom() - r.height() * frac), r.max), 0.0, c.text.with_alpha(28));
    }
    let peak = t.speed.iter().copied().fold(1.0_f32, f32::max);
    let y = |v: f32| r.bottom() - 1.0 - (r.height() - 4.0) * v / peak;
    if t.speed.len() >= 2 {
        let step = r.width() / (GRAPH_SECS - 1) as f32;
        let x0 = r.right() - step * (t.speed.len() - 1) as f32;
        let pts: Vec<Pos> = t.speed.iter().enumerate().map(|(i, s)| pos(x0 + step * i as f32, y(*s))).collect();
        p.area(pts.clone(), r.bottom(), c.accent.with_alpha(64));
        p.polyline(pts, 1.5, c.accent);
    }
    let now = if t.state() == State::Paused { 0.0 } else { t.rate() };
    let ny = y(now as f32).clamp(r.top() + 1.0, r.bottom() - 1.0);
    p.hline(r.left(), r.right(), ny, 1.0, c.text.with_alpha(72));
    let ty = if ny - lh - 2.0 >= r.top() { ny - lh - 2.0 } else { ny + 2.0 };
    strong(&p, pos(r.left() + pad, ty), &format!("{}/s", t.amount(now)), c.text);
    if look == Look::Single {
        return;
    }
    let pct = format!("{:.0}%", (frac * 100.0).floor());
    let py = (r.bottom() - r.height() * frac - lh * 0.5).clamp(r.top() + 2.0, r.bottom() - lh - 2.0);
    let px = r.right() - pad - strong_w(&p, &pct);
    strong(&p, pos(px, py), &pct, c.text);
    if look != Look::Tiny && t.retry.is_some() {
        let items = items_text(t);
        gfx::text_top(&p, pos(px - 6.0 - gfx::width(&p, &items), py), &items, c.text);
    }
}

/// Column edges of the queue table. Stacked (narrow window): operation, from and
/// to on the first line of a job, the rest on a second one.
struct Cols {
    stacked: bool,
    act: f32,
    from: (f32, f32),
    to: (f32, f32),
    /// Right edge of the size column.
    size: f32,
    max: (f32, f32),
    status: (f32, f32),
    /// Left edges of the two buttons; the second ends at the right edge.
    btn: [f32; 2],
}

impl Cols {
    /// `ctl`: width of a button.
    fn new(left: f32, right: f32, act_w: f32, limit: f32, ctl: f32, stacked: bool) -> Cols {
        let (act, both) = (left + PAD, [right - ctl * 2.0 - 1.0, right - ctl]);
        let btn = both[0];
        if stacked {
            let mid = ((act + act_w + right - PAD) * 0.5).round();
            let size = act + act_w + 70.0;
            return Cols { stacked, act, from: (act + act_w, mid - 6.0), to: (mid + 6.0, right - PAD), size, max: (size + 12.0, size + 12.0 + limit), status: (size + 24.0 + limit, btn - 8.0), btn: both };
        }
        let status = (btn - 150.0, btn - 8.0);
        let max = (status.0 - 12.0 - limit, status.0 - 12.0);
        let size = max.0 - 12.0;
        let flex = (act + act_w, size - 84.0);
        let mid = ((flex.0 + flex.1) * 0.5).round();
        Cols { stacked, act, from: (flex.0, mid - 6.0), to: (mid + 6.0, flex.1), size, max, status, btn: both }
    }
}

/// One job of the queue table.
fn row(ui: &mut Ui, cols: &Cols, t: &mut Task, status: &str, hot: bool, todo: &mut Vec<Todo>) {
    let c = theme::p();
    let lh = gfx::line_height(ui.painter());
    let st = t.state();
    let dim = !matches!(st, State::Running | State::Ask);
    let ink = if dim { c.text_dim } else { c.text };
    let w = ui.available_width();
    let clash = t.conflicts();
    // From: fold arrow, path, and the warning sign while files wait for a decision.
    let from_x = cols.from.0 + 20.0;
    let from_w = cols.from.1 - from_x - if clash > 0 { 24.0 } else { 0.0 };
    let (from, to) = if t.from.is_empty() { (t.label.as_str(), "") } else { (t.from.as_str(), t.to.as_str()) };
    let fl = ui.wrap(from, fs(), from_w.max(40.0));
    let tl = if to.is_empty() { Vec::new() } else { ui.wrap(to, fs(), (cols.to.1 - cols.to.0).max(40.0)) };
    let sl = ui.wrap(status, fs(), (cols.status.1 - cols.status.0).max(40.0));
    let ctl = ui.style().row_height;
    // One line of text is centred on the controls.
    let inset = ((ctl + 8.0 - lh) * 0.5).max(5.0).round();
    let h1 = fl.len().max(tl.len()) as f32 * lh + inset * 2.0;
    let h2 = sl.len() as f32 * lh + inset * 2.0;
    let r = ui.allocate(vec2(w, if cols.stacked { h1 + h2 } else { h1.max(h2) }));
    // Top of the texts, and of the controls, on the first and on the second line.
    let y1 = r.top() + inset;
    let y2 = if cols.stacked { r.top() + h1 + inset } else { y1 };
    let cy = |y: f32| y + lh * 0.5;
    let p = ui.painter().clone();
    gfx::text_top(&p, pos(cols.act, y1), t.title(), ink);
    for (i, l) in fl.iter().enumerate() {
        gfx::text_top(&p, pos(from_x, y1 + i as f32 * lh), l, ink);
    }
    for (i, l) in tl.iter().enumerate() {
        gfx::text_top(&p, pos(cols.to.0, y1 + i as f32 * lh), l, ink);
    }
    let total = t.total();
    if total > 0 {
        let s = t.amount(total as f64);
        gfx::text_top(&p, pos(cols.size - gfx::width(&p, &s), y2), &s, ink);
    }
    // Text and bar together are centred.
    let sy = if t.live() { y2 - 3.0 } else { y2 };
    for (i, l) in sl.iter().enumerate() {
        gfx::text_top(&p, pos(cols.status.0, sy + i as f32 * lh), l, if hot { c.warn } else { ink });
    }
    if t.live() {
        let bar = Rect::from_min_size(pos(cols.status.0, sy + sl.len() as f32 * lh + 2.0), vec2(cols.status.1 - cols.status.0, 3.0));
        p.rect(bar, 0.0, c.cursor_inactive);
        p.rect(Rect::from_min_size(bar.min, vec2(bar.width() * t.frac(), 3.0)), 0.0, c.accent);
    }
    let square = |x: f32, y: f32, s: f32| Rect::from_center_size(pos(x + s * 0.5, cy(y)), vec2(s, s));
    if icon_button(ui, square(cols.from.0 - 2.0, y1, 20.0), ("fold", t.id), if t.expanded { Icon::Down } else { Icon::Right }, c.text_dim, "") {
        t.expanded = !t.expanded;
    }
    if clash > 0 && icon_button(ui, square(cols.from.1 - 22.0, y1, 22.0), ("clash", t.id), Icon::Warn, c.warn, &trf("conflicts_exist", &[&clash.to_string()])) {
        todo.push(Todo::Review(t.id));
    }
    if t.retry.is_some() {
        let r = Rect::from_min_max(pos(cols.max.0, cy(y2) - ctl * 0.5), pos(cols.max.1, cy(y2) + ctl * 0.5));
        limit_ui(ui, r, t);
    } else {
        gfx::text_top(&p, pos(cols.max.0 + 4.0, y2), &t.peak_mb(), c.text_dim);
    }
    let tall = |x: f32| Rect::from_min_size(pos(x, y2 - inset), vec2(ctl, lh + inset * 2.0));
    if st != State::Ask && t.pausable() {
        let (icon, tip) = match st {
            State::Running => (Icon::Pause, "pause"),
            State::Waiting => (Icon::Pause, "queue_hold"),
            State::Held if t.work.is_some() => (Icon::Play, "queue_start"),
            _ => (Icon::Play, "resume"),
        };
        if icon_box(ui, tall(cols.btn[0]), ("toggle", t.id), icon, c.text, tr(tip)) {
            t.toggle();
        }
    }
    if icon_box(ui, tall(cols.btn[1]), ("cancel", t.id), Icon::Cross, c.text, tr(if t.work.is_some() { "queue_remove" } else { "abort" })) {
        todo.push(Todo::Cancel(t.id));
    }
}

/// An open job: its existing files to decide, then its sources; in a copy or move
/// also its rules and a speed limit per source.
fn sub(ui: &mut Ui, t: &mut Task) {
    let c = theme::p();
    conflicts_ui(ui, t);
    if t.names.is_empty() || t.state() == State::Ask {
        return;
    }
    let e = &t.progress.engine;
    let engine = t.retry.is_some();
    ui.horizontal(|ui| {
        if engine && button(ui, tr("conflict_rules"), true) {
            t.rules_edit = if t.rules_edit.is_some() { None } else { Some(e.rules()) };
        }
    });
    // Edited rules apply to what is left and to the open questions; the rule book
    // in the preferences stays as it was.
    if let Some(r) = &mut t.rules_edit {
        if crate::rules_ui::overwrite_ui(ui, &format!("job{}", t.id), r) {
            e.set_rules(r.clone());
            if let Some(rt) = &mut t.retry {
                rt.rules = r.clone();
            }
        }
        ui.add_space(sc_api::look::GAP);
    }
    let lh = gfx::line_height(ui.painter());
    let ctl = ui.style().row_height;
    let (left, right) = (ui.max_rect().left(), ui.max_rect().right() - PAD);
    let now = e.root_now.load(Ordering::Relaxed) as usize;
    let done: Vec<u64> = e.roots.lock().map(|r| r.iter().map(|x| x.done).collect()).unwrap_or_default();
    let sizes = t.sizes.lock().map(|v| v.clone()).unwrap_or_default();
    // A source behind the one in work is finished, unless one of its files waits for a decision.
    let open: Vec<PathBuf> = e.conflicts.lock().map(|v| v.iter().map(|k| k.src.clone()).collect()).unwrap_or_default();
    let base = PathBuf::from(&t.from);
    let left_over: Vec<usize> = (0..t.names.len()).filter(|&i| i >= now || open.iter().any(|s| s.starts_with(base.join(&t.names[i])))).collect();
    let unit = gfx::width(ui.painter(), "MB/s");
    let (field, pct_w, size_w) = (limit_w(ui), 64.0, 76.0);
    let name_x1 = right - unit - 6.0 - field - 10.0 - pct_w - 10.0 - size_w - 10.0;
    for &i in left_over.iter().take(LISTED) {
        let lines = ui.wrap(&t.names[i], fs(), (name_x1 - left).max(40.0));
        let r = ui.allocate(vec2(ui.available_width(), (lines.len() as f32 * lh + 6.0).max(ctl + 2.0)));
        let p = ui.painter().clone();
        let y = r.top() + 3.0;
        for (k, l) in lines.iter().enumerate() {
            gfx::text_top(&p, pos(left, y + k as f32 * lh), l, c.text);
        }
        let size = sizes.get(i).copied();
        if let Some(s) = size {
            let s = util::fmt_size(s);
            gfx::text_top(&p, pos(name_x1 + 10.0 + size_w - gfx::width(&p, &s), y), &s, c.text_dim);
        }
        let d = done.get(i).copied().unwrap_or(0);
        let state = match size {
            Some(s) if i == now && d > 0 && s > 0 => format!("{:.0}%", (d as f64 / s as f64 * 100.0).floor().min(99.0)),
            _ => tr("waiting").to_string(),
        };
        let sx = name_x1 + 10.0 + size_w + 10.0;
        gfx::text_top(&p, pos(sx + pct_w - gfx::width(&p, &state), y), &state, c.text_dim);
        if !engine {
            continue;
        }
        let fx = sx + pct_w + 10.0;
        gfx::text_top(&p, pos(fx + field + 6.0, y), "MB/s", c.text_dim);
        let fr = Rect::from_min_max(pos(fx, y + lh * 0.5 - ctl * 0.5), pos(fx + field, y + lh * 0.5 + ctl * 0.5));
        if limit_field(ui, fr, (t.id, i), tr("no_limit"), &mut t.item_limits[i]) {
            e.set_root_limit(i, mbps(&t.item_limits[i]));
        }
    }
    if left_over.len() > LISTED {
        ui.label_dim(trf("and_more", &[&(left_over.len() - LISTED).to_string()]));
    }
    ui.add_space(6.0);
}

/// The job's existing files: what to do with each, or with all at once. Nothing
/// happens until Apply.
fn conflicts_ui(ui: &mut Ui, t: &mut Task) {
    let c = theme::p();
    let (ids, listed) = t.clashes();
    t.picks.retain(|p| ids.contains(&p.id));
    if ids.is_empty() {
        return;
    }
    let act_of = |picks: &[Pick], id: u64| picks.iter().find(|p| p.id == id).map(|p| p.act);
    let first = act_of(&t.picks, ids[0]);
    let all = first.filter(|a| ids.iter().all(|id| act_of(&t.picks, *id) == Some(*a)));
    let label = |a: Option<Act>| a.and_then(|a| ACTS.iter().find(|x| x.0 == a)).map_or(tr("conf_choose"), |x| tr(x.1));
    let choose = |ui: &mut Ui, salt: &str, cur: Option<Act>, width: f32| -> Option<Act> {
        let mut out = None;
        ui.combo_box(salt, label(cur), width, |ui| {
            for (act, key) in ACTS {
                if ui.selectable(cur == Some(act), tr(key)).clicked {
                    out = Some(act);
                }
            }
        });
        out
    };
    let choice_w = ACTS.iter().fold(sc_api::look::combo_width(ui, &[tr("conf_choose")], 190.0), |w, a| sc_api::look::combo_width(ui, &[tr(a.1)], w));
    let box_top = ui.cursor().y;
    let mut set: Vec<(u64, Act)> = Vec::new();
    let mut apply = false;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(trf("conflicts_exist", &[&ids.len().to_string()])).strong().color(c.warn));
        ui.label_dim(tr("conf_all"));
        if let Some(a) = choose(ui, &format!("conf_all{}", t.id), all, choice_w) {
            set.extend(ids.iter().map(|id| (*id, a)));
        }
        ui.checkbox(&mut t.later, tr("conf_later"));
        let n = t.picks.len();
        let text = if n > 0 { trf("conf_apply", &[&n.to_string()]) } else { tr("apply").to_string() };
        apply = button(ui, &text, n > 0);
    });
    let lh = gfx::line_height(ui.painter());
    let ctl = ui.style().row_height;
    let (left, right) = (ui.max_rect().left(), ui.max_rect().right() - PAD);
    let date = |t: Option<SystemTime>| util::fmt_date(t, &theme::date_format());
    // Name, new, existing, answer; in a narrow window the answer goes under them.
    let stacked = right - left < 560.0;
    let pick_w = if stacked { (right - left).min(choice_w.max(240.0)) } else { choice_w };
    let text_x1 = if stacked { right } else { right - pick_w - 12.0 };
    let third = (text_x1 - left) / 3.0;
    let (new_x, old_x) = (left + third * 1.2, left + third * 2.1);
    for k in &listed {
        let cur = act_of(&t.picks, k.id);
        let note = t.picks.iter().find(|p| p.id == k.id).map(|p| p.note.clone()).unwrap_or_else(|| outcome(k, None));
        let name = k.dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let lines = ui.wrap(&name, fs(), (new_x - left - 10.0).max(40.0));
        let text_h = (lines.len().max(1) + 1) as f32 * lh + 8.0;
        let r = ui.allocate(vec2(ui.available_width(), if stacked { text_h + ctl + 4.0 } else { text_h.max(ctl + 8.0) }));
        hairline(ui, left, right, r.top());
        let p = ui.painter().clone();
        let y = r.top() + 4.0;
        for (i, l) in lines.iter().enumerate() {
            gfx::text_top(&p, pos(left, y + i as f32 * lh), l, c.text);
        }
        gfx::text_top(&p, pos(left, y + lines.len().max(1) as f32 * lh), &note, c.text_dim);
        for (x, key, side, is_newer) in [(new_x, "conf_new", k.new, newer(k.new.1, k.old.1)), (old_x, "conf_existing", k.old, newer(k.old.1, k.new.1))] {
            let head = trf(key, &[&util::fmt_size(side.0)]);
            let end = gfx::text_top(&p, pos(x, y), &head, c.text).right();
            if is_newer {
                gfx::text_top(&p, pos(end, y), &format!(", {}", tr("newer")), c.text);
            }
            gfx::text_top(&p, pos(x, y + lh), &date(side.1), c.text_dim);
        }
        let at = if stacked { Rect::from_min_size(pos(left, r.bottom() - ctl - 2.0), vec2(pick_w, ctl)) } else { Rect::from_min_size(pos(right - pick_w, y), vec2(pick_w, ctl)) };
        if let Some(a) = ui.scope_at(at, ("pick", t.id, k.id), |ui| choose(ui, &format!("conf{}_{}", t.id, k.id), cur, pick_w)) {
            set.push((k.id, a));
        }
    }
    if ids.len() > listed.len() {
        ui.label_dim(trf("and_more", &[&(ids.len() - listed.len()).to_string()]));
    }
    ui.add_space(4.0);
    // Space alone does not count into the row's height.
    ui.advance_used(Rect::from_min_max(pos(left, box_top), pos(right, ui.cursor().y)));
    for (id, act) in set {
        // The note of a listed file says what the answer does to it; the others are only counted.
        let note = listed.iter().find(|k| k.id == id).map(|k| outcome(k, Some(act))).unwrap_or_default();
        t.picks.retain(|p| p.id != id);
        t.picks.push(Pick { id, act, note });
    }
    if apply {
        t.apply_picks(all);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::testing::Harness;
    use std::sync::atomic::AtomicBool;

    struct Host(Jobs);

    impl guirust::App for Host {
        fn clear_color(&self) -> Color {
            theme::p().bg
        }
        fn update(&mut self, f: &mut Frame) {
            self.0.poll(&f.repaint_handle());
            self.0.viewport(f);
        }
    }

    /// Jobs on made-up devices that run until `stop` is set, with the window open.
    fn host(devs: &[&[(&str, Kind)]], stop: &Arc<AtomicBool>) -> Harness<Host> {
        let mut jobs = Jobs::default();
        for d in devs {
            let stop = stop.clone();
            jobs.add(JobKind::Copy, "x".into(), None, move |p| {
                while !stop.load(Ordering::Relaxed) && !p.cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            });
            let t = jobs.tasks.last_mut().unwrap();
            let devices = d.iter().map(|(k, kind)| Dev { key: k.to_string(), kind: *kind, root: format!("{}:\\", k.chars().last().unwrap().to_ascii_uppercase()), read: false, write: true }).collect();
            t.route = Some(Arc::default());
            t.path = Some(Arc::new(Route { devices, instant: false, twins: false }));
            t.retry = Some(Retry { kind: JobKind::Copy, dest: PathBuf::new(), rules: crate::copy::RuleSet::new("t"), opts: Default::default() });
            t.from = r"D:\src".into();
            t.to = r"E:\dst".into();
        }
        jobs.window = true;
        let mut h = Harness::new(Host(jobs), (300.0, 200.0));
        h.step();
        h
    }

    fn click(h: &mut Harness<Host>, text: &str, nth: usize) {
        let r = h.viewport_text_rects(VIEWPORT, WIDE, text);
        assert!(r.len() > nth, "{text:?} is not drawn {} times: {r:?}", nth + 1);
        h.viewport_click(VIEWPORT, WIDE, r[nth].center());
        h.step();
    }

    fn end(mut h: Harness<Host>, stop: &Arc<AtomicBool>) {
        stop.store(true, Ordering::Relaxed);
        for t in &h.app.0.tasks {
            t.progress.cancel.store(true, Ordering::Relaxed);
        }
        h.app.0.tasks.retain(|t| t.work.is_none());
        while !h.app.0.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
            h.step();
        }
    }

    /// A running delete lists what it had to leave, with the reason.
    #[test]
    fn a_delete_shows_what_is_in_use() {
        let stop = Arc::new(AtomicBool::new(false));
        let mut h = host(&[&[("view-del-d", Kind::Ssd)]], &stop);
        let t = &mut h.app.0.tasks[0];
        t.kind = JobKind::Delete;
        t.retry = None;
        t.trash = Some(true);
        t.from = "D:/src".into();
        let used = trf("in_use_by", &["app.exe"]);
        t.progress.engine.problem(std::path::Path::new("D:/src/p/locked.bin"), std::path::Path::new("D:/src/p"), used.clone());
        let texts = h.viewport_texts(VIEWPORT, NARROW);
        for want in [trf("not_deleted", &["1"]), "p/locked.bin".into(), used] {
            assert!(texts.contains(&want), "{want:?} missing in {texts:?}");
        }
        end(h, &stop);
    }

    fn states(h: &Harness<Host>) -> Vec<State> {
        h.app.0.tasks.iter().map(Task::state).collect()
    }

    /// The queue's buttons pause and start every job; the drive's count goes from
    /// Auto to a count by hand and back.
    #[test]
    fn queue_and_drive_controls() {
        let stop = Arc::new(AtomicBool::new(false));
        let key = "view-ctl-q";
        crate::volume::set_manual(key, None);
        let mut h = host(&[&[(key, Kind::Ssd)], &[(key, Kind::Hdd)], &[(key, Kind::Ssd)]], &stop);
        let texts = h.viewport_texts(VIEWPORT, WIDE);
        for want in [tr("queue_title").to_string(), format!("{}, 0 B/s", trf("jobs_running", &["1"])), tr("drive_auto").into(), tr("queue_busy").replace("{0}", "Q:")] {
            assert!(texts.contains(&want), "{want:?} missing in {texts:?}");
        }
        assert_eq!(states(&h), [State::Running, State::Waiting, State::Waiting]);
        click(&mut h, tr("queue_pause_all"), 0);
        assert_eq!(states(&h), [State::Paused, State::Held, State::Held]);
        click(&mut h, tr("queue_start_all"), 0);
        assert_eq!(states(&h), [State::Running, State::Waiting, State::Waiting]);
        // Auto off: the usual count of the drive becomes the count by hand; "+" raises it.
        click(&mut h, tr("drive_auto"), 0);
        assert_eq!(crate::volume::manual(key), Some(2));
        click(&mut h, "+", 0);
        assert_eq!(crate::volume::manual(key), Some(3));
        h.step();
        assert_eq!(states(&h), [State::Running, State::Running, State::Running]);
        // Lowered, the running ones go on.
        click(&mut h, "−", 0);
        click(&mut h, "−", 0);
        h.step();
        assert_eq!(crate::volume::manual(key), Some(1));
        assert_eq!(states(&h), [State::Running, State::Running, State::Running]);
        // Back on Auto the excess goes back to the queue.
        click(&mut h, tr("drive_auto"), 0);
        h.step();
        assert_eq!(crate::volume::manual(key), None);
        assert_eq!(states(&h).iter().filter(|s| **s == State::Running).count(), 1);
        end(h, &stop);
    }

    /// More jobs than fit bring a scroll bar for the rows: the columns stay in place.
    #[test]
    fn a_scroll_bar_moves_no_column() {
        let x = |n: usize| {
            let stop = Arc::new(AtomicBool::new(false));
            let dev: &[(&str, Kind)] = &[("view-room-r", Kind::Hdd)];
            let mut h = host(&vec![dev; n], &stop);
            h.viewport_texts(VIEWPORT, WIDE);
            h.step();
            let at = [tr("queue_col_status"), tr("queue_col_max"), tr("queue_pause_all")].map(|t| h.viewport_text_rects(VIEWPORT, WIDE, t).first().map(|r| r.left()));
            end(h, &stop);
            at
        };
        let few = x(2);
        assert!(few.iter().all(Option::is_some), "{few:?}");
        assert_eq!(few, x(30));
    }

    /// Existing files are decided in the job's row: pick for all, Apply, and the copy goes on.
    #[test]
    fn conflicts_are_decided_in_the_row() {
        let base = std::env::temp_dir().join(format!("sc_view_conf_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (src, dst) = (base.join("src"), base.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        for n in ["a.txt", "b.txt"] {
            std::fs::write(src.join(n), b"new!").unwrap();
            std::fs::write(dst.join(n), b"old").unwrap();
        }
        let mut jobs = Jobs::default();
        jobs.add_transfer(JobKind::Copy, "x".into(), vec![src.join("a.txt"), src.join("b.txt")], dst.clone(), crate::copy::RuleSet::new("t"));
        jobs.window = true;
        let mut h = Harness::new(Host(jobs), (300.0, 200.0));
        for _ in 0..200 {
            h.step();
            if states(&h) == [State::Ask] {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(states(&h), [State::Ask]);
        let texts = h.viewport_texts(VIEWPORT, WIDE);
        assert!(texts.contains(&trf("conflicts_exist", &["2"])), "{texts:?}");
        click(&mut h, tr("review"), 0);
        assert!(h.app.0.tasks[0].expanded);
        // The first "Choose…" is the one for all files.
        click(&mut h, tr("conf_choose"), 0);
        click(&mut h, tr("conf_replace"), 0);
        assert_eq!(h.app.0.tasks[0].picks.len(), 2);
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"old", "nothing happens before Apply");
        click(&mut h, &trf("conf_apply", &["2"]), 0);
        for _ in 0..200 {
            h.step();
            if h.app.0.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(h.app.0.is_empty());
        for n in ["a.txt", "b.txt"] {
            assert_eq!(std::fs::read(dst.join(n)).unwrap(), b"new!");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// With many jobs the cards and the table scroll on their own: the drives, the
    /// table's head and its first rows stay in the window.
    #[test]
    fn many_jobs_keep_the_table_in_view() {
        let stop = Arc::new(AtomicBool::new(false));
        let keys: Vec<String> = (0..6).map(|i| format!("view-many-{}", (b'k' + i) as char)).collect();
        let one: Vec<[(&str, Kind); 1]> = keys.iter().map(|k| [(k.as_str(), Kind::Hdd)]).collect();
        // Six run, six wait for the same drives.
        let devs: Vec<&[(&str, Kind)]> = one.iter().chain(&one).map(|d| d.as_slice()).collect();
        let mut h = host(&devs, &stop);
        for _ in 0..4 {
            h.viewport_texts(VIEWPORT, WIDE);
        }
        assert_eq!(states(&h).iter().filter(|s| **s == State::Running).count(), 6);
        let y = |h: &mut Harness<Host>, t: &str| h.viewport_text_rects(VIEWPORT, WIDE, t).iter().map(|r| r.bottom()).fold(0.0_f32, f32::max);
        let head = y(&mut h, tr("queue_col_status"));
        assert!(head > 0.0 && head < WIDE.1 - LIST_H * 0.5, "table head at {head}");
        assert!(y(&mut h, tr("drive_fixed")) < head);
        // At any size the layout comes to rest: no repaint for its own sake.
        for step in 0..60 {
            let size = (420.0 + 10.0 * step as f32, 260.0 + 8.0 * step as f32);
            for _ in 0..6 {
                h.viewport_texts(VIEWPORT, size);
            }
            let at = |h: &mut Harness<Host>| h.viewport_text_rects(VIEWPORT, size, tr("queue_title"));
            assert_eq!(at(&mut h), at(&mut h), "{size:?}");
        }
        click(&mut h, tr("queue_pause_all"), 0);
        assert!(states(&h).iter().all(|s| matches!(s, State::Paused | State::Held)));
        end(h, &stop);
    }

    /// Its one window button puts the window away: the job goes on, and one that joins
    /// it does not bring the window back. The first job opens it.
    #[test]
    fn the_window_is_put_away() {
        let stop = Arc::new(AtomicBool::new(false));
        let one: &[(&str, Kind)] = &[("view-away-r", Kind::Hdd)];
        let mut h = host(&[one], &stop);
        h.viewport_text_rects(VIEWPORT, NARROW, tr("abort"));
        h.viewport_click(VIEWPORT, NARROW, pos(NARROW.0 - 20.0, 12.0));
        h.step();
        assert!(!h.app.0.window);
        assert_eq!(states(&h), [State::Running]);
        h.app.0.add(JobKind::Copy, "y".into(), None, |_| Ok(()));
        h.app.0.placed();
        assert!(!h.app.0.window);
        end(h, &stop);
        let mut jobs = Jobs::default();
        jobs.add(JobKind::Copy, "x".into(), None, |_| Ok(()));
        jobs.placed();
        assert!(jobs.window);
    }

    /// Long and short file names take turns: what is under them stays in place.
    #[test]
    fn file_names_move_no_bar() {
        let stop = Arc::new(AtomicBool::new(false));
        let mut h = host(&[&[("view-name-r", Kind::Hdd)]], &stop);
        h.app.0.tasks[0].progress.engine.files_total.store(9, Ordering::Relaxed);
        let mut y = |name: &str| {
            *h.app.0.tasks[0].progress.current.lock().unwrap() = name.into();
            h.viewport_texts(VIEWPORT, NARROW);
            let items = items_text(&h.app.0.tasks[0]);
            h.viewport_text_rects(VIEWPORT, NARROW, &items)[0].top()
        };
        let (short, long) = (y("a.txt"), y(&"long name ".repeat(20)));
        assert!(long > short, "a long name wraps");
        assert_eq!([y("b.txt"), y(&"long name ".repeat(12)), y("")], [long; 3]);
        end(h, &stop);
    }

    /// Without a limit the "Max." column tells the graph's peak, also for a job that
    /// takes no limit; a typed limit replaces it.
    #[test]
    fn the_peak_stands_for_no_limit() {
        let stop = Arc::new(AtomicBool::new(false));
        let mut h = host(&[&[("view-peak-r", Kind::Hdd)], &[("view-peak-s", Kind::Hdd)]], &stop);
        assert!(h.viewport_texts(VIEWPORT, WIDE).iter().any(|t| t == tr("no_limit")));
        for (t, mb) in h.app.0.tasks.iter_mut().zip([64.0, 32.0]) {
            t.speed = [mb * 0.5, mb, mb * 0.75].map(|v| (v * MB) as f32).into();
        }
        h.app.0.tasks[1].retry = None;
        let shown = |h: &mut Harness<Host>, t: &str| h.viewport_texts(VIEWPORT, WIDE).iter().any(|x| x == t);
        assert!(shown(&mut h, "64.0") && shown(&mut h, "32.0"));
        h.app.0.tasks[0].progress.engine.limit.store(mbps("7"), Ordering::Relaxed);
        assert!(shown(&mut h, "7") && !shown(&mut h, "64.0"));
        end(h, &stop);
    }

    /// Review scrolls the table to the job that asks.
    #[test]
    fn review_scrolls_to_the_job() {
        let stop = Arc::new(AtomicBool::new(false));
        let one: &[(&str, Kind)] = &[("view-reveal-r", Kind::Hdd)];
        let mut h = host(&[one; 30], &stop);
        let last = h.app.0.tasks.last_mut().unwrap();
        last.from = r"D:\asking".into();
        let k = crate::copy::Conflict { id: 7, src: r"D:\asking\a.txt".into(), dst: r"E:\dst\a.txt".into(), new: (4, None), old: (3, None) };
        last.progress.engine.conflicts.lock().unwrap().push(k);
        for _ in 0..4 {
            h.viewport_texts(VIEWPORT, WIDE);
        }
        let inside = |h: &mut Harness<Host>| h.viewport_text_rects(VIEWPORT, WIDE, r"D:\asking").iter().any(|r| r.top() > 0.0 && r.bottom() < WIDE.1);
        assert!(!inside(&mut h));
        click(&mut h, tr("review"), 0);
        for _ in 0..4 {
            h.viewport_texts(VIEWPORT, WIDE);
        }
        assert!(h.app.0.tasks.last().unwrap().expanded);
        assert!(inside(&mut h));
        h.app.0.tasks.last().unwrap().progress.engine.conflicts.lock().unwrap().clear();
        end(h, &stop);
    }

    /// The window with made-up jobs at work, for the README: `SC_GALLERY=<folder>
    /// cargo test jobs::view::tests::pictures -- --ignored`.
    #[test]
    #[ignore]
    fn pictures() {
        let Some(out) = std::env::var_os("SC_GALLERY").map(PathBuf::from) else { return };
        std::fs::create_dir_all(&out).unwrap();
        crate::i18n::load("en");
        const GB: u64 = 1 << 30;
        let nvme = ("view-pic-d", Kind::Nvme);
        // (from, to, target, file, its part done, items done, items, GB, part done, MB/s)
        type Job = (&'static str, &'static str, (&'static str, Kind), &'static str, f64, u64, u64, u64, f64, f64);
        let queue: [Job; 6] = [
            (r"D:\Projects\Brand", r"E:\Backup\Brand", ("view-pic-e", Kind::Hdd), "showreel 4K.mp4", 0.62, 3, 48, 22, 0.28, 154.0),
            (r"D:\Video\Wedding", r"F:\Work\Wedding", ("view-pic-f", Kind::Ssd), "camera A.mov", 0.22, 1, 31, 51, 0.09, 212.0),
            (r"D:\Downloads\ISO", r"F:\ISO", ("view-pic-f", Kind::Ssd), "ubuntu-26.04.iso", 0.80, 1, 5, 38, 0.12, 238.0),
            (r"D:\Photos\2026", r"K:\Photos\2026", ("view-pic-k", Kind::Hdd), "IMG_2041.CR3", 0.40, 612, 1530, 16, 0.40, 71.0),
            (r"D:\Documents", r"E:\Backup\Documents", ("view-pic-e", Kind::Hdd), "", 0.0, 0, 210, 4, 0.0, 0.0),
            (r"D:\Games", r"K:\Games", ("view-pic-k", Kind::Hdd), "", 0.0, 0, 96, 29, 0.0, 0.0),
        ];
        for style in ["dark", "light"] {
            theme::load(style);
            for (jobs, name) in [(&queue[..], "queue"), (&queue[..1], "copying")] {
                let stop = Arc::new(AtomicBool::new(false));
                let devs: Vec<[(&str, Kind); 1]> = jobs.iter().map(|j| [j.2]).collect();
                let devs: Vec<&[(&str, Kind)]> = devs.iter().map(|d| d.as_slice()).collect();
                crate::volume::learn_peak(nvme.0, 3400.0 * MB);
                for (key, peak) in [("view-pic-e", 180.0), ("view-pic-f", 520.0), ("view-pic-k", 160.0)] {
                    crate::volume::learn_peak(key, peak * MB);
                }
                let mut h = host(&devs, &stop);
                for (t, j) in h.app.0.tasks.iter_mut().zip(jobs) {
                    let (e, total) = (&t.progress.engine, j.7 * GB);
                    (t.from, t.to) = (j.0.into(), j.1.into());
                    t.names = vec![j.0.into()];
                    *t.sizes.lock().unwrap() = vec![total];
                    let mut devices = t.path.as_ref().unwrap().devices.clone();
                    devices.push(Dev { key: nvme.0.into(), kind: nvme.1, root: r"D:\".into(), read: true, write: false });
                    t.path = Some(Arc::new(Route { devices, instant: false, twins: false }));
                    t.progress.total.store(total, Ordering::Relaxed);
                    let done = (total as f64 * j.8) as u64;
                    t.progress.done.store(done, Ordering::Relaxed);
                    *t.progress.current.lock().unwrap() = format!(r"{}\{}", j.0, j.3);
                    e.file_total.store(1000, Ordering::Relaxed);
                    e.file_done.store((j.4 * 1000.0) as u64, Ordering::Relaxed);
                    e.files_total.store(j.6, Ordering::Relaxed);
                    e.files_done.store(j.5, Ordering::Relaxed);
                    if j.9 > 0.0 {
                        let seed = j.7 as f64;
                        t.speed = (0..50).map(|i| {
                            let x = i as f64;
                            let dip = if (x * 0.37 + seed).sin() > 0.93 { 0.45 } else { 1.0 };
                            (j.9 * MB * dip * (1.0 + 0.07 * (x * 0.9 + seed).sin() + 0.04 * (x * 2.3).cos()) * (x / 3.0).min(1.0)) as f32
                        }).collect();
                        t.moved = std::iter::repeat_n(j.9 * MB, MOVED).collect();
                    }
                    t.last = (Instant::now(), done);
                }
                if jobs.len() > 1 {
                    let e = &h.app.0.tasks[0].progress.engine;
                    for i in 0..3 {
                        let k = crate::copy::Conflict { id: i, src: format!(r"D:\Projects\Brand\logo {i}.svg").into(), dst: format!(r"E:\Backup\Brand\logo {i}.svg").into(), new: (4096, None), old: (3900, None) };
                        e.conflicts.lock().unwrap().push(k);
                    }
                }
                h.step();
                h.step();
                h.save_viewport_png(VIEWPORT, if jobs.len() > 1 { WIDE } else { NARROW }, &out.join(format!("{name}-{style}.png")));
                h.app.0.tasks[0].progress.engine.conflicts.lock().unwrap().clear();
                end(h, &stop);
            }
        }
        theme::load("dark");
    }

    #[test]
    fn speed_limit_text() {
        assert_eq!(mbps("12,5"), 12_800 << 10);
        assert_eq!(mbps(" 3 "), 3 << 20);
        assert_eq!(mbps("x"), 0);
        assert_eq!(mbps("-4"), 0);
        assert_eq!(file_name(r"C:\a\b.txt"), "b.txt");
    }
}
