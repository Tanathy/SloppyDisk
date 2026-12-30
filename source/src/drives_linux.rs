//! Mount points: the root, the home folder, then disks, sticks and shares by name.

use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A line of /proc/self/mountinfo.
#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    /// What of the file system is mounted: "/", a subvolume, or a bound folder.
    pub part: PathBuf,
    pub at: PathBuf,
    /// "8:1"; made up by the kernel for file systems without one device.
    pub dev: String,
    pub fs: String,
    /// "/dev/sda1", "//nas/media", "nas:/media".
    pub source: String,
}

impl Mount {
    pub fn network(&self) -> bool {
        matches!(self.fs.as_str(), "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "ceph" | "glusterfs" | "davfs" | "fuse.davfs2" | "fuse.sshfs" | "fuse.rclone" | "fuse.s3fs" | "fuse.glusterfs")
    }
}

/// Spaces and the like are written as "\040".
fn unescape(s: &str) -> PathBuf {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        let code = (b[i] == b'\\').then(|| s.get(i + 1..i + 4)).flatten().and_then(|o| u8::from_str_radix(o, 8).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 4 } else { 1 };
    }
    std::ffi::OsString::from_vec(out).into()
}

fn parse(text: &str) -> Vec<Mount> {
    let line = |l: &str| {
        // "36 35 98:0 /part /at rw,noatime shared:1 - ext4 /dev/sda1 rw"
        let (a, b) = l.split_once(" - ")?;
        let (a, b): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), b.split(' ').collect());
        Some(Mount { part: unescape(a.get(3)?), at: unescape(a.get(4)?), dev: a.get(2)?.to_string(), fs: b.first()?.to_string(), source: unescape(b.get(1)?).to_string_lossy().into_owned() })
    };
    text.lines().filter_map(line).collect()
}

static MOUNTS: Mutex<Option<Vec<Mount>>> = Mutex::new(None);

fn read() -> Vec<Mount> {
    let v = parse(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default());
    *MOUNTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(v.clone());
    v
}

/// The mounts as last read: called for every drawn drive.
pub fn mounts() -> Vec<Mount> {
    let known = MOUNTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    known.unwrap_or_else(read)
}

/// The mount a path is on: the longest one, the last of those over each other.
pub fn mount_of(p: &Path) -> Option<Mount> {
    mounts().into_iter().filter(|m| p.starts_with(&m.at)).max_by_key(|m| m.at.components().count())
}

/// Worth a button: a disk or a share, not a part of the system.
fn shown(m: &Mount) -> bool {
    const SYSTEM: [&str; 9] = ["/boot", "/efi", "/snap", "/var", "/usr", "/etc", "/nix", "/sysroot", "/init"];
    // A folder of a mounted disk bound to another place; btrfs mounts its subvolumes this way.
    let bound = m.part != Path::new("/") && m.fs != "btrfs";
    let disk = m.source.starts_with("/dev/") && !m.source.starts_with("/dev/loop") || m.fs == "fuseblk";
    m.at != Path::new("/") && !bound && (disk || m.network()) && !SYSTEM.iter().any(|s| m.at.starts_with(s))
}

fn list(mounts: &[Mount], home: Option<PathBuf>) -> Vec<(String, PathBuf)> {
    let mut v = vec![("/".to_string(), PathBuf::from("/"))];
    v.extend(home.map(|h| ("~".to_string(), h)));
    for m in mounts.iter().filter(|m| shown(m)) {
        if !v.iter().any(|(_, p)| *p == m.at) {
            v.push((m.at.file_name().unwrap_or(m.at.as_os_str()).to_string_lossy().into_owned(), m.at.clone()));
        }
    }
    v
}

pub fn roots() -> Vec<(String, PathBuf)> {
    list(&read(), std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()))
}

/// The drive a path is on: its mount point.
pub fn root_of(p: &Path) -> Option<PathBuf> {
    p.is_absolute().then(|| mount_of(p).map_or_else(|| "/".into(), |m| m.at))
}

/// The drive can be read. May block for long.
pub fn answers(root: &Path) -> bool {
    sc_base::space::of(root).is_ok()
}

/// Without a medium there is no mount.
pub fn no_medium(_: &Path) -> bool {
    false
}

/// Calls `changed` when something is mounted or unmounted, so the drive bar follows
/// without polling.
pub fn watch(changed: fn()) {
    use std::os::fd::AsRawFd;
    std::thread::spawn(move || {
        let Ok(f) = std::fs::File::open("/proc/self/mountinfo") else { return };
        let mut p = sc_base::sys::pollfd { fd: f.as_raw_fd(), events: sc_base::sys::POLLPRI, revents: 0 };
        // SAFETY: one valid pollfd; the kernel reports a change of the table as POLLPRI | POLLERR.
        while unsafe { sc_base::sys::poll(&mut p, 1, -1) } > 0 {
            read();
            changed();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = r"22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
23 22 0:5 / /proc rw - proc proc rw
24 22 8:1 / /boot/efi rw - vfat /dev/sda1 rw
25 22 7:0 / /snap/core/1 ro - squashfs /dev/loop0 ro
26 22 8:17 / /media/ann/My\040stick rw - vfat /dev/sdb1 rw
27 22 0:44 / /mnt/films rw - cifs //nas/films rw
28 22 8:2 /srv/data /data rw - ext4 /dev/sda2 rw
29 22 0:30 /@home /home rw - btrfs /dev/sdc1 rw
30 22 0:50 / /run rw - tmpfs tmpfs rw";

    #[test]
    fn disks_and_shares_get_a_button() {
        let m = parse(TABLE);
        assert_eq!(m.len(), 9);
        let v = list(&m, Some("/home/ann".into()));
        assert_eq!(v.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["/", "~", "My stick", "films", "home"]);
        assert_eq!(v[2].1, PathBuf::from("/media/ann/My stick"));
    }

    #[test]
    fn a_path_belongs_to_its_mount() {
        assert_eq!(root_of(Path::new("/proc/self")), Some("/proc".into()));
        assert!(root_of(Path::new("/")).is_some());
        assert!(answers(Path::new("/")));
    }
}
