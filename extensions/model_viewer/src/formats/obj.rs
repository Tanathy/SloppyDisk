//! Wavefront OBJ: points, faces, lines. Free-form curves and surfaces are not read.

use super::Res;
use crate::geo::{Geo, Up};
use crate::math::M4;

pub fn load(b: &[u8], g: &mut Geo) -> Res {
    let mut f: Vec<u32> = Vec::new();
    let mut joined: Vec<u8> = Vec::new();
    for l in b.split(|c| *c == b'\n') {
        let l = l.trim_ascii();
        if let Some(l) = l.strip_suffix(b"\\") {
            joined.extend_from_slice(l);
            joined.push(b' ');
            continue;
        }
        joined.extend_from_slice(l);
        line(&joined, g, &mut f);
        joined.clear();
    }
    Ok(Up::Y)
}

fn line(l: &[u8], g: &mut Geo, f: &mut Vec<u32>) {
    let mut w = l.split(|c| c.is_ascii_whitespace()).filter(|t| !t.is_empty());
    let kind = w.next().unwrap_or(b"");
    let text = |t: &[u8]| std::str::from_utf8(t).ok().map(str::to_owned);
    match kind {
        b"v" => {
            let mut v = || w.next().and_then(|t| std::str::from_utf8(t).ok()?.parse::<f64>().ok()).unwrap_or(0.0);
            let p = [v(), v(), v()];
            g.points(&M4::ID, [p]);
        }
        b"f" | b"fo" | b"l" => {
            let n = g.pts.len() as i64;
            f.clear();
            // "point/uv/normal", from 1, or counted back from the last point so far.
            f.extend(w.filter_map(|t| {
                let i: i64 = text(t.split(|c| *c == b'/').next()?)?.parse().ok()?;
                u32::try_from(if i < 0 { n + i } else { i - 1 }).ok().filter(|i| (*i as i64) < n)
            }));
            if kind == b"l" {
                g.lines.extend(f.windows(2).map(|p| [p[0], p[1]]));
            } else {
                g.poly(f);
            }
        }
        b"surf" | b"curv" => g.skipped += 1,
        _ => {}
    }
}
