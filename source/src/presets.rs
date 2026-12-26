//! Named sets of a window's fields, at the right of a heading: pick, save, delete.

use crate::i18n::tr;
use guirust::ui::{Id, TextEdit, Ui};

pub enum Act<T> {
    None,
    Load(T),
    /// The list changed: write it out.
    Changed,
}

/// Drawn right to left, after the heading's other buttons; `current` is what Save keeps.
pub fn ui<T: Clone>(ui: &mut Ui, salt: &str, title: &str, items: &mut Vec<(String, T)>, name: &mut String, current: &T) -> Act<T> {
    let mut act = Act::None;
    let key = name.trim().replace(['[', ']'], "");
    let at = items.iter().position(|(n, _)| *n == key);
    if let Some(i) = at {
        if ui.button(tr("delete")).clicked {
            items.remove(i);
            name.clear();
            return Act::Changed;
        }
    }
    if !key.is_empty() && ui.button(tr("save")).clicked {
        match at {
            Some(i) => items[i].1 = current.clone(),
            None => items.push((key, current.clone())),
        }
        act = Act::Changed;
    }
    let hint = if items.is_empty() { title } else { tr("name") };
    // Room for the hint: one that does not fit is left out.
    let w = (crate::gfx::width(ui.painter(), hint) + ui.style().input_padding.x * 2.0 + 4.0).ceil().max(150.0);
    TextEdit::new(name).id(Id::new((salt, "preset_name"))).hint(hint).width(w).show(ui);
    if !items.is_empty() {
        let w = sc_api::look::combo_width(ui, &[title], 160.0);
        ui.combo_box(&format!("{salt}_preset"), title, w, |ui| {
            for (n, v) in items.iter() {
                if ui.selectable(n == name, n.as_str()).clicked {
                    act = Act::Load(v.clone());
                    *name = n.clone();
                }
            }
        });
    }
    act
}
