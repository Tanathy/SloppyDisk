//! The folders against each other, and the files that are no readable pictures.

use crate::view::{Tab, View};
use guirust::geom::{pos, vec2, Rect};
use guirust::text::Family;
use guirust::ui::{Cell, Column, ScrollArea, Sense, Table, Ui};
use sc_api::{grouped, look, tr, Outcome};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

const CELL: (f32, f32) = (48.0, 26.0);

/// In how many groups two folders both have a picture; made when it is first looked at.
#[derive(Default)]
pub struct Matrix {
    folders: Vec<PathBuf>,
    /// By the smaller and the larger index; the same one twice: two pictures of one group.
    n: HashMap<(usize, usize), usize>,
    most: usize,
}

impl Matrix {
    pub fn clear(&mut self) {
        *self = Matrix::default();
    }

    /// `groups`: the folder of every picture, by group.
    fn new(groups: &[Vec<PathBuf>]) -> Matrix {
        // The folders with the most groups first.
        let mut in_groups: HashMap<&PathBuf, usize> = HashMap::new();
        groups.iter().for_each(|g| g.iter().collect::<BTreeSet<_>>().into_iter().for_each(|d| *in_groups.entry(d).or_default() += 1));
        let mut order: Vec<(&PathBuf, usize)> = in_groups.into_iter().collect();
        order.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let at: HashMap<&PathBuf, usize> = order.iter().enumerate().map(|(i, d)| (d.0, i)).collect();
        let mut n: HashMap<(usize, usize), usize> = HashMap::new();
        for g in groups {
            let mut v: Vec<usize> = g.iter().map(|d| at[d]).collect();
            v.sort_unstable();
            let pairs: BTreeSet<(usize, usize)> = (0..v.len()).flat_map(|i| (i + 1..v.len()).map(move |j| (i, j))).map(|(i, j)| (v[i], v[j])).collect();
            pairs.into_iter().for_each(|p| *n.entry(p).or_default() += 1);
        }
        Matrix { most: n.values().copied().max().unwrap_or(0), n, folders: order.into_iter().map(|d| d.0.clone()).collect() }
    }
}

