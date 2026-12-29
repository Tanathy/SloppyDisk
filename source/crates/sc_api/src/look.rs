//! The look shared by the app's windows and the extensions' views: everything stands on
//! cards, `Style::tile_gap` apart and from the window's edge.

use guirust::geom::{pos, vec2, Color, Rect};
use guirust::text::Family;
use guirust::ui::{Button, Response, ScrollArea, Sense, Ui, Window};
use guirust::Margins;

/// Space between texts side by side.
pub const GAP: f32 = 10.0;
/// Label column of `row`.
pub const LABEL: f32 = 110.0;
/// Distance of a table's first and last cell from the card's edges (`Table::inset`): as
/// far in as the labels of `row` on a card.
pub const INSET: f32 = CARD + 8.0;
const CARD: f32 = 6.0;

const TILE_PAD: guirust::geom::Vec2 = vec2(12.0, 8.0);

/// Title at the top of the card that follows right after it; `actions` go to its right
/// edge, right to left: buttons fill it up to the edges, a text needs `INSET` before it.
pub fn heading<R>(ui: &mut Ui, title: &str, actions: impl FnOnce(&mut Ui) -> R) -> R {
    let (fs, c, fill, h) = (ui.style().font_size, ui.style().text, ui.style().surface[1], ui.style().row_height);
    let r = ui.allocate(vec2(ui.available_width(), h + CARD));
    let p = ui.painter().clone();
    p.rect(r, 0.0, fill);
    let row = Rect::from_min_max(pos(r.left() + INSET, r.top()), r.max);
    let th = p.line_height(fs, Family::Strong);
    p.text_elided(pos(row.left(), row.center().y - th * 0.5), title, fs, Family::Strong, c);
    let out = ui.scope_at(row, ("heading", title), |ui| tall(ui, |ui| ui.right_to_left(actions)));
    let gap = ui.style().spacing.y;
    ui.add_space(-gap);
    out
}

/// `heading` with a text at its right end.
pub fn heading_text(ui: &mut Ui, title: &str, text: &str) {
    heading(ui, title, |ui| {
        ui.add_space(INSET);
        ui.label_dim(text);
    });
}

/// Controls on a card without a margin: they are as tall as a `heading` and fill it.
fn tall<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    let h = ui.style().row_height + CARD;
    of_height(ui, h, |ui| on_card(ui, f))
}

/// Buttons and fields `h` high.
pub fn of_height<R>(ui: &mut Ui, h: f32, f: impl FnOnce(&mut Ui) -> R) -> R {
    let was = std::mem::replace(&mut ui.style_mut().row_height, h);
    let out = f(ui);
    ui.style_mut().row_height = was;
    out
}

/// Gap between buttons and fields side by side, for sums of their widths.
pub fn control_gap(ui: &Ui) -> f32 {
    ui.style().control_gap.unwrap_or(ui.style().spacing.x)
}

/// A strip of nothing but buttons and fields: they fill it up to the edges. Those that do
/// not fit go to the next line.
pub fn bar<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    ui.tile_m(Margins::same(0.0), |ui| tall(ui, |ui| {
        let gap = control_gap(ui);
        let was = std::mem::replace(&mut ui.style_mut().spacing.y, gap);
        let out = ui.horizontal(f);
        ui.style_mut().spacing.y = was;
        out
    }))
}

/// Height `heading` takes.
pub fn heading_height(ui: &Ui) -> f32 {
    ui.style().row_height + CARD
}

/// Second line of a `heading`, for actions with no room beside the title.
pub fn heading_line<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    let out = bar(ui, f);
    let gap = ui.style().tile_gap;
    ui.add_space(-gap);
    out
}

/// Ends a `heading` that no card follows.
pub fn heading_end(ui: &mut Ui) {
    let gap = ui.style().tile_gap;
    ui.add_space(gap);
}

/// What follows is as far as from a card, not as rows on one.
pub fn follow(ui: &mut Ui) {
    let gap = ui.style().tile_gap - ui.style().spacing.y;
    ui.add_space(gap);
}

/// A page over the space that is left.
pub fn scroll<R>(ui: &mut Ui, salt: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    ScrollArea::vertical().id(salt).show(ui, f).inner
}

/// A text value in a setting row, centred on the label like a control would be; one
/// longer than its row wraps.
pub fn value(ui: &mut Ui, text: &str) {
    let c = ui.style().text;
    value_color(ui, text, c);
}

