//! Alt+F10: directory tree. Folders are read when opened (one listing at a time),
//! the branch of the current folder is opened at start.

use crate::i18n::tr;
use crate::theme;
use guirust::geom::{pos, vec2, Rect};
use guirust::ui::{ScrollArea, Sense, Ui, Window};
use guirust::keyboard::{Key, NamedKey};
use std::path::{Path, PathBuf};

pub enum Out {
    None,
    Close,
    Go(PathBuf),
    /// The selection moved to this folder (keys in the window).
    Moved(PathBuf),
}

struct Node {
    path: PathBuf,
    name: String,
    depth: usize,
    open: bool,
}

pub struct Tree {
    /// The folder asked for last, which it may not hold (a server's).
    of: PathBuf,
    nodes: Vec<Node>,
    sel: usize,
    scroll: bool,
    first: bool,
    /// Scroll offset of the last frame (tests aim at rows with it).
    top: f32,
    /// Rows to bring into view next frame: a folder just opened with its children.
    show: Option<(usize, usize)>,
}

/// Sub-folders of `p`, sorted by name (case-insensitive).
fn subdirs(p: &Path, hidden: bool) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(p)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .filter(|(n, _)| hidden || !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|(n, _)| n.to_lowercase());
    v
}

impl Tree {
    /// `roots`: drive roots (virtual ones are skipped); `current` gets opened and selected.
    pub fn new(current: &Path, roots: &[(String, PathBuf)], hidden: bool) -> Self {
        let mut t = Tree { of: current.to_path_buf(), nodes: Vec::new(), sel: 0, scroll: true, first: true, top: 0.0, show: None };
        for (label, p) in roots {
            if p.is_dir() && !t.nodes.iter().any(|n| n.path == *p) {
                t.nodes.push(Node { path: p.clone(), name: label.clone(), depth: 0, open: false });
            }
        }
        // Open the chain from the deepest root that holds `current`.
        let mut i = t.nodes.iter().enumerate().filter(|(_, n)| current.starts_with(&n.path)).max_by_key(|(_, n)| n.path.as_os_str().len()).map(|(i, _)| i);
        while let Some(k) = i {
            t.sel = k;
            if t.nodes[k].path == current {
                break;
            }
            t.expand(k, hidden);
            let d = t.nodes[k].depth + 1;
            i = (k + 1..t.nodes.len()).take_while(|&j| t.nodes[j].depth >= d).find(|&j| t.nodes[j].depth == d && current.starts_with(&t.nodes[j].path));
        }
        t
    }

    #[cfg(test)]
    /// Row middle (y) and the open/close marker's middle (x), from the body's top-left.
    pub fn row_at(&self, p: &Path) -> Option<(f32, f32)> {
        let i = self.nodes.iter().position(|n| n.path == p)?;
        Some((6.0 + self.nodes[i].depth as f32 * 16.0 + 7.0, (i as f32 + 0.5) * theme::l().row_height - self.top))
    }

    pub fn selected(&self) -> Option<&Path> {
        self.nodes.get(self.sel).map(|n| n.path.as_path())
    }

    fn expand(&mut self, i: usize, hidden: bool) {
        if self.nodes[i].open {
            return;
        }
        self.nodes[i].open = true;
        let d = self.nodes[i].depth + 1;
        let kids: Vec<Node> = subdirs(&self.nodes[i].path, hidden).into_iter().map(|(name, path)| Node { path, name, depth: d, open: false }).collect();
        self.nodes.splice(i + 1..i + 1, kids);
    }

    fn collapse(&mut self, i: usize) {
        let d = self.nodes[i].depth;
        let end = (i + 1..self.nodes.len()).find(|&j| self.nodes[j].depth <= d).unwrap_or(self.nodes.len());
        self.nodes.drain(i + 1..end);
        self.nodes[i].open = false;
        if self.sel > i {
            self.sel = i;
        }
    }

    fn parent_of(&self, i: usize) -> Option<usize> {
        let d = self.nodes[i].depth;
        (0..i).rev().find(|&j| self.nodes[j].depth < d)
    }

    /// One key; `Moved` when the selection changed (the embedded tree follows it).
    pub fn key(&mut self, k: &NamedKey, hidden: bool) -> Out {
        let n = self.nodes.len();
        if n == 0 {
            return Out::Close;
        }
        let (sel, page) = (self.sel, 15);
        match k {
            NamedKey::ArrowDown => self.sel = (sel + 1).min(n - 1),
            NamedKey::ArrowUp => self.sel = sel.saturating_sub(1),
            NamedKey::PageDown => self.sel = (sel + page).min(n - 1),
            NamedKey::PageUp => self.sel = sel.saturating_sub(page),
            NamedKey::Home => self.sel = 0,
            NamedKey::End => self.sel = n - 1,
            NamedKey::ArrowRight => {
                if self.nodes[sel].open {
                    self.sel = (sel + 1).min(self.nodes.len() - 1);
                } else {
                    self.expand(sel, hidden);
                }
            }
            NamedKey::ArrowLeft => {
                if self.nodes[sel].open {
                    self.collapse(sel);
                } else if let Some(p) = self.parent_of(sel) {
                    self.sel = p;
                }
            }
            NamedKey::Enter => return Out::Go(self.nodes[sel].path.clone()),
            NamedKey::Escape => return Out::Close,
            _ => return Out::None,
        }
        self.scroll = true;
        if self.sel != sel { Out::Moved(self.nodes[self.sel].path.clone()) } else { Out::None }
    }

