//! What Linux says of a file: its mode, its owner, where it was downloaded from. And the
//! formats Windows' property system reads there.

use crate::{be16, be32, head, vorbis, Fields, R};
use sc_api::Field;
use sc_base::sys;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub const DESCRIPTION: &str = "md_desc_linux";

/// Signatures of Windows programs are checked by Windows alone.
pub fn has(key: &str) -> bool {
    !["md_sig", "md_signer", "md_issuer", "md_signed", "md_sig_hash"].contains(&key)
}

pub fn fields() -> Vec<Field> {
    Vec::new()
}

/// Cloud drives are mounts here: nothing tells.
pub fn in_cloud(_: &Path) -> bool {
    false
}

pub fn access(file: &Path, wants: &dyn Fn(&str) -> bool, f: &mut Fields) {
    let Ok(path) = CString::new(file.as_os_str().as_bytes()) else { return };
    if wants("md_source") {
        // Written by browsers and download tools.
        f.put("md_source", attr(&path, c"user.xdg.origin.url").or_else(|| attr(&path, c"user.xdg.referrer.url")).unwrap_or_default());
    }
    if wants("md_rights") {
        // SAFETY: a NUL-terminated path.
        let may = |m| unsafe { sys::access(path.as_ptr(), m) } == 0;
        f.put("md_rights", [(sys::R_OK, 'r'), (sys::W_OK, 'w'), (sys::X_OK, 'x')].map(|(m, c)| if may(m) { c } else { '-' }).iter().collect::<String>());
    }
    if wants("md_acl") {
        if let Ok(m) = std::fs::metadata(file) {
            // "+": rights of others beside the three, as `ls` marks them.
            let more = if attr(&path, c"system.posix_acl_access").is_some() { "+" } else { "" };
            f.put("md_acl", format!("{}{more} {} {}", mode(m.mode()), name(m.uid(), false), name(m.gid(), true)));
        }
    }
}

fn mode(m: u32) -> String {
    let mut s: Vec<char> = (0..9).map(|i| if m & (0o400 >> i) != 0 { ['r', 'w', 'x'][i % 3] } else { '-' }).collect();
    // Set-user, set-group and sticky take the place of an x.
    for (bit, at, c) in [(0o4000, 2, 's'), (0o2000, 5, 's'), (0o1000, 8, 't')] {
        if m & bit != 0 {
            s[at] = if s[at] == 'x' { c } else { c.to_ascii_uppercase() };
        }
    }
    s.into_iter().collect()
}

fn attr(path: &CStr, name: &CStr) -> Option<String> {
    let mut b = vec![0u8; 4096];
    // SAFETY: writes at most the buffer's length.
    let n = unsafe { sys::getxattr(path.as_ptr(), name.as_ptr(), b.as_mut_ptr().cast(), b.len()) };
    b.truncate(usize::try_from(n).ok()?);
    Some(String::from_utf8_lossy(&b).into_owned())
}

/// The name of a user or a group; the number where nobody knows it.
fn name(id: u32, group: bool) -> String {
    // Asked once per id: the lookup may go to a directory server.
    thread_local!(static KNOWN: RefCell<HashMap<(u32, bool), String>> = RefCell::default());
    if let Some(n) = KNOWN.with(|k| k.borrow().get(&(id, group)).cloned()) {
        return n;
    }
    let mut buf = vec![0u8; 16 * 1024];
    let (p, len) = (buf.as_mut_ptr().cast(), buf.len());
    // SAFETY: the records point into `buf`, which outlives them; read only when found.
    let found = unsafe {
        if group {
            let (mut r, mut out) = (sys::group::zeroed(), std::ptr::null_mut());
            sys::getgrgid_r(id, &mut r, p, len, &mut out);
            (!out.is_null()).then(|| CStr::from_ptr(r.gr_name).to_string_lossy().into_owned())
        } else {
            let (mut r, mut out) = (sys::passwd::zeroed(), std::ptr::null_mut());
            sys::getpwuid_r(id, &mut r, p, len, &mut out);
            (!out.is_null()).then(|| CStr::from_ptr(r.pw_name).to_string_lossy().into_owned())
        }
    };
    let n = found.unwrap_or_else(|| id.to_string());
    KNOWN.with(|k| k.borrow_mut().insert((id, group), n.clone()));
    n
}

/// Programs: they have no extension of their own, the file's first bytes tell.
pub fn values(file: &Path, ext: &str, want: &[String], f: &mut Fields) {
    let named = file.file_name().is_some_and(|n| n.to_string_lossy().contains(".so."));
    if (want.is_empty() || want.iter().any(|w| w == "md_arch")) && (named || ["", "so", "ko", "o", "bin", "run", "appimage"].contains(&ext)) {
        let mut b = [0u8; 20];
        // Never a pipe or a device: opening one may wait forever.
        if std::fs::metadata(file).is_ok_and(|m| m.is_file()) && File::open(file).and_then(|mut h| h.read_exact(&mut b)).is_ok() {
            f.put("md_arch", elf(&b));
        }
    }
}

