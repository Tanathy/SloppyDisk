//! Undoes what packers do to programs before packing: jump targets made absolute (for the
//! xz and 7z filters), and differences of bytes.

use std::io::{self, Read};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    X86,
    PowerPc,
    Ia64,
    Arm,
    ArmThumb,
    Sparc,
    Arm64,
    RiscV,
}

/// Reads a stream with the jumps made relative again.
pub struct Reader<R> {
    from: R,
    cpu: Cpu,
    /// Place of `buf[0]` in the program.
    at: u32,
    /// x86: which of the last bytes looked like a jump.
    mask: u32,
    buf: Vec<u8>,
    given: usize,
    /// Bytes of `buf` that are done; the rest waits for what follows.
    done: usize,
    end: bool,
}

const BUF: usize = 1 << 16;

fn le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn be(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

impl<R: Read> Reader<R> {
    pub fn new(from: R, cpu: Cpu, at: u32) -> Self {
        Reader { from, cpu, at, mask: 0, buf: Vec::with_capacity(BUF), given: 0, done: 0, end: false }
    }

    fn more(&mut self) -> io::Result<()> {
        while self.given == self.done && !self.end {
            self.buf.drain(..self.done);
            self.at = self.at.wrapping_add(self.done as u32);
            let had = self.buf.len();
            (&mut self.from).take((BUF - had) as u64).read_to_end(&mut self.buf)?;
            self.end = self.buf.len() < BUF;
            self.given = 0;
            let (b, at) = (&mut self.buf[..], self.at);
            self.done = match self.cpu {
                Cpu::X86 => x86(b, at, &mut self.mask),
                Cpu::PowerPc => words::<4>(b, 4, |w, i| {
                    let v = be(w);
                    if v & 0xfc00_0003 == 0x4800_0001 {
                        let to = (v & 0x03ff_fffc).wrapping_sub(at.wrapping_add(i));
                        *w = (0x4800_0001 | to & 0x03ff_fffc).to_be_bytes();
                    }
                    4
                }),
                Cpu::Arm => words::<4>(b, 4, |w, i| {
                    if w[3] == 0xeb {
                        let to = (le(w) << 2).wrapping_sub(at.wrapping_add(i + 8)) >> 2;
                        *w = (0xeb00_0000 | to & 0xff_ffff).to_le_bytes();
                    }
                    4
                }),
                Cpu::ArmThumb => words::<4>(b, 2, |w, i| {
                    if w[1] & 0xf8 != 0xf0 || w[3] & 0xf8 != 0xf8 {
                        return 2;
                    }
                    let v = (w[1] as u32 & 7) << 19 | (w[0] as u32) << 11 | (w[3] as u32 & 7) << 8 | w[2] as u32;
                    let to = (v << 1).wrapping_sub(at.wrapping_add(i + 4)) >> 1;
                    *w = [(to >> 11) as u8, 0xf0 | (to >> 19) as u8 & 7, to as u8, 0xf8 | (to >> 8) as u8 & 7];
                    4
                }),
                Cpu::Sparc => words::<4>(b, 4, |w, i| {
                    let v = be(w);
                    if v >> 22 == 0x100 || v >> 22 == 0x1ff {
                        let to = (v << 2).wrapping_sub(at.wrapping_add(i)) >> 2;
                        *w = ((to >> 22 & 1).wrapping_neg() << 22 & 0x3fff_ffff | to & 0x3f_ffff | 0x4000_0000).to_be_bytes();
                    }
                    4
                }),
                Cpu::Arm64 => words::<4>(b, 4, |w, i| {
                    let (v, pc) = (le(w), at.wrapping_add(i));
                    if v >> 26 == 0x25 {
                        *w = (0x9400_0000 | v.wrapping_sub(pc >> 2) & 0x03ff_ffff).to_le_bytes();
                    } else if v & 0x9f00_0000 == 0x9000_0000 {
                        let page = v >> 29 & 3 | v >> 3 & 0x1f_fffc;
                        // Only near ones were changed.
                        if page.wrapping_add(0x2_0000) & 0x1c_0000 == 0 {
                            let to = page.wrapping_sub(pc >> 12);
                            *w = (v & 0x9000_001f | (to & 3) << 29 | (to & 0x3_fffc) << 3 | (to & 0x2_0000).wrapping_neg() & 0xe0_0000).to_le_bytes();
                        }
                    }
                    4
                }),
                Cpu::Ia64 => words::<16>(b, 16, |w, i| {
                    ia64(w, at.wrapping_add(i));
                    16
                }),
                Cpu::RiscV => words::<8>(b, 2, |w, i| risc_v(w, at.wrapping_add(i))),
            };
            if self.end {
                self.done = self.buf.len();
            }
        }
        Ok(())
    }
}

/// Goes through `b` with pieces of `N` bytes at places that divide by `step`; `f` gets the
/// piece and its place and gives how far the next one is. Gives where it stopped.
fn words<const N: usize>(b: &mut [u8], step: usize, mut f: impl FnMut(&mut [u8; N], u32) -> usize) -> usize {
    debug_assert!(N.is_multiple_of(step));
    let mut i = 0;
    while let Some(w) = b.get_mut(i..).and_then(|b| b.first_chunk_mut::<N>()) {
        i += f(w, i as u32);
    }
    i
}

fn x86(b: &mut [u8], at: u32, mask: &mut u32) -> usize {
    let sign = |v: u8| v == 0 || v == 0xff;
    // A place before the start, as if a jump had been long ago.
    let mut last = -1isize;
    let mut m = *mask;
    let mut i = 0;
    while i + 5 <= b.len() {
        if b[i] & 0xfe != 0xe8 {
            i += 1;
            continue;
        }
        let gap = i as isize - last;
        last = i as isize;
        m = if gap > 3 { 0 } else { m << (gap - 1) & 7 };
        // How many bytes back the last one that looked like a jump stands.
        let back = [0, 1, 2, 2, 3, 3, 3, 3][m as usize];
        if m != 0 && (!matches!(m, 1 | 2 | 4) || sign(b[i + 4 - back])) || !sign(b[i + 4]) {
            m = m << 1 | 1;
            i += 1;
            continue;
        }
        let mut v = le(&b[i + 1..]);
        let to = loop {
            let to = v.wrapping_sub(at.wrapping_add(i as u32 + 5));
            if m == 0 || !sign((to >> (24 - back * 8)) as u8) {
                break to;
            }
            v = to ^ ((1u64 << (32 - back * 8)) - 1) as u32;
        };
        b[i + 1..i + 5].copy_from_slice(&(to & 0x1ff_ffff | (to >> 24 & 1).wrapping_neg() << 24).to_le_bytes());
        i += 5;
    }
    let gap = i as isize - last;
    *mask = if gap > 3 { 0 } else { m << (gap - 1) };
    i
}

fn ia64(w: &mut [u8; 16], at: u32) {
    // Which of the three slots can hold a branch, by the bundle's kind.
    const SLOTS: [u8; 32] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 6, 6, 0, 0, 7, 7, 4, 4, 0, 0, 4, 4, 0, 0];
    let slots = SLOTS[w[0] as usize & 31];
    let mut all = u128::from_le_bytes(*w);
    for shift in (0..3).filter(|s| slots >> s & 1 == 1).map(|s| 5 + s * 41) {
        let op = (all >> shift) as u64;
        if op >> 37 & 15 != 5 || op >> 9 & 7 != 0 {
            continue;
        }
        let v = ((op >> 13 & 0xf_ffff | (op >> 36 & 1) << 20) << 4) as u32;
        let to = (v.wrapping_sub(at) >> 4) as u128;
        all &= !(0x8f_ffffu128 << (13 + shift));
        all |= ((to & 0xf_ffff) << 13 | (to >> 20 & 1) << 36) << shift;
    }
    *w = all.to_le_bytes();
}

