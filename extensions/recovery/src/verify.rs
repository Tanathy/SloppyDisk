//! A carved find checked by its own structure: a PNG's chunk CRCs and image
//! data (inflated to exactly the rows its header asks for), a JPEG's
//! marker segments and scan data, a ZIP's central directory, a PDF's
//! cross-reference, a GIF's blocks, a RIFF file's chunks (WAV, AVI, WebP), an
//! MP4's boxes (its index, moov, among them), a BMP's pixel rows. A find
//! that fails is shown as damaged (overwritten in part, or a fragment). Kinds
//! with nothing to check are left as found.

use crate::disk::ReadAt;
use std::io;

/// Some(true): the find holds together; Some(false): it does not; None: no check.
pub fn check(src: &mut dyn ReadAt, ext: &str, start: u64, len: u64) -> io::Result<Option<bool>> {
    Ok(match ext {
        "png" => Some(png(src, start, len)?),
        "jpg" => Some(jpeg(src, start, len)?),
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "odg" | "epub" | "apk" | "jar" | "3mf" | "xd" | "idml" | "kra" | "ora" => Some(zip(src, start, len)?),
        "pdf" | "ai" => Some(pdf(src, start, len)?),
        "gif" => Some(gif(src, start, len)?),
        "wav" => Some(riff(src, start, len, &[b"fmt ", b"data"])?),
        "avi" => Some(riff(src, start, len, &[b"LIST"])?),
        "webp" => Some(riff(src, start, len, &[])?),
        "mp4" | "mov" | "m4a" | "m4v" | "3gp" => Some(mp4(src, start, len)?),
        "bmp" => bmp(src, start, len)?,
        _ => None,
    })
}

pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            *v = (0..8).fold(i as u32, |c, _| if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 });
        }
        t
    });
    !data.iter().fold(!crc, |c, &b| t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8))
}

/// Every chunk's CRC (over its type and data) up to IEND, then the image data:
/// a whole chunk missing (a gap on a chunk boundary) keeps every CRC right but
/// leaves the inflated rows short.
fn png(src: &mut dyn ReadAt, start: u64, len: u64) -> io::Result<bool> {
    let mut at = 8u64;
    let mut buf = Vec::new();
    let (mut ihdr, mut idat) = (None, Vec::new());
    while at + 12 <= len {
        let mut h = [0u8; 8];
        src.read_at(start + at, &mut h)?;
        let n = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        if at + 12 + n > len {
            return Ok(false);
        }
        buf.resize(n as usize + 8, 0);
        src.read_at(start + at + 4, &mut buf)?;
        let (body, want) = buf.split_at(n as usize + 4);
        if crc32(0, body) != u32::from_be_bytes(want.try_into().unwrap()) {
            return Ok(false);
        }
        match &h[4..8] {
            b"IEND" => return Ok(ihdr.is_some_and(|h: [u8; 13]| png_rows(&h, &idat))),
            b"IHDR" if n == 13 => ihdr = Some(body[4..].try_into().unwrap()),
            b"IDAT" if idat.len() < IDAT_MAX => idat.extend_from_slice(&body[4..]),
            _ => {}
        }
        at += 12 + n;
    }
    Ok(false)
}

/// Past this much image data the rows are not inflated, the CRCs alone decide.
const IDAT_MAX: usize = 64 << 20;

/// The image data inflates to the filtered rows IHDR describes (each
/// Adam7 pass its own rows), every row led by a known filter.
fn png_rows(h: &[u8; 13], idat: &[u8]) -> bool {
    let be = |o: usize| u32::from_be_bytes(h[o..o + 4].try_into().unwrap()) as u64;
    let (w, hgt, depth) = (be(0), be(4), h[8] as u64);
    let Some(ch) = [1, 0, 3, 1, 2, 0, 4].get(h[9] as usize).copied().filter(|&c| c > 0) else { return false };
    let passes: &[(u64, u64, u64, u64)] =
        if h[12] == 1 { &[(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)] } else { &[(0, 0, 1, 1)] };
    let rows: Vec<(u64, u64)> = passes
        .iter()
        .map(|&(x, y, dx, dy)| ((w + dx - 1 - x) / dx, (hgt + dy - 1 - y) / dy))
        .filter(|&(pw, ph)| pw > 0 && ph > 0)
        .map(|(pw, ph)| ((pw * ch * depth).div_ceil(8) + 1, ph))
        .collect();
    let size: u64 = rows.iter().map(|(r, n)| r * n).sum();
    if idat.len() >= IDAT_MAX || size > 4 * IDAT_MAX as u64 {
        return true;
    }
    // Inflating stops at the rows' size: what follows is never decoded.
    let Some(raw) = crate::inflate::unzlib(idat, size as usize) else { return false };
    if raw.len() as u64 != size {
        return false;
    }
    let mut at = 0usize;
    rows.iter().all(|&(r, n)| {
        (0..n).all(|_| {
            let ok = raw[at] <= 4;
            at += r as usize;
            ok
        })
    })
}

