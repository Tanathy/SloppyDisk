//! WebP: with and without loss, with alpha; of an animation the first picture.

use super::{damaged, unsupported, vp8, vp8l, Bytes, Limits, Picture, Res, CUT};

/// The parts from there on: name and data.
struct Parts<'a>(Bytes<'a>);

impl<'a> Iterator for Parts<'a> {
    type Item = ([u8; 4], &'a [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        let b = &mut self.0;
        let (name, n) = (b.array().ok()?, b.le32().ok()? as usize);
        // The last one may be cut.
        let d = b.take(n.min(b.0.len())).ok()?;
        let _ = b.take(n & 1);
        Some((name, d))
    }
}

fn parts(d: &[u8]) -> Parts<'_> {
    Parts(Bytes(d.get(12..).unwrap_or(&[])))
}

pub fn exif(d: &[u8]) -> Option<&[u8]> {
    parts(d).find(|p| p.0 == *b"EXIF").map(|p| p.1)
}

fn canvas(d: &[u8]) -> Res<(u32, u32)> {
    let mut b = Bytes(d);
    b.take(4)?;
    Ok((b.le24()? + 1, b.le24()? + 1))
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    for (name, d) in parts(d) {
        match &name {
            b"VP8X" => return canvas(d),
            b"VP8 " => return vp8::size(d),
            b"VP8L" => return vp8l::size(d),
            _ => {}
        }
    }
    damaged("no picture")
}

pub fn decode(d: &[u8], limits: &Limits) -> Res<Picture> {
    let mut whole = None;
    for (name, d) in parts(d) {
        match &name {
            b"VP8X" => {
                let (w, h) = canvas(d)?;
                limits.bytes(w, h, 4)?;
                whole = Some((w, h));
            }
            b"ANMF" => {
                let mut b = Bytes(d);
                let (x, y) = (b.le24()? * 2, b.le24()? * 2);
                b.take(10)?;
                let p = one(Parts(b), limits)?;
                let Some((w, h)) = whole.filter(|c| *c != (p.width, p.height)) else { return Ok(p) };
                // On its place, the rest is clear.
                let mut data = vec![0; limits.bytes(w, h, 4)?];
                let p = p.to_rgba();
                if x < w {
                    let n = p.width.min(w - x) as usize * 4;
                    let to = data.chunks_exact_mut(w as usize * 4).skip(y as usize);
                    to.zip(p.data.chunks_exact(p.width as usize * 4)).for_each(|(a, b)| a[x as usize * 4..][..n].copy_from_slice(&b[..n]));
                }
                return Ok(Picture { width: w, height: h, channels: 4, data });
            }
            b"VP8 " | b"VP8L" | b"ALPH" => break,
            _ => {}
        }
    }
    one(parts(d), limits)
}

/// The first picture of these parts, with the alpha that stands before it.
fn one(parts: Parts, limits: &Limits) -> Res<Picture> {
    let mut alpha = None;
    for (name, d) in parts {
        match &name {
            b"ALPH" => alpha = Some(d),
            b"VP8L" => {
                let (width, height, px, clear) = vp8l::decode(d, limits)?;
                let mut data = vec![0; limits.bytes(width, height, 3 + clear as usize)?];
                let split = |p: u32| p.to_be_bytes();
                if clear {
                    data.as_chunks_mut().0.iter_mut().zip(px).for_each(|(o, p)| {
                        let [a, r, g, b] = split(p);
                        *o = [r, g, b, a];
                    });
                } else {
                    data.as_chunks_mut().0.iter_mut().zip(px).for_each(|(o, p)| {
                        let [_, r, g, b] = split(p);
                        *o = [r, g, b];
                    });
                }
                return Ok(Picture { width, height, channels: 3 + clear as usize, data });
            }
            b"VP8 " => {
                let (width, height, data) = vp8::decode(d, limits)?;
                let mut p = Picture { width, height, channels: 3, data };
                if let Some(a) = alpha {
                    let a = clearness(a, width, height)?;
                    limits.bytes(width, height, 4)?;
                    p = p.to_rgba();
                    p.data.as_chunks_mut::<4>().0.iter_mut().zip(a).for_each(|(p, a)| p[3] = a);
                }
                return Ok(p);
            }
            _ => {}
        }
    }
    damaged("no picture")
}

/// Alpha that is stored by itself.
fn clearness(d: &[u8], w: u32, h: u32) -> Res<Vec<u8>> {
    let (how, d) = d.split_first().ok_or(CUT)?;
    let mut a: Vec<u8> = match how & 3 {
        0 => d.get(..w as usize * h as usize).ok_or(CUT)?.to_vec(),
        1 => vp8l::bare(d, w, h)?.into_iter().map(|p| (p >> 8) as u8).collect(),
        _ => return unsupported("this packing"),
    };
    let w = w as usize;
    let guess = how >> 2 & 3;
    if guess == 0 {
        return Ok(a);
    }
    (1..w).for_each(|x| a[x] = a[x].wrapping_add(a[x - 1]));
    for y in 1..h as usize {
        let (above, now) = a[(y - 1) * w..].split_at_mut(w);
        now[0] = now[0].wrapping_add(above[0]);
        for x in 1..w {
            let by = match guess {
                1 => now[x - 1],
                2 => above[x],
                _ => (i16::from(now[x - 1]) + i16::from(above[x]) - i16::from(above[x - 1])).clamp(0, 255) as u8,
            };
            now[x] = now[x].wrapping_add(by);
        }
    }
    Ok(a)
}
