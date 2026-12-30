//! LZW as GIF and TIFF write it.

/// Which way the codes lie in the bytes, and TIFF's habit of widening them one code early.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Gif,
    Tiff,
}

/// Unpacks to at most `max` bytes. `bits` is the width of a symbol. Damage ends it: what came
/// before is returned.
pub fn unpack(d: &[u8], bits: u32, kind: Kind, max: usize) -> Vec<u8> {
    let (clear, end) = (1usize << bits, (1usize << bits) + 1);
    let early = (kind == Kind::Tiff) as usize;
    // Where each code's text lies in what is out already; the text of a new code is that of the
    // last one and the byte behind it.
    let mut place = [(0u32, 0u32); 4096];
    let mut out: Vec<u8> = Vec::with_capacity(max.min(d.len().saturating_mul(64)));
    let (mut width, mut next, mut last) = (bits + 1, end + 1, None::<(u32, u32)>);
    let (mut held, mut n, mut bytes) = (0u64, 0u32, d.iter());
    while out.len() < max {
        while n < width {
            let Some(b) = bytes.next() else { return out };
            match kind {
                Kind::Gif => held |= u64::from(*b) << n,
                Kind::Tiff => held = held << 8 | u64::from(*b),
            }
            n += 8;
        }
        n -= width;
        let mask = (1u64 << width) - 1;
        let code = match kind {
            Kind::Gif => {
                let c = held & mask;
                held >>= width;
                c
            }
            Kind::Tiff => held >> n & mask,
        } as usize;
        if code == clear {
            (width, next, last) = (bits + 1, end + 1, None);
            continue;
        }
        if code == end {
            break;
        }
        let at = out.len();
        // The last text and the first byte of this one make a new code.
        let fresh = last.filter(|_| next < 4096);
        if let Some((from, len)) = fresh {
            place[next] = (from, len + 1);
        }
        if code < clear {
            out.push(code as u8);
        } else {
            if code > next || code == next && fresh.is_none() {
                return out;
            }
            let (from, len) = place[code];
            let (from, len) = (from as usize, (len as usize).min(max - at));
            if from + len <= at {
                out.extend_from_within(from..from + len);
            } else {
                (from..from + len).for_each(|i| out.push(out[i]));
            }
        }
        if fresh.is_some() {
            next += 1;
        }
        if next + early >= 1 << width && width < 12 {
            width += 1;
        }
        last = Some((at as u32, (out.len() - at) as u32));
    }
    out
}