/// The marker segments from SOI to the first SOS each say their length and
/// the next one starts where it says; the file ends with EOI.
fn jpeg(src: &mut dyn ReadAt, start: u64, len: u64) -> io::Result<bool> {
    let mut end = [0u8; 2];
    src.read_at(start + len - 2, &mut end)?;
    if end != [0xFF, 0xD9] {
        return Ok(false);
    }
    let mut at = 2u64;
    while at + 4 <= len {
        let mut m = [0u8; 4];
        src.read_at(start + at, &mut m)?;
        if m[0] != 0xFF {
            return Ok(false);
        }
        match m[1] {
            0xDA => {
                // The scan data itself: a block from another file in it does not decode.
                if len > 64 << 20 {
                    return Ok(true);
                }
                let mut b = vec![0u8; len as usize];
                src.read_at(start, &mut b)?;
                return Ok(guirust::image::Image::jpeg_whole(&b));
            }
            // Fill bytes, and markers without a length.
            0xFF => at += 1,
            0x01 | 0xD0..=0xD7 => at += 2,
            0xC0..=0xFE => at += 2 + u16::from_be_bytes([m[2], m[3]]) as u64,
            _ => return Ok(false),
        }
    }
    Ok(false)
}

/// A find in two fragments around another file's clusters: (where the foreign
/// stretch starts in the file, its length, the file's length without it).
pub fn split(src: &mut dyn ReadAt, ext: &str, start: u64, limit: u64) -> io::Result<Option<(u64, u64, u64)>> {
    match ext {
        "jpg" => jpeg_split(src, start, limit),
        "png" => png_split(src, start, limit),
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "odg" | "epub" | "apk" | "jar" | "3mf" | "xd" | "idml" | "kra" | "ora" => zip_split(src, start, limit),
        _ => Ok(None),
    }
}

/// A PNG chunk header: a sane length and a type of four letters.
fn png_head(h: &[u8]) -> bool {
    h.len() >= 8 && u32::from_be_bytes(h[..4].try_into().unwrap()) < 1 << 31 && h[4..8].iter().all(u8::is_ascii_alphabetic)
}

/// The chunks from `at` to IEND each match their CRC: where IEND ends.
fn png_chunks(d: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let h = d.get(at..at + 8)?;
        let n = u32::from_be_bytes(h[..4].try_into().unwrap()) as usize;
        let body = d.get(at + 4..at + 8 + n)?;
        if crc32(0, body).to_be_bytes() != *d.get(at + 8 + n..at + 12 + n)? {
            return None;
        }
        at += 12 + n;
        if &h[4..8] == b"IEND" {
            return Some(at);
        }
    }
}

/// A PNG whose first chunk failing its CRC straddles a foreign stretch: the
/// stretch starts on a cluster inside that chunk, and ends on the cluster
/// where the chunk's rest matches its CRC, followed by a chunk header and
/// chunks whole to IEND.
fn png_split(src: &mut dyn ReadAt, start: u64, limit: u64) -> io::Result<Option<(u64, u64, u64)>> {
    let n = limit.min(SPLIT_MAX) as usize;
    let mut d = vec![0u8; n];
    src.read_at(start, &mut d)?;
    let mut c = 8;
    // The first chunk whose data does not match its CRC.
    loop {
        let Some(h) = d.get(c..c + 8).filter(|h| png_head(h)) else { return Ok(None) };
        let len = u32::from_be_bytes(h[..4].try_into().unwrap()) as usize;
        match d.get(c + 4..c + 12 + len) {
            Some(b) if crc32(0, &b[..len + 4]).to_be_bytes() == b[len + 4..] => {
                if &h[4..8] == b"IEND" {
                    return Ok(None);
                }
                c += 12 + len;
            }
            _ => break,
        }
    }
    let len = u32::from_be_bytes(d[c..c + 4].try_into().unwrap()) as usize;
    let end = c + 12 + len;
    let cluster = CLUSTER as usize;
    let mut a = ((start as usize + c + 8).next_multiple_of(cluster)) - start as usize;
    while a < end && a < n {
        let pre = crc32(0, &d[c + 4..a]);
        let rest = end - a;
        let mut b = a + cluster;
        while b + rest + 8 <= n {
            let e = b + rest;
            if png_head(&d[e..e + 8]) && crc32(pre, &d[b..e - 4]).to_be_bytes() == d[e - 4..e] {
                if let Some(f) = png_chunks(&d, e) {
                    return Ok(Some((a as u64, (b - a) as u64, (a + f - b) as u64)));
                }
            }
            b += cluster;
        }
        a += cluster;
    }
    Ok(None)
}

