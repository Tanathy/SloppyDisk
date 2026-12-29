//! Message log shared by a connection's threads and its view. Threads push; the view
//! draws only the visible rows. A frame is asked for at most every 100 ms while
//! messages flow, so a flood of messages does not mean a flood of frames.

use guirust::geom::{pos, vec2};
use guirust::text::Family;
use guirust::ui::{ScrollArea, Sense, TextArea, TextEdit, Ui};
use guirust::RepaintHandle;
use crate::page;
use sc_api::{look, tr};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Kept at most; older entries go.
const MAX: usize = 20_000;
/// Rows the list keeps on a low pane.
const MIN_ROWS: f32 = 4.0;
/// The selected entry in full, under the list.
const DETAIL_H: f32 = 110.0;
/// Above the first row, so it is not at the card's very edge.
const LIST_TOP: f32 = 4.0;
const FILTER_W: f32 = 180.0;
/// Narrower, and the heading's controls go under its title.
const FILTER_MIN: f32 = 70.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    /// Received.
    In,
    /// Sent.
    Out,
    Info,
    Error,
}

#[derive(Clone)]
pub struct Entry {
    pub time: String,
    pub dir: Dir,
    /// Remote end, when there are several (a listener's clients).
    pub peer: String,
    pub text: String,
    /// Shown in the size column.
    pub len: usize,
}

#[derive(Default)]
struct Inner {
    v: VecDeque<Entry>,
    /// Number of `v[0]`: entries keep theirs when older ones go.
    first: u64,
    repaint: Option<RepaintHandle>,
}

impl Inner {
    /// The number the next entry gets.
    fn end(&self) -> u64 {
        self.first + self.v.len() as u64
    }

    fn get(&self, n: u64) -> Option<&Entry> {
        self.v.get(n.checked_sub(self.first)? as usize)
    }
}

#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Inner>>);

fn lock(l: &Log) -> std::sync::MutexGuard<'_, Inner> {
    l.0.lock().unwrap_or_else(|e| e.into_inner())
}

impl Log {
    pub fn push(&self, dir: Dir, peer: &str, text: impl Into<String>) {
        let text = text.into();
        let len = text.len();
        self.add(Entry { time: crate::now(), dir, peer: peer.to_string(), text, len });
    }

    /// Bytes as text when readable, else as a hex dump (or always hex).
    pub fn bytes(&self, dir: Dir, peer: &str, b: &[u8], hex: bool) {
        let text = if hex { crate::bytes::hex_dump(b) } else { crate::bytes::show(b) };
        self.add(Entry { time: crate::now(), dir, peer: peer.to_string(), text, len: b.len() });
    }

    fn add(&self, e: Entry) {
        let rp = {
            let mut g = lock(self);
            if g.v.len() >= MAX {
                g.v.pop_front();
                g.first += 1;
            }
            g.v.push_back(e);
            g.repaint.clone()
        };
        match rp {
            Some(h) => h.request_after(Duration::from_millis(100)),
            None => (sc_api::host().request_repaint)(),
        }
    }

    pub fn clear(&self) {
        let mut g = lock(self);
        g.first = g.end();
        g.v.clear();
    }

    pub fn len(&self) -> usize {
        lock(self).v.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Everything as text (Copy all).
    pub fn text(&self) -> String {
        lock(self).v.iter().map(|e| format!("{} {} {} {}\n", e.time, arrow(e.dir), e.peer, e.text)).collect()
    }
}

fn arrow(d: Dir) -> &'static str {
    match d {
        Dir::In => "←",
        Dir::Out => "→",
        Dir::Info => "·",
        Dir::Error => "!",
    }
}

/// View state of one log (selection, filter, follow).
pub struct LogView {
    pub filter: String,
    /// The entry's number.
    sel: Option<u64>,
    detail: String,
    follow: bool,
    /// Numbers of the entries that pass `applied` (in lower case), of those before `seen`.
    rows: VecDeque<u64>,
    seen: u64,
    applied: String,
    /// Sideways scroll of the rows, and their widest content at the last frame:
    /// long lines scroll with a bar, they are never cut.
    hoff: f32,
    content_w: f32,
    view_w: f32,
    hgrab: Option<f32>,
}

