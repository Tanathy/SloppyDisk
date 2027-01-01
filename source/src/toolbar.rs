//! The button bar: a list of buttons kept in `config/toolbar.ini`, the side bar in `sidebar.ini`. A button runs a
//! named command (`command.<id>`, the ids of `ACTIONS`), opens a folder in the
//! panel, or starts a program with arguments. Without the file the default set is used.
//!
//! toolbar.ini: one `[button]` section per button, in order; keys `command`, `path`,
//! `args`, `dir`, `label`, `icon`, `show` (normal|min|max), `admin` (0|1);
//! `[separator]` for a group line.

use crate::i18n::{tr, trf};
use crate::{gfx, iconcache, panel, plugin, theme, util, App, BarHit, BarOp, Cmd, Modal, PickAct};
use guirust::geom::{pos, vec2, Color, Rect};
use guirust::ui::{ScrollArea, Ui};
use crate::util::config_file;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Show {
    #[default]
    Normal,
    Min,
    Max,
}

impl Show {
    pub const ALL: [Show; 3] = [Show::Normal, Show::Min, Show::Max];
    fn key(self) -> &'static str {
        match self {
            Show::Normal => "normal",
            Show::Min => "min",
            Show::Max => "max",
        }
    }
    /// Translation key of the name.
    pub fn label(self) -> &'static str {
        match self {
            Show::Normal => "show_normal",
            Show::Min => "show_min",
            Show::Max => "show_max",
        }
    }
}

#[derive(Clone, Default)]
pub struct Button {
    /// `command.<id>`; empty for a program or folder button.
    pub command: String,
    /// Program or folder.
    pub path: String,
    /// Arguments; %P current folder, %N name under the cursor, %T target folder,
    /// %S selected files (quoted).
    pub args: String,
    /// Start folder; empty = the current folder.
    pub dir: String,
    /// Empty = the command's name, or the file name.
    pub label: String,
    /// Icon name of the style, or an image/exe file; empty = default.
    pub icon: String,
    pub show: Show,
    pub admin: bool,
    pub separator: bool,
}

impl Button {
    pub fn separator() -> Self {
        Button { separator: true, ..Default::default() }
    }
    pub fn command(id: &str) -> Self {
        Button { command: format!("command.{id}"), ..Default::default() }
    }
    /// A dropped file or folder.
    pub fn for_path(p: &Path) -> Self {
        Button { path: p.to_string_lossy().into_owned(), ..Default::default() }
    }
    /// The `ACTIONS` id of a command button.
    pub fn command_id(&self) -> Option<&str> {
        self.command.strip_prefix("command.").filter(|s| !s.is_empty())
    }
    pub fn is_folder(&self) -> bool {
        self.command_id().is_none() && !self.path.is_empty() && Path::new(&self.path).is_dir()
    }
    /// File name without extension, for a program/folder without its own label.
    pub fn file_label(&self) -> String {
        let p = Path::new(&self.path);
        let n = if p.is_dir() { p.file_name() } else { p.file_stem() };
        n.map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.path.clone())
    }
}

/// The built-in set (also what Reset restores).
pub fn defaults() -> Vec<Button> {
    buttons(&["refresh", "", "view", "edit", "copy", "move", "mkdir", "delete", "", "find", "prefs", "terminal", ""])
}

/// The same of the side bar.
pub fn side_defaults() -> Vec<Button> {
    buttons(&["new_file", "multi_rename", "attributes", "shortcut", "", "compare_panels", "only_marked", "", "trees", "stacked", "quick_window"])
}

fn buttons(ids: &[&str]) -> Vec<Button> {
    ids.iter().map(|id| if id.is_empty() { Button::separator() } else { Button::command(id) }).collect()
}

