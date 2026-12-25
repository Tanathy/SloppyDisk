//! Native extension (sc_api): binary / HEX editor in the third column.
//! Overwrite or insert editing (Insert toggles) in the hex or the text column (Tab
//! switches), Delete removes a byte, undo/redo, modified bytes highlighted, go to
//! offset, find (hex bytes or text), save and save as (temp file + rename).
//! Rows are virtualized: only the visible ones are drawn.

use sc_api::{tr, trf, Command, Ctx, Outcome, Pane, Plugin};
use guirust::geom::{pos, vec2, Rect};
use guirust::input::KeyPress;
use guirust::text::Family;
use guirust::ui::{ScrollArea, Sense, TextEdit, Ui};
use guirust::keyboard::{Key, NamedKey};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Larger files are not loaded (the editor keeps the whole file in memory).
const MAX_SIZE: u64 = 256 << 20;

pub struct Hex;

sc_api::export!(Hex);

impl Plugin for Hex {
    fn id(&self) -> &'static str {
        "hex"
    }
    fn name(&self) -> String {
        tr("hex_name").into()
    }
    fn description(&self) -> String {
        tr("hex_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "hex_open", keys: "Ctrl+F3" }]
    }
    fn run(&self, _cmd: &str, ctx: &Ctx) -> Outcome {
        let Some(file) = ctx.file else { return Outcome::Message(tr("hex_no_file").into()) };
        match HexView::open(file) {
            Ok(v) => Outcome::Pane(Box::new(v)),
            Err(e) => Outcome::Message(e),
        }
    }
}

/// One edit, for undo/redo.
#[derive(Clone, Copy)]
enum Op {
    Set { i: usize, old: u8, new: u8 },
    Insert { i: usize, b: u8 },
    Delete { i: usize, b: u8 },
}

pub struct HexView {
    path: PathBuf,
    data: Vec<u8>,
    changed: BTreeSet<usize>,
    /// Bytes were inserted or deleted (the file length changed).
    resized: bool,
    insert: bool,
    undo: Vec<Op>,
    redo: Vec<Op>,
    save_as: String,
    /// Save as onto an existing file: asked once more.
    overwrite: Option<PathBuf>,
    cursor: usize,
    /// Editing the low nibble of the cursor byte (hex column).
    low: bool,
    /// Editing in the text column instead of the hex one.
    text_col: bool,
    goto: String,
    find: String,
    msg: String,
    scroll_to_cursor: bool,
    view_rows: usize,
    /// Bytes a row; set from the width at each frame.
    per_row: usize,
}

impl HexView {
    pub fn open(path: &Path) -> Result<Self, String> {
        let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if len > MAX_SIZE {
            return Err(trf("hex_too_large", &[&sc_api::fmt_size(MAX_SIZE)]));
        }
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        Ok(HexView {
            path: path.into(),
            data,
            changed: BTreeSet::new(),
            resized: false,
            insert: false,
            undo: Vec::new(),
            redo: Vec::new(),
            save_as: path.to_string_lossy().into_owned(),
            overwrite: None,
            cursor: 0,
            low: false,
            text_col: false,
            goto: String::new(),
            find: String::new(),
            msg: String::new(),
            scroll_to_cursor: false,
            view_rows: 16,
            per_row: 16,
        })
    }

    fn dirty(&self) -> bool {
        !self.changed.is_empty() || self.resized
    }

    /// Shifts the highlighted offsets at and after `i` by one (insert or delete).
    fn shift(&mut self, i: usize, up: bool) {
        self.changed = self.changed.iter().filter(|&&c| up || c != i).map(|&c| if c >= i && up { c + 1 } else if c > i && !up { c - 1 } else { c }).collect();
    }

    fn apply(&mut self, op: Op, forward: bool) {
        match (op, forward) {
            (Op::Set { i, new, .. }, true) | (Op::Set { i, old: new, .. }, false) => {
                self.data[i] = new;
                self.changed.insert(i);
                self.cursor = i;
            }
            (Op::Insert { i, b }, true) | (Op::Delete { i, b }, false) => {
                self.data.insert(i, b);
                self.shift(i, true);
                self.changed.insert(i);
                self.resized = true;
                self.cursor = i;
            }
            (Op::Insert { i, .. }, false) | (Op::Delete { i, .. }, true) => {
                self.data.remove(i);
                self.shift(i, false);
                self.resized = true;
                self.cursor = i.min(self.data.len().saturating_sub(1));
            }
        }
        self.scroll_to_cursor = true;
    }