impl Default for LogView {
    fn default() -> Self {
        LogView { filter: String::new(), sel: None, detail: String::new(), follow: true, rows: VecDeque::new(), seen: 0, applied: String::new(), hoff: 0.0, content_w: 0.0, view_w: 0.0, hgrab: None }
    }
}

impl LogView {
    /// Heading with the log's controls, the list down to `bottom` (see `page`), and
    /// the selected entry in full under it.
    pub fn ui(&mut self, ui: &mut Ui, log: &Log, salt: &str, bottom: f32) {
        {
            let mut g = lock(log);
            if g.repaint.is_none() {
                g.repaint = Some(ui.repaint_handle());
            }
        }
        let title = tr("nt_log");
        let title_w = page::title_width(ui, title);
        let id = ui.make_id((salt, "filter"));
        page::heading(ui, title, |ui, fit| {
            if ui.button(tr("nt_clear")).clicked {
                log.clear();
                self.sel = None;
            }
            if ui.button(tr("nt_copy_all")).clicked {
                let t = log.text();
                ui.memory().clipboard_set(&t);
            }
            ui.checkbox(&mut self.follow, tr("nt_follow"));
            let w = if fit.beside {
                (ui.available_width() - title_w).clamp(FILTER_MIN, FILTER_W)
            } else if ui.available_width() < FILTER_MIN {
                ui.max_rect().width()
            } else {
                ui.available_width()
            };
            fit.slack = w - FILTER_MIN;
            TextEdit::new(&mut self.filter).id(id).hint(tr("nt_filter")).width(w).show(ui);
        });
        let rh = sc_api::layout().row_height;
        let detail = if self.sel.is_some() { DETAIL_H + ui.style().tile_gap } else { 0.0 };
        page::rest(ui, bottom, rh * MIN_ROWS + detail, |ui| {
            look::card_fill(ui, detail, 0.0, |ui| self.list(ui, log, salt));
            if self.sel.is_some() {
                let mut r = ui.max_rect();
                r.min.y = r.bottom() - DETAIL_H;
                ui.scope_at(r, "detail", |ui| {
                    let id = ui.make_id((salt, "detail"));
                    page::editor(ui, TextArea::new(&mut self.detail).id(id).read_only(true).height(DETAIL_H));
                });
            }
        });
    }

    /// Brings `rows` up to date: only new entries are looked at, all of them when the filter changed.
    fn sift(&mut self, g: &Inner) {
        let f = self.filter.to_lowercase();
        if f != self.applied {
            self.applied = f;
            self.rows.clear();
            self.seen = 0;
        }
        while self.rows.front().is_some_and(|&n| n < g.first) {
            self.rows.pop_front();
        }
        let f = &self.applied;
        let from = self.seen.max(g.first);
        let new = g.v.iter().skip((from - g.first) as usize).zip(from..);
        self.rows.extend(new.filter(|(e, _)| f.is_empty() || e.text.to_lowercase().contains(f) || e.peer.to_lowercase().contains(f)).map(|(_, n)| n));
        self.seen = g.end();
    }