/// The buttons of a `[Buttonbar]` file, and how many of them have no counterpart here.
/// `known`: the commands there are now.
pub fn import(text: &str, known: impl Fn(&str) -> bool) -> (Vec<Button>, usize) {
    let mut rows: std::collections::BTreeMap<u32, std::collections::HashMap<String, String>> = Default::default();
    let mut on = false;
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.starts_with('[') {
            on = line.eq_ignore_ascii_case("[buttonbar]");
        } else if let (true, Some((k, v))) = (on, line.split_once('=')) {
            let k = k.trim().to_lowercase();
            let name = k.trim_end_matches(|c: char| c.is_ascii_digit());
            if let Ok(n) = k[name.len()..].parse() {
                rows.entry(n).or_default().insert(name.into(), v.trim().into());
            }
        }
    }
    let (mut v, mut lost): (Vec<Button>, usize) = (Vec::new(), 0);
    for r in rows.values() {
        let get = |k: &str| r.get(k).map_or("", String::as_str);
        let cmd = get("cmd");
        if cmd.is_empty() {
            if v.last().is_some_and(|b| !b.separator) {
                v.push(Button::separator());
            }
            continue;
        }
        let low = cmd.to_lowercase();
        let known_as = include_str!("barmap.txt").lines().filter_map(|l| l.split_once(' ')).find(|m| m.0 == low).map(|m| m.1);
        if let Some(id) = known_as.filter(|id| known(id)) {
            v.push(Button::command(id));
            continue;
        }
        if low.starts_with("cm_") || low.starts_with("em_") || low.ends_with(".bar") {
            lost += 1;
            continue;
        }
        let env = |s: &str| util::expand_env(s);
        let mut b = Button { label: get("menu").into(), ..Default::default() };
        if let Some(dir) = low.starts_with("cd ").then(|| &cmd[3..]) {
            b.path = env(dir.trim().trim_matches('"'));
        } else {
            let run = cmd.strip_prefix('*');
            b.admin = run.is_some();
            b.path = env(run.unwrap_or(cmd).trim_matches('"'));
            // A selected file comes with its folder here.
            b.args = env(get("param")).replace("%P%S", "%S").replace("%P%N", "%S");
            b.dir = env(get("path").trim_matches('"'));
            if get("iconic") == "1" {
                b.show = Show::Min;
            }
        }
        v.push(b);
    }
    if v.last().is_some_and(|b| b.separator) {
        v.pop();
    }
    (v, lost)
}

/// `side`: of the side bar.
fn file(side: bool) -> PathBuf {
    config_file(if side { "sidebar.ini" } else { "toolbar.ini" })
}

pub fn load(side: bool) -> Vec<Button> {
    let Ok(text) = std::fs::read_to_string(file(side)) else { return if side { side_defaults() } else { defaults() } };
    let mut v: Vec<Button> = Vec::new();
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        match line {
            "" => continue,
            "[button]" => v.push(Button::default()),
            "[separator]" => v.push(Button::separator()),
            _ => {
                let (Some(b), Some((k, val))) = (v.last_mut(), line.split_once('=')) else { continue };
                let val = val.trim().to_string();
                match k.trim() {
                    "command" => b.command = val,
                    "path" => b.path = val,
                    "args" => b.args = val,
                    "dir" => b.dir = val,
                    "label" => b.label = val,
                    "icon" => b.icon = val,
                    "show" => b.show = Show::ALL.into_iter().find(|s| s.key() == val).unwrap_or_default(),
                    "admin" => b.admin = val == "1" || val == "true",
                    _ => {}
                }
            }
        }
    }
    v
}

pub fn save(side: bool, v: &[Button]) {
    let mut s = String::from("# Sloppy Disk button bar (edited from the bar: right click, drop files)\n");
    for b in v {
        if b.separator {
            s.push_str("\n[separator]\n");
            continue;
        }
        s.push_str("\n[button]\n");
        for (k, val) in [("command", &b.command), ("path", &b.path), ("args", &b.args), ("dir", &b.dir), ("label", &b.label), ("icon", &b.icon)] {
            if !val.is_empty() {
                s.push_str(&format!("{k} = {val}\n"));
            }
        }
        if b.show != Show::Normal {
            s.push_str(&format!("show = {}\n", b.show.key()));
        }
        if b.admin {
            s.push_str("admin = 1\n");
        }
    }
    let _ = std::fs::write(file(side), s);
}

/// What %-variables stand for when a program button starts.
pub struct Vars<'a> {
    pub dir: &'a Path,
    pub name: &'a str,
    pub target: &'a Path,
    pub selected: &'a [PathBuf],
}

fn quote(s: &str) -> String {
    if s.contains(' ') && !s.starts_with('"') { format!("\"{s}\"") } else { s.to_string() }
}

/// %P %N %T %S, %% for a literal percent sign.
pub fn expand(args: &str, v: &Vars) -> String {
    let mut out = String::with_capacity(args.len());
    let mut it = args.chars().peekable();
    while let Some(ch) = it.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match it.peek().map(|c| c.to_ascii_uppercase()) {
            Some('P') => out.push_str(&quote(&v.dir.to_string_lossy())),
            Some('N') => out.push_str(&quote(v.name)),
            Some('T') => out.push_str(&quote(&v.target.to_string_lossy())),
            Some('S') => out.push_str(&v.selected.iter().map(|p| quote(&p.to_string_lossy())).collect::<Vec<_>>().join(" ")),
            Some('%') => out.push('%'),
            _ => {
                out.push('%');
                continue;
            }
        }
        it.next();
    }
    out
}

// ---------------------------------------------------------------- the bar itself

