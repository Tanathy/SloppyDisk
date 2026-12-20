//! What a carved file says about itself in its first bytes: a name (ID3 and
//! Vorbis comment artist and title, a PDF's or an office document's title) and
//! a date (EXIF, an MP4's `mvhd`, an office document's last save). An office
//! document's properties are a ZIP entry (`docProps/core.xml`, `meta.xml`),
//! unpacked when it lies inside the header. Carved files
//! have no file system entry, so this is all the name and date they get. Only
//! the header `carve` already read is looked at: no extra reads.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    pub name: Option<String>,
    pub time: Option<SystemTime>,
    /// The find's structure check (`verify`): None when its kind has none.
    pub checked: Option<bool>,
    /// What a copy of the same file has too: its length and first bytes hashed;
    /// 0 when the length is only a cap.
    pub same: u64,
    /// A foreign stretch inside the find: (where it starts in the file, its length).
    pub gap: Option<(u64, u64)>,
}

/// The name and date in header `h` of a file of kind `ext`.
pub fn read(ext: &str, h: &[u8]) -> Meta {
    match ext {
        "jpg" | "tif" | "nef" | "arw" | "pef" | "srw" | "dng" | "cr2" | "orf" | "rw2" | "raf" | "x3f" | "mrw" => Meta { time: exif(h), ..Meta::default() },
        "mp3" => Meta { name: id3(h), ..Meta::default() },
        "mp4" | "mov" | "m4a" | "m4v" | "3gp" | "heic" | "avif" => Meta { time: mvhd(h), ..Meta::default() },
        "pdf" | "ai" => Meta { name: pdf_title(h), ..Meta::default() },
        "flac" | "ogg" | "opus" => Meta { name: vorbis(h), ..Meta::default() },
        "docx" | "xlsx" | "pptx" | "vsdx" | "odt" | "ods" | "odp" | "odg" | "epub" => office(h),
        _ => Meta::default(),
    }
}

/// The first "YYYY:MM:DD HH:MM:SS" in the header: EXIF keeps its dates so, in
/// camera time (local).
fn exif(h: &[u8]) -> Option<SystemTime> {
    let n = |b: &[u8]| b.iter().try_fold(0u16, |v, &c| c.is_ascii_digit().then(|| v * 10 + (c - b'0') as u16));
    h.windows(19).find_map(|w| {
        if w[4] != b':' || w[7] != b':' || w[10] != b' ' || w[13] != b':' || w[16] != b':' {
            return None;
        }
        let v = [n(&w[0..4])?, n(&w[5..7])?, n(&w[8..10])?, n(&w[11..13])?, n(&w[14..16])?, n(&w[17..19])?];
        (1990..2100).contains(&v[0]).then(|| crate::disk::from_local(v)).flatten()
    })
}

/// "Artist - Title" from an ID3v2.3/2.4 tag.
fn id3(h: &[u8]) -> Option<String> {
    if h.get(..3)? != b"ID3" {
        return None;
    }
    let ver = h[3];
    let safe = |b: &[u8]| b.iter().fold(0usize, |v, &c| (v << 7) | (c & 0x7F) as usize);
    let end = (10 + safe(h.get(6..10)?)).min(h.len());
    let (mut title, mut artist) = (None, None);
    let mut o = 10;
    while o + 10 <= end {
        let id = &h[o..o + 4];
        if id[0] == 0 {
            break;
        }
        let size = if ver >= 4 { safe(&h[o + 4..o + 8]) } else { u32::from_be_bytes(h[o + 4..o + 8].try_into().ok()?) as usize };
        let body = h.get(o + 10..(o + 10 + size).min(end))?;
        match id {
            b"TIT2" => title = text(body),
            b"TPE1" => artist = text(body),
            _ => {}
        }
        o += 10 + size;
    }
    match (artist, title) {
        (Some(a), Some(t)) => clean(&format!("{a} - {t}")),
        (None, Some(t)) => clean(&t),
        _ => None,
    }
}

