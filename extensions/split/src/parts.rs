//! Parts `name.001`, `name.002`… and the `name.crc` beside them, which holds the name,
//! the size and the CRC-32 of the whole.

use sc_api::{tr, trf, JobProgress};
use sc_base::crc::Crc;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const BLOCK: usize = 1 << 20;

/// What the .crc file tells; any of it may be missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Told {
    pub name: Option<String>,
    pub size: Option<u64>,
    pub crc: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct Set {
    pub parts: Vec<PathBuf>,
    pub size: u64,
    /// Of the whole file.
    pub name: String,
    pub told: Told,
}

pub fn part(base: &Path, n: u64) -> PathBuf {
    PathBuf::from(format!("{}.{n:03}", base.display()))
}

fn number(p: &Path) -> Option<(PathBuf, u64)> {
    let ext = p.extension()?.to_str().filter(|e| e.len() >= 3 && e.bytes().all(|b| b.is_ascii_digit()))?;
    Some((p.with_extension(""), ext.parse().ok()?))
}

fn read_told(text: &str) -> Told {
    let mut t = Told::default();
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        let v = v.trim();
        match k.trim().to_lowercase().as_str() {
            // Only a name: a path would lead out of the chosen folder.
            "filename" => t.name = Path::new(&v.replace('\\', "/")).file_name().map(|n| n.to_string_lossy().into_owned()),
            "size" => t.size = v.parse().ok(),
            "crc32" => t.crc = u32::from_str_radix(v, 16).ok(),
            _ => {}
        }
    }
    t
}

/// The parts `file` belongs to: any of them, or their .crc.
pub fn find(file: &Path) -> Option<Set> {
    let base = match number(file) {
        Some((base, _)) => base,
        None if file.extension()?.eq_ignore_ascii_case("crc") => file.with_extension(""),
        None => return None,
    };
    let parts: Vec<PathBuf> = (1..).map(|n| part(&base, n)).take_while(|p| p.is_file()).collect();
    if parts.is_empty() {
        return None;
    }
    let crc = ["crc", "CRC"].map(|e| PathBuf::from(format!("{}.{e}", base.display())));
    let told = crc.iter().find_map(|p| fs::read(p).ok()).and_then(|b| Some(sc_base::encoding::detect(&b)?.read(&b))).map(|t| read_told(&t)).unwrap_or_default();
    let size = parts.iter().filter_map(|p| fs::metadata(p).ok()).map(|m| m.len()).sum();
    let name = told.name.clone().unwrap_or_else(|| base.file_name().unwrap_or_default().to_string_lossy().into_owned());
    Some(Set { parts, size, name, told })
}

/// "100 MB", "1.44m", "650000000": bytes.
pub fn size(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase().replace(',', ".");
    let at = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let n: f64 = s[..at].parse().ok()?;
    let unit = match s[at..].trim().trim_end_matches("ib").trim_end_matches('b') {
        "" => 1u64,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        "t" => 1 << 40,
        _ => return None,
    };
    let bytes = n * unit as f64;
    (1.0..1e18).contains(&bytes).then_some(bytes as u64)
}

