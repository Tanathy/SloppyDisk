//! Targa: true colour, grey and with a palette, plain or run-length packed.

use super::{unsupported, Bytes, Error, Limits, Picture, Res};

struct Head<'a> {
    kind: u8,
    w: u32,
    h: u32,
    bits: usize,
    /// Where the first pixel lies.
    right: bool,
    top: bool,
    /// First index, bits of an entry, entries.
    palette: (usize, usize, &'a [u8]),
    rest: Bytes<'a>,
}

fn read(d: &[u8]) -> Res<Head<'_>> {
    let mut b = Bytes(d);
    let [id, map, kind] = b.array()?;
    let (first, n, entry) = (b.le16()? as usize, b.le16()? as usize, b.u8()? as usize);
    b.take(4)?;
    let (w, h) = (b.le16()?.into(), b.le16()?.into());
    let [bits, flags] = b.array()?;
    b.take(id as usize)?;
    let palette = if map == 1 { b.take(n * entry.div_ceil(8))? } else { &[] };
    let fits = match kind & !8 {
        1 => map == 1 && matches!(bits, 8 | 16) && matches!(entry, 15 | 16 | 24 | 32),
        2 => matches!(bits, 15 | 16 | 24 | 32),
        3 => matches!(bits, 8 | 16),
        _ => false,
    };
    if !fits || map > 1 || w == 0 || h == 0 {
        // There is no signature: this may be anything.
        return unsupported("this kind of Targa");
    }
    Ok(Head { kind: kind & !8, w, h, bits: bits.into(), right: flags & 0x10 != 0, top: flags & 0x20 != 0, palette: (first, entry, palette), rest: b })
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    read(d).map(|h| (h.w, h.h))
}

/// Of a stored colour.
fn colour(bits: usize, p: &[u8]) -> [u8; 4] {
    match (bits, p) {
        (32, [b, g, r, a]) => [*r, *g, *b, *a],
        (24, [b, g, r]) => [*r, *g, *b, 255],
        (15 | 16, [lo, hi]) => {
            let v = u16::from_le_bytes([*lo, *hi]);
            let part = |at: u16| ((v >> at & 31) * 255 + 15) / 31;
            [part(10) as u8, part(5) as u8, part(0) as u8, 255]
        }
        _ => [0, 0, 0, 255],
    }
}

pub fn decode(d: &[u8], limits: &Limits) -> Res<Picture> {
    let h = read(d)?;
    let (first, entry, palette) = h.palette;
    let size = h.bits.div_ceil(8);
    let channels = match (h.kind, if h.kind == 1 { entry } else { h.bits }) {
        (3, 8) => 1,
        (3, _) => 2,
        (_, 32) => 4,
        _ => 3,
    };
    let len = limits.bytes(h.w, h.h, channels)?;
    let raw = h.w as usize * h.h as usize * size;
    let mut b = h.rest;
    let unpacked;
    let px = if d[2] & 8 == 0 {
        b.take(raw)?
    } else {
        // A packet of n bytes gives at most 128 pixels.
        let mut v = Vec::with_capacity(raw.min(b.0.len() * 128));
        while v.len() < raw {
            let n = b.u8()?;
            let count = (n as usize & 127) + 1;
            if n & 128 != 0 {
                let p = b.take(size)?;
                (0..count).for_each(|_| v.extend(p));
            } else {
                v.extend(b.take(count * size)?);
            }
        }
        v.truncate(raw);
        unpacked = v;
        &unpacked
    };
    let mut data = Vec::with_capacity(len);
    match h.kind {
        3 => data.extend(px),
        1 => {
            let step = entry.div_ceil(8);
            for p in px.chunks_exact(size) {
                let i = p.iter().rev().fold(0, |a, b| a << 8 | *b as usize);
                let c = i.checked_sub(first).and_then(|i| palette.get(i * step..(i + 1) * step)).ok_or(Error::Damaged("no such colour"))?;
                data.extend(&colour(entry, c)[..channels]);
            }
        }
        _ => px.chunks_exact(size).for_each(|p| data.extend(&colour(h.bits, p)[..channels])),
    }
    // Written by those who do not know of alpha.
    if channels == 4 && data.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        data.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    }
    let p = Picture { width: h.w, height: h.h, channels, data };
    Ok(match (h.right, h.top) {
        (false, true) => p,
        (false, false) => p.mirrored().turned(2),
        (true, true) => p.mirrored(),
        (true, false) => p.turned(2),
    })
}
