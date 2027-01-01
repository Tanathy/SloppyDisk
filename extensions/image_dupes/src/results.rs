//! The found groups: a list of them, the pictures of the chosen one, and the chosen picture
//! beside the one that stays.

use crate::groups::{Kind, Member};
use crate::settings::Order;
use crate::turn::Turn;
use crate::view::{PickFor, View};
use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::image::Image;
use guirust::keyboard::{Key, NamedKey};
use guirust::paint::Painter;
use guirust::text::Family;
use guirust::ui::{RichText, ScrollArea, Sense, TextEdit, Ui};
use sc_base::pick;
use sc_api::{grouped, look, tr, trf, Outcome};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Narrower than this the three parts are under each other.
const THREE_COLUMNS: f32 = 740.0;
const GROUP_ROW: f32 = 52.0;
const PIC_ROW: f32 = 84.0;
/// Around the picture of a row.
const PAD: f32 = 5.0;

const ORDERS: [(Order, &str); 4] = [(Order::Space, "dup_by_space"), (Order::Count, "dup_by_count"), (Order::Folder, "dup_by_folder"), (Order::Date, "dup_by_date")];

const ACTIONS: [&str; 2] = ["dup_act_trash", "dup_act_move"];
/// Least width of the field for the destination.
const TARGET: f32 = 140.0;

/// What is left of a line that goes right to left, from its left edge.
pub fn beside(ui: &mut Ui, f: impl FnOnce(&mut Ui)) {
    let mut r = ui.available_rect();
    r.max.y = r.min.y + ui.style().row_height;
    ui.scope_at(r, "beside", |ui| ui.horizontal(f));
}

