//! PNG (ISO 15948): all colour types and depths, interlaced too; of an animation the picture
//! that stands for it.

use super::{damaged, high, unsupported, Bytes, Error, Limits, Picture, Res, CUT};
use crate::crc::Crc;
use crate::deflate::{deflate_zlib, Inflate};
use std::collections::VecDeque;
use std::io::Read;

const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";

fn crc(kind: &[u8], data: &[u8]) -> u32 {
    let mut c = Crc::new();
    c.update(kind);
    c.update(data);
    c.value()
}

/// Kind, data, whether its checksum holds.
struct Chunks<'a>(Bytes<'a>);

impl<'a> Iterator for Chunks<'a> {
    type Item = Res<([u8; 4], &'a [u8], bool)>;
    fn next(&mut self) -> Option<Self::Item> {
        let b = &mut self.0;
        if b.0.is_empty() {
            return None;
        }
        let mut read = || -> Res<_> {
            let n = b.be32()? as usize;
            let kind = b.array()?;
            let data = b.take(n)?;
            Ok((kind, data, b.be32()? == crc(&kind, data)))
        };
        let r = read();
        if r.is_err() {
            self.0 = Bytes(&[]);
        }
        Some(r)
    }
}

fn chunks(d: &[u8]) -> Res<Chunks<'_>> {
    d.strip_prefix(&SIGNATURE).map(|d| Chunks(Bytes(d))).ok_or(Error::Damaged("no signature"))
}

struct Head {
    w: u32,
    h: u32,
    depth: usize,
    colour: u8,
    interlaced: bool,
}

impl Head {
    fn read(d: &[u8]) -> Res<Head> {
        let Some((_, h, true)) = chunks(d)?.next().transpose()?.filter(|c| c.0 == *b"IHDR") else { return damaged("no header") };
        let mut b = Bytes(h);
        let (w, h) = (b.be32()?, b.be32()?);
        let [depth, colour, packing, filter, interlace] = b.array()?;
        let known = match colour {
            0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
            3 => matches!(depth, 1 | 2 | 4 | 8),
            2 | 4 | 6 => matches!(depth, 8 | 16),
            _ => false,
        };
        if !known || w == 0 || h == 0 {
            return damaged("bad header");
        }
        if packing != 0 || filter != 0 || interlace > 1 {
            return unsupported("this kind of PNG");
        }
        Ok(Head { w, h, depth: depth as usize, colour, interlaced: interlace == 1 })
    }

    /// Samples of a pixel in the file.
    fn samples(&self) -> usize {
        [1, 0, 3, 1, 2, 0, 4][self.colour as usize]
    }

    /// Bytes of a row that is `w` pixels wide, without its filter.
    fn row(&self, w: u32) -> u64 {
        (u64::from(w) * (self.samples() * self.depth) as u64).div_ceil(8)
    }
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    Head::read(d).map(|h| (h.w, h.h))
}

pub fn exif(d: &[u8]) -> Option<&[u8]> {
    chunks(d).ok()?.map_while(Result::ok).find(|c| c.0 == *b"eXIf" && c.2).map(|c| c.1)
}

/// First column and row, and the steps, of the seven passes.
const PASSES: [(u32, u32, u32, u32); 7] = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];

