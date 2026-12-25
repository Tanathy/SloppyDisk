//! Native extension (sc_api): what is written inside files, for the list's own
//! columns (right-click the column header: discover, add, save as a view).
//! Photos: EXIF (camera, date, author, GPS...) in JPEG, TIFF and PNG; PNG text
//! chunks; audio: ID3v2/ID3v1 (MP3) and Vorbis comments (FLAC); programs: signature,
//! header, rights. Everything else comes from Windows' property system. Only the
//! headers are read, never the image or sound data.

mod access;
mod pe;
mod props;
mod sign;

use sc_api::{tr, Field, Plugin};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub struct Metadata;

sc_api::export!(Metadata);

impl Plugin for Metadata {
    fn id(&self) -> &'static str {
        "metadata"
    }
    fn name(&self) -> String {
        tr("md_name").into()
    }
    fn description(&self) -> String {
        tr("md_desc").into()
    }
    fn fields(&self) -> Vec<Field> {
        let own = OWN.iter().map(|&(key, group, _)| Field { key: key.into(), label: tr(key).into(), group: tr(group).into() });
        // What Windows calls the same is one field with ours.
        let theirs = props::all().iter().filter(|p| !OWN.iter().any(|o| o.2.contains(&p.name.as_str())));
        own.chain(theirs.map(|p| Field { key: p.name.clone(), label: p.label.clone(), group: tr(props::group(&p.name)).into() })).collect()
    }
    fn metadata(&self, file: &Path, want: &[String]) -> Vec<(String, String)> {
        let wants = |k: &str| want.is_empty() || want.iter().any(|w| w == k);
        let ext = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let mut f = Fields::default();
        if in_cloud(file) {
            access::read(file, |k| k != "md_source" && !want.is_empty() && wants(k), &mut f);
            return f.0;
        }
        let own_reader = OWN.iter().any(|o| o.1 != "md_g_program" && o.1 != "md_g_file" && wants(o.0));
        if let Some(mut h) = own_reader.then(|| File::open(file).ok()).flatten() {
            let _ = match ext.as_str() {
                "jpg" | "jpeg" | "jfif" => jpeg(&mut h, &mut f),
                "tif" | "tiff" => head(&mut h, 1 << 20).map(|b| tiff(&b, &mut f)),
                "png" => png(&mut h, &mut f),
                "mp3" => mp3(&mut h, &mut f),
                "flac" => flac(&mut h, &mut f),
                _ => Ok(()),
            };
        }
        if let Some(mut h) = (PROGRAMS.contains(&ext.as_str()) && pe::FIELDS.iter().any(|k| wants(k))).then(|| File::open(file).ok()).flatten() {
            let _ = pe::read(file, &mut h, &mut f);
        }
        if (PROGRAMS.contains(&ext.as_str()) || SIGNED.contains(&ext.as_str())) && sign::FIELDS.iter().any(|k| wants(k)) {
            sign::read(file, &mut f);
        }
        access::read(file, |k| if want.is_empty() { k == "md_source" } else { wants(k) }, &mut f);
        windows_values(file, want, &mut f);
        f.0.retain(|(k, _)| wants(k));
        f.0
    }
}

/// Its content is not on this PC: reading it would download it.
fn in_cloud(file: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN};
    let far = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    std::fs::symlink_metadata(file).is_ok_and(|m| m.file_attributes() & far.0 != 0)
}

/// Files with a PE header.
const PROGRAMS: &[&str] = &["exe", "dll", "sys", "ocx", "scr", "cpl", "efi", "mui"];
/// Others that can be signed.
const SIGNED: &[&str] = &["msi", "msix", "appx", "msixbundle", "appxbundle", "cab", "cat", "msu", "msp", "ps1", "psm1", "psd1", "vbs", "js"];

