//! Ctrl+M: Multi-Rename tool. Name/extension masks with placeholders, search
//! and replace (optionally a regular expression), case change and a counter.
//! The preview is rebuilt only when an input changes; sizes and dates are read once.
//! The window stays open after renaming, so the last run can be undone.

use sc_base::time::Local;
use crate::i18n::{tr, trf};
use crate::{presets, theme, util};
use guirust::geom::{pos, vec2, Rect};
use guirust::ui::{Id, RichText, ScrollArea, TextEdit, Ui, Window};
use guirust::keyboard::{Key, NamedKey};
use sc_api::look;
use std::path::{Path, PathBuf};

pub enum Out {
    None,
    Close,
    /// Files were renamed: the panels reload.
    Renamed,
}

struct Row {
    path: PathBuf,
    is_dir: bool,
    size: String,
    date: String,
    mtime: Local,
}

impl Row {
    fn new(path: PathBuf) -> Row {
        let md = std::fs::metadata(&path).ok();
        let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
        let t = md.as_ref().and_then(|m| m.modified().ok());
        Row {
            size: if is_dir { tr("dir").to_string() } else { md.map_or_else(String::new, |m| util::fmt_size(m.len())) },
            date: util::fmt_date(t, &theme::date_format()),
            mtime: t.map(Local::at).unwrap_or_default(),
            path,
            is_dir,
        }
    }
}

/// Everything a saved setting holds (`config/multirename.ini`, one [section] each).
#[derive(Clone, Default, PartialEq)]
struct Masks {
    name: String,
    ext: String,
    search: String,
    replace: String,
    regex: bool,
    /// 0 unchanged, 1 lower, 2 upper, 3 first letter upper.
    case: usize,
    start: String,
    step: String,
    digits: String,
}

impl Masks {
    fn initial() -> Masks {
        Masks { name: "[N]".into(), ext: "[E]".into(), start: "1".into(), step: "1".into(), digits: "1".into(), ..Default::default() }
    }

    fn key(&self) -> String {
        format!("{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}", self.name, self.ext, self.search, self.replace, self.regex, self.case, self.start, self.step, self.digits)
    }
}

fn presets_file() -> PathBuf {
    util::config_file("multirename.ini")
}

fn load_presets() -> Vec<(String, Masks)> {
    let text = std::fs::read_to_string(presets_file()).unwrap_or_default();
    let mut v: Vec<(String, Masks)> = Vec::new();
    for line in text.lines() {
        if let Some(n) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            v.push((n.to_string(), Masks::initial()));
            continue;
        }
        let (Some((_, m)), Some((k, val))) = (v.last_mut(), line.split_once('=')) else { continue };
        let val = val.to_string();
        match k {
            "name" => m.name = val,
            "ext" => m.ext = val,
            "search" => m.search = val,
            "replace" => m.replace = val,
            "regex" => m.regex = val == "1",
            "case" => m.case = val.parse().unwrap_or(0).min(3),
            "start" => m.start = val,
            "step" => m.step = val,
            "digits" => m.digits = val,
            _ => {}
        }
    }
    v
}

fn save_presets(v: &[(String, Masks)]) {
    let mut s = String::new();
    for (n, m) in v {
        s += &format!("[{n}]\nname={}\next={}\nsearch={}\nreplace={}\nregex={}\ncase={}\nstart={}\nstep={}\ndigits={}\n", m.name, m.ext, m.search, m.replace, u8::from(m.regex), m.case, m.start, m.step, m.digits);
    }
    let _ = std::fs::write(presets_file(), s);
}

pub struct MultiRename {
    rows: Vec<Row>,
    /// Files from several folders (a search result): the location column shows.
    several_dirs: bool,
    m: Masks,
    preview: Vec<Result<String, String>>,
    key: String,
    first: bool,
    /// The last run as (new path, old path), for Undo.
    undo: Vec<(PathBuf, PathBuf)>,
    /// Folders the last run made.
    made: Vec<PathBuf>,
    /// The new names as a text, one in a line, in place of the masks.
    text: Option<String>,
    picked: std::sync::Arc<std::sync::Mutex<Option<PathBuf>>>,
    status: Option<Result<String, String>>,
    presets: Vec<(String, Masks)>,
    preset_name: String,
    /// A placeholder button was pressed: the name mask gets the focus back.
    refocus: bool,
}