    /// The node list (virtualized); clicks select, double-click goes.
    /// A tree in a column of the main window, kept at `path`. Returns the folder to go to.
    pub fn column(&mut self, ui: &mut Ui, (r, salt): (Rect, usize), path: &Path, roots: &[(String, PathBuf)], hidden: bool, active: bool) -> Option<PathBuf> {
        if self.of != path {
            if self.selected() == Some(path) {
                self.of = path.to_path_buf();
            } else {
                *self = Tree::new(path, roots, hidden);
            }
        }
        match ui.scope_at(r, ("tree-col", salt), |ui| self.body(ui, hidden, r.height(), active)) {
            Out::Moved(p) | Out::Go(p) => Some(p),
            _ => None,
        }
    }

    pub fn body(&mut self, ui: &mut Ui, hidden: bool, max_h: f32, active: bool) -> Out {
        let c = theme::p();
        let row = theme::l().row_height;
        let mut out = Out::None;
        let (mut toggle, mut go, mut clicked) = (None, None, None);
        let mut sa = ScrollArea::vertical().id("tree_scroll").max_height(max_h);
        if std::mem::take(&mut self.scroll) {
            sa = sa.keep_visible(self.sel as f32 * row, (self.sel + 1) as f32 * row);
        } else if let Some((a, b)) = self.show.take() {
            // As many children as fit, the opened folder itself kept in view.
            let b = b.min(a + (max_h / row) as usize);
            sa = sa.keep_visible(a as f32 * row, b as f32 * row);
        }
        let (nodes, sel) = (&self.nodes, self.sel);
        let res = sa.show_rows(ui, row, nodes.len(), |ui, range| {
            for i in range {
                let w = ui.available_width();
                let r = ui.allocate(vec2(w, row));
                let resp = ui.interact(r, ui.make_id(("tree_row", i)), Sense::CLICK);
                let nd = &nodes[i];
                let p = ui.painter().clone();
                if i == sel {
                    p.rect(r, 0.0, if active { c.accent } else { c.cursor_inactive });
                } else if resp.hovered {
                    p.rect(r, 0.0, c.cursor_inactive);
                }
                let col = if i == sel && active { c.cursor_text } else { c.text };
                let x = r.left() + 6.0 + nd.depth as f32 * 16.0;
                // Open/closed marker; a click on it toggles without navigating.
                let mark = Rect::from_min_size(pos(x, r.top()), vec2(14.0, row));
                crate::gfx::text_left(&p, x + 2.0, r.center().y, if nd.open { "−" } else { "+" }, c.text_dim);
                crate::gfx::text_left(&p.with_clip(r), x + 18.0, r.center().y, &nd.name, col);
                if resp.clicked {
                    clicked = Some(i);
                    if ui.input().pointer.is_some_and(|q| mark.contains(q)) {
                        toggle = Some(i);
                    }
                }
                if resp.double_clicked {
                    go = Some(i);
                }
            }
        });
        self.top = res.offset;
        if let Some(i) = toggle {
            if self.nodes[i].open {
                self.collapse(i);
            } else {
                let n = self.nodes.len();
                self.expand(i, hidden);
                self.show = Some((i, i + 1 + self.nodes.len() - n));
            }
        }
        if let Some(i) = clicked.filter(|&i| i < self.nodes.len()) {
            if i != self.sel {
                self.sel = i;
                out = Out::Moved(self.nodes[i].path.clone());
            }
        }
        if let Some(i) = go.filter(|&i| i < self.nodes.len()) {
            out = Out::Go(self.nodes[i].path.clone());
        }
        out
    }

    /// Alt+F10: the tree in a window.
    pub fn ui(&mut self, ui: &mut Ui, hidden: bool) -> Out {
        let first = std::mem::take(&mut self.first);
        let mut out = Out::None;
        if !first {
            let keys: Vec<Key> = ui.input().keys.iter().map(|k| k.key.clone()).collect();
            for k in keys {
                if let Key::Named(k) = k {
                    match self.key(&k, hidden) {
                        Out::Moved(_) | Out::None => {}
                        o => out = o,
                    }
                }
            }
        }
        let mut open = true;
        let mut go = false;
        sc_api::look::dialog(ui, Window::new(tr("tree_title")).id("tree_window").detached(crate::detached()).open(&mut open).width(480.0), |ui| {
            if let Out::Go(p) = sc_api::look::card_m(ui, 0.0, |ui| self.body(ui, hidden, 420.0, true)) {
                out = Out::Go(p);
            }
            sc_api::look::footer(ui, |ui| {
                go = sc_api::look::main_button(ui, tr("ok"), true).clicked;
                if ui.button(tr("cancel")).clicked {
                    out = Out::Close;
                }
            });
        });
        if go {
            if let Some(n) = self.nodes.get(self.sel) {
                out = Out::Go(n.path.clone());
            }
        }
        if !open {
            out = Out::Close;
        }
        out
    }
}