    fn list(&mut self, ui: &mut Ui, log: &Log, salt: &str) {
        let p = sc_api::palette();
        let l = sc_api::layout();
        let g = lock(log);
        self.sift(&g);
        let rh = l.row_height;
        ui.add_space(LIST_TOP);
        let n = self.rows.len();
        // Room for the bar of long lines.
        let bw = ui.style().scrollbar_width.max(6.0);
        let list_h = ui.available_height() - if self.content_w > self.view_w { bw } else { 0.0 };
        let mut sa = ScrollArea::vertical().id(&format!("{salt}-log")).max_height(list_h);
        if self.follow {
            sa = sa.offset(f32::MAX / 4.0);
        }
        let mut clicked = None;
        let hoff = self.hoff;
        let mut widest = 0.0f32;
        let mut view_w = self.view_w;
        let shift_wheel = ui.input().mods.shift;
        let list = sa.show_rows(ui, rh, n, |ui, range| {
            for ri in range {
                let Some((n, e)) = self.rows.get(ri).and_then(|&n| Some((n, g.get(n)?))) else { continue };
                let w = ui.available_width();
                let r = ui.allocate(vec2(w, rh));
                let resp = ui.interact(r, ui.make_id((salt, "row", ri)), Sense::CLICK);
                let selected = self.sel == Some(n);
                if selected {
                    ui.painter().rect(r, 0.0, p.cursor_inactive);
                } else if resp.hovered {
                    ui.painter().rect(r, 0.0, p.hover);
                }
                if resp.clicked {
                    clicked = Some(n);
                }
                let c = match e.dir {
                    Dir::In | Dir::Out => p.text,
                    Dir::Info => p.text_dim,
                    Dir::Error => p.error,
                };
                let fs = l.font_size;
                let ty = r.top() + (rh - ui.painter().line_height(fs, Family::Monospace)) * 0.5;
                // Everything of the row scrolls sideways together.
                let pt = ui.painter().with_clip(r);
                let x0 = r.left() + look::INSET - hoff;
                view_w = r.width();
                pt.text(pos(x0, ty), &e.time, fs, Family::Monospace, p.text_dim);
                let x = x0 + pt.text_width("00:00:00.000 ", fs, Family::Monospace);
                pt.text(pos(x, ty), arrow(e.dir), fs, Family::Monospace, c);
                let mut x = x + pt.text_width("← ", fs, Family::Monospace);
                if !e.peer.is_empty() {
                    pt.text(pos(x, ty), &e.peer, fs, Family::Monospace, p.text_dim);
                    x += pt.text_width(&e.peer, fs, Family::Monospace) + 8.0;
                }
                let size = format!("{} B", e.len);
                pt.text(pos(x, ty), &size, fs, Family::Monospace, p.text_dim);
                x += pt.text_width(&size, fs, Family::Monospace) + 8.0;
                let text = crate::bytes::one_line(&e.text);
                pt.text(pos(x, ty), &text, fs, Family::Monospace, c);
                widest = widest.max(x + hoff - r.left() + pt.text_width(&text, fs, Family::Monospace) + 8.0);
            }
        });
        self.view_w = view_w;
        // Horizontal bar under the list, only when a row is wider than the list.
        let max_off = (self.content_w - view_w).max(0.0);
        if max_off > 0.0 {
            let w = ui.available_width();
            let track = ui.allocate(vec2(w, bw));
            let thumb_w = (view_w / self.content_w * track.width()).max(20.0).min(track.width());
            let resp = ui.interact(track, ui.make_id((salt, "log-hbar")), Sense::CLICK_AND_DRAG);
            let pointer = ui.input().pointer;
            if let (true, Some(pt)) = (resp.pressed, pointer) {
                let tx = track.left() + self.hoff / max_off * (track.width() - thumb_w);
                let g = *self.hgrab.get_or_insert(if pt.x >= tx && pt.x < tx + thumb_w { pt.x - tx } else { thumb_w * 0.5 });
                self.hoff = ((pt.x - g - track.left()) / (track.width() - thumb_w).max(1.0)).clamp(0.0, 1.0) * max_off;
                ui.request_repaint();
            } else {
                self.hgrab = None;
            }
            if shift_wheel && resp.hovered {
                self.hoff -= ui.input().scroll.y;
            }
            if ui.interact(list.viewport, ui.make_id((salt, "log-side")), Sense::HOVER).hovered {
                self.hoff -= ui.input().scroll.x;
            }
            ui.scrolls_sideways(list.viewport);
            let tx = track.left() + self.hoff.clamp(0.0, max_off) / max_off * (track.width() - thumb_w);
            let c = if self.hgrab.is_some() { p.text_dim } else { p.hover };
            ui.painter().rect(guirust::geom::Rect::from_min_size(pos(tx, track.top()), vec2(thumb_w, bw)), bw * 0.5, c);
        }
        self.hoff = self.hoff.clamp(0.0, max_off);
        if (widest - self.content_w).abs() > 0.5 && widest > 0.0 {
            self.content_w = widest;
            ui.request_repaint();
        }
        // A second click closes the entry.
        if clicked.is_some() && clicked == self.sel {
            self.sel = None;
        } else if let Some(n) = clicked {
            self.sel = Some(n);
            self.follow = false;
            self.detail = g.get(n).map(|e| e.text.clone()).unwrap_or_default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::testing::Harness;

    struct T(Log, LogView);

    impl guirust::App for T {
        fn update(&mut self, f: &mut guirust::Frame) {
            f.ui(|ui| self.1.ui(ui, &self.0, "t", 400.0));
        }
    }

    /// The rows follow the filter and the log, and the selection stays on its entry
    /// when the oldest ones go.
    #[test]
    fn rows_and_selection_follow_the_entries() {
        crate::testing::host();
        let log = Log::default();
        for i in 0..MAX {
            log.push(Dir::In, "", format!("entry {i} {}", if i % 2 == 0 { "even" } else { "odd" }));
        }
        let mut h = Harness::new(T(log.clone(), LogView::default()), (900.0, 400.0));
        let shown = |h: &Harness<T>| {
            let g = lock(&h.app.0);
            h.app.1.rows.iter().map(|&n| g.get(n).unwrap().text.clone()).collect::<Vec<_>>()
        };
        h.step();
        assert_eq!(h.app.1.rows.len(), MAX);
        h.app.1.filter = "Even".into();
        h.step();
        assert_eq!(shown(&h).len(), MAX / 2);
        // As long as the last one, and nothing new in the log.
        h.app.1.filter = "19 o".into();
        h.step();
        assert!(!shown(&h).is_empty() && shown(&h).iter().all(|t| t.contains("19 o")), "{:?}", shown(&h));

        h.app.1.filter = "entry".into();
        h.app.1.follow = false;
        h.step();
        let last = format!("entry {} odd", MAX - 1);
        h.app.1.follow = true;
        h.step();
        h.step();
        let at = h.text_rects(&last)[0];
        h.click(at.center());
        assert_eq!(h.app.1.detail, last);
        let sel = h.app.1.sel.unwrap();
        for i in 0..5 {
            log.push(Dir::In, "", format!("entry new {i}"));
        }
        h.step();
        assert_eq!(h.app.1.sel, Some(sel));
        assert_eq!(lock(&log).get(sel).unwrap().text, last);
        let rows = shown(&h);
        assert_eq!((rows.len(), rows[0].as_str(), rows[MAX - 1].as_str()), (MAX, "entry 5 odd", "entry new 4"));
        log.clear();
        log.push(Dir::In, "", "entry after");
        h.step();
        assert_eq!(shown(&h), ["entry after"]);
    }

    /// Two fingers going left over the rows scroll a long line sideways.
    #[test]
    fn fingers_scroll_the_rows_sideways() {
        crate::testing::host();
        let log = Log::default();
        for _ in 0..30 {
            log.push(Dir::In, "", "x".repeat(400));
        }
        let mut h = Harness::new(T(log, LogView::default()), (500.0, 400.0));
        h.step();
        h.step();
        assert!(h.app.1.content_w > 500.0);
        let (a, b) = (pos(200.0, 120.0), pos(260.0, 120.0));
        h.finger_down(1, a);
        h.finger_down(2, b);
        for i in 1..=10 {
            let d = vec2(6.0 * i as f32, 0.0);
            h.finger_move(1, a - d);
            h.finger_move(2, b - d);
        }
        assert!(h.app.1.hoff > 20.0, "{}", h.app.1.hoff);
    }
}
