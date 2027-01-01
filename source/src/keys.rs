//! Key combos ("Ctrl+Shift+F6") for the configurable shortcuts.

use guirust::input::KeyPress;
use guirust::keyboard::Key;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Combo {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Canonical key name: "F5", "A", "Delete", "Plus", "ArrowUp"...
    pub key: String,
}

/// Names accepted in settings, with their canonical spelling.
const NAMES: &[(&str, &str)] = &[
    ("del", "Delete"),
    ("delete", "Delete"),
    ("ins", "Insert"),
    ("insert", "Insert"),
    ("esc", "Escape"),
    ("escape", "Escape"),
    ("enter", "Enter"),
    ("return", "Enter"),
    ("backspace", "Backspace"),
    ("space", "Space"),
    ("tab", "Tab"),
    ("home", "Home"),
    ("end", "End"),
    ("pageup", "PageUp"),
    ("pagedown", "PageDown"),
    ("up", "ArrowUp"),
    ("arrowup", "ArrowUp"),
    ("down", "ArrowDown"),
    ("arrowdown", "ArrowDown"),
    ("left", "ArrowLeft"),
    ("arrowleft", "ArrowLeft"),
    ("right", "ArrowRight"),
    ("arrowright", "ArrowRight"),
    ("plus", "Plus"),
    ("minus", "Minus"),
    ("equals", "Equals"),
];

/// Canonical name of a key name typed in settings.
fn canonical(part: &str) -> Option<String> {
    let l = part.to_ascii_lowercase();
    if let Some((_, n)) = NAMES.iter().find(|(k, _)| *k == l) {
        return Some((*n).to_string());
    }
    if let Some(n) = l.strip_prefix('f').and_then(|d| d.parse::<u8>().ok()).filter(|n| (1..=24).contains(n)) {
        return Some(format!("F{n}"));
    }
    let mut ch = part.chars();
    match (ch.next(), ch.next()) {
        (Some('-'), None) => Some("Minus".into()),
        (Some('+'), None) => Some("Plus".into()),
        (Some('='), None) => Some("Equals".into()),
        (Some(c), None) => Some(c.to_uppercase().collect()),
        _ => None,
    }
}

/// Canonical name of a pressed key.
pub fn key_name(k: &Key) -> Option<String> {
    match k {
        // NamedKey's variant names are the canonical names (F5, ArrowUp, PageDown...).
        Key::Named(n) => Some(format!("{n:?}")),
        Key::Character(s) => canonical(s),
        _ => None,
    }
}

impl Combo {
    pub fn from_press(k: &KeyPress) -> Option<Self> {
        Some(Combo { ctrl: k.mods.ctrl, shift: k.mods.shift, alt: k.mods.alt, key: key_name(&k.key)? })
    }

    /// "Ctrl+Shift+F6" -> Combo; None for an unknown key name.
    pub fn parse(s: &str) -> Option<Self> {
        let mut c = Combo { ctrl: false, shift: false, alt: false, key: String::new() };
        let mut key = None;
        for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "cmd" => c.ctrl = true,
                "shift" => c.shift = true,
                "alt" => c.alt = true,
                _ => key = canonical(part),
            }
        }
        // A trailing "+" (Ctrl++) splits into empty parts: treat it as the Plus key.
        if key.is_none() && s.ends_with("++") {
            key = Some("Plus".into());
        }
        c.key = key?;
        Some(c)
    }

    pub fn label(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push_str("Ctrl+");
        }
        if self.shift {
            s.push_str("Shift+");
        }
        if self.alt {
            s.push_str("Alt+");
        }
        s.push_str(self.key.strip_prefix("Arrow").unwrap_or(&self.key));
        s
    }
}

/// "F8; Delete" -> combos (unknown parts are skipped).
pub fn parse_list(s: &str) -> Vec<Combo> {
    s.split(';').filter_map(|p| Combo::parse(p.trim())).collect()
}

pub fn list_label(v: &[Combo]) -> String {
    v.iter().map(Combo::label).collect::<Vec<_>>().join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_label() {
        assert_eq!(Combo::parse("Ctrl+Shift+F6").unwrap().label(), "Ctrl+Shift+F6");
        assert_eq!(Combo::parse("Ctrl++").unwrap().key, "Plus");
        assert_eq!(Combo::parse("ctrl+a").unwrap().label(), "Ctrl+A");
        assert_eq!(parse_list("F8; Del").len(), 2);
        let down = Combo::parse("Ctrl+Down").unwrap();
        assert_eq!((down.label().as_str(), Combo::parse(&down.label())), ("Ctrl+Down", Some(down.clone())));
        assert!(Combo::parse("Ctrl+Nope").is_none());
    }
}