/// A button that is on or off: on a lighter ground, or with dim text. True when clicked.
pub fn toggle(ui: &mut Ui, on: bool, text: impl Into<String>) -> bool {
    let (ground, dim, lit) = (ui.style().active_bg, ui.style().text_dim, ui.style().surface[3]);
    ui.style_mut().active_bg = lit;
    let t = RichText::new(text.into());
    let clicked = ui.toggle_button(on, if on { t } else { t.color(dim) }).clicked;
    ui.style_mut().active_bg = ground;
    clicked
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `w` × `h` as large as it goes into `r`, in its middle.
pub fn fit(r: Rect, w: f32, h: f32) -> Rect {
    let k = (r.width() / w.max(1.0)).min(r.height() / h.max(1.0));
    Rect::from_center_size(r.center(), vec2(w * k, h * k))
}

fn thumb(p: &Painter, r: Rect, img: &Option<Arc<Image>>, opacity: u8) {
    if let Some(img) = img {
        p.image(fit(r, img.w as f32, img.h as f32), img, opacity);
    }
}

/// One line of text, cut at the end of its place like a name in a file list.
fn text(ui: &Ui, at: Pos, right: f32, t: &str, family: Family, c: Color) {
    let fs = ui.style().font_size;
    let h = ui.painter().line_height(fs, family);
    let p = ui.painter().with_clip(Rect::from_min_max(at, pos(right, at.y + h)));
    p.text_elided(at, t, fs, family, c);
}

/// What a picture is to the one that stays, without the score.
pub fn kind_text(m: &Member, of: Option<String>, px: (u64, u64)) -> String {
    let mut t = match (m.rel.kind, of) {
        (_, Some(of)) => trf("dup_copy_of", &[&of]),
        (Kind::Same | Kind::Worse, _) if px.0 < px.1 => tr("dup_smaller").into(),
        (Kind::Same | Kind::Worse, _) if px.0 > px.1 => tr("dup_larger").into(),
        (Kind::Same, _) => tr("dup_same").into(),
        (Kind::Worse, _) => tr("dup_worse").into(),
        (Kind::Differs, _) => tr("dup_differs").into(),
        (Kind::Part, _) => tr("dup_part").into(),
        (Kind::Whole, _) => tr("dup_whole").into(),
    };
    // Any odd number of quarter turns lies on its side; the four mirrored ones are mirrored.
    if m.rel.turn.0 & 4 != 0 {
        t = format!("{t}, {}", tr("dup_is_mirrored"));
    }
    if m.rel.turn.0 & 3 != 0 {
        t = format!("{t}, {}", tr("dup_is_turned"));
    }
    t
}

impl View {
    pub fn results_page(&mut self, ui: &mut Ui) {
        self.done_strip(ui);
        let before = self.set.score;
        let sum = self.summary();
        look::card(ui, |ui| {
            look::line(ui, |ui| {
                ui.right_to_left(|ui| {
                    ui.label_dim(&sum);
                    ui.add_space(look::GAP);
                    beside(ui, |ui| {
                        let w = ui.available_width().min(460.0);
                        ui.slider_sized(tr("dup_match_from"), &mut self.set.score, 0.0..=1.0, 0.01, w);
                    });
                });
            });
            if let Some((a, b)) = self.filter.clone() {
                look::line(ui, |ui| {
                    ui.right_to_left(|ui| {
                        if ui.button(tr("dup_every_folder")).clicked {
                            self.filter = None;
                            self.arrange();
                        }
                        beside(ui, |ui| {
                            ui.label(trf("dup_groups", &[&grouped(self.shown.len() as u64)]));
                        });
                    });
                });
                for d in std::iter::once(&a).chain((a != b).then_some(&b)) {
                    look::full(ui, |ui| ui.label_wrapped(&d.display().to_string()));
                }
            }
        });
        if self.set.score != before {
            self.regroup();
        }
        if self.shown.is_empty() {
            look::strip(ui, |ui| ui.label(tr("dup_none")));
            return;
        }
        self.keys(ui);
        let mut area = ui.available_rect();
        area.max.y = (area.max.y - look::footer_height(ui) * if self.two_lines(ui) { 2.0 } else { 1.0 }).max(area.min.y + 120.0);
        let gap = ui.style().tile_gap;
        let (w, h) = (area.width(), area.height());
        let parts = if w >= THREE_COLUMNS {
            let (a, b) = ((w * 0.22).clamp(200.0, 300.0).round(), (w * 0.27).clamp(230.0, 360.0).round());
            let x = [area.left(), area.left() + a + gap, area.left() + a + b + gap * 2.0];
            [Rect::from_min_size(area.min, vec2(a, h)), Rect::from_min_size(pos(x[1], area.top()), vec2(b, h)), Rect::from_min_max(pos(x[2], area.top()), area.max)]
        } else {
            let (top, half) = ((h * 0.36).round(), ((w - gap) * 0.45).round());
            [Rect::from_min_size(area.min, vec2(half, top)), Rect::from_min_max(pos(area.left() + half + gap, area.top()), pos(area.right(), area.top() + top)), Rect::from_min_max(pos(area.left(), area.top() + top + gap), area.max)]
        };
        ui.scope_at(parts[0], "dup_ui_groups", |ui| self.group_list(ui));
        ui.scope_at(parts[1], "dup_ui_group", |ui| self.group_pics(ui));
        ui.scope_at(parts[2], "dup_ui_pair", |ui| self.pair_part(ui));
        self.reveal = false;
        ui.allocate(area.size());
        look::follow(ui);
        self.actions(ui);
    }

    /// What the last action did, and what it could not.
    fn done_strip(&mut self, ui: &mut Ui) {
        let Some(o) = &mut self.outcomes else { return };
        let (mut retry, mut close) = (false, false);
        look::card(ui, |ui| {
            look::line(ui, |ui| {
                ui.right_to_left(|ui| {
                    close = ui.small_button("×").clicked;
                    if !o.failed.is_empty() {
                        retry = ui.button(tr("dup_retry")).clicked;
                        if toggle(ui, o.open, trf("dup_not_moved", &[&grouped(o.failed.len() as u64)])) {
                            o.open = !o.open;
                        }
                    }
                    let key = if o.to_folder { "dup_moved" } else { "dup_trashed" };
                    let t = trf(key, &[&grouped(o.n as u64), &sc_api::fmt_size(o.bytes)]);
                    beside(ui, |ui| {
                        ui.label(t);
                    });
                });
            });
            if o.open {
                look::full(ui, |ui| {
                    let h = (o.failed.len() as f32 * ui.style().row_height * 1.6).min(140.0);
                    let dim = ui.style().text_dim;
                    ScrollArea::vertical().id("dup_ui_failed").max_height(h).show(ui, |ui| {
                        for (f, why) in &o.failed {
                            ui.label_wrapped(&f.to_string_lossy());
                            ui.label_wrapped_color(why, dim);
                        }
                    });
                });
            }
        });
        if retry && self.idle() {
            let files = self.outcomes.take().map(|o| o.failed.into_iter().map(|f| f.0).collect()).unwrap_or_default();
            self.go(files);
        } else if close {
            self.outcomes = None;
        }
    }

    /// Up and down through the pictures and on into the next group, left and right by
    /// group, Space marks.
    fn keys(&mut self, ui: &Ui) {
        if ui.memory().wants_keyboard() {
            return;
        }
        let keys: Vec<NamedKey> = ui.input().keys.iter().filter_map(|k| if let Key::Named(n) = k.key { Some(n) } else { None }).collect();
        let len = |v: &View, g: usize| v.all[v.shown[g]].members.len();
        for k in keys {
            let (g, m) = self.at;
            self.at = match k {
                NamedKey::ArrowDown if m < len(self, g) => (g, m + 1),
                NamedKey::ArrowDown if g + 1 < self.shown.len() => (g + 1, 0),
                NamedKey::ArrowUp if m > 0 => (g, m - 1),
                NamedKey::ArrowUp if g > 0 => (g - 1, len(self, g - 1)),
                NamedKey::ArrowRight if g + 1 < self.shown.len() => (g + 1, 1),
                NamedKey::ArrowLeft if g > 0 => (g - 1, 1),
                NamedKey::Space => {
                    if let Some((_, Some(i))) = self.chosen() {
                        self.mark(i, !self.marked.contains(&i));
                    }
                    continue;
                }
                _ => continue,
            };
            self.reveal = true;
            ui.request_repaint();
        }
    }

    fn group_list(&mut self, ui: &mut Ui) {
        let title = trf("dup_groups", &[&grouped(self.shown.len() as u64)]);
        let before = self.set.order;
        look::heading(ui, &title, |ui| {
            let names = ORDERS.map(|o| tr(o.1));
            let w = look::combo_width(ui, &names, 60.0);
            let now = ORDERS.iter().position(|o| o.0 == self.set.order).unwrap_or(0);
            ui.combo_box("dup_ui_order", names[now], w, |ui| {
                for (o, n) in ORDERS.iter().zip(names) {
                    ui.selectable_value(&mut self.set.order, o.0, n);
                }
            });
        });
        if self.set.order != before {
            self.arrange();
            (self.at, self.reveal) = ((0, 1), true);
        }
        let mut pick = None;
        look::card_fill(ui, 0.0, 0.0, |ui| {
            let Some(s) = &self.search else { return };
            let c = sc_api::palette();
            let mut area = ScrollArea::vertical().id("dup_ui_groups");
            if self.reveal {
                let y = self.at.0 as f32 * GROUP_ROW;
                area = area.keep_visible(y, y + GROUP_ROW);
            }
            area.show_rows(ui, GROUP_ROW, self.shown.len(), |ui, seen| {
                for k in seen {
                    let g = &self.all[self.shown[k]];
                    let r = ui.allocate(vec2(ui.available_width(), GROUP_ROW));
                    let resp = ui.interact(r, ui.make_id(("group", k)), Sense::CLICK);
                    if k == self.at.0 || resp.hovered {
                        ui.painter().rect(r, 0.0, if k == self.at.0 { ui.style().active_bg } else { ui.style().hover });
                    }
                    let side = GROUP_ROW - PAD * 2.0;
                    thumb(ui.painter(), Rect::from_min_size(pos(r.left() + PAD, r.top() + PAD), vec2(side, side)), &s.thumbs[g.kept], 255);
                    let (x, th) = (r.left() + side + PAD * 3.0, ui.painter().line_height(ui.style().font_size, Family::Proportional));
                    let y = r.center().y - th;
                    text(ui, pos(x, y), r.right() - PAD, &file_name(&s.found.pics[g.kept].path), Family::Proportional, c.text);
                    let info = format!("{}, {}", trf("dup_pictures", &[&grouped(g.members.len() as u64 + 1)]), sc_api::fmt_size(self.space(g)));
                    text(ui, pos(x, y + th), r.right() - PAD, &info, Family::Proportional, c.text_dim);
                    if resp.clicked {
                        pick = Some(k);
                    }
                }
            });
        });
        if let Some(k) = pick {
            self.at = (k, 1);
        }
    }

    fn group_pics(&mut self, ui: &mut Ui) {
        let Some(&g) = self.shown.get(self.at.0) else { return };
        let title = trf("dup_pictures", &[&grouped(self.all[g].members.len() as u64 + 1)]);
        let skip = look::heading(ui, &title, |ui| ui.button(tr("dup_skip")).clicked);
        let (mut pick, mut mark, mut open) = (None, None, None);
        look::card_fill(ui, 0.0, 0.0, |ui| {
            let Some(s) = &self.search else { return };
            let (g, c) = (&self.all[g], sc_api::palette());
            let mut area = ScrollArea::vertical().id("dup_ui_pics");
            if self.reveal {
                let y = self.at.1 as f32 * PIC_ROW;
                area = area.keep_visible(y, y + PIC_ROW);
            }
            let px = |i: usize| u64::from(s.found.pics[i].w) * u64::from(s.found.pics[i].h);
            area.show_rows(ui, PIC_ROW, g.members.len() + 1, |ui, seen| {
                for k in seen {
                    let m = k.checked_sub(1).map(|k| &g.members[k]);
                    let i = m.map_or(g.kept, |m| m.pic);
                    let pic = &s.found.pics[i];
                    let marked = self.marked.contains(&i);
                    let r = ui.allocate(vec2(ui.available_width(), PIC_ROW));
                    let box_w = 26.0;
                    let has_box = m.is_some() && !self.stays(i);
                    // The box has its own clicks.
                    let from = if has_box { PAD + box_w } else { 0.0 };
                    let resp = ui.interact(Rect::from_min_max(pos(r.left() + from, r.top()), r.max), ui.make_id(("pic", k)), Sense::CLICK);
                    if k == self.at.1 || resp.hovered {
                        ui.painter().rect(r, 0.0, if k == self.at.1 { ui.style().active_bg } else { ui.style().hover });
                    }
                    if has_box {
                        let b = Rect::from_min_size(pos(r.left() + PAD + 2.0, r.center().y - ui.style().row_height * 0.5), vec2(box_w, ui.style().row_height));
                        let mut on = marked;
                        if ui.scope_at(b, ("mark", k), |ui| ui.checkbox(&mut on, "")).changed {
                            mark = Some((i, on));
                        }
                    }
                    let side = PIC_ROW - PAD * 2.0;
                    let x = r.left() + PAD + box_w;
                    thumb(ui.painter(), Rect::from_min_size(pos(x, r.top() + PAD), vec2(side, side)), &s.thumbs[i], if marked { 90 } else { 255 });
                    let (x, right) = (x + side + PAD * 2.0, r.right() - PAD);
                    let th = ui.painter().line_height(ui.style().font_size, Family::Proportional);
                    let y = r.center().y - th * 2.0;
                    text(ui, pos(x, y), right, &file_name(&pic.path), Family::Proportional, if marked { c.marked } else { c.text });
                    text(ui, pos(x, y + th), right, &format!("{} × {}   {}", pic.w, pic.h, sc_api::fmt_size(pic.bytes)), Family::Proportional, c.text_dim);
                    match m {
                        None => text(ui, pos(x, y + th * 2.0), right, tr("dup_kept"), Family::Strong, c.text),
                        Some(m) => {
                            let of = m.of.map(|o| file_name(&s.found.pics[o].path));
                            text(ui, pos(x, y + th * 2.0), right, &kind_text(m, of, (px(i), px(m.of.unwrap_or(g.kept)))), Family::Proportional, if m.rel.kind.is_copy() { c.text_dim } else { c.warn });
                            text(ui, pos(x, y + th * 3.0), right, &format!("{:.3}", m.rel.score), Family::Proportional, c.text_dim);
                        }
                    }
                    if resp.clicked {
                        pick = Some(k);
                    }
                    if resp.double_clicked {
                        open = Some(pic.path.clone());
                    }
                }
            });
        });
        if let Some(k) = pick {
            self.at.1 = k;
        }
        if let Some((i, on)) = mark {
            self.mark(i, on);
        }
        if let Some(p) = open {
            self.out = Some(Outcome::View(p));
        }
        if skip {
            self.skip();
        }
    }

    fn summary(&self) -> String {
        let bytes = self.search.as_ref().map_or(0, |s| self.marked.iter().map(|&i| s.found.pics[i].bytes).sum());
        trf("dup_summary", &[&grouped(self.marked.len() as u64), &sc_api::fmt_size(bytes)])
    }

    /// Whether the buttons for the marked ones need a line of their own.
    fn two_lines(&self, ui: &Ui) -> bool {
        let button = |k| ui.text_size(&tr(k).into()).0 + ui.style().padding.x * 2.0 + look::control_gap(ui);
        let mut w = ["dup_run", "dup_unmark", "dup_list"].map(button).iter().sum::<f32>() + look::combo_width(ui, &ACTIONS.map(tr), 120.0);
        if self.set.to_folder {
            w += button("dup_browse") + TARGET;
        }
        w > ui.available_width()
    }

    /// What to do with the marked pictures.
    fn actions(&mut self, ui: &mut Ui) {
        let two = self.two_lines(ui);
        let any = !self.marked.is_empty();
        let ready = any && self.idle() && (!self.set.to_folder || !self.set.target.trim().is_empty());
        let (mut run, mut browse, mut list, mut none) = (false, false, false, false);
        let mut marks = |ui: &mut Ui| {
            beside(ui, |ui| {
                ui.set_enabled(any);
                none = ui.button(tr("dup_unmark")).clicked;
                list = ui.button(tr("dup_list")).clicked;
            });
        };
        if two {
            look::footer(ui, &mut marks);
        }
        look::footer(ui, |ui| {
            run = look::main_button(ui, tr("dup_run"), ready).clicked;
            let w = look::combo_width(ui, &ACTIONS.map(tr), 120.0);
            ui.combo_box("dup_ui_action", tr(ACTIONS[usize::from(self.set.to_folder)]), w, |ui| {
                for (i, k) in ACTIONS.iter().enumerate() {
                    ui.selectable_value(&mut self.set.to_folder, i == 1, tr(k));
                }
            });
            if self.set.to_folder {
                browse = pick::available() && ui.button(tr("dup_browse")).clicked;
                let w = (ui.available_width() * 0.5).clamp(TARGET.min(ui.available_width()), 280.0);
                TextEdit::new(&mut self.set.target).width(w).show(ui);
            }
            if !two {
                marks(ui);
            }
        });
        if run {
            self.ask();
        }
        if browse {
            self.browse(PickFor::Target);
        }
        if none {
            self.unmark_all();
        }
        if list {
            let mut v: Vec<PathBuf> = self.search.iter().flat_map(|s| self.marked.iter().map(|&i| s.found.pics[i].path.clone())).collect();
            v.sort();
            self.out = Some(Outcome::List(v));
        }
    }
}

/// Turn of the chosen picture, for its way on the screen.
pub fn turn_of(m: Option<&Member>) -> Turn {
    m.map_or(Turn::NONE, |m| m.rel.turn)
}
