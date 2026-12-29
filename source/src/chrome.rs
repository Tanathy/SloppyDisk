//! Window chrome drawn by us (the OS title bar is disabled), so the frame follows
//! the style on every platform: title bar, window buttons, edge resize, 1px border.

use crate::{gfx, theme};
use guirust::geom::{pos, vec2, Rect};
use guirust::ui::{Layer, Order, Sense};
use guirust::window::{CursorIcon, ResizeDirection};
use guirust::Frame;

#[derive(Clone, Copy, PartialEq)]
enum WinAct {
    Drag,
    /// Takes the window away, what it shows goes on: the app does it, not the OS.
    PutAway,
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
    bar(f, title, &[WinAct::Minimize, WinAct::ToggleMax, WinAct::Close])
}

/// The title bar of a tool's window. It cannot be minimized: a window owned by the main
/// one has no taskbar button and would stay on the desktop as a stub.
pub fn tool_bar(f: &mut Frame, title: &str) -> bool {
    bar(f, title, &[WinAct::ToggleMax, WinAct::Close])
}

/// The title bar of a dialog: it only closes.
pub fn dialog_bar(f: &mut Frame, title: &str) -> bool {
    bar(f, title, &[WinAct::Close])
}

/// The title bar of a window that is only put away; true when it was.
pub fn put_away_bar(f: &mut Frame, title: &str) -> bool {
    bar(f, title, &[WinAct::PutAway])
}

fn bar(f: &mut Frame, title: &str, buttons: &[WinAct]) -> bool {
    let (c, lay) = (theme::p(), theme::l());
    let h = lay.row_height + 8.0;
    let max = maximized(f);
    let mut act = None;
    f.top_panel("titlebar", 0.0, |ui| {
        let r = ui.allocate(vec2(ui.available_width(), h));
        let bw = 46.0;
        let drag_rect = Rect::from_min_max(r.min, pos(r.max.x - bw * buttons.len() as f32, r.max.y));
        let drag = ui.interact(drag_rect, ui.make_id("drag"), Sense::CLICK_AND_DRAG);
        if drag.double_clicked && buttons.contains(&WinAct::ToggleMax) {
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
        for (i, &button) in buttons.iter().enumerate() {
            let br = Rect::from_min_size(pos(r.max.x - bw * (buttons.len() - i) as f32, r.min.y), vec2(bw, h));
            let resp = ui.interact(br, ui.make_id(("wbtn", i)), Sense::CLICK);
            if resp.hovered {
                p.rect(br, 0.0, theme::over(c.bg, c.hover));
            }
            let col = c.text;
            let m = br.center();
            let d = 5.0;
            match button {
                WinAct::Minimize | WinAct::PutAway => p.hline(m.x - d, m.x + d, m.y, 1.0, col),
                WinAct::ToggleMax => {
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
                act = Some(button);
            }
        }
    });
    let Some(act) = act else { return false };
    if matches!(act, WinAct::Close | WinAct::PutAway) {
        return true;
    }
    if let Some(w) = f.window {
        match act {
            WinAct::Drag => {
                w.drag_window();
            }
            WinAct::Minimize => w.set_minimized(true),
            WinAct::ToggleMax => w.set_maximized(!max),
            WinAct::Close | WinAct::PutAway => {}
        }
    }
    false
}

/// Hairline around a frameless window: it stays readable over any desktop.
pub fn outline(f: &mut Frame) {
    let screen = f.screen();
    f.painter().stroke(screen, 0.0, 1.0, theme::p().cursor_inactive);
}

/// Edge resize handles and the 1px window hairline; call last so it sits on top.
pub fn frame(f: &mut Frame) {
    if maximized(f) {
        return;
    }
    outline(f);
    let screen = f.screen();

    let e = 5.0;
    let (a, b) = (screen.min, screen.max);
    let edges = [
        Rect::from_min_max(a, pos(b.x, a.y + e)),
        Rect::from_min_max(pos(a.x, b.y - e), b),
        Rect::from_min_max(a, pos(a.x + e, b.y)),
        Rect::from_min_max(pos(b.x - e, a.y), b),
    ];
    // A layer of their own: the press that resizes must not reach the button beneath.
    let layer = Layer { order: Order::Tooltip, z: u32::MAX };
    let over = f.ui(|ui| {
        edges.into_iter().enumerate().fold(false, |over, (i, r)| {
            ui.layer_at(layer, r, ("edge", i), |ui| ui.interact(r, ui.make_id("resize"), Sense::DRAG).hovered) || over
        })
    });
    let Some(p) = f.input().pointer.filter(|_| over) else { return };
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