impl App {
    /// Image of a button: a style icon by name, or the own icon of a file (thread).
    fn bar_icon(&mut self, b: &crate::toolbar::Button, tint: Color, rp: &guirust::RepaintHandle) -> Option<std::sync::Arc<guirust::image::Image>> {
        if let Some(id) = b.command_id().filter(|_| b.icon.is_empty()) {
            return self.icons.tinted(&Self::command_icon(id), tint);
        }
        if b.icon.is_empty() && b.is_folder() {
            return self.icons.named("folder");
        }
        let src = if b.icon.is_empty() { b.path.clone() } else { b.icon.clone() };
        if !src.contains(['/', '\\']) {
            return self.icons.tinted(&src, tint);
        }
        for (k, img) in std::mem::take(&mut *self.tbar_icon_out.lock().unwrap_or_else(|e| e.into_inner())) {
            self.tbar_icons.insert(k, img.map(std::sync::Arc::new));
        }
        if let Some(v) = self.tbar_icons.get(&src) {
            return v.clone();
        }
        self.tbar_icons.insert(src.clone(), None);
        let (out, rp) = (self.tbar_icon_out.clone(), rp.clone());
        std::thread::spawn(move || {
            let p = Path::new(&src);
            let img = iconcache::get_or(iconcache::Kind::Icon, p, || iconcache::extract_icon(p)).map(|p| guirust::image::Image::from_rgba(p.w, p.h, &p.rgba));
            out.lock().unwrap_or_else(|e| e.into_inner()).push((src, img));
            rp.request();
        });
        None
    }

