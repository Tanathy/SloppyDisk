//! The sums themselves, and the thread that makes them.

use sc_base::crc::Crc;
use sc_crypt::Hash;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    Crc32,
    Md5,
    Sha1,
    #[default]
    Sha256,
    Sha384,
    Sha512,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Crc32, Kind::Md5, Kind::Sha1, Kind::Sha256, Kind::Sha384, Kind::Sha512];

    pub fn name(self) -> &'static str {
        ["CRC-32", "MD5", "SHA-1", "SHA-256", "SHA-384", "SHA-512"][self as usize]
    }

    pub fn ext(self) -> &'static str {
        ["sfv", "md5", "sha1", "sha256", "sha384", "sha512"][self as usize]
    }

    fn system(self) -> Option<sc_crypt::Kind> {
        use sc_crypt::Kind as K;
        [None, Some(K::Md5), Some(K::Sha1), Some(K::Sha256), Some(K::Sha384), Some(K::Sha512)][self as usize]
    }

    /// Hex digits of a sum.
    pub fn digits(self) -> usize {
        self.system().map_or(8, |k| k.size() * 2)
    }
}

/// One file to read, and the sum it should have.
#[derive(Clone, Debug)]
pub struct Item {
    pub path: PathBuf,
    /// As the list names it.
    pub name: String,
    pub kind: Kind,
    pub want: Option<String>,
}

#[derive(Default)]
pub struct Run {
    pub cancel: AtomicBool,
    pub total: AtomicU64,
    pub read: AtomicU64,
    /// The sum of each item in turn, or why there is none.
    pub done: Mutex<Vec<Result<String, String>>>,
    pub finished: AtomicBool,
}

pub fn sum(path: &Path, kind: Kind, r: &Run) -> io::Result<String> {
    enum S {
        Crc(Crc),
        Hash(Hash),
    }
    let mut s = match kind.system() {
        None => S::Crc(Crc::new()),
        Some(k) => S::Hash(Hash::new(k)?),
    };
    let mut f = std::fs::File::open(path)?;
    let mut b = vec![0; 1 << 20];
    loop {
        if r.cancel.load(Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = match f.read(&mut b) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        match &mut s {
            S::Crc(c) => c.update(&b[..n]),
            S::Hash(h) => h.update(&b[..n]),
        }
        r.read.fetch_add(n as u64, Relaxed);
    }
    Ok(match s {
        S::Crc(c) => format!("{:08x}", c.value()),
        S::Hash(h) => h.finish()?.iter().map(|b| format!("{b:02x}")).collect(),
    })
}

pub fn run(items: &[Item], r: &Run) {
    let size = |i: &Item| std::fs::metadata(&i.path).map_or(0, |m| m.len());
    r.total.store(items.iter().map(size).sum(), Relaxed);
    for i in items {
        let before = r.read.load(Relaxed);
        let s = sum(&i.path, i.kind, r).map_err(|e| e.to_string());
        if r.cancel.load(Relaxed) {
            break;
        }
        // One that failed half way counts as read.
        r.read.fetch_max(before + size(i), Relaxed);
        r.done.lock().unwrap_or_else(|e| e.into_inner()).push(s);
    }
    r.finished.store(true, Relaxed);
}

/// Every file in `sources`, folders walked, named from `base` on.
pub fn files(sources: &[PathBuf], base: &Path) -> Vec<(PathBuf, String)> {
    fn add(p: &Path, base: &Path, out: &mut Vec<(PathBuf, String)>) {
        let Ok(md) = std::fs::symlink_metadata(p) else { return };
        if md.is_dir() {
            let mut inside: Vec<PathBuf> = std::fs::read_dir(p).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
            inside.sort();
            inside.iter().for_each(|p| add(p, base, out));
        } else if p.is_file() {
            // '/' is understood everywhere.
            let name = p.strip_prefix(base).unwrap_or(p).to_string_lossy();
            out.push((p.into(), if cfg!(windows) { name.replace('\\', "/") } else { name.into_owned() }));
        }
    }
    let mut out = Vec::new();
    sources.iter().for_each(|s| add(s, base, &mut out));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sums of "123456789", from the standards and the CRC catalogue.
    #[test]
    fn known_sums() {
        let p = std::env::temp_dir().join(format!("sc_sums_{}", std::process::id()));
        std::fs::write(&p, "123456789").unwrap();
        let of = |k| sum(&p, k, &Run::default()).unwrap();
        assert_eq!(of(Kind::Crc32), "cbf43926");
        assert_eq!(of(Kind::Md5), "25f9e794323b453885f5181f1b624d0b");
        assert_eq!(of(Kind::Sha1), "f7c3bc1d808e04732adf679965ccc34ca7ae3441");
        assert_eq!(of(Kind::Sha256), "15e2b0d3c33891ebb0f1ef609ec419420c20e320ce94c65fbc8c3312448eb225");
        for k in Kind::ALL {
            assert_eq!(of(k).len(), k.digits());
        }
        std::fs::remove_file(&p).unwrap();
    }
}