fn risc_v(w: &mut [u8; 8], pc: u32) -> usize {
    let (v, next) = (le(w), le(&w[4..]));
    if v & 0xff == 0xef {
        // jal with the return address in x1 or x5.
        if v & 0x0d00 != 0 {
            return 2;
        }
        let [_, b1, b2, b3] = v.to_le_bytes().map(|b| b as u32);
        let to = ((b1 & 0xf0) << 13 | b2 << 9 | b3 << 1).wrapping_sub(pc);
        w[1] = (b1 & 15 | to >> 8 & 0xf0) as u8;
        w[2] = (to >> 16 & 15 | to >> 7 & 0x10 | to << 4 & 0xe0) as u8;
        w[3] = (to >> 4 & 0x7f | to >> 13 & 0x80) as u8;
        return 4;
    }
    if v & 0x7f != 0x17 {
        return 2;
    }
    let (first, second) = if v & 0xe80 != 0 {
        // auipc that looks like a changed one: the pair was swapped to tell it apart.
        if (v << 8 ^ next) & 0xf_8003 != 3 {
            return 6;
        }
        (0x17 | 2 << 7 | next << 12, (v & 0xffff_f000).wrapping_add(next >> 20))
    } else {
        let reg = v >> 27;
        if v.wrapping_sub(0x3100) & 0x3f80 >= reg & 0x1d {
            return 4;
        }
        let to = be(&w[4..]).wrapping_sub(pc);
        (0x17 | reg << 7 | to.wrapping_add(0x800) & 0xffff_f000, v >> 12 | to << 20)
    };
    w[..4].copy_from_slice(&first.to_le_bytes());
    w[4..].copy_from_slice(&second.to_le_bytes());
    8
}

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.more()?;
        let n = buf.len().min(self.done - self.given);
        buf[..n].copy_from_slice(&self.buf[self.given..][..n]);
        self.given += n;
        Ok(n)
    }
}