pub fn decode(d: &[u8], limits: &Limits) -> Res<Picture> {
    let head = Head::read(d)?;
    let (mut palette, mut clear, mut packed) = (&[][..], None, VecDeque::new());
    for c in chunks(d)? {
        // Enough of the picture may be there.
        let Ok((kind, data, whole)) = c else { break };
        if !whole {
            if kind[0].is_ascii_lowercase() {
                continue;
            }
            return damaged("checksum mismatch");
        }
        match &kind {
            b"PLTE" => palette = data,
            b"tRNS" => clear = Some(data),
            b"IDAT" => packed.push_back(data),
            b"IEND" => break,
            _ => {}
        }
    }
    if head.colour == 3 && palette.len() < 3 {
        return damaged("no palette");
    }
    let clear = clear.filter(|c| match head.colour {
        0 => c.len() >= 2,
        2 => c.len() >= 6,
        3 => true,
        _ => false,
    });
    let channels = match head.colour {
        3 => 3 + clear.is_some() as usize,
        _ => head.samples() + clear.is_some() as usize,
    };
    let len = limits.bytes(head.w, head.h, channels)?;
    let passes: Vec<_> = if head.interlaced { PASSES.to_vec() } else { vec![(0, 0, 1, 1)] };
    let passes: Vec<_> = passes
        .into_iter()
        .map(|(x, y, dx, dy)| ((x, y, dx, dy), head.w.saturating_sub(x).div_ceil(dx), head.h.saturating_sub(y).div_ceil(dy)))
        .filter(|(_, w, h)| *w > 0 && *h > 0)
        .collect();
    let want: u64 = passes.iter().map(|(_, w, h)| (head.row(*w) + 1) * u64::from(*h)).sum();
    // Not made larger than what is packed can give.
    let packed_len: usize = packed.iter().map(|p| p.len()).sum();
    let mut raw = Vec::with_capacity(want.min(packed_len as u64 * 1032 + 64) as usize);
    let mut from = Parts(packed);
    let mut zlib = [0; 2];
    from.read_exact(&mut zlib).map_err(|_| CUT)?;
    if zlib[0] & 15 != 8 || !u16::from_be_bytes(zlib).is_multiple_of(31) {
        return damaged("bad zlib header");
    }
    Inflate::new(from).take(want).read_to_end(&mut raw).map_err(|_| Error::Damaged("bad data"))?;
    if (raw.len() as u64) < want {
        return Err(CUT);
    }

    let look = Look { colour: head.colour, depth: head.depth, clear, table: table(palette.as_chunks().0, clear.unwrap_or(&[])) };
    let bpp = (head.samples() * head.depth).div_ceil(8);
    let mut data = vec![0; len];
    let mut rest = &mut raw[..];
    let mut line = Vec::new();
    for ((x, y, dx, dy), w, h) in passes {
        let n = head.row(w) as usize;
        let (part, after) = rest.split_at_mut((n + 1) * h as usize);
        rest = after;
        unfilter(part, n, bpp)?;
        for (i, row) in part.chunks_exact(n + 1).enumerate() {
            let to = &mut data[(y as usize + i * dy as usize) * head.w as usize * channels..][..head.w as usize * channels];
            if dx == 1 {
                look.expand(&row[1..], to, channels);
            } else {
                line.resize(w as usize * channels, 0);
                look.expand(&row[1..], &mut line, channels);
                to[x as usize * channels..].chunks_mut(dx as usize * channels).zip(line.chunks_exact(channels)).for_each(|(a, b)| a[..channels].copy_from_slice(b));
            }
        }
    }
    Ok(Picture { width: head.w, height: head.h, channels, data })
}

/// Pieces of data read as one.
struct Parts<'a>(VecDeque<&'a [u8]>);

impl Read for Parts<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while let Some(p) = self.0.front_mut() {
            let n = p.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            self.0.pop_front();
        }
        Ok(0)
    }
}

/// Takes the filters off rows of a filter byte and `n` bytes each.
fn unfilter(d: &mut [u8], n: usize, bpp: usize) -> Res<()> {
    match bpp {
        1 => rows::<1>(d, n),
        2 => rows::<2>(d, n),
        3 => rows::<3>(d, n),
        4 => rows::<4>(d, n),
        6 => rows::<6>(d, n),
        _ => rows::<8>(d, n),
    }
}

fn rows<const N: usize>(d: &mut [u8], n: usize) -> Res<()> {
    let first = vec![0; n + 1];
    let mut above = &first[..];
    for row in d.chunks_exact_mut(n + 1) {
        let (kind, now) = (row[0], &mut row[1..]);
        let up = &above[1..];
        match kind {
            0 => {}
            1 => {
                let mut left = [0; N];
                for p in now.as_chunks_mut::<N>().0 {
                    p.iter_mut().zip(left).for_each(|(p, l)| *p = p.wrapping_add(l));
                    left = *p;
                }
            }
            2 => now.iter_mut().zip(up).for_each(|(p, u)| *p = p.wrapping_add(*u)),
            3 => {
                let mut left = [0; N];
                for (p, u) in now.as_chunks_mut::<N>().0.iter_mut().zip(up.as_chunks::<N>().0) {
                    for i in 0..N {
                        p[i] = p[i].wrapping_add(((u16::from(left[i]) + u16::from(u[i])) / 2) as u8);
                    }
                    left = *p;
                }
            }
            4 => {
                let (mut left, mut corner) = ([0i16; N], [0i16; N]);
                for (p, u) in now.as_chunks_mut::<N>().0.iter_mut().zip(up.as_chunks::<N>().0) {
                    for i in 0..N {
                        let (a, b, c) = (left[i], i16::from(u[i]), corner[i]);
                        let (pa, pb) = (b - c, a - c);
                        let pc = (pa + pb).abs();
                        let (pa, pb) = (pa.abs(), pb.abs());
                        let best = if pb <= pc { b } else { c };
                        let best = if pa <= pb && pa <= pc { a } else { best };
                        p[i] = p[i].wrapping_add(best as u8);
                        left[i] = i16::from(p[i]);
                        corner[i] = b;
                    }
                }
            }
            _ => return damaged("bad filter"),
        }
        above = row;
    }
    Ok(())
}

