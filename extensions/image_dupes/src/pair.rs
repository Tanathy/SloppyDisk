//! The chosen picture against the one that stays, or the variant it is a copy of: beside each other, or on top of each
//! other with a line between them; a loupe shows the same detail of both.

use crate::groups::{Kind, Member};
use crate::results::{file_name, fit, kind_text, turn_of, toggle};
use crate::scan::{self, lock, Pic};
use crate::turn::Turn;
use crate::view::View;
use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::image::Image;
use guirust::paint::Painter;
use guirust::ui::{Sense, Ui};
use guirust::window::CursorIcon;
use sc_api::{look, tr, Outcome};
use sc_base::image::Picture;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Longest side of what is drawn; the loupe looks at the whole picture.
const SHOWN: u32 = 1600;
/// Side of a loupe, in points.
const LOUPE: f32 = 190.0;

/// A picture and how it is turned.
type Key = (PathBuf, Turn);

struct Big {
    key: Key,
    shown: Arc<Image>,
    full: Arc<Picture>,
}

pub struct Pair {
    ready: Vec<Big>,
    asked: Vec<Key>,
    /// From the threads; a picture that could not be read brings nothing.
    arrived: Arc<Mutex<Vec<Big>>>,
    /// Where the line is, 0..1 of the picture.
    line: f32,
    /// The last details cut out, by picture, place and size.
    lenses: Vec<(LensKey, Arc<Image>)>,
    /// Height of what is written under the pictures, last frame.
    text_h: f32,
}

type LensKey = (Key, [i32; 4], usize);

impl Default for Pair {
    fn default() -> Self {
        Pair { ready: Vec::new(), asked: Vec::new(), arrived: Arc::default(), line: 0.5, lenses: Vec::new(), text_h: 150.0 }
    }
}

impl Pair {
    /// Keeps the pictures of `want`, reads those that are not there.
    fn load(&mut self, want: &[Key]) {
        self.ready.append(&mut lock(&self.arrived));
        self.ready.retain(|b| want.contains(&b.key));
        self.asked.retain(|k| want.contains(k));
        for k in want {
            if self.asked.contains(k) {
                continue;
            }
            self.asked.push(k.clone());
            let (k, arrived) = (k.clone(), self.arrived.clone());
            std::thread::spawn(move || {
                let Some(img) = scan::open(&k.0) else { return };
                let full = k.1.image(img).to_rgba();
                let image = |p: &Picture| Arc::new(Image::from_rgba(p.width() as usize, p.height() as usize, p.data()));
                let shown = if full.width().max(full.height()) > SHOWN { image(&full.thumbnail(SHOWN, SHOWN)) } else { image(&full) };
                lock(&arrived).push(Big { key: k, shown, full: Arc::new(full) });
                (sc_api::host().request_repaint)();
            });
        }
    }

    #[cfg(test)]
    pub fn is_ready(&self, n: usize) -> bool {
        self.ready.len() == n
    }

    #[cfg(test)]
    pub fn line(&self) -> f32 {
        self.line
    }

    #[cfg(test)]
    pub fn lenses(&self) -> usize {
        self.lenses.len()
    }

    fn get(&self, k: &Key) -> Option<&Big> {
        self.ready.iter().find(|b| b.key == *k)
    }

    /// `n` × `n` pixels of what is `area` (0..1) of the picture, not smoothed.
    fn lens(&mut self, k: &Key, area: Rect, n: usize) -> Option<Arc<Image>> {
        let full = self.get(k)?.full.clone();
        let (w, h) = (full.width() as f32, full.height() as f32);
        let px = [area.left() * w, area.top() * h, area.right() * w, area.bottom() * h];
        let key = (k.clone(), px.map(|v| v.round() as i32), n);
        if let Some(l) = self.lenses.iter().find(|l| l.0 == key) {
            return Some(l.1.clone());
        }
        let mut out = Vec::with_capacity(n * n * 4);
        for y in 0..n {
            for x in 0..n {
                let at = |i: usize, from: f32, to: f32| (from + (i as f32 + 0.5) / n as f32 * (to - from)).floor();
                let (sx, sy) = (at(x, px[0], px[2]), at(y, px[1], px[3]));
                let inside = sx >= 0.0 && sy >= 0.0 && sx < w && sy < h;
                out.extend(if inside { full.get(sx as u32, sy as u32) } else { [0, 0, 0, 255] });
            }
        }
        let img = Arc::new(Image::from_rgba(n, n, &out));
        self.lenses.push((key, img.clone()));
        if self.lenses.len() > 4 {
            self.lenses.remove(0);
        }
        Some(img)
    }
}