/// A ZIP whose central directory lies further on than it says: the difference
/// is the foreign stretch's length. The local headers it names after the
/// stretch are that much later; the stretch starts on a cluster inside the
/// entry before the first of them, where that entry's data matches its CRC.
fn zip_split(src: &mut dyn ReadAt, start: u64, limit: u64) -> io::Result<Option<(u64, u64, u64)>> {
    let n = limit.min(SPLIT_MAX) as usize;
    let mut d = vec![0u8; n];
    src.read_at(start, &mut d)?;
    let le16 = |b: &[u8], o: usize| b.get(o..o + 2).map_or(0, |x| u16::from_le_bytes([x[0], x[1]]) as usize);
    let le32 = |b: &[u8], o: usize| b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()) as usize);
    let Some(e) = d.windows(4).position(|w| w == b"PK\x05\x06") else { return Ok(None) };
    let (count, size, off) = (le16(&d, e + 10), le32(&d, e + 12), le32(&d, e + 16));
    let Some(cd_at) = e.checked_sub(size) else { return Ok(None) };
    let Some(g) = cd_at.checked_sub(off).filter(|&g| g > 0 && g % 512 == 0) else { return Ok(None) };
    let end = e + 22 + le16(&d, e + 20);
    // The entries by offset: (local header, method, crc, packed, size).
    let mut ents = Vec::new();
    let mut at = cd_at;
    for _ in 0..count {
        let Some(h) = d.get(at..at + 46).filter(|h| &h[..4] == b"PK\x01\x02") else { return Ok(None) };
        ents.push((le32(h, 42), le16(h, 10), le32(h, 16), le32(h, 20), le32(h, 24)));
        at += 46 + le16(h, 28) + le16(h, 30) + le16(h, 32);
    }
    ents.sort_unstable();
    let moved = ents.iter().position(|x| d.get(x.0..x.0 + 4) != Some(b"PK\x03\x04")).unwrap_or(ents.len());
    if moved == 0 || ents[moved..].iter().any(|x| d.get(x.0 + g..x.0 + g + 4) != Some(b"PK\x03\x04")) {
        return Ok(None);
    }
    let (local, method, crc, packed, size) = ents[moved - 1];
    let data = local + 30 + le16(&d, local + 26) + le16(&d, local + 28);
    let stop = ents.get(moved).map_or(off, |x| x.0);
    if !matches!(method, 0 | 8) || size > 64 << 20 || data + packed > stop {
        return Ok(None);
    }
    let cluster = CLUSTER as usize;
    let mut a = (start as usize + data + 1).next_multiple_of(cluster) - start as usize;
    while a <= stop && a + g <= n {
        let p = [&d[data..a.min(data + packed)], d.get(a + g..data + packed + g).unwrap_or(&[])].concat();
        let got = if method == 0 { Some(p) } else { crate::inflate::inflate(&p, size).map(|x| x.0) };
        if got.is_some_and(|x| x.len() == size && crc32(0, &x) as usize == crc) {
            return Ok(Some((a as u64, g as u64, (end - g) as u64)));
        }
        a += cluster;
    }
    Ok(None)
}

/// A JPEG's two-fragment form (another file's clusters in its middle) read at most.
const SPLIT_MAX: u64 = 8 << 20;
/// The clusters the gap is placed on.
const CLUSTER: u64 = 4096;

/// An 0xFF in scan data must be stuffed (00), a restart marker or the end.
fn bad_ff(b: &[u8]) -> Option<usize> {
    b.windows(2).position(|w| w[0] == 0xFF && !matches!(w[1], 0x00 | 0xD0..=0xD7 | 0xD9 | 0xFF))
}

/// A JPEG broken by a foreign stretch: where the stretch starts in the file,
/// how long it is, and the file's length without it. The stretch starts on a
/// cluster at most 8 back from the first byte scan data cannot hold, and ends
/// on a cluster that starts scan data again; the pair that decodes whole wins.
fn jpeg_split(src: &mut dyn ReadAt, start: u64, limit: u64) -> io::Result<Option<(u64, u64, u64)>> {
    let n = limit.min(SPLIT_MAX) as usize;
    let mut d = vec![0u8; n];
    src.read_at(start, &mut d)?;
    // The scan data's start: past the header segments and the SOS segment.
    let mut at = 2;
    let sos = loop {
        let Some(m) = d.get(at..at + 4) else { return Ok(None) };
        if m[0] != 0xFF {
            return Ok(None);
        }
        let seg = 2 + u16::from_be_bytes([m[2], m[3]]) as usize;
        match m[1] {
            0xDA => break at + seg,
            0xFF => at += 1,
            0xC0..=0xFE => at += seg,
            _ => return Ok(None),
        }
    };
    let Some(p) = d.get(sos..).and_then(bad_ff).map(|p| p + sos) else { return Ok(None) };
    // Clusters by the disk's offsets, as the file system laid them.
    let first = |x: u64| (start + x).next_multiple_of(CLUSTER) - start;
    let heads: Vec<usize> = (0..8u64).filter_map(|k| ((start + p as u64) / CLUSTER).checked_sub(k).map(|c| (c * CLUSTER).saturating_sub(start) as usize)).filter(|&a| a > sos).collect();
    let mut tails = Vec::new();
    let mut b = first(p as u64 + 1) as usize;
    while b + 2 < n && tails.len() < 16 {
        let next = &d[b..(b + CLUSTER as usize).min(n)];
        if bad_ff(&d[b.saturating_sub(CLUSTER as usize)..b]).is_some() && bad_ff(next).is_none() {
            tails.push(b);
        }
        b += CLUSTER as usize;
    }
    // Restart markers number their intervals 0-7 in turn: the one before the
    // gap and the one after it are neighbours, which most pairs are not.
    let rst = |b: &[u8], last: bool| {
        let mut it = b.windows(2).enumerate().filter(|(_, w)| w[0] == 0xFF && (0xD0..=0xD7).contains(&w[1])).map(|(_, w)| w[1] & 7);
        if last { it.next_back() } else { it.next() }
    };
    for &b in &tails {
        let Some(e) = d[b..].windows(2).position(|w| w == [0xFF, 0xD9]).map(|e| b + e + 2) else { continue };
        let after = rst(&d[b..e], false);
        for &a in &heads {
            if let (Some(n), Some(m)) = (rst(&d[sos..a], true), after) {
                if m != (n + 1) & 7 {
                    continue;
                }
            }
            let whole = [&d[..a], &d[b..e]].concat();
            if guirust::image::Image::jpeg_whole(&whole) {
                return Ok(Some((a as u64, (b - a) as u64, (a + e - b) as u64)));
            }
        }
    }
    Ok(None)
}

