//! Preferences → "Filter & rules": copy rule sets (overwrite grid, per-extension
//! grids, ignore list). Returns true when something changed (the caller saves).

use crate::copy::{DateKind, Do, ExtRule, Grid, Ignore, RuleBook, RuleSet, Tuning, Verify};
use crate::i18n::tr;
use sc_api::look;
use guirust::geom::{pos, vec2};
use guirust::text::Family;
use guirust::ui::{TextEdit, Ui};

fn do_label(d: Do) -> &'static str {
    match d {
        Do::Ask => tr("rule_ask"),
        Do::Overwrite => tr("overwrite"),
        Do::Skip => tr("skip"),
        Do::Rename => tr("rename_new"),
    }
}

fn date_label(d: DateKind) -> &'static str {
    match d {
        DateKind::Modified => tr("date_modified"),
        DateKind::Created => tr("date_created"),
        DateKind::Accessed => tr("date_accessed"),
    }
}

/// Rule set picker, for the F5/F6 dialog.
pub fn set_combo(ui: &mut Ui, book: &mut RuleBook, width: f32) -> bool {
    let mut changed = false;
    let name = book.current().name.clone();
    ui.combo_box("rule_set_pick", &name, width, |ui| {
        for i in 0..book.sets.len() {
            let n = book.sets[i].name.clone();
            changed |= ui.selectable_value(&mut book.current, i, n.as_str()).changed;
        }
    });
    changed
}

/// Label column of the settings rows; the grid's row labels use the same one.
const LABEL_W: f32 = 230.0;
const ANSWERS: [Do; 4] = [Do::Ask, Do::Overwrite, Do::Skip, Do::Rename];

/// Widths of the label column and of the three others of a grid in `room`: the labels
/// line up with the settings rows while the answers have room, then they give way.
fn widths(ui: &Ui, room: f32, rows: &[&str], cols: &[&str], answers: &[&str]) -> (f32, f32) {
    let (sp, pad) = (ui.style().spacing.x, ui.style().padding.x);
    let w = |s: &&str| crate::gfx::width(ui.painter(), s).ceil();
    let cell = cols.iter().map(|s| w(s) + ui.style().input_padding.x).fold(look::combo_width(ui, answers, 92.0), f32::max);
    let least = rows.iter().map(w).fold(60.0, f32::max) + pad;
    let cell = cell.min((room - least) / 3.0 - sp).max(40.0);
    ((LABEL_W + pad - sp).min(room - 3.0 * (cell + sp)).max(60.0), cell)
}

/// A grid cell as wide as the settings label column, so the controls right of it
/// line up with the controls of the rows above and below.
fn side(ui: &mut Ui, text: &str, w: f32) {
    let h = ui.style().row_height;
    let r = ui.allocate(guirust::geom::vec2(w, h));
    crate::gfx::text_left(ui.painter(), r.left() + ui.style().padding.x, r.center().y, text, crate::theme::p().text);
}

/// A text of a grid cell, in line with those of the combo boxes.
fn cell_text(ui: &mut Ui, text: &str, w: f32) {
    let h = ui.style().row_height;
    let r = ui.allocate(guirust::geom::vec2(w, h));
    crate::gfx::text_left(ui.painter(), r.left() + ui.style().input_padding.x, r.center().y, text, crate::theme::p().text_dim);
}

