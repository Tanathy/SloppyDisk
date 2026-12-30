//! Icons and cursors: the largest picture, of those the one with the most colours.

use super::{bmp, damaged, png, Bytes, Limits, Picture, Res, CUT};

/// The entries lie inside the file.
pub fn looks_like(d: &[u8]) -> bool {
    best(d).is_ok()
}

fn best(d: &[u8]) -> Res<&[u8]> {
    let mut b = Bytes(d);
    b.take(2)?;
    let (kind, n) = (b.le16()?, b.le16()?);
    let mut found = None;
    for _ in 0..n {
        let [w, h, _, _, _, _, lo, hi] = b.array()?;
        let (len, at) = (b.le32()? as usize, b.le32()? as usize);
        let side = |v: u8| if v == 0 { 256 } else { u32::from(v) };
        // A cursor has its hot spot there.
        let bits = if kind == 1 { u16::from_le_bytes([lo, hi]) } else { 0 };
        let rank = (side(w) * side(h), bits);
        let Some(part) = d.get(at..).filter(|p| p.len() > 16) else { continue };
        if found.is_none_or(|(r, _)| rank > r) {
            found = Some((rank, &part[..len.min(part.len())]));
        }
    }
    match found {
        Some((_, part)) => Ok(part),
        None => damaged("no picture"),
    }
}

fn is_png(d: &[u8]) -> bool {
    d.starts_with(b"\x89PNG")
}

pub fn size(d: &[u8]) -> Res<(u32, u32)> {
    let d = best(d)?;
    if is_png(d) { png::size(d) } else { bmp::icon_size(d) }
}

pub fn decode(d: &[u8], limits: &Limits) -> Res<Picture> {
    let d = best(d)?;
    if d.is_empty() {
        return Err(CUT);
    }
    if is_png(d) { png::decode(d, limits) } else { bmp::icon(d, limits) }
}