/// Header, screen descriptor and colour table, then extension and image
/// blocks (each a row of sized sub-blocks) up to the trailer, the last byte.
fn gif(src: &mut dyn ReadAt, start: u64, len: u64) -> io::Result<bool> {
    if !(14..=32 << 20).contains(&len) {
        return Ok(false);
    }
    let mut d = vec![0u8; len as usize];
    src.read_at(start, &mut d)?;
    let table = |flags: u8| if flags & 0x80 != 0 { 3usize << ((flags & 7) + 1) } else { 0 };
    let mut at = 13 + table(d[10]);
    // Sub-blocks: a size byte, that many bytes; a zero size ends them.
    let subs = |d: &[u8], mut at: usize| -> Option<usize> {
        loop {
            let n = *d.get(at)? as usize;
            at += 1 + n;
            if n == 0 {
                return Some(at);
            }
        }
    };
    loop {
        let Some(&kind) = d.get(at) else { return Ok(false) };
        let next = match kind {
            0x3B => return Ok(at + 1 == d.len()),
            0x21 => subs(&d, at + 2),
            0x2C => d.get(at + 9).and_then(|&f| subs(&d, at + 10 + table(f) + 1)),
            _ => None,
        };
        match next {
            Some(n) => at = n,
            None => return Ok(false),
        }
    }
}

/// A RIFF file's chunks follow each other (padded to even) to its end, and
/// hold the chunks its kind needs.
fn riff(src: &mut dyn ReadAt, start: u64, len: u64, need: &[&[u8; 4]]) -> io::Result<bool> {
    let mut at = 12u64;
    let mut seen = Vec::new();
    while at + 8 <= len {
        let mut h = [0u8; 8];
        src.read_at(start + at, &mut h)?;
        if !h[..4].iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
            return Ok(false);
        }
        seen.push([h[0], h[1], h[2], h[3]]);
        let n = u32::from_le_bytes(h[4..8].try_into().unwrap()) as u64;
        at += 8 + n + (n & 1);
    }
    // The last chunk's pad byte may be missing.
    Ok((at == len || at == len + 1) && need.iter().all(|k| seen.contains(k)))
}

/// The boxes follow each other to the end, and the index (moov) is among them:
/// a recording cut short has none.
fn mp4(src: &mut dyn ReadAt, start: u64, len: u64) -> io::Result<bool> {
    let mut at = 0u64;
    let mut moov = false;
    while at + 8 <= len {
        let mut b = [0u8; 16];
        src.read_at(start + at, &mut b[..(len - at).min(16) as usize])?;
        let mut n = u32::from_be_bytes(b[..4].try_into().unwrap()) as u64;
        if n == 1 {
            n = u64::from_be_bytes(b[8..16].try_into().unwrap());
        } else if n == 0 {
            n = len - at;
        }
        if n < 8 {
            return Ok(false);
        }
        moov |= &b[4..8] == b"moov";
        at += n;
    }
    Ok(at == len && moov)
}

/// An uncompressed BMP's pixel rows fit in the file; compressed ones are not checked.
fn bmp(src: &mut dyn ReadAt, start: u64, len: u64) -> io::Result<Option<bool>> {
    let mut h = [0u8; 34];
    if len < 34 {
        return Ok(Some(false));
    }
    src.read_at(start, &mut h)?;
    let le32 = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap()) as u64;
    if le32(14) < 40 || le32(30) != 0 {
        return Ok(None);
    }
    let (w, hgt, bpp) = (le32(18), (le32(22) as u32 as i32).unsigned_abs() as u64, u16::from_le_bytes([h[28], h[29]]) as u64);
    let row = (w * bpp).div_ceil(32) * 4;
    Ok(Some(le32(10) + row * hgt <= len))
}

