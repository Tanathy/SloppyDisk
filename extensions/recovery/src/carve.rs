//! Signature carving: files found by their header on sector boundaries; their
//! length comes from the signature's rule (`sigs`). Every chunk read also goes to
//! `Sink::chunk`, so the deep scan looks at each sector for structures too.

use crate::disk::ReadAt;
use crate::meta::{self, Meta};
use crate::verify;
use crate::sigs::{eval, plausible, refine, sigs, Group, Rule, Sig};
use std::io;

pub const SECTOR: u64 = 512;
pub const CHUNK: usize = 1 << 20;
/// Bytes of a find's start read for its size fields and for `refine`.
const HEAD: usize = 64 << 10;

/// What the carver reports while it runs.
pub trait Sink {
    /// Disk offset scanned up to; true stops the scan.
    fn progress(&mut self, done: u64) -> bool;
    /// A chunk read at `at`, before it is searched for signatures.
    fn chunk(&mut self, src: &mut dyn ReadAt, at: u64, data: &[u8]) -> io::Result<()>;
    /// A file found by signature (disk offset), with the name and date its header
    /// gives; false: already known there, no find.
    fn found(&mut self, ext: &'static str, start: u64, len: u64, meta: Meta) -> bool;
}

/// Scans the disk from `from` to `to` for the signatures `want[i]` turns on.
pub fn carve(src: &mut dyn ReadAt, from: u64, to: u64, want: &[bool], sink: &mut dyn Sink) -> io::Result<()> {
    let all = sigs();
    // Candidates by first byte, so a sector costs one table lookup.
    let mut by_byte: Vec<Vec<usize>> = vec![Vec::new(); 256];
    let mut offset_sigs = Vec::new();
    for (i, s) in all.iter().enumerate().filter(|(i, _)| want.get(*i).copied().unwrap_or(false)) {
        if s.at == 0 {
            by_byte[s.magic[0] as usize].push(i);
        } else {
            offset_sigs.push(i);
        }
    }
    let mut buf = vec![0u8; CHUNK];
    let mut at = from;
    // Inside a found file no new file starts (its embedded thumbnails are no finds).
    let mut inside = from;
    // A find whose length is only a cap waits for what comes next: the next file of
    // its kind, or the next capped one, starting inside it ends it there. Another
    // kind may be embedded (a RAW's preview JPEG) and leaves it whole.
    let mut held: Option<(&'static str, u64, u64, Meta)> = None;
    while at < to {
        if sink.progress(at) {
            if let Some((e, s, l, m)) = held {
                sink.found(e, s, l, m);
            }
            return Ok(());
        }
        let n = ((to - at) as usize).min(CHUNK);
        src.read_at(at, &mut buf[..n])?;
        sink.chunk(src, at, &buf[..n])?;
        let mut off = (inside.saturating_sub(at)).div_ceil(SECTOR) * SECTOR;
        while off + 16 <= n as u64 {
            let o = off as usize;
            let b = &buf[o..n];
            let hits: Vec<usize> = by_byte[b[0] as usize]
                .iter()
                .chain(&offset_sigs)
                .copied()
                .filter(|&i| {
                    let s = &all[i];
                    b.get(s.at..s.at + s.magic.len()) == Some(s.magic)
                })
                .collect();
            let start = at + off;
            for i in hits {
                if let Some((ext, len, m)) = identify(src, start, to, &all[i])? {
                    // A length that is only a cap says nothing of where the file ends:
                    // jumping over it would hide the files after it.
                    let capped = matches!(all[i].rule, Rule::Cap(_));
                    if let Some((e, s, l, _)) = held {
                        if start >= s + l || e == ext || capped {
                            let (e, s, l, hm) = held.take().unwrap();
                            sink.found(e, s, l.min(start - s), hm);
                        }
                    }
                    if capped {
                        if held.is_none() {
                            held = Some((ext, start, len, m));
                        }
                    } else if sink.found(ext, start, len, m) {
                        inside = start + len;
                        off = (inside - at).div_ceil(SECTOR) * SECTOR - SECTOR;
                    }
                    break;
                }
            }
            off += SECTOR;
        }
        at += n as u64;
    }
    if let Some((e, s, l, m)) = held {
        sink.found(e, s, l, m);
    }
    sink.progress(to);
    Ok(())
}

/// Checks a find further and measures it: (extension, length, what its header says), or None.
fn identify(src: &mut dyn ReadAt, start: u64, to: u64, s: &Sig) -> io::Result<Option<(&'static str, u64, Meta)>> {
    let left = to - start;
    let mut h = vec![0u8; HEAD.min(left as usize)];
    src.read_at(start, &mut h)?;
    if h.get(s.at..s.at + s.magic.len()) != Some(s.magic) || !plausible(s, &h) {
        return Ok(None);
    }
    let len = match &s.rule {
        Rule::Footer { pat, extra, max, tail } => match footer(src, start, (*max).min(left), s.magic.len(), pat, *extra as usize)? {
            // A length field just before or after the footer (a ZIP comment's) extends the file.
            Some(e) => match tail {
                Some((off, w)) => {
                    let mut c = [0u8; 8];
                    let w = (*w as usize).min(8);
                    let _ = src.read_at(start + e.saturating_add_signed(*off), &mut c[..w]);
                    Some(e + u64::from_le_bytes(c))
                }
                None => Some(e),
            },
            None => None,
        },
        Rule::Size(e) => eval(e, &h, 0),
        Rule::Walk(w) => match w.as_str() {
            "mp4" => mp4_len(src, start, left)?,
            "pe" => pe_len(&h),
            "ebml" => ebml_len(&h),
            "unityfs" => unityfs_len(&h),
            "mp3" => mp3_len(src, start, left)?,
            "ogg" => ogg_len(src, start, left)?,
            "flac" => flac_len(src, start, left)?,
            _ => None,
        },
        Rule::Cap(c) => Some(*c),
    };
    let Some(len) = len.filter(|&l| l > s.magic.len() as u64).map(|l| l.min(left)) else { return Ok(None) };
    let ext = match refine(s, &h) {
        "gz" => gz_kind(&h).unwrap_or("gz"),
        e => e,
    };
    let mut m = if matches!(ext, "doc" | "xls" | "ppt" | "msg" | "vsd" | "pub") { meta::ole(src, start, len)? } else { meta::read(ext, &h) };
    // A capped length is no file's end: its structure cannot be checked to there.
    if !matches!(s.rule, Rule::Cap(_)) {
        m.checked = verify::check(src, ext, start, len)?;
        // A JPEG or PNG with another file's clusters in it: put together without them.
        if m.checked == Some(false) {
            if let Some((a, g, whole)) = verify::split(src, ext, start, left)? {
                m.checked = Some(true);
                m.gap = Some((a, g));
                return Ok(Some((ext, whole, m)));
            }
        }
        let mut k = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&(len, &h[..(len as usize).min(h.len())]), &mut k);
        m.same = std::hash::Hasher::finish(&k).max(1);
    }
    Ok(Some((ext, len, m)))
}

/// Gzipped XML files, by what their first bytes unpack to.
pub const GZ_KINDS: [(&[u8], &str, Group); 3] = [(b"<PremiereData", "prproj", Group::Design), (b"<Ableton", "als", Group::Audio), (b"<svg", "svgz", Group::Image)];

fn gz_kind(h: &[u8]) -> Option<&'static str> {
    let x = crate::inflate::gunzip(h, 4096)?;
    GZ_KINDS.into_iter().find(|(p, ..)| x.windows(p.len()).any(|w| w == *p)).map(|(_, e, _)| e)
}

