//! Saved views (View menu): how the active panel lists its folder, and what is around the panels.

use crate::panel::{SortKey, View};
use crate::{plugin, App, Cmd};

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub name: String,
    /// Keys of the metadata columns.
    fields: Vec<String>,
    /// None: a set of columns alone.
    look: Option<Look>,
}

#[derive(Clone, Debug, PartialEq)]
struct Look {
    /// One of `LISTS`, or the extension that fills the column.
    list: String,
    /// One of `SORTS`, or the key of a metadata column.
    sort: String,
    asc: bool,
    trees: u8,
    tree: bool,
    stacked: bool,
    side_bar: bool,
}

const LISTS: [(&str, View); 3] = [("full", View::Full), ("brief", View::Brief), ("thumbs", View::Thumbs)];
const SORTS: [(&str, SortKey); 5] = [("name", SortKey::Name), ("ext", SortKey::Ext), ("size", SortKey::Size), ("date", SortKey::Modified), ("unsorted", SortKey::Unsorted)];

impl Saved {
    /// A line of the settings: `view=name|columns`, or
    /// `layout=name|list|sort|asc|trees|tree|stacked|side bar|columns`.
    pub fn parse(key: &str, v: &str) -> Option<Saved> {
        let mut f = v.split('|').map(|x| x.trim().to_string());
        let name = f.next().filter(|n| !n.is_empty())?;
        let look = if key == "layout" {
            let (list, sort) = (f.next()?, f.next()?);
            let mut num = || f.next()?.parse::<u8>().ok();
            Some(Look { list, sort, asc: num()? > 0, trees: num()?.min(2), tree: num()? > 0, stacked: num()? > 0, side_bar: num()? > 0 })
        } else {
            None
        };
        Some(Saved { name, fields: f.filter(|x| !x.is_empty()).collect(), look })
    }

    pub fn line(&self) -> String {
        let fields: String = self.fields.iter().map(|f| format!("|{f}")).collect();
        match &self.look {
            None => format!("view={}{fields}", self.name),
            Some(l) => format!("layout={}|{}|{}|{}|{}|{}|{}|{}{fields}", self.name, l.list, l.sort, l.asc as u8, l.trees, l.tree as u8, l.stacked as u8, l.side_bar as u8),
        }
    }
}

impl App {
    /// What a view saved now would be.
    pub(crate) fn view_now(&self, name: String) -> Saved {
        let (p, s) = (&self.panels[self.active], &self.settings);
        let list = match p.view {
            View::Custom(pi) => plugin::all().get(pi).map_or("full", |p| p.id()),
            v => LISTS.iter().find(|l| l.1 == v).map_or("full", |l| l.0),
        };
        let (key, field, asc) = p.order();
        let sort = SORTS.iter().find(|x| x.1 == key).map_or(field, |x| x.0);
        let look = Look { list: list.into(), sort: sort.into(), asc, trees: s.trees, tree: p.tree.is_some(), stacked: s.stacked, side_bar: s.side_bar };
        Saved { name, fields: p.fields.clone(), look: Some(look) }
    }

    pub(crate) fn show_saved(&mut self, v: &Saved) {
        let i = self.active;
        self.panels[i].set_fields(v.fields.clone());
        self.settings.fields[i] = v.fields.clone();
        if let Some(l) = &v.look {
            let custom = || plugin::all().iter().position(|p| p.id() == l.list && plugin::enabled().any(|e| e.id() == l.list)).map(View::Custom);
            let list = LISTS.iter().find(|x| x.0 == l.list).map(|x| x.1).or_else(custom).unwrap_or(View::Full);
            let p = &mut self.panels[i];
            p.set_view(list);
            match SORTS.iter().find(|x| x.0 == l.sort) {
                Some(x) => p.set_order(x.1, "", l.asc),
                None => p.set_order(SortKey::Field, &l.sort, l.asc),
            }
            (self.settings.trees, self.settings.stacked, self.settings.side_bar) = (l.trees, l.stacked, l.side_bar);
            self.show_trees();
            if self.panels[i].tree.is_some() != l.tree {
                self.run_cmd(Cmd::TreePanel);
            }
        }
        self.settings.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_back() {
        for l in ["view=Photos|exif:date|exif:camera", "layout=Code|brief|size|0|1|0|1|1", "layout=N|git|exif:date|1|0|1|0|0|exif:date"] {
            let (k, v) = l.split_once('=').unwrap();
            assert_eq!(Saved::parse(k, v).expect(l).line(), l);
        }
        assert!(Saved::parse("layout", "Code|brief").is_none() && Saved::parse("view", "|a").is_none());
    }
}
