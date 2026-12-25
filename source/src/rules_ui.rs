//! Preferences → "Filter & rules": copy rule sets (overwrite grid, per-extension
//! grids, ignore list). Returns true when something changed (the caller saves).

use crate::copy::{DateKind, Do, ExtRule, Grid, Ignore, RuleBook, RuleSet, Tuning, Verify};
use crate::i18n::{tr, trf};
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
pub fn set_combo(ui: &mut Ui, book: &mut RuleBook) -> bool {
    let mut changed = false;
    let name = book.current().name.clone();
    ui.combo_box("rule_set_pick", &name, ui.available_width().min(320.0), |ui| {
        for i in 0..book.sets.len() {
            let n = book.sets[i].name.clone();
            changed |= ui.selectable_value(&mut book.current, i, n.as_str()).changed;
        }
    });
    changed
}

/// Label column of the settings rows; the grid's row labels use the same one.
const LABEL_W: f32 = 230.0;
const CELL_W: f32 = 92.0;

/// A grid cell as wide as the settings label column, so the controls right of it
/// line up with the controls of the rows above and below.
fn side(ui: &mut Ui, text: &str, w: f32) {
    let h = ui.style().row_height;
    let r = ui.allocate(guirust::geom::vec2(w, h));
    crate::gfx::text_left(ui.painter(), r.left() + 12.0, r.center().y, text, crate::theme::p().text);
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
    let sp = ui.style().spacing.x;
    // Narrow window (progress window): the label column gives way, nothing sticks out.
    let side_w = (LABEL_W + 12.0 - sp).min(ui.available_width() - 3.0 * (CELL_W + sp)).max(60.0);
    ui.grid(&format!("{salt}_grid"), |ui| {
        side(ui, "", side_w);
        for c in cols {
            ui.label_dim(c);
        }
        ui.end_row();
        for (r, row) in rows.iter().enumerate() {
            side(ui, row, side_w);
            for c in 0..3 {
                if r == 2 && c == 2 {
                    // Same date and size: content is compared; equal files are skipped.
                    ui.label_dim(tr("rule_compare"));
                    continue;
                }
                let cell = &mut g.cells[r][c];
                let id = format!("{salt}_{r}_{c}");
                ui.combo_box(&id, do_label(*cell), CELL_W, |ui| {
                    for d in [Do::Ask, Do::Overwrite, Do::Skip, Do::Rename] {
                        changed |= ui.selectable_value(cell, d, do_label(d)).changed;
                    }
                });
            }
            ui.end_row();
        }
    });
    changed
}

pub fn rules_ui(ui: &mut Ui, book: &mut RuleBook) -> bool {
    let mut changed = false;
    ui.add_space(8.0);
    ui.form_row(tr("rule_set"), LABEL_W, |ui| {
        changed |= set_combo(ui, book);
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
    changed |= overwrite_ui(ui, "general", set);
    ui.form_section(tr("rule_ignore"));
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
    changed
}

/// "If it already exists": the general grid and the per-extension grids. Also used
/// in the progress window, where it changes a running job's rules.
pub fn overwrite_ui(ui: &mut Ui, salt: &str, set: &mut RuleSet) -> bool {
    let mut changed = false;
    ui.form_section(tr("if_exists"));
    changed |= grid_ui(ui, salt, &mut set.grid);
    ui.form_section(tr("rule_ext"));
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

/// The measured speed of every drive, and the test that fills it in.
fn drives_ui(ui: &mut Ui) {
    use crate::speedtest::{self, State};
    let (rows, running) = speedtest::rows();
    ui.form_section(tr("sec_drives"));
    let rate = |v: f64| if v > 0.0 { format!("{}/s", crate::util::fmt_size(v as u64)) } else { "–".to_string() };
    for r in &rows {
        ui.form_row(&format!("{} {}", r.letters, r.kind.label()), LABEL_W, |ui| {
            ui.right_to_left(|ui| {
                if !running && ui.button(tr("speed_test")).clicked {
                    speedtest::start(Some(&r.letters));
                }
                match &r.state {
                    State::Running => _ = ui.label(tr("speed_testing")),
                    State::Waiting => _ = ui.label_dim(tr("waiting")),
                    State::Failed(e) => _ = ui.label(e.as_str()),
                    State::Idle => {
                        if let Some(s) = r.keys.first().and_then(|k| crate::volume::speed(k)).filter(|s| s.read > 0.0 || s.write > 0.0) {
                            ui.label_dim(trf("speed_rw", &[&rate(s.read), &rate(s.write)]));
                        }
                    }
                }
            });
        });
    }
    ui.form_row("", LABEL_W, |ui| {
        ui.right_to_left(|ui| {
            if running {
                if ui.button(tr("cancel")).clicked {
                    speedtest::cancel();
                }
            } else if rows.len() > 1 && ui.button(tr("speed_test_all")).clicked {
                speedtest::start(None);
            }
        });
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
    ui.form_section(tr("sec_speed"));
    changed |= ui.form_row(tr("speed_limit"), LABEL_W, |ui| pick(ui, "copy_speed", &mut t.speed_limit, &SPEEDS, speed_label));
    drives_ui(ui);
    ui.form_section(tr("sec_cache"));
    let bucket = |mb: u32| if mb == 0 { tr("cache_off").to_string() } else { size(mb) };
    changed |= ui.form_row(tr("cache_size"), LABEL_W, |ui| pick(ui, "copy_cache", &mut t.cache_mb, &[0, 1000, 2000, 4000, 8000, 16000], bucket));
    if t.cache_mb > 0 {
        changed |= ui.form_row(tr("cache_file"), LABEL_W, |ui| pick(ui, "copy_cache_file", &mut t.cache_file_mb, &[1, 4, 8, 16, 32, 64], size));
        changed |= ui.form_row(tr("cache_slow"), LABEL_W, |ui| pick(ui, "copy_cache_slow", &mut t.cache_by_speed, &[false, true], |b| tr(if b { "cache_by_speed" } else { "cache_by_type" }).to_string()));
    }
    ui.form_section(tr("sec_verify"));
    changed |= ui.form_row(tr("verify"), LABEL_W, |ui| pick(ui, "copy_verify", &mut t.verify, &[Verify::Off, Verify::Normal, Verify::Strict], verify));
    changed |= ui.form_row(tr("verify_max"), LABEL_W, |ui| pick(ui, "copy_verify_max", &mut t.verify_max_mb, &[0, 10, 100, 1000, 10000], size));
    changed
}
