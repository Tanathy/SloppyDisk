//! TIFF 6 and BigTIFF: the first picture; whole numbers of 1 to 32 bits and fractions, in
//! strips or tiles, plain or packed with LZW, Deflate, PackBits, fax codes, JPEG or Zstandard.

use super::{damaged, fax, high, jpeg, lzw, share, unsupported, Error, Limits, Picture, Res, CUT};
use crate::deflate::Inflate;
use std::io::Read;

/// The numbers of a file: which byte comes first.
#[derive(Clone, Copy, PartialEq)]
struct Order(bool);

impl Order {
    fn number(self, b: &[u8]) -> u64 {
        let add = |a: u64, b: &u8| a << 8 | u64::from(*b);
        if self.0 { b.iter().rev().fold(0, add) } else { b.iter().fold(0, add) }
    }
}

/// The directory of a picture.
pub struct Tags<'a> {
    little: Order,
    /// Tag, bytes of a value, values.
    list: Vec<(u16, usize, &'a [u8])>,
}

impl<'a> Tags<'a> {
    pub fn first(d: &'a [u8]) -> Res<Tags<'a>> {
        let (little, big) = match d {
            [b'I', b'I', b'*', 0, ..] => (true, false),
            [b'M', b'M', 0, b'*', ..] => (false, false),
            [b'I', b'I', b'+', 0, 8, 0, 0, 0, ..] => (true, true),
            [b'M', b'M', 0, b'+', 0, 8, 0, 0, ..] => (false, true),
            _ => return damaged("no signature"),
        };
        let o = Order(little);
        // Widths of a place, of the number of entries, of an entry.
        let (place, count, entry) = if big { (8, 8, 20) } else { (4, 2, 12) };
        let part = |at: usize, n: usize| at.checked_add(n).and_then(|end| d.get(at..end)).ok_or(CUT);
        let at = o.number(part(place, place)?) as usize;
        let n = o.number(part(at, count)?).min(0xffff) as usize;
        let entries = d.get(at + count..).ok_or(CUT)?;
        let mut list = Vec::new();
        for e in entries.chunks_exact(entry).take(n) {
            let size = match o.number(&e[2..4]) {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 | 16..=18 => 8,
                _ => continue,
            };
            let (n, value) = (o.number(&e[4..4 + place]), &e[4 + place..]);
            let Some(len) = usize::try_from(n).ok().and_then(|n| n.checked_mul(size)) else { continue };
            let v = if len <= place { &value[..len] } else if let Ok(v) = part(o.number(value) as usize, len) { v } else { continue };
            list.push((o.number(&e[..2]) as u16, size, v));
        }
        Ok(Tags { little: o, list })
    }

    fn bytes(&self, tag: u16) -> Option<&'a [u8]> {
        self.list.iter().find(|t| t.0 == tag).map(|t| t.2)
    }

    fn numbers(&self, tag: u16) -> Vec<u64> {
        self.list.iter().find(|t| t.0 == tag).map_or(Vec::new(), |t| t.2.chunks_exact(t.1).map(|v| self.little.number(v)).collect())
    }

    pub fn number(&self, tag: u16) -> Option<u64> {
        let t = self.list.iter().find(|t| t.0 == tag)?;
        t.2.get(..t.1).map(|v| self.little.number(v))
    }

    fn size(&self) -> Res<(u32, u32)> {
        let side = |t| self.number(t).and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0);
        side(256).zip(side(257)).ok_or(Error::Damaged("no size"))
    }
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    Tags::first(d)?.size()
}

/// How the samples lie.
struct Layout {
    bits: usize,
    /// 1: whole numbers, 3: fractions.
    format: u64,
    packing: u64,
    predictor: u64,
    photometric: u64,
    /// Luma samples to one of colour, where they lie together.
    sub: (usize, usize),
}