/// The picture as it is drawn, its place, and which file it is.
struct Side {
    key: Key,
    img: Option<Arc<Image>>,
    /// Width and height the way it is turned.
    size: (f32, f32),
}

fn turned(p: &Pic, t: Turn) -> (f32, f32) {
    if t.0 & 1 != 0 { (p.h as f32, p.w as f32) } else { (p.w as f32, p.h as f32) }
}

/// The place of a part (0..1) of what is at `r`.
fn part(r: Rect, a: [f32; 4]) -> Rect {
    let at = |x: f32, y: f32| pos(r.left() + x * r.width(), r.top() + y * r.height());
    Rect::from_min_max(at(a[0], a[1]), at(a[2], a[3]))
}

/// A thin frame that stands out from light and dark pictures alike.
fn frame(p: &Painter, r: Rect, c: Color) {
    p.stroke(r.expand(1.0), 0.0, 1.0, Color::rgba(0, 0, 0, 170));
    p.stroke(r, 0.0, 1.0, c);
}

/// Everything at `r` but `a` darkened.
fn darken(p: &Painter, r: Rect, a: Rect) {
    let c = Color::rgba(0, 0, 0, 165);
    for d in [Rect::from_min_max(r.min, pos(r.right(), a.top())), Rect::from_min_max(pos(r.left(), a.bottom()), r.max), Rect::from_min_max(pos(r.left(), a.top()), pos(a.left(), a.bottom())), Rect::from_min_max(pos(a.right(), a.top()), pos(r.right(), a.bottom()))] {
        if d.is_positive() {
            p.rect(d, 0.0, c);
        }
    }
}

impl View {
    pub fn pair_part(&mut self, ui: &mut Ui) {
        let Some(&gi) = self.shown.get(self.at.0) else { return };
        let two = self.at.1 > 0;
        look::bar(ui, |ui| {
            ui.set_enabled(two);
            for (on, key) in [(false, "dup_side_by_side"), (true, "dup_divider")] {
                if toggle(ui, self.set.divider == on, tr(key)) {
                    self.set.divider = on;
                }
            }
            ui.set_enabled(true);
            if toggle(ui, self.set.loupe, tr("dup_loupe")) {
                self.set.loupe = !self.set.loupe;
            }
        });
        let gap = ui.style().tile_gap;
        ui.add_space(-gap);
        look::card_fill(ui, 0.0, look::INSET * 0.5, |ui| {
            let all = ui.available_rect();
            let text_h = self.pair.text_h.min(all.height() * 0.6);
            let canvas = Rect::from_min_max(all.min, pos(all.right(), all.bottom() - text_h - 6.0));
            ui.scope_at(canvas, "canvas", |ui| self.canvas(ui, gi, canvas));
            ui.allocate(canvas.size());
            let rest = ui.available_rect();
            ui.scope_at(rest, "texts", |ui| look::scroll(ui, "dup_ui_texts", |ui| self.texts(ui, gi)));
        });
    }