    fn edit(&mut self, op: Op) {
        self.apply(op, true);
        self.undo.push(op);
        self.redo.clear();
    }

    fn set(&mut self, i: usize, b: u8) {
        if self.data[i] != b {
            self.edit(Op::Set { i, old: self.data[i], new: b });
        }
    }

    fn undo(&mut self) {
        if let Some(op) = self.undo.pop() {
            self.apply(op, false);
            self.redo.push(op);
            self.low = false;
        }
    }

    fn redo(&mut self) {
        if let Some(op) = self.redo.pop() {
            self.apply(op, true);
            self.undo.push(op);
            self.low = false;
        }
    }

    fn delete(&mut self) {
        if self.cursor < self.data.len() {
            let i = self.cursor;
            self.edit(Op::Delete { i, b: self.data[i] });
            self.low = false;
        }
    }

    fn move_to(&mut self, i: isize) {
        // In insert mode the cursor may also stand just past the end (to append).
        let max = if self.insert { self.data.len() as isize } else { self.data.len().saturating_sub(1) as isize };
        self.cursor = i.clamp(0, max.max(0)) as usize;
        self.low = false;
        self.scroll_to_cursor = true;
    }

    fn save(&mut self) {
        let to = self.path.clone();
        self.write_to(&to);
    }

    /// Writes to a temp file next to `to`, then replaces it: a failed write never
    /// leaves a half-written file. Afterwards `to` is the file being edited.
    fn write_to(&mut self, to: &Path) {
        let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = to.with_file_name(format!("{name}.sc-part"));
        if std::fs::metadata(to).is_ok_and(|m| m.permissions().readonly()) {
            self.msg = trf("hex_read_only", &[&to.to_string_lossy()]);
            return;
        }
        let res = std::fs::write(&tmp, &self.data).and_then(|_| std::fs::rename(&tmp, to));
        match res {
            Ok(()) => {
                self.changed.clear();
                self.resized = false;
                self.path = to.to_path_buf();
                self.save_as = to.to_string_lossy().into_owned();
                self.msg = trf("hex_saved_to", &[&to.to_string_lossy()]);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                self.msg = e.to_string();
            }
        }
    }

    fn save_as(&mut self) {
        let t = self.save_as.trim().trim_matches('"');
        if t.is_empty() {
            return;
        }
        let mut to = PathBuf::from(t);
        // A relative name goes next to the current file.
        if to.is_relative() {
            to = self.path.parent().map(|d| d.join(&to)).unwrap_or(to);
        }
        if to != self.path && to.exists() && self.overwrite.as_ref() != Some(&to) {
            self.msg = trf("hex_overwrite", &[&to.to_string_lossy()]);
            self.overwrite = Some(to);
            return;
        }
        self.overwrite = None;
        self.write_to(&to);
    }

    /// "4D 5A 90" as bytes; anything else is searched as text.
    fn needle(q: &str) -> Vec<u8> {
        let parts: Vec<&str> = q.split_whitespace().collect();
        let hex = !parts.is_empty() && parts.iter().all(|p| p.len() == 2 && u8::from_str_radix(p, 16).is_ok());
        if hex {
            parts.iter().filter_map(|p| u8::from_str_radix(p, 16).ok()).collect()
        } else {
            q.as_bytes().to_vec()
        }
    }

    fn find_next(&mut self) {
        let n = Self::needle(self.find.trim());
        if n.is_empty() || n.len() > self.data.len() {
            return;
        }
        let start = (self.cursor + 1).min(self.data.len());
        let hit = self.data[start..].windows(n.len()).position(|w| w == n.as_slice()).map(|p| p + start);
        let hit = hit.or_else(|| self.data.windows(n.len()).position(|w| w == n.as_slice()));
        match hit {
            Some(i) => {
                self.move_to(i as isize);
                self.msg.clear();
            }
            None => self.msg = tr("hex_not_found").into(),
        }
    }

