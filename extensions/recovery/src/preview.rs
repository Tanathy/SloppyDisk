//! A look into a found file before it is saved: a picture, the start of a text,
//! and the first bytes, so a damaged or wrongly carved file shows. A RAW photo
//! shows the JPEG preview its camera put inside, an audio file its cover, an
//! office document its text (the ZIP entry holding it, inflated).

use crate::disk::ReadAt;
use crate::store::{read_data, Data};
use guirust::image::Image;
use std::io;
use std::sync::Arc;

/// Pictures are shrunk to this (pixels); the preview has no room for more.
const MAX_SIDE: usize = 480;
/// At most this much of a picture is read.
const PICTURE_BYTES: u64 = 16 << 20;
const HEAD_BYTES: u64 = 64 << 10;
pub const HEX_BYTES: usize = 512;

pub struct Preview {
    pub img: Option<Arc<Image>>,
    pub text: Option<String>,
    /// The first bytes, for the hex view.
    pub head: Vec<u8>,
    /// Why there is no picture when there should be one.
    pub note: Option<String>,
}

fn ext(name: &str) -> String {
    name.rsplit_once('.').map(|x| x.1.to_ascii_lowercase()).unwrap_or_default()
}

fn is_picture(e: &str) -> bool {
    matches!(e, "jpg" | "jpeg" | "jfif" | "png")
}

/// Files that carry a JPEG or PNG inside: RAW photos (the camera's preview) and
/// audio (the cover).
fn holds_picture(e: &str) -> bool {
    matches!(e, "nef" | "cr2" | "cr3" | "arw" | "dng" | "pef" | "srw" | "orf" | "rw2" | "raf" | "x3f" | "mrw" | "tif" | "tiff" | "mp3" | "flac" | "m4a")
}

/// Where an office document keeps its text, by kind.
fn text_entry(e: &str) -> Option<&'static [u8]> {
    Some(match e {
        "docx" => b"word/document.xml",
        "xlsx" => b"xl/sharedStrings.xml",
        "pptx" => b"ppt/slides/slide1.xml",
        "odt" | "ods" | "odp" | "odg" => b"content.xml",
        _ => return None,
    })
}

fn is_text(e: &str) -> bool {
    matches!(e, "txt" | "log" | "csv" | "ini" | "cfg" | "xml" | "html" | "htm" | "json" | "md" | "rtf" | "eml" | "srt" | "bat" | "ps1" | "py" | "rs" | "c" | "h" | "cpp" | "js" | "css" | "sql")
}

/// Reads the start of a file (all of a picture) and makes its preview.
pub fn make(src: &mut dyn ReadAt, name: &str, data: &Data, size: u64) -> io::Result<Preview> {
    let e = ext(name);
    let whole = is_picture(&e) || holds_picture(&e) || text_entry(&e).is_some();
    let want = size.min(if whole { PICTURE_BYTES } else { HEAD_BYTES });
    let mut b = vec![0u8; want as usize];
    let n = read_data(src, data, size, 0, &mut b)?;
    b.truncate(n);
    let mut p = Preview { img: None, text: None, head: b[..b.len().min(HEX_BYTES)].to_vec(), note: None };
    if is_picture(&e) {
        match picture(&b) {
            Ok(img) => p.img = Some(Arc::new(img)),
            Err(why) => p.note = Some(why),
        }
    } else if holds_picture(&e) {
        p.img = inner_picture(&b).map(Arc::new);
    } else if let Some(entry) = text_entry(&e) {
        p.text = office_text(&b, entry);
    } else if is_text(&e) || looks_like_text(&b) {
        p.text = Some(text(&b));
    }
    Ok(p)
}

fn looks_like_text(b: &[u8]) -> bool {
    let b = &b[..b.len().min(4096)];
    !b.is_empty() && b.iter().filter(|&&c| c == 9 || c == 10 || c == 13 || (32..127).contains(&c) || c >= 0xC0).count() * 100 >= b.len() * 95
}

/// The first 40 lines, UTF-8 or UTF-16 (a byte order mark says which).
fn text(b: &[u8]) -> String {
    let s = if b.starts_with(&[0xFF, 0xFE]) {
        String::from_utf16_lossy(&b[2..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())
    } else {
        String::from_utf8_lossy(b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b)).into_owned()
    };
    s.lines().take(40).collect::<Vec<_>>().join("\n")
}

