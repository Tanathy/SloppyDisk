//! The kinds files are sorted into, from `kinds.ini`.

use guirust::geom::Color;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::OnceLock;

/// Sections of `kinds.ini`.
pub const COUNT: usize = 8;

#[derive(Clone, Copy)]
pub struct Kind {
    /// Text key.
    pub name: &'static str,
    dark: Color,
    light: Color,
}

impl Kind {
    pub fn ink(&self, dark: bool) -> Color {
        if dark { self.dark } else { self.light }
    }
}

struct Kinds {
    list: Vec<Kind>,
    by_ext: HashMap<&'static str, usize>,
}

fn color(s: &str) -> Color {
    let n = u32::from_str_radix(s, 16).unwrap_or_default();
    Color::rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
}

fn kinds() -> &'static Kinds {
    static K: OnceLock<Kinds> = OnceLock::new();
    K.get_or_init(|| {
        let mut k = Kinds { list: Vec::new(), by_ext: HashMap::new() };
        for l in include_str!("kinds.ini").lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            if let Some(name) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                k.list.push(Kind { name, dark: Color::rgb(0, 0, 0), light: Color::rgb(0, 0, 0) });
            }
            let (Some((key, v)), at) = (l.split_once('='), k.list.len().wrapping_sub(1)) else { continue };
            let Some(kind) = k.list.get_mut(at) else { continue };
            match key.trim() {
                "dark" => kind.dark = color(v.trim()),
                "light" => kind.light = color(v.trim()),
                "ext" => k.by_ext.extend(v.split_whitespace().map(|e| (e, at))),
                _ => {}
            }
        }
        k
    })
}

pub fn list() -> &'static [Kind] {
    &kinds().list
}

/// The kind of a file, by its name alone.
pub fn of(name: &OsStr) -> usize {
    Path::new(name).extension().and_then(OsStr::to_str).and_then(|e| kinds().by_ext.get(e.to_ascii_lowercase().as_str()).copied()).unwrap_or(COUNT - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_data_is_whole() {
        assert_eq!(list().len(), COUNT);
        let mut seen = std::collections::HashSet::new();
        for e in include_str!("kinds.ini").lines().filter_map(|l| l.strip_prefix("ext = ")).flat_map(str::split_whitespace) {
            assert!(seen.insert(e), "{e} is in two kinds");
            assert_eq!(e, e.to_ascii_lowercase());
        }
        let name = |f: &str| list()[of(OsStr::new(f))].name;
        assert_eq!(["a.PDF", "b.min.js", "c.tar.gz", "README", ".gitignore", "x.zzz"].map(name), ["fo_document", "fo_code", "fo_program", "fo_other", "fo_other", "fo_other"]);
    }
}