fn stopped(p: &(dyn JobProgress + 'static)) -> io::Result<()> {
    if p.cancelled() { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }
}

fn about(p: &Path, e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::Interrupted { e } else { io::Error::new(e.kind(), format!("{}: {e}", p.display())) }
}

/// Copies up to `most` bytes; how many there were.
fn pour(from: &mut File, to: &mut File, most: u64, crc: &mut Crc, p: &(dyn JobProgress + 'static)) -> io::Result<u64> {
    let (mut b, mut n) = (vec![0; BLOCK], 0);
    while n < most {
        stopped(p)?;
        let k = match from.read(&mut b[..BLOCK.min((most - n) as usize)]) {
            Ok(k) => k,
            // A signal, not the user.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if k == 0 {
            break;
        }
        to.write_all(&b[..k])?;
        crc.update(&b[..k]);
        p.advance(k as u64);
        n += k as u64;
    }
    Ok(n)
}

pub fn split(file: &Path, dir: &Path, each: u64, p: &(dyn JobProgress + 'static)) -> io::Result<()> {
    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let base = dir.join(&name);
    let mut made: Vec<PathBuf> = Vec::new();
    let mut go = || -> io::Result<()> {
        let mut from = File::open(file).map_err(|e| about(file, e))?;
        let len = from.metadata()?.len();
        p.set_total(len.max(1));
        let (mut crc, mut done) = (Crc::new(), 0);
        while done < len || made.is_empty() {
            let to = part(&base, made.len() as u64 + 1);
            p.set_current(&to.display().to_string());
            let mut f = File::create_new(&to).map_err(|e| about(&to, e))?;
            made.push(to.clone());
            let n = pour(&mut from, &mut f, each.min(len - done), &mut crc, p).map_err(|e| about(&to, e))?;
            if n == 0 && len > 0 {
                return Err(about(file, io::ErrorKind::UnexpectedEof.into()));
            }
            done += n;
        }
        let told = PathBuf::from(format!("{}.crc", base.display()));
        let mut f = File::create_new(&told).map_err(|e| about(&told, e))?;
        made.push(told);
        write!(f, "filename={name}\r\nsize={len}\r\ncrc32={:08X}\r\n", crc.value())
    };
    let r = go();
    if r.is_err() {
        // Half a set is of no use.
        made.iter().for_each(|m| drop(fs::remove_file(m)));
    }
    r
}

pub fn combine(set: &Set, to: &Path, p: &(dyn JobProgress + 'static)) -> io::Result<()> {
    if to.exists() {
        return Err(about(to, io::ErrorKind::AlreadyExists.into()));
    }
    p.set_total(set.size.max(1));
    let half = PathBuf::from(format!("{}.sc-part", to.display()));
    let go = || -> io::Result<()> {
        let mut out = File::create(&half).map_err(|e| about(&half, e))?;
        let (mut crc, mut n) = (Crc::new(), 0);
        for s in &set.parts {
            p.set_current(&s.display().to_string());
            n += File::open(s).and_then(|mut f| pour(&mut f, &mut out, u64::MAX, &mut crc, p)).map_err(|e| about(s, e))?;
        }
        if let Some(size) = set.told.size.filter(|s| *s != n) {
            return Err(io::Error::other(trf("sp_incomplete", &[&sc_api::grouped(n), &sc_api::grouped(size)])));
        }
        if set.told.crc.is_some_and(|c| c != crc.value()) {
            return Err(io::Error::other(tr("sp_damaged")));
        }
        out.sync_all()?;
        drop(out);
        fs::rename(&half, to).map_err(|e| about(to, e))
    };
    let r = go();
    if r.is_err() {
        let _ = fs::remove_file(&half);
    }
    r
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Stops once more than `.1` bytes are done.
    pub struct Until(pub AtomicU64, pub u64);
    impl JobProgress for Until {
        fn set_total(&self, _: u64) {}
        fn advance(&self, n: u64) {
            self.0.fetch_add(n, Relaxed);
        }
        fn cancelled(&self) -> bool {
            self.0.load(Relaxed) > self.1
        }
        fn set_current(&self, _: &str) {}
    }

    pub fn go() -> Until {
        Until(AtomicU64::new(0), u64::MAX)
    }

    pub fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_split_{name}_{}", std::process::id()));
        fs::create_dir_all(d.join("to")).unwrap();
        d
    }

    #[test]
    fn sizes() {
        assert_eq!(["1.44 MB", "100m", "5", "2 KiB", "1,5g", "0", "x", "3 q", ""].map(size), [Some(1_509_949), Some(100 << 20), Some(5), Some(2048), Some(3 << 29), None, None, None, None]);
    }

    #[test]
    fn apart_and_together() {
        let d = folder("both");
        let data: Vec<u8> = (0..2_500_000u32).map(|i| (i.wrapping_mul(i) >> 7) as u8).collect();
        let (file, to) = (d.join("film.bin"), d.join("to"));
        fs::write(&file, &data).unwrap();
        for (each, n) in [(1_000_000, 3), (2_500_000, 1), (1_250_000, 2)] {
            split(&file, &to, each, &go()).unwrap();
            assert_eq!(fs::read_dir(&to).unwrap().count(), n + 1);
            let set = find(&to.join("film.bin.001")).unwrap();
            assert_eq!((set.parts.len(), set.size, set.name.as_str()), (n, 2_500_000, "film.bin"));
            assert!(find(&to.join("film.bin.crc")).is_some());
            combine(&set, &to.join("film.bin"), &go()).unwrap();
            assert_eq!(fs::read(to.join("film.bin")).unwrap(), data);
            assert!(combine(&set, &to.join("film.bin"), &go()).is_err(), "it is there already");
            fs::remove_dir_all(&to).unwrap();
            fs::create_dir_all(&to).unwrap();
        }
        // An empty one is a part too.
        fs::write(&file, "").unwrap();
        split(&file, &to, 10, &go()).unwrap();
        combine(&find(&to.join("film.bin.001")).unwrap(), &d.join("empty"), &go()).unwrap();
        assert_eq!(fs::metadata(d.join("empty")).unwrap().len(), 0);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn nothing_half_done_stays() {
        let d = folder("half");
        let (file, to) = (d.join("a"), d.join("to"));
        fs::write(&file, vec![7; 5 << 20]).unwrap();
        assert!(split(&file, &to, 2 << 20, &Until(AtomicU64::new(0), 3 << 20)).is_err());
        assert_eq!(fs::read_dir(&to).unwrap().count(), 0);
        // What was there is not written over, nor taken away.
        fs::write(to.join("a.002"), "mine").unwrap();
        assert!(split(&file, &to, 2 << 20, &go()).is_err());
        assert_eq!(fs::read_dir(&to).unwrap().count(), 1);
        fs::remove_file(to.join("a.002")).unwrap();
        split(&file, &to, 2 << 20, &go()).unwrap();
        fs::write(to.join("a.002"), vec![8; 2 << 20]).unwrap();
        let set = find(&to.join("a.003")).unwrap();
        assert!(combine(&set, &d.join("b"), &go()).is_err());
        fs::remove_file(to.join("a.003")).unwrap();
        assert!(combine(&find(&to.join("a.001")).unwrap(), &d.join("b"), &go()).is_err());
        assert!(!d.join("b").exists() && fs::read_dir(&d).unwrap().count() == 2);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn sets_of_others() {
        assert_eq!(read_told("filename=..\\..\\evil.exe\r\nsize=12\r\ncrc32=0A0b\r\n"), Told { name: Some("evil.exe".into()), size: Some(12), crc: Some(0xa0b) });
        let d = folder("others");
        fs::write(d.join("x.zip.001"), "ab").unwrap();
        fs::write(d.join("x.zip.002"), "c").unwrap();
        let set = find(&d.join("x.zip.002")).unwrap();
        assert_eq!((set.name.as_str(), set.parts.len(), set.told.clone()), ("x.zip", 2, Told::default()));
        combine(&set, &d.join("x.zip"), &go()).unwrap();
        assert_eq!(fs::read(d.join("x.zip")).unwrap(), b"abc");
        assert!(find(&d.join("x.zip")).is_none());
        fs::remove_dir_all(d).unwrap();
    }
}