/// (key, group, the properties of Windows that tell the same).
const OWN: &[(&str, &str, &[&str])] = &[
    ("md_title", "md_g_general", &["System.Title"]),
    ("md_author", "md_g_general", &["System.Author"]),
    ("md_copyright", "md_g_general", &["System.Copyright"]),
    ("md_description", "md_g_general", &["System.FileDescription"]),
    ("md_comment", "md_g_general", &["System.Comment"]),
    ("md_software", "md_g_general", &["System.ApplicationName"]),
    ("md_created", "md_g_image", &[]),
    ("md_dimensions", "md_g_image", &["System.Image.Dimensions", "System.Video.FrameWidth", "System.Video.FrameHeight"]),
    ("md_camera", "md_g_photo", &["System.Photo.CameraModel"]),
    ("md_taken", "md_g_photo", &["System.Photo.DateTaken"]),
    ("md_exposure", "md_g_photo", &["System.Photo.ExposureTime"]),
    ("md_focal", "md_g_photo", &["System.Photo.FocalLength"]),
    ("md_iso", "md_g_photo", &["System.Photo.ISOSpeed"]),
    ("md_gps", "md_g_photo", &[]),
    ("md_artist", "md_g_music", &["System.Music.Artist"]),
    ("md_album", "md_g_music", &["System.Music.AlbumTitle"]),
    ("md_year", "md_g_music", &["System.Media.Year"]),
    ("md_genre", "md_g_music", &["System.Music.Genre"]),
    ("md_track", "md_g_music", &["System.Music.TrackNumber"]),
    ("md_sig", "md_g_program", &[]),
    ("md_signer", "md_g_program", &[]),
    ("md_issuer", "md_g_program", &[]),
    ("md_signed", "md_g_program", &[]),
    ("md_sig_hash", "md_g_program", &[]),
    ("md_arch", "md_g_program", &[]),
    ("md_subsystem", "md_g_program", &[]),
    ("md_guards", "md_g_program", &[]),
    ("md_level", "md_g_program", &[]),
    ("md_rights", "md_g_file", &[]),
    ("md_acl", "md_g_file", &[]),
    ("md_source", "md_g_file", &[]),
];

/// The properties of Windows: those asked for, and those that fill in for a field of
/// ours the file's own reader did not find.
fn windows_values(file: &Path, want: &[String], f: &mut Fields) {
    let missing: Vec<_> = OWN.iter().filter(|o| !o.2.is_empty() && (want.is_empty() || want.iter().any(|w| w == o.0)) && !f.0.iter().any(|v| v.0 == o.0)).collect();
    let used = |p: &props::Prop| missing.iter().any(|o| o.2.contains(&p.name.as_str()));
    let pick: Vec<&props::Prop> = props::all().iter().filter(|p| used(p) || if want.is_empty() { props::telling(&p.name) } else { want.contains(&p.name) }).collect();
    if pick.is_empty() {
        return;
    }
    let vals = props::read(file, &pick);
    let get = |k: &str| vals.iter().find(|v| v.0 == k).map(|v| v.1.as_str());
    for o in &missing {
        match o.0 {
            "md_dimensions" => {
                let video = get("System.Video.FrameWidth").zip(get("System.Video.FrameHeight")).map(|(w, h)| format!("{w} × {h}"));
                f.put(o.0, video.or(get("System.Image.Dimensions").map(|d| d.replace(" x ", " × "))).unwrap_or_default());
            }
            _ => f.put(o.0, o.2.first().and_then(|k| get(k)).unwrap_or_default()),
        }
    }
    let ours = |k: &str| OWN.iter().any(|o| o.2.contains(&k));
    f.0.extend(vals.into_iter().filter(|v| !ours(v.0)).map(|(k, v)| (k.to_string(), v)));
}

/// (key, value); the first value of a field wins.
#[derive(Default)]
struct Fields(Vec<(String, String)>);

impl Fields {
    fn put(&mut self, key: &'static str, v: impl AsRef<str>) {
        let v = v.as_ref().trim_matches(|c: char| c.is_whitespace() || c == '\0');
        if !v.is_empty() && !self.0.iter().any(|(k, _)| k == key) {
            self.0.push((key.to_string(), v.to_string()));
        }
    }
}

type R<T> = std::io::Result<T>;

fn head(h: &mut File, max: u64) -> R<Vec<u8>> {
    let mut b = Vec::new();
    h.take(max).read_to_end(&mut b)?;
    Ok(b)
}