/// What the samples mean.
struct Look<'a> {
    colour: u8,
    depth: usize,
    clear: Option<&'a [u8]>,
    table: [[u8; 4]; 256],
}

fn table(palette: &[[u8; 3]], clear: &[u8]) -> [[u8; 4]; 256] {
    std::array::from_fn(|i| {
        let [r, g, b] = palette.get(i).copied().unwrap_or_default();
        [r, g, b, clear.get(i).copied().unwrap_or(255)]
    })
}

impl Look<'_> {
    fn expand(&self, row: &[u8], out: &mut [u8], channels: usize) {
        let small = |i: usize| row[i * self.depth / 8] >> (8 - self.depth - i * self.depth % 8) & ((1u16 << self.depth) - 1) as u8;
        match (self.colour, self.depth) {
            (3, 8) if channels == 3 => out.as_chunks_mut::<3>().0.iter_mut().zip(row).for_each(|(o, v)| *o = *self.table[*v as usize].first_chunk().expect("four")),
            (3, 8) => out.as_chunks_mut::<4>().0.iter_mut().zip(row).for_each(|(o, v)| *o = self.table[*v as usize]),
            (3, _) => out.chunks_exact_mut(channels).enumerate().for_each(|(i, o)| o.copy_from_slice(&self.table[small(i) as usize][..channels])),
            (0, 1..=8) => {
                let (step, clear) = ((255 / ((1u16 << self.depth) - 1)) as u8, self.clear.map(|c| u16::from_be_bytes([c[0], c[1]])));
                match clear {
                    None if self.depth == 8 => out.copy_from_slice(row),
                    None => out.iter_mut().enumerate().for_each(|(i, o)| *o = small(i) * step),
                    Some(c) => out.as_chunks_mut::<2>().0.iter_mut().enumerate().for_each(|(i, o)| *o = [small(i) * step, if u16::from(small(i)) == c { 0 } else { 255 }]),
                }
            }
            (_, 8) => match self.clear {
                None => out.copy_from_slice(row),
                Some(c) => {
                    let c = [0, 2, 4].map(|i| u16::from_be_bytes([c[i], c[i + 1]]));
                    out.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<3>().0).for_each(|(o, p)| *o = [p[0], p[1], p[2], if p.map(u16::from) == c { 0 } else { 255 }]);
                }
            },
            _ => {
                let n = if self.clear.is_some() { channels - 1 } else { channels };
                for (o, p) in out.chunks_exact_mut(channels).zip(row.chunks_exact(n * 2)) {
                    o.iter_mut().zip(p.as_chunks().0).for_each(|(o, p)| *o = high(u16::from_be_bytes(*p)));
                    if let Some(c) = self.clear {
                        o[n] = if p == &c[..n * 2] { 0 } else { 255 };
                    }
                }
            }
        }
    }
}

/// `level` as of deflate.
pub fn encode(p: &Picture, level: u8) -> Vec<u8> {
    let (n, stride) = (p.channels, p.width as usize * p.channels);
    let mut raw = Vec::with_capacity((stride + 1) * p.height as usize);
    let blank = vec![0; stride];
    let mut above = &blank[..];
    let mut tries = [(); 5].map(|_| vec![0; stride]);
    for row in p.data.chunks_exact(stride.max(1)) {
        for (kind, to) in tries.iter_mut().enumerate() {
            for i in 0..stride {
                let (a, c) = if i < n { (0, 0) } else { (row[i - n], above[i - n]) };
                let b = above[i];
                to[i] = row[i].wrapping_sub(match kind {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                    _ => {
                        let at = i16::from(a) + i16::from(b) - i16::from(c);
                        [a, b, c].into_iter().min_by_key(|v| (at - i16::from(*v)).abs()).unwrap_or(0)
                    }
                });
            }
        }
        // The one that leaves the smallest numbers mostly packs best.
        let best = (0..5).min_by_key(|k| tries[*k].iter().map(|v| u64::from((*v as i8).unsigned_abs())).sum::<u64>()).unwrap_or(0);
        raw.push(best as u8);
        raw.extend(&tries[best]);
        above = row;
    }
    let mut out = SIGNATURE.to_vec();
    let mut put = |kind: &[u8; 4], d: &[u8]| {
        out.extend((d.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(d);
        out.extend(crc(kind, d).to_be_bytes());
    };
    let mut head = [p.width.to_be_bytes(), p.height.to_be_bytes()].concat();
    head.extend([8, [0, 4, 2, 6][n - 1], 0, 0, 0]);
    put(b"IHDR", &head);
    put(b"IDAT", &deflate_zlib(&raw, level));
    put(b"IEND", &[]);
    out
}
