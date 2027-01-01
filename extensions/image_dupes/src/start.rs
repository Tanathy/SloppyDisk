//! The first page: where to look and how; and the page of a running search.

use crate::groups::Rule;
use crate::results::beside;
use crate::scan::{is_picture, lock, Phase};
use crate::settings::{dir, LEVELS};
use crate::view::{PickFor, View};
use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::image::Image;
use guirust::text::Family;
use guirust::ui::{RichText, Sense, TextEdit, Ui};
use guirust::window::CursorIcon;
use sc_base::pick;
use sc_api::{grouped, look, tr, trf};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

/// Narrower than this the two columns are one.
const TWO_COLUMNS: f32 = 700.0;
const SIDES: [u32; 6] = [0, 32, 64, 128, 256, 512];

/// How many pictures the listed folders have; counted on a thread.
#[derive(Default)]
pub struct Count {
    of: (Vec<Option<PathBuf>>, bool),
    n: Arc<Vec<AtomicUsize>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Count {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Count {
    fn follow(&mut self, folders: &[String], recursive: bool) {
        let of = (folders.iter().map(|f| dir(f)).collect::<Vec<_>>(), recursive);
        if of == self.of {
            return;
        }
        self.stop.store(true, Relaxed);
        self.stop = Arc::default();
        self.n = Arc::new(of.0.iter().map(|_| AtomicUsize::new(0)).collect());
        self.of = of.clone();
        let (n, stop) = (self.n.clone(), self.stop.clone());
        std::thread::spawn(move || {
            let mut last = std::time::Instant::now();
            for (i, root) in of.0.iter().enumerate() {
                // Listed twice: counted once.
                let Some(root) = root.clone().filter(|r| !of.0[..i].contains(&Some(r.clone()))) else { continue };
                let mut todo = vec![root];
                while let Some(d) = todo.pop() {
                    for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                        if stop.load(Relaxed) {
                            return;
                        }
                        let p = e.path();
                        if !e.file_type().is_ok_and(|t| t.is_dir()) {
                            n[i].fetch_add(usize::from(is_picture(&p)), Relaxed);
                        } else if recursive && !of.0.contains(&Some(p.clone())) {
                            todo.push(p);
                        }
                        if last.elapsed().as_millis() > 200 {
                            last = std::time::Instant::now();
                            (sc_api::host().request_repaint)();
                        }
                    }
                }
            }
            (sc_api::host().request_repaint)();
        });
    }

    fn of(&self, i: usize) -> usize {
        self.n.get(i).map_or(0, |n| n.load(Relaxed))
    }

    pub fn total(&self) -> usize {
        self.n.iter().map(|n| n.load(Relaxed)).sum()
    }
}

/// The pictures on the choices of how much alike is wanted: one, and what still goes with it.
#[derive(Default)]
pub struct Samples(OnceLock<[Arc<Image>; 4]>);

fn sample(kind: usize) -> Arc<Image> {
    const W: f32 = 180.0;
    const H: f32 = 120.0;
    let poly = |pts: &[(f32, f32)]| vec![pts.iter().map(|&(x, y)| pos(x * W, y * H)).collect::<Vec<Pos>>()];
    let oval = |x: f32, y: f32, rx: f32, ry: f32| vec![(0..40).map(|i| (i as f32 / 40.0 * std::f32::consts::TAU).sin_cos()).map(|(s, c)| pos((x + c * rx) * W, (y + s * ry) * H)).collect::<Vec<Pos>>()];
    let far = kind == 3;
    let c = Color::rgb;
    let mut p = vec![
        (poly(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]), if far { c(222, 142, 98) } else { c(134, 182, 214) }),
        (oval(if far { 0.3 } else { 0.78 }, 0.24, 0.07, 0.105), c(250, 236, 190)),
        (poly(&[(0.0, 0.62), (0.22, 0.3), (0.42, 0.58), (0.62, 0.22), (1.0, 0.66), (1.0, 0.8), (0.0, 0.8)]), if far { c(112, 84, 112) } else { c(104, 124, 152) }),
        (poly(&[(0.0, 0.7), (0.4, 0.62), (1.0, 0.74), (1.0, 1.0), (0.0, 1.0)]), if far { c(82, 78, 62) } else { c(88, 126, 84) }),
        (poly(&[(0.2, 0.66), (0.38, 0.66), (0.38, 0.86), (0.2, 0.86)]), c(232, 222, 204)),
        (poly(&[(0.17, 0.67), (0.29, 0.5), (0.41, 0.67)]), c(166, 74, 60)),
    ];
    if kind >= 2 {
        p.push((poly(&[(0.645, 0.4), (0.755, 0.4), (0.715, 0.55), (0.685, 0.55)]), c(120, 84, 52)));
        p.push((oval(0.7, 0.28, 0.1, 0.17), c(206, 66, 76)));
    }
    let img = Image::from_polygons(W as usize, H as usize, &p);
    if kind == 1 {
        // The copy: small, then as large again.
        return Arc::new(img.contain(45, 30).contain(W as usize, H as usize));
    }
    Arc::new(img)
}

