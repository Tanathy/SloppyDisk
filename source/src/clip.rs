//! Ctrl+C / Ctrl+X / Ctrl+V with files.

use guirust::ui::Ui;
use std::path::PathBuf;

/// Files on the clipboard and whether they were cut (move on paste).
pub struct Files {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

#[cfg(windows)]
#[path = "clip_windows.rs"]
mod sys;

/// Puts files on the clipboard.
#[cfg(windows)]
pub fn set(_: &mut Ui, paths: &[PathBuf], cut: bool) -> bool {
    sys::set(paths, cut)
}

#[cfg(windows)]
pub fn get(_: &mut Ui) -> Option<Files> {
    sys::get()
}

#[cfg(windows)]
pub fn clear(_: &mut Ui) {
    sys::clear()
}

/// The last list put out: text says nothing about a cut.
#[cfg(not(windows))]
static CUT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// As text, one path a line: what editors and terminals can take.
#[cfg(not(windows))]
pub fn set(ui: &mut Ui, paths: &[PathBuf], cut: bool) -> bool {
    let text = paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
    ui.memory().clipboard_set(&text);
    *CUT.lock().unwrap_or_else(|e| e.into_inner()) = if cut { text } else { String::new() };
    true
}

#[cfg(not(windows))]
pub fn get(ui: &mut Ui) -> Option<Files> {
    let text = ui.memory().clipboard_get()?;
    let paths: Vec<PathBuf> = text.lines().filter_map(crate::util::path_of).collect();
    let cut = !text.is_empty() && *CUT.lock().unwrap_or_else(|e| e.into_inner()) == text;
    (!paths.is_empty() && paths.iter().all(|p| p.symlink_metadata().is_ok())).then_some(Files { paths, cut })
}

#[cfg(not(windows))]
pub fn clear(ui: &mut Ui) {
    ui.memory().clipboard_set("");
}