    /// Icon-over-label button bar from `self.tbar`; icons are white PNGs tinted with the text color.
    pub(crate) fn toolbar(&mut self, ui: &mut Ui) -> Option<Cmd> {
        let (c, lay) = (theme::p(), theme::l());
        // The bar is as tall as the chosen icon size and a label need.
        let isz = self.settings.toolbar_icon as f32;
        let labels = self.settings.toolbar_labels;
        let h = isz + if labels { gfx::line_height(ui.painter()) + 4.0 } else { 0.0 } + lay.toolbar_pad_y * 2.0;
        // Job tile keeps its place at the right end; the buttons use the rest.
        let jw = if self.jobs.is_empty() { 0.0 } else { self.jobs.tile_width(ui.painter()) + 8.0 };
        let avail = ui.available_width() - jw;
        let rp = ui.repaint_handle();
        // Labels and images first: the drawing closure cannot borrow `self`.
        let bar: Vec<(String, Option<std::sync::Arc<guirust::image::Image>>, bool)> = self
            .tbar
            .clone()
            .iter()
            .map(|b| {
                let tint = c.text;
                if b.separator {
                    (String::new(), None, true)
                } else {
                    let img = self.bar_icon(b, tint, &rp);
                    // Without labels the text stays for a button that has no icon.
                    let text = if labels || img.is_none() { Self::bar_label(b) } else { String::new() };
                    (text, img, false)
                }
            })
            .collect();
        // Tooltip: only what the button does not show (shortcut; program or folder path).
        let tips: Vec<String> = self
            .tbar
            .iter()
            .map(|b| self.bar_tip(b, labels))
            .collect();
        let exts: Vec<(usize, usize, String, Option<std::sync::Arc<guirust::image::Image>>)> = plugin::all()
            .iter()
            .enumerate()
            .filter(|(_, p)| plugin::enabled().any(|e| e.id() == p.id()))
            .flat_map(|(pi, p)| {
                let cmds = p.commands();
                p.toolbar().into_iter().filter_map(move |(ci, icon)| cmds.get(ci).map(|pc| (pi, ci, tr(pc.label).to_string(), icon)))
            })
            .map(|(pi, ci, l, icon)| (pi, ci, l, self.icons.tinted(icon, c.text)))
            .collect();
        // Widths in drawing order (bar items, then extension buttons), then the
        // layout: one row, or (setting) up to two rows; what still does not fit scrolls.
        let bw = |ui: &Ui, t: &str| {
            if t.is_empty() {
                isz + lay.toolbar_pad_x * 2.0
            } else {
                (gfx::width(ui.painter(), t) + lay.toolbar_pad_x * 2.0).max(lay.toolbar_min_w)
            }
        };
        let ws: Vec<f32> = bar.iter().map(|(t, _, sep)| if *sep { 9.0 } else { bw(ui, t) }).chain(exts.iter().map(|e| bw(ui, &e.2))).collect();
        let total: f32 = ws.iter().map(|w| w + lay.toolbar_gap).sum();
        let mut wrap = f32::INFINITY;
        if self.settings.toolbar_rows == 2 && total > avail {
            // Narrowest width that still keeps it to two rows.
            let widest = ws.iter().copied().fold(0.0, f32::max);
            wrap = avail.max(total * 0.5);
            while panel::rows_of(&panel::flow(&ws, wrap, lay.toolbar_gap)) > 2 {
                wrap += widest.max(8.0);
            }
        }
        let slots = panel::flow(&ws, wrap, lay.toolbar_gap);
        let rows = panel::rows_of(&slots);
        // Overflow: the scroll bar gets its own strip under the buttons.
        let content = slots.iter().map(|s| s.0 + s.2).fold(0.0, f32::max);
        let sb = if content > avail { lay.scrollbar_size } else { 0.0 };
        let row = ui.allocate(vec2(avail + jw, h * rows as f32 + sb));
        let strip = Rect::from_min_max(row.min, pos(row.right() - jw, row.bottom()));
        self.tbar_rect = strip;
        // A button being dragged to a new place (index), kept across frames.
        let drag_id = ui.make_id("tb_drag");
        let dragging = *ui.memory().data::<Option<usize>>(drag_id);
        let pointer = ui.input().pointer;
        let (hit, ext, moved, hits) = ui.hscroll(strip, "toolbar", |ui, off| {
            let (mut hit, mut ext, mut moved) = (None, None, None);
            let mut hits: Vec<(usize, Rect)> = Vec::new();
            let mut k = 0;
            let mut next = |_w: f32| {
                let (sx, r, w) = slots[k];
                k += 1;
                Rect::from_min_size(pos(strip.left() + sx - off, strip.top() + r as f32 * h), vec2(w, h))
            };
            let button = |ui: &mut Ui, r: Rect, id: (usize, usize), img: &Option<std::sync::Arc<guirust::image::Image>>, text: &str| draw_button(ui, r, ("tb", id), img.as_ref(), text, isz);
            for (i, (text, img, sep)) in bar.iter().enumerate() {
                if *sep {
                    let r = next(9.0);
                    ui.painter().vline(r.center().x.round() + 0.5, r.top() + 6.0, r.bottom() - 6.0, 1.0, c.cursor_inactive);
                    // A separator can be right-clicked too (to remove it).
                    if ui.interact(r, ui.make_id(("tb_sep", i)), guirust::ui::Sense::CLICK).secondary_clicked {
                        hit = Some(BarHit::Menu(i));
                    }
                    continue;
                }
                let r = next(0.0);
                hits.push((i, r));
                let resp = button(ui, r, (0, i), img, text);
                if !tips[i].is_empty() && dragging.is_none() {
                    ui.tooltip(&resp, &tips[i]);
                }
                if resp.drag_started {
                    *ui.memory().data::<Option<usize>>(drag_id) = Some(i);
                }
                if resp.drag_stopped {
                    *ui.memory().data::<Option<usize>>(drag_id) = None;
                    let to = pointer.and_then(|p| hits_at(&slots, &bar, strip, off, h, p));
                    if let Some(to) = to.filter(|&t| t != i) {
                        moved = Some((i, to));
                    }
                }
                // A drag released on the button is a move, not a press.
                if resp.clicked && !resp.drag_stopped && dragging.is_none() {
                    hit = Some(BarHit::Click(i));
                } else if resp.secondary_clicked {
                    hit = Some(BarHit::Menu(i));
                }
            }
            // Extension buttons (tools with `button =`), labelled with the command text.
            for (pi, ci, text, img) in &exts {
                let r = next(0.0);
                if button(ui, r, (pi + 1, *ci), img, text).clicked {
                    ext = Some(Cmd::Plugin(*pi, *ci));
                }
            }
            // The empty rest of the bar: its menu adds buttons (drawn under the buttons' hits).
            let content = slots.iter().map(|s| s.0 + s.2).fold(0.0, f32::max);
            let rest = Rect::from_min_max(pos(strip.left() + content - off, strip.top()), pos(strip.right().max(strip.left() + content - off), strip.bottom()));
            if hit.is_none() && ui.interact(rest, ui.make_id("tb_rest"), guirust::ui::Sense::CLICK).secondary_clicked {
                hit = Some(BarHit::Menu(usize::MAX));
            }
            // Where the dragged button would go: a tinted fill, no line.
            if let (Some(from), Some(p)) = (dragging, pointer) {
                if let Some(to) = hits_at(&slots, &bar, strip, off, h, p).filter(|&t| t != from) {
                    if let Some((_, r)) = hits.iter().find(|(j, _)| *j == to) {
                        ui.painter().rect(*r, lay.radius_button, c.accent.with_alpha(40));
                    }
                }
            }
            ((hit, ext, moved, hits), content)
        });
        self.tbar_hits = hits;
        if let Some((from, to)) = moved {
            let b = self.tbar.remove(from);
            self.tbar.insert(to, b);
            crate::toolbar::save(false, &self.tbar);
            return None;
        }
        if jw > 0.0 {
            let jr = Rect::from_min_max(pos(strip.right(), row.top()), row.max);
            ui.scope_at(jr, "toolbar-jobs", |ui| ui.right_to_left(|ui| self.jobs.tiles(ui, h)));
        }
        match hit {
            Some(BarHit::Click(i)) => self.bar_click(false, i),
            Some(BarHit::Menu(i)) => self.bar_menu(false, i),
            None => ext,
        }
    }

