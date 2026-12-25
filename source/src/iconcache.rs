//! One cache file for extracted pictures: file icons (exe, ico, lnk) and thumbnails.
//! Looked up first; a miss is extracted on a thread and appended. The key holds the
//! file's size and modification time, so a changed file simply misses.
//!
//! `cache/iconcache.bin` (rebuildable): `MAGIC`, then records of
//! `u32 day of the last use, u16 key_len, key, u16 w, u16 h, u32 data_len, deflated RGBA`.
//! What was not used for `KEEP_DAYS` is dropped when the file is opened. Over the size
//! limit the file starts over: it is a cache, losing it costs only re-extraction.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAGIC: &[u8; 8] = b"SDICONS2";
const LIMIT: u64 = 256 << 20;
const KEEP_DAYS: u32 = 30;

#[derive(Clone, Copy)]
pub enum Kind {
    Icon,
    Thumb,
}

/// RGBA picture.
pub struct Pic {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

/// A record in the file, `at` its first byte.
#[derive(Clone, Copy)]
struct Rec {
    at: u64,
    day: u32,
    w: u16,
    h: u16,
    len: u32,
}

impl Rec {
    /// Everything before the data.
    fn head(&self, key: &str) -> Vec<u8> {
        let mut b = Vec::with_capacity(14 + key.len() + self.len as usize);
        b.extend_from_slice(&self.day.to_le_bytes());
        b.extend_from_slice(&(key.len() as u16).to_le_bytes());
        b.extend_from_slice(key.as_bytes());
        b.extend_from_slice(&self.w.to_le_bytes());
        b.extend_from_slice(&self.h.to_le_bytes());
        b.extend_from_slice(&self.len.to_le_bytes());
        b
    }
    fn size(&self, key: &str) -> u64 {
        14 + key.len() as u64 + self.len as u64
    }
}

struct Cache {
    file: PathBuf,
    index: HashMap<String, Rec>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// Days since 1970.
fn today() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| (d.as_secs() / 86400) as u32)
}

fn key(kind: Kind, path: &Path) -> Option<String> {
    let md = std::fs::metadata(path).ok()?;
    let t = md.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let k = match kind {
        Kind::Icon => 'i',
        Kind::Thumb => 't',
    };
    // Windows paths are case-insensitive: one entry per file.
    let p = path.to_string_lossy();
    let p = p.to_lowercase();
    Some(format!("{k}|{}|{t}|{p}", md.len()))
}

fn with<T>(f: impl FnOnce(&mut Cache) -> T) -> T {
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.get_or_insert_with(|| Cache::open(crate::util::cache_file("iconcache.bin"), today()));
    f(c)
}

/// The records of a file and where the last whole one ends; None: not one of ours.
fn scan(file: &Path) -> Option<(HashMap<String, Rec>, u64)> {
    let mut r = BufReader::new(File::open(file).ok()?);
    let len = r.get_ref().metadata().ok()?.len();
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic).ok().filter(|_| &magic == MAGIC)?;
    let (mut index, mut at) = (HashMap::new(), MAGIC.len() as u64);
    let mut next = |at: u64| -> Option<(String, Rec)> {
        let (mut a, mut b) = ([0u8; 6], [0u8; 8]);
        r.read_exact(&mut a).ok()?;
        let mut k = vec![0u8; u16::from_le_bytes([a[4], a[5]]) as usize];
        r.read_exact(&mut k).ok()?;
        r.read_exact(&mut b).ok()?;
        let rec = Rec {
            at,
            day: u32::from_le_bytes([a[0], a[1], a[2], a[3]]),
            w: u16::from_le_bytes([b[0], b[1]]),
            h: u16::from_le_bytes([b[2], b[3]]),
            len: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        };
        let k = String::from_utf8(k).ok()?;
        (at + rec.size(&k) <= len).then_some(())?;
        r.seek_relative(rec.len as i64).ok()?;
        Some((k, rec))
    };
    while let Some((k, rec)) = next(at) {
        at += rec.size(&k);
        index.insert(k, rec);
    }
    Some((index, at))
}

