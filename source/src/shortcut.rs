//! Shortcuts to files and folders, as the system has them.

use std::io;
use std::path::{Path, PathBuf};

#[cfg_attr(windows, path = "shortcut_windows.rs")]
#[cfg_attr(not(windows), path = "shortcut_linux.rs")]
mod sys;

/// Makes one to `target` in the folder `dir`, under a free name. Where it is.
pub fn create(target: &Path, dir: &Path) -> io::Result<PathBuf> {
    // A drive has no name of its own.
    let name = target.file_name().map_or_else(|| target.to_string_lossy().replace([':', '\\', '/'], ""), |n| n.to_string_lossy().into_owned());
    let free = (1..).map(|n| dir.join(sys::name(&name, n))).find(|p| std::fs::symlink_metadata(p).is_err()).unwrap_or_default();
    sys::create(target, &free)?;
    Ok(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leads_to_its_target() {
        let d = std::env::temp_dir().join(format!("sc_shortcut_{}", std::process::id()));
        std::fs::create_dir_all(d.join("to")).unwrap();
        let file = d.join("árvíz tűrő.txt");
        std::fs::write(&file, "x").unwrap();
        let (one, two) = (create(&file, &d.join("to")).unwrap(), create(&file, &d.join("to")).unwrap());
        assert_ne!(one, two);
        assert_eq!(sys::target(&one).unwrap(), file);
        assert_eq!(sys::target(&create(&d, &d.join("to")).unwrap()).unwrap(), d);
        std::fs::remove_dir_all(d).unwrap();
    }
}
