//! Names of files and folders in a colour of their own, by masks (Preferences → Display).

use crate::i18n::tr;
use crate::settings::Settings;
use crate::util::Mask;
use guirust::geom::Color;
use guirust::ui::{TextEdit, Ui};
use sc_api::look;

#[derive(Clone, Debug, PartialEq)]
pub struct FileColor {
    pub name: String,
    /// As `Mask` takes them; those that end in a slash are for folders.
    pub masks: String,
    pub color: Color,
}

impl FileColor {
    /// A line of the settings: `#rrggbb|name|masks`.
    pub fn parse(line: &str) -> Option<FileColor> {
        let mut v = line.splitn(3, '|');
        Some(FileColor { color: Color::from_hex(v.next()?)?, name: v.next()?.into(), masks: v.next()?.into() })
    }

    pub fn line(&self) -> String {
        let c = self.color;
        format!("#{:02x}{:02x}{:02x}|{}|{}", c.r, c.g, c.b, self.name.trim().replace('|', " "), self.masks.trim())
    }
}

/// The list until it is edited, its names in the selected language.
pub fn defaults() -> Vec<FileColor> {
    let line = |l: &'static str| {
        let mut v = l.splitn(3, ' ');
        Some(FileColor { name: tr(v.next()?).into(), color: Color::from_hex(v.next()?)?, masks: v.next()?.into() })
    };
    include_str!("filecolors.txt").lines().filter_map(line).collect()
}

pub struct Rule {
    files: Option<Mask>,
    dirs: Option<Mask>,
    pub color: Color,
}

impl Rule {
    fn new(c: &FileColor) -> Rule {
        let text = c.masks.trim();
        if text.starts_with('<') {
            return Rule { files: Some(Mask::new(text)), dirs: None, color: c.color };
        }
        let (inc, exc) = text.split_once('|').unwrap_or((text, ""));
        let pick = |s: &str, dir: bool| {
            let of = |p: &&str| !p.is_empty() && p.ends_with(['\\', '/']) == dir;
            s.split([' ', ';']).filter(of).map(|p| p.trim_end_matches(['\\', '/'])).collect::<Vec<_>>().join(" ")
        };
        let mask = |dir| Some(pick(inc, dir)).filter(|i| !i.is_empty()).map(|i| Mask::new(&format!("{i}|{}", pick(exc, dir))));
        Rule { files: mask(false), dirs: mask(true), color: c.color }
    }

    /// `lname`: the lower-case name.
    pub fn matches(&self, lname: &str, dir: bool) -> bool {
        let of = if dir { &self.dirs } else { &self.files };
        of.as_ref().is_some_and(|m| m.matches(lname))
    }
}

/// The rules in force, in order: the first that matches decides.
pub fn rules(s: &Settings) -> Vec<Rule> {
    if !s.file_colors_on {
        return Vec::new();
    }
    s.file_colors.clone().unwrap_or_else(defaults).iter().map(Rule::new).collect()
}

/// True when the panels are to take the colours anew.
pub fn ui(ui: &mut Ui, s: &mut Settings) -> bool {
    let mut changed = look::heading(ui, tr("sec_file_colors"), |ui| {
        let gap = ui.style().spacing.x;
        ui.add_space(look::INSET - gap);
        ui.checkbox(&mut s.file_colors_on, "").changed
    });
    if !s.file_colors_on {
        return changed;
    }
    look::card(ui, |ui| {
        let before = s.file_colors.clone().unwrap_or_else(defaults);
        let mut list = before.clone();
        changed |= rows(ui, &mut list);
        look::line(ui, |ui| {
            if ui.button(tr("rule_add_pattern")).clicked {
                let color = list.last().map_or(crate::theme::p().text, |c| c.color);
                list.push(FileColor { name: String::new(), masks: String::new(), color });
            }
            ui.set_enabled(s.file_colors.is_some());
            if ui.button(tr("bar_reset")).clicked {
                s.file_colors = None;
                (list, changed) = (before.clone(), true);
            }
            ui.set_enabled(true);
        });
        if list != before {
            s.file_colors = Some(list);
        }
    });
    changed
}

