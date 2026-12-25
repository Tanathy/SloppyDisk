//! What the cache asks of Linux.

use super::FileId;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// What programs can get without swapping.
pub fn free_memory() -> u64 {
    let text = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kb = text.lines().find_map(|l| l.strip_prefix("MemAvailable:")).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok());
    kb.unwrap_or(0) * 1024
}

pub fn file_id(f: &fs::File) -> Option<FileId> {
    let md = f.metadata().ok()?;
    let mut id = [0; 16];
    id[..8].copy_from_slice(&md.ino().to_le_bytes());
    Some(FileId { volume: md.dev(), id })
}

/// The file's id and the time of its last change of any kind.
pub fn mark(f: &fs::File) -> Option<(FileId, i64)> {
    let md = f.metadata().ok()?;
    Some((file_id(f)?, md.ctime() * 1_000_000_000 + md.ctime_nsec()))
}

pub fn mark_of(path: &Path) -> Option<(FileId, i64)> {
    mark(&fs::File::open(path).ok()?)
}

/// Not a plain file, or more than its bytes would be lost: attributes of the user.
pub fn special(path: &Path, md: &fs::Metadata) -> bool {
    !md.is_file() || crate::copy::attributes(path).iter().any(|n| n.to_bytes().starts_with(b"user."))
}

pub fn hold(path: &Path) -> Option<fs::File> {
    fs::File::open(path).ok()
}