/// End of a file at the first `pat` after its `skip` header bytes, plus `extra`.
fn footer(src: &mut dyn ReadAt, start: u64, limit: u64, skip: usize, pat: &[u8], extra: usize) -> io::Result<Option<u64>> {
    let mut buf = vec![0u8; CHUNK];
    // The last bytes of the previous chunk: a footer may straddle two chunks.
    let mut tail: Vec<u8> = Vec::new();
    let mut read = 0u64;
    while read < limit {
        let got = ((limit - read) as usize).min(CHUNK);
        src.read_at(start + read, &mut buf[..got])?;
        let mut win = std::mem::take(&mut tail);
        let base = read - win.len() as u64;
        win.extend_from_slice(&buf[..got]);
        let from = if read == 0 { skip } else { 0 };
        if let Some(p) = win.get(from..).and_then(|w| w.windows(pat.len()).position(|x| x == pat)) {
            return Ok(Some(base + (from + p + pat.len() + extra) as u64));
        }
        read += got as u64;
        tail = win[win.len().saturating_sub(pat.len() + 1)..].to_vec();
    }
    Ok(None)
}

/// End of the last section of a PE image (its overlay, if any, is not counted).
fn pe_len(h: &[u8]) -> Option<u64> {
    let r16 = |o: usize| h.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let r32 = |o: usize| h.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as u64);
    let pe = r32(60)? as usize;
    let n = r16(pe + 6)?;
    let table = pe + 24 + r16(pe + 20)?;
    (0..n.min(96)).filter_map(|i| Some(r32(table + i * 40 + 20)? + r32(table + i * 40 + 16)?)).max()
}

