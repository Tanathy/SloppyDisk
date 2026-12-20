//! Deflate (RFC 1951) decoding, with the gzip (RFC 1952) and zlib (RFC 1950)
//! wrappers: for ZIP entries' CRCs, E01 chunks, compressed VMDK grains and
//! gzipped files. Damaged input ends the output where it goes wrong (None), it
//! never panics; output past `limit` is not made.

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    bit: u32,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits { d, pos: 0, bit: 0, n: 0 }
    }

    fn need(&mut self, k: u32) -> Option<()> {
        while self.n < k {
            let b = *self.d.get(self.pos)? as u32;
            self.pos += 1;
            self.bit |= b << self.n;
            self.n += 8;
        }
        Some(())
    }

    fn get(&mut self, k: u32) -> Option<u32> {
        if k == 0 {
            return Some(0);
        }
        self.need(k)?;
        let v = self.bit & ((1u32 << k) - 1);
        self.bit >>= k;
        self.n -= k;
        Some(v)
    }

    /// Drops the bits left in the current byte (stored blocks start on a byte).
    fn align(&mut self) {
        let drop = self.n % 8;
        self.bit >>= drop;
        self.n -= drop;
    }

    /// Bytes read so far, the ones still buffered not counted.
    fn used(&self) -> usize {
        self.pos - (self.n / 8) as usize
    }
}

/// A canonical Huffman code: counts per length and the symbols in code order.
struct Huff {
    count: [u16; 16],
    sym: Vec<u16>,
}