pub fn decode(d: &[u8], limits: &Limits) -> Res<Picture> {
    let t = Tags::first(d)?;
    let (w, h) = t.size()?;
    let samples = t.number(277).unwrap_or(1) as usize;
    let bits = t.numbers(258);
    let packing = t.number(259).unwrap_or(1);
    let photometric = t.number(262).unwrap_or(1);
    let l = Layout {
        bits: bits.first().map_or(1, |b| *b as usize),
        format: t.number(339).unwrap_or(1),
        packing,
        predictor: t.number(317).unwrap_or(1),
        photometric,
        sub: match t.numbers(530)[..] {
            [h, v] => (h as usize, v as usize),
            _ => (2, 2),
        },
    };
    let colours = match photometric {
        0 | 1 | 3 => 1,
        2 | 6 => 3,
        5 => 4,
        _ => return unsupported("these colours"),
    };
    if samples < colours || samples > 64 || bits.iter().any(|b| *b as usize != l.bits) {
        return unsupported("this layout");
    }
    if !matches!((l.format, l.bits), (1 | 4, 1..=32) | (3, 16 | 32 | 64)) || photometric == 3 && (l.format != 1 || l.bits > 16) {
        return unsupported("this kind of numbers");
    }
    limits.bytes(w, h, samples)?;
    let separate = t.number(284) == Some(2) && samples > 1;
    let (w, h) = (w as usize, h as usize);
    let tiled = t.number(322).is_some();
    let (cw, ch) = if tiled {
        (t.number(322).unwrap_or(0) as usize, t.number(323).unwrap_or(0) as usize)
    } else {
        (w, t.number(278).map_or(h, |n| n.min(h as u64) as usize))
    };
    if cw == 0 || ch == 0 || cw > 1 << 20 || ch > 1 << 20 {
        return damaged("bad tiles");
    }
    limits.bytes(cw as u32, ch as u32, samples)?;
    let places = t.numbers(if tiled { 324 } else { 273 });
    let lens = t.numbers(if tiled { 325 } else { 279 });
    let (across, down) = (w.div_ceil(cw), h.div_ceil(ch));
    let planes = if separate { samples } else { 1 };
    if places.len() < across * down * planes {
        return damaged("parts are missing");
    }

    // For each pixel all samples, in 8 bits; colours of a palette as they are.
    let mut px = vec![0u8; w * h * samples];
    let step = if separate { 1 } else { samples };
    for (i, at) in places.iter().take(across * down * planes).enumerate() {
        let (plane, i) = (i / (across * down), i % (across * down));
        let (x, y) = (i % across * cw, i / across * ch);
        let rows = if tiled { ch } else { ch.min(h - y) };
        let from = d.get(*at as usize..).ok_or(CUT)?;
        let part = match lens.get(plane * across * down + i) {
            Some(n) if *n > 0 => &from[..from.len().min(*n as usize)],
            _ => from,
        };
        let part = unpack(&t, &l, part, cw, rows, step, limits)?;
        for (row, line) in part.chunks_exact(cw * step).take(h - y).enumerate() {
            let to = &mut px[((y + row) * w + x) * samples..(y + row + 1) * w * samples];
            if step == samples {
                let n = to.len().min(line.len());
                to[..n].copy_from_slice(&line[..n]);
            } else {
                to.chunks_exact_mut(samples).zip(line).for_each(|(o, v)| o[plane] = *v);
            }
        }
    }

    let extra = t.number(338);
    let alpha = samples == colours + 1 && photometric != 3 && extra.is_none_or(|e| e <= 2) || extra.is_some_and(|e| (1..=2).contains(&e)) && samples > colours;
    let palette = t.numbers(320);
    let n = if colours == 1 && photometric != 3 { 1 } else { 3 };
    let channels = n + alpha as usize;
    let mut data = Vec::with_capacity(limits.bytes(w as u32, h as u32, channels)?);
    let third = palette.len() / 3;
    if photometric == 3 && third == 0 {
        return damaged("no palette");
    }
    // Of 16 bits, but there are files with 8.
    let down = if palette.iter().any(|v| *v > 255) { 8 } else { 0 };
    let ink = |v: u8| if photometric == 0 { 255 - v } else { v };
    for p in px.chunks_exact(samples) {
        let a = p.get(colours).copied().filter(|_| alpha);
        // Colours that hold their alpha already get it taken out.
        let clear = |v: u8| match a {
            Some(a) if extra == Some(1) && a > 0 => (u32::from(v) * 255 / u32::from(a)).min(255) as u8,
            _ => v,
        };
        match photometric {
            3 => data.extend([0, 1, 2].map(|c| palette.get(third * c + p[0] as usize).map_or(0, |v| (*v >> down) as u8))),
            5 => data.extend([p[0], p[1], p[2]].map(|v| share(255 - v, 255 - p[3]))),
            2 | 6 => data.extend([p[0], p[1], p[2]].map(clear)),
            _ => data.push(clear(ink(p[0]))),
        }
        data.extend(a);
    }
    Ok(Picture { width: w as u32, height: h as u32, channels, data })
}

