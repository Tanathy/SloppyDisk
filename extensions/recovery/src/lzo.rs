//! LZO1X decompression, and the Btrfs framing around it: a total length, then
//! segments (length + LZO1X stream, one page each) whose length field never
//! crosses a 4 KiB boundary. Every read and back-reference is bounds-checked:
//! a broken stream gives None.

/// What an instruction byte below 16 means depends on what came before it.
#[derive(Clone, Copy)]
enum After {
    /// A match with no literals after it: a literal run.
    Match,
    /// A literal run of 4 or more: a 3-byte match up to 0x800 + 1024 back.
    Run,
    /// 1-3 literals after a match: a 2-byte match up to 1024 back.
    Few,
}

/// One LZO1X stream, at most `limit` bytes out.
pub fn lzo1x(d: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut o: Vec<u8> = Vec::new();
    let mut i = 0;
    let lit = |o: &mut Vec<u8>, i: &mut usize, n: usize| -> Option<()> {
        let s = d.get(*i..*i + n)?;
        if o.len() + n > limit {
            return None;
        }
        o.extend_from_slice(s);
        *i += n;
        Some(())
    };
    let copy = |o: &mut Vec<u8>, back: usize, n: usize| -> Option<()> {
        if back == 0 || back > o.len() || o.len() + n > limit {
            return None;
        }
        let from = o.len() - back;
        for k in 0..n {
            o.push(o[from + k]);
        }
        Some(())
    };
    let byte = |i: &mut usize| -> Option<usize> {
        let b = *d.get(*i)? as usize;
        *i += 1;
        Some(b)
    };
    // A length carried on in zero bytes (255 each) and a closing byte.
    let long = |i: &mut usize, base: usize| -> Option<usize> {
        let mut t = base;
        while *d.get(*i)? == 0 {
            t += 255;
            *i += 1;
        }
        Some(t + byte(i)?)
    };
    let mut state = After::Match;
    if *d.first()? > 17 {
        let t = byte(&mut i)? - 17;
        lit(&mut o, &mut i, t)?;
        state = if t < 4 { After::Few } else { After::Run };
    }
    loop {
        let t = byte(&mut i)?;
        if t < 16 {
            match state {
                After::Match => {
                    let n = if t == 0 { long(&mut i, 15)? } else { t } + 3;
                    lit(&mut o, &mut i, n)?;
                    state = After::Run;
                    continue;
                }
                After::Run => copy(&mut o, 1 + 0x800 + (t >> 2) + (byte(&mut i)? << 2), 3)?,
                After::Few => copy(&mut o, 1 + (t >> 2) + (byte(&mut i)? << 2), 2)?,
            }
        } else if t >= 64 {
            copy(&mut o, 1 + ((t >> 2) & 7) + (byte(&mut i)? << 3), (t >> 5) + 1)?;
        } else if t >= 32 {
            let n = if t & 31 == 0 { long(&mut i, 31)? } else { t & 31 } + 2;
            let (a, b) = (byte(&mut i)?, byte(&mut i)?);
            copy(&mut o, 1 + (a >> 2) + (b << 6), n)?;
        } else {
            let n = if t & 7 == 0 { long(&mut i, 7)? } else { t & 7 } + 2;
            let (a, b) = (byte(&mut i)?, byte(&mut i)?);
            let back = ((t & 8) << 11) + (a >> 2) + (b << 6);
            if back == 0 {
                return Some(o);
            }
            copy(&mut o, back + 0x4000, n)?;
        }
        // The low two bits of the byte before last: literals after the match.
        let next = (d[i - 2] & 3) as usize;
        if next == 0 {
            state = After::Match;
        } else {
            lit(&mut o, &mut i, next)?;
            state = After::Few;
        }
    }
}

/// A Btrfs LZO extent: segments of one page each, at most `limit` bytes out.
pub fn btrfs(d: &[u8], limit: usize) -> Option<Vec<u8>> {
    let le = |at: usize| d.get(at..at + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()) as usize);
    let total = le(0)?.min(d.len());
    let mut out = Vec::new();
    let mut at = 4;
    while at + 4 <= total && out.len() < limit {
        // A length field does not cross a 4 KiB boundary: it starts on the next.
        if 4096 - at % 4096 < 4 {
            at = at.next_multiple_of(4096);
            continue;
        }
        let n = le(at)?;
        let seg = d.get(at + 4..at + 4 + n)?;
        out.extend(lzo1x(seg, limit - out.len())?);
        at += 4 + n;
    }
    Some(out)
}

#[cfg(test)]
pub mod tests {
    /// Hand-encoded: 3 literals in the first byte, a 2-byte-offset match of 18,
    /// the end marker.
    pub const REPEAT: &[u8] = b"\x14abc\x30\x08\x00\x11\x00\x00";
    /// A literal run, a short match with one literal after it, a 2-byte match
    /// after few literals, a long literal run, the end marker.
    pub const MIXED: &[u8] = b"\x01wxyz\x6D\x00q\x04\x00\x00\x010123456789ABCDEFGHI\x11\x00\x00";

    #[test]
    fn lzo1x_streams() {
        assert_eq!(super::lzo1x(REPEAT, 100).unwrap(), b"abc".repeat(7));
        assert_eq!(super::lzo1x(MIXED, 100).unwrap(), b"wxyzwxyzqzq0123456789ABCDEFGHI");
        assert!(super::lzo1x(MIXED, 10).is_none());
        assert!(super::lzo1x(&MIXED[..12], 100).is_none());
        // A match reaching before the start.
        assert!(super::lzo1x(b"\x14abc\x30\x10\x00\x11\x00\x00", 100).is_none());
        let mut b = Vec::new();
        for seg in [REPEAT, MIXED] {
            b.extend((seg.len() as u32).to_le_bytes());
            b.extend(seg);
        }
        let mut f = ((b.len() + 4) as u32).to_le_bytes().to_vec();
        f.extend(b);
        let mut want = b"abc".repeat(7);
        want.extend(b"wxyzwxyzqzq0123456789ABCDEFGHI");
        assert_eq!(super::btrfs(&f, 100).unwrap(), want);
    }
}