impl View {
    pub fn overview_page(&mut self, ui: &mut Ui) {
        if self.all.is_empty() {
            look::strip(ui, |ui| ui.label(tr("dup_none")));
            return;
        }
        if self.matrix.folders.is_empty() {
            let Some(s) = &self.search else { return };
            let dir = |i: usize| s.found.pics[i].path.parent().map(PathBuf::from).unwrap_or_default();
            let groups: Vec<Vec<PathBuf>> = self.all.iter().map(|g| std::iter::once(g.kept).chain(g.members.iter().map(|m| m.pic)).map(dir).collect()).collect();
            self.matrix = Matrix::new(&groups);
        }
        let m = &self.matrix;
        let mut pick = None;
        look::card_fill(ui, 0.0, 0.0, |ui| {
            let (fs, c) = (ui.style().font_size, sc_api::palette());
            let p = ui.painter().clone();
            let th = p.line_height(fs, Family::Proportional);
            let names: Vec<String> = m.folders.iter().enumerate().map(|(i, d)| format!("{}   {}", i + 1, d.display())).collect();
            // As wide as the longest path: the whole of it scrolls sideways.
            let label = names.iter().map(|n| p.text_width(n, fs, Family::Proportional)).fold(0.0, f32::max).ceil() + look::INSET * 2.0;
            let card = ui.style().surface[1];
            let bar = ui.style().scrollbar_width;
            let view = ui.available_rect();
            // A row more at the top for the numbers, and room for the bar at the bottom.
            let rows = m.folders.len() + 1;
            ScrollArea::vertical().id("dup_ui_matrix").show_rows(ui, CELL.1, rows + 1, |ui, seen| {
                let top = ui.cursor().y - seen.start as f32 * CELL.1;
                let view = Rect::from_min_max(pos(view.left(), view.top()), pos(view.right(), view.bottom()));
                ui.hscroll(view, "matrix", |ui, off| {
                    let x0 = view.left() - off;
                    let p = ui.painter().clone();
                    let first = ((off - label) / CELL.0).floor().max(0.0) as usize;
                    let columns = first..m.folders.len().min(first + (view.width() / CELL.0) as usize + 2);
                    for r in seen.filter(|r| (1..rows).contains(r)) {
                        let (i, y) = (r - 1, top + r as f32 * CELL.1);
                        p.text(pos(x0 + look::INSET, y + (CELL.1 - th) * 0.5), &names[i], fs, Family::Proportional, c.text);
                        for j in columns.clone() {
                            let cell = Rect::from_min_size(pos(x0 + label + j as f32 * CELL.0, y), vec2(CELL.0 - 1.0, CELL.1 - 1.0));
                            let Some(&n) = m.n.get(&(i.min(j), i.max(j))) else {
                                p.rect(cell, 0.0, c.bg);
                                continue;
                            };
                            let share = (n as f32 / m.most as f32).sqrt();
                            let resp = ui.interact(cell, ui.make_id(("cell", i, j)), Sense::CLICK);
                            p.rect(cell, 0.0, c.bg);
                            p.rect(cell, 0.0, if resp.hovered { c.block_done } else { c.block.with_alpha((60.0 + 195.0 * share) as u8) });
                            let t = grouped(n as u64);
                            p.text(pos(cell.center().x - p.text_width(&t, fs, Family::Proportional) * 0.5, cell.center().y - th * 0.5), &t, fs, Family::Proportional, if resp.hovered { c.bg } else { c.text });
                            if resp.clicked {
                                pick = Some((m.folders[i].clone(), m.folders[j].clone()));
                            }
                        }
                    }
                    p.rect(Rect::from_min_size(view.min, vec2(view.width(), CELL.1)), 0.0, card);
                    for j in columns {
                        let t = (j + 1).to_string();
                        p.text(pos(x0 + label + (j as f32 + 0.5) * CELL.0 - p.text_width(&t, fs, Family::Proportional) * 0.5, view.top() + (CELL.1 - th) * 0.5), &t, fs, Family::Proportional, c.text_dim);
                    }
                    ((), label + m.folders.len() as f32 * CELL.0 + bar)
                });
            });
        });
        if pick.is_some() {
            self.filter = pick;
            self.at = (0, 1);
            self.arrange();
            self.reveal = true;
            self.tab = Tab::Results;
        }
    }

    pub fn unreadable_page(&mut self, ui: &mut Ui) {
        let Some(s) = &self.search else { return };
        let list = &s.found.unreadable;
        let sizes: Vec<String> = list.iter().map(|u| sc_api::fmt_size(u.1)).collect();
        let size_w = look::column_width(ui, &sizes.iter().map(String::as_str).collect::<Vec<_>>(), 70.0);
        let columns = [Column::new(tr("dup_file"), 220.0).fill(1.0).min(120.0).fixed_order(), Column::new(tr("dup_folder"), 300.0).fill(2.0).min(120.0).fixed_order(), Column::new(tr("dup_size"), size_w).right().fixed_order(), Column::new("", 40.0).fixed_order()];
        let mut show = None;
        look::card_fill(ui, 0.0, 0.0, |ui| {
            let out = Table::new("dup_ui_unreadable", &columns).inset(look::INSET).show(ui, list.len(), |_| false, |i| {
                let p = &list[i].0;
                let text = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                vec![text(p.file_name()).into(), text(p.parent().map(|d| d.as_os_str())).into(), sizes[i].as_str().into(), Cell::Buttons(vec![tr("dup_show").into()])]
            });
            show = out.button.map(|b| b.0).or(out.double_clicked);
        });
        if let Some(i) = show {
            self.out = list[i].0.parent().map(|d| Outcome::Navigate(d.into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_of_folders_counts_a_group_once() {
        let d = |s: &str| PathBuf::from(s);
        let m = Matrix::new(&[vec![d("a"), d("b"), d("b"), d("b")], vec![d("b"), d("a")], vec![d("c"), d("c")]]);
        assert_eq!(m.folders, [d("a"), d("b"), d("c")]);
        assert_eq!(m.n, HashMap::from([((0, 1), 2), ((1, 1), 1), ((2, 2), 1)]));
        assert_eq!(m.most, 2);
    }
}