fn grid_ui(ui: &mut Ui, salt: &str, g: &mut Grid) -> bool {
    let mut changed = false;
    ui.form_row(tr("rule_date"), LABEL_W, |ui| {
        ui.combo_box(&format!("{salt}_date"), date_label(g.date), ui.available_width(), |ui| {
            for d in [DateKind::Modified, DateKind::Created, DateKind::Accessed] {
                changed |= ui.selectable_value(&mut g.date, d, date_label(d)).changed;
            }
        });
    });
    let cols = [tr("larger"), tr("smaller"), tr("same_size")];
    let rows = [tr("newer"), tr("older"), tr("same_date")];
    let room = ui.available_width() - ui.style().padding.x;
    let gap = look::control_gap(ui);
    let spacing = std::mem::replace(&mut ui.style_mut().spacing.x, gap);
    let (side_w, cell_w) = widths(ui, room, &rows, &[cols[0], cols[1], cols[2], tr("rule_compare")], &ANSWERS.map(do_label));
    ui.grid(&format!("{salt}_grid"), |ui| {
        side(ui, "", side_w);
        for c in cols {
            cell_text(ui, c, cell_w);
        }
        ui.end_row();
        for (r, row) in rows.iter().enumerate() {
            side(ui, row, side_w);
            for (c, cell) in g.cells[r].iter_mut().enumerate() {
                if r == 2 && c == 2 {
                    // Same date and size: content is compared; equal files are skipped.
                    cell_text(ui, tr("rule_compare"), cell_w);
                    continue;
                }
                let id = format!("{salt}_{r}_{c}");
                ui.combo_box(&id, do_label(*cell), cell_w, |ui| {
                    for d in ANSWERS {
                        changed |= ui.selectable_value(cell, d, do_label(d)).changed;
                    }
                });
            }
            ui.end_row();
        }
    });
    ui.style_mut().spacing.x = spacing;
    changed
}

pub fn rules_ui(ui: &mut Ui, book: &mut RuleBook) -> bool {
    let mut changed = false;
    look::card(ui, |ui| {
        ui.form_row(tr("rule_set"), LABEL_W, |ui| {
            let w = ui.available_width().min(320.0);
            changed |= set_combo(ui, book, w);
            ui.horizontal(|ui| {
                if ui.button(tr("rule_new")).clicked {
                    book.sets.push(RuleSet::new(&format!("{} {}", tr("rule_set"), book.sets.len() + 1)));
                    book.current = book.sets.len() - 1;
                    changed = true;
                }
                if ui.button(tr("rule_copy")).clicked {
                    let mut s = book.current().clone();
                    s.name = format!("{} (2)", s.name);
                    book.sets.push(s);
                    book.current = book.sets.len() - 1;
                    changed = true;
                }
                if book.sets.len() > 1 && ui.button(tr("delete")).clicked {
                    book.sets.remove(book.current);
                    book.current = 0;
                    changed = true;
                }
            });
        });
        let cur = book.current.min(book.sets.len() - 1);
        let set = &mut book.sets[cur];
        ui.form_row(tr("name"), LABEL_W, |ui| {
            changed |= TextEdit::new(&mut set.name).id(ui.make_id("rule_name")).width(ui.available_width()).show(ui).lost_focus;
        });
    });
    let cur = book.current.min(book.sets.len() - 1);
    let set = &mut book.sets[cur];
    changed |= overwrite_ui(ui, "general", set);
    look::section(ui, tr("rule_ignore"), |ui| {
        let mut remove = None;
        for (i, ig) in set.ignore.iter_mut().enumerate() {
            ui.form_row(tr("rule_pattern"), LABEL_W, |ui| {
                ui.horizontal(|ui| {
                    changed |= TextEdit::new(&mut ig.pattern).id(ui.make_id(("ign_pat", i))).hint("Thumbs.db, node_modules\\").width(ui.available_width() - 40.0).show(ui).lost_focus;
                    if ui.small_button("×").clicked {
                        remove = Some(i);
                    }
                });
                changed |= ui.checkbox(&mut ig.dummy, tr("rule_dummy")).changed;
            });
        }
        if let Some(i) = remove {
            set.ignore.remove(i);
            changed = true;
        }
        ui.form_row("", LABEL_W, |ui| {
            if ui.button(tr("rule_add_pattern")).clicked {
                set.ignore.push(Ignore { pattern: String::new(), dummy: false });
                changed = true;
            }
            ui.label_wrapped(tr("rule_ignore_help"));
        });
    });
    changed
}