/// The end record's central directory lies inside the find, each of its entries
/// points at a local header, and their data matches their CRC.
fn zip(src: &mut dyn ReadAt, start: u64, len: u64) -> io::Result<bool> {
    // The end record is 22 bytes plus a comment of up to 64 KiB.
    let tail = len.min(22 + 65535);
    let mut t = vec![0u8; tail as usize];
    src.read_at(start + len - tail, &mut t)?;
    let Some(e) = t.windows(4).rposition(|w| w == b"PK\x05\x06") else { return Ok(false) };
    let Some(r) = t.get(e..e + 22) else { return Ok(false) };
    let le16 = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
    let le32 = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
    let (count, size, off) = (le16(r, 10), le32(r, 12), le32(r, 16));
    // ZIP64 keeps the true values elsewhere; its structure is not checked here.
    if count == 0xFFFF || off == 0xFFFF_FFFF {
        return Ok(true);
    }
    if off + size > len || size > 64 << 20 {
        return Ok(false);
    }
    let mut cd = vec![0u8; size as usize];
    src.read_at(start + off, &mut cd)?;
    let mut at = 0usize;
    // Packed bytes read for CRC checks: a big archive is checked in its first entries.
    let mut budget: u64 = 64 << 20;
    for _ in 0..count {
        let Some(h) = cd.get(at..at + 46) else { return Ok(false) };
        if &h[..4] != b"PK\x01\x02" {
            return Ok(false);
        }
        let local = le32(h, 42);
        let mut lh = [0u8; 30];
        if local + 30 > len {
            return Ok(false);
        }
        src.read_at(start + local, &mut lh)?;
        if &lh[..4] != b"PK\x03\x04" {
            return Ok(false);
        }
        // The entry's data against its CRC: stored or deflated, not encrypted,
        // and within what this check reads in all.
        let (method, crc, packed, size) = (le16(h, 10), le32(h, 16), le32(h, 20), le32(h, 24));
        let data = local + 30 + le16(&lh, 26) + le16(&lh, 28);
        if le16(h, 8) & 1 == 0 && matches!(method, 0 | 8) && packed <= budget && size <= 64 << 20 {
            if data + packed > len {
                return Ok(false);
            }
            budget -= packed;
            let mut d = vec![0u8; packed as usize];
            src.read_at(start + data, &mut d)?;
            let got = if method == 0 { Some(d) } else { crate::inflate::inflate(&d, size as usize).map(|x| x.0) };
            if got.is_none_or(|x| x.len() as u64 != size || crc32(0, &x) as u64 != crc) {
                return Ok(false);
            }
        }
        at += 46 + (le16(h, 28) + le16(h, 30) + le16(h, 32)) as usize;
    }
    Ok(true)
}