    fn canvas(&mut self, ui: &mut Ui, gi: usize, r: Rect) {
        let Some(s) = &self.search else { return };
        let g = &self.all[gi];
        let m = self.at.1.checked_sub(1).and_then(|k| g.members.get(k));
        let turn = turn_of(m);
        let key = |i: usize, t: Turn| (s.found.pics[i].path.clone(), t);
        let base = m.and_then(|m| m.of).unwrap_or(g.kept);
        let mut want = vec![key(base, Turn::NONE)];
        want.extend(m.map(|m| key(m.pic, turn)));
        self.pair.load(&want);
        let side = |i: usize, t: Turn| {
            let k = key(i, t);
            // Until it is read the small one stands there, when it lies the right way.
            let img = self.pair.get(&k).map(|b| b.shown.clone()).or_else(|| s.thumbs[i].clone().filter(|_| t == Turn::NONE));
            Side { key: k, img, size: turned(&s.found.pics[i], t) }
        };
        let kept = side(base, Turn::NONE);
        let Some(m) = m else {
            let at = fit(r, kept.size.0, kept.size.1);
            return self.draw_one(ui, r, at, &kept);
        };
        let other = side(m.pic, turn);
        let (kind, regions) = (m.rel.kind, m.rel.regions.clone());
        if self.set.divider {
            self.on_top(ui, r, [&kept, &other], kind, &regions);
        } else {
            self.beside_each_other(ui, r, [&kept, &other], kind, &regions);
        }
    }

    fn draw_one(&mut self, ui: &Ui, clip: Rect, at: Rect, s: &Side) {
        self.draw(ui, at, s);
        let resp = ui.interact(at, ui.make_id("one"), Sense::CLICK);
        if resp.double_clicked {
            self.out = Some(Outcome::View(s.key.0.clone()));
        }
        if self.set.loupe && resp.hovered {
            self.loupe(ui, clip, &[(s, at, [0.0, 0.0, 1.0, 1.0])], at, false);
        }
    }

    fn draw(&self, ui: &Ui, at: Rect, s: &Side) {
        if let Some(img) = &s.img {
            ui.painter().image(at, img, 255);
        }
    }

    /// What of each picture shows the same: (of the one kept, of the other one).
    fn shared(kind: Kind, regions: &[[f32; 4]]) -> [[f32; 4]; 2] {
        const ALL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
        match (kind, regions.first()) {
            (Kind::Part, Some(r)) => [*r, ALL],
            (Kind::Whole, Some(r)) => [ALL, *r],
            _ => [ALL, ALL],
        }
    }

    fn beside_each_other(&mut self, ui: &Ui, r: Rect, sides: [&Side; 2], kind: Kind, regions: &[[f32; 4]]) {
        let gap = 6.0;
        // The way that shows them larger.
        let (w, h) = ((r.width() - gap) / 2.0, (r.height() - gap) / 2.0);
        let across = [Rect::from_min_size(r.min, vec2(w, r.height())), Rect::from_min_size(pos(r.left() + w + gap, r.top()), vec2(w, r.height()))];
        let down = [Rect::from_min_size(r.min, vec2(r.width(), h)), Rect::from_min_size(pos(r.left(), r.top() + h + gap), vec2(r.width(), h))];
        let place = |c: &[Rect; 2]| [0, 1].map(|i| fit(c[i], sides[i].size.0, sides[i].size.1));
        let area = |c: &[Rect; 2]| place(c).iter().map(|r| r.width() * r.height()).fold(f32::MAX, f32::min);
        let at = place(if area(&across) >= area(&down) { &across } else { &down });
        let c = sc_api::palette();
        let same = View::shared(kind, regions);
        let mut over = None;
        for i in 0..2 {
            self.draw(ui, at[i], sides[i]);
            if same[i] != [0.0, 0.0, 1.0, 1.0] {
                darken(ui.painter(), at[i], part(at[i], same[i]));
            }
            if kind == Kind::Differs {
                regions.iter().for_each(|a| frame(ui.painter(), part(at[i], *a), c.warn));
            }
            let resp = ui.interact(at[i], ui.make_id(("side", i)), Sense::CLICK);
            if resp.double_clicked {
                self.out = Some(Outcome::View(sides[i].key.0.clone()));
            }
            if resp.hovered {
                over = Some(i);
            }
        }
        if let Some(i) = over.filter(|_| self.set.loupe) {
            self.loupe(ui, r, &[(sides[0], at[0], same[0]), (sides[1], at[1], same[1])], part(at[i], same[i]), false);
        }
    }