/// Reads a stream whose bytes are differences to the byte `far` before.
pub struct Delta<R> {
    from: R,
    far: usize,
    last: [u8; 256],
    at: usize,
}

impl<R: Read> Delta<R> {
    /// `far` is 1 to 256.
    pub fn new(from: R, far: usize) -> Self {
        Delta { from, far: far.clamp(1, 256), last: [0; 256], at: 0 }
    }
}

impl<R: Read> Read for Delta<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.from.read(buf)?;
        for b in &mut buf[..n] {
            let l = &mut self.last[self.at];
            *l = l.wrapping_add(*b);
            *b = *l;
            self.at += 1;
            if self.at == self.far {
                self.at = 0;
            }
        }
        Ok(n)
    }
}

/// Joins the four streams of 7z's BCJ2: the program, the targets of calls and of jumps, and
/// range coded bits that tell which ones were taken out.
pub struct Bcj2<R> {
    main: io::BufReader<R>,
    calls: io::BufReader<R>,
    jumps: io::BufReader<R>,
    bits: io::BufReader<R>,
    /// E8 by the byte before, then E9, then 0F 8x.
    odds: [u16; 258],
    range: u32,
    code: u32,
    begun: bool,
    last: u8,
    at: u32,
    /// Of a target, still to be handed over.
    held: [u8; 4],
    left: usize,
}

impl<R: Read> Bcj2<R> {
    pub fn new(main: R, calls: R, jumps: R, bits: R) -> Self {
        let b = |r| io::BufReader::with_capacity(BUF, r);
        Bcj2 { main: b(main), calls: b(calls), jumps: b(jumps), bits: b(bits), odds: [1 << 10; 258], range: !0, code: 0, begun: false, last: 0, at: 0, held: [0; 4], left: 0 }
    }

    fn bit(&mut self, i: usize) -> io::Result<bool> {
        if self.range < 1 << 24 {
            let mut b = [0];
            self.bits.read_exact(&mut b)?;
            self.range <<= 8;
            self.code = self.code << 8 | b[0] as u32;
        }
        let p = &mut self.odds[i];
        let bound = (self.range >> 11) * *p as u32;
        Ok(if self.code < bound {
            self.range = bound;
            *p += (2048 - *p) >> 5;
            false
        } else {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> 5;
            true
        })
    }
}