/// `value` in a colour of its own.
pub fn value_color(ui: &mut Ui, text: &str, c: Color) {
    let (h, fs, w) = (ui.style().row_height, ui.style().font_size, ui.available_width());
    let lines = ui.wrap(text, fs, w);
    let th = ui.painter().line_height(fs, Family::Proportional);
    let r = ui.allocate(vec2(w, h + lines.len().saturating_sub(1) as f32 * th));
    for (i, l) in lines.iter().enumerate() {
        ui.painter().text(pos(r.left(), r.top() + (h - th) * 0.5 + i as f32 * th), l, fs, Family::Proportional, c);
    }
}

/// Controls on a card, also where those around it take the cards' colour.
pub fn on_card<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    let s = ui.style().surface;
    // Halfway between the card and the lit control.
    let half = |a: u8, b: u8| ((a as u16 + b as u16) / 2) as u8;
    ui.style_mut().surface[2] = Color::rgba(half(s[1].r, s[3].r), half(s[1].g, s[3].g), half(s[1].b, s[3].b), 255);
    let out = f(ui);
    ui.style_mut().surface[2] = s[2];
    out
}

/// Setting rows on a card.
pub fn card<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    card_m(ui, CARD, f)
}

/// A card with `pad` inside, none for a table (see `INSET`).
pub fn card_m<R>(ui: &mut Ui, pad: f32, f: impl FnOnce(&mut Ui) -> R) -> R {
    ui.tile_m(Margins { left: pad, top: pad, right: pad, bottom: pad }, |ui| on_card(ui, f))
}

/// `section`s side by side; their cards are as tall as the tallest.
pub fn sections(ui: &mut Ui, titles: &[&str], mut f: impl FnMut(&mut Ui, usize)) {
    let (gutter, tile_pad) = (ui.style().gutter, ui.style().tile_pad);
    let (fill, radius) = (ui.style().surface[1], ui.style().tile_radius);
    {
        let mut st = ui.style_mut();
        (st.gutter, st.tile_pad) = (crate::layout().gap, vec2(CARD, CARD));
    }
    let under = ui.painter().mark();
    let rects = ui.columns(titles.len(), |cols| {
        let mut out = Vec::new();
        for (i, ui) in cols.iter_mut().enumerate() {
            heading(ui, titles[i], |_| {});
            let top = ui.cursor().y;
            ui.card(Color::rgba(0, 0, 0, 0), |ui| on_card(ui, |ui| f(ui, i)));
            out.push(Rect::from_min_max(pos(ui.min_rect().left(), top), ui.min_rect().max));
        }
        out
    });
    let bottom = rects.iter().map(|r| r.bottom()).fold(0.0, f32::max);
    for r in rects {
        ui.painter().surface_at(under, Rect::from_min_max(r.min, pos(r.right(), bottom)), radius, fill, None);
    }
    (ui.style_mut().gutter, ui.style_mut().tile_pad) = (gutter, tile_pad);
    follow(ui);
}

/// A card over the space that is left, except for `below` at the bottom; `pad` inside,
/// none for a table (see `INSET`).
pub fn card_fill<R>(ui: &mut Ui, below: f32, pad: f32, f: impl FnOnce(&mut Ui) -> R) -> R {
    let mut r = ui.available_rect();
    r.max.y = (r.max.y - below).max(r.min.y + ui.style().row_height * 2.0);
    ui.scope_at(r, "card_fill", |ui| ui.tile_fill_m(Margins { left: pad, top: pad, right: pad, bottom: pad }, |ui| on_card(ui, f)))
}

/// Loose text or controls, on a card of their own.
pub fn strip<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    card(ui, |ui| full(ui, f))
}

/// What a dialog says and asks, on one card above its `footer`.
pub fn body<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    card_m(ui, INSET, f)
}

pub fn section<R>(ui: &mut Ui, title: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    heading(ui, title, |_| {});
    card(ui, f)
}

/// Label and control in a card, the controls in one column.
pub fn row<R>(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    ui.form_row(label, LABEL, f)
}

/// Controls side by side in a card, aligned with the labels of `row`.
pub fn line<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    full(ui, |ui| ui.horizontal(f))
}

/// The whole width of a card, from where the labels of `row` start.
pub fn full<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    let gap = ui.style().label_gap;
    ui.style_mut().label_gap = 0.0;
    let out = ui.form_row("", 0.0, |ui| {
        ui.style_mut().label_gap = gap;
        f(ui)
    });
    ui.style_mut().label_gap = gap;
    out
}