fn pack_bits(d: &[u8], max: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(max.min(d.len() * 64));
    let mut d = d;
    while let ([n, rest @ ..], true) = (d, out.len() < max) {
        d = rest;
        let n = *n as i8;
        if n >= 0 {
            let (a, b) = d.split_at(d.len().min(n as usize + 1));
            out.extend(a);
            d = b;
        } else if let ([v, rest @ ..], true) = (d, n != -128) {
            out.extend(std::iter::repeat_n(*v, 1 + usize::from(n.unsigned_abs())));
            d = rest;
        }
    }
    out.truncate(max);
    out
}

/// A strip or a tile: `w` × `rows` pixels of `n` samples, in 8 bits.
fn unpack(t: &Tags, l: &Layout, d: &[u8], w: usize, rows: usize, n: usize, limits: &Limits) -> Res<Vec<u8>> {
    let turned;
    let d = if t.number(266) == Some(2) && l.packing != 7 {
        turned = d.iter().map(|b| b.reverse_bits()).collect::<Vec<_>>();
        &turned
    } else {
        d
    };
    if l.packing == 7 {
        if l.bits != 8 {
            return unsupported("more than 8 bits a sample");
        }
        let p = jpeg::part(t.bytes(347).unwrap_or(&[]), d, l.photometric == 6, limits)?;
        if p.width as usize != w || p.channels != n || (p.height as usize) < rows {
            return damaged("a part has another size");
        }
        let mut v = p.data;
        v.truncate(w * rows * n);
        return Ok(v);
    }
    let small = l.photometric == 6 && n == 3 && l.sub != (1, 1);
    if small && (!matches!(l.sub, (1 | 2 | 4, 1 | 2 | 4)) || l.bits != 8) {
        return unsupported("these colours");
    }
    let stride = (w * n * l.bits).div_ceil(8);
    let len = if small { w.div_ceil(l.sub.0) * rows.div_ceil(l.sub.1) * (l.sub.0 * l.sub.1 + 2) } else { stride * rows };
    let fax_of = |kind| if l.bits == 1 && n == 1 { Ok(fax::unpack(d, w, rows, kind)) } else { unsupported("fax codes for colours") };
    let mut v = match l.packing {
        1 => d[..d.len().min(len)].to_vec(),
        2 => fax_of(fax::Kind::Rows)?,
        3 => fax_of(fax::Kind::Group3 { two: t.number(292).unwrap_or(0) & 1 != 0 })?,
        4 => fax_of(fax::Kind::Group4)?,
        5 => lzw::unpack(d, 8, lzw::Kind::Tiff, len),
        8 | 0x80b2 => {
            let mut v = Vec::new();
            // What came before the damage counts below.
            let _ = Inflate::new(d.get(2..).ok_or(CUT)?).take(len as u64).read_to_end(&mut v);
            v
        }
        0x8005 => pack_bits(d, len),
        0xc350 => {
            let mut v = Vec::new();
            let _ = crate::zstd::Reader::new(d).take(len as u64).read_to_end(&mut v);
            v
        }
        _ => return unsupported("this packing"),
    };
    if v.len() < len {
        return Err(CUT);
    }
    if small {
        return Ok(joined(&v, l.sub, w, rows));
    }
    let width = l.bits / 8;
    match l.predictor {
        2 if matches!(l.bits, 8 | 16 | 32) => v.chunks_exact_mut(stride).for_each(|r| add_up(r, n, width, t.little)),
        2 if l.bits > 8 => return unsupported("this kind of numbers"),
        3 if l.format == 3 => {
            for r in v.chunks_exact_mut(stride) {
                (n..stride).for_each(|i| r[i] = r[i].wrapping_add(r[i - n]));
                // All first bytes, all second ones ... the highest at the front.
                let planes = r.to_vec();
                for (i, o) in r.iter_mut().enumerate() {
                    let k = if t.little.0 { width - 1 - i % width } else { i % width };
                    *o = planes[k * (stride / width) + i / width];
                }
            }
        }
        _ => {}
    }
    let mut v = if l.format != 3 && l.bits == 8 { v } else { v.chunks_exact(stride).flat_map(|r| to_8(r, w * n, l, t.little)).collect() };
    if l.photometric == 6 && n == 3 {
        v.as_chunks_mut::<3>().0.iter_mut().for_each(|p| *p = jpeg::rgb(p[0], p[1], p[2]));
    }
    Ok(v)
}

