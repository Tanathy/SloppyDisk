//! The button bar: a list of buttons kept in `config/toolbar.ini`. A button runs a
//! named command (`command.<id>`, the ids of `ACTIONS`), opens a folder in the
//! panel, or starts a program with arguments. Without the file the default set is used.
//!
//! toolbar.ini: one `[button]` section per button, in order; keys `command`, `path`,
//! `args`, `dir`, `label`, `icon`, `show` (normal|min|max), `admin` (0|1);
//! `[separator]` for a group line.

use crate::i18n::{tr, trf};
use crate::{gfx, iconcache, panel, plugin, theme, util, App, BarHit, BarOp, Cmd, Modal, PickAct};
use guirust::geom::{pos, vec2, Color, Rect};
use guirust::ui::Ui;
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
    let mut v = Vec::new();
    for id in ["refresh", "", "view", "edit", "copy", "move", "mkdir", "delete", "", "prefs", "terminal", ""] {
        v.push(if id.is_empty() { Button::separator() } else { Button::command(id) });
    }
    v
}

fn file() -> PathBuf {
    config_file("toolbar.ini")
}

pub fn load() -> Vec<Button> {
    let Ok(text) = std::fs::read_to_string(file()) else { return defaults() };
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

pub fn save(v: &[Button]) {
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
    let _ = std::fs::write(file(), s);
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

/// %P %N %T %S (TC), %% for a literal percent sign.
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
                let tint = if b.command_id() == Some("delete") { c.error } else { c.text };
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
            .map(|b| {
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
            })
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
            let button = |ui: &mut Ui, r: Rect, id: (usize, usize), img: &Option<std::sync::Arc<guirust::image::Image>>, text: &str| {
                let resp = ui.interact(r, ui.make_id(("tb", id)), guirust::ui::Sense::CLICK_AND_DRAG);
                let p = ui.painter().clone();
                if resp.hovered {
                    p.rect(r, lay.radius_button, theme::over(c.bg, c.hover));
                }
                let lh = gfx::line_height(&p);
                if let Some(img) = img {
                    let s = isz;
                    let top = if text.is_empty() { r.center().y - s * 0.5 } else { r.top() + lay.toolbar_pad_y };
                    p.image(Rect::from_min_size(pos(r.center().x - s * 0.5, top), vec2(s, s)), img, 255);
                }
                if !text.is_empty() {
                    let y = if img.is_some() { r.bottom() - lh - lay.toolbar_pad_y + 2.0 } else { r.center().y - lh * 0.5 };
                    gfx::text_top(&p, pos(r.center().x - gfx::width(&p, text) * 0.5, y), text, c.text);
                }
                resp
            };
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
            crate::toolbar::save(&self.tbar);
            return None;
        }
        if jw > 0.0 {
            let jr = Rect::from_min_max(pos(strip.right(), row.top()), row.max);
            ui.scope_at(jr, "toolbar-jobs", |ui| ui.right_to_left(|ui| self.jobs.tiles(ui, h)));
        }
        match hit {
            Some(BarHit::Click(i)) => self.bar_click(i),
            Some(BarHit::Menu(i)) => self.bar_menu(i),
            None => ext,
        }
    }

    /// A button pressed: its command, the folder in the panel, or the program.
    fn bar_click(&mut self, i: usize) -> Option<Cmd> {
        let b = self.tbar.get(i)?.clone();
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
    fn bar_menu(&mut self, i: usize) -> Option<Cmd> {
        let mut items = Vec::new();
        let item = |k: &'static str, op: BarOp| Some((tr(k).to_string(), PickAct::Bar(i, op)));
        let button = i != usize::MAX && self.tbar.get(i).is_some_and(|b| !b.separator);
        if button {
            items.push(item("bar_properties", BarOp::Properties));
            items.push(None);
        }
        items.push(item("bar_new", BarOp::New));
        items.push(item("bar_separator", BarOp::Separator));
        if i != usize::MAX {
            items.push(None);
            items.push(item("bar_left", BarOp::Left));
            items.push(item("bar_right", BarOp::Right));
            items.push(item("bar_remove", BarOp::Remove));
        }
        items.push(None);
        items.push(item("bar_reset", BarOp::Reset));
        self.pop = Some(crate::PopMenu { items, open_at: self.pointer });
        None
    }

    pub(crate) fn bar_op(&mut self, i: usize, op: BarOp) {
        let n = self.tbar.len();
        // New items go after the clicked button, or at the end.
        let after = if i < n { i + 1 } else { n };
        match op {
            BarOp::Properties => {
                if let Some(b) = self.tbar.get(i).cloned() {
                    self.open_modal(Modal::BarButton { at: i, new: false, b });
                }
                return;
            }
            BarOp::New => {
                self.open_modal(Modal::BarButton { at: after, new: true, b: crate::toolbar::Button::default() });
                return;
            }
            BarOp::Separator => self.tbar.insert(after, crate::toolbar::Button::separator()),
            BarOp::Remove if i < n => {
                self.tbar.remove(i);
            }
            BarOp::Left if i > 0 && i < n => self.tbar.swap(i, i - 1),
            BarOp::Right if i + 1 < n => self.tbar.swap(i, i + 1),
            BarOp::Reset => self.tbar = crate::toolbar::defaults(),
            _ => return,
        }
        crate::toolbar::save(&self.tbar);
    }

    /// The program or folder button under `at`.
    fn bar_target(&self, at: guirust::geom::Pos) -> Option<crate::toolbar::Button> {
        let on = self.tbar_hits.iter().find(|(_, r)| r.contains(at)).map(|(i, _)| *i);
        on.and_then(|i| self.tbar.get(i)).filter(|b| b.command_id().is_none()).cloned()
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
    pub(crate) fn bar_add(&mut self, paths: &[std::path::PathBuf]) {
        self.tbar.extend(paths.iter().map(|p| crate::toolbar::Button::for_path(p)));
        crate::toolbar::save(&self.tbar);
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
        self.bar_add(&dropped);
    }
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
}