fn be16(b: &[u8], i: usize) -> Option<usize> {
    Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?) as usize)
}

fn be32(b: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize)
}

// ---- JPEG: APP1 Exif and the frame size ----

fn jpeg(h: &mut File, f: &mut Fields) -> R<()> {
    let b = head(h, 256 * 1024)?;
    if b.get(..2) != Some(&[0xFF, 0xD8]) {
        return Ok(());
    }
    let mut i = 2;
    while let (Some(&0xFF), Some(&m)) = (b.get(i), b.get(i + 1)) {
        let Some(len) = be16(&b, i + 2) else { break };
        let seg = b.get(i + 4..i + 2 + len).unwrap_or(&[]);
        match m {
            0xE1 if seg.starts_with(b"Exif\0\0") => tiff(&seg[6..], f),
            // Start of frame (not DHT, JPG, DAC): height, width.
            0xC0..=0xCF if ![0xC4, 0xC8, 0xCC].contains(&m) => {
                if let (Some(hh), Some(w)) = (be16(seg, 1), be16(seg, 3)) {
                    f.put("md_dimensions", format!("{w} × {hh}"));
                }
            }
            0xDA => break,
            _ => {}
        }
        i += 2 + len;
    }
    Ok(())
}

// ---- TIFF / EXIF ----

struct Tiff<'a> {
    b: &'a [u8],
    le: bool,
}

impl Tiff<'_> {
    fn u16(&self, i: usize) -> Option<u32> {
        let s: [u8; 2] = self.b.get(i..i + 2)?.try_into().ok()?;
        Some(if self.le { u16::from_le_bytes(s) } else { u16::from_be_bytes(s) } as u32)
    }
    fn u32(&self, i: usize) -> Option<u32> {
        let s: [u8; 4] = self.b.get(i..i + 4)?.try_into().ok()?;
        Some(if self.le { u32::from_le_bytes(s) } else { u32::from_be_bytes(s) })
    }
    /// Entries of the IFD at `off`: tag → (type, count, where the value is).
    fn ifd(&self, off: usize) -> Vec<(u32, u32, u32, usize)> {
        let n = self.u16(off).unwrap_or(0) as usize;
        (0..n.min(500))
            .filter_map(|k| {
                let e = off + 2 + k * 12;
                let (tag, ty, count) = (self.u16(e)?, self.u16(e + 2)?, self.u32(e + 4)?);
                let size = [0, 1, 1, 2, 4, 8, 1, 1, 2, 4, 8, 4, 8].get(ty as usize).copied().unwrap_or(1) * count as usize;
                let at = if size <= 4 { e + 8 } else { self.u32(e + 8)? as usize };
                Some((tag, ty, count, at))
            })
            .collect()
    }
    fn text(&self, count: u32, at: usize) -> String {
        let s = self.b.get(at..at + count as usize).unwrap_or(&[]);
        String::from_utf8_lossy(s).trim_end_matches('\0').to_string()
    }
    fn rational(&self, at: usize) -> Option<f64> {
        let (n, d) = (self.u32(at)?, self.u32(at + 4)?);
        (d != 0).then(|| n as f64 / d as f64)
    }
    fn number(&self, ty: u32, at: usize) -> Option<u32> {
        if ty == 3 {
            self.u16(at)
        } else {
            self.u32(at)
        }
    }
}