/// The page's tabs, a point apart; the open one is lighter. True when it changed.
pub fn tabs(ui: &mut Ui, salt: &str, selected: &mut usize, titles: &[&str]) -> bool {
    let (card, on) = (ui.style().surface[1], ui.style().active_bg);
    let changed = tab_row(ui, salt, selected, titles, 12.0, Some(card), on);
    follow(ui);
    changed
}

/// Tabs of the second level, without a background; the open one is one shape with the
/// card that comes right after it.
pub fn sub_tabs(ui: &mut Ui, salt: &str, selected: &mut usize, titles: &[&str]) -> bool {
    let on = ui.style().surface[1];
    let changed = tab_row(ui, salt, selected, titles, 10.0, None, on);
    let gap = ui.style().spacing.y;
    ui.add_space(-gap);
    changed
}

fn tab_row(ui: &mut Ui, salt: &str, selected: &mut usize, titles: &[&str], pad: f32, fill: Option<Color>, on: Color) -> bool {
    let (w, h) = (ui.available_width(), ui.style().row_height + 4.0);
    let (fs, text, dim, hover) = (ui.style().font_size, ui.style().text, ui.style().text_dim, ui.style().hover);
    let p = ui.painter().clone();
    let th = p.line_height(fs, Family::Proportional);
    // Tabs that do not fit go to the next line.
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let mut place = Vec::with_capacity(titles.len());
    for t in titles {
        let tw = (p.text_width(t, fs, Family::Proportional) + pad * 2.0).ceil().min(w);
        if x > 0.0 && x + tw > w {
            (x, y) = (0.0, y + h + 1.0);
        }
        place.push(Rect::from_min_size(pos(x, y), vec2(tw, h)));
        x += tw + 1.0;
    }
    let bar = ui.allocate(vec2(w, y + h));
    let mut changed = false;
    for (i, (t, at)) in titles.iter().zip(place).enumerate() {
        let r = at.translate(vec2(bar.left(), bar.top()));
        let resp = ui.interact(r, ui.make_id((salt, "tab", i)), Sense::CLICK);
        if resp.clicked && *selected != i {
            *selected = i;
            changed = true;
        }
        let open = *selected == i;
        if let Some(c) = if open { Some(on) } else if resp.hovered { Some(hover) } else { fill } {
            p.rect(r, 0.0, c);
        }
        p.text(pos(r.left() + pad, r.center().y - th * 0.5), t, fs, Family::Proportional, if open { text } else { dim });
    }
    changed
}

/// Width of a combo box that shows any of `texts` whole: at least `least`, at most what is left of the line.
pub fn combo_width(ui: &Ui, texts: &[&str], least: f32) -> f32 {
    // The arrow takes 22.
    let around = ui.style().input_padding.x + 22.0 + 2.0;
    texts.iter().map(|t| (ui.text_size(&(*t).into()).0 + around).ceil()).fold(least, f32::max).min(ui.available_width().max(least))
}

/// Width of a table column that shows any of `texts` whole: at least `least`.
pub fn column_width(ui: &Ui, texts: &[&str], least: f32) -> f32 {
    let pad = ui.style().input_padding.x;
    let around = pad + pad.max(INSET) + 2.0;
    texts.iter().map(|t| (ui.text_size(&(*t).into()).0 + around).ceil()).fold(least, f32::max)
}

/// The one main action of a view or dialog: lighter than the other buttons.
pub fn main_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    Button::new(text).primary().enabled(enabled).show(ui)
}

/// Height `footer` takes with the gap above it, for the `below` of `card_fill`.
pub fn footer_height(ui: &Ui) -> f32 {
    ui.style().tile_gap + ui.style().row_height + CARD
}

/// The buttons that end a page or dialog, right to left: the main one first. They fill
/// the strip up to the edges; a text at its left end needs `INSET` before it.
pub fn footer<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    let rows = footer_rows(ui, 1);
    ui.scope_at(rows[0], "footer", |ui| tall(ui, |ui| ui.right_to_left(f)))
}