/// "If it already exists": the general grid and the per-extension grids. Also used
/// in the progress window, where it changes a running job's rules.
pub fn overwrite_ui(ui: &mut Ui, salt: &str, set: &mut RuleSet) -> bool {
    let mut changed = false;
    look::section(ui, tr("if_exists"), |ui| {
        ui.horizontal(|ui| {
            let pad = ui.style().padding.x;
            ui.add_space(pad);
            ui.label_wrapped(tr("if_exists_help"));
        });
        changed |= grid_ui(ui, salt, &mut set.grid);
    });
    look::section(ui, tr("rule_ext"), |ui| {
        let mut remove = None;
        for (i, e) in set.ext.iter_mut().enumerate() {
            ui.form_row(tr("rule_pattern"), LABEL_W, |ui| {
                ui.horizontal(|ui| {
                    changed |= TextEdit::new(&mut e.patterns).id(ui.make_id((salt, "ext_pat", i))).hint("*.tmp *.log").width(ui.available_width() - 40.0).show(ui).lost_focus;
                    if ui.small_button("×").clicked {
                        remove = Some(i);
                    }
                });
            });
            ui.collapsing(&format!("{} #{}", tr("rule_edit_grid"), i + 1), false, |ui| {
                changed |= grid_ui(ui, &format!("{salt}_ext{i}"), &mut e.grid);
            });
        }
        if let Some(i) = remove {
            set.ext.remove(i);
            changed = true;
        }
        ui.form_row("", LABEL_W, |ui| {
            if ui.button(tr("rule_add_pattern")).clicked {
                set.ext.push(ExtRule { patterns: String::new(), grid: set.grid.clone() });
                changed = true;
            }
        });
    });
    changed
}

/// MB/s choices for the speed limit; 0 = none.
pub const SPEEDS: [u32; 9] = [0, 1, 5, 10, 25, 50, 100, 250, 500];

pub fn speed_label(mb: u32) -> String {
    if mb == 0 { tr("no_limit").into() } else { format!("{mb} MB/s") }
}

/// A combo over fixed choices; true when the value changed.
fn pick<T: Copy + PartialEq>(ui: &mut Ui, id: &str, value: &mut T, choices: &[T], label: impl Fn(T) -> String) -> bool {
    let mut changed = false;
    ui.combo_box(id, &label(*value), ui.available_width(), |ui| {
        for &c in choices {
            changed |= ui.selectable_value(value, c, label(c).as_str()).changed;
        }
    });
    changed
}

/// A tile per disk or share with its measured speed, and the test that fills it in.
fn drives_ui(ui: &mut Ui) {
    use crate::speedtest::{self, State};
    let (rows, running) = speedtest::rows();
    look::heading(ui, tr("sec_drives"), |ui| {
        if running {
            if ui.button(tr("cancel")).clicked {
                speedtest::cancel();
            }
        } else if rows.len() > 1 && ui.button(tr("speed_test_all")).clicked {
            speedtest::start(None);
        }
    });
    look::tiles(ui, &rows, |ui, r| {
        look::tile_title(ui, &r.letters, r.kind.label(), |ui| {
            if !running && ui.button(tr("speed_test")).clicked {
                speedtest::start(Some(&r.letters));
            }
        });
        let c = crate::theme::p();
        let (w, lh) = (ui.available_width(), crate::gfx::line_height(ui.painter()));
        ui.label_wrapped_color(&r.name, c.text_dim);
        let status = match &r.state {
            State::Running => tr("speed_testing"),
            State::Waiting => tr("waiting"),
            State::Failed(e) => e.as_str(),
            State::Idle => "",
        };
        // The same room with a status as with the values: the tiles keep their height.
        let big = (crate::theme::l().font_size * 1.3).round();
        let bh = ui.painter().line_height(big, Family::Strong);
        let area = ui.allocate(vec2(w, bh + lh));
        if !status.is_empty() {
            ui.scope_at(area, "status", |ui| ui.label_wrapped_color(status, c.text));
            return;
        }
        let speed = r.keys.first().and_then(|k| crate::volume::speed(k)).unwrap_or_default();
        for (i, (v, label)) in [(speed.read, tr("speed_read")), (speed.write, tr("speed_write"))].into_iter().enumerate() {
            let x = area.left() + i as f32 * (w * 0.5).round();
            let text = if v > 0.0 { format!("{}/s", crate::util::fmt_size(v as u64)) } else { "–".to_string() };
            ui.painter().text(pos(x, area.top()), &text, big, Family::Strong, c.text);
            crate::gfx::text_top(ui.painter(), pos(x, area.top() + bh), label, c.text_dim);
        }
    });
}