    /// What the tooltip of a button says; `labels`: its text stands under it.
    fn bar_tip(&self, b: &Button, labels: bool) -> String {
        let tip = match b.command_id() {
            // The user's binding, else the default one.
            Some(id) => self.settings.key(id).or_else(|| crate::ACTIONS.iter().find(|a| a.0 == id).map(|a| a.3)).unwrap_or("").to_string(),
            None if b.args.is_empty() => b.path.clone(),
            None => format!("{} {}", b.path, b.args),
        };
        // Hidden labels move into the tooltip.
        match (labels, tip.is_empty()) {
            (true, _) => tip,
            (false, true) => Self::bar_label(b),
            (false, false) => format!("{}\n{tip}", Self::bar_label(b)),
        }
    }

    pub(crate) fn bar(&mut self, side: bool) -> &mut Vec<Button> {
        if side { &mut self.side_bar } else { &mut self.tbar }
    }

    /// The bar down the left side of the window, `gap` before what comes next to it.
    pub(crate) fn side_bar_ui(&mut self, ui: &mut Ui, gap: f32) -> Option<Cmd> {
        const SEPARATOR: f32 = 9.0;
        let (c, lay) = (theme::p(), theme::l());
        let isz = self.settings.toolbar_icon as f32;
        let side = isz + lay.toolbar_pad_y * 2.0;
        let rp = ui.repaint_handle();
        let bar: Vec<_> = self.side_bar.clone().iter().map(|b| (b.separator, if b.separator { None } else { self.bar_icon(b, c.text, &rp) }, Self::bar_label(b), self.bar_tip(b, false))).collect();
        // A button that has no icon shows its text.
        let texts = bar.iter().filter(|b| !b.0 && b.1.is_none()).map(|b| gfx::width(ui.painter(), &b.2) + lay.toolbar_pad_x * 2.0);
        let w = texts.fold(side, f32::max).min(ui.available_width() * 0.3).ceil();
        let area = Rect::from_min_size(ui.cursor(), vec2(w, ui.available_height()));
        self.side_bar_rect = area;
        let drag_id = ui.make_id("sb_drag");
        let dragging = *ui.memory().data::<Option<usize>>(drag_id);
        let pointer = ui.input().pointer;
        let (mut hit, mut moved, mut hits) = (None, None, Vec::new());
        let used: f32 = bar.iter().map(|b| if b.0 { SEPARATOR } else { side + gap }).sum();
        ui.scope_at(area, "side_bar", |ui| {
            ScrollArea::vertical().id("side_bar_scroll").max_height(area.height()).show(ui, |ui| {
                let all = ui.allocate(vec2(w, used.max(area.height())));
                let mut y = all.top();
                for (i, (separator, img, label, tip)) in bar.iter().enumerate() {
                    let r = Rect::from_min_size(pos(all.left(), y), vec2(w, if *separator { SEPARATOR } else { side }));
                    y += if *separator { SEPARATOR } else { side + gap };
                    if *separator {
                        ui.painter().hline(r.left() + 6.0, r.right() - 6.0, r.center().y.round() + 0.5, 1.0, c.cursor_inactive);
                        if ui.interact(r, ui.make_id(("sb_sep", i)), guirust::ui::Sense::CLICK).secondary_clicked {
                            hit = Some(BarHit::Menu(i));
                        }
                        continue;
                    }
                    hits.push((i, r));
                    let resp = draw_button(ui, r, ("sb", (0, i)), img.as_ref(), if img.is_some() { "" } else { label }, isz);
                    if dragging.is_none() {
                        ui.tooltip(&resp, tip);
                    }
                    if resp.drag_started {
                        *ui.memory().data::<Option<usize>>(drag_id) = Some(i);
                    }
                    if resp.drag_stopped {
                        *ui.memory().data::<Option<usize>>(drag_id) = None;
                        moved = Some(i);
                    } else if resp.clicked && dragging.is_none() {
                        hit = Some(BarHit::Click(i));
                    } else if resp.secondary_clicked {
                        hit = Some(BarHit::Menu(i));
                    }
                }
                let rest = Rect::from_min_max(pos(all.left(), y.min(all.bottom())), all.max);
                if ui.interact(rest, ui.make_id("sb_rest"), guirust::ui::Sense::CLICK).secondary_clicked {
                    hit = Some(BarHit::Menu(usize::MAX));
                }
                let over = pointer.and_then(|p| hits.iter().find(|(_, r)| r.contains(p)));
                if let (Some(from), Some((to, r))) = (dragging, over) {
                    if *to != from {
                        ui.painter().rect(*r, lay.radius_button, c.accent.with_alpha(40));
                    }
                }
            });
        });
        let to = pointer.and_then(|p| hits.iter().find(|(_, r)| r.contains(p))).map(|h| h.0);
        self.side_bar_hits = hits;
        if let (Some(from), Some(to)) = (moved, to.filter(|t| Some(*t) != moved)) {
            let b = self.side_bar.remove(from);
            self.side_bar.insert(to, b);
            save(true, &self.side_bar);
            return None;
        }
        match hit? {
            BarHit::Click(i) => self.bar_click(true, i),
            BarHit::Menu(i) => self.bar_menu(true, i),
        }
    }