/// An ID3 text frame: its encoding byte, then the text.
fn text(b: &[u8]) -> Option<String> {
    let (&enc, t) = b.split_first()?;
    let s = match enc {
        0 => t.iter().map(|&c| c as char).collect(),
        1 | 2 => {
            let (be, t) = match t {
                [0xFE, 0xFF, r @ ..] => (true, r),
                [0xFF, 0xFE, r @ ..] => (false, r),
                _ => (enc == 2, t),
            };
            utf16(t, be)
        }
        _ => String::from_utf8_lossy(t).into_owned(),
    };
    Some(s.trim_end_matches('\0').trim().to_string()).filter(|s| !s.is_empty())
}

fn utf16(t: &[u8], be: bool) -> String {
    String::from_utf16_lossy(&t.as_chunks::<2>().0.iter().map(|&c| if be { u16::from_be_bytes(c) } else { u16::from_le_bytes(c) }).collect::<Vec<_>>())
}

/// The movie's creation time (seconds since 1904) when `moov` is up front.
fn mvhd(h: &[u8]) -> Option<SystemTime> {
    let i = h.windows(4).position(|w| w == b"mvhd")?;
    let b = h.get(i + 4..i + 20)?;
    let t = if b[0] == 1 { u64::from_be_bytes(b[4..12].try_into().ok()?) } else { u32::from_be_bytes(b[4..8].try_into().ok()?) as u64 };
    // Before 1990 is a zero or a camera that never had its clock set.
    let unix = t.checked_sub(2_082_844_800).filter(|&s| s > 631_152_000)?;
    Some(UNIX_EPOCH + Duration::from_secs(unix))
}

/// A PDF's `/Title`, as a literal string or UTF-16 hex.
fn pdf_title(h: &[u8]) -> Option<String> {
    let i = h.windows(6).position(|w| w == b"/Title")? + 6;
    let r = &h[i..];
    let r = &r[r.iter().position(|c| !c.is_ascii_whitespace())?..];
    let s = match r.first()? {
        b'(' => {
            let mut v = Vec::new();
            let mut esc = false;
            for &c in &r[1..r.len().min(512)] {
                match (esc, c) {
                    (false, b'\\') => esc = true,
                    (false, b')') => break,
                    _ => {
                        v.push(c);
                        esc = false;
                    }
                }
            }
            match v.as_slice() {
                [0xFE, 0xFF, t @ ..] => utf16(t, true),
                _ => v.iter().map(|&c| c as char).collect(),
            }
        }
        b'<' => {
            let hex: Vec<u8> = r[1..r.len().min(1024)].iter().take_while(|&&c| c != b'>').copied().filter(u8::is_ascii_hexdigit).collect();
            let bytes: Vec<u8> = hex.as_chunks::<2>().0.iter().filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect();
            utf16(bytes.strip_prefix(&[0xFE, 0xFF]).unwrap_or(&bytes), true)
        }
        _ => return None,
    };
    clean(&s)
}

/// "Artist - Title" from a Vorbis comment block (FLAC, Ogg Vorbis, Opus):
/// little-endian lengths, a vendor string, then "KEY=value" fields.
fn vorbis(h: &[u8]) -> Option<String> {
    let at = [&b"\x03vorbis"[..], b"OpusTags"].iter().find_map(|m| h.windows(m.len()).position(|w| w == *m).map(|i| i + m.len())).or_else(|| {
        // FLAC: metadata blocks after "fLaC", type 4 is the comment.
        let mut o = 4;
        while o + 4 <= h.len() {
            let (kind, len) = (h[o] & 0x7F, u32::from_be_bytes([0, h[o + 1], h[o + 2], h[o + 3]]) as usize);
            if kind == 4 {
                return Some(o + 4);
            }
            if h[o] & 0x80 != 0 {
                break;
            }
            o += 4 + len;
        }
        None
    })?;
    let le = |o: usize| Some(u32::from_le_bytes(h.get(o..o + 4)?.try_into().ok()?) as usize);
    let mut o = at + 4 + le(at)?;
    let n = le(o)?;
    o += 4;
    let (mut title, mut artist) = (None, None);
    for _ in 0..n.min(256) {
        let len = le(o)?;
        let f = String::from_utf8_lossy(h.get(o + 4..o + 4 + len)?);
        if let Some((k, v)) = f.split_once('=') {
            match k.to_ascii_uppercase().as_str() {
                "TITLE" => title = Some(v.to_string()),
                "ARTIST" => artist = Some(v.to_string()),
                _ => {}
            }
        }
        o += 4 + len;
    }
    match (artist, title) {
        (Some(a), Some(t)) => clean(&format!("{a} - {t}")),
        (None, Some(t)) => clean(&t),
        _ => None,
    }
}

