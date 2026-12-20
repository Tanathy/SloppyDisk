//! One cache file for extracted pictures: file icons (exe, ico, lnk) and thumbnails.
//! Looked up first; a miss is extracted on a thread and appended. The key holds the
//! file's size and modification time, so a changed file simply misses.
//!
//! `cache/iconcache.bin` (rebuildable), append-only records:
//! `u16 key_len, key, u16 w, u16 h, u32 data_len, deflated RGBA`. Over the size
//! limit the file starts over: it is a cache, losing it costs only re-extraction.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const LIMIT: u64 = 256 << 20;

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

struct Cache {
    file: PathBuf,
    /// key → (offset of the data, w, h, data length).
    index: HashMap<String, (u64, u16, u16, u32)>,
    end: u64,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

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
    let c = g.get_or_insert_with(|| open(crate::util::cache_file("iconcache.bin")));
    f(c)
}

/// Reads the keys (skipping the data); a damaged tail is cut off.
fn open(file: PathBuf) -> Cache {
    let mut index = HashMap::new();
    let mut end = 0u64;
    if let Ok(f) = File::open(&file) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let mut r = BufReader::new(f);
        loop {
            let mut h = [0u8; 2];
            if r.read_exact(&mut h).is_err() {
                break;
            }
            let mut k = vec![0u8; u16::from_le_bytes(h) as usize];
            let mut rest = [0u8; 8];
            if r.read_exact(&mut k).is_err() || r.read_exact(&mut rest).is_err() {
                break;
            }
            let w = u16::from_le_bytes([rest[0], rest[1]]);
            let hh = u16::from_le_bytes([rest[2], rest[3]]);
            let n = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
            let data_at = end + 2 + k.len() as u64 + 8;
            if data_at + n as u64 > len || r.seek_relative(n as i64).is_err() {
                break;
            }
            index.insert(String::from_utf8_lossy(&k).into_owned(), (data_at, w, hh, n));
            end = data_at + n as u64;
        }
        if end < len {
            if let Ok(f) = OpenOptions::new().write(true).open(&file) {
                let _ = f.set_len(end);
            }
        }
    }
    Cache { file, index, end }
}

pub fn get(kind: Kind, path: &Path) -> Option<Pic> {
    let k = key(kind, path)?;
    let (at, w, h, n) = with(|c| c.index.get(&k).copied())?;
    let mut f = File::open(with(|c| c.file.clone())).ok()?;
    f.seek(SeekFrom::Start(at)).ok()?;
    let mut z = vec![0u8; n as usize];
    f.read_exact(&mut z).ok()?;
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    flate2::read::DeflateDecoder::new(&z[..]).read_to_end(&mut rgba).ok()?;
    (rgba.len() == w as usize * h as usize * 4).then_some(Pic { w: w as usize, h: h as usize, rgba })
}

pub fn put(kind: Kind, path: &Path, pic: &Pic) {
    let Some(k) = key(kind, path) else { return };
    if pic.w > u16::MAX as usize || pic.h > u16::MAX as usize || k.len() > u16::MAX as usize {
        return;
    }
    let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    if z.write_all(&pic.rgba).is_err() {
        return;
    }
    let Ok(z) = z.finish() else { return };
    with(|c| {
        if c.end > LIMIT {
            let _ = std::fs::remove_file(&c.file);
            c.index.clear();
            c.end = 0;
        }
        let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&c.file) else { return };
        let mut rec = Vec::with_capacity(12 + k.len() + z.len());
        rec.extend_from_slice(&(k.len() as u16).to_le_bytes());
        rec.extend_from_slice(k.as_bytes());
        rec.extend_from_slice(&(pic.w as u16).to_le_bytes());
        rec.extend_from_slice(&(pic.h as u16).to_le_bytes());
        rec.extend_from_slice(&(z.len() as u32).to_le_bytes());
        rec.extend_from_slice(&z);
        if f.write_all(&rec).is_ok() {
            let data_at = c.end + 2 + k.len() as u64 + 8;
            c.index.insert(k, (data_at, pic.w as u16, pic.h as u16, z.len() as u32));
            c.end = data_at + z.len() as u64;
        }
    });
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

/// The file's own icon (exe, ico, lnk), as Explorer shows it.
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
    #[test]
    #[ignore]
    fn extracts_notepad() {
        let p = extract_icon(Path::new(r"C:\Windows\System32\notepad.exe")).unwrap();
        assert!(p.w >= 16 && p.rgba.len() == p.w * p.h * 4);
        assert!(p.rgba.chunks(4).any(|c| c[3] == 255));
    }

    #[test]
    fn roundtrip_and_reopen() {
        let dir = std::env::temp_dir().join(format!("sc_iconcache_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("a.png");
        std::fs::write(&src, b"x").unwrap();
        let file = dir.join("cache.bin");
        let pic = Pic { w: 2, h: 1, rgba: vec![1, 2, 3, 4, 5, 6, 7, 8] };
        // Drive a private cache instead of the global one.
        let mut c = open(file.clone());
        let k = key(Kind::Thumb, &src).unwrap();
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&pic.rgba).unwrap();
        let z = z.finish().unwrap();
        let mut rec = Vec::new();
        rec.extend_from_slice(&(k.len() as u16).to_le_bytes());
        rec.extend_from_slice(k.as_bytes());
        rec.extend_from_slice(&2u16.to_le_bytes());
        rec.extend_from_slice(&1u16.to_le_bytes());
        rec.extend_from_slice(&(z.len() as u32).to_le_bytes());
        rec.extend_from_slice(&z);
        std::fs::write(&file, [&rec[..], &[9, 9, 9]].concat()).unwrap();
        c = open(c.file);
        assert_eq!(c.index.len(), 1);
        // The damaged tail was cut.
        assert_eq!(std::fs::metadata(&file).unwrap().len(), rec.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