impl Huff {
    fn new(lens: &[u8]) -> Option<Huff> {
        let mut count = [0u16; 16];
        for &l in lens {
            count[l as usize] += 1;
        }
        count[0] = 0;
        // Over-subscribed lengths are no code.
        let mut left = 1i32;
        for c in &count[1..] {
            left = (left << 1) - *c as i32;
            if left < 0 {
                return None;
            }
        }
        let mut offs = [0u16; 16];
        for l in 1..15 {
            offs[l + 1] = offs[l] + count[l];
        }
        let mut sym = vec![0u16; lens.len()];
        for (s, &l) in lens.iter().enumerate() {
            if l != 0 {
                sym[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Some(Huff { count, sym })
    }

    fn decode(&self, b: &mut Bits) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for l in 1..16 {
            code |= b.get(1)? as i32;
            let c = self.count[l] as i32;
            if code - c < first {
                return self.sym.get((index + code - first) as usize).copied();
            }
            index += c;
            first = (first + c) << 1;
            code <<= 1;
        }
        None
    }
}

const LBASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DBASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DEXT: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// Raw deflate: (output, input bytes used). Output stops at `limit` bytes.
pub fn inflate(d: &[u8], limit: usize) -> Option<(Vec<u8>, usize)> {
    let mut b = Bits::new(d);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = b.get(1)?;
        match b.get(2)? {
            0 => {
                b.align();
                let (len, nlen) = (b.get(16)?, b.get(16)?);
                if len != !nlen & 0xFFFF {
                    return None;
                }
                for _ in 0..len {
                    out.push(b.get(8)? as u8);
                }
            }
            t @ (1 | 2) => {
                let (lit, dist) = if t == 1 { fixed() } else { dynamic(&mut b)? };
                loop {
                    let s = lit.decode(&mut b)?;
                    match s {
                        0..=255 => out.push(s as u8),
                        256 => break,
                        _ => {
                            let i = (s - 257) as usize;
                            let len = *LBASE.get(i)? as usize + b.get(*LEXT.get(i)? as u32)? as usize;
                            let k = dist.decode(&mut b)? as usize;
                            let back = *DBASE.get(k)? as usize + b.get(*DEXT.get(k)? as u32)? as usize;
                            if back > out.len() {
                                return None;
                            }
                            let from = out.len() - back;
                            for j in 0..len {
                                out.push(out[from + j]);
                            }
                        }
                    }
                    if out.len() >= limit {
                        out.truncate(limit);
                        return Some((out, b.used()));
                    }
                }
            }
            _ => return None,
        }
        if out.len() >= limit {
            out.truncate(limit);
            return Some((out, b.used()));
        }
        if last == 1 {
            return Some((out, b.used()));
        }
    }
}

fn fixed() -> (Huff, Huff) {
    let mut l = [0u8; 288];
    l[..144].fill(8);
    l[144..256].fill(9);
    l[256..280].fill(7);
    l[280..].fill(8);
    (Huff::new(&l).unwrap(), Huff::new(&[5u8; 30]).unwrap())
}

fn dynamic(b: &mut Bits) -> Option<(Huff, Huff)> {
    let (nlen, ndist, ncode) = (b.get(5)? as usize + 257, b.get(5)? as usize + 1, b.get(4)? as usize + 4);
    if nlen > 286 || ndist > 30 {
        return None;
    }
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let mut cl = [0u8; 19];
    for &o in &ORDER[..ncode] {
        cl[o] = b.get(3)? as u8;
    }
    let code = Huff::new(&cl)?;
    let mut lens = Vec::with_capacity(nlen + ndist);
    while lens.len() < nlen + ndist {
        let (v, n) = match code.decode(b)? {
            s @ 0..=15 => (s as u8, 1),
            16 => (*lens.last()?, 3 + b.get(2)?),
            17 => (0, 3 + b.get(3)?),
            18 => (0, 11 + b.get(7)?),
            _ => return None,
        };
        for _ in 0..n {
            lens.push(v);
        }
    }
    if lens.len() != nlen + ndist || lens[256] == 0 {
        return None;
    }
    Some((Huff::new(&lens[..nlen])?, Huff::new(&lens[nlen..])?))
}

/// A gzip member: its header skipped, its data inflated.
pub fn gunzip(d: &[u8], limit: usize) -> Option<Vec<u8>> {
    if d.len() < 18 || d[..3] != [0x1F, 0x8B, 8] {
        return None;
    }
    let flags = d[3];
    let mut at = 10;
    if flags & 4 != 0 {
        at += 2 + u16::from_le_bytes([*d.get(at)?, *d.get(at + 1)?]) as usize;
    }
    for bit in [8, 16] {
        // File name and comment: NUL-ended.
        if flags & bit != 0 {
            at += d.get(at..)?.iter().position(|&c| c == 0)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    Some(inflate(d.get(at..)?, limit)?.0)
}

/// A zlib stream: its two-byte header checked, its data inflated.
pub fn unzlib(d: &[u8], limit: usize) -> Option<Vec<u8>> {
    let (cmf, flg) = (*d.first()?, *d.get(1)?);
    if cmf & 0x0F != 8 || !((cmf as u16) << 8 | flg as u16).is_multiple_of(31) || flg & 0x20 != 0 {
        return None;
    }
    Some(inflate(&d[2..], limit)?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stored, fixed and dynamic blocks from a real compressor (Python's zlib and
    /// gzip), and damaged input.
    #[test]
    fn deflate_streams_decode() {
        assert_eq!(inflate(&[0x01, 0x02, 0x00, 0xFD, 0xFF, b'h', b'i'], 1 << 20).unwrap().0, b"hi");
        assert_eq!(unzlib(&[0x78, 0xDA, 0x4B, 0x4C, 0x84, 0x01, 0x00, 0x14, 0xE1, 0x03, 0xCB], 1 << 20).unwrap(), b"aaaaaaaaaa");
        assert_eq!(gunzip(&[0x1F, 0x8B, 0x08, 0x08, 0x00, 0x00, 0x00, 0x00, 0x02, 0xFF, 0x68, 0x2E, 0x74, 0x78, 0x74, 0x00, 0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0xC8, 0x40, 0x90, 0x5C, 0x00, 0x3B, 0x7C, 0x8A, 0xDF, 0x12, 0x00, 0x00, 0x00], 1 << 20).unwrap(), b"hello hello hello\n");
        let dynamic: &[u8] = &[0x78, 0xDA, 0x25, 0x50, 0x61, 0x0A, 0x85, 0x31, 0x08, 0xBA, 0xCA, 0xAE, 0x26, 0x24, 0xD4, 0x9F, 0x82, 0xE5, 0xFD, 0x79, 0xEE, 0x7B, 0x83, 0xD8, 0x52, 0x2B, 0x1B, 0x93, 0x62, 0x4D, 0x1D, 0x90, 0x45, 0xE0, 0x72, 0xC4, 0x87, 0x91, 0x67, 0x89, 0x20, 0xD8, 0x9C, 0x5A, 0x23, 0xF1, 0x28, 0xEC, 0x31, 0x23, 0xAA, 0xD1, 0x41, 0x29, 0xAB, 0x91, 0x5F, 0xA5, 0xB3, 0x0D, 0x71, 0xA2, 0xC9, 0x86, 0xCA, 0xA0, 0x6E, 0x26, 0xAC, 0x37, 0xC2, 0x75, 0xB7, 0x56, 0x6A, 0x14, 0x7B, 0xFD, 0x64, 0x1B, 0x60, 0x29, 0xD7, 0xEA, 0x12, 0x64, 0xC5, 0xBD, 0x9A, 0xEB, 0xF6, 0xDC, 0x74, 0xC1, 0x9B, 0x48, 0x8E, 0x27, 0x8B, 0xD7, 0xA3, 0x9C, 0xA8, 0x19, 0x3A, 0xEE, 0x51, 0xE5, 0x04, 0xC2, 0x23, 0x9B, 0xD7, 0xE6, 0xF9, 0x62, 0x3A, 0xB0, 0x3C, 0x3D, 0xEC, 0x63, 0xF3, 0xA9, 0x38, 0xF8, 0x76, 0x71, 0xB8, 0x01, 0xD2, 0xF7, 0x7A, 0xBD, 0x1C, 0xDE, 0xE6, 0x47, 0x65, 0x7C, 0xFE, 0x03, 0xEA, 0x67, 0x18, 0x9F, 0xDA, 0x1F, 0x60, 0xD2, 0xCB, 0xAF, 0xDD, 0x7A, 0xF9, 0xFF, 0xF9, 0x01, 0xC9, 0x26, 0x78, 0xE4];
        let out = unzlib(dynamic, 1 << 20).unwrap();
        assert_eq!((out.len(), &out[..8], crate::verify::crc32(0, &out)), (300, &b"eheteioi"[..], 573638800));
        assert_eq!(unzlib(dynamic, 100).unwrap().len(), 100);
        assert_eq!(unzlib(&[0x78, 0x9C, 0xFF, 0xFF], 100), None);
        assert_eq!(inflate(&[0x07], 100), None);
    }
}