fn tiff(b: &[u8], f: &mut Fields) {
    let le = match b.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return,
    };
    let t = Tiff { b, le };
    let Some(ifd0) = t.u32(4) else { return };
    let (mut make, mut model, mut size) = (String::new(), String::new(), (None, None));
    for (tag, ty, count, at) in t.ifd(ifd0 as usize) {
        match tag {
            0x010F => make = t.text(count, at),
            0x0110 => model = t.text(count, at),
            0x0131 => f.put("md_software", t.text(count, at)),
            0x013B => f.put("md_author", t.text(count, at)),
            0x8298 => f.put("md_copyright", t.text(count, at)),
            0x010E => f.put("md_description", t.text(count, at)),
            0x0100 => size.0 = t.number(ty, at),
            0x0101 => size.1 = t.number(ty, at),
            // Windows' own fields (Explorer → Details): UTF-16LE.
            0x9C9D | 0x9C9B => {
                let s = b.get(at..at + count as usize).unwrap_or(&[]);
                let u: Vec<u16> = s.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                f.put(if tag == 0x9C9D { "md_author" } else { "md_title" }, String::from_utf16_lossy(&u));
            }
            0x8769 => exif(&t, at, f, &mut size),
            0x8825 => gps(&t, at, f),
            _ => {}
        }
    }
    // Make is often repeated at the start of Model.
    let camera = if model.starts_with(make.split_whitespace().next().unwrap_or("\u{1}")) { model } else { format!("{make} {model}") };
    f.put("md_camera", camera);
    if let (Some(w), Some(h)) = size {
        f.put("md_dimensions", format!("{w} × {h}"));
    }
}

fn exif(t: &Tiff, at: usize, f: &mut Fields, size: &mut (Option<u32>, Option<u32>)) {
    let Some(off) = t.u32(at) else { return };
    for (tag, ty, count, at) in t.ifd(off as usize) {
        match tag {
            0x9003 => f.put("md_taken", t.text(count, at)),
            0x829A => {
                if let (Some(n), Some(d)) = (t.u32(at), t.u32(at + 4)) {
                    f.put("md_exposure", if n == 1 || n == 0 { format!("{n}/{d} s") } else { format!("{:.1} s", n as f64 / d.max(1) as f64) });
                }
            }
            0x920A => {
                if let Some(v) = t.rational(at) {
                    f.put("md_focal", format!("{v:.0} mm"));
                }
            }
            0x8827 => {
                if let Some(v) = t.number(ty, at) {
                    f.put("md_iso", v.to_string());
                }
            }
            0xA002 => size.0 = size.0.or(t.number(ty, at)),
            0xA003 => size.1 = size.1.or(t.number(ty, at)),
            _ => {}
        }
    }
}

fn gps(t: &Tiff, at: usize, f: &mut Fields) {
    let Some(off) = t.u32(at) else { return };
    let (mut lat, mut lon, mut ns, mut ew) = (None, None, 'N', 'E');
    let deg = |at: usize| Some(t.rational(at)? + t.rational(at + 8)? / 60.0 + t.rational(at + 16)? / 3600.0);
    for (tag, _, _, at) in t.ifd(off as usize) {
        match tag {
            1 => ns = t.b.get(at).map_or('N', |&c| c as char),
            2 => lat = deg(at),
            3 => ew = t.b.get(at).map_or('E', |&c| c as char),
            4 => lon = deg(at),
            _ => {}
        }
    }
    if let (Some(a), Some(o)) = (lat, lon) {
        let a = if ns == 'S' { -a } else { a };
        let o = if ew == 'W' { -o } else { o };
        f.put("md_gps", format!("{a:.6}, {o:.6}"));
    }
}

// ---- PNG: IHDR, text chunks, eXIf (pixel data skipped) ----

fn png(h: &mut File, f: &mut Fields) -> R<()> {
    let mut sig = [0u8; 8];
    h.read_exact(&mut sig)?;
    if &sig != b"\x89PNG\r\n\x1a\n" {
        return Ok(());
    }
    loop {
        let mut hd = [0u8; 8];
        if h.read_exact(&mut hd).is_err() {
            break;
        }
        let len = u32::from_be_bytes([hd[0], hd[1], hd[2], hd[3]]) as u64;
        let ty = &hd[4..8];
        if ty == b"IEND" {
            break;
        }
        // Text and size chunks are small; anything else is skipped unread.
        if matches!(ty, b"IHDR" | b"tEXt" | b"iTXt" | b"eXIf") && len < 1 << 20 {
            let mut d = vec![0u8; len as usize];
            h.read_exact(&mut d)?;
            match ty {
                b"IHDR" => {
                    if let (Some(w), Some(hh)) = (be32(&d, 0), be32(&d, 4)) {
                        f.put("md_dimensions", format!("{w} × {hh}"));
                    }
                }
                b"eXIf" => tiff(&d, f),
                _ => png_text(ty == b"iTXt", &d, f),
            }
            h.seek(SeekFrom::Current(4))?;
        } else {
            h.seek(SeekFrom::Current(len as i64 + 4))?;
        }
    }
    Ok(())
}