/// Unity bundle: its total size follows the format version and the engine
/// version, two NUL-ended strings.
fn unityfs_len(h: &[u8]) -> Option<u64> {
    let mut o = 12usize;
    for _ in 0..2 {
        o += h.get(o..(o + 64).min(h.len()))?.iter().position(|&c| c == 0)? + 1;
    }
    Some(u64::from_be_bytes(h.get(o..o + 8)?.try_into().ok()?))
}

/// MP4 family: top-level boxes (size + type) walked until one is not a box.
fn mp4_len(src: &mut dyn ReadAt, start: u64, left: u64) -> io::Result<Option<u64>> {
    let mut at = 0u64;
    let mut b = [0u8; 16];
    let mut boxes = 0;
    while at + 8 <= left {
        src.read_at(start + at, &mut b)?;
        let ty = &b[4..8];
        if !ty.iter().all(|c| c.is_ascii_alphanumeric() || *c == b' ' || *c == b'-') {
            break;
        }
        let mut sz = u32::from_be_bytes(b[..4].try_into().unwrap()) as u64;
        if sz == 1 {
            sz = u64::from_be_bytes(b[8..16].try_into().unwrap());
        } else if sz == 0 {
            sz = left - at;
        }
        if sz < 8 || at + sz > left {
            break;
        }
        at += sz;
        boxes += 1;
    }
    Ok((boxes >= 2).then_some(at))
}

/// One MPEG audio frame's length from its header, or None: not a frame, or
/// a free bitrate (no length in the header).
fn mpeg_frame(h: [u8; 4]) -> Option<u64> {
    const KBPS: [[u16; 15]; 5] = [
        [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
        return None;
    }
    let (ver, layer) = ((h[1] >> 3) & 3, (h[1] >> 1) & 3);
    let (bi, si, pad) = ((h[2] >> 4) as usize, ((h[2] >> 2) & 3) as usize, ((h[2] >> 1) & 1) as u64);
    if ver == 1 || layer == 0 || bi == 0 || bi == 15 || si == 3 {
        return None;
    }
    let row = match (ver == 3, layer) {
        (true, l) => 3 - l as usize,
        (false, 3) => 3,
        (false, _) => 4,
    };
    let rate = [44100u64, 48000, 32000][si] >> [2, 0, 1, 0][ver as usize];
    let bps = KBPS[row][bi] as u64 * 1000;
    Some(match layer {
        3 => (12 * bps / rate + pad) * 4,
        1 if ver != 3 => 72 * bps / rate + pad,
        _ => 144 * bps / rate + pad,
    })
}

/// MP3: the ID3v2 tag, the frames one after another, an ID3v1 tag after them.
fn mp3_len(src: &mut dyn ReadAt, start: u64, left: u64) -> io::Result<Option<u64>> {
    let mut h = [0u8; 10];
    src.read_at(start, &mut h[..left.min(10) as usize])?;
    let mut at = 0u64;
    if &h[..3] == b"ID3" {
        let size = h[6..10].iter().fold(0u64, |a, &b| a << 7 | (b & 0x7F) as u64);
        at = 10 + size + if h[5] & 0x10 != 0 { 10 } else { 0 };
    }
    let mut frames = 0;
    let mut f = [0u8; 4];
    while at + 4 <= left {
        src.read_at(start + at, &mut f)?;
        match mpeg_frame(f) {
            Some(n) if at + n <= left => at += n,
            _ => break,
        }
        frames += 1;
    }
    if at + 128 <= left {
        src.read_at(start + at, &mut f[..3])?;
        if &f[..3] == b"TAG" {
            at += 128;
        }
    }
    Ok((frames >= 2).then_some(at))
}

/// One Ogg page at `at`: (its length, header type, stream serial), or None
/// when it is not a page or its CRC is wrong.
fn ogg_page(src: &mut dyn ReadAt, start: u64, at: u64, left: u64) -> io::Result<Option<(u64, u8, u32)>> {
    let mut h = [0u8; 27 + 255];
    if at + 27 > left {
        return Ok(None);
    }
    let hl = ((left - at) as usize).min(h.len());
    src.read_at(start + at, &mut h[..hl])?;
    let segs = h[26] as usize;
    if &h[..5] != b"OggS\0" || 27 + segs > hl {
        return Ok(None);
    }
    let len = (27 + segs) as u64 + h[27..27 + segs].iter().map(|&b| b as u64).sum::<u64>();
    if at + len > left {
        return Ok(None);
    }
    let mut p = vec![0u8; len as usize];
    src.read_at(start + at, &mut p)?;
    let want = u32::from_le_bytes(p[22..26].try_into().unwrap());
    p[22..26].fill(0);
    Ok((ogg_crc(&p) == want).then(|| (len, h[5], u32::from_le_bytes(h[14..18].try_into().unwrap()))))
}

/// Ogg's CRC-32: polynomial 0x04C11DB7, not reflected, no inversion.
fn ogg_crc(d: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            *v = (0..8).fold((i as u32) << 24, |c, _| if c & 0x8000_0000 != 0 { c << 1 ^ 0x04C1_1DB7 } else { c << 1 });
        }
        t
    });
    d.iter().fold(0, |c, &b| c << 8 ^ t[((c >> 24) as u8 ^ b) as usize])
}

