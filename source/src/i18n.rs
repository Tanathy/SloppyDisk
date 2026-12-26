//! UI translations: the app's own in `data/langs/<code>/core.lang`, each extension's
//! in `extensions/<id>/langs/<code>.lang` (it brings and takes its texts with it).
//! Format: UTF-8, `key = value` per line, `#` comments, `{0}` `{1}` placeholders.
//! English is loaded under the chosen language, so a partial file still works.
//! Strings are leaked to `&'static str`: languages load rarely, and lookups stay
//! allocation-free in the per-frame UI code.

use std::collections::HashMap;
use crate::util::data_dir;
use std::sync::RwLock;

const EN: &[(&str, &str)] = &[
    ("name", "Name"),
    ("ext", "Ext"),
    ("size", "Size"),
    ("modified", "Modified"),
    ("dir", "<DIR>"),
    ("rename", "Rename"),
    ("copy", "Copy"),
    ("move", "Move"),
    ("new_folder", "New folder"),
    ("delete", "Delete"),
    ("hidden", "Hidden"),
    ("quit", "Quit"),
    ("go_to", "Go to folder"),
    ("ok", "OK"),
    ("cancel", "Cancel"),
    ("to", "to:"),
    ("delete_confirm", "Permanently delete {0}?"),
    ("n_items", "{0} items"),
    ("status", "{0} folders · {1} files · {2}"),
    ("status_marked", "{0} marked · {1}"),
    ("copying", "Copying"),
    ("moving", "Moving"),
    ("deleting", "Deleting"),
    ("progress_items", "{0} / {1} items"),
    ("err_target_missing", "Target folder does not exist: {0}"),
    ("err_create", "Cannot create folder: {0}"),
    ("err_exists", "Already exists: {0}"),
    ("err_rename", "Rename failed: {0}"),
    ("err_open", "Cannot open: {0}"),
    ("err_same", "Source and target are the same: {0}"),
    ("err_into_self", "Cannot copy a folder into itself: {0}"),
    ("err_cancelled", "Cancelled"),
    ("language", "Language"),
    ("preferences", "Preferences"),
    ("style", "Style"),
    ("show_hidden", "Show hidden files"),
    ("dirs_first", "Folders first"),
    ("confirm_delete", "Confirm delete"),
    ("close", "Close"),
];

static TABLE: RwLock<Option<HashMap<&'static str, &'static str>>> = RwLock::new(None);
/// The loaded language.
static CODE: RwLock<String> = RwLock::new(String::new());

/// Translated string for `key`; unknown keys return the key itself.
pub fn tr(key: &'static str) -> &'static str {
    if let Some(v) = TABLE.read().ok().and_then(|t| t.as_ref().and_then(|t| t.get(key).copied())) {
        return v;
    }
    EN.iter().find(|(k, _)| *k == key).map_or(key, |(_, v)| v)
}

/// `tr` with `{0}`, `{1}`… replaced by `args`.
pub fn trf(key: &'static str, args: &[&str]) -> String {
    let mut s = tr(key).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

fn core_file(code: &str) -> std::path::PathBuf {
    data_dir("langs").join(code).join("core.lang")
}

/// The language's own name, from the file's header line (`# Sloppy Disk – Magyar`).
pub fn display_name(code: &str) -> String {
    std::fs::read_to_string(core_file(code))
        .ok()
        .and_then(|t| t.lines().next().and_then(|l| l.rsplit_once('–')).map(|(_, n)| n.trim().to_string()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| code.to_string())
}

/// Available language codes (folders with a `core.lang`), sorted.
pub fn available() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(data_dir("langs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("core.lang").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    if !v.iter().any(|c| c == "en") {
        v.push("en".into());
    }
    v.sort();
    v
}

fn read_into(map: &mut HashMap<&'static str, &'static str>, file: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(file) else { return };
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k: &'static str = Box::leak(k.trim().to_string().into_boxed_str());
            let v: &'static str = Box::leak(v.trim().to_string().into_boxed_str());
            map.insert(k, v);
        }
    }
}

/// Extensions installed while the app runs: their texts survive a reload.
static ADDED: RwLock<Vec<std::path::PathBuf>> = RwLock::new(Vec::new());

pub fn load(code: &str) {
    // The table stays locked while it is rebuilt: an extension added meanwhile is not lost.
    let Ok(mut t) = TABLE.write() else { return };
    let mut map = HashMap::new();
    let mut exts: Vec<std::path::PathBuf> = std::fs::read_dir(crate::util::ext_dir()).into_iter().flatten().flatten().map(|e| e.path().join("langs")).collect();
    exts.extend(ADDED.read().map(|a| a.clone()).unwrap_or_default());
    let codes: &[&str] = if code == "en" { &["en"] } else { &["en", code] };
    for c in codes {
        read_into(&mut map, &core_file(c));
        for d in &exts {
            read_into(&mut map, &d.join(format!("{c}.lang")));
        }
    }
    *t = Some(map);
    if let Ok(mut c) = CODE.write() {
        *c = code.to_string();
    }
    crate::columns::invalidate();
}

/// Adds the texts of an extension installed while the app runs (`<dir>/langs`).
pub fn load_extension(dir: &std::path::Path) {
    let Ok(mut t) = TABLE.write() else { return };
    let code = CODE.read().map(|c| c.clone()).unwrap_or_default();
    let langs = dir.join("langs");
    let map = t.get_or_insert_with(HashMap::new);
    for c in ["en", code.as_str()] {
        read_into(map, &langs.join(format!("{c}.lang")));
    }
    if let Ok(mut a) = ADDED.write() {
        if !a.contains(&langs) {
            a.push(langs);
        }
    }
}

/// The language to start with: the user's own where there is one, else English.
pub fn system_lang() -> String {
    closest(&system_locale(), &available())
}

/// The language of `have` for a locale like "pt-BR" or "hu_HU.UTF-8".
fn closest(locale: &str, have: &[String]) -> String {
    let full = locale.split(['.', '@']).next().unwrap_or_default().replace('_', "-").to_lowercase();
    let short = match full.split('-').next().unwrap_or_default() {
        "no" | "nn" => "nb",
        s => s,
    };
    let code = [full.as_str(), short].into_iter().find(|c| have.iter().any(|h| h == c));
    code.unwrap_or("en").to_string()
}

#[cfg(windows)]
fn system_locale() -> String {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, len: i32) -> i32;
    }
    let mut buf = [0u16; 85];
    // SAFETY: the buffer is as long as the length passed.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
}