/// The card of a footer and the places of its `n` lines.
fn footer_rows(ui: &mut Ui, n: usize) -> Vec<Rect> {
    let (h, gap, fill) = (ui.style().row_height + CARD, control_gap(ui), ui.style().surface[1]);
    let r = ui.allocate(vec2(ui.available_width(), n as f32 * (h + gap) - gap));
    ui.painter().rect(r, 0.0, fill);
    follow(ui);
    (0..n).map(|k| Rect::from_min_size(pos(r.left(), r.top() + k as f32 * (h + gap)), vec2(r.width(), h))).collect()
}

/// The buttons that end a page, by text and whether they can be pressed, the main one
/// first (at the right edge); those that do not fit go to the next line. Returns the
/// clicked one.
pub fn buttons(ui: &mut Ui, items: &[(&str, bool)]) -> Option<usize> {
    let (w, gap, pad) = (ui.available_width(), control_gap(ui), ui.style().padding.x * 2.0);
    let mut lines: Vec<(f32, Vec<usize>)> = Vec::new();
    for (i, (text, _)) in items.iter().enumerate() {
        let bw = ui.text_size(&(*text).into()).0 + pad + gap;
        match lines.last_mut() {
            Some((used, l)) if *used + bw - gap <= w => {
                *used += bw;
                l.push(i);
            }
            _ => lines.push((bw, vec![i])),
        }
    }
    let mut clicked = None;
    let rows = footer_rows(ui, lines.len());
    for (k, ((_, line), row)) in lines.iter().zip(rows).enumerate() {
        ui.scope_at(row, ("footer", k), |ui| tall(ui, |ui| ui.right_to_left(|ui| {
            for &i in line {
                let (text, enabled) = items[i];
                let r = if i == 0 { main_button(ui, text, enabled) } else { Button::new(text).enabled(enabled).show(ui) };
                if r.clicked {
                    clicked = Some(i);
                }
            }
        })));
    }
    clicked
}

/// A dialog's field: its label above it, over the whole width.
pub fn field<R>(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    let gap = ui.style().spacing.y;
    ui.label_dim(label);
    ui.add_space(4.0 - gap);
    let out = f(ui);
    ui.add_space(8.0 - gap);
    out
}

/// A dialog in the look of the settings pages: the toolkit fills a window with the
/// colour of its buttons, here it is the page's.
pub fn dialog<R>(ui: &mut Ui, win: Window, f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    let surface = ui.style().surface;
    ui.style_mut().surface[2] = surface[0];
    let out = win.show(ui, |ui| {
        ui.style_mut().surface[2] = surface[1];
        f(ui)
    });
    ui.style_mut().surface = surface;
    out
}

/// `items` in two columns of tiles; the tiles of a row are as tall as the taller one.
pub fn tiles<T>(ui: &mut Ui, items: &[T], f: impl FnMut(&mut Ui, &T)) {
    tile_grid(ui, items, 2, |_| false, f);
}

/// `tiles` in `n` columns, the `selected` ones lighter. Returns the clicked one.
pub fn tile_grid<T>(ui: &mut Ui, items: &[T], n: usize, selected: impl Fn(&T) -> bool, mut f: impl FnMut(&mut Ui, &T)) -> Option<usize> {
    let mut clicked = None;
    let (gutter, pad, spacing) = (ui.style().gutter, ui.style().tile_pad, ui.style().spacing.y);
    let (fill, chosen, radius) = (ui.style().surface[1], ui.style().active_bg, ui.style().tile_radius);
    // As between the panels of the main window.
    let tile_gap = crate::layout().gap;
    for (line, row) in items.chunks(n).enumerate() {
        {
            let mut st = ui.style_mut();
            (st.gutter, st.tile_pad) = (tile_gap, TILE_PAD);
        }
        let under = ui.painter().mark();
        let rects = ui.columns(n, |cols| {
            let mut out = Vec::new();
            for (ui, item) in cols.iter_mut().zip(row) {
                ui.card(Color::rgba(0, 0, 0, 0), |ui| on_card(ui, |ui| f(ui, item)));
                out.push(ui.min_rect());
            }
            out
        });
        let bottom = rects.iter().map(|r| r.bottom()).fold(0.0, f32::max);
        for (i, (r, item)) in rects.into_iter().zip(row).enumerate() {
            let r = Rect::from_min_max(r.min, pos(r.right(), bottom));
            ui.painter().surface_at(under, r, radius, if selected(item) { chosen } else { fill }, None);
            let at = line * n + i;
            if ui.interact(r, ui.make_id(("tile", at)), Sense::CLICK).clicked {
                clicked = Some(at);
            }
        }
        let mut st = ui.style_mut();
        (st.gutter, st.tile_pad) = (gutter, pad);
        drop(st);
        ui.add_space(tile_gap - spacing);
    }
    // What follows is as far from the last tile as from a card.
    if !items.is_empty() {
        let gap = ui.style().tile_gap;
        ui.add_space(gap - tile_gap);
    }
    clicked
}

