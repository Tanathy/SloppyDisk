//! A page that fills its pane: what is on top as tall as it needs, the last card (log,
//! response) over the rest. On a low pane the page scrolls instead of squeezing the last
//! card out.

use guirust::geom::{vec2, Rect};
use guirust::ui::{RichText, ScrollArea, TextArea, Ui};
use sc_api::look;

/// Runs `f` in a page as tall as the pane; `f` gets the y where the pane ends, for `rest`.
pub fn page(ui: &mut Ui, salt: &str, f: impl FnOnce(&mut Ui, f32)) {
    let h = ui.available_height();
    ScrollArea::vertical().id(salt).show(ui, |ui| {
        let bottom = ui.cursor().y + h;
        f(ui, bottom);
    });
}

/// The area from the cursor down to `bottom`, at least `min` tall.
pub fn rest<R>(ui: &mut Ui, bottom: f32, min: f32, f: impl FnOnce(&mut Ui) -> R) -> R {
    let at = ui.cursor();
    let r = Rect::from_min_size(at, vec2(ui.available_width(), (bottom - at.y).max(min)));
    let out = ui.scope_at(r, "rest", f);
    ui.add_space(r.height());
    out
}

/// How `heading` laid the actions out, and what it should know about them.
pub struct Fit {
    /// Right to left beside the title; else on lines of their own, left to right.
    pub beside: bool,
    /// By how much the actions could be narrower (a field that gives way).
    pub slack: f32,
}

/// Fields outside the cards in the cards' colour, as `look::on_page` does with buttons.
fn fields_on_page<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    let input = ui.style().input;
    let card = ui.style().surface[1];
    ui.style_mut().input = card;
    let out = f(ui);
    ui.style_mut().input = input;
    out
}

/// `look::heading` whose actions go under the title where they do not fit beside it.
pub fn heading<R>(ui: &mut Ui, title: &str, actions: impl FnOnce(&mut Ui, &mut Fit) -> R) -> R {
    fields_on_page(ui, |ui| heading_row(ui, title, actions))
}

fn heading_row<R>(ui: &mut Ui, title: &str, actions: impl FnOnce(&mut Ui, &mut Fit) -> R) -> R {
    let id = ui.make_id(("heading-need", title));
    let title_w = title_width(ui, title);
    let need = *ui.memory().data::<f32>(id);
    let mut fit = Fit { beside: title_w + need <= ui.available_width(), slack: 0.0 };
    if !fit.beside {
        look::heading(ui, title, |_| {});
        return look::on_page(ui, |ui| ui.horizontal(|ui| actions(ui, &mut fit)));
    }
    let (out, used) = look::heading(ui, title, |ui| (actions(ui, &mut fit), ui.min_rect().width()));
    let now = used - fit.slack;
    if (now - need).abs() > 0.5 {
        *ui.memory().data::<f32>(id) = now;
        ui.request_repaint();
    }
    out
}

/// Room the title of a heading takes, with the gap after it.
pub fn title_width(ui: &Ui, title: &str) -> f32 {
    ui.text_size(&RichText::new(title).size((ui.style().font_size * 1.2).round()).strong()).0 + look::GAP
}

/// An editor that is a card of its own: what follows is as far from it as from a card.
pub fn editor(ui: &mut Ui, area: TextArea) {
    fields_on_page(ui, |ui| area.show(ui));
    let gap = ui.style().tile_gap - ui.style().spacing.y;
    ui.add_space(gap);
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::testing::Harness;

    #[derive(Default)]
    struct T {
        beside: bool,
        log_h: f32,
    }

    impl guirust::App for T {
        fn update(&mut self, f: &mut guirust::Frame) {
            f.ui(|ui| {
                page(ui, "t", |ui, bottom| {
                    self.beside = heading(ui, "Message", |ui, fit| {
                        for b in ["Send as text", "Send as binary"] {
                            ui.button(b);
                        }
                        fit.beside
                    });
                    self.log_h = rest(ui, bottom, 100.0, |ui| ui.available_height());
                })
            });
        }
    }

    /// The actions leave the title's line when there is no room, the last card takes the
    /// rest and never less than its minimum.
    #[test]
    fn narrow_and_low_panes() {
        crate::testing::host();
        for ((w, h), beside) in [((600.0, 500.0), true), ((220.0, 500.0), false), ((600.0, 60.0), true)] {
            let mut t = Harness::new(T::default(), (w, h));
            t.step();
            t.step();
            t.step();
            assert_eq!(t.app.beside, beside, "{w}");
            assert!(t.app.log_h >= 100.0);
            assert!(h < 100.0 || t.app.log_h > h - 150.0, "{}", t.app.log_h);
        }
    }
}
