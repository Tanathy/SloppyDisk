//! Directory hotlist (Ctrl+D): folders with a name of their own, in submenus.

use crate::i18n::tr;
use crate::{theme, PickAct};
use guirust::ui::{Column, RichText, Table, TextEdit, Ui};
use sc_api::look;
use std::path::PathBuf;

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Hot {
    /// Submenu, `a/b` inside another; empty: the list itself.
    pub menu: String,
    /// Empty: the folder's path.
    pub name: String,
    pub path: String,
}

impl Hot {
    /// A line of the settings: `menu|name|path`, or a path alone.
    pub fn parse(line: &str) -> Hot {
        let v: Vec<&str> = line.splitn(3, '|').collect();
        match v[..] {
            [menu, name, path] => Hot { menu: menu.into(), name: name.into(), path: path.into() },
            _ => Hot { path: line.into(), ..Hot::default() },
        }
    }

    pub fn line(&self) -> String {
        let plain = |s: &str| s.trim().replace('|', " ");
        if self.menu.is_empty() && self.name.is_empty() && !self.path.contains('|') { self.path.clone() } else { format!("{}|{}|{}", plain(&self.menu), plain(&self.name), self.path) }
    }

    fn label(&self) -> &str {
        if self.name.is_empty() { &self.path } else { &self.name }
    }
}

/// What the submenu `menu` shows, in the order of the list: its folders and the submenus in it.
pub fn items(list: &[Hot], menu: &str, side: usize) -> Vec<(String, PickAct)> {
    let mut v: Vec<(String, PickAct)> = Vec::new();
    let mut subs: Vec<&str> = Vec::new();
    for h in list {
        if h.menu == menu {
            v.push((h.label().to_string(), PickAct::Go(side, PathBuf::from(&h.path))));
            continue;
        }
        let inside = if menu.is_empty() { Some(h.menu.as_str()) } else { h.menu.strip_prefix(menu).and_then(|r| r.strip_prefix('/')) };
        if let Some(sub) = inside.and_then(|r| r.split('/').next()).filter(|s| !s.is_empty() && !subs.contains(s)) {
            subs.push(sub);
            let full = if menu.is_empty() { sub.to_string() } else { format!("{menu}/{sub}") };
            v.push((format!("{sub} →"), PickAct::HotMenu(full)));
        }
    }
    v
}

const LIST_H: f32 = 260.0;

/// The editor's fields: the table and, under it, the row that is open in it.
pub fn ui(ui: &mut Ui, list: &mut Vec<Hot>, sel: &mut usize) {
    *sel = (*sel).min(list.len().saturating_sub(1));
    let width = |ui: &Ui, of: fn(&Hot) -> &str, least: f32| look::column_width(ui, &list.iter().map(of).collect::<Vec<_>>(), least);
    let widths = [width(ui, |h| &h.menu, 130.0), width(ui, |h| &h.name, 160.0), width(ui, |h| &h.path, 300.0)];
    let columns = [(tr("hot_menu"), widths[0]), (tr("name"), widths[1]), (tr("hot_folder"), widths[2])].map(|(t, w)| Column::new(t, w).min(w).fixed_order());
    let area = guirust::geom::Rect::from_min_size(ui.cursor(), guirust::geom::vec2(ui.available_width(), LIST_H));
    let dim = theme::p().text_dim;
    let out = ui.scope_at(area, "hot_table", |ui| {
        Table::new("hot_list", &columns).inset(0.0).show(ui, list.len(), |r| r == *sel, |r| {
            let h = &list[r];
            vec![RichText::new(h.menu.as_str()).color(dim).into(), h.name.as_str().into(), h.path.as_str().into()]
        })
    });
    ui.allocate(area.size());
    if let Some(r) = out.clicked {
        *sel = r;
    }
    ui.horizontal(|ui| {
        let (i, n) = (*sel, list.len());
        if ui.button(tr("hot_new")).clicked {
            let menu = list.get(i).map_or(String::new(), |h| h.menu.clone());
            *sel = (i + 1).min(n);
            list.insert(*sel, Hot { menu, ..Hot::default() });
        }
        ui.set_enabled(i > 0 && i < n);
        if ui.button(tr("hot_up")).clicked {
            list.swap(i, i - 1);
            *sel = i - 1;
        }
        ui.set_enabled(i + 1 < n);
        if ui.button(tr("hot_down")).clicked {
            list.swap(i, i + 1);
            *sel = i + 1;
        }
        ui.set_enabled(i < n);
        if ui.button(tr("delete")).clicked {
            list.remove(i);
        }
        ui.set_enabled(true);
    });
    let i = *sel;
    let Some(h) = list.get_mut(i) else { return };
    for (label, text, hint) in [(tr("hot_folder"), &mut h.path, ""), (tr("name"), &mut h.name, ""), (tr("hot_menu"), &mut h.menu, "a/b")] {
        look::field(ui, label, |ui| {
            let w = ui.available_width();
            TextEdit::new(text).id(ui.make_id(("hot_field", label, i))).hint(hint).width(w).show(ui);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_menus() {
        let list: Vec<Hot> = [r"C:\a", r"Work||D:\w", r"Work/Old|Last year|D:\o", r"|Home|C:\h"].map(Hot::parse).to_vec();
        assert_eq!(list[0], Hot { path: r"C:\a".into(), ..Hot::default() });
        assert_eq!(list.iter().map(|h| Hot::parse(&h.line())).collect::<Vec<_>>(), list);
        let odd = Hot { path: "/a|b".into(), ..Hot::default() };
        assert_eq!(Hot::parse(&odd.line()), odd);
        let of = |menu: &str| items(&list, menu, 0).into_iter().map(|i| i.0).collect::<Vec<_>>();
        assert_eq!(of(""), [r"C:\a", "Work →", "Home"]);
        assert_eq!(of("Work"), [r"D:\w", "Old →"]);
        assert_eq!(of("Work/Old"), ["Last year"]);
    }
}
