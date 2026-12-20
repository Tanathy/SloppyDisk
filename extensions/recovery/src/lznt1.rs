//! LZNT1, NTFS's compression: a compression unit (16 clusters, as a rule) is
//! stored in fewer clusters as 4 KiB chunks, each either raw or LZ77-coded.

const CHUNK: usize = 4096;

/// Decodes one compression unit's stored bytes; a damaged chunk ends it (the
/// rest of the unit reads as zeros).
pub fn decompress(src: &[u8], out: &mut Vec<u8>) {
    let mut i = 0;
    while i + 2 <= src.len() {
        let h = u16::from_le_bytes([src[i], src[i + 1]]) as usize;
        if h == 0 {
            break;
        }
        let end = (i + 2 + (h & 0xFFF) + 1).min(src.len());
        let data = &src[i + 2..end];
        let start = out.len();
        if h & 0x8000 == 0 {
            out.extend_from_slice(&data[..data.len().min(CHUNK)]);
        } else if !chunk(data, out, start) {
            break;
        }
        // A chunk short of 4 KiB that is not the last ends in zeros.
        if end < src.len() && out.len() - start < CHUNK {
            out.resize(start + CHUNK, 0);
        }
        i = end;
    }
}

fn chunk(d: &[u8], out: &mut Vec<u8>, start: usize) -> bool {
    let mut i = 0;
    while i < d.len() {
        let flags = d[i];
        i += 1;
        for bit in 0..8 {
            if i >= d.len() {
                return true;
            }
            if flags & (1 << bit) == 0 {
                out.push(d[i]);
                i += 1;
                continue;
            }
            let Some(t) = d.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize) else { return false };
            i += 2;
            let pos = out.len() - start;
            if pos == 0 {
                return false;
            }
            // The further into the chunk, the more bits the offset takes.
            let mut lbits = 12;
            let mut p = pos - 1;
            while p >= 0x10 {
                p >>= 1;
                lbits -= 1;
            }
            let (off, len) = ((t >> lbits) + 1, (t & ((1 << lbits) - 1)) + 3);
            if off > pos {
                return false;
            }
            for _ in 0..len {
                out.push(out[out.len() - off]);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_back_references_and_raw_chunks() {
        // "abc", then 9 bytes from 3 back; a compressed chunk of 6 bytes.
        let mut s = vec![0x05, 0xB0, 0x08, b'a', b'b', b'c', 0x06, 0x20];
        // A raw chunk follows the first, which is padded to 4 KiB.
        s.extend_from_slice(&[0x02, 0x30, b'x', b'y', b'z']);
        let mut out = Vec::new();
        decompress(&s, &mut out);
        assert_eq!(&out[..12], b"abcabcabcabc");
        assert!(out[12..CHUNK].iter().all(|&b| b == 0));
        assert_eq!(&out[CHUNK..], b"xyz");
    }
}