/// The biggest JPEG (or a PNG) inside `b` that decodes: a RAW file holds a
/// thumbnail and a full-size preview, the latter wanted.
fn inner_picture(b: &[u8]) -> Option<Image> {
    let mut found: Vec<(usize, usize)> = Vec::new();
    let mut o = 0;
    while let Some(i) = b.get(o..).and_then(|r| r.windows(3).position(|w| w == [0xFF, 0xD8, 0xFF])) {
        let at = o + i;
        let end = b[at..].windows(2).rposition(|w| w == [0xFF, 0xD9]).map_or(b.len(), |e| at + e + 2);
        found.push((at, end));
        o = at + 3;
        if found.len() >= 16 {
            break;
        }
    }
    if let Some(i) = b.windows(8).position(|w| w == b"\x89PNG\r\n\x1a\n") {
        found.push((i, b.len()));
    }
    // A JPEG runs to the last end marker after it: the longest is tried first,
    // a shorter one when that spans several pictures and fails.
    found.sort_by_key(|f| std::cmp::Reverse(f.1 - f.0));
    found.iter().filter(|f| f.1 - f.0 >= 1024).find_map(|&(a, z)| picture(&b[a..z]).ok())
}

/// The text of an office document: its text entry unpacked, the paragraphs on
/// lines, the markup dropped.
fn office_text(b: &[u8], entry: &[u8]) -> Option<String> {
    let mut o = 0;
    while let Some(i) = b.get(o..).and_then(|r| r.windows(4).position(|w| w == b"PK\x03\x04")) {
        let at = o + i;
        o = at + 4;
        let l = b.get(at..at + 30)?;
        let le16 = |x: usize| u16::from_le_bytes([l[x], l[x + 1]]) as usize;
        let (method, size, nlen, elen) = (le16(8), u32::from_le_bytes(l[18..22].try_into().unwrap()) as usize, le16(26), le16(28));
        if b.get(at + 30..at + 30 + nlen)? != entry {
            continue;
        }
        let data = b.get(at + 30 + nlen + elen..)?;
        let xml = match method {
            0 => data.get(..size)?.to_vec(),
            8 => crate::inflate::inflate(data, 4 << 20)?.0,
            _ => return None,
        };
        let xml = String::from_utf8_lossy(&xml);
        let (mut out, mut tag, mut in_tag) = (String::new(), String::new(), false);
        for c in xml.chars() {
            match (in_tag, c) {
                (false, '<') => (in_tag, tag) = (true, String::new()),
                (true, '>') => {
                    in_tag = false;
                    let end_of_par = ["/w:p", "/text:p", "/text:h", "/a:p", "/si", "w:br", "w:tab"].iter().any(|t| tag.starts_with(t));
                    if end_of_par && !out.ends_with('\n') {
                        out.push(if tag.starts_with("w:tab") { '\t' } else { '\n' });
                    }
                }
                (true, c) => tag.push(c),
                (false, c) => out.push(c),
            }
        }
        let out = out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&");
        let out = out.trim();
        return (!out.is_empty()).then(|| text(out.as_bytes()));
    }
    None
}

fn picture(b: &[u8]) -> Result<Image, String> {
    Image::decode(b).map(|i| i.fit(MAX_SIDE)).map_err(|e| e.to_string())
}