    /// The bar under `p`: the rect of its button there, or its own.
    pub(crate) fn bar_under(&self, p: guirust::geom::Pos) -> Option<Rect> {
        let side = self.side_at(p);
        let (rect, hits) = if side { (self.side_bar_rect, &self.side_bar_hits) } else { (self.tbar_rect, &self.tbar_hits) };
        rect.contains(p).then(|| hits.iter().map(|h| h.1).find(|r| r.contains(p)).unwrap_or(rect))
    }

    /// A button pressed: its command, the folder in the panel, or the program.
    fn bar_click(&mut self, side: bool, i: usize) -> Option<Cmd> {
        let b = self.bar(side).get(i)?.clone();
        if let Some(id) = b.command_id() {
            let cmd = Self::command(id).map(|a| a.1);
            if cmd.is_none() {
                self.message = Some(trf("bar_unknown_cmd", &[&b.command]));
            }
            return cmd;
        }
        let path = self.resolve(&b.path);
        if path.is_dir() {
            let _ = self.act().load(&path, None);
            return None;
        }
        let p = &self.panels[self.active];
        let name = p.current().filter(|e| !e.is_parent).map(|e| e.name.clone()).unwrap_or_default();
        let selected = p.marked_paths();
        let target = self.panels[1 - self.active].path.clone();
        let vars = crate::toolbar::Vars { dir: &p.path, name: &name, target: &target, selected: &selected };
        let args = crate::toolbar::expand(&b.args, &vars);
        let dir = if b.dir.is_empty() { p.path.clone() } else { self.resolve(&crate::toolbar::expand(&b.dir, &vars).replace('"', "")) };
        let show = match b.show {
            crate::toolbar::Show::Normal => 0,
            crate::toolbar::Show::Min => 1,
            crate::toolbar::Show::Max => 2,
        };
        if let Err(e) = util::launch(&path, &args, &dir, show, b.admin) {
            self.message = Some(trf("err_open", &[&e]));
        }
        None
    }

    /// Right click on the bar: what can be done with that button (or the empty part).
    fn bar_menu(&mut self, side: bool, i: usize) -> Option<Cmd> {
        let mut items = Vec::new();
        let item = |k: &'static str, op: BarOp| Some((tr(k).to_string(), PickAct::Bar(side, i, op)));
        let button = i != usize::MAX && self.bar(side).get(i).is_some_and(|b| !b.separator);
        if button {
            items.push(item("bar_properties", BarOp::Properties));
            items.push(None);
        }
        items.push(item("bar_new", BarOp::New));
        items.push(item("bar_separator", BarOp::Separator));
        if i != usize::MAX {
            items.push(None);
            items.push(item(if side { "hot_up" } else { "bar_left" }, BarOp::Left));
            items.push(item(if side { "hot_down" } else { "bar_right" }, BarOp::Right));
            items.push(item("bar_remove", BarOp::Remove));
        }
        items.push(None);
        items.push(item("bar_import", BarOp::Import));
        items.push(item("bar_reset", BarOp::Reset));
        self.pop = Some(crate::PopMenu { items, open_at: self.pointer });
        None
    }

    /// Right click on a menu entry: puts its command on the bar, or takes it off.
    pub(crate) fn pin_menu(&mut self, c: Cmd) {
        let id = match c {
            // Always on the bar, by the extension's own wish.
            Cmd::Plugin(pi, ci) if plugin::all().get(pi).is_some_and(|p| p.toolbar().iter().any(|t| t.0 == ci)) => None,
            Cmd::Plugin(pi, ci) => plugin::all().get(pi).and_then(|p| p.commands().get(ci).map(|c| format!("{}.{}", p.id(), c.id))),
            c => crate::ACTIONS.iter().find(|a| a.2 == c).map(|a| a.0.to_string()),
        };
        let Some(id) = id else { return };
        let label = tr(if self.pinned(false, &id) { "bar_unpin" } else { "bar_pin" });
        let mut items = vec![Some((label.into(), PickAct::Pin(false, id.clone())))];
        if self.settings.side_bar {
            let label = tr(if self.pinned(true, &id) { "side_bar_unpin" } else { "side_bar_pin" });
            items.push(Some((label.into(), PickAct::Pin(true, id))));
        }
        self.pop = Some(crate::PopMenu { items, open_at: self.pointer });
    }