fn elf(b: &[u8; 20]) -> &'static str {
    if &b[..4] != b"\x7fELF" {
        return "";
    }
    // Byte 5: 2 = big-endian; e_machine is at 18.
    let m = [b[18], b[19]];
    match if b[5] == 2 { u16::from_be_bytes(m) } else { u16::from_le_bytes(m) } {
        3 => "x86",
        62 => "x64",
        40 => "ARM",
        183 => "ARM64",
        243 => "RISC-V",
        _ => "",
    }
}

pub fn content(ext: &str, h: &mut File, f: &mut Fields) -> R<()> {
    match ext {
        "gif" | "bmp" | "webp" => {
            if let Some((w, hh)) = size(&head(h, 32)?) {
                f.size(w, hh);
            }
        }
        "ogg" | "oga" | "opus" | "ogv" => ogg(&head(h, 1 << 20)?, f),
        "m4a" | "m4b" | "mp4" | "m4v" | "mov" => mp4(h, f)?,
        _ => {}
    }
    Ok(())
}

fn size(b: &[u8]) -> Option<(u32, u32)> {
    let le = |i: usize, n: usize| Some(b.get(i..i + n)?.iter().rev().fold(0u32, |a, &c| a << 8 | c as u32));
    if b.starts_with(b"GIF8") {
        return Some((le(6, 2)?, le(8, 2)?));
    }
    if b.starts_with(b"BM") {
        // A negative height: rows from the top.
        return Some((le(18, 4)?, (le(22, 4)? as i32).unsigned_abs()));
    }
    if !b.starts_with(b"RIFF") || b.get(8..12)? != b"WEBP" {
        return None;
    }
    match b.get(12..16)? {
        b"VP8X" => Some((le(24, 3)? + 1, le(27, 3)? + 1)),
        b"VP8L" => le(21, 4).map(|v| ((v & 0x3FFF) + 1, (v >> 14 & 0x3FFF) + 1)),
        b"VP8 " => Some((le(26, 2)? & 0x3FFF, le(28, 2)? & 0x3FFF)),
        _ => None,
    }
}

/// The pages' contents joined, then the comment packet in them.
fn ogg(b: &[u8], f: &mut Fields) {
    let (mut data, mut i) = (Vec::new(), 0);
    while b.get(i..i + 4) == Some(b"OggS") {
        let Some(&n) = b.get(i + 26) else { break };
        let Some(sizes) = b.get(i + 27..i + 27 + n as usize) else { break };
        let (from, len) = (i + 27 + n as usize, sizes.iter().map(|&s| s as usize).sum::<usize>());
        data.extend(&b[from..(from + len).min(b.len())]);
        i = from + len;
    }
    for mark in [&b"\x03vorbis"[..], b"OpusTags"] {
        if let Some(at) = data.windows(mark.len()).position(|w| w == mark) {
            vorbis(&data[at + mark.len()..], f);
        }
    }
}

/// moov/udta/meta/ilst holds the tags; the sound and picture data are jumped over.
fn mp4(h: &mut File, f: &mut Fields) -> R<()> {
    let end = h.seek(SeekFrom::End(0))?;
    let mut at = 0;
    while at + 8 <= end {
        h.seek(SeekFrom::Start(at))?;
        let mut hd = [0u8; 16];
        h.read_exact(&mut hd[..8])?;
        let mut len = be32(&hd, 0).unwrap_or(0) as u64;
        if len == 1 {
            h.read_exact(&mut hd[8..])?;
            len = u64::from_be_bytes([hd[8], hd[9], hd[10], hd[11], hd[12], hd[13], hd[14], hd[15]]);
        }
        if &hd[4..8] == b"moov" {
            h.seek(SeekFrom::Start(at + 8))?;
            let b = head(h, len.saturating_sub(8).min(64 << 20))?;
            // meta is a "full" box: 4 bytes before its children.
            let tags = inside(&b, b"udta").and_then(|b| inside(b, b"meta")).and_then(|b| inside(b.get(4..)?, b"ilst"));
            for (kind, b) in boxes(tags.unwrap_or(&[])) {
                let field = match kind {
                    b"\xa9nam" => "md_title",
                    b"\xa9ART" => "md_artist",
                    b"\xa9alb" => "md_album",
                    b"\xa9day" => "md_year",
                    b"\xa9gen" => "md_genre",
                    b"\xa9cmt" => "md_comment",
                    b"trkn" => "md_track",
                    _ => continue,
                };
                // Type and locale, then the value.
                let Some(v) = inside(b, b"data").and_then(|d| d.get(8..)) else { continue };
                if kind == b"trkn" {
                    f.put(field, be16(v, 2).filter(|n| *n > 0).map(|n| n.to_string()).unwrap_or_default());
                } else {
                    f.put(field, String::from_utf8_lossy(v));
                }
            }
            return Ok(());
        }
        if len < 8 {
            break;
        }
        at = at.saturating_add(len);
    }
    Ok(())
}