    fn key(&mut self, k: &KeyPress) {
        let row = self.per_row as isize;
        let page = (self.view_rows.max(2) as isize - 1) * row;
        let c = self.cursor as isize;
        match &k.key {
            Key::Named(NamedKey::ArrowLeft) => self.move_to(c - 1),
            Key::Named(NamedKey::ArrowRight) => self.move_to(c + 1),
            Key::Named(NamedKey::ArrowUp) => self.move_to(c - row),
            Key::Named(NamedKey::ArrowDown) => self.move_to(c + row),
            Key::Named(NamedKey::PageUp) => self.move_to(c - page),
            Key::Named(NamedKey::PageDown) => self.move_to(c + page),
            Key::Named(NamedKey::Home) if k.mods.ctrl => self.move_to(0),
            Key::Named(NamedKey::End) if k.mods.ctrl => self.move_to(isize::MAX / 2),
            Key::Named(NamedKey::Home) => self.move_to(c - c % row),
            Key::Named(NamedKey::End) => self.move_to(c - c % row + row - 1),
            Key::Named(NamedKey::Tab) => self.text_col = !self.text_col,
            Key::Named(NamedKey::Backspace) if self.insert && c > 0 => {
                self.move_to(c - 1);
                self.delete();
            }
            Key::Named(NamedKey::Backspace) => self.move_to(c - 1),
            Key::Named(NamedKey::Delete) => self.delete(),
            Key::Named(NamedKey::Insert) => {
                self.insert = !self.insert;
                self.move_to(c);
            }
            Key::Character(s) if k.mods.ctrl && k.mods.shift && s.eq_ignore_ascii_case("s") => self.save_as(),
            Key::Character(s) if k.mods.ctrl && s.eq_ignore_ascii_case("s") => self.save(),
            Key::Character(s) if k.mods.ctrl && s.eq_ignore_ascii_case("z") => self.undo(),
            Key::Character(s) if k.mods.ctrl && s.eq_ignore_ascii_case("y") => self.redo(),
            _ => {}
        }
    }

    fn typed(&mut self, text: &str) {
        for ch in text.chars() {
            let i = self.cursor;
            // Insert mode: a new byte first (in the hex column at the high nibble).
            if self.insert && !self.low && (ch.is_ascii_hexdigit() || (self.text_col && ch.is_ascii() && !ch.is_ascii_control())) {
                self.edit(Op::Insert { i, b: 0 });
            }
            if i >= self.data.len() {
                return;
            }
            if self.text_col {
                if ch.is_ascii() && !ch.is_ascii_control() {
                    self.set(i, ch as u8);
                    self.move_to(i as isize + 1);
                }
            } else if let Some(d) = ch.to_digit(16) {
                let b = self.data[i];
                if self.low {
                    self.set(i, (b & 0xF0) | d as u8);
                    self.move_to(i as isize + 1);
                } else {
                    self.set(i, (b & 0x0F) | ((d as u8) << 4));
                    self.low = true;
                    self.cursor = i;
                }
            }
        }
    }
}

impl Pane for HexView {
    fn title(&self) -> String {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        format!("HEX: {name}{}", if self.dirty() { " *" } else { "" })
    }