    fn pinned(&self, side: bool, id: &str) -> bool {
        if side { &self.side_bar } else { &self.tbar }.iter().any(|b| b.command_id() == Some(id))
    }

    pub(crate) fn pin(&mut self, side: bool, id: &str) {
        let there = self.pinned(side, id);
        let bar = self.bar(side);
        if there {
            bar.retain(|b| b.command_id() != Some(id));
        } else {
            bar.push(Button::command(id));
        }
        save(side, bar);
    }

    /// The buttons of a bar file go to the end of the bar; commands already there stay single.
    pub(crate) fn bar_import(&mut self, side: bool, path: &Path) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                self.message = Some(trf("err_open", &[&e.to_string()]));
                return;
            }
        };
        let text = String::from_utf8(bytes).unwrap_or_else(|e| util::from_ansi(e.as_bytes()));
        let (mut v, lost) = import(&text, |id| Self::command(id).is_some());
        v.retain(|b| b.command_id().is_none_or(|id| !self.pinned(side, id)));
        v.dedup_by(|a, b| a.separator && b.separator);
        let n = v.iter().filter(|b| !b.separator).count();
        if n > 0 {
            let bar = self.bar(side);
            if bar.last().is_some_and(|b| !b.separator) && !v[0].separator {
                bar.push(Button::separator());
            }
            bar.extend(v);
            save(side, bar);
        }
        self.message = Some(trf("bar_imported", &[&n.to_string(), &lost.to_string()]));
    }

    pub(crate) fn bar_op(&mut self, side: bool, i: usize, op: BarOp) {
        let n = self.bar(side).len();
        // New items go after the clicked button, or at the end.
        let after = if i < n { i + 1 } else { n };
        match op {
            BarOp::Properties => {
                if let Some(b) = self.bar(side).get(i).cloned() {
                    self.open_modal(Modal::BarButton { side, at: i, new: false, b });
                }
                return;
            }
            BarOp::New => {
                self.open_modal(Modal::BarButton { side, at: after, new: true, b: crate::toolbar::Button::default() });
                return;
            }
            BarOp::Import => {
                let p = self.panels[self.active].current().filter(|e| e.ext().eq_ignore_ascii_case("bar"));
                let path = p.map_or(String::new(), |e| e.path.to_string_lossy().into_owned());
                self.open_modal(Modal::BarImport { side, path });
                return;
            }
            BarOp::Separator => self.bar(side).insert(after, crate::toolbar::Button::separator()),
            BarOp::Remove if i < n => {
                self.bar(side).remove(i);
            }
            BarOp::Left if i > 0 && i < n => self.bar(side).swap(i, i - 1),
            BarOp::Right if i + 1 < n => self.bar(side).swap(i, i + 1),
            BarOp::Reset => *self.bar(side) = if side { side_defaults() } else { defaults() },
            _ => return,
        }
        save(side, self.bar(side));
    }

    /// On the side bar.
    fn side_at(&self, p: guirust::geom::Pos) -> bool {
        self.settings.side_bar && self.side_bar_rect.contains(p)
    }

    /// The program or folder button under `at`.
    fn bar_target(&self, at: guirust::geom::Pos) -> Option<crate::toolbar::Button> {
        let side = self.side_at(at);
        let (bar, hits) = if side { (&self.side_bar, &self.side_bar_hits) } else { (&self.tbar, &self.tbar_hits) };
        let on = hits.iter().find(|(_, r)| r.contains(at)).map(|(i, _)| *i);
        on.and_then(|i| bar.get(i)).filter(|b| b.command_id().is_none()).cloned()
    }

    /// What dropping at `at` does, for the drag label.
    pub(crate) fn bar_drop_label(&self, at: guirust::geom::Pos) -> String {
        match self.bar_target(at) {
            Some(b) if self.resolve(&b.path).is_dir() => trf("bar_drop_copy", &[&Self::bar_label(&b)]),
            Some(b) => trf("bar_drop_open", &[&Self::bar_label(&b)]),
            None => tr("bar_add").to_string(),
        }
    }

    /// Each path becomes a button at the end of the bar (programs, folders, any file).
    pub(crate) fn bar_add(&mut self, side: bool, paths: &[std::path::PathBuf]) {
        let bar = self.bar(side);
        bar.extend(paths.iter().map(|p| crate::toolbar::Button::for_path(p)));
        save(side, bar);
    }

    /// Files dropped on the bar: onto a program, they are its arguments; onto a
    /// folder, they are copied there; anywhere else each becomes a new button.
    pub(crate) fn bar_drop(&mut self, at: guirust::geom::Pos, dropped: Vec<std::path::PathBuf>) {
        if let Some(b) = self.bar_target(at) {
            let path = self.resolve(&b.path);
            if path.is_dir() {
                self.open_modal(Modal::Transfer { kind: crate::ops::JobKind::Copy, sources: dropped, dest: path.to_string_lossy().into_owned(), opts: crate::copy::Opts::default() });
                return;
            }
            let files: Vec<String> = dropped.iter().map(|p| format!("\"{}\"", p.display())).collect();
            let args = if b.args.is_empty() { files.join(" ") } else { format!("{} {}", b.args, files.join(" ")) };
            let dir = self.panels[self.active].path.clone();
            if let Err(e) = util::launch(&path, &args, &dir, 0, b.admin) {
                self.message = Some(trf("err_open", &[&e]));
            }
            return;
        }
        self.bar_add(self.side_at(at), &dropped);
    }
}