/// The last `startxref` points at a cross-reference table or stream.
fn pdf(src: &mut dyn ReadAt, start: u64, len: u64) -> io::Result<bool> {
    let tail = len.min(2048);
    let mut t = vec![0u8; tail as usize];
    src.read_at(start + len - tail, &mut t)?;
    let Some(i) = t.windows(9).rposition(|w| w == b"startxref") else { return Ok(false) };
    let digits: String = t[i + 9..].iter().skip_while(|c| c.is_ascii_whitespace()).take_while(|c| c.is_ascii_digit()).map(|&c| c as char).collect();
    let Ok(off) = digits.parse::<u64>() else { return Ok(false) };
    if off + 4 > len {
        return Ok(false);
    }
    let mut x = [0u8; 32];
    let n = (len - off).min(32) as usize;
    src.read_at(start + off, &mut x[..n])?;
    // "xref" or "12 0 obj" (a cross-reference stream).
    Ok(x.starts_with(b"xref") || x[..n].windows(3).any(|w| w == b"obj"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::Src;

    fn chk(ext: &str, f: &[u8]) -> Option<bool> {
        check(&mut Src::new(io::Cursor::new(f.to_vec())), ext, 0, f.len() as u64).unwrap()
    }

    /// Raw data as a zlib stream of stored blocks.
    fn stored(raw: &[u8]) -> Vec<u8> {
        let mut z = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = raw.chunks(0xFFFF).collect();
        for (i, b) in blocks.iter().enumerate() {
            z.push((i + 1 == blocks.len()) as u8);
            z.extend_from_slice(&(b.len() as u16).to_le_bytes());
            z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
            z.extend_from_slice(b);
        }
        z.extend_from_slice(&[0; 4]);
        z
    }

    fn png_file() -> Vec<u8> {
        let chunk = |ty: &[u8], d: &[u8]| [&(d.len() as u32).to_be_bytes()[..], ty, d, &crc32(0, &[ty, d].concat()).to_be_bytes()].concat();
        [&b"\x89PNG\r\n\x1a\n"[..], &chunk(b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 1, 8, 0, 0, 0, 0]), &chunk(b"IDAT", &stored(&[0, 7, 9])), &chunk(b"IEND", b"")].concat()
    }

    /// A JPEG laid in two fragments with another file's cluster between them
    /// (made by an encoder, 7372 bytes): the gap found, the joined file whole.
    #[test]
    fn jpeg_in_two_fragments() {
        let jpg = include_bytes!("../testdata/frag.jpg");
        let mut d = vec![0u8; 24 << 10];
        let mut x = 1u32;
        for b in &mut d[12 << 10..16 << 10] {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *b = (x >> 16) as u8;
        }
        d[8 << 10..12 << 10].copy_from_slice(&jpg[..4096]);
        d[16 << 10..(16 << 10) + jpg.len() - 4096].copy_from_slice(&jpg[4096..]);
        let mut src = Src::new(io::Cursor::new(d.clone()));
        assert_eq!(split(&mut src, "jpg", 8 << 10, 16 << 10).unwrap(), Some((4096, 4096, jpg.len() as u64)));
        // Found by carving: the length without the gap, and checked.
        type Find = (u64, u64, Option<bool>, Option<(u64, u64)>);
        struct Got(Vec<Find>);
        impl crate::carve::Sink for Got {
            fn progress(&mut self, _: u64) -> bool {
                false
            }
            fn chunk(&mut self, _: &mut dyn ReadAt, _: u64, _: &[u8]) -> io::Result<()> {
                Ok(())
            }
            fn found(&mut self, ext: &'static str, start: u64, len: u64, m: crate::meta::Meta) -> bool {
                if ext == "jpg" {
                    self.0.push((start, len, m.checked, m.gap));
                }
                true
            }
        }
        let mut got = Got(Vec::new());
        let want = vec![true; crate::sigs::sigs().len()];
        crate::carve::carve(&mut src, 0, d.len() as u64, &want, &mut got).unwrap();
        assert_eq!(got.0, [(8 << 10, jpg.len() as u64, Some(true), Some((4096, 4096)))]);
        // Whole and in one piece, it needs no split.
        assert_eq!(chk("jpg", jpg), Some(true));
        // With restart markers (every 4 blocks), which narrow the pairs tried.
        let jpg = include_bytes!("../testdata/rst.jpg");
        d[16 << 10..].fill(0);
        d[8 << 10..12 << 10].copy_from_slice(&jpg[..4096]);
        d[16 << 10..(16 << 10) + jpg.len() - 4096].copy_from_slice(&jpg[4096..]);
        assert_eq!(split(&mut Src::new(io::Cursor::new(d)), "jpg", 8 << 10, 16 << 10).unwrap(), Some((4096, 4096, jpg.len() as u64)));
    }

    /// A PNG whose data chunk runs over another file's two clusters: the rest
    /// of the chunk found by its CRC, the file whole to IEND without the gap.
    #[test]
    fn png_in_two_fragments() {
        let chunk = |ty: &[u8], d: &[u8]| [&(d.len() as u32).to_be_bytes()[..], ty, d, &crc32(0, &[ty, d].concat()).to_be_bytes()].concat();
        let mut x = 7u32;
        let mut noise = |n: usize| {
            (0..n)
                .map(|_| {
                    x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (x >> 16) as u8
                })
                .collect::<Vec<u8>>()
        };
        let mut rows = noise(10000);
        rows.iter_mut().step_by(100).for_each(|f| *f %= 5);
        let png = [&b"\x89PNG\r\n\x1a\n"[..], &chunk(b"IHDR", &[0, 0, 0, 99, 0, 0, 0, 100, 8, 0, 0, 0, 0]), &chunk(b"IDAT", &stored(&rows)), &chunk(b"IEND", b"")].concat();
        let mut d = vec![0u8; 40 << 10];
        d[4 << 10..8 << 10].copy_from_slice(&png[..4096]);
        d[8 << 10..16 << 10].copy_from_slice(&noise(8192));
        d[16 << 10..(16 << 10) + png.len() - 4096].copy_from_slice(&png[4096..]);
        let mut src = Src::new(io::Cursor::new(d.clone()));
        assert_eq!(check(&mut src, "png", 4 << 10, png.len() as u64 + 8192).unwrap(), Some(false));
        assert_eq!(split(&mut src, "png", 4 << 10, 36 << 10).unwrap(), Some((4096, 8192, png.len() as u64)));
        // The chunk's CRC broken as well: nothing to join.
        d[(16 << 10) + 100] ^= 1;
        assert_eq!(split(&mut Src::new(io::Cursor::new(d)), "png", 4 << 10, 36 << 10).unwrap(), None);
    }

    /// A ZIP with two clusters of another file in its second entry: the gap's
    /// length from the central directory's place, its start from that entry's CRC.
    #[test]
    fn zip_in_two_fragments() {
        let mut x = 3u32;
        let mut noise = |n: usize| {
            (0..n)
                .map(|_| {
                    x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (x >> 16) as u8
                })
                .collect::<Vec<u8>>()
        };
        let files: [(&str, Vec<u8>); 3] = [("a.txt", b"first".to_vec()), ("big.bin", noise(9000)), ("c.txt", b"last".to_vec())];
        let (mut z, mut cd) = (Vec::new(), Vec::new());
        for (name, data) in &files {
            let crc = crc32(0, data).to_le_bytes();
            let len = (data.len() as u32).to_le_bytes();
            let common = [&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0][..], &crc, &len, &len, &(name.len() as u16).to_le_bytes(), &[0, 0]].concat();
            cd.extend([&b"PK\x01\x02\x14\x00"[..], &common, &[0; 6], &[0; 4], &(z.len() as u32).to_le_bytes(), name.as_bytes()].concat());
            z.extend([&b"PK\x03\x04"[..], &common, name.as_bytes(), data].concat());
        }
        let off = z.len() as u32;
        z.extend(&cd);
        z.extend([&b"PK\x05\x06\0\0\0\0\x03\0\x03\0"[..], &(cd.len() as u32).to_le_bytes(), &off.to_le_bytes(), &[0, 0]].concat());
        assert_eq!(chk("zip", &z), Some(true));
        let mut d = vec![0u8; 40 << 10];
        d[4 << 10..8 << 10].copy_from_slice(&z[..4096]);
        d[8 << 10..16 << 10].copy_from_slice(&noise(8192));
        d[16 << 10..(16 << 10) + z.len() - 4096].copy_from_slice(&z[4096..]);
        let mut src = Src::new(io::Cursor::new(d.clone()));
        assert_eq!(split(&mut src, "zip", 4 << 10, 36 << 10).unwrap(), Some((4096, 8192, z.len() as u64)));
        // The entry's data broken after the gap too: nothing to join.
        d[(16 << 10) + 10] ^= 1;
        assert_eq!(split(&mut Src::new(io::Cursor::new(d)), "zip", 4 << 10, 36 << 10).unwrap(), None);
    }

    /// GIF, RIFF, MP4 and BMP finds: whole ones pass, broken ones fail.
    #[test]
    fn more_kinds_checked() {
        let gif = [&b"GIF89a\x01\x00\x01\x00\x80\x00\x00"[..], &[0, 0, 0, 255, 255, 255], b"\x21\xF9\x04\x01\x00\x00\x00\x00", b"\x2C\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3B"].concat();
        assert_eq!(chk("gif", &gif), Some(true));
        let mut bad = gif.clone();
        bad[21] = 0x40;
        assert_eq!(chk("gif", &bad), Some(false));
        assert_eq!(chk("gif", &[&gif[..], b"x"].concat()), Some(false));
        let chunk = |id: &[u8], d: &[u8]| [id, &(d.len() as u32).to_le_bytes(), d, if d.len() % 2 == 1 { &[0][..] } else { &[] }].concat();
        let body = [&b"WAVE"[..], &chunk(b"fmt ", &[1; 16]), &chunk(b"data", &[0; 7])].concat();
        let wav = [&b"RIFF"[..], &(body.len() as u32).to_le_bytes(), &body].concat();
        assert_eq!(chk("wav", &wav), Some(true));
        // Cut short, or without its data chunk.
        assert_eq!(chk("wav", &wav[..wav.len() - 4]), Some(false));
        let body = [&b"WAVE"[..], &chunk(b"fmt ", &[1; 16])].concat();
        assert_eq!(chk("wav", &[&b"RIFF"[..], &(body.len() as u32).to_le_bytes(), &body].concat()), Some(false));
        let bx = |ty: &[u8], d: &[u8]| [&((d.len() + 8) as u32).to_be_bytes()[..], ty, d].concat();
        let mp4 = [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"mdat", &[5; 40]), bx(b"moov", &[0; 20])].concat();
        assert_eq!(chk("mp4", &mp4), Some(true));
        // A recording cut short: no index.
        assert_eq!(chk("mp4", &[bx(b"ftyp", b"isom\0\0\0\0"), bx(b"mdat", &[5; 40])].concat()), Some(false));
        let mut bmp = vec![0u8; 54 + 4 * 2];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&62u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1u32.to_le_bytes());
        bmp[22..26].copy_from_slice(&2u32.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        assert_eq!(chk("bmp", &bmp), Some(true));
        bmp[22..26].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(chk("bmp", &bmp), Some(false));
    }

    /// Every CRC right, but the image data does not match the header: a whole
    /// IDAT chunk missing, rows short, an unknown filter; Adam7 sizes counted.
    #[test]
    fn png_image_data_checked() {
        let chunk = |ty: &[u8], d: &[u8]| [&(d.len() as u32).to_be_bytes()[..], ty, d, &crc32(0, &[ty, d].concat()).to_be_bytes()].concat();
        let png = |hdr: [u8; 13], idat: &[&[u8]]| {
            let mut f = [&b"\x89PNG\r\n\x1a\n"[..], &chunk(b"IHDR", &hdr)].concat();
            idat.iter().for_each(|d| f.extend(chunk(b"IDAT", d)));
            [f, chunk(b"IEND", b"")].concat()
        };
        // 3×2 RGB: two rows of 1 + 9 bytes, the stream in two chunks.
        let hdr = [0, 0, 0, 3, 0, 0, 0, 2, 8, 2, 0, 0, 0];
        let z = stored(&[[1u8; 10], [2u8; 10]].concat());
        assert_eq!(chk("png", &png(hdr, &[&z[..12], &z[12..]])), Some(true));
        assert_eq!(chk("png", &png(hdr, &[&z[..12]])), Some(false));
        assert_eq!(chk("png", &png(hdr, &[&stored(&[1u8; 10])])), Some(false));
        assert_eq!(chk("png", &png(hdr, &[&stored(&[[1u8; 10], [5u8; 10]].concat())])), Some(false));
        assert_eq!(chk("png", &png(hdr, &[])), Some(false));
        // 3×3 gray interlaced: passes 1, 4, 5, 6, 7 hold 1, 1, 1, 2, 1 rows of 2, 2, 3, 2, 4 bytes.
        let adam = png([0, 0, 0, 3, 0, 0, 0, 3, 8, 0, 0, 0, 1], &[&stored(&[0u8; 2 + 2 + 3 + 4 + 4])]);
        assert_eq!(chk("png", &adam), Some(true));
    }

    /// Whole files pass; the same files with an overwritten stretch fail.
    #[test]
    fn carved_finds_checked_by_structure() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
        let mut p = png_file();
        assert_eq!(chk("png", &p), Some(true));
        p[40] ^= 0xFF;
        assert_eq!(chk("png", &p), Some(false));

        // A 16×16 gray JPEG; then its scan data overwritten, then a marker.
        let mut j = b"\xFF\xD8\xFF\xE0\x00\x10\x4A\x46\x49\x46\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00\xFF\xDB\x00\x43\x00\x10\x0B\x0C\x0E\x0C\x0A\x10\
            \x0E\x0D\x0E\x12\x11\x10\x13\x18\x28\x1A\x18\x16\x16\x18\x31\x23\x25\x1D\x28\x3A\x33\x3D\x3C\x39\x33\x38\x37\x40\x48\x5C\x4E\x40\
            \x44\x57\x45\x37\x38\x50\x6D\x51\x57\x5F\x62\x67\x68\x67\x3E\x4D\x71\x79\x70\x64\x78\x5C\x65\x67\x63\xFF\xC0\x00\x0B\x08\x00\x10\
            \x00\x10\x01\x01\x11\x00\xFF\xC4\x00\x1F\x00\x00\x01\x05\x01\x01\x01\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x01\x02\x03\x04\
            \x05\x06\x07\x08\x09\x0A\x0B\xFF\xC4\x00\xB5\x10\x00\x02\x01\x03\x03\x02\x04\x03\x05\x05\x04\x04\x00\x00\x01\x7D\x01\x02\x03\x00\
            \x04\x11\x05\x12\x21\x31\x41\x06\x13\x51\x61\x07\x22\x71\x14\x32\x81\x91\xA1\x08\x23\x42\xB1\xC1\x15\x52\xD1\xF0\x24\x33\x62\x72\
            \x82\x09\x0A\x16\x17\x18\x19\x1A\x25\x26\x27\x28\x29\x2A\x34\x35\x36\x37\x38\x39\x3A\x43\x44\x45\x46\x47\x48\x49\x4A\x53\x54\x55\
            \x56\x57\x58\x59\x5A\x63\x64\x65\x66\x67\x68\x69\x6A\x73\x74\x75\x76\x77\x78\x79\x7A\x83\x84\x85\x86\x87\x88\x89\x8A\x92\x93\x94\
            \x95\x96\x97\x98\x99\x9A\xA2\xA3\xA4\xA5\xA6\xA7\xA8\xA9\xAA\xB2\xB3\xB4\xB5\xB6\xB7\xB8\xB9\xBA\xC2\xC3\xC4\xC5\xC6\xC7\xC8\xC9\
            \xCA\xD2\xD3\xD4\xD5\xD6\xD7\xD8\xD9\xDA\xE1\xE2\xE3\xE4\xE5\xE6\xE7\xE8\xE9\xEA\xF1\xF2\xF3\xF4\xF5\xF6\xF7\xF8\xF9\xFA\xFF\xDA\
            \x00\x08\x01\x01\x00\x00\x3F\x00\xE7\x57\x47\xFF\x00\x66\xA4\x5D\x1F\xFD\x9A\xEF\x17\x47\xFF\x00\x66\xA4\x5D\x1F\xFD\x9A\xFF\xD9".to_vec();
        assert_eq!(chk("jpg", &j), Some(true));
        let n = j.len();
        j[n - 20..n - 2].fill(0x55);
        assert_eq!(chk("jpg", &j), Some(false));
        j[20] = 0x00;
        assert_eq!(chk("jpg", &j), Some(false));

        let name = b"a.txt";
        let local = [&b"PK\x03\x04"[..], &[0; 22], &(name.len() as u16).to_le_bytes(), &[0, 0], name, b"hi"].concat();
        let mut cdh = b"PK\x01\x02".to_vec();
        cdh.extend_from_slice(&[0; 24]);
        cdh.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cdh.extend_from_slice(&[0; 12]);
        cdh.extend_from_slice(&0u32.to_le_bytes());
        cdh.extend_from_slice(name);
        cdh[16..20].copy_from_slice(&crc32(0, b"hi").to_le_bytes());
        cdh[20..24].copy_from_slice(&2u32.to_le_bytes());
        cdh[24..28].copy_from_slice(&2u32.to_le_bytes());
        let mut end = b"PK\x05\x06\x00\x00\x00\x00\x01\x00\x01\x00".to_vec();
        end.extend_from_slice(&(cdh.len() as u32).to_le_bytes());
        end.extend_from_slice(&(local.len() as u32).to_le_bytes());
        end.extend_from_slice(&[0, 0]);
        let mut z = [local, cdh, end].concat();
        assert_eq!(chk("docx", &z), Some(true));
        // The entry's data no longer matches its CRC.
        let hi = 30 + name.len();
        z[hi] = b'H';
        assert_eq!(chk("docx", &z), Some(false));
        z[hi] = b'h';
        z[0] = 0;
        assert_eq!(chk("docx", &z), Some(false));

        let mut pdf = b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\nxref\n0 1\ntrailer\n<<>>\nstartxref\n29\n%%EOF\n".to_vec();
        assert_eq!(chk("pdf", &pdf), Some(true));
        pdf[29] = b'#';
        assert_eq!(chk("pdf", &pdf), Some(false));
        assert_eq!(chk("mp3", b"ID3"), None);
    }
}