/// Title and last save of an office document, from its properties entry.
fn office(h: &[u8]) -> Meta {
    let mut o = 0;
    while let Some(i) = h.get(o..).and_then(|r| r.windows(4).position(|w| w == b"PK\x03\x04")) {
        let at = o + i;
        o = at + 4;
        let Some(l) = h.get(at..at + 30) else { break };
        let le16 = |x: usize| u16::from_le_bytes([l[x], l[x + 1]]) as usize;
        let (method, size, nlen, elen) = (le16(8), u32::from_le_bytes(l[18..22].try_into().unwrap()) as usize, le16(26), le16(28));
        let Some(name) = h.get(at + 30..at + 30 + nlen) else { break };
        if name != b"docProps/core.xml" && name != b"meta.xml" {
            continue;
        }
        let data = &h[(at + 30 + nlen + elen).min(h.len())..];
        let xml = match method {
            0 => data.get(..size).map(<[u8]>::to_vec),
            8 => crate::inflate::inflate(data, 1 << 20).map(|x| x.0),
            _ => None,
        };
        let Some(xml) = xml else { break };
        let xml = String::from_utf8_lossy(&xml);
        let tag = |t: &str| {
            let s = xml.find(&format!("<{t}"))?;
            let s = s + xml[s..].find('>')? + 1;
            Some(xml[s..s + xml[s..].find('<')?].trim().to_string())
        };
        return Meta { name: tag("dc:title").as_deref().and_then(clean), time: tag("dcterms:modified").or_else(|| tag("dc:date")).as_deref().and_then(iso), ..Meta::default() };
    }
    Meta::default()
}