    fn ui(&mut self, ui: &mut Ui) {
        let c = sc_api::palette();
        // Toolbar: go to offset, find, save.
        let mut go = false;
        let mut find = false;
        ui.horizontal(|ui| {
            ui.label_dim(tr("hex_goto"));
            let r = TextEdit::new(&mut self.goto).id(ui.make_id("hex_goto")).hint("0x1F40").width(90.0).show(ui);
            go = r.lost_focus && ui.input().key_pressed(&Key::Named(NamedKey::Enter));
        });
        // Find on its own row: the third column is often narrow.
        ui.horizontal(|ui| {
            ui.label_dim(tr("hex_find"));
            let r = TextEdit::new(&mut self.find).id(ui.make_id("hex_find")).hint("4D 5A / text").width(140.0).show(ui);
            find = r.lost_focus && ui.input().key_pressed(&Key::Named(NamedKey::Enter));
            if ui.button(tr("hex_next")).clicked {
                find = true;
            }
        });
        // Save and save as (Ctrl+S, Ctrl+Shift+S); undo, redo (Ctrl+Z, Ctrl+Y).
        ui.horizontal(|ui| {
            ui.set_enabled(self.dirty());
            if ui.button(tr("hex_save")).clicked {
                self.save();
            }
            ui.set_enabled(true);
            // Too narrow beside the buttons: the field takes a line of its own.
            let rest = ui.available_width() - 230.0;
            let w = if rest < 160.0 { ui.max_rect().width() } else { rest };
            TextEdit::new(&mut self.save_as).id(ui.make_id("hex_save_as")).width(w).show(ui);
            let label = if self.overwrite.is_some() { tr("hex_overwrite_btn") } else { tr("hex_save_as") };
            if ui.button(label).clicked {
                self.save_as();
            }
            ui.set_enabled(!self.undo.is_empty());
            if ui.small_button("↶").clicked {
                self.undo();
            }
            ui.set_enabled(!self.redo.is_empty());
            if ui.small_button("↷").clicked {
                self.redo();
            }
            ui.set_enabled(true);
        });
        if go {
            let t = self.goto.trim().to_lowercase();
            let v = match t.strip_prefix("0x") {
                Some(h) => i64::from_str_radix(h, 16).ok(),
                None => t.parse::<i64>().ok(),
            };
            if let Some(v) = v {
                self.move_to(v as isize);
            }
        }
        if find {
            self.find_next();
        }
        let mode = if self.text_col { tr("hex_mode_text") } else { tr("hex_mode_hex") };
        let edit = if self.insert { tr("hex_mode_ins") } else { tr("hex_mode_ovr") };
        ui.label_dim(format!("{}  •  0x{:08X} ({})  •  {mode}, {edit}", sc_api::fmt_size(self.data.len() as u64), self.cursor, self.cursor));
        // Messages (paths) can be long: wrapped on their own line.
        if !self.msg.is_empty() {
            let m = self.msg.clone();
            ui.label_wrapped(&m);
        }

        // The byte grid takes the rest and the keyboard once clicked.
        let area = ui.available_rect();
        let id = ui.make_id(("hex_view", self.path.to_string_lossy().as_ref()));
        let resp = ui.interact(area, id, Sense::FOCUS);
        if resp.has_focus {
            // Tab switches columns here, not focus.
            ui.memory().keep_tab();
            let keys: Vec<KeyPress> = ui.input().keys.clone();
            for k in &keys {
                self.key(k);
            }
            let text = ui.input().text.clone();
            if !ui.input().mods.ctrl {
                self.typed(&text);
            }
        }
        let fs = sc_api::layout().font_size;
        let p = ui.painter().clone();
        let cw = p.text_width(&"0".repeat(100), fs, Family::Monospace) / 100.0;
        let lh = p.line_height(fs, Family::Monospace).ceil() + 2.0;
        // The widest row that fits: offset, per x "XX ", a gap, text. Nothing is cut.
        let fits = |n: usize| (13 + 4 * n) as f32 * cw + ui.style().scrollbar_width + 4.0 <= area.width();
        let per = [16, 8, 4, 2].into_iter().find(|&n| fits(n)).unwrap_or(1);
        self.per_row = per;
        let rows = (self.data.len() + usize::from(self.insert)).div_ceil(per).max(1);
        self.view_rows = (area.height() / lh) as usize;
        let mut sa = ScrollArea::vertical().id("hex_scroll").max_height(area.height());
        if std::mem::take(&mut self.scroll_to_cursor) {
            let top = (self.cursor / per) as f32 * lh;
            sa = sa.keep_visible(top, top + lh);
        }
        // Columns: offset (8) | per x "XX " with a gap in the middle | text (per).
        let x_hex = 10.0 * cw;
        let hex_x = |i: usize| x_hex + (i * 3 + usize::from(i >= per / 2)) as f32 * cw;
        let x_txt = hex_x(per) + 2.0 * cw;
        let focus = resp.has_focus;
        sa.show_rows(ui, lh, rows, |ui, range| {
            for row in range {
                let w = ui.available_width();
                let r = ui.allocate(vec2(w, lh));
                let p = ui.painter().clone();
                let y = r.top() + 1.0;
                p.text(pos(r.left(), y), &format!("{:08X}", row * per), fs, Family::Monospace, c.text_dim);
                let mut text = String::with_capacity(per);
                for k in 0..per {
                    let i = row * per + k;
                    let Some(&b) = self.data.get(i) else {
                        // Insert mode: the append position after the last byte.
                        if i == self.cursor && i == self.data.len() {
                            let hr = Rect::from_min_size(pos(r.left() + hex_x(k) - 1.0, r.top()), vec2(cw * 2.0 + 2.0, lh));
                            p.stroke(hr, 2.0, 1.0, if focus { c.accent } else { c.text_dim });
                        }
                        break;
                    };
                    let hx = r.left() + hex_x(k);
                    let tx = r.left() + x_txt + k as f32 * cw;
                    if i == self.cursor {
                        let hr = Rect::from_min_size(pos(hx - 1.0, r.top()), vec2(cw * 2.0 + 2.0, lh));
                        let trc = Rect::from_min_size(pos(tx, r.top()), vec2(cw, lh));
                        let (on, off) = if self.text_col { (trc, hr) } else { (hr, trc) };
                        p.rect(on, 2.0, if focus { c.accent } else { c.cursor_inactive });
                        p.stroke(off, 2.0, 1.0, c.text_dim);
                    }
                    let col = if i == self.cursor && focus {
                        c.cursor_text
                    } else if self.changed.contains(&i) {
                        c.marked
                    } else {
                        c.text
                    };
                    p.text(pos(hx, y), &format!("{b:02X}"), fs, Family::Monospace, col);
                    let ch = if (0x20..0x7F).contains(&b) { b as char } else { '.' };
                    if self.changed.contains(&i) || i == self.cursor {
                        p.text(pos(tx, y), &ch.to_string(), fs, Family::Monospace, col);
                    } else {
                        text.push(ch);
                        continue;
                    }
                    text.push(' ');
                }
                // Unchanged text cells in one string (cheaper than one shape per byte).
                p.text(pos(r.left() + x_txt, y), &text, fs, Family::Monospace, c.text_dim);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() {
        static H: sc_api::Host = sc_api::Host {
            tr: |k| k,
            palette: || unreachable!(),
            layout: || unreachable!(),
            fmt_size: |n| n.to_string(),
            notify: || {},
            request_repaint: || {},
            mapped_drives: Vec::new,
            config_file: |n| std::path::PathBuf::from(n),
            players: |_| Vec::new(),
        };
        sc_api::set_host(&H);
    }

    #[test]
    fn edit_find_and_save() {
        host();
        let f = std::env::temp_dir().join(format!("sc_hex_{}.bin", std::process::id()));
        std::fs::write(&f, b"MZ\x90\x00hello world").unwrap();
        let mut v = HexView::open(&f).unwrap();
        v.typed("4b");
        assert_eq!(v.data[0], 0x4B);
        assert_eq!(v.cursor, 1);
        v.find = "world".into();
        v.find_next();
        assert_eq!(v.cursor, 10);
        v.find = "90 00".into();
        v.find_next();
        assert_eq!(v.cursor, 2);
        v.text_col = true;
        v.typed("!");
        v.save();
        assert_eq!(&std::fs::read(&f).unwrap()[..3], b"KZ!");
        assert!(!v.dirty());
        // Insert, delete, undo, redo.
        v.insert = true;
        v.text_col = false;
        v.cursor = 0;
        v.typed("ab");
        assert_eq!(&v.data[..3], &[0xAB, b'K', b'Z']);
        v.cursor = 1;
        v.delete();
        assert_eq!(&v.data[..3], &[0xAB, b'Z', b'!']);
        v.undo();
        assert_eq!(&v.data[..3], &[0xAB, b'K', b'Z']);
        v.undo();
        v.undo();
        v.undo();
        assert_eq!(&v.data[..3], b"KZ!");
        v.redo();
        assert_eq!(v.data[0], 0x00);
        // Save as: a new file; an existing one asks first.
        let g = f.with_extension("copy");
        v.save_as = g.to_string_lossy().into_owned();
        v.save_as();
        assert_eq!(std::fs::read(&g).unwrap(), v.data);
        assert_eq!(v.path, g);
        v.save_as = f.to_string_lossy().into_owned();
        v.save_as();
        assert!(v.overwrite.is_some());
        v.save_as();
        assert_eq!(std::fs::read(&f).unwrap(), v.data);
        let _ = std::fs::remove_file(&f);
        let _ = std::fs::remove_file(&g);
    }
}

/// Picture of the editor: `HEX_PNG=<file> cargo test -p ext_hex picture -- --ignored`.
#[cfg(test)]
#[test]
#[ignore]
fn picture() {
    use guirust::geom::Color;
    fn pal() -> sc_api::Palette {
        let g = Color::rgb(128, 128, 128);
        sc_api::Palette { dark: true, bg: Color::BLACK, panel: Color::BLACK, panel_active: Color::BLACK, row_alt: g, hover: g, accent: g, cursor_text: Color::WHITE, cursor_inactive: g, text: Color::WHITE, text_dim: g, dir: g, marked: g, error: g, warn: g, button: g }
    }
    fn lay() -> sc_api::Layout {
        sc_api::Layout { font_size: 12.0, row_height: 20.0, icon_size: 16.0, padding: 1.0, gap: 1.0, radius: 2.0, col_ext: 1.0, col_size: 1.0, col_date: 1.0, col_attr: 1.0, button_height: 24.0, toolbar_height: 44.0, dir_brackets: true, size_bytes: true, crumb_arrow: 0.0, radius_button: 4.0, radius_tab: 4.0, radius_cursor: 4.0, cursor_border: 0.0, bar_pad: 4.0, chip_pad_x: 8.0, chip_gap: 3.0, icon_gap: 6.0, cell_pad_x: 6.0, toolbar_pad_x: 7.0, toolbar_pad_y: 5.0, toolbar_gap: 2.0, toolbar_min_w: 52.0, cmdline_gap: 1.0, fkey_gap: 1.0, bottom_margin: 1.0, scrollbar_size: 10.0, popup_center: true }
    }
    static H: sc_api::Host = sc_api::Host { tr: |k| k, palette: pal, layout: lay, fmt_size: |n| n.to_string(), notify: || {}, request_repaint: || {}, mapped_drives: Vec::new, config_file: |n| std::path::PathBuf::from(n), players: |_| Vec::new() };
    sc_api::set_host(&H);
    let Some(out) = std::env::var_os("HEX_PNG") else { return };
    let f = std::env::temp_dir().join("sc_hex_pic.bin");
    std::fs::write(&f, b"MZ\x90\x00........is program cannot be run in DOS mode").unwrap();
    struct A(HexView);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }
    let mut h = guirust::testing::Harness::new(A(HexView::open(&f).unwrap()), (420.0, 160.0));
    h.step();
    h.save_png(std::path::Path::new(&out));
}

#[test]
#[ignore]
fn pictures() {
    let Some(dir) = std::env::var_os("SC_PICS") else { return };
    let dir = std::path::PathBuf::from(dir);
    sc_net::testing::host();
    let f = dir.join("hex_sample.bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&f, (0..=255u8).cycle().take(3000).collect::<Vec<_>>()).unwrap();
    for w in [360.0, 640.0] {
        let mut v = HexView::open(&f).unwrap();
        v.msg = "C:\\Users\\Valaki\\Nagyon\\Hosszu\\Utvonal\\amiben\\nincs\\szokoz\\sehol\\file.bin: access denied (os error 5)".into();
        v.save_as = "C:\\Users\\Valaki\\Nagyon\\Hosszu\\Utvonal\\uj_nev.bin".into();
        sc_net::testing::shoot(&dir, &format!("hex_{w}"), (w, 600.0), &mut |ui| v.ui(ui));
    }
}
