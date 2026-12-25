//! The desktops offer no menu for files: only the app's own and the extensions' entries show.

use std::path::PathBuf;

#[allow(dead_code)]
pub struct Item {
    pub label: String,
    pub id: u32,
    pub disabled: bool,
    pub sub: Vec<Item>,
}

pub struct ShellMenu {
    pub items: Vec<Item>,
}

impl ShellMenu {
    pub fn new(_hwnd: isize, _paths: &[PathBuf], _extended: bool) -> Result<Self, String> {
        Ok(ShellMenu { items: Vec::new() })
    }

    pub fn invoke(&self, _id: u32) -> Result<bool, String> {
        Ok(false)
    }
}