    /// The same places on each other: left of the line the one kept, right of it the other.
    fn on_top(&mut self, ui: &Ui, r: Rect, sides: [&Side; 2], kind: Kind, regions: &[[f32; 4]]) {
        let same = View::shared(kind, regions);
        // The whole one fills the place, the cut-out lies on its part of it.
        let whole = usize::from(kind == Kind::Whole);
        let at = fit(r, sides[whole].size.0, sides[whole].size.1);
        let both = part(at, same[whole]);
        let places = if whole == 0 { [at, both] } else { [both, at] };
        let resp = ui.interact(at, ui.make_id("line"), Sense::CLICK_AND_DRAG);
        if resp.double_clicked {
            let left = ui.input().pointer.is_some_and(|p| p.x < both.left() + self.pair.line * both.width());
            self.out = Some(Outcome::View(sides[usize::from(!left)].key.0.clone()));
        }
        if let (true, Some(p)) = (resp.pressed, ui.input().pointer) {
            self.pair.line = ((p.x - both.left()) / both.width().max(1.0)).clamp(0.0, 1.0);
        }
        if resp.hovered {
            ui.set_cursor_icon(CursorIcon::EwResize);
        }
        let x = both.left() + self.pair.line * both.width();
        self.draw(ui, at, sides[whole]);
        if kind != Kind::Differs && both != at {
            darken(ui.painter(), at, both);
        }
        let p = ui.painter();
        for (i, half) in [Rect::from_min_max(both.min, pos(x, both.bottom())), Rect::from_min_max(pos(x, both.top()), both.max)].into_iter().enumerate() {
            if let (Some(img), true) = (&sides[i].img, half.is_positive()) {
                p.with_clip(half.intersect(p.clip())).image(places[i], img, 255);
            }
        }
        if kind == Kind::Differs {
            regions.iter().for_each(|a| frame(p, part(at, *a), sc_api::palette().warn));
        }
        p.vline(x - 1.0, both.top(), both.bottom(), 1.0, Color::rgba(0, 0, 0, 170));
        p.vline(x, both.top(), both.bottom(), 1.0, Color::WHITE);
        if self.set.loupe && resp.hovered && !resp.pressed {
            self.loupe(ui, r, &[(sides[0], places[0], same[0]), (sides[1], places[1], same[1])], both, true);
        }
    }

    /// The detail under the pointer from every picture, at the pixels of the finest one. `on`
    /// is what the pointer is over; `together`: side by side at the pointer.
    fn loupe(&mut self, ui: &Ui, clip: Rect, sides: &[(&Side, Rect, [f32; 4])], on: Rect, together: bool) {
        let Some(p) = ui.input().pointer else { return };
        let (u, v) = ((p.x - on.left()) / on.width().max(1.0), (p.y - on.top()) / on.height().max(1.0));
        let n = (LOUPE * ui.scale()).round();
        // The share of the common part that fits into the loupe, by the picture with the most pixels.
        let pixels = |s: &(&Side, Rect, [f32; 4])| (s.0.size.0 * (s.2[2] - s.2[0]), s.0.size.1 * (s.2[3] - s.2[1]));
        let finest = sides.iter().map(pixels).fold((1.0f32, 1.0f32), |a, b| if b.0 > a.0 { b } else { a });
        let (du, dv) = (n / finest.0, n / finest.1);
        for (i, (s, at, a)) in sides.iter().enumerate() {
            let (w, h) = (a[2] - a[0], a[3] - a[1]);
            let area = Rect::from_center_size(pos(a[0] + u * w, a[1] + v * h), vec2(du * w, dv * h));
            let Some(img) = self.pair.lens(&s.key, area, n as usize) else { continue };
            let c = if together { pos(p.x + (i as f32 - 0.5) * (LOUPE + 4.0), p.y) } else { let r = part(*at, *a); pos(r.left() + u * r.width(), r.top() + v * r.height()) };
            // Whole within the pictures' place; two at the pointer stay side by side.
            let (left, right) = if together { (clip.left() + i as f32 * (LOUPE + 4.0), clip.right() - (1 - i) as f32 * (LOUPE + 4.0)) } else { (clip.left(), clip.right()) };
            let hold = |v: f32, lo: f32, hi: f32| v.min(hi - LOUPE * 0.5).max(lo + LOUPE * 0.5);
            let r = Rect::from_center_size(Pos { x: hold(c.x, left, right), y: hold(c.y, clip.top(), clip.bottom()) }, vec2(LOUPE, LOUPE));
            ui.painter().image(r, &img, 255);
            frame(ui.painter(), r, ui.style().border);
        }
    }