/// Title, author and last save of an old Office file (.doc, .xls, .ppt), from
/// its "\x05SummaryInformation" stream. The compound file is read through its
/// FAT (and mini FAT, the stream being small) from `src`; reads beyond `len`
/// or a chain longer than the file are damage, and give nothing.
pub fn ole(src: &mut dyn crate::disk::ReadAt, start: u64, len: u64) -> std::io::Result<Meta> {
    let mut h = [0u8; 512];
    src.read_at(start, &mut h)?;
    let le32 = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let shift = u16::from_le_bytes([h[30], h[31]]);
    if &h[..8] != b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1" || !(9..=12).contains(&shift) {
        return Ok(Meta::default());
    }
    let ss = 1u64 << shift;
    let max = (len / ss + 1) as usize;
    let at = |s: u32| start + ss + s as u64 * ss;
    // The FAT sectors the header lists (enough for any file that fits in 109 of them).
    let fat_secs: Vec<u32> = (0..109).map(|i| le32(&h, 76 + i * 4)).filter(|&s| s < 0xFFFF_FFFA).collect();
    let per = (ss / 4) as u32;
    let mut sec = vec![0u8; ss as usize];
    let mut chain = |src: &mut dyn crate::disk::ReadAt, mut s: u32| -> std::io::Result<Vec<u32>> {
        let mut v = Vec::new();
        while s < 0xFFFF_FFFA && v.len() <= max {
            v.push(s);
            let Some(&f) = fat_secs.get((s / per) as usize) else { break };
            if at(f) + ss > start + len {
                break;
            }
            src.read_at(at(f), &mut sec)?;
            s = le32(&sec, (s % per) as usize * 4);
        }
        Ok(if v.len() > max { Vec::new() } else { v })
    };
    let read = |src: &mut dyn crate::disk::ReadAt, secs: &[u32]| -> std::io::Result<Vec<u8>> {
        let mut out = vec![0u8; secs.len() * ss as usize];
        for (k, &s) in secs.iter().enumerate() {
            if at(s) + ss <= start + len {
                src.read_at(at(s), &mut out[k * ss as usize..(k + 1) * ss as usize])?;
            }
        }
        Ok(out)
    };
    let dir_secs = chain(src, le32(&h, 48))?;
    let dir = read(src, &dir_secs[..dir_secs.len().min(64)])?;
    let name: Vec<u8> = "\u{5}SummaryInformation".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let Some(e) = dir.as_chunks::<128>().0.iter().find(|e| e[..name.len()] == *name && e[66] == 2) else { return Ok(Meta::default()) };
    let (first, size) = (le32(e, 116), (le32(e, 120) as usize).min(64 << 10));
    let stream = if (size as u32) < le32(&h, 56) {
        // A small stream: 64-byte sectors of the root's stream, chained by the mini FAT.
        let root = &dir[..128];
        let c = chain(src, le32(root, 116))?;
        let mini = read(src, &c)?;
        let c = chain(src, le32(&h, 60))?;
        let mfat = read(src, &c)?;
        let (mut out, mut m) = (Vec::new(), first);
        while m < 0xFFFF_FFFA && out.len() < size {
            let Some(b) = mini.get(m as usize * 64..m as usize * 64 + 64) else { break };
            out.extend_from_slice(b);
            m = mfat.get(m as usize * 4..m as usize * 4 + 4).map_or(u32::MAX, |x| le32(x, 0));
        }
        out
    } else {
        let c = chain(src, first)?;
        read(src, &c)?
    };
    Ok(summary(stream.get(..size).unwrap_or(&stream)))
}

/// A SummaryInformation property set: title (2), author (4), last saved (13).
fn summary(b: &[u8]) -> Meta {
    let le32 = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()) as usize);
    let prop = |id: usize| -> Option<&[u8]> {
        let sec = le32(44)?;
        let n = le32(sec + 4)?.min(64);
        (0..n).find_map(|k| (le32(sec + 8 + k * 8)? == id).then(|| le32(sec + 12 + k * 8)).flatten()).and_then(|o| b.get(sec + o..))
    };
    let text = |id| {
        let p = prop(id)?;
        let n = u32::from_le_bytes(p.get(4..8)?.try_into().ok()?) as usize;
        (u32::from_le_bytes(p.get(..4)?.try_into().ok()?) == 0x1E).then(|| p.get(8..8 + n)).flatten().map(|s| s.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect::<String>())
    };
    let time = prop(13).filter(|p| p.len() >= 12 && p[..4] == [0x40, 0, 0, 0]).and_then(|p| {
        let ft = u64::from_le_bytes(p[4..12].try_into().unwrap());
        (ft / 10_000_000).checked_sub(11_644_473_600).filter(|&s| s > 631_152_000).map(|s| UNIX_EPOCH + Duration::from_secs(s))
    });
    let name = match (text(4).filter(|a| !a.trim().is_empty()), text(2).filter(|t| !t.trim().is_empty())) {
        (Some(a), Some(t)) => clean(&format!("{a} - {t}")),
        (None, Some(t)) => clean(&t),
        _ => None,
    };
    Meta { name, time, ..Meta::default() }
}

/// "YYYY-MM-DDTHH:MM:SS" in UTC (a trailing zone or fraction is left out).
fn iso(s: &str) -> Option<SystemTime> {
    let b = s.as_bytes();
    let n = |r: std::ops::Range<usize>| std::str::from_utf8(b.get(r)?).ok()?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1990..2100).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from 1970-01-01 to the civil date (Howard Hinnant's algorithm).
    let (yy, mp) = (if m <= 2 { y - 1 } else { y }, (m + 9) % 12);
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(UNIX_EPOCH + Duration::from_secs((days * 86400 + hh * 3600 + mm * 60 + ss) as u64))
}