impl Samples {
    fn get(&self) -> &[Arc<Image>; 4] {
        self.0.get_or_init(|| std::array::from_fn(sample))
    }
}

fn rule_name(r: &Rule) -> &'static str {
    match r {
        Rule::Folder(_) => tr("dup_rule_folder"),
        Rule::Resolution => tr("dup_rule_resolution"),
        Rule::Size => tr("dup_rule_size"),
        Rule::Oldest => tr("dup_rule_oldest"),
    }
}

impl View {
    pub fn start_page(&mut self, ui: &mut Ui) {
        self.count.follow(&self.set.folders, self.set.recursive);
        let before = (self.set.rules.clone(), self.set.primary);
        let mut area = ui.available_rect();
        area.max.y -= look::footer_height(ui);
        ui.scope_at(area, "dup_ui_page", |ui| {
            look::scroll(ui, "dup_ui_start", |ui| {
                if ui.available_width() >= TWO_COLUMNS {
                    ui.tile_columns(2, |c| {
                        self.folders(&mut c[0]);
                        self.options(&mut c[1]);
                        self.rules(&mut c[1]);
                    });
                } else {
                    self.folders(ui);
                    self.options(ui);
                    self.rules(ui);
                }
                self.level(ui);
            })
        });
        ui.allocate(area.size());
        look::follow(ui);
        if before != (self.set.rules.clone(), self.set.primary) {
            self.regroup();
        }
        let (ready, n) = (!self.set.dirs().is_empty(), self.count.total());
        look::footer(ui, |ui| {
            if look::main_button(ui, tr("dup_start"), ready).clicked {
                self.start();
            }
            beside(ui, |ui| {
                ui.add_space(look::INSET);
                ui.label_dim(trf("dup_pictures", &[&grouped(n as u64)]));
            });
        });
    }

    fn folders(&mut self, ui: &mut Ui) {
        let (mut drop, mut browse) = (None, None);
        let add = look::heading(ui, tr("dup_folders"), |ui| ui.button(tr("dup_add_folder")).clicked);
        let several = self.set.folders.len() > 1;
        if self.set.folders.is_empty() {
            look::heading_end(ui);
        } else {
            look::card(ui, |ui| {
                for i in 0..self.set.folders.len() {
                    look::line(ui, |ui| {
                        ui.right_to_left(|ui| {
                            if ui.small_button("×").clicked {
                                drop = Some(i);
                            }
                            if pick::available() && ui.button(tr("dup_browse")).clicked {
                                browse = Some(i);
                            }
                            let w = ui.available_width();
                            TextEdit::new(&mut self.set.folders[i]).width(w).show(ui);
                        });
                    });
                    look::line(ui, |ui| {
                        ui.right_to_left(|ui| {
                            let f = &self.set.folders[i];
                            ui.label_dim(if dir(f).is_some() { trf("dup_pictures", &[&grouped(self.count.of(i) as u64)]) } else if f.trim().is_empty() { String::new() } else { tr("dup_no_folder").into() });
                            if several {
                                beside(ui, |ui| {
                                    let mut on = self.set.primary == Some(i);
                                    if ui.checkbox(&mut on, tr("dup_primary")).changed {
                                        self.set.primary = on.then_some(i);
                                    }
                                });
                            }
                        });
                    });
                }
            });
        }
        if add {
            self.set.folders.push(String::new());
        }
        if let Some(i) = browse {
            self.browse(PickFor::Folder(i));
        }
        if let Some(i) = drop {
            self.set.folders.remove(i);
            self.set.primary = self.set.primary.filter(|&p| p != i).map(|p| p - usize::from(p > i));
            self.forget_pick();
        }
    }