/// Copies the records in `index` to a new file in the old one's place.
fn compact(file: &Path, index: &mut HashMap<String, Rec>) -> std::io::Result<()> {
    let tmp = file.with_extension("tmp");
    let made = (|| {
        let (mut from, mut to) = (File::open(file)?, BufWriter::new(File::create(&tmp)?));
        to.write_all(MAGIC)?;
        let mut live: Vec<(&String, &mut Rec)> = index.iter_mut().collect();
        live.sort_unstable_by_key(|r| r.1.at);
        let (mut at, mut moved) = (MAGIC.len() as u64, Vec::with_capacity(live.len()));
        for (k, r) in &live {
            from.seek(SeekFrom::Start(r.at))?;
            if std::io::copy(&mut (&mut from).take(r.size(k)), &mut to)? != r.size(k) {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            moved.push(at);
            at += r.size(k);
        }
        to.into_inner().map_err(|e| e.into_error())?;
        std::fs::rename(&tmp, file)?;
        live.into_iter().zip(moved).for_each(|((_, r), at)| r.at = at);
        Ok(())
    })();
    if made.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    made
}

impl Cache {
    /// Reads the keys (skipping the data); what is long unused goes, a damaged tail is cut off.
    fn open(file: PathBuf, today: u32) -> Cache {
        let Some((mut index, end)) = scan(&file) else {
            let _ = std::fs::remove_file(&file);
            return Cache { file, index: HashMap::new() };
        };
        index.retain(|_, r| today.saturating_sub(r.day) < KEEP_DAYS);
        let live: u64 = index.iter().map(|(k, r)| r.size(k)).sum();
        if MAGIC.len() as u64 + live < end {
            // Failed (another window reads it): the next start tries again.
            let _ = compact(&file, &mut index);
        } else if let Ok(f) = OpenOptions::new().write(true).open(&file) {
            let _ = f.set_len(end);
        }
        Cache { file, index }
    }

    fn put(&mut self, k: String, pic: &Pic, z: &[u8], today: u32) {
        if std::fs::metadata(&self.file).is_ok_and(|m| m.len() > LIMIT) {
            let _ = std::fs::remove_file(&self.file);
            self.index.clear();
        }
        let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&self.file) else { return };
        // The real end: another window of the app may have added to it.
        let Ok(mut at) = f.seek(SeekFrom::End(0)) else { return };
        let mut b = Vec::new();
        if at == 0 {
            b.extend_from_slice(MAGIC);
            at = MAGIC.len() as u64;
        }
        let rec = Rec { at, day: today, w: pic.w as u16, h: pic.h as u16, len: z.len() as u32 };
        b.extend(rec.head(&k));
        b.extend_from_slice(z);
        if f.write_all(&b).is_ok() {
            self.index.insert(k, rec);
        }
    }
}

/// The picture of a record, which is marked as used today.
fn read(file: &Path, k: &str, rec: Rec, today: u32) -> Option<Pic> {
    let mark = rec.day != today;
    let mut f = OpenOptions::new().read(true).write(mark).open(file).ok()?;
    f.seek(SeekFrom::Start(rec.at)).ok()?;
    let mut b = vec![0u8; rec.size(k) as usize];
    f.read_exact(&mut b).ok()?;
    // Another window may have rewritten the file; the day is not compared, it may have been marked there.
    let head = rec.head(k);
    if b[4..head.len()] != head[4..] {
        return None;
    }
    if mark && f.seek(SeekFrom::Start(rec.at)).is_ok() {
        let _ = f.write_all(&today.to_le_bytes());
    }
    let (w, h) = (rec.w as usize, rec.h as usize);
    let mut rgba = Vec::with_capacity(w * h * 4);
    flate2::read::DeflateDecoder::new(&b[head.len()..]).read_to_end(&mut rgba).ok()?;
    (rgba.len() == w * h * 4).then_some(Pic { w, h, rgba })
}

pub fn get(kind: Kind, path: &Path) -> Option<Pic> {
    let (k, today) = (key(kind, path)?, today());
    let (file, rec) = with(|c| {
        let r = c.index.get_mut(&k)?;
        let old = *r;
        r.day = today;
        Some((c.file.clone(), old))
    })?;
    read(&file, &k, rec, today)
}

fn deflate(rgba: &[u8]) -> Option<Vec<u8>> {
    let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(rgba).ok()?;
    z.finish().ok()
}

