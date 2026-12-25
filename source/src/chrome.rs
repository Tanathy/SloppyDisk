//! Window chrome drawn by us (the OS title bar is disabled), so the frame follows
//! the style on every platform: title bar, window buttons, edge resize, 1px border.

use crate::{gfx, theme};
use guirust::geom::{pos, vec2, Rect};
use guirust::ui::Sense;
use guirust::window::{CursorIcon, ResizeDirection};
use guirust::Frame;

enum WinAct {
    Drag,
    Minimize,
    ToggleMax,
    Close,
}

fn maximized(f: &Frame) -> bool {
    f.window.is_some_and(|w| w.is_maximized())
}

/// Title bar as a top panel: just the app name (the path is already in the panels).
/// Returns true when its close button was clicked: the app decides whether to exit.
pub fn title_bar(f: &mut Frame, title: &str) -> bool {
    bar(f, title, 0)
}

/// The title bar of a dialog: it only closes.
pub fn dialog_bar(f: &mut Frame, title: &str) -> bool {
    bar(f, title, 2)
}

/// `from`: the first of the three window buttons that is there.
fn bar(f: &mut Frame, title: &str, from: usize) -> bool {
    let (c, lay) = (theme::p(), theme::l());
    let h = lay.row_height + 8.0;
    let max = maximized(f);
    let mut act = None;
    f.top_panel("titlebar", 0.0, |ui| {
        let r = ui.allocate(vec2(ui.available_width(), h));
        let bw = 46.0;
        let drag_rect = Rect::from_min_max(r.min, pos(r.max.x - bw * (3 - from) as f32, r.max.y));
        let drag = ui.interact(drag_rect, ui.make_id("drag"), Sense::CLICK_AND_DRAG);
        if drag.double_clicked && from == 0 {
            act = Some(WinAct::ToggleMax);
        } else if drag.drag_started {
            act = Some(WinAct::Drag);
        }
        let p = ui.painter().clone();
        // The app's icon before the title, as an OS title bar has it.
        static ICON: std::sync::OnceLock<std::sync::Arc<guirust::image::Image>> = std::sync::OnceLock::new();
        let icon = ICON.get_or_init(|| {
            let (px, w, h) = crate::icon_32();
            std::sync::Arc::new(guirust::image::Image::from_rgba(w as usize, h as usize, &px))
        });
        let isz = 16.0;
        p.image(Rect::from_center_size(pos(r.left() + 10.0 + isz * 0.5, r.center().y), vec2(isz, isz)), icon, 255);
        gfx::text_left(&p, r.left() + 10.0 + isz + 8.0, r.center().y, title, c.text);

        // Buttons are drawn as lines, not glyphs: crisp at any font.
        for i in from..3usize {
            let br = Rect::from_min_size(pos(r.max.x - bw * (3 - i) as f32, r.min.y), vec2(bw, h));
            let resp = ui.interact(br, ui.make_id(("wbtn", i)), Sense::CLICK);
            if resp.hovered {
                p.rect(br, 0.0, theme::over(c.bg, c.hover));
            }
            let col = c.text;
            let m = br.center();
            let d = 5.0;
            match i {
                0 => p.hline(m.x - d, m.x + d, m.y, 1.0, col),
                1 => {
                    let q = Rect::from_center_size(m, vec2(d * 2.0, d * 2.0));
                    if max {
                        p.stroke(q.translate(vec2(2.0, -2.0)), 0.0, 1.0, col);
                        p.rect(q, 0.0, if resp.hovered { theme::over(c.bg, c.hover) } else { c.bg });
                    }
                    p.stroke(q, 0.0, 1.0, col);
                }
                _ => gfx::cross(&p, m, d, 1.0, col),
            }
            if resp.clicked {
                act = Some([WinAct::Minimize, WinAct::ToggleMax, WinAct::Close].into_iter().nth(i).unwrap_or(WinAct::Close));
            }
        }
    });
    let Some(act) = act else { return false };
    if let WinAct::Close = act {
        return true;
    }
    if let Some(w) = f.window {
        match act {
            WinAct::Drag => {
                w.drag_window();
            }
            WinAct::Minimize => w.set_minimized(true),
            WinAct::ToggleMax => w.set_maximized(!max),
            WinAct::Close => {}
        }
    }
    false
}

/// Edge resize handles and the 1px window hairline; call last so it sits on top.
/// Hairline around a frameless window: it stays readable over any desktop.
pub fn outline(f: &mut Frame) {
    let screen = f.screen();
    f.painter().stroke(screen, 0.0, 1.0, theme::p().cursor_inactive);
}

pub fn frame(f: &mut Frame) {
    if maximized(f) {
        return;
    }
    outline(f);
    let screen = f.screen();

    let Some(p) = f.input().pointer else { return };
    let e = 5.0;
    let (l, r, t, b) = (p.x - screen.left() < e, screen.right() - p.x < e, p.y - screen.top() < e, screen.bottom() - p.y < e);
    let dir = match (l, r, t, b) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (_, true, true, _) => ResizeDirection::NorthEast,
        (true, _, _, true) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::West,
        (_, true, ..) => ResizeDirection::East,
        (_, _, true, _) => ResizeDirection::North,
        (_, _, _, true) => ResizeDirection::South,
        _ => return,
    };
    f.set_cursor(match dir {
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::NwseResize,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::NeswResize,
        ResizeDirection::West | ResizeDirection::East => CursorIcon::EwResize,
        _ => CursorIcon::NsResize,
    });
    if f.input().pressed[0] {
        if let Some(w) = f.window {
            w.drag_resize_window(dir);
        }
    }
}