    fn options(&mut self, ui: &mut Ui) {
        look::section(ui, tr("dup_compare"), |ui| {
            for (on, key) in [(&mut self.set.recursive, "dup_subfolders"), (&mut self.set.turned, "dup_turned"), (&mut self.set.crops, "dup_crops")] {
                look::line(ui, |ui| ui.checkbox(on, tr(key)));
            }
            if self.set.folders.len() > 1 {
                look::line(ui, |ui| ui.checkbox(&mut self.set.across, tr("dup_across")));
            }
            look::row(ui, tr("dup_min_side"), |ui| {
                let name = |s: u32| if s == 0 { tr("dup_any_size").to_string() } else { format!("{s} × {s}") };
                let w = ui.available_width();
                ui.combo_box("dup_ui_side", &name(self.set.min_side), w, |ui| {
                    for s in SIDES {
                        ui.selectable_value(&mut self.set.min_side, s, name(s));
                    }
                });
            });
            if self.skipped.len() > 0 {
                look::row(ui, tr("dup_skipped"), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(grouped(self.skipped.len() as u64));
                        if ui.button(tr("dup_forget_skipped")).clicked {
                            self.forget_skipped();
                        }
                    });
                });
            }
        });
    }

    /// Which picture of a group is kept: the first rule that tells them apart decides.
    /// Dragged by their names into another order.
    fn rules(&mut self, ui: &mut Ui) {
        let more: Vec<Rule> = [Rule::Folder(PathBuf::new()), Rule::Resolution, Rule::Size, Rule::Oldest].into_iter().filter(|r| matches!(r, Rule::Folder(_)) || !self.set.rules.contains(r)).collect();
        look::heading(ui, tr("dup_keep_first"), |ui| {
            let names: Vec<&str> = more.iter().map(rule_name).collect();
            let w = look::combo_width(ui, &[&names[..], &[tr("dup_add_rule")]].concat(), 120.0);
            ui.combo_box("dup_ui_add_rule", tr("dup_add_rule"), w, |ui| {
                for (r, n) in more.iter().zip(&names) {
                    if ui.selectable(false, *n).clicked {
                        self.set.rules.push(r.clone());
                        ui.close_popup();
                    }
                }
            });
        });
        let (mut drop, mut browse) = (None, None);
        let mut rows = Vec::new();
        look::card(ui, |ui| {
            for (i, r) in self.set.rules.iter_mut().enumerate() {
                look::line(ui, |ui| {
                    ui.right_to_left(|ui| {
                        if ui.small_button("×").clicked {
                            drop = Some(i);
                        }
                        let name = rule_name(r);
                        if let Rule::Folder(d) = r {
                            if pick::available() && ui.button(tr("dup_browse")).clicked {
                                browse = Some(i);
                            }
                            let w = ui.available_width() - ui.text_size(&name.into()).0 - look::GAP * 2.0;
                            let mut t = d.to_string_lossy().into_owned();
                            if TextEdit::new(&mut t).width(w).show(ui).changed {
                                *d = t.into();
                            }
                        }
                        let at = ui.available_rect();
                        let grip = Rect::from_min_size(at.min, vec2(at.width(), ui.style().row_height));
                        let resp = ui.interact(grip, ui.make_id(("rule", i)), Sense::DRAG);
                        if resp.hovered || self.drag_rule == Some(i) {
                            ui.set_cursor_icon(CursorIcon::Grab);
                        }
                        if resp.pressed && self.drag_rule.is_none() {
                            self.drag_rule = Some(i);
                        }
                        if self.drag_rule == Some(i) {
                            ui.painter().rect(grip, 0.0, ui.style().active_bg);
                        }
                        rows.push(grip);
                        let fs = ui.style().font_size;
                        let th = ui.painter().line_height(fs, Family::Proportional);
                        ui.painter().text(pos(grip.left() + 6.0, grip.center().y - th * 0.5), name, fs, Family::Proportional, ui.style().text);
                    });
                });
            }
        });
        if !ui.input().down[0] {
            self.drag_rule = None;
        }
        if let (Some(i), Some(p)) = (self.drag_rule, ui.input().pointer) {
            // The row the pointer is on, or the first or last one beyond them.
            let to = rows.iter().rposition(|r| p.y >= r.top()).unwrap_or(0);
            if to != i && i < self.set.rules.len() {
                let r = self.set.rules.remove(i);
                self.set.rules.insert(to, r);
                self.drag_rule = Some(to);
                self.forget_pick();
                ui.request_repaint();
            }
        }
        if let Some(i) = browse {
            self.browse(PickFor::Rule(i));
        }
        if let Some(i) = drop {
            self.set.rules.remove(i);
            self.forget_pick();
        }
    }

    fn level(&mut self, ui: &mut Ui) {
        look::heading(ui, tr("dup_match"), |_| {});
        look::heading_end(ui);
        let items: Vec<(usize, &str)> = ["dup_level_exact", "dup_level_close", "dup_level_loose"].into_iter().enumerate().collect();
        let pics = self.samples.get();
        let n = if ui.available_width() < 420.0 { 1 } else { 3 };
        let clicked = look::tile_grid(ui, &items, n, |i| self.set.score == LEVELS[i.0], |ui, &(i, key)| {
            let w = ui.available_width();
            let gap = 4.0;
            let pw = ((w - gap) / 2.0).min(132.0);
            let r = ui.allocate(vec2(w, pw / 1.5));
            for (k, img) in [&pics[0], &pics[i + 1]].into_iter().enumerate() {
                ui.painter().image(Rect::from_min_size(pos(r.left() + k as f32 * (pw + gap), r.top()), vec2(pw, pw / 1.5)), img, 255);
            }
            ui.label_wrapped(tr(key));
        });
        if let Some(i) = clicked {
            self.set.score = LEVELS[i];
            self.regroup();
        }
    }

    pub fn progress_page(&mut self, ui: &mut Ui) {
        let Some(st) = self.st.clone() else { return };
        let get = |n: &AtomicUsize| n.load(Relaxed);
        let (phase, done, total) = (*lock(&st.phase), get(&st.done), get(&st.total));
        let (read, possible) = (get(&st.read), get(&st.possible));
        let bytes = st.possible_bytes.load(Relaxed);
        let c = sc_api::palette();
        look::card(ui, |ui| {
            let steps = [(Phase::Listing, "dup_listing", get(&st.listed)), (Phase::Reading, "dup_reading", get(&st.listed)), (Phase::Comparing, "dup_comparing", possible), (Phase::Crops, "dup_searching_crops", read)];
            for (p, key, n) in steps.into_iter().filter(|s| s.0 != Phase::Crops || self.set.crops) {
                look::line(ui, |ui| {
                    let (col, text) = if p == phase && p != Phase::Listing {
                        (c.text, format!("{} / {}", grouped(done as u64), grouped(total as u64)))
                    } else if p <= phase {
                        (if p == phase { c.text } else { c.text_dim }, grouped(n as u64))
                    } else {
                        (c.text_dim, String::new())
                    };
                    ui.right_to_left(|ui| {
                        ui.label(RichText::new(text).color(col));
                        beside(ui, |ui| {
                            let t = RichText::new(tr(key)).color(col);
                            ui.label(if p == phase { t.strong() } else { t });
                        });
                    });
                });
            }
            look::full(ui, |ui| ui.progress_bar(if phase == Phase::Listing { 0.0 } else { done as f32 / total.max(1) as f32 }, None));
        });
        let numbers = [("dup_read", grouped(read as u64)), ("dup_possible", grouped(possible as u64)), ("dup_possible_size", sc_api::fmt_size(bytes)), ("dup_unreadable", grouped(get(&st.unreadable) as u64))];
        let n = if ui.available_width() < 640.0 { 2 } else { 4 };
        look::tile_grid(ui, &numbers, n, |_| false, |ui, (key, v)| {
            let big = ui.style().font_size * 1.8;
            ui.label(RichText::new(v.as_str()).size(big));
            ui.label_wrapped_color(tr(key), c.text_dim);
        });
        if look::footer(ui, |ui| ui.button(tr("dup_stop")).clicked) {
            self.stop();
        }
    }
}