/// Placeholder range "[N2-5]" / "[N3]" / "[N]" over the chars of `s` (1-based, inclusive).
fn range(s: &str, spec: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if spec.is_empty() {
        return s.to_string();
    }
    let (a, b) = match spec.split_once('-') {
        Some((a, "")) => (a.parse().unwrap_or(1), chars.len()),
        Some((a, b)) => (a.parse().unwrap_or(1), b.parse().unwrap_or(chars.len())),
        None => {
            let a = spec.parse().unwrap_or(1);
            (a, a)
        }
    };
    let (a, b) = (a.max(1) - 1, b.min(chars.len()));
    if a >= b {
        return String::new();
    }
    chars[a..b].iter().collect()
}

/// Expands a mask for one file.
fn expand(mask: &str, stem: &str, ext: &str, counter: &str, parent: &str, date: &Local) -> String {
    let mut out = String::new();
    let mut rest = mask;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find(']') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let tag = &rest[i + 1..i + j];
        let (k, spec) = tag.split_at(tag.chars().next().map_or(0, char::len_utf8));
        let v = match k {
            "N" => range(stem, spec),
            "E" => range(ext, spec),
            "C" if spec.is_empty() => counter.to_string(),
            "P" if spec.is_empty() => parent.to_string(),
            // [YMD] date, [hms] time of the file's modification.
            "Y" if spec == "MD" => date.format("%Y%m%d"),
            "h" if spec == "ms" => date.format("%H%M%S"),
            _ => format!("[{tag}]"),
        };
        out.push_str(&v);
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out
}

fn split_name(p: &Path, is_dir: bool) -> (String, String) {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if is_dir {
        return (name, String::new());
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i + 1..].to_string()),
        _ => (name, String::new()),
    }
}

/// Renames `plan` (from, to); in two steps when a target is another source (a→b, b→a).
/// Returns the folders made for it.
fn execute(plan: &[(PathBuf, PathBuf)]) -> Result<Vec<PathBuf>, String> {
    let olds: Vec<&PathBuf> = plan.iter().map(|(a, _)| a).collect();
    let same = |a: &Path, b: &Path| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
    for (i, (_, to)) in plan.iter().enumerate() {
        if plan[..i].iter().any(|(_, t)| same(t, to)) || (to.exists() && !olds.iter().any(|o| same(o, to))) {
            return Err(trf("err_exists", &[&to.to_string_lossy()]));
        }
    }
    let mut made = Vec::new();
    for dir in plan.iter().filter_map(|(_, to)| to.parent()) {
        let missing: Vec<&Path> = dir.ancestors().take_while(|d| !d.exists()).collect();
        for d in missing.into_iter().rev() {
            std::fs::create_dir(d).map_err(|e| format!("{}: {e}", d.display()))?;
            made.push(d.to_path_buf());
        }
    }
    let chained = plan.iter().any(|(_, to)| olds.iter().any(|o| same(o, to)));
    let tmp: Vec<PathBuf> = if chained {
        plan.iter()
            .enumerate()
            .map(|(i, (from, _))| {
                let t = from.with_file_name(format!(".sc_rename_{}_{i}", std::process::id()));
                std::fs::rename(from, &t).map(|_| t).map_err(|e| format!("{}: {e}", from.display()))
            })
            .collect::<Result<_, _>>()?
    } else {
        plan.iter().map(|(f, _)| f.clone()).collect()
    };
    for (src, (_, to)) in tmp.iter().zip(plan) {
        std::fs::rename(src, to).map_err(|e| format!("{}: {e}", src.display()))?;
    }
    crate::comments::renamed(plan);
    Ok(made)
}

/// `full` with the separators of this system, if every part of it can be a name.
fn checked(full: &str) -> Result<String, String> {
    let parts: Vec<&str> = full.split(['/', '\\']).collect();
    let bad = |p: &&str| p.trim().is_empty() || matches!(*p, "." | "..") || p.contains([':', '*', '?', '"', '<', '>', '|']);
    if parts.iter().any(bad) { Err(tr("bad_name").to_string()) } else { Ok(parts.join(std::path::MAIN_SEPARATOR_STR)) }
}