fn rows(ui: &mut Ui, list: &mut Vec<FileColor>) -> bool {
    enum Do {
        Up,
        Down,
        Remove,
    }
    let (mut changed, mut act) = (false, None);
    let n = list.len();
    for (i, c) in list.iter_mut().enumerate() {
        look::line(ui, |ui| {
            let w = ui.available_width();
            let gap = ui.style().spacing.x;
            changed |= TextEdit::new(&mut c.name).id(ui.make_id(("color_name", i))).hint(tr("name")).width(NAME_W).show(ui).lost_focus;
            changed |= TextEdit::new(&mut c.masks).id(ui.make_id(("color_mask", i))).hint("*.zip build\\").width(w - NAME_W - END_W - gap).show(ui).lost_focus;
            // While the picker is dragged only the swatch follows; the panels do at the release.
            let held = ui.make_id("color_held");
            if ui.color_button(&format!("color_{i}"), &mut c.color) {
                c.color = c.color.with_alpha(255);
                *ui.memory().data::<bool>(held) = true;
            }
            if !ui.input().down[0] {
                changed |= std::mem::take(ui.memory().data::<bool>(held));
            }
            for (label, on, what) in [("↑", i > 0, Do::Up), ("↓", i + 1 < n, Do::Down), ("×", true, Do::Remove)] {
                ui.set_enabled(on);
                if ui.small_button(label).clicked {
                    act = Some((i, what));
                }
            }
            ui.set_enabled(true);
        });
    }
    match act {
        Some((i, Do::Up)) => list.swap(i, i - 1),
        Some((i, Do::Down)) => list.swap(i, i + 1),
        Some((i, Do::Remove)) => drop(list.remove(i)),
        None => return changed,
    }
    true
}

const NAME_W: f32 = 146.0;
/// The swatch and the three buttons.
const END_W: f32 = 124.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn of(masks: &str) -> Rule {
        Rule::new(&FileColor { name: String::new(), masks: masks.into(), color: Color::WHITE })
    }

    #[test]
    fn a_slash_is_for_folders() {
        let r = of("*.log; build\\ .git/ | old*.log keep\\");
        for (name, dir, hit) in [("a.log", false, true), ("old.log", false, false), ("a.log", true, false), ("build", true, true), ("build", false, false), (".git", true, true), ("keep", true, false)] {
            assert_eq!(r.matches(name, dir), hit, "{name} {dir}");
        }
        assert!(of("<^a").matches("ab", false) && !of("<^a").matches("ab", true));
        assert!(!of(" ").matches("a", false) && !of(" ").matches("a", true), "an empty one colours nothing");
    }

    #[test]
    fn lines_are_read_back() {
        let c = FileColor { name: "a|b".into(), masks: "*.a|*.b x\\".into(), color: Color::rgb(1, 2, 255) };
        assert_eq!(FileColor::parse(&c.line()), Some(FileColor { name: "a b".into(), ..c }));
        assert_eq!(FileColor::parse("blue|*.a"), None);
    }

    /// The same colours are for every style: readable on dark and on light.
    #[test]
    fn the_default_ones_can_be_read_on_both() {
        let lum = |c: Color| {
            let f = |x: u8| { let x = x as f32 / 255.0; if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) } };
            0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
        };
        let list = defaults();
        assert_eq!(list.len(), include_str!("filecolors.txt").lines().count());
        for c in list {
            let l = lum(c.color) + 0.05;
            let (dark, light) = (l / (lum(Color::rgb(0x1b, 0x1b, 0x1b)) + 0.05), 1.05 / l);
            assert!(dark > 3.5 && light > 3.5, "{}: {dark} {light}", c.name);
        }
    }
}