#[cfg(not(windows))]
fn system_locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|k| std::env::var(k).ok()).find(|v| !v.is_empty()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    /// key → its placeholders; a key given twice is an error (the later one would win).
    fn parse(file: &Path) -> BTreeMap<String, BTreeSet<String>> {
        let text = std::fs::read_to_string(file).unwrap();
        let mut map = BTreeMap::new();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let (k, v) = line.split_once('=').unwrap_or_else(|| panic!("{}: no '=' in {line}", file.display()));
            let holes = (0..10).map(|i| format!("{{{i}}}")).filter(|h| v.contains(h.as_str())).collect();
            assert!(map.insert(k.trim().to_string(), holes).is_none(), "{}: {} twice", file.display(), k.trim());
        }
        map
    }

    fn same_as_en(en: &Path, other: &Path) {
        let (en, o) = (parse(en), parse(other));
        let name = other.display();
        let missing: Vec<_> = en.keys().filter(|k| !o.contains_key(*k)).collect();
        let extra: Vec<_> = o.keys().filter(|k| !en.contains_key(*k)).collect();
        assert!(missing.is_empty() && extra.is_empty(), "{name}: missing {missing:?}, extra {extra:?}");
        for (k, holes) in &en {
            assert_eq!(holes, &o[k], "{name}: placeholders of {k}");
        }
    }

    #[test]
    fn the_language_of_a_locale() {
        let have = ["en", "hu", "nb", "pt", "pt-br"].map(String::from);
        for (locale, want) in [("hu-HU", "hu"), ("hu_HU.UTF-8", "hu"), ("pt-BR", "pt-br"), ("pt_BR.UTF-8", "pt-br"), ("pt-PT", "pt"), ("nb-NO", "nb"), ("nn_NO@x", "nb"), ("no", "nb"), ("ja-JP", "en"), ("C", "en"), ("C.UTF-8", "en"), ("", "en")] {
            assert_eq!(super::closest(locale, &have), want, "{locale}");
        }
    }

    #[test]
    fn every_language_has_the_english_keys() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let langs = root.join("../data/langs");
        let codes: Vec<String> = std::fs::read_dir(&langs).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(codes.len() > 1);
        for c in &codes {
            same_as_en(&langs.join("en/core.lang"), &langs.join(c).join("core.lang"));
        }
        for ext in std::fs::read_dir(root.join("../extensions")).unwrap().flatten() {
            let dir = ext.path().join("langs");
            if !dir.is_dir() {
                continue;
            }
            for c in &codes {
                same_as_en(&dir.join("en.lang"), &dir.join(format!("{c}.lang")));
            }
        }
    }
}