    /// What the two are, under them.
    fn texts(&mut self, ui: &mut Ui, gi: usize) {
        let Some(s) = &self.search else { return };
        let g = &self.all[gi];
        let m = self.at.1.checked_sub(1).and_then(|k| g.members.get(k));
        let pics = &s.found.pics;
        let c = sc_api::palette();
        let px = |i: usize| u64::from(pics[i].w) * u64::from(pics[i].h);
        let kind = |m: &Member| {
            let of = m.of.map(|o| file_name(&pics[o].path));
            format!("{}, {:.6}", kind_text(m, of, (px(m.pic), px(m.of.unwrap_or(g.kept)))), m.rel.score)
        };
        let base = m.and_then(|m| m.of).unwrap_or(g.kept);
        let columns = [Some((base, if base == g.kept { tr("dup_kept").to_string() } else { String::new() }, None)), m.map(|m| (m.pic, kind(m), Some(m)))];
        let (mut show, mut mark, mut keep) = (None, None, None);
        let h = ui.columns(2, |ui| {
            for (ui, col) in ui.iter_mut().zip(columns) {
                let Some((i, what, m)) = col else { continue };
                let p = &pics[i];
                let marked = self.marked.contains(&i);
                ui.style_mut().spacing.y = 2.0;
                ui.label_wrapped_color(&file_name(&p.path), if marked { c.marked } else { c.text });
                ui.label_wrapped_color(&p.path.parent().map(|d| d.display().to_string()).unwrap_or_default(), c.text_dim);
                ui.label_wrapped_color(&format!("{} × {}, {}, {}", p.w, p.h, sc_api::fmt_size(p.bytes), p.format), c.text_dim);
                if let Some(t) = p.modified {
                    ui.label_wrapped_color(&sc_base::time::Local::at(t).format("%Y-%m-%d %H:%M"), c.text_dim);
                }
                if !what.is_empty() {
                    ui.label_wrapped_color(&what, if m.is_some_and(|m| !m.rel.kind.is_copy()) { c.warn } else { c.text });
                }
                ui.style_mut().spacing.y = 6.0;
                ui.horizontal(|ui| {
                    if m.is_some() && !self.stays(i) {
                        let mut on = marked;
                        if ui.checkbox(&mut on, tr("dup_mark")).changed {
                            mark = Some((i, on));
                        }
                    }
                    if m.is_some() && ui.button(tr("dup_keep")).clicked {
                        keep = Some(i);
                    }
                    if ui.button(tr("dup_show")).clicked {
                        show = p.path.parent().map(PathBuf::from);
                    }
                });
            }
            ui.iter().map(|u| u.min_rect().height()).fold(0.0, f32::max)
        });
        if (h - self.pair.text_h).abs() > 0.5 {
            self.pair.text_h = h;
            ui.request_repaint();
        }
        if let Some(d) = show {
            self.out = Some(Outcome::Navigate(d));
        }
        if let Some((i, on)) = mark {
            self.mark(i, on);
        }
        if let Some(i) = keep {
            self.keep(i);
        }
    }
}
