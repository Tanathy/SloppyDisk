//! GIF: the first picture, on its canvas.

use super::{damaged, lzw, Bytes, Error, Limits, Picture, Res};

struct Head<'a> {
    w: u32,
    h: u32,
    palette: &'a [[u8; 3]],
    clear: Option<u8>,
    /// Behind the first picture's descriptor.
    frame: Frame<'a>,
}

struct Frame<'a> {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    interlaced: bool,
    data: Bytes<'a>,
}

fn read(d: &[u8]) -> Res<Head<'_>> {
    let mut b = Bytes(d);
    b.take(6)?;
    let (w, h, flags) = (b.le16()?, b.le16()?, b.u8()?);
    b.take(2)?;
    let colours = |b: &mut Bytes<'_>, flags: u8| -> Res<&[[u8; 3]]> {
        if flags & 0x80 == 0 {
            return Ok(&[]);
        }
        let n = 3 << ((flags & 7) + 1);
        let at = d.len() - b.0.len();
        b.take(n)?;
        Ok(d[at..at + n].as_chunks().0)
    };
    let mut palette = colours(&mut b, flags)?;
    let mut clear = None;
    loop {
        match b.u8()? {
            0x21 => {
                let kind = b.u8()?;
                loop {
                    let n = b.u8()? as usize;
                    let part = b.take(n)?;
                    if n == 0 {
                        break;
                    }
                    if let (0xf9, [flags, _, _, c, ..]) = (kind, part) {
                        clear = (flags & 1 != 0).then_some(*c);
                    }
                }
            }
            0x2c => {
                let [x, y, fw, fh] = [b.le16()?, b.le16()?, b.le16()?, b.le16()?];
                let flags = b.u8()?;
                let own = colours(&mut b, flags)?;
                if !own.is_empty() {
                    palette = own;
                }
                let frame = Frame { x: x.into(), y: y.into(), w: fw.into(), h: fh.into(), interlaced: flags & 0x40 != 0, data: b };
                let (w, h) = if w == 0 || h == 0 { (fw, fh) } else { (w, h) };
                return Ok(Head { w: w.into(), h: h.into(), palette, clear, frame });
            }
            // Some writers leave a byte too much between the blocks.
            0 => {}
            _ => return damaged("no picture"),
        }
    }
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    read(d).map(|h| (h.w, h.h))
}

pub fn decode(d: &[u8], limits: &Limits) -> Res<Picture> {
    let Head { w, h, palette, clear, frame: mut f } = read(d)?;
    let mut data = vec![0; limits.bytes(w, h, 4)?];
    limits.bytes(f.w.max(1) as u32, f.h.max(1) as u32, 1)?;
    let bits = f.data.u8()?;
    if !(1..=11).contains(&bits) {
        return damaged("bad code size");
    }
    let mut packed = Vec::new();
    while let Ok(n @ 1..) = f.data.u8() {
        let n = (n as usize).min(f.data.0.len());
        packed.extend(f.data.take(n)?);
    }
    let px = lzw::unpack(&packed, bits.into(), lzw::Kind::Gif, f.w * f.h);
    if px.is_empty() && f.w * f.h > 0 {
        return Err(Error::Damaged("no data"));
    }
    let table: [[u8; 4]; 256] = std::array::from_fn(|i| {
        let [r, g, b] = palette.get(i).copied().unwrap_or_default();
        [r, g, b, if clear == Some(i as u8) { 0 } else { 255 }]
    });
    let order: Vec<usize> = if f.interlaced {
        [(0, 8), (4, 8), (2, 4), (1, 2)].into_iter().flat_map(|(from, step)| (from..f.h).step_by(step)).collect()
    } else {
        (0..f.h).collect()
    };
    let (w, h) = (w as usize, h as usize);
    for (y, row) in order.into_iter().zip(px.chunks(f.w.max(1))) {
        if f.y + y < h && f.x < w {
            let to = &mut data[((f.y + y) * w + f.x) * 4..(f.y + y + 1) * w * 4];
            to.as_chunks_mut().0.iter_mut().zip(row).for_each(|(o, v)| *o = table[*v as usize]);
        }
    }
    Ok(Picture { width: w as u32, height: h as u32, channels: 4, data })
}