/// First line of a tile: `name` in bold, `info` dim after it, `actions` at the right edge.
pub fn tile_title(ui: &mut Ui, name: &str, info: &str, actions: impl FnOnce(&mut Ui)) {
    let (h, fs, text, dim) = (ui.style().row_height, ui.style().font_size, ui.style().text, ui.style().text_dim);
    let r = ui.allocate(vec2(ui.available_width(), h));
    let used = ui.scope_at(r, ("tile_title", name), |ui| {
        ui.right_to_left(|ui| {
            actions(ui);
            ui.min_rect().width()
        })
    });
    let size = (fs * 1.1).round();
    let th = ui.painter().line_height(size, Family::Strong);
    let p = ui.painter().with_clip(Rect::from_min_max(r.min, pos((r.right() - used - 6.0).max(r.left()), r.bottom())));
    let at = p.text_elided(pos(r.left(), r.center().y - th * 0.5), name, size, Family::Strong, text);
    if !info.is_empty() {
        let x = at.right() + 8.0;
        let ih = p.line_height(fs, Family::Proportional);
        p.text_elided(pos(x, r.center().y - ih * 0.5), info, fs, Family::Proportional, dim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::testing::Harness;

    #[derive(Default)]
    struct T(Vec<(f32, f32)>);
    impl guirust::App for T {
        fn update(&mut self, f: &mut guirust::Frame) {
            f.central_panel(0.0, |ui| {
                ui.style_mut().spacing = vec2(6.0, 6.0);
                ui.style_mut().control_gap = Some(1.0);
                self.0.clear();
                let mut at = |ui: &Ui| self.0.push((ui.cursor().y, ui.available_width()));
                at(ui);
                heading(ui, "Title", |_| {});
                at(ui);
                strip(ui, |ui| ui.label("text"));
                at(ui);
                footer(ui, |ui| main_button(ui, "OK", true));
                at(ui);
                assert_eq!(footer_height(ui), self.0[3].0 - self.0[2].0);
            });
        }
    }

    /// A heading is the top of the card after it, a footer is as tall as it says, and
    /// everything takes the whole width.
    #[test]
    fn cards_follow_each_other() {
        let mut h = Harness::new(T::default(), (300.0, 200.0));
        h.step();
        let v = &h.app.0;
        assert_eq!(v[0], (0.0, 300.0));
        assert!(v.iter().all(|x| x.1 == 300.0));
        assert!(v[1].0 > 0.0 && v[2].0 > v[1].0);
    }

    #[derive(Default)]
    struct B(Vec<(f32, Vec<Rect>)>);
    impl guirust::App for B {
        fn update(&mut self, f: &mut guirust::Frame) {
            f.central_panel(0.0, |ui| {
                ui.style_mut().spacing = vec2(6.0, 6.0);
                ui.style_mut().control_gap = Some(1.0);
                self.0.clear();
                for which in 0..3 {
                    let top = ui.cursor().y;
                    let two = |ui: &mut Ui| vec![ui.button("A").rect, ui.button("B").rect];
                    let r = match which {
                        0 => heading(ui, "Title", two),
                        1 => bar(ui, two),
                        _ => footer(ui, two),
                    };
                    self.0.push((top, r));
                }
            });
        }
    }

    /// Buttons fill a heading, a bar and a footer from edge to edge, a point apart.
    #[test]
    fn buttons_reach_the_edges() {
        let mut h = Harness::new(B::default(), (300.0, 300.0));
        h.step();
        let tall = guirust::ui::Style::default().row_height + CARD;
        for (i, (top, r)) in h.app.0.iter().enumerate() {
            let (first, second) = (r[0], r[1]);
            assert_eq!((first.top(), first.height()), (*top, tall), "{i}");
            assert_eq!(second.height(), tall, "{i}");
            if i == 1 {
                assert_eq!((first.left(), second.left() - first.right()), (0.0, 1.0));
            } else {
                assert_eq!((first.right(), first.left() - second.right()), (300.0, 1.0), "{i}");
            }
        }
    }
}