fn boxes(mut b: &[u8]) -> impl Iterator<Item = (&[u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let len = be32(b, 0).filter(|l| *l >= 8 && *l <= b.len())?;
        let (this, rest) = b.split_at(len);
        b = rest;
        Some((this[4..8].try_into().ok()?, &this[8..]))
    })
}

fn inside<'a>(b: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(b).find(|x| x.0 == kind).map(|x| x.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{get, test_host};
    use crate::Metadata;
    use sc_api::Plugin;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn rights_and_programs() {
        test_host();
        assert_eq!((mode(0o644), mode(0o4755), mode(0o1776)), ("rw-r--r--".into(), "rwsr-xr-x".into(), "rwxrwxrwT".into()));
        let file = std::env::temp_dir().join(format!("sc_md_{}", std::process::id()));
        std::fs::write(&file, "text").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        let read = |p: &Path, want: &[&str]| Fields(Metadata.metadata(p, &want.iter().map(|w| w.to_string()).collect::<Vec<_>>()));
        let f = read(&file, &["md_rights", "md_acl", "md_arch"]);
        assert!(get(&f, "md_rights").starts_with("rw") && get(&f, "md_acl").starts_with("rw-r----- "), "{:?}", f.0);
        assert_eq!(get(&f, "md_acl").split(' ').count(), 3);
        assert_eq!(f.0.len(), 2);
        std::fs::remove_file(&file).unwrap();
        let own = std::env::current_exe().unwrap();
        assert_eq!(get(&read(&own, &["md_arch"]), "md_arch").replace("ARM64", "aarch64").replace("x64", "x86_64"), if own.extension().is_some() { "" } else { std::env::consts::ARCH });
    }

    #[test]
    fn owners_have_names() {
        assert_eq!([name(0, false), name(0, true)], ["root", "root"]);
        assert_eq!([name(4_000_000_123, false), name(4_000_000_123, true)], ["4000000123", "4000000123"]);
    }

    #[test]
    fn where_a_download_came_from() {
        test_host();
        let file = std::env::temp_dir().join(format!("sc_md_src_{}", std::process::id()));
        std::fs::write(&file, "text").unwrap();
        let (p, url) = (CString::new(file.as_os_str().as_bytes()).unwrap(), b"https://example.com/a.txt");
        // SAFETY: live, sized arguments.
        let set = unsafe { sys::setxattr(p.as_ptr(), c"user.xdg.origin.url".as_ptr(), url.as_ptr().cast(), url.len(), 0) } == 0;
        let f = Fields(Metadata.metadata(&file, &["md_source".to_string()]));
        std::fs::remove_file(&file).unwrap();
        // Not every file system keeps attributes.
        assert_eq!(get(&f, "md_source"), if set { "https://example.com/a.txt" } else { "" });
    }

    #[test]
    fn sizes_and_tags() {
        assert_eq!(size(b"GIF89a\x07\0\x09\0"), Some((7, 9)));
        assert_eq!(size(b"RIFF....WEBPVP8X\x0a\0\0\0\0\0\0\0\x06\0\0\x08\0\0"), Some((7, 9)));
        assert_eq!(size(b"RIFF....WEBP"), None);

        let c = b"ARTIST=Duo";
        let tags = [&b"OpusTags"[..], &0u32.to_le_bytes(), &1u32.to_le_bytes(), &(c.len() as u32).to_le_bytes(), c].concat();
        let page = |d: &[u8]| [&b"OggS"[..], &[0; 22], &[1, d.len() as u8], d].concat();
        let mut f = Fields::default();
        ogg(&[page(b"OpusHead"), page(&tags)].concat(), &mut f);
        assert_eq!(get(&f, "md_artist"), "Duo");

        let bx = |k: &[u8], d: &[u8]| [&(d.len() as u32 + 8).to_be_bytes()[..], k, d].concat();
        let data = |d: &[u8]| bx(b"data", &[&[0u8; 8][..], d].concat());
        let ilst = bx(b"ilst", &[bx(b"\xa9nam", &data(b"Song")), bx(b"trkn", &data(&[0, 0, 0, 3, 0, 9]))].concat());
        let moov = bx(b"moov", &bx(b"udta", &bx(b"meta", &[&[0u8; 4][..], &ilst].concat())));
        let file = std::env::temp_dir().join(format!("sc_md_{}.m4a", std::process::id()));
        std::fs::write(&file, [bx(b"ftyp", b"M4A "), bx(b"mdat", &[0; 99]), moov].concat()).unwrap();
        let mut f = Fields::default();
        mp4(&mut File::open(&file).unwrap(), &mut f).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!((get(&f, "md_title"), get(&f, "md_track")), ("Song", "3"));
    }
}