fn several_dirs(rows: &[Row]) -> bool {
    rows.windows(2).any(|w| w[0].path.parent() != w[1].path.parent())
}

// Where the buttons were drawn, for the scripted interaction tests.
#[cfg(test)]
thread_local!(static HITS: std::cell::RefCell<Vec<(String, Rect)>> = const { std::cell::RefCell::new(Vec::new()) });

fn hit(_id: &str, _r: Rect) {
    #[cfg(test)]
    HITS.with(|h| h.borrow_mut().push((_id.to_string(), _r)));
}

const LABEL_W: f32 = 120.0;

/// Placeholders the buttons add to the name mask.
const PLACEHOLDERS: [&str; 7] = ["[N]", "[N1-3]", "[E]", "[C]", "[P]", "[YMD]", "[hms]"];

impl MultiRename {
    pub fn new(files: Vec<PathBuf>) -> Self {
        let rows: Vec<Row> = files.into_iter().map(Row::new).collect();
        let mut m = MultiRename {
            several_dirs: several_dirs(&rows),
            rows,
            m: Masks::initial(),
            preview: Vec::new(),
            key: String::new(),
            first: true,
            undo: Vec::new(),
            made: Vec::new(),
            text: None,
            picked: Default::default(),
            status: None,
            presets: load_presets(),
            preset_name: String::new(),
            refocus: false,
        };
        m.update();
        m
    }

