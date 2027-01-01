//! Small painting helpers on top of the toolkit: aligned text, crosses,
//! fixed-rect buttons. Font size comes from the style's layout.

use crate::theme;
use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::image::Image;
use guirust::paint::Painter;
use guirust::text::Family;
use guirust::ui::{Response, Sense, Ui};
use std::hash::Hash;
use std::sync::Arc;

const FAM: Family = Family::Proportional;

pub fn width(p: &Painter, s: &str) -> f32 {
    p.text_width(s, theme::l().font_size, FAM)
}

/// A hairline between the groups of a menu.
pub fn menu_line(ui: &mut Ui) {
    let r = ui.allocate(vec2(ui.available_width(), 7.0));
    let c = ui.style().border;
    ui.painter().rect(Rect::from_min_size(pos(r.left(), r.top() + 3.0), vec2(r.width(), 1.0)), 0.0, c);
}

/// Before the labels of a menu whose entries can have a tick: the room for it.
pub const TICK_ROOM: &str = "      ";

/// A menu entry, ticked if `on`.
pub fn menu_ticked(ui: &mut Ui, label: &str, key: &str, on: bool) -> Response {
    let out = ui.menu_item(&format!("{TICK_ROOM}{label}"), key);
    if on {
        let (c, x) = (ui.style().text, out.rect.left() + ui.style().padding.x);
        text_left(&ui.painter().clone(), x, out.rect.center().y, "✓", c);
    }
    out
}

/// Text starting at `x`, vertically centered on `cy`.
pub fn text_left(p: &Painter, x: f32, cy: f32, s: &str, c: Color) -> Rect {
    let fs = theme::l().font_size;
    let h = p.line_height(fs, FAM);
    p.text(pos(x, cy - h * 0.5), s, fs, FAM, c)
}

/// `text_left` within `max_w`: a longer text is cut and ends in "…".
pub fn text_elided(p: &Painter, x: f32, cy: f32, max_w: f32, s: &str, c: Color) -> Rect {
    if width(p, s) <= max_w {
        return text_left(p, x, cy, s, c);
    }
    // Longest prefix that fits with the ellipsis (binary search over char boundaries).
    let ends: Vec<usize> = s.char_indices().map(|(i, _)| i).skip(1).collect();
    let (mut lo, mut hi) = (0, ends.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(p, &format!("{}…", &s[..ends[mid - 1]])) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let cut = if lo == 0 { "…".to_string() } else { format!("{}…", &s[..ends[lo - 1]]) };
    text_left(p, x, cy, &cut, c)
}

/// Text ending at `right`, vertically centered on `cy`.
pub fn text_right(p: &Painter, right: f32, cy: f32, s: &str, c: Color) -> Rect {
    text_left(p, right - width(p, s), cy, s, c)
}

/// Text from the top-left corner.
pub fn text_top(p: &Painter, at: Pos, s: &str, c: Color) -> Rect {
    p.text(at, s, theme::l().font_size, FAM, c)
}

pub fn line_height(p: &Painter) -> f32 {
    p.line_height(theme::l().font_size, FAM)
}

/// An "x" of half-size `d`.
pub fn cross(p: &Painter, m: Pos, d: f32, w: f32, c: Color) {
    p.line(pos(m.x - d, m.y - d), pos(m.x + d, m.y + d), w, c);
    p.line(pos(m.x - d, m.y + d), pos(m.x + d, m.y - d), w, c);
}

pub struct Chip<'a> {
    pub text: &'a str,
    pub icon: Option<Arc<Image>>,
    pub fill: Option<Color>,
    pub hover: Option<Color>,
    pub color: Color,
    /// Text and icon centered (true) or from the left edge.
    pub center: bool,
}

/// A button at an exact rect: optional fill, hover fill, icon + text.
pub fn chip(ui: &mut Ui, r: Rect, salt: impl Hash, c: Chip) -> Response {
    let resp = ui.interact(r, ui.make_id(salt), Sense::CLICK);
    let lay = theme::l();
    let p = ui.painter().with_clip(r);
    let fill = if resp.hovered { c.hover.or(c.fill) } else { c.fill };
    if let Some(f) = fill {
        p.rect(r, lay.radius_button, f);
    }
    let isz = lay.icon_size;
    let iw = if c.icon.is_some() { isz + if c.text.is_empty() { 0.0 } else { lay.icon_gap } } else { 0.0 };
    let tw = width(&p, c.text);
    let mut x = if c.center { r.center().x - (iw + tw) * 0.5 } else { r.left() + lay.chip_pad_x };
    if let Some(img) = &c.icon {
        p.image(Rect::from_min_size(pos(x, r.center().y - isz * 0.5), vec2(isz, isz)), img, 255);
        x += iw;
    }
    text_left(&p, x, r.center().y, c.text, c.color);
    resp
}

/// Breadcrumb arrow: a band with a point of depth `a` on the right and, unless
/// `first`, a matching notch on the left, so neighbours interlock.
pub fn arrow_chip(ui: &mut Ui, r: Rect, (a, first): (f32, bool), salt: impl Hash, c: Chip) -> Response {
    let resp = ui.interact(r, ui.make_id(salt), Sense::CLICK);
    let p = ui.painter().clone();
    let Some(f) = (if resp.hovered { c.hover.or(c.fill) } else { c.fill }) else { return resp };
    let (text, color) = (c.text, c.color);
    let (x0, x1, t, b, cy) = (r.left(), r.right() - a, r.top(), r.bottom(), r.center().y);
    let n = if first { 0.0 } else { a };
    // Non-convex as a whole: painted as two convex halves split at the middle line.
    p.convex(vec![pos(x0, t), pos(x1, t), pos(x1 + a, cy), pos(x0 + n, cy)], f);
    p.convex(vec![pos(x0 + n, cy), pos(x1 + a, cy), pos(x1, b), pos(x0, b)], f);
    let tw = width(&p, text);
    let mid = (x0 + n + x1) * 0.5;
    text_left(&p.with_clip(r), (mid - tw * 0.5).max(x0 + n + 2.0), cy, text, color);
    resp
}
