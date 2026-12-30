//! Windows and OS/2 bitmaps, plain, run-length packed or with bit masks; also as they lie in
//! icons.

use super::{damaged, unsupported, Bytes, Error, Limits, Picture, Res, CUT};

struct Head<'a> {
    w: u32,
    h: u32,
    down: bool,
    bits: usize,
    /// 1 and 2: packed runs of 8 and 4 bits.
    packing: u32,
    /// Red, green, blue, alpha.
    masks: Option<[u32; 4]>,
    palette: Vec<[u8; 3]>,
    /// Behind the header and the palette.
    rest: &'a [u8],
}

/// From the info header on.
fn head(d: &[u8]) -> Res<Head<'_>> {
    let mut b = Bytes(d);
    let len = b.le32()? as usize;
    if len == 12 {
        let (w, h, _, bits) = (b.le16()?, b.le16()?, b.le16()?, b.le16()? as usize);
        let mut palette = Vec::new();
        if bits <= 8 {
            palette.extend(b.take(3 << bits)?.as_chunks::<3>().0.iter().map(|[b, g, r]| [*r, *g, *b]));
        }
        return Ok(Head { w: w.into(), h: h.into(), down: false, bits, packing: 0, masks: None, palette, rest: b.0 });
    }
    if !(16..=1024).contains(&len) {
        return damaged("bad header");
    }
    // Short ones leave out what is zero.
    let mut full = [0; 124];
    let own = d.get(4..len).ok_or(CUT)?;
    full[4..].iter_mut().zip(own).for_each(|(a, b)| *a = *b);
    b = Bytes(&d[len..]);
    let u32_at = |i: usize| u32::from_le_bytes([full[i], full[i + 1], full[i + 2], full[i + 3]]);
    let (w, h, bits, packing) = (u32_at(4) as i32, u32_at(8) as i32, (u32_at(12) >> 16) as usize, u32_at(16));
    let mut masks = None;
    if matches!(packing, 3 | 6) {
        let mut m = [40, 44, 48, 52].map(u32_at);
        if len < 52 {
            m = [b.le32()?, b.le32()?, b.le32()?, if packing == 6 { b.le32()? } else { 0 }];
        } else if len < 56 {
            m[3] = 0;
        }
        masks = Some(m);
    }
    let mut palette = Vec::new();
    if bits <= 8 {
        let n = match u32_at(32) as usize {
            0 => 1 << bits,
            n => n.min(256),
        };
        // Files that say too much of it still show.
        let n = n.min(b.0.len() / 4);
        palette.extend(b.take(n * 4)?.as_chunks::<4>().0.iter().map(|[b, g, r, _]| [*r, *g, *b]));
    }
    if w <= 0 || h == 0 {
        return damaged("no size");
    }
    Ok(Head { w: w as u32, h: h.unsigned_abs(), down: h < 0, bits, packing: if masks.is_some() { 0 } else { packing }, masks, palette, rest: b.0 })
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    head(d.get(14..).ok_or(CUT)?).map(|h| (h.w, h.h))
}

pub fn decode(d: &[u8], limits: &Limits) -> Res<Picture> {
    let h = head(d.get(14..).ok_or(CUT)?)?;
    let at = Bytes(&d[10..]).le32()? as usize;
    // Zero, or into the header: the pixels follow it.
    let px = if at < d.len() - h.rest.len() { h.rest } else { d.get(at..).ok_or(CUT)? };
    pixels(&h, px, limits).map(|p| p.0)
}

/// How many bits a mask has, and how far up they lie.
fn field(mask: u32) -> (u32, u32) {
    let at = mask.trailing_zeros() & 31;
    (at, mask >> at)
}