/// Ogg: pages with right CRCs one after another.
fn ogg_len(src: &mut dyn ReadAt, start: u64, left: u64) -> io::Result<Option<u64>> {
    let mut at = 0u64;
    while let Some((n, ..)) = ogg_page(src, start, at, left)? {
        at += n;
    }
    Ok((at > 0).then_some(at))
}

/// A FLAC frame header at `d[at..]`: (its length, samples, channels), or
/// None when it is not one or its CRC-8 is wrong.
fn flac_head(d: &[u8], at: usize) -> Option<(usize, u64, usize)> {
    let h = d.get(at..(at + 16).min(d.len()))?;
    if h.len() < 6 || h[0] != 0xFF || h[1] & 0xFE != 0xF8 || h[3] & 1 != 0 || h[2] >> 4 == 0 || h[2] & 15 == 15 || (h[3] >> 4) > 10 {
        return None;
    }
    // The frame or sample number, UTF-8 coded: its first byte gives its length.
    let mut o = 4 + match h[4].leading_ones() {
        0 => 1,
        n @ 2..=7 => n as usize,
        _ => return None,
    };
    let bs = match h[2] >> 4 {
        1 => 192,
        c @ 2..=5 => 576 << (c - 2),
        6 => {
            o += 1;
            *h.get(o - 1)? as u64 + 1
        }
        7 => {
            o += 2;
            u16::from_be_bytes([*h.get(o - 2)?, *h.get(o - 1)?]) as u64 + 1
        }
        c => 256 << (c - 8),
    };
    o += match h[2] & 15 {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    let ch = if h[3] >> 4 < 8 { (h[3] >> 4) as usize + 1 } else { 2 };
    (*h.get(o)? == crc8(&h[..o])).then_some((o + 1, bs, ch))
}

fn crc8(d: &[u8]) -> u8 {
    d.iter().fold(0u8, |c, &b| (0..8).fold(c ^ b, |c, _| if c & 0x80 != 0 { c << 1 ^ 0x07 } else { c << 1 }))
}

/// FLAC's frame CRC-16: polynomial 0x8005, not reflected, starting at 0.
fn crc16(c: u16, b: u8) -> u16 {
    static TABLE: std::sync::OnceLock<[u16; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u16; 256];
        for (i, v) in t.iter_mut().enumerate() {
            *v = (0..8).fold((i as u16) << 8, |c, _| if c & 0x8000 != 0 { c << 1 ^ 0x8005 } else { c << 1 });
        }
        t
    });
    c << 8 ^ t[((c >> 8) as u8 ^ b) as usize]
}

/// FLAC: the metadata blocks, then the frames. A frame has no length: it ends
/// where its CRC-16 matches and the next frame's header (with its CRC-8)
/// starts; the last one where the stream's sample count is reached.
fn flac_len(src: &mut dyn ReadAt, start: u64, left: u64) -> io::Result<Option<u64>> {
    let cap = left.min(128 << 20) as usize;
    let mut d: Vec<u8> = Vec::new();
    // Whether `want` bytes are there; read on to them (up to the cap) if not.
    let mut more = |d: &mut Vec<u8>, want: usize| -> io::Result<bool> {
        let to = want.min(cap);
        if d.len() < to {
            let at = d.len();
            let n = (to - at).max(CHUNK).min(cap - at);
            d.resize(at + n, 0);
            src.read_at(start + at as u64, &mut d[at..])?;
        }
        Ok(d.len() >= want)
    };
    let mut at = 4usize;
    let (mut total, mut max_frame, mut bps) = (0u64, 0usize, 32usize);
    loop {
        if !more(&mut d, at + 4 + 34)? {
            return Ok(None);
        }
        let (last, kind) = (d[at] & 0x80 != 0, d[at] & 0x7F);
        let n = u32::from_be_bytes([0, d[at + 1], d[at + 2], d[at + 3]]) as usize;
        // STREAMINFO first; 127 is no block.
        if (at == 4) != (kind == 0) || kind == 127 {
            return Ok(None);
        }
        if kind == 0 {
            let s = &d[at + 4..];
            max_frame = u32::from_be_bytes([0, s[7], s[8], s[9]]) as usize;
            let v = u64::from_be_bytes(s[10..18].try_into().unwrap());
            total = v & 0xF_FFFF_FFFF;
            bps = ((v >> 36) & 31) as usize + 1;
        }
        at += 4 + n;
        if last {
            break;
        }
    }
    let mut samples = 0u64;
    let mut end = at;
    while more(&mut d, at + 16)? {
        let Some((hl, bs, ch)) = flac_head(&d, at) else { break };
        // No frame is longer than its samples stored as they are (a side
        // channel takes a bit more), nor than the longest the encoder wrote.
        let mut span = hl + ch * ((bs as usize * (bps + 1)).div_ceil(8) + 2) + 2;
        if max_frame > hl + 2 {
            span = span.min(max_frame);
        }
        more(&mut d, at + span + 16)?;
        let stop = (at + span).min(d.len());
        let mut crc = d[at..at + hl].iter().fold(0, |c, &b| crc16(c, b));
        let (mut next, mut fits, mut prev) = (None, None, 0);
        // `e` is a candidate end: the CRC-16 of the bytes before its last two.
        // A fit alone does not end a frame: one in its middle by chance (1 in
        // 65536 a byte) fits again at its end, and once it fits, every zero
        // after it fits too. The next frame's header does; for the last frame,
        // the start of the last run of fits (zeros after it, as in a sector's
        // slack, make that run).
        for e in at + hl + 2..=stop {
            if e > at + hl + 2 {
                crc = crc16(crc, d[e - 3]);
            }
            if u16::from_be_bytes([d[e - 2], d[e - 1]]) != crc {
                continue;
            }
            if flac_head(&d, e).is_some() {
                next = Some(e);
                break;
            }
            if prev + 1 != e {
                fits = Some(e);
            }
            prev = e;
        }
        samples += bs;
        match next {
            Some(e) if total == 0 || samples < total => {
                at = e;
                end = e;
            }
            // The last frame: no header after it.
            _ => {
                end = next.or(fits).unwrap_or(end);
                break;
            }
        }
    }
    Ok((end > 4).then_some(end as u64))
}

