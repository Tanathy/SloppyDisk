//! What the window keeps for the next time, as `key = value` lines.

use crate::compare::COPY;
use crate::groups::Rule;
use std::path::{Path, PathBuf};

/// Lowest score taken by each of the three choices.
pub const LEVELS: [f32; 3] = [COPY, 0.7, 0.0];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Order {
    Space,
    Count,
    Folder,
    Date,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub folders: Vec<String>,
    /// The folder where nothing is marked.
    pub primary: Option<usize>,
    pub recursive: bool,
    pub turned: bool,
    pub crops: bool,
    /// Only pictures of different folders are compared.
    pub across: bool,
    pub min_side: u32,
    pub score: f32,
    pub rules: Vec<Rule>,
    /// Marked pictures go to `target`, not to the recycle bin.
    pub to_folder: bool,
    pub target: String,
    pub order: Order,
    /// The two pictures on top of each other, with a line between them.
    pub divider: bool,
    pub loupe: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            folders: Vec::new(),
            primary: None,
            recursive: true,
            turned: true,
            crops: false,
            across: false,
            min_side: 64,
            score: LEVELS[1],
            rules: vec![Rule::Resolution, Rule::Size, Rule::Oldest],
            to_folder: false,
            target: String::new(),
            order: Order::Space,
            divider: false,
            loupe: false,
        }
    }
}

const ORDERS: [(Order, &str); 4] = [(Order::Space, "space"), (Order::Count, "count"), (Order::Folder, "folder"), (Order::Date, "date")];

impl Settings {
    pub fn read(text: &str) -> Settings {
        let mut s = Settings::default();
        let mut rules = Vec::new();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim())) {
            let on = v == "1";
            match k {
                "folder" => s.folders.push(v.into()),
                "primary" => s.primary = v.parse().ok(),
                "subfolders" => s.recursive = on,
                "turned" => s.turned = on,
                "cutouts" => s.crops = on,
                "across" => s.across = on,
                "min_side" => s.min_side = v.parse().unwrap_or(s.min_side),
                "match" => s.score = v.parse().map_or(s.score, |x: f32| x.clamp(0.0, 1.0)),
                "keep" => rules.extend(match v.split_once(' ').unwrap_or((v, "")) {
                    ("in", d) => Some(Rule::Folder(d.trim().into())),
                    ("resolution", _) => Some(Rule::Resolution),
                    ("size", _) => Some(Rule::Size),
                    ("oldest", _) => Some(Rule::Oldest),
                    _ => None,
                }),
                "to_folder" => s.to_folder = on,
                "target" => s.target = v.into(),
                "order" => s.order = ORDERS.iter().find(|o| o.1 == v).map_or(s.order, |o| o.0),
                "divider" => s.divider = on,
                "loupe" => s.loupe = on,
                _ => {}
            }
        }
        if !rules.is_empty() {
            s.rules = rules;
        }
        s.primary = s.primary.filter(|&p| p < s.folders.len());
        s
    }

    pub fn write(&self) -> String {
        let mut out = String::new();
        let mut put = |k: &str, v: &str| out += &format!("{k} = {v}\n");
        self.folders.iter().filter(|f| !f.trim().is_empty()).for_each(|f| put("folder", f.trim()));
        if let Some(p) = self.primary {
            // Empty rows are not written.
            put("primary", &self.folders.iter().take(p).filter(|f| !f.trim().is_empty()).count().to_string());
        }
        for (k, on) in [("subfolders", self.recursive), ("turned", self.turned), ("cutouts", self.crops), ("across", self.across), ("to_folder", self.to_folder), ("divider", self.divider), ("loupe", self.loupe)] {
            put(k, if on { "1" } else { "0" });
        }
        put("min_side", &self.min_side.to_string());
        put("match", &self.score.to_string());
        for r in &self.rules {
            put("keep", &match r {
                Rule::Folder(d) => format!("in {}", d.display()),
                Rule::Resolution => "resolution".into(),
                Rule::Size => "size".into(),
                Rule::Oldest => "oldest".into(),
            });
        }
        put("target", &self.target);
        put("order", ORDERS.iter().find(|o| o.0 == self.order).map_or("", |o| o.1));
        out
    }

    /// The listed folders that are there.
    pub fn dirs(&self) -> Vec<PathBuf> {
        self.folders.iter().filter_map(|f| dir(f)).collect()
    }
}

pub fn dir(text: &str) -> Option<PathBuf> {
    let p = Path::new(text.trim());
    p.is_dir().then(|| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_back() {
        let s = Settings {
            folders: vec!["D:/pictures".into(), "E:/a = b".into()],
            primary: Some(1),
            recursive: false,
            turned: false,
            crops: true,
            across: true,
            min_side: 256,
            score: 0.234_897,
            rules: vec![Rule::Folder("D:/pictures/best".into()), Rule::Oldest],
            to_folder: true,
            target: "D:/Duplicates".into(),
            order: Order::Date,
            divider: true,
            loupe: true,
        };
        assert_eq!(Settings::read(&s.write()), s);
        assert_eq!(Settings::read("primary = 3\nmatch = 7\nkeep = x\nnoise"), Settings { score: 1.0, ..Settings::default() });
        let gap = Settings { folders: vec!["a".into(), " ".into(), "b".into()], primary: Some(2), ..Settings::default() };
        assert_eq!(Settings::read(&gap.write()).primary, Some(1));
    }
}
