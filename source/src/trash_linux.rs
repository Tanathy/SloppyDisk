//! The trash of the desktops (freedesktop.org Trash specification 1.0): the home trash, or
//! one on the file's own disk.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

fn uid() -> u32 {
    // SAFETY: no arguments, never fails.
    unsafe { sc_base::sys::getuid() }
}

fn device(p: &Path) -> Option<u64> {
    p.ancestors().find_map(|a| fs::metadata(a).ok()).map(|m| m.dev())
}

/// `$top/.Trash/$uid` where the administrator made a `.Trash` with the sticky bit, else `$top/.Trash-$uid`.
fn disk_trash(top: &Path) -> PathBuf {
    let shared = top.join(".Trash");
    let ok = fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.mode() & sc_base::sys::S_ISVTX != 0);
    if ok { shared.join(uid().to_string()) } else { top.join(format!(".Trash-{}", uid())) }
}

pub fn trash(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    let dev = fs::symlink_metadata(&path)?.dev();
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let home = crate::util::user_data().join("Trash");
    if device(&home) == Some(dev) {
        match into(&home, &path, &path) {
            // One disk, mounted twice.
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {}
            r => return r,
        }
    }
    // The path is kept relative to the disk: it may be mounted elsewhere later.
    let top = crate::drives::root_of(parent).ok_or(io::ErrorKind::NotFound)?;
    let rel = path.strip_prefix(&top).map_err(io::Error::other)?;
    into(&disk_trash(&top), &path, rel)
}

fn into(dir: &Path, path: &Path, shown: &Path) -> io::Result<()> {
    let (files, info) = (dir.join("files"), dir.join("info"));
    for d in [&files, &info] {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?.to_string_lossy().into_owned();
    let date = sc_base::time::Local::now().format("%Y-%m-%dT%H:%M:%S");
    for i in 1.. {
        let as_name = if i == 1 { name.clone() } else { format!("{name}.{i}") };
        let note = info.join(format!("{as_name}.trashinfo"));
        // The note claims the name: whoever makes it owns the place in files/.
        let mut f = match fs::OpenOptions::new().write(true).create_new(true).open(&note) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            f => f?,
        };
        let moved = write!(f, "[Trash Info]\nPath={}\nDeletionDate={date}\n", crate::util::percent(shown)).and_then(|()| crate::copy::rename_new(path, &files.join(&as_name)));
        match moved {
            Ok(()) => return Ok(()),
            Err(e) => {
                let _ = fs::remove_file(&note);
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_names_stay_apart() {
        let d = std::env::temp_dir().join(format!("sc_trash_{}", std::process::id()));
        let (bin, f) = (d.join("bin"), d.join("a b%.txt"));
        fs::create_dir_all(&d).unwrap();
        for text in ["one", "two"] {
            fs::write(&f, text).unwrap();
            into(&bin, &f, &f).unwrap();
            assert!(!f.exists());
        }
        assert_eq!(fs::read_to_string(bin.join("files/a b%.txt")).unwrap(), "one");
        assert_eq!(fs::read_to_string(bin.join("files/a b%.txt.2")).unwrap(), "two");
        let note = fs::read_to_string(bin.join("info/a b%.txt.2.trashinfo")).unwrap();
        assert!(note.starts_with("[Trash Info]\nPath=/") && note.contains("a%20b%25.txt\nDeletionDate=2"), "{note}");
        fs::remove_dir_all(&d).unwrap();
    }
}