/// EBML variable-length integer at `o`: (value, its length).
fn vint(h: &[u8], o: usize) -> Option<(u64, usize)> {
    let first = *h.get(o)?;
    let n = first.leading_zeros() as usize + 1;
    if n > 8 {
        return None;
    }
    let mut v = (first as u64) & ((1u64 << (8 - n)) - 1);
    for i in 1..n {
        v = (v << 8) | *h.get(o + i)? as u64;
    }
    Some((v, n))
}

/// Matroska / WebM: EBML header element, then the Segment element's size.
fn ebml_len(h: &[u8]) -> Option<u64> {
    let (hs, hn) = vint(h, 4)?;
    let seg = 4 + hn + hs as usize;
    if h.get(seg..seg + 4) != Some(&[0x18, 0x53, 0x80, 0x67]) {
        return None;
    }
    let (ss, sn) = vint(h, seg + 4)?;
    // All ones: unknown size (live recording); saved up to a cap.
    let unknown = ss == (1u64 << (7 * sn)) - 1;
    Some(if unknown { 1 << 30 } else { (seg + 4 + sn) as u64 + ss })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::disk::Src;
    use crate::store::{copy, Data, Run};

    #[derive(Default)]
    struct Mem(Vec<(&'static str, u64, u64)>, u64, u64);
    impl Sink for Mem {
        fn progress(&mut self, done: u64) -> bool {
            self.1 = done;
            false
        }
        fn chunk(&mut self, _: &mut dyn ReadAt, _: u64, data: &[u8]) -> io::Result<()> {
            self.2 += data.len() as u64;
            Ok(())
        }
        fn found(&mut self, ext: &'static str, start: u64, len: u64, _: Meta) -> bool {
            self.0.push((ext, start, len));
            true
        }
    }

    fn put(img: &mut [u8], at: usize, f: &[u8]) {
        img[at..at + f.len()].copy_from_slice(f);
    }

    #[test]
    fn finds_files_on_sectors() {
        let jpg = [&[0xFF, 0xD8, 0xFF, 0xE0][..], &[7u8; 900], &[0xFF, 0xD9]].concat();
        let png = [&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..], &[1u8; 100], b"IEND", &[0xAE, 0x42, 0x60, 0x82]].concat();
        let docx = [&b"PK\x03\x04"[..], &[2u8; 26], b"[Content_Types].xml", b"word/document.xml", b"PK\x05\x06", &[0u8; 16], &[0, 0]].concat();
        let mp4 = [&[0, 0, 0, 16][..], b"ftypqt  ", &[0, 0, 0, 0], &[0, 0, 0, 12], b"mdat", &[9u8; 4]].concat();
        let mut sqlite = vec![0u8; 2048];
        put(&mut sqlite, 0, b"SQLite format 3\x00");
        put(&mut sqlite, 16, &1024u16.to_be_bytes());
        put(&mut sqlite, 28, &2u32.to_be_bytes());
        let mut img = vec![0u8; 3 << 20];
        put(&mut img, 4096, &jpg);
        put(&mut img, (1 << 20) + 512, &png);
        put(&mut img, (2 << 20) - 512, &docx);
        put(&mut img, (2 << 20) + 8192, &mp4);
        put(&mut img, (2 << 20) + 16384, &sqlite);
        // A header off a sector boundary is not a file start; a bare "BM" is no bitmap.
        put(&mut img, 9000, &[0xFF, 0xD8, 0xFF]);
        put(&mut img, 12288, b"BM");
        // A JPEG whose footer straddles two read chunks.
        let big = [&[0xFF, 0xD8, 0xFF, 0xE0][..], &vec![5u8; (1 << 20) - 1 - 4], &[0xFF, 0xD9]].concat();
        img.extend_from_slice(&big);
        let mut sink = Mem::default();
        let mut src = Src::new(io::Cursor::new(img.clone()));
        carve(&mut src, 0, img.len() as u64, &vec![true; sigs().len()], &mut sink).unwrap();
        assert_eq!(sink.1, img.len() as u64);
        assert_eq!(sink.2, img.len() as u64, "every byte goes past the chunk hook");
        assert_eq!(sink.0.iter().map(|f| f.0).collect::<Vec<_>>(), ["jpg", "png", "docx", "mov", "sqlite", "jpg"]);
        let got: Vec<Vec<u8>> = sink
            .0
            .iter()
            .map(|&(_, s, l)| {
                let mut v = Vec::new();
                copy(&mut src, &Data::Runs(vec![Run { pos: 0, at: Some(s), len: l }]), l, &mut v).unwrap();
                v
            })
            .collect();
        let want = [jpg, png, docx, mp4, sqlite, big];
        assert_eq!(got.iter().map(Vec::len).collect::<Vec<_>>(), want.iter().map(Vec::len).collect::<Vec<_>>());
        assert_eq!(got, want);
    }

    /// A find whose length is only a cap (a PSD here, 256 MB) hides nothing after it.
    #[test]
    fn capped_finds_do_not_hide_what_follows() {
        let jpg = [&[0xFF, 0xD8, 0xFF, 0xE0][..], &[7u8; 900], &[0xFF, 0xD9]].concat();
        let mut img = vec![0u8; 1 << 20];
        put(&mut img, 0, &[b'8', b'B', b'P', b'S', 0, 1, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 1, 0, 0, 0, 1, 0, 0, 8, 0, 3]);
        put(&mut img, 8192, &jpg);
        let mut sink = Mem::default();
        carve(&mut Src::new(io::Cursor::new(img.clone())), 0, img.len() as u64, &vec![true; sigs().len()], &mut sink).unwrap();
        assert!(sink.0.iter().any(|f| f.0 == "psd"), "{:?}", sink.0);
        assert!(sink.0.iter().any(|f| f.0 == "jpg" && f.1 == 8192), "{:?}", sink.0);
    }

    #[test]
    fn large_photoshop_documents_are_psb() {
        let mut img = vec![0u8; 1 << 20];
        put(&mut img, 0, &[b'8', b'B', b'P', b'S', 0, 2, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 1, 0, 0, 0, 1, 0, 0, 8, 0, 3]);
        let mut sink = Mem::default();
        carve(&mut Src::new(io::Cursor::new(img.clone())), 0, img.len() as u64, &vec![true; sigs().len()], &mut sink).unwrap();
        assert_eq!(sink.0.iter().map(|f| f.0).collect::<Vec<_>>(), ["psb"]);
    }

    #[test]
    fn only_wanted_kinds() {
        let mut img = vec![0u8; 1 << 20];
        put(&mut img, 0, &[&[0xFF, 0xD8, 0xFF, 0xE0][..], &[0xFF, 0xD9]].concat());
        let mut want = vec![true; sigs().len()];
        want[0] = false;
        let mut sink = Mem::default();
        carve(&mut Src::new(io::Cursor::new(img.clone())), 0, img.len() as u64, &want, &mut sink).unwrap();
        assert!(sink.0.is_empty());
    }

    /// A find whose length is only a cap does not hide the files after it; new
    /// kinds are told by their frames or headers, and RAW photos by their maker.
    #[test]
    fn capped_finds_and_new_kinds() {
        let mut img = vec![0u8; 4 << 20];
        // An ELF binary (capped) with a JPEG 64 KiB after it.
        put(&mut img, 0, b"\x7FELF\x02\x01\x01\x00");
        let jpg = [&[0xFF, 0xD8, 0xFF, 0xE0][..], &[7u8; 100], &[0xFF, 0xD9]].concat();
        put(&mut img, 65536, &jpg);
        // MP3 without a tag: 128 kbit/s, 44.1 kHz frames of 417 bytes.
        let at = 1 << 20;
        for k in 0..6 {
            put(&mut img, at + k * 417, &[0xFF, 0xFB, 0x90, 0x00]);
        }
        // Two bytes alike but no frame chain: no MP3.
        put(&mut img, (1 << 20) + 65536, &[0xFF, 0xFB, 0x90, 0x00]);
        // A transport stream: packets every 188 bytes.
        let ts = 2 << 20;
        for k in 0..8 {
            put(&mut img, ts + k * 188, &[0x47, 0x40, 0x00, 0x10]);
        }
        // A Nikon RAW: TIFF with the maker's name.
        put(&mut img, 3 << 20, b"MM\x00\x2A\x00\x00\x00\x08NIKON CORPORATION");
        // MPEG-2 (22.05 kHz, 64 kbit/s) and MPEG-2.5 (11.025 kHz, 32 kbit/s)
        // Layer III: frames of 72000 × rate / sample rate = 208 bytes.
        for (base, head) in [((3 << 20) + (1 << 19), [0xFF, 0xF3, 0x80, 0x00]), ((3 << 20) + (3 << 18), [0xFF, 0xE3, 0x40, 0x00])] {
            for k in 0..6 {
                put(&mut img, base + k * 208, &head);
            }
        }
        // AC3 at 48 kHz, frame size code 14: 224 words a frame.
        for k in 0..6 {
            put(&mut img, (3 << 20) + (7 << 17) + k * 448, &[0x0B, 0x77, 0, 0, 0x0E]);
        }
        let mut sink = Mem::default();
        carve(&mut Src::new(io::Cursor::new(img.clone())), 0, img.len() as u64, &vec![true; sigs().len()], &mut sink).unwrap();
        sink.0.sort_by_key(|f| f.1);
        let got: Vec<(&str, u64)> = sink.0.iter().map(|f| (f.0, f.1)).collect();
        assert_eq!(got, [("elf", 0), ("jpg", 65536), ("mp3", 1 << 20), ("ts", 2 << 20), ("nef", 3 << 20), ("mp3", (3 << 20) + (1 << 19)), ("mp3", (3 << 20) + (3 << 18)), ("ac3", (3 << 20) + (7 << 17))]);
        // The ELF's cap would run over the next capped find (the transport
        // stream): it ends there. The JPEG inside it is another kind (it may be
        // embedded) and does not cut it.
        assert_eq!(sink.0[0].2, 2 << 20);
        // The MP3s end with their last frame.
        assert_eq!((sink.0[2].2, sink.0[5].2, sink.0[6].2), (6 * 417, 6 * 208, 6 * 208));
    }

    /// MP3 and Ogg end where their structure does: an MP3 after its ID3v2
    /// tag, frames and ID3v1 tag; an Ogg at the first page whose CRC is wrong.
    #[test]
    fn audio_ends_by_structure() {
        let mut img = vec![0u8; 1 << 20];
        let mp3 = [&b"ID3\x03\x00\x00\x00\x00\x01\x00"[..], &[0; 128]].concat();
        put(&mut img, 0, &mp3);
        for k in 0..5 {
            put(&mut img, 138 + k * 417, &[0xFF, 0xFB, 0x90, 0x00]);
        }
        put(&mut img, 138 + 5 * 417, b"TAG");
        let page = |kind: u8, seq: u8, body: &[u8]| {
            let mut p = [&b"OggS\0"[..], &[kind], &[0; 8], &[7, 0, 0, 0], &[seq, 0, 0, 0], &[0; 4], &[1, body.len() as u8], body].concat();
            let crc = ogg_crc(&p);
            p[22..26].copy_from_slice(&crc.to_le_bytes());
            p
        };
        let ogg = [page(2, 0, b"\x01vorbis-head"), page(0, 1, &[9; 200]), page(4, 2, &[3; 50])].concat();
        let at = 512 << 10;
        put(&mut img, at, &ogg);
        // A page after them with its CRC broken: not part of the file.
        let mut bad = page(0, 3, &[1; 20]);
        bad[30] ^= 1;
        put(&mut img, at + ogg.len(), &bad);
        let mut sink = Mem::default();
        carve(&mut Src::new(io::Cursor::new(img.clone())), 0, img.len() as u64, &vec![true; sigs().len()], &mut sink).unwrap();
        let got: Vec<_> = sink.0.iter().map(|f| (f.0, f.1, f.2)).collect();
        assert_eq!(got, [("mp3", 0, 138 + 5 * 417 + 128), ("ogg", at as u64, ogg.len() as u64)]);
        // Ogg's CRC on the reference value of its polynomial.
        assert_eq!(ogg_crc(b"123456789"), 0x89A1_897F);
    }

    /// FLAC frames have no length: each ends where its CRC-16 fits and the
    /// next header starts, the last where the stream's samples are reached.
    #[test]
    fn flac_ends_by_its_frames() {
        // Mono, 8 bits, 40 samples: frames of 16, 16 and 8, stored as they are.
        let mut f = b"fLaC\x80\x00\x00\x22".to_vec();
        let mut info = [0u8; 34];
        info[..4].copy_from_slice(&[0, 16, 0, 16]);
        let v: u64 = 8000 << 44 | 7 << 36 | 40;
        info[10..18].copy_from_slice(&v.to_be_bytes());
        f.extend_from_slice(&info);
        for (k, n) in [16u8, 16, 8].into_iter().enumerate() {
            let mut fr = vec![0xFF, 0xF8, 0x60, 0x02, k as u8, n - 1];
            fr.push(crc8(&fr));
            fr.push(0x02);
            fr.extend((0..n).map(|i| i.wrapping_mul(37) ^ k as u8));
            let c = fr.iter().fold(0, |c, &b| crc16(c, b));
            fr.extend_from_slice(&c.to_be_bytes());
            f.extend(fr);
        }
        let mut img = f.clone();
        img.extend((0..5000u32).map(|i| ((i * 7919) >> 3) as u8));
        assert_eq!(flac_len(&mut Src::new(io::Cursor::new(img)), 0, f.len() as u64 + 5000).unwrap(), Some(f.len() as u64));
        // Zeros after it, as in a cluster's slack: each fits the CRC as well.
        let img = [&f[..], &[0; 5000]].concat();
        assert_eq!(flac_len(&mut Src::new(io::Cursor::new(img)), 0, f.len() as u64 + 5000).unwrap(), Some(f.len() as u64));
        // FLAC's CRCs on their reference values.
        assert_eq!((crc8(b"123456789"), b"123456789".iter().fold(0, |c, &b| crc16(c, b))), (0xF4, 0xFEE8));
    }

        /// Game-engine, 3D-printing and Adobe kinds from real headers: a Unity bundle's
    /// size after its two version strings, an Unreal asset, a PSB not taken for a
    /// PSD, and a 3MF told from other ZIPs.
    #[test]
    fn game_and_design_kinds() {
        let mut img = vec![0u8; 1 << 20];
        put(&mut img, 0, b"UnityFS\x00\x00\x00\x00\x085.x.x\x002020.3.46f1c1\x00\x00\x00\x00\x00\x00\x00\x13\x88");
        put(&mut img, 65536, b"\xC1\x83\x2A\x9E\xF7\xFF\xFF\xFF");
        put(&mut img, 2 << 16, b"8BPS\x00\x02\x00\x00");
        let zip = 3 << 16;
        put(&mut img, zip, b"PK\x03\x04\x14\x00\x00\x00\x00\x00");
        put(&mut img, zip + 30, b"3D/3dmodel.model");
        put(&mut img, zip + 4000, b"PK\x05\x06");
        // A Unity 2017 serialized file (version 17): no magic, its fields agree.
        put(&mut img, 4 << 16, b"\x00\x00\x09\x25\x00\x00\x30\x00\x00\x00\x00\x11\x00\x00\x10\x00\x00\x00\x00\x002017.4.40f1\x00");
        // A binary STL with its name in the header: two triangles.
        put(&mut img, 5 << 16, b"Exported from Blender-2.93");
        put(&mut img, (5 << 16) + 80, &2u32.to_le_bytes());
        // A Premiere project: gzipped XML (one stored deflate block).
        let xml = b"<?xml version=\"1.0\"?><PremiereData Version=\"3\">";
        let gz = [&b"\x1F\x8B\x08\x00\x00\x00\x00\x00\x00\x03\x01"[..], &(xml.len() as u16).to_le_bytes(), &(!(xml.len() as u16)).to_le_bytes(), xml].concat();
        put(&mut img, 6 << 16, &gz);
        let mut sink = Mem::default();
        carve(&mut Src::new(io::Cursor::new(img.clone())), 0, img.len() as u64, &vec![true; sigs().len()], &mut sink).unwrap();
        sink.0.sort_by_key(|f| f.1);
        let got: Vec<(&str, u64)> = sink.0.iter().map(|f| (f.0, f.1)).collect();
        assert_eq!(got, [("unity3d", 0), ("uasset", 65536), ("psb", 2 << 16), ("3mf", 3 << 16), ("assets", 4 << 16), ("stl", 5 << 16), ("prproj", 6 << 16)]);
        assert_eq!(sink.0[0].2, 5000);
        assert_eq!(sink.0[3].2, 4022);
        assert_eq!(sink.0[4].2, 0x3000);
        assert_eq!(sink.0[5].2, 184);
    }
}