fn png_text(itxt: bool, d: &[u8], f: &mut Fields) {
    let Some(z) = d.iter().position(|&c| c == 0) else { return };
    let key = String::from_utf8_lossy(&d[..z]).to_lowercase();
    let val = if itxt {
        // flag, method, language\0, translated keyword\0, text (compressed: skipped).
        if d.get(z + 1) != Some(&0) {
            return;
        }
        let rest = d.get(z + 3..).unwrap_or(&[]);
        let mut parts = rest.splitn(3, |&c| c == 0);
        let (_, _, t) = (parts.next(), parts.next(), parts.next().unwrap_or(&[]));
        String::from_utf8_lossy(t).into_owned()
    } else {
        d[z + 1..].iter().map(|&c| c as char).collect()
    };
    let field = match key.as_str() {
        "author" => "md_author",
        "title" => "md_title",
        "description" => "md_description",
        "comment" => "md_comment",
        "copyright" => "md_copyright",
        "software" => "md_software",
        "creation time" => "md_created",
        _ => return,
    };
    f.put(field, val);
}

// ---- MP3: ID3v2 (2.2-2.4), else ID3v1 ----

fn mp3(h: &mut File, f: &mut Fields) -> R<()> {
    let mut hd = [0u8; 10];
    if h.read_exact(&mut hd).is_ok() && &hd[..3] == b"ID3" {
        let ver = hd[3];
        let size = hd[6..10].iter().fold(0usize, |a, &c| (a << 7) | (c & 0x7F) as usize);
        let mut tag = vec![0u8; size.min(4 << 20)];
        h.read_exact(&mut tag)?;
        id3v2(ver, &tag, f);
    }
    if f.0.is_empty() && h.seek(SeekFrom::End(-128)).is_ok() {
        let mut t = [0u8; 128];
        if h.read_exact(&mut t).is_ok() && &t[..3] == b"TAG" {
            let s = |a: usize, b: usize| t[a..b].iter().map(|&c| c as char).collect::<String>();
            f.put("md_title", s(3, 33));
            f.put("md_artist", s(33, 63));
            f.put("md_album", s(63, 93));
            f.put("md_year", s(93, 97));
        }
    }
    Ok(())
}

fn id3v2(ver: u8, b: &[u8], f: &mut Fields) {
    let (idn, hdr) = if ver == 2 { (3, 6) } else { (4, 10) };
    let mut i = 0;
    while i + hdr <= b.len() && b[i] != 0 {
        let id = String::from_utf8_lossy(&b[i..i + idn]).into_owned();
        let size = if ver == 2 {
            (b[i + 3] as usize) << 16 | (b[i + 4] as usize) << 8 | b[i + 5] as usize
        } else if ver == 4 {
            b[i + 4..i + 8].iter().fold(0usize, |a, &c| (a << 7) | (c & 0x7F) as usize)
        } else {
            be32(b, i + 4).unwrap_or(0)
        };
        let Some(d) = b.get(i + hdr..i + hdr + size) else { break };
        let field = match id.as_str() {
            "TIT2" | "TT2" => Some("md_title"),
            "TPE1" | "TP1" => Some("md_artist"),
            "TALB" | "TAL" => Some("md_album"),
            "TYER" | "TYE" | "TDRC" => Some("md_year"),
            "TCON" | "TCO" => Some("md_genre"),
            "TRCK" | "TRK" => Some("md_track"),
            "COMM" | "COM" => Some("md_comment"),
            _ => None,
        };
        if let (Some(k), Some((&enc, rest))) = (field, d.split_first()) {
            let text = if k == "md_comment" {
                // Language (3), description, then the text.
                let rest = rest.get(3..).unwrap_or(&[]);
                let parts = id3_text(enc, rest);
                parts.into_iter().nth(1).unwrap_or_default()
            } else {
                id3_text(enc, rest).join(" / ")
            };
            f.put(k, text);
        }
        i += hdr + size;
    }
}