/// "offset  hex  text" lines, `per` bytes a line (fewer in a narrow window).
/// `per` bytes a line, offsets counted from `base`.
pub fn hex(b: &[u8], per: usize, base: u64) -> Vec<String> {
    b.chunks(per.max(1))
        .enumerate()
        .map(|(i, c)| {
            let h: String = c.iter().map(|x| format!("{x:02X} ")).collect();
            let t: String = c.iter().map(|&x| if (32..127).contains(&x) { x as char } else { '.' }).collect();
            format!("{:06X}  {:<w$} {}", base + (i * per) as u64, h, t, w = per * 3)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Run;

    #[test]
    fn text_hex_and_pictures() {
        let d = b"hello\r\nworld\r\n".to_vec();
        let data = Data::Runs(vec![Run { pos: 0, at: Some(0), len: d.len() as u64 }]);
        let p = make(&mut crate::disk::sectors(d.clone()), "a.txt", &data, d.len() as u64).unwrap();
        assert_eq!(p.text.as_deref(), Some("hello\nworld"));
        assert!(hex(&p.head, 16, 0)[0].starts_with("000000  68 65 6C 6C 6F"));
        assert_eq!(hex(&p.head, 4, 0)[1], "000004  6F 0D 0A 77  o..w");
        assert!(hex(b"MARKER", 16, 0x400)[0].starts_with("000400  4D 41 52 4B 45 52"));
        assert!(p.img.is_none());
        // A "photo" that is not one: no picture, a reason instead.
        let p = make(&mut crate::disk::sectors(d.clone()), "a.jpg", &data, d.len() as u64).unwrap();
        assert!(p.img.is_none() && p.note.is_some());
        // A real picture: decoded.
        let png = include_bytes!("../../../data/styles/.default/icons/drive.png");
        let data = Data::Bytes(png.to_vec().into());
        let p = make(&mut crate::disk::sectors(Vec::new()), "b.png", &data, png.len() as u64).unwrap();
        let img = p.img.expect("decoded");
        assert!(img.w > 0 && img.w <= MAX_SIDE && p.note.is_none());
    }

    /// A 32×32 RGB PNG, its pixels zlib-stored.
    fn png() -> Vec<u8> {
        let raw: Vec<u8> = (0..32).flat_map(|y| std::iter::once(0).chain((0..32 * 3).map(move |x| (x * 7 + y * 5) as u8))).collect();
        let adler = {
            let (mut a, mut b) = (1u32, 0u32);
            for &c in &raw {
                a = (a + c as u32) % 65521;
                b = (b + a) % 65521;
            }
            b << 16 | a
        };
        let z = [&[0x78, 0x01, 1][..], &(raw.len() as u16).to_le_bytes(), &(!(raw.len() as u16)).to_le_bytes(), &raw, &adler.to_be_bytes()].concat();
        let chunk = |t: &[u8], body: &[u8]| [&(body.len() as u32).to_be_bytes()[..], t, body, &crate::verify::crc32(0, &[t, body].concat()).to_be_bytes()].concat();
        [&b"\x89PNG\r\n\x1a\n"[..], &chunk(b"IHDR", &[0, 0, 0, 32, 0, 0, 0, 32, 8, 2, 0, 0, 0]), &chunk(b"IDAT", &z), &chunk(b"IEND", &[])].concat()
    }

    fn show(name: &str, d: &[u8]) -> Preview {
        let data = Data::Runs(vec![Run { pos: 0, at: Some(0), len: d.len() as u64 }]);
        make(&mut crate::disk::sectors(d.to_vec()), name, &data, d.len() as u64).unwrap()
    }

    #[test]
    fn pictures_inside_and_office_text() {
        assert!(show("a.png", &png()).img.is_some(), "the test picture decodes");
        // A RAW photo: TIFF data, then the camera's preview.
        let raw = [&b"II*\x00\x08\x00\x00\x00"[..], &[0x55; 5000], &png(), &[0x66; 3000]].concat();
        assert_eq!(show("DSC_0001.NEF", &raw).img.map(|i| (i.w, i.h)), Some((32, 32)));
        // An MP3 cover.
        let mp3 = [&b"ID3\x03\x00\x00\x00\x00\x40\x00APIC"[..], &[0; 6], b"image/png\x00\x03\x00", &png(), &[0xFF, 0xFB, 0x90, 0x00]].concat();
        assert!(show("song.mp3", &mp3).img.is_some());
        assert!(show("song.mp3", b"ID3\x03\x00\x00\x00\x00\x00\x00").img.is_none());
        // A docx: paragraphs on lines, markup gone, entities read.
        let xml = b"<w:document><w:body><w:p><w:r><w:t>Dear Anna,</w:t></w:r></w:p><w:p><w:r><w:t>Q3 &amp; Q4</w:t><w:tab/><w:t>done</w:t></w:r></w:p></w:body></w:document>";
        let local = |name: &[u8], data: &[u8]| [&b"PK\x03\x04\x14\x00\x00\x00\x00\x00"[..], &[0; 8], &(data.len() as u32).to_le_bytes(), &(data.len() as u32).to_le_bytes(), &(name.len() as u16).to_le_bytes(), &[0, 0], name, data].concat();
        let docx = [local(b"[Content_Types].xml", b"<Types/>"), local(b"word/document.xml", xml)].concat();
        assert_eq!(show("report.docx", &docx).text.as_deref(), Some("Dear Anna,\nQ3 & Q4\tdone"));
    }
}