impl<R: Read> Read for Bcj2<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use io::BufRead;
        if !self.begun {
            let mut b = [0; 5];
            self.bits.read_exact(&mut b)?;
            if b[0] != 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "damaged BCJ2 data"));
            }
            self.code = be(&b[1..]);
            self.begun = true;
        }
        let mut n = 0;
        while n < buf.len() {
            if self.left > 0 {
                buf[n] = self.held[4 - self.left];
                self.left -= 1;
                n += 1;
                continue;
            }
            let src = self.main.fill_buf()?;
            if src.is_empty() {
                break;
            }
            let mut found = None;
            let (from, mut used) = (n, 0);
            for (&b, to) in src.iter().zip(&mut buf[n..]) {
                *to = b;
                used += 1;
                let before = std::mem::replace(&mut self.last, b);
                if b & 0xfe == 0xe8 || before == 0x0f && b & 0xf0 == 0x80 {
                    found = Some(match b {
                        0xe8 => before as usize,
                        0xe9 => 256,
                        _ => 257,
                    });
                    break;
                }
            }
            n = from + used;
            self.main.consume(used);
            self.at = self.at.wrapping_add(used as u32);
            if let Some(i) = found {
                if self.bit(i)? {
                    let mut b = [0; 4];
                    if self.last == 0xe8 { self.calls.read_exact(&mut b)? } else { self.jumps.read_exact(&mut b)? }
                    self.at = self.at.wrapping_add(4);
                    self.held = be(&b).wrapping_sub(self.at).to_le_bytes();
                    self.left = 4;
                    self.last = self.held[3];
                }
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn undone(cpu: Cpu, at: u32, b: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        Reader::new(b, cpu, at).read_to_end(&mut v).unwrap();
        v
    }

    #[test]
    fn jumps_get_relative() {
        // A call at 0x1000 whose target was stored as 0x1234.
        assert_eq!(undone(Cpu::X86, 0x1000, &[0x90, 0xe8, 0x34, 0x12, 0, 0, 0x90]), [0x90, 0xe8, 0x2e, 2, 0, 0, 0x90]);
        assert_eq!(undone(Cpu::Arm, 0x1000, &[0x10, 0x10, 0, 0xeb, 1]), [0x0e, 0x0c, 0, 0xeb, 1]);
        assert_eq!(undone(Cpu::Arm64, 0x1000, &[0x10, 0x04, 0, 0x94]), [0x10, 0, 0, 0x94]);
        assert_eq!(undone(Cpu::PowerPc, 0x100, &[0x48, 0, 0x01, 0x11]), [0x48, 0, 0, 0x11]);
        for cpu in [Cpu::Ia64, Cpu::Sparc, Cpu::ArmThumb, Cpu::RiscV] {
            let plain = vec![0; 200_001];
            assert!(undone(cpu, 0, &plain) == plain);
        }
    }

    #[test]
    fn differences() {
        let mut v = Vec::new();
        Delta::new(&[1u8, 10, 1, 10, 255, 1][..], 2).read_to_end(&mut v).unwrap();
        assert_eq!(v, [1, 10, 2, 20, 1, 21]);
    }

    #[test]
    fn random_programs_do_not_panic() {
        let mut seed = 1u32;
        let mut b: Vec<u8> = (0..300_000).map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            [0xe8, 0xe9, 0xff, 0, 0x0f, 0x80, 0xeb, 0x17, (seed >> 24) as u8][(seed >> 12) as usize % 9]
        }).collect();
        for cpu in [Cpu::X86, Cpu::PowerPc, Cpu::Ia64, Cpu::Arm, Cpu::ArmThumb, Cpu::Sparc, Cpu::Arm64, Cpu::RiscV] {
            assert_eq!(undone(cpu, u32::MAX - 1000, &b).len(), b.len());
        }
        b[0] = 0;
        let _ = Bcj2::new(&b[..], &b[..], &b[..], &b[..]).read_to_end(&mut Vec::new());
    }
}