/// The strings of a text frame (null separated) in its encoding.
fn id3_text(enc: u8, b: &[u8]) -> Vec<String> {
    match enc {
        1 | 2 => {
            let u: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| if enc == 2 { u16::from_be_bytes(*c) } else { u16::from_le_bytes(*c) }).collect();
            u.split(|&c| c == 0)
                .map(|s| {
                    // A BOM per string (UTF-16 with BOM): FFFE read as LE, else swap.
                    let swap = s.first() == Some(&0xFFFE);
                    let s: Vec<u16> = s.iter().filter(|&&c| c != 0xFEFF && c != 0xFFFE).map(|&c| if swap { c.swap_bytes() } else { c }).collect();
                    String::from_utf16_lossy(&s)
                })
                .collect()
        }
        3 => b.split(|&c| c == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect(),
        _ => b.split(|&c| c == 0).map(|s| s.iter().map(|&c| c as char).collect()).collect(),
    }
}

// ---- FLAC: Vorbis comments ----

fn flac(h: &mut File, f: &mut Fields) -> R<()> {
    let mut sig = [0u8; 4];
    h.read_exact(&mut sig)?;
    if &sig != b"fLaC" {
        return Ok(());
    }
    loop {
        let mut hd = [0u8; 4];
        h.read_exact(&mut hd)?;
        let len = (hd[1] as u64) << 16 | (hd[2] as u64) << 8 | hd[3] as u64;
        if hd[0] & 0x7F == 4 && len < 4 << 20 {
            let mut d = vec![0u8; len as usize];
            h.read_exact(&mut d)?;
            vorbis(&d, f);
        } else {
            h.seek(SeekFrom::Current(len as i64))?;
        }
        if hd[0] & 0x80 != 0 {
            return Ok(());
        }
    }
}