fn pixels<'a>(h: &Head, d: &'a [u8], limits: &Limits) -> Res<(Picture, &'a [u8])> {
    let (w, rows) = (h.w as usize, h.h as usize);
    let alpha = h.masks.is_some_and(|m| m[3] != 0);
    let channels = 3 + alpha as usize;
    let len = limits.bytes(h.w, h.h, channels)?;
    let to_row = |y: usize| if h.down { y } else { rows - 1 - y };
    let colour = |i: u8| h.palette.get(i as usize).copied().unwrap_or_default();
    let mut data;
    let mut rest: &[u8] = &[];
    if h.packing == 0 {
        if !matches!(h.bits, 1 | 2 | 4 | 8 | 16 | 24 | 32) || h.bits < 16 && h.masks.is_some() {
            return unsupported("this depth");
        }
        let stride = (w * h.bits).div_ceil(32) * 4;
        // The padding of the last row may be missing.
        let need = stride.checked_mul(rows).ok_or(Error::TooLarge)?;
        if d.len() + 3 < need {
            return Err(CUT);
        }
        data = vec![0; len];
        rest = d.get(need..).unwrap_or(&[]);
        let masks = h.masks.unwrap_or(if h.bits == 16 { [0x7c00, 0x3e0, 0x1f, 0] } else { [0xff_0000, 0xff00, 0xff, 0] });
        let fields = masks.map(field);
        let plain = h.bits == 32 && masks[..3] == [0xff_0000, 0xff00, 0xff] && matches!(masks[3], 0 | 0xff00_0000);
        let mixed = |v: u32, o: &mut [u8]| {
            for (o, (at, max)) in o.iter_mut().zip(fields) {
                let (v, max) = (u64::from(v >> at & max), u64::from(max.max(1)));
                *o = ((v * 255 + max / 2) / max) as u8;
            }
        };
        for (y, row) in d.chunks(stride).take(rows).enumerate() {
            let out = &mut data[to_row(y) * w * channels..][..w * channels];
            match h.bits {
                24 => out.as_chunks_mut::<3>().0.iter_mut().zip(row.as_chunks::<3>().0).for_each(|(o, [b, g, r])| *o = [*r, *g, *b]),
                32 if plain && alpha => out.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0).for_each(|(o, [b, g, r, a])| *o = [*r, *g, *b, *a]),
                32 if plain => out.as_chunks_mut::<3>().0.iter_mut().zip(row.as_chunks::<4>().0).for_each(|(o, [b, g, r, _])| *o = [*r, *g, *b]),
                32 => out.chunks_exact_mut(channels).zip(row.as_chunks::<4>().0).for_each(|(o, v)| mixed(u32::from_le_bytes(*v), o)),
                16 => out.chunks_exact_mut(channels).zip(row.as_chunks::<2>().0).for_each(|(o, v)| mixed(u16::from_le_bytes(*v).into(), o)),
                n => {
                    for (i, o) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                        let v = row.get(i * n / 8).copied().unwrap_or(0) >> (8 - n - i * n % 8);
                        *o = colour(v & ((1u16 << n) - 1) as u8);
                    }
                }
            }
        }
    } else {
        if !matches!((h.packing, h.bits), (1, 8) | (2, 4)) {
            return unsupported("this packing");
        }
        let first = colour(0);
        data = first.iter().copied().cycle().take(len).collect();
        let mut b = Bytes(d);
        let (mut x, mut y) = (0, 0);
        let mut put = |x: &mut usize, y: usize, v: u8| {
            if *x < w && y < rows {
                data[(to_row(y) * w + *x) * 3..][..3].copy_from_slice(&colour(v));
            }
            *x += 1;
        };
        // One that is cut shows as far as it goes.
        while let Ok([n, v]) = b.array::<2>() {
            match (n, v) {
                (0, 0) => (x, y) = (0, y + 1),
                (0, 1) => break,
                (0, 2) => {
                    let Ok([dx, dy]) = b.array::<2>() else { break };
                    (x, y) = (x + dx as usize, y + dy as usize);
                }
                (0, n) => {
                    let n = n as usize;
                    let len = if h.bits == 8 { n } else { n.div_ceil(2) };
                    let Ok(part) = b.take(len.next_multiple_of(2)) else { break };
                    for i in 0..n {
                        put(&mut x, y, if h.bits == 8 { part[i] } else { part[i / 2] >> (4 - i % 2 * 4) & 15 });
                    }
                }
                (n, v) => (0..n).for_each(|i| put(&mut x, y, if h.bits == 8 { v } else { v >> (4 - i % 2 * 4) & 15 })),
            }
            if y >= rows {
                break;
            }
        }
    }
    Ok((Picture { width: h.w, height: h.h, channels, data }, rest))
}

/// The size of the bitmap of an icon.
pub fn icon_size(d: &[u8]) -> Res<(u32, u32)> {
    head(d).map(|h| (h.w, h.h / 2))
}

/// The bitmap of an icon, with the mask behind it as alpha.
pub fn icon(d: &[u8], limits: &Limits) -> Res<Picture> {
    let mut h = head(d)?;
    // Both together are told as the height.
    h.h /= 2;
    if h.bits == 32 && h.masks.is_none() {
        h.masks = Some([0xff_0000, 0xff00, 0xff, 0xff00_0000]);
    }
    limits.bytes(h.w, h.h.max(1), 4)?;
    let (p, mask) = pixels(&h, h.rest, limits)?;
    let mut p = p.to_rgba();
    if h.bits < 32 || p.data.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        let w = p.width as usize;
        let stride = w.div_ceil(32) * 4;
        p.data.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
        for (row, bits) in p.data.chunks_exact_mut(w * 4).rev().zip(mask.chunks(stride)) {
            for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                if bits.get(x / 8).is_some_and(|b| b >> (7 - x % 8) & 1 != 0) {
                    p[3] = 0;
                }
            }
        }
    }
    Ok(p)
}
