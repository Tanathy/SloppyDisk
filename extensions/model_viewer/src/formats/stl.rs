//! STL, binary and text.

use super::{le, nums, Res, BAD};
use crate::geo::{Geo, Up};
use crate::math::{M4, V3};

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    let n = le::<4>(b, 80).map_or(0, u32::from_le_bytes) as usize;
    // Some programs start a binary file with "solid" too: the length decides.
    let text = b.trim_ascii_start().starts_with(b"solid") && b.len() != 84 + n * 50;
    if !text {
        let recs = b.get(84..).ok_or(BAD)?.as_chunks::<50>().0;
        for r in recs.iter().take(n) {
            let v = |k: usize| f32::from_le_bytes(le(r, 12 + k * 4).unwrap_or_default()) as f64;
            let a = g.points(&M4::ID, [[v(0), v(1), v(2)], [v(3), v(4), v(5)], [v(6), v(7), v(8)]]);
            g.tri(a, a + 1, a + 2);
        }
        return Ok(Up::Z);
    }
    let mut face: Vec<V3> = Vec::new();
    for l in b.split(|c| *c == b'\n' || *c == b'\r') {
        let l = l.trim_ascii();
        if let Some(r) = l.strip_prefix(b"vertex") {
            let mut v = nums(std::str::from_utf8(r).unwrap_or(""));
            face.push([v.next().unwrap_or(0.0), v.next().unwrap_or(0.0), v.next().unwrap_or(0.0)]);
        } else if l.starts_with(b"endloop") {
            let a = g.points(&M4::ID, face.drain(..));
            let ids: Vec<u32> = (a..g.pts.len() as u32).collect();
            g.poly(&ids);
        }
    }
    Ok(Up::Z)
}