/// A name a file can have on Windows: no reserved characters, at most 100 characters.
fn clean(s: &str) -> Option<String> {
    let s: String = s.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).take(100).collect();
    let s = s.trim().trim_end_matches('.').to_string();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_dates_from_headers() {
        let mut jpg = b"\xFF\xD8\xFF\xE1\x00\x40Exif\x00\x00MM\x00\x2A".to_vec();
        jpg.extend_from_slice(b"....2019:04:02 13:05:33\x00");
        assert_eq!(crate::disk::local_time(read("jpg", &jpg).time.unwrap()), "2019-04-02 13:05");
        let frame = |id: &[u8], t: &[u8]| [id, &(t.len() as u32 + 1).to_be_bytes(), &[0, 0, 0], t].concat();
        let body = [frame(b"TPE1", b"Artist"), frame(b"TIT2", b"Song: Live?")].concat();
        let mut mp3 = b"ID3\x03\x00\x00".to_vec();
        mp3.extend_from_slice(&[0, 0, 0, body.len() as u8]);
        mp3.extend_from_slice(&body);
        assert_eq!(read("mp3", &mp3).name.as_deref(), Some("Artist - Song_ Live_"));
        let mut mp4 = b"\x00\x00\x00\x6Cmvhd\x00\x00\x00\x00".to_vec();
        mp4.extend_from_slice(&(2_082_844_800u32 + 1_700_000_000).to_be_bytes());
        mp4.extend_from_slice(&[0; 8]);
        assert_eq!(read("mp4", &mp4).time, Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)));
        assert_eq!(read("pdf", b"%PDF-1.4 << /Title (Annual \\(draft\\) report) >>").name.as_deref(), Some("Annual (draft) report"));
        assert_eq!(read("pdf", b"%PDF-1.4 << /Title <FEFF00480069> >>").name.as_deref(), Some("Hi"));
        assert_eq!(read("zip", b"PK"), Meta::default());

        let field = |f: &str| [&(f.len() as u32).to_le_bytes()[..], f.as_bytes()].concat();
        let comment = [field("vendor"), 2u32.to_le_bytes().to_vec(), field("title=Night Drive"), field("ARTIST=Band")].concat();
        let flac = [&b"fLaC\x00\x00\x00\x22"[..], &[0; 34], &[0x84, 0, 0, comment.len() as u8], &comment].concat();
        assert_eq!(read("flac", &flac).name.as_deref(), Some("Band - Night Drive"));
        let ogg = [&b"OggS....\x03vorbis"[..], &comment].concat();
        assert_eq!(read("ogg", &ogg).name.as_deref(), Some("Band - Night Drive"));

        // A docx whose properties are stored and an odt whose are deflated (a
        // stored block, the inflater reads it the same way).
        let core = b"<cp:coreProperties><dc:title>Q3 plan</dc:title><dcterms:modified xsi:type=\"x\">2024-03-05T10:20:30Z</dcterms:modified></cp:coreProperties>";
        let local = |name: &[u8], method: u16, data: &[u8]| [&b"PK\x03\x04\x14\x00\x00\x00"[..], &method.to_le_bytes(), &[0; 8], &(data.len() as u32).to_le_bytes(), &(data.len() as u32).to_le_bytes(), &(name.len() as u16).to_le_bytes(), &[0, 0], name, data].concat();
        let docx = [local(b"[Content_Types].xml", 0, b"<Types/>"), local(b"docProps/core.xml", 0, core)].concat();
        let m = read("docx", &docx);
        assert_eq!(m.name.as_deref(), Some("Q3 plan"));
        assert_eq!(m.time, Some(UNIX_EPOCH + Duration::from_secs(1_709_634_030)));
        let meta = b"<office:meta><dc:title>Notes</dc:title><dc:date>2001-02-03T04:05:06.5</dc:date></office:meta>";
        let packed = [&[1u8][..], &(meta.len() as u16).to_le_bytes(), &(!(meta.len() as u16)).to_le_bytes(), meta].concat();
        let m = read("odt", &[local(b"mimetype", 0, b"application/vnd.oasis.opendocument.text"), local(b"meta.xml", 8, &packed)].concat());
        assert_eq!((m.name.as_deref(), m.time), (Some("Notes"), Some(UNIX_EPOCH + Duration::from_secs(981_173_106))));

        // An old Word file: its summary in the mini stream, title, author, last save.
        let prop_str = |t: &str| {
            let mut v = [&0x1Eu32.to_le_bytes()[..], &(t.len() as u32 + 1).to_le_bytes(), t.as_bytes(), &[0]].concat();
            v.resize(v.len().next_multiple_of(4), 0);
            v
        };
        let ft = (1_700_000_000u64 + 11_644_473_600) * 10_000_000;
        let props = [prop_str("Budget"), prop_str("Kata"), [&0x40u32.to_le_bytes()[..], &ft.to_le_bytes()].concat()];
        let mut sec = Vec::new();
        let mut off = 8 + 8 * props.len();
        for (id, p) in [2u32, 4, 13].iter().zip(&props) {
            sec.extend_from_slice(&id.to_le_bytes());
            sec.extend_from_slice(&(off as u32).to_le_bytes());
            off += p.len();
        }
        let sec = [&(off as u32).to_le_bytes()[..], &(props.len() as u32).to_le_bytes(), &sec, &props.concat()].concat();
        let mut sum = vec![0u8; 48];
        sum[..2].copy_from_slice(&[0xFE, 0xFF]);
        sum[24..28].copy_from_slice(&1u32.to_le_bytes());
        sum[44..48].copy_from_slice(&48u32.to_le_bytes());
        sum.extend_from_slice(&sec);
        let mut f = vec![0u8; 512 * 5];
        f[..8].copy_from_slice(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1");
        f[30] = 9;
        f[32] = 6;
        f[48..52].copy_from_slice(&1u32.to_le_bytes());
        f[56..60].copy_from_slice(&4096u32.to_le_bytes());
        f[60..64].copy_from_slice(&2u32.to_le_bytes());
        f[76..80].copy_from_slice(&0u32.to_le_bytes());
        f[80..512].fill(0xFF);
        let put = |f: &mut Vec<u8>, at: usize, v: u32| f[at..at + 4].copy_from_slice(&v.to_le_bytes());
        // Sector k at 512 + 512 k: FAT, directory, mini FAT, mini stream.
        for (k, v) in [0xFFFF_FFFDu32, 0xFFFF_FFFE, 0xFFFF_FFFE, 0xFFFF_FFFE].into_iter().enumerate() {
            put(&mut f, 512 + k * 4, v);
        }
        let entry = |f: &mut Vec<u8>, i: usize, name: &str, kind: u8, first: u32, size: u32| {
            let at = 1024 + i * 128;
            let n: Vec<u8> = name.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()).collect();
            f[at..at + n.len()].copy_from_slice(&n);
            f[at + 64..at + 66].copy_from_slice(&(n.len() as u16).to_le_bytes());
            f[at + 66] = kind;
            f[at + 116..at + 120].copy_from_slice(&first.to_le_bytes());
            f[at + 120..at + 124].copy_from_slice(&size.to_le_bytes());
        };
        let mini_n = sum.len().div_ceil(64);
        entry(&mut f, 0, "Root Entry", 5, 3, (mini_n * 64) as u32);
        entry(&mut f, 1, "\u{5}SummaryInformation", 2, 0, sum.len() as u32);
        for m in 0..mini_n {
            put(&mut f, 1536 + m * 4, if m + 1 == mini_n { 0xFFFF_FFFE } else { m as u32 + 1 });
        }
        f[2048..2048 + sum.len()].copy_from_slice(&sum);
        let len = f.len() as u64;
        let m = ole(&mut crate::disk::Src::new(std::io::Cursor::new(f)), 0, len).unwrap();
        assert_eq!((m.name.as_deref(), m.time), (Some("Kata - Budget"), Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))));
    }
}