    /// Rebuilds the preview when an input changed.
    fn update(&mut self) {
        let key = self.text.as_ref().map_or_else(|| self.m.key(), |t| format!("\u{2}{t}"));
        if key == self.key {
            return;
        }
        self.key = key;
        if let Some(t) = &self.text {
            let names: Vec<&str> = t.trim_end().lines().map(str::trim_end).collect();
            self.preview = if names.len() == self.rows.len() {
                names.into_iter().map(checked).collect()
            } else {
                let e = trf("mr_lines", &[&names.len().to_string(), &self.rows.len().to_string()]);
                self.rows.iter().map(|_| Err(e.clone())).collect()
            };
            return;
        }
        let m = &self.m;
        let start: i64 = m.start.trim().parse().unwrap_or(1);
        let step: i64 = m.step.trim().parse().unwrap_or(1);
        let digits: usize = m.digits.trim().parse().unwrap_or(1).clamp(1, 10);
        let re = if m.regex && !m.search.is_empty() { Some(sc_base::regex::Regex::new(&m.search)) } else { None };
        self.preview = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let (stem, ext) = split_name(&r.path, r.is_dir);
                let counter = format!("{:0digits$}", start + step * i as i64);
                let parent = r.path.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let n = expand(&m.name, &stem, &ext, &counter, &parent, &r.mtime);
                let e = expand(&m.ext, &stem, &ext, &counter, &parent, &r.mtime);
                let mut full = if e.is_empty() { n } else { format!("{n}.{e}") };
                match &re {
                    Some(Ok(re)) => full = re.replace_all(&full, m.replace.as_str()).into_owned(),
                    Some(Err(_)) => return Err(tr("bad_regex").to_string()),
                    // `a|b` with `x|y`: each with its own.
                    None => {
                        let mut to = m.replace.split('|');
                        for s in m.search.split('|') {
                            let r = to.next().unwrap_or("");
                            if !s.is_empty() {
                                full = full.replace(s, r);
                            }
                        }
                    }
                }
                full = match m.case {
                    1 => full.to_lowercase(),
                    2 => full.to_uppercase(),
                    3 => {
                        let mut c = full.chars();
                        c.next().map(|f| f.to_uppercase().chain(c.flat_map(char::to_lowercase)).collect()).unwrap_or_default()
                    }
                    _ => full,
                };
                checked(&full)
            })
            .collect();
    }

    /// The rows point at `paths` now (after a rename or an undo).
    fn moved(&mut self, map: &[(PathBuf, PathBuf)]) {
        for r in &mut self.rows {
            if let Some((_, to)) = map.iter().find(|(from, _)| *from == r.path) {
                r.path = to.clone();
            }
        }
        self.several_dirs = several_dirs(&self.rows);
        self.key.clear();
        self.update();
    }

    fn apply(&mut self) -> Result<usize, String> {
        let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (r, n) in self.rows.iter().zip(&self.preview) {
            let n = n.as_ref().map_err(|e| format!("{}: {e}", r.path.display()))?;
            let to = r.path.with_file_name(n);
            if to != r.path {
                plan.push((r.path.clone(), to));
            }
        }
        self.made = execute(&plan)?;
        self.undo = plan.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
        self.moved(&plan);
        Ok(plan.len())
    }

    fn revert(&mut self) -> Result<usize, String> {
        let plan = std::mem::take(&mut self.undo);
        execute(&plan)?;
        // Only where nothing else came into them.
        for d in std::mem::take(&mut self.made).iter().rev() {
            let _ = std::fs::remove_dir(d);
        }
        self.moved(&plan);
        Ok(plan.len())
    }

    /// The names of a text file, one in a line.
    fn read_names(&mut self, file: &Path) {
        match std::fs::read(file) {
            Ok(b) => self.text = Some(String::from_utf8(b).unwrap_or_else(|e| util::from_ansi(e.as_bytes())).trim_start_matches('\u{feff}').replace("\r\n", "\n")),
            Err(e) => self.status = Some(Err(format!("{}: {e}", file.display()))),
        }
    }

    pub fn ui(&mut self, ui: &mut Ui) -> Out {
        #[cfg(test)]
        HITS.with(|h| h.borrow_mut().clear());
        let picked = self.picked.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(f) = picked {
            self.read_names(&f);
        }
        let first = std::mem::take(&mut self.first);
        let refocus = std::mem::take(&mut self.refocus);
        let c = theme::p();
        let mut out = Out::None;
        let mut open = true;
        let (mut run, mut undo) = (false, false);
        look::dialog(ui, Window::new(tr("mr_title")).id("mr_window").detached(crate::detached()).open(&mut open).width(820.0), |ui| {
            ui.set_enabled(self.text.is_none());
            let m = &mut self.m;
            let (saved, preset_name, refocus_next) = (&mut self.presets, &mut self.preset_name, &mut self.refocus);
            let field = |ui: &mut Ui, s: &mut String, salt: &str| {
                let w = ui.available_width();
                // Stable ids: a form row's own id follows its position.
                let hint = match salt {
                    "mr_search" => "a|b",
                    "mr_replace" => "x|y",
                    _ => "",
                };
                TextEdit::new(s).id(Id::new(salt)).hint(hint).width(w).show(ui)
            };
            look::sections(ui, &[tr("name"), tr("mr_group_replace")], |ui, i| {
                if i == 0 {
                    ui.form_row(tr("mr_name"), LABEL_W, |ui| {
                        field(ui, &mut m.name, "mr_name");
                        if first || refocus {
                            ui.memory().request_focus(Id::new("mr_name"));
                        }
                        // One line in the usual window.
                        let padding = std::mem::replace(&mut ui.style_mut().padding.x, 3.0);
                        ui.horizontal(|ui| {
                            for ph in PLACEHOLDERS {
                                let b = ui.small_button(ph);
                                hit(ph, b.rect);
                                if b.clicked {
                                    m.name.push_str(ph);
                                    *refocus_next = true;
                                }
                            }
                        });
                        ui.style_mut().padding.x = padding;
                    });
                    ui.form_row(tr("mr_ext"), LABEL_W, |ui| field(ui, &mut m.ext, "mr_ext"));
                    ui.form_row(tr("mr_case"), LABEL_W, |ui| {
                        let names = [tr("mr_case_keep"), tr("mr_case_lower"), tr("mr_case_upper"), tr("mr_case_first")];
                        let w = ui.available_width();
                        ui.combo_box("mr_case_combo", names[m.case], w, |ui| {
                            for (i, n) in names.iter().enumerate() {
                                ui.selectable_value(&mut m.case, i, *n);
                            }
                        });
                    });
                } else {
                    ui.form_row(tr("mr_search"), LABEL_W, |ui| field(ui, &mut m.search, "mr_search"));
                    ui.form_row(tr("mr_replace"), LABEL_W, |ui| field(ui, &mut m.replace, "mr_replace"));
                    ui.form_row("", LABEL_W, |ui| ui.checkbox(&mut m.regex, tr("mr_regex")));
                    ui.form_row(tr("mr_counter"), LABEL_W, |ui| {
                        ui.horizontal(|ui| {
                            TextEdit::new(&mut m.start).id(Id::new("mr_start")).width(56.0).show(ui);
                            ui.label_dim(tr("mr_step"));
                            TextEdit::new(&mut m.step).id(Id::new("mr_step")).width(44.0).show(ui);
                            ui.label_dim(tr("mr_digits"));
                            TextEdit::new(&mut m.digits).id(Id::new("mr_digits")).width(36.0).show(ui);
                        });
                    });
                }
            });
            ui.set_enabled(true);
            let (rows, preview, text) = (&self.rows, &self.preview, &mut self.text);
            look::heading(ui, tr("preview"), |ui| {
                // The heading has the colour a pressed button usually takes.
                let lit = ui.style().surface[3];
                let pressed = std::mem::replace(&mut ui.style_mut().active_bg, lit);
                let b = ui.toggle_button(text.is_some(), tr("mr_as_text"));
                ui.style_mut().active_bg = pressed;
                hit("text", b.rect);
                if b.clicked {
                    *text = match text.take() {
                        Some(_) => None,
                        None => Some(rows.iter().zip(preview).map(|(r, n)| n.clone().unwrap_or_else(|_| r.path.file_name().unwrap_or_default().to_string_lossy().into_owned())).collect::<Vec<_>>().join("\n")),
                    };
                }
                if sc_base::pick::available() && ui.button(tr("mr_load")).clicked {
                    sc_base::pick::file(rows[0].path.parent().unwrap_or(Path::new("")), self.picked.clone(), crate::plugin::request_repaint);
                }
                if text.is_some() {
                    return;
                }
                match presets::ui(ui, "mr", tr("mr_presets"), saved, preset_name, m) {
                    presets::Act::Load(masks) => *m = masks,
                    presets::Act::Changed => save_presets(saved),
                    presets::Act::None => {}
                }
            });
            self.update();
            let spacing = ui.style().spacing.y;
            let list_h = theme::l().row_height + 320.0;
            look::card_m(ui, 0.0, |ui| {
                if let Some(t) = &mut self.text {
                    guirust::ui::TextArea::new(t).id(Id::new("mr_text")).line_numbers(true).height(list_h).show(ui);
                    return;
                }
                ui.style_mut().spacing.y = 0.0;
                let row = theme::l().row_height;
                // Column edges as fractions of the row: old, new, size, date (, location).
                let cols: &[f32] = if self.several_dirs { &[0.0, 0.24, 0.48, 0.58, 0.76, 1.0] } else { &[0.0, 0.32, 0.64, 0.76, 1.0] };
                let cell = |r: Rect, i: usize| {
                    let (x, w) = (r.left() + look::INSET, r.width() - look::INSET);
                    Rect::from_min_max(pos(x + w * cols[i], r.top()), pos(x + w * cols[i + 1] - 12.0, r.bottom()))
                };
                {
                    let w = ui.available_width();
                    let r = ui.allocate(vec2(w, row));
                    let mut heads = vec![tr("mr_old"), tr("mr_new"), tr("size"), tr("modified")];
                    if self.several_dirs {
                        heads.push(tr("mr_location"));
                    }
                    for (i, h) in heads.iter().enumerate() {
                        let cr = cell(r, i);
                        let p = ui.painter().with_clip(cr);
                        if i == 2 {
                            crate::gfx::text_right(&p, cr.right(), r.center().y, h, c.text_dim);
                        } else {
                            crate::gfx::text_left(&p, cr.left(), r.center().y, h, c.text_dim);
                        }
                    }
                }
                let (rows, preview, several) = (&self.rows, &self.preview, self.several_dirs);
                // One allocation per row: a row taller than `row` breaks the virtual list.
                ScrollArea::vertical().id("mr_list").max_height(320.0).show_rows(ui, row, rows.len(), |ui, range| {
                    for i in range {
                        let w = ui.available_width();
                        let r = ui.allocate(vec2(w, row));
                        let y = r.center().y;
                        let rw = &rows[i];
                        let old = rw.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let (txt, col) = match &preview[i] {
                            Ok(n) if *n == old => (n.clone(), c.text_dim),
                            Ok(n) => (n.clone(), c.text),
                            Err(e) => (e.clone(), c.text),
                        };
                        let text = |i: usize, s: &str, col| {
                            let cr = cell(r, i);
                            crate::gfx::text_left(&ui.painter().with_clip(cr), cr.left(), y, s, col);
                        };
                        text(0, &old, c.text_dim);
                        text(1, &txt, col);
                        let cr = cell(r, 2);
                        crate::gfx::text_right(&ui.painter().with_clip(cr), cr.right(), y, &rw.size, c.text_dim);
                        text(3, &rw.date, c.text_dim);
                        if several {
                            text(4, &rw.path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), c.text_dim);
                        }
                    }
                });
            });
            ui.style_mut().spacing.y = spacing;
            look::footer(ui, |ui| {
                let ok = self.preview.iter().all(|p| p.is_ok());
                let b = look::main_button(ui, tr("mr_start_btn"), ok);
                hit("start", b.rect);
                run = b.clicked;
                if ui.button(tr("close")).clicked {
                    out = Out::Close;
                }
                ui.set_enabled(!self.undo.is_empty());
                let b = ui.button(tr("undo"));
                hit("undo", b.rect);
                undo = b.clicked;
                ui.set_enabled(true);
                let status = match (self.preview.iter().find_map(|p| p.as_ref().err()), &self.status) {
                    (Some(e), _) => Some((e.as_str(), c.text)),
                    (None, Some(Err(e))) => Some((e.as_str(), c.text)),
                    (None, Some(Ok(s))) => Some((s.as_str(), c.text_dim)),
                    _ => None,
                };
                if let Some((s, col)) = status {
                    ui.label(RichText::new(s).color(col));
                }
            });
        });
        if run || undo {
            let res = if run { self.apply() } else { self.revert() };
            let key = if run { "mr_done" } else { "mr_undone" };
            self.status = Some(res.map(|n| trf(key, &[&n.to_string()])));
            out = Out::Renamed;
        }
        if !open || (!first && ui.input().key_pressed(&Key::Named(NamedKey::Escape))) {
            out = Out::Close;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks() {
        let d = Local::default();
        assert_eq!(expand("[N]_[C]", "photo", "jpg", "07", "x", &d), "photo_07");
        assert_eq!(expand("[N1-3][E]", "photo", "jpg", "1", "x", &d), "phojpg");
        assert_eq!(expand("[N2]-[P]", "photo", "jpg", "1", "dir", &d), "h-dir");
        assert_eq!(expand("[N3-]", "photo", "", "1", "", &d), "oto");
    }

    /// Ctrl+M, typing into the name mask, a placeholder button, Rename, then Undo:
    /// all by pointer and keys, checked on disk.
    #[test]
    fn rename_and_undo_by_clicks() {
        use guirust::input::Mods;
        let dir = std::env::temp_dir().join(format!("sc_mr_ui_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.txt"), "1").unwrap();
        std::fs::write(dir.join("two.txt"), "2").unwrap();
        crate::INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(crate::App::new(), (1280.0, 820.0));
        h.step();
        let act = h.app.active;
        h.app.panels[act].load(&dir, None).unwrap();
        h.app.panels[act].mark_all(true);
        h.key(Key::Character("m".into()), Mods { ctrl: true, ..Default::default() });
        h.step();
        h.step();
        assert!(h.app.mrename.is_some(), "Ctrl+M opens the tool");
        let at = |id: &str| HITS.with(|v| v.borrow().iter().find(|(k, _)| k == id).map(|(_, r)| r.center())).unwrap_or_else(|| panic!("{id} not drawn"));
        // The name mask has the focus: select all, type, then append [C] by its button.
        h.key(Key::Character("a".into()), Mods { ctrl: true, ..Default::default() });
        h.type_text("doc_");
        h.step();
        h.click(at("[C]"));
        h.step();
        h.step();
        assert_eq!(h.app.mrename.as_ref().unwrap().m.name, "doc_[C]");
        h.click(at("start"));
        h.step();
        let mut got: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        got.sort();
        assert_eq!(got, ["doc_1.txt", "doc_2.txt"], "renamed by the Rename button");
        assert!(h.app.mrename.is_some(), "the window stays open for Undo");
        h.step();
        h.click(at("undo"));
        h.step();
        let mut got: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        got.sort();
        assert_eq!(got, ["one.txt", "two.txt"], "Undo restores the names");
        h.app.mrename = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The names as a text, a folder out of a name, several replacements.
    #[test]
    fn names_as_text_and_folders() {
        let dir = std::env::temp_dir().join(format!("sc_mr_text_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["red fox.txt", "red owl.txt"] {
            std::fs::write(dir.join(n), n).unwrap();
        }
        crate::INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(crate::App::new(), (1280.0, 820.0));
        h.app.mrename = Some(MultiRename::new(vec![dir.join("red fox.txt"), dir.join("red owl.txt")]));
        h.step();
        h.step();
        let at = |id: &str| HITS.with(|v| v.borrow().iter().find(|(k, _)| k == id).map(|(_, r)| r.center())).unwrap_or_else(|| panic!("{id} not drawn"));
        h.app.mrename.as_mut().unwrap().m.search = "red|fox|owl".into();
        h.app.mrename.as_mut().unwrap().m.replace = "blue|cat".into();
        h.step();
        h.click(at("text"));
        h.step();
        h.step();
        let names = |h: &guirust::testing::Harness<crate::App>| h.app.mrename.as_ref().unwrap().text.clone().unwrap();
        assert_eq!(names(&h), "blue cat.txt\nblue .txt", "with what the masks made");
        if let Some(d) = std::env::var_os("SC_PICTURES") {
            h.save_png(&Path::new(&d).join("rename-text.png"));
        }
        let m = h.app.mrename.as_mut().unwrap();
        m.text = Some("a/one.txt\n".into());
        m.update();
        assert!(m.preview.iter().all(Result::is_err), "a line for every file");
        std::fs::write(dir.join("names"), b"\xef\xbb\xbfa/b/one.txt\r\ntwo.txt\r\n").unwrap();
        m.read_names(&dir.join("names"));
        h.step();
        h.step();
        h.click(at("start"));
        h.step();
        assert_eq!(std::fs::read_to_string(dir.join("a/b/one.txt")).unwrap(), "red fox.txt");
        assert!(dir.join("two.txt").is_file());
        h.step();
        h.click(at("undo"));
        h.step();
        assert!(dir.join("red fox.txt").is_file() && dir.join("red owl.txt").is_file() && !dir.join("a").exists());
        for bad in ["a//b", "../x", "a\\", "x:y", ""] {
            assert!(checked(bad).is_err(), "{bad}");
        }
        h.app.mrename = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_names() {
        let dir = std::env::temp_dir().join(format!("sc_mr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        let mut m = MultiRename::new(vec![dir.join("a.txt"), dir.join("b.txt")]);
        m.m.search = "^(a|b)".into();
        m.m.regex = true;
        m.m.replace = "x$1".into();
        m.update();
        assert_eq!(m.apply(), Ok(2));
        assert_eq!(std::fs::read_to_string(dir.join("xa.txt")).unwrap(), "a");
        // Two more runs; Undo reverts only the last.
        m.m = Masks::initial();
        m.m.search = "^x(a|b)".into();
        m.m.regex = true;
        m.m.replace = "SWAP$1".into();
        m.update();
        assert_eq!(m.apply(), Ok(2));
        m.m.search = "^SWAPa".into();
        m.m.replace = "SWAPtmp".into();
        m.update();
        assert_eq!(m.apply(), Ok(1));
        // Undo goes back exactly one run.
        assert_eq!(m.revert(), Ok(1));
        assert!(dir.join("SWAPa.txt").is_file() && !dir.join("SWAPtmp.txt").exists());
        assert!(m.undo.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
