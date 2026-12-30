//! Volumes from the mount table, their disks from /sys.

use super::{Kind, Volume};
use crate::drives::Mount;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

fn text(p: &Path) -> String {
    std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// The disks under a block device ("8:1"): a partition's disk, all the disks of a
/// RAID, LVM or encrypted volume.
fn disks(dev: &str) -> Vec<PathBuf> {
    let Ok(at) = std::fs::canonicalize(format!("/sys/dev/block/{dev}")) else { return Vec::new() };
    let mut out = Vec::new();
    under(&at, &mut out);
    out.sort();
    out.dedup();
    out
}

fn under(at: &Path, out: &mut Vec<PathBuf>) {
    let slaves: Vec<PathBuf> = std::fs::read_dir(at.join("slaves")).map(|rd| rd.flatten().filter_map(|e| std::fs::canonicalize(e.path()).ok()).collect()).unwrap_or_default();
    if !slaves.is_empty() {
        slaves.iter().for_each(|s| under(s, out));
    } else if at.join("partition").exists() {
        out.extend(at.parent().map(Path::to_path_buf));
    } else {
        out.push(at.to_path_buf());
    }
}

fn name(disk: &Path) -> String {
    disk.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// (kind, vendor and model) of a disk's folder in /sys.
fn describe(disk: &Path, fs: &str) -> (Kind, String) {
    let id = name(disk);
    let product = format!("{} {}", text(&disk.join("device/vendor")), text(&disk.join("device/model"))).trim().to_string();
    let is = |p: &str| id.starts_with(p);
    // The numbers `classify` knows are those of Windows.
    let drive = if is("sr") { 5 } else if is("ram") || is("zram") { 6 } else { 3 };
    let bus = if is("nvme") {
        17
    } else if is("mmcblk") {
        12
    } else if is("vd") || is("xvd") || is("loop") || is("nbd") || product.to_uppercase().contains("VIRTUAL") {
        15
    } else if disk.components().any(|c| c.as_os_str().to_string_lossy().starts_with("usb")) {
        7
    } else {
        0
    };
    let seek = match text(&disk.join("queue/rotational")).as_str() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    };
    (super::classify(drive, bus, 0, text(&disk.join("removable")) == "1", seek, &product, None, fs), product)
}

pub fn of(real: &Path) -> Option<Volume> {
    let m = crate::drives::mount_of(real)?;
    let Mount { at: root, dev, fs, source, .. } = m.clone();
    if m.network() {
        return Some(Volume { root, id: source.clone(), disks: Vec::new(), kind: Kind::Network, fs, name: source });
    }
    // btrfs and the like have a made-up number: the device they were mounted from has the real one.
    let dev = std::fs::metadata(&source).ok().filter(|_| source.starts_with("/dev/")).map(|d| d.rdev()).filter(|d| *d != 0).map_or(dev, |d| { let (major, minor) = sc_base::sys::device(d); format!("{major}:{minor}") });
    let under = disks(&dev);
    let (kind, product) = match under.first() {
        Some(d) => describe(d, &fs),
        None if fs == "tmpfs" || fs == "ramfs" => (Kind::Ram, String::new()),
        None => (Kind::Virtual, String::new()),
    };
    Some(Volume { root, id: dev, disks: under.iter().map(|d| name(d)).collect(), kind, fs, name: if under.len() > 1 { String::new() } else { product } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_and_memory() {
        let v = of(Path::new("/")).unwrap();
        assert!(!v.id.is_empty() && !v.fs.is_empty());
        if crate::drives::mounts().iter().any(|m| m.at == Path::new("/dev/shm") && m.fs == "tmpfs") {
            assert_eq!(of(Path::new("/dev/shm")).unwrap().kind, Kind::Ram);
        }
    }
}
