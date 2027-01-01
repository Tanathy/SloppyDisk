//! Symbolic links.

use std::io;
use std::path::Path;

pub fn name(target: &str, n: usize) -> String {
    match n {
        1 => target.into(),
        _ => format!("{target} ({n})"),
    }
}

pub fn create(target: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(test)]
pub fn target(p: &Path) -> Option<std::path::PathBuf> {
    std::fs::read_link(p).ok()
}