/// An icon with the text under it, or either alone.
fn draw_button(ui: &mut Ui, r: Rect, id: (&str, (usize, usize)), img: Option<&std::sync::Arc<guirust::image::Image>>, text: &str, isz: f32) -> guirust::ui::Response {
    let (c, lay) = (theme::p(), theme::l());
    let resp = ui.interact(r, ui.make_id(id), guirust::ui::Sense::CLICK_AND_DRAG);
    let p = ui.painter().clone();
    if resp.hovered {
        p.rect(r, lay.radius_button, theme::over(c.bg, c.hover));
    }
    let lh = gfx::line_height(&p);
    if let Some(img) = img {
        let top = if text.is_empty() { r.center().y - isz * 0.5 } else { r.top() + lay.toolbar_pad_y };
        p.image(Rect::from_min_size(pos(r.center().x - isz * 0.5, top), vec2(isz, isz)), img, 255);
    }
    if !text.is_empty() {
        let y = if img.is_some() { r.bottom() - lh - lay.toolbar_pad_y + 2.0 } else { r.center().y - lh * 0.5 };
        gfx::text_top(&p, pos(r.center().x - gfx::width(&p, text) * 0.5, y), text, c.text);
    }
    resp
}

/// The bar button (not a separator) under `p`, from the layout slots.
fn hits_at(slots: &[(f32, usize, f32)], bar: &[(String, Option<std::sync::Arc<guirust::image::Image>>, bool)], strip: Rect, off: f32, h: f32, p: guirust::geom::Pos) -> Option<usize> {
    (0..bar.len()).filter(|&i| !bar[i].2).find(|&i| {
        let (sx, r, w) = slots[i];
        Rect::from_min_size(pos(strip.left() + sx - off, strip.top() + r as f32 * h), vec2(w, h)).contains(p)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_vars() {
        let sel = [PathBuf::from("C:/a b.txt"), PathBuf::from("C:/c.txt")];
        let v = Vars { dir: Path::new("C:/x y"), name: "n.txt", target: Path::new("D:/t"), selected: &sel };
        assert_eq!(expand("-o %P %n %T %S 100%% %q", &v), "-o \"C:/x y\" n.txt D:/t \"C:/a b.txt\" C:/c.txt 100% %q");
    }

    #[test]
    fn importing_a_bar_file() {
        let text = "\u{feff}[Buttonbar]\r\nButtoncount=12\r\nbutton1=x.dll,3\r\ncmd1=cm_RereadSource\r\nbutton2=\r\nbutton3=\r\n\
            cmd10=cd c:\\some dir\r\nmenu10=Some\r\n\
            cmd4=\"\"c:\\p q\\x.exe\"\"\r\nparam4=-a %P%N %T\r\npath4=c:\\p q\\\r\niconic4=1\r\n\
            cmd5=cm_NoSuchThing\r\ncmd6=em_own\r\ncmd7=*reg.exe\r\ncmd8=c:\\more.bar\r\ncmd9=cm_FtpConnect\r\nbutton12=\r\n\
            [Other]\r\ncmd11=cm_Copy\r\n";
        let (v, lost) = import(text, |id| !id.starts_with("remote."));
        assert_eq!(lost, 4);
        let told: Vec<_> = v.iter().map(|b| if b.separator { "|".into() } else { format!("{}{} {} {}", b.command, b.path, b.args, b.label).trim().to_string() }).collect();
        assert_eq!(told, ["command.refresh", "|", "c:\\p q\\x.exe -a %S %T", "reg.exe", "c:\\some dir  Some"]);
        assert!(v[2].show == Show::Min && v[2].dir == "c:\\p q\\" && v[3].admin && !v[2].admin);
        for (from, id) in include_str!("barmap.txt").lines().filter_map(|l| l.split_once(' ')) {
            assert!(from.starts_with("cm_") && *from == from.to_lowercase(), "{from}");
            assert!(id.contains('.') || crate::ACTIONS.iter().any(|a| a.0 == id), "{id}");
        }
    }
}