pub fn put(kind: Kind, path: &Path, pic: &Pic) {
    let Some(k) = key(kind, path) else { return };
    if pic.w > u16::MAX as usize || pic.h > u16::MAX as usize || k.len() > u16::MAX as usize {
        return;
    }
    let Some(z) = deflate(&pic.rgba) else { return };
    with(|c| c.put(k, pic, &z, today()));
}

/// Cached picture, else `make()` (slow: call on a thread) stored for next time.
pub fn get_or(kind: Kind, path: &Path, make: impl FnOnce() -> Option<Pic>) -> Option<Pic> {
    if let Some(p) = get(kind, path) {
        return Some(p);
    }
    let p = make()?;
    put(kind, path, &p);
    Some(p)
}

/// Files carry no icon of their own here.
#[cfg(not(windows))]
pub fn extract_icon(_path: &Path) -> Option<Pic> {
    None
}

/// The file's own icon (exe, ico, lnk), as Explorer shows it.
#[cfg(windows)]
pub fn extract_icon(path: &Path) -> Option<Pic> {
    use std::os::windows::ffi::OsStrExt;
    #[repr(C)]
    struct FileInfo {
        icon: isize,
        index: i32,
        attrs: u32,
        name: [u16; 260],
        ty: [u16; 80],
    }
    #[repr(C)]
    struct IconInfo {
        is_icon: i32,
        x: u32,
        y: u32,
        mask: isize,
        color: isize,
    }
    #[repr(C)]
    struct BmpHeader {
        size: u32,
        w: i32,
        h: i32,
        planes: u16,
        bits: u16,
        compression: u32,
        rest: [u32; 5],
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHGetFileInfoW(path: *const u16, attrs: u32, info: *mut FileInfo, size: u32, flags: u32) -> usize;
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetIconInfo(icon: isize, info: *mut IconInfo) -> i32;
        fn DestroyIcon(icon: isize) -> i32;
        fn GetDC(hwnd: isize) -> isize;
        fn ReleaseDC(hwnd: isize, dc: isize) -> i32;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn GetDIBits(dc: isize, bmp: isize, start: u32, lines: u32, bits: *mut u8, info: *mut BmpHeader, usage: u32) -> i32;
        fn DeleteObject(o: isize) -> i32;
    }
    const SHGFI_ICON: u32 = 0x100;
    const SHGFI_LARGEICON: u32 = 0;
    let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: plain Win32 calls with owned buffers; every handle obtained is released.
    unsafe {
        let mut fi: FileInfo = std::mem::zeroed();
        if SHGetFileInfoW(w.as_ptr(), 0, &mut fi, std::mem::size_of::<FileInfo>() as u32, SHGFI_ICON | SHGFI_LARGEICON) == 0 || fi.icon == 0 {
            return None;
        }
        let mut ii: IconInfo = std::mem::zeroed();
        let mut out = None;
        if GetIconInfo(fi.icon, &mut ii) != 0 && ii.color != 0 {
            let dc = GetDC(0);
            let mut bh: BmpHeader = std::mem::zeroed();
            bh.size = std::mem::size_of::<BmpHeader>() as u32;
            // First call fills in the size.
            if GetDIBits(dc, ii.color, 0, 0, std::ptr::null_mut(), &mut bh, 0) != 0 && bh.w > 0 && bh.w <= 256 {
                let (pw, ph) = (bh.w as usize, bh.h.unsigned_abs() as usize);
                bh.bits = 32;
                bh.compression = 0;
                bh.h = -(ph as i32);
                let mut px = vec![0u8; pw * ph * 4];
                if GetDIBits(dc, ii.color, 0, ph as u32, px.as_mut_ptr(), &mut bh, 0) != 0 {
                    // BGRA → RGBA; icons without alpha (all zero) are opaque.
                    let has_alpha = px.chunks(4).any(|p| p[3] != 0);
                    for p in px.chunks_mut(4) {
                        p.swap(0, 2);
                        if !has_alpha {
                            p[3] = 255;
                        }
                    }
                    out = Some(Pic { w: pw, h: ph, rgba: px });
                }
            }
            ReleaseDC(0, dc);
        }
        if ii.color != 0 {
            DeleteObject(ii.color);
        }
        if ii.mask != 0 {
            DeleteObject(ii.mask);
        }
        DestroyIcon(fi.icon);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real extraction; run by hand with --ignored.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn extracts_notepad() {
        let p = extract_icon(Path::new(r"C:\Windows\System32\notepad.exe")).unwrap();
        assert!(p.w >= 16 && p.rgba.len() == p.w * p.h * 4);
        assert!(p.rgba.chunks(4).any(|c| c[3] == 255));
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_iconcache_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    /// A picture that tells which one it is, too varied to pack away.
    fn pic(n: u8) -> Pic {
        Pic { w: 8, h: 4, rgba: (0..128u8).map(|i| i.wrapping_mul(37) ^ n).collect() }
    }
    fn put(c: &mut Cache, k: &str, n: u8, day: u32) {
        let p = pic(n);
        c.put(k.into(), &p, &deflate(&p.rgba).unwrap(), day);
    }
    fn seen(c: &Cache, k: &str, day: u32) -> Option<u8> {
        read(&c.file, k, *c.index.get(k)?, day).map(|p| p.rgba[0])
    }

    #[test]
    fn unused_pictures_go_after_30_days() {
        let d = dir("days");
        let file = d.join("cache.bin");
        let mut c = Cache::open(file.clone(), 100);
        for (k, n) in [("old", 1), ("used", 2), ("new", 3)] {
            put(&mut c, k, n, if k == "new" { 101 } else { 100 });
        }
        // Looked at later: the 30 days start again.
        assert_eq!(seen(&c, "used", 120), Some(2));
        let full = std::fs::metadata(&file).unwrap().len();
        // The 29th day keeps all, the 30th does not.
        assert_eq!(Cache::open(file.clone(), 129).index.len(), 3);
        assert_eq!(std::fs::metadata(&file).unwrap().len(), full);
        let mut c = Cache::open(file.clone(), 130);
        assert_eq!((seen(&c, "old", 130), seen(&c, "used", 130), seen(&c, "new", 130)), (None, Some(2), Some(3)));
        assert!(std::fs::metadata(&file).unwrap().len() < full && !file.with_extension("tmp").exists());
        // The rewritten file takes new ones and opens again.
        put(&mut c, "next", 4, 131);
        let c = Cache::open(file.clone(), 131);
        assert_eq!((seen(&c, "used", 131), seen(&c, "new", 131), seen(&c, "next", 131)), (Some(2), Some(3), Some(4)));
        // All of them unused.
        assert!(Cache::open(file.clone(), 200).index.is_empty());
        assert_eq!(std::fs::metadata(&file).unwrap().len(), MAGIC.len() as u64);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn damaged_and_foreign_files() {
        let d = dir("damaged");
        let file = d.join("cache.bin");
        let mut c = Cache::open(file.clone(), 100);
        put(&mut c, "a", 1, 100);
        let len = std::fs::metadata(&file).unwrap().len();
        OpenOptions::new().append(true).open(&file).unwrap().write_all(&[9, 9, 9]).unwrap();
        let c = Cache::open(file.clone(), 100);
        assert_eq!((seen(&c, "a", 100), std::fs::metadata(&file).unwrap().len()), (Some(1), len), "the tail is cut");
        // A file of the version before starts over.
        std::fs::write(&file, b"\x05\0i|1|2rest").unwrap();
        let mut c = Cache::open(file.clone(), 100);
        assert!(c.index.is_empty());
        put(&mut c, "b", 2, 100);
        assert_eq!(seen(&Cache::open(file, 100), "b", 100), Some(2));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Two windows of the app on one file: never another file's picture.
    #[test]
    fn two_windows() {
        let d = dir("two");
        let file = d.join("cache.bin");
        let mut a = Cache::open(file.clone(), 100);
        put(&mut a, "a", 1, 100);
        put(&mut a, "b", 2, 120);
        let mut b = Cache::open(file.clone(), 120);
        put(&mut a, "c", 3, 120);
        put(&mut b, "d", 4, 120);
        assert_eq!((seen(&a, "c", 120), seen(&b, "d", 120), seen(&b, "b", 120)), (Some(3), Some(4), Some(2)));
        // A third one drops "a" and moves the rest.
        let c = Cache::open(file, 130);
        assert_eq!((seen(&c, "b", 130), seen(&c, "c", 130), seen(&c, "d", 130)), (Some(2), Some(3), Some(4)));
        assert_eq!((seen(&a, "a", 130), seen(&a, "b", 130)), (None, None));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