/// Each sample was stored as the difference to the one before.
fn add_up(r: &mut [u8], n: usize, width: usize, o: Order) {
    if width == 1 {
        (n..r.len()).for_each(|i| r[i] = r[i].wrapping_add(r[i - n]));
        return;
    }
    for i in (n * width..r.len()).step_by(width) {
        let v = o.number(&r[i..i + width]).wrapping_add(o.number(&r[i - n * width..][..width]));
        let b = v.to_le_bytes();
        r[i..i + width].iter_mut().enumerate().for_each(|(k, r)| *r = b[if o.0 { k } else { width - 1 - k }]);
    }
}

/// `n` samples of a row.
fn to_8(r: &[u8], n: usize, l: &Layout, o: Order) -> Vec<u8> {
    let part = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    match (l.format, l.bits) {
        (3, 16) => r.as_chunks::<2>().0.iter().map(|b| part(half(o.number(b) as u16))).collect(),
        (3, 32) => r.as_chunks::<4>().0.iter().map(|b| part(f32::from_bits(o.number(b) as u32).into())).collect(),
        (3, _) => r.as_chunks::<8>().0.iter().map(|b| part(f64::from_bits(o.number(b)))).collect(),
        (_, 16) if l.photometric == 3 => r.as_chunks::<2>().0.iter().map(|b| o.number(b).min(255) as u8).collect(),
        (_, 16) => r.as_chunks::<2>().0.iter().map(|b| high(o.number(b) as u16)).collect(),
        (_, 24 | 32) => r.chunks_exact(l.bits / 8).map(|b| (o.number(b) >> (l.bits - 8)) as u8).collect(),
        // Those that share bytes lie from the top, whatever the order.
        (_, bits) => {
            let most = (1u64 << bits) - 1;
            (0..n)
                .map(|i| {
                    let at = i * bits;
                    let v = (0..5).fold(0, |a, k| a << 8 | u64::from(r.get(at / 8 + k).copied().unwrap_or(0))) >> (40 - at % 8 - bits) & most;
                    if l.photometric == 3 { v.min(255) as u8 } else { ((v * 255 + most / 2) / most) as u8 }
                })
                .collect()
        }
    }
}

/// A fraction of 16 bits.
fn half(v: u16) -> f64 {
    let (power, rest) = (i32::from(v >> 10 & 31), f64::from(v & 1023) / 1024.0);
    let v64 = match power {
        0 => rest * 2f64.powi(-14),
        31 => f64::MAX,
        p => (1.0 + rest) * 2f64.powi(p - 15),
    };
    if v >> 15 != 0 { -v64 } else { v64 }
}

/// Brightness of a few pixels, then the colour they share.
fn joined(d: &[u8], (sh, sv): (usize, usize), w: usize, rows: usize) -> Vec<u8> {
    let mut out = vec![0; w * rows * 3];
    let across = w.div_ceil(sh);
    for (i, unit) in d.chunks_exact(sh * sv + 2).enumerate() {
        let (x, y) = (i % across * sh, i / across * sv);
        let (cb, cr) = (unit[sh * sv], unit[sh * sv + 1]);
        for (k, v) in unit[..sh * sv].iter().enumerate() {
            let (x, y) = (x + k % sh, y + k / sh);
            if x < w && y < rows {
                out[(y * w + x) * 3..][..3].copy_from_slice(&jpeg::rgb(*v, cb, cr));
            }
        }
    }
    out
}