/// Preferences → "IO operations". Returns true when something changed (the caller saves).
pub fn tuning_ui(ui: &mut Ui, t: &mut Tuning) -> bool {
    let mut changed = false;
    let size = |mb: u32| if mb == 0 { tr("all_files").to_string() } else if mb >= 1000 { format!("{} GB", mb / 1000) } else { format!("{mb} MB") };
    let verify = |v: Verify| {
        match v {
            Verify::Off => tr("verify_off"),
            Verify::Normal => tr("verify_normal"),
            Verify::Strict => tr("verify_strict"),
        }
        .to_string()
    };
    look::section(ui, tr("sec_speed"), |ui| {
        changed |= ui.form_row(tr("speed_limit"), LABEL_W, |ui| pick(ui, "copy_speed", &mut t.speed_limit, &SPEEDS, speed_label));
    });
    drives_ui(ui);
    look::section(ui, tr("sec_cache"), |ui| {
        let bucket = |mb: u32| if mb == 0 { tr("cache_off").to_string() } else { size(mb) };
        changed |= ui.form_row(tr("cache_size"), LABEL_W, |ui| pick(ui, "copy_cache", &mut t.cache_mb, &[0, 1000, 2000, 4000, 8000, 16000], bucket));
        if t.cache_mb > 0 {
            changed |= ui.form_row(tr("cache_file"), LABEL_W, |ui| pick(ui, "copy_cache_file", &mut t.cache_file_mb, &[1, 4, 8, 16, 32, 64], size));
            changed |= ui.form_row(tr("cache_slow"), LABEL_W, |ui| pick(ui, "copy_cache_slow", &mut t.cache_by_speed, &[false, true], |b| tr(if b { "cache_by_speed" } else { "cache_by_type" }).to_string()));
        }
    });
    look::section(ui, tr("sec_verify"), |ui| {
        changed |= ui.form_row(tr("verify"), LABEL_W, |ui| pick(ui, "copy_verify", &mut t.verify, &[Verify::Off, Verify::Normal, Verify::Strict], verify));
        changed |= ui.form_row(tr("verify_max"), LABEL_W, |ui| pick(ui, "copy_verify_max", &mut t.verify_max_mb, &[0, 10, 100, 1000, 10000], size));
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Page(Vec<(String, HashMap<String, String>)>);

    impl guirust::App for Page {
        fn update(&mut self, fr: &mut guirust::Frame) {
            crate::theme::apply(&mut fr.style());
            fr.central_panel(0.0, |ui| {
                for (code, t) in &self.0 {
                    let of = |keys: &[&str]| -> Vec<&str> { keys.iter().map(|k| t[*k].as_str()).collect() };
                    let (r, c, a) = (of(&["newer", "older", "same_date"]), of(&["larger", "smaller", "same_size", "rule_compare"]), of(&["rule_ask", "overwrite", "skip", "rename_new"]));
                    // The card in the settings window at its first size.
                    let (side, cell) = widths(ui, 525.0, &r, &c, &a);
                    let w = |s: &&str| crate::gfx::width(ui.painter(), s);
                    assert!(look::combo_width(ui, &a, 0.0) <= cell + 0.5, "{code}: an answer is cut");
                    assert!(c.iter().all(|s| w(s) + ui.style().input_padding.x <= cell + 0.5), "{code}: a column name sticks out");
                    assert!(r.iter().all(|s| w(s) + ui.style().padding.x <= side + 0.5), "{code}: a row name sticks out");
                }
            });
        }
    }

    #[test]
    fn the_grid_fits_in_every_language() {
        crate::theme::load("dark");
        let langs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/langs");
        let read = |d: std::fs::DirEntry| {
            let text = std::fs::read_to_string(d.path().join("core.lang")).unwrap();
            (d.file_name().to_string_lossy().into_owned(), text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect())
        };
        let all: Vec<_> = std::fs::read_dir(langs).unwrap().flatten().map(read).collect();
        assert!(all.len() > 1);
        guirust::testing::Harness::new(Page(all), (760.0, 600.0)).step();
    }
}