fn vorbis(d: &[u8], f: &mut Fields) {
    let le32 = |i: usize| d.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize);
    let Some(vlen) = le32(0) else { return };
    let mut i = 4 + vlen;
    let n = le32(i).unwrap_or(0);
    i += 4;
    for _ in 0..n.min(1000) {
        let Some(l) = le32(i) else { return };
        let Some(c) = d.get(i + 4..i + 4 + l) else { return };
        i += 4 + l;
        let c = String::from_utf8_lossy(c);
        let Some((k, v)) = c.split_once('=') else { continue };
        let field = match k.to_uppercase().as_str() {
            "TITLE" => "md_title",
            "ARTIST" => "md_artist",
            "ALBUM" => "md_album",
            "DATE" => "md_year",
            "GENRE" => "md_genre",
            "TRACKNUMBER" => "md_track",
            "COMMENT" | "DESCRIPTION" => "md_comment",
            _ => continue,
        };
        f.put(field, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_host() {
        static HOST: sc_api::Host = sc_api::Host {
            tr: |k| k,
            palette: || unreachable!(),
            layout: || unreachable!(),
            fmt_size: |n| n.to_string(),
            notify: || {},
            request_repaint: || {},
            mapped_drives: Vec::new,
            config_file: |n| std::env::temp_dir().join(n),
            players: |_| Vec::new(),
        };
        sc_api::set_host(&HOST);
    }

    /// A little-endian EXIF block: Make, Model, Artist, and a GPS IFD.
    fn exif_block() -> Vec<u8> {
        let mut b = b"II*\0\x08\0\0\0".to_vec();
        let p16 = |b: &mut Vec<u8>, v: u16| b.extend(v.to_le_bytes());
        let p32 = |b: &mut Vec<u8>, v: u32| b.extend(v.to_le_bytes());
        // IFD0 at 8: 4 entries (2 + 48 + 4 = 54 bytes) → data from 62.
        p16(&mut b, 4);
        let data0 = 8 + 2 + 4 * 12 + 4;
        let (make, model, artist) = (b"Canon\0".to_vec(), b"Canon EOS 5D\0".to_vec(), b"Kis Pista\0".to_vec());
        let gps_at = data0 + make.len() + model.len() + artist.len();
        for (tag, ty, count, val) in [(0x010F, 2, make.len(), data0), (0x0110, 2, model.len(), data0 + make.len()), (0x013B, 2, artist.len(), data0 + make.len() + model.len()), (0x8825, 4, 1, gps_at)] {
            p16(&mut b, tag);
            p16(&mut b, ty);
            p32(&mut b, count as u32);
            p32(&mut b, val as u32);
        }
        p32(&mut b, 0);
        b.extend(make);
        b.extend(model);
        b.extend(artist);
        // GPS IFD: 4 entries, then the rationals.
        assert_eq!(b.len(), gps_at);
        p16(&mut b, 4);
        let rat = gps_at + 2 + 4 * 12 + 4;
        for (tag, ty, count, val) in [(1u16, 2u16, 2u32, u32::from_le_bytes(*b"S\0\0\0")), (2, 5, 3, rat as u32), (3, 2, 2, u32::from_le_bytes(*b"E\0\0\0")), (4, 5, 3, rat as u32 + 24)] {
            p16(&mut b, tag);
            p16(&mut b, ty);
            p32(&mut b, count);
            p32(&mut b, val);
        }
        p32(&mut b, 0);
        for (n, d) in [(33, 1), (30, 1), (0, 1), (151, 1), (12, 1), (36, 1)] {
            p32(&mut b, n);
            p32(&mut b, d);
        }
        b
    }

    fn get<'a>(f: &'a Fields, k: &str) -> &'a str {
        f.0.iter().find(|(n, _)| n == k).map_or("", |(_, v)| v.as_str())
    }

    /// Windows' own program, a signed library with a byte changed, and this test (not signed).
    /// Virus scanners take a changed system program, or one with a download address, for malware.
    #[test]
    fn signature_header_and_rights_of_programs() {
        test_host();
        let own = std::env::current_exe().unwrap();
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("explorer.exe");
        let changed = std::env::temp_dir().join(format!("sc_md_{}.dll", std::process::id()));
        let mut b = std::fs::read(system.with_file_name("System32").join("vcruntime140.dll")).unwrap();
        b[0x1000] ^= 1;
        std::fs::write(&changed, b).unwrap();
        let read = |file: &Path, want: &[&str]| Fields(Metadata.metadata(file, &want.iter().map(|w| w.to_string()).collect::<Vec<_>>()));
        let f = read(&system, &["md_sig", "md_signer", "md_arch", "md_rights"]);
        assert_eq!((get(&f, "md_sig"), get(&f, "md_signer")), ("md_sig_ok", "Microsoft Windows"));
        assert!(!get(&f, "md_arch").is_empty() && !get(&f, "md_rights").is_empty());
        assert_eq!(f.0.len(), 4, "only what was asked for");
        let f = read(&changed, &["md_sig"]);
        std::fs::remove_file(&changed).unwrap();
        assert!(!["", "md_sig_ok", "md_sig_none"].contains(&get(&f, "md_sig")), "{:?}", f.0);
        assert_eq!(get(&read(&own, &["md_sig"]), "md_sig"), "md_sig_none");
    }

    #[test]
    fn where_a_download_came_from() {
        test_host();
        let file = std::env::temp_dir().join(format!("sc_md_{}.txt", std::process::id()));
        std::fs::write(&file, "text").unwrap();
        std::fs::write(format!("{}:Zone.Identifier", file.display()), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/a.txt\r\n").unwrap();
        let f = Fields(Metadata.metadata(&file, &["md_source".to_string()]));
        std::fs::remove_file(&file).unwrap();
        assert!(get(&f, "md_source").contains("example.com"), "{:?}", f.0);
    }

    /// Every field has a name and a group; what Windows calls the same is there once.
    #[test]
    fn fields_to_choose_from() {
        test_host();
        let f = Metadata.fields();
        assert!(f.len() > 100 && f.iter().all(|f| !f.label.is_empty() && f.group.starts_with("md_g_")));
        assert!(!f.iter().any(|f| f.key == "System.Photo.DateTaken"));
    }

    #[test]
    fn exif_camera_author_and_gps() {
        test_host();
        let mut f = Fields::default();
        tiff(&exif_block(), &mut f);
        assert_eq!(get(&f, "md_camera"), "Canon EOS 5D");
        assert_eq!(get(&f, "md_author"), "Kis Pista");
        assert_eq!(get(&f, "md_gps"), "-33.500000, 151.210000");
    }

    #[test]
    fn files_of_each_format() {
        test_host();
        let dir = std::env::temp_dir().join("sc_metadata_test");
        let _ = std::fs::create_dir_all(&dir);
        // JPEG: SOI, APP1 Exif, SOF0 (100 × 50), SOS.
        let ex = exif_block();
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE1];
        j.extend(((ex.len() + 8) as u16).to_be_bytes());
        j.extend(b"Exif\0\0");
        j.extend(&ex);
        j.extend([0xFF, 0xC0, 0, 11, 8, 0, 50, 0, 100, 3, 0, 0, 0, 0xFF, 0xDA]);
        std::fs::write(dir.join("a.jpg"), &j).unwrap();
        // PNG: IHDR (7 × 9) and an Author text chunk.
        let chunk = |ty: &[u8], d: &[u8]| [&(d.len() as u32).to_be_bytes()[..], ty, d, &[0; 4]].concat();
        let png = [&b"\x89PNG\r\n\x1a\n"[..], &chunk(b"IHDR", &[0, 0, 0, 7, 0, 0, 0, 9, 8, 6, 0, 0, 0]), &chunk(b"tEXt", b"Author\0Me"), &chunk(b"IEND", &[])].concat();
        std::fs::write(dir.join("b.png"), png).unwrap();
        // MP3: ID3v2.3 with a title (UTF-16 with BOM) and an artist (Latin-1).
        let frame = |id: &[u8], d: &[u8]| [id, &(d.len() as u32).to_be_bytes()[..], &[0, 0], d].concat();
        let frames = [frame(b"TIT2", &[1, 0xFF, 0xFE, b'H', 0, b'i', 0]), frame(b"TPE1", b"\0Band")].concat();
        let n = frames.len();
        let mp3 = [&b"ID3\x03\0\0"[..], &[(n >> 21) as u8 & 0x7F, (n >> 14) as u8 & 0x7F, (n >> 7) as u8 & 0x7F, n as u8 & 0x7F], &frames].concat();
        std::fs::write(dir.join("c.mp3"), mp3).unwrap();
        // FLAC: one (last) Vorbis comment block.
        let c = b"ARTIST=Duo";
        let vc = [&0u32.to_le_bytes()[..], &1u32.to_le_bytes(), &(c.len() as u32).to_le_bytes(), c].concat();
        let flac = [&b"fLaC"[..], &[0x84, 0, 0, vc.len() as u8], &vc].concat();
        std::fs::write(dir.join("d.flac"), flac).unwrap();

        let m = |n: &str| Metadata.metadata(&dir.join(n), &[]);
        let has = |v: Vec<(String, String)>, k: &str, val: &str| assert!(v.iter().any(|(a, b)| a == k && b == val), "{k}={val} in {v:?}");
        has(m("a.jpg"), "md_dimensions", "100 × 50");
        has(m("a.jpg"), "md_gps", "-33.500000, 151.210000");
        has(m("b.png"), "md_author", "Me");
        has(m("b.png"), "md_dimensions", "7 × 9");
        has(m("c.mp3"), "md_title", "Hi");
        has(m("c.mp3"), "md_artist", "Band");
        has(m("d.flac"), "md_artist", "Duo");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The columns Windows offers: cargo test columns_here -- --ignored --nocapture
    #[test]
    #[ignore]
    fn columns_here() {
        for p in props::all() {
            println!("{} | {}", p.name, p.label);
        }
        for f in std::env::var("SC_FILES").unwrap_or_default().split(';').filter(|f| !f.is_empty()) {
            let t = std::time::Instant::now();
            let v = Metadata.metadata(Path::new(f), &[]);
            let ms = t.elapsed().as_millis();
            println!("== {f} {ms} ms\n{v:?}\n{:?}", Metadata.metadata(Path::new(f), &["md_rights".into(), "md_acl".into()]));
        }
    }
}
