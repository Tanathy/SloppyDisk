//! Fax packing (ITU-T T.4 and T.6) as TIFF files hold it: black and white in runs.

/// The codes of runs of 0 to 63, then of 64, 128 ... 2560.
const WHITE: [&str; 104] = [
    "00110101", "000111", "0111", "1000", "1011", "1100", "1110", "1111", "10011", "10100", "00111", "01000", "001000", "000011", "110100", "110101", "101010", "101011", "0100111", "0001100",
    "0001000", "0010111", "0000011", "0000100", "0101000", "0101011", "0010011", "0100100", "0011000", "00000010", "00000011", "00011010", "00011011", "00010010", "00010011", "00010100",
    "00010101", "00010110", "00010111", "00101000", "00101001", "00101010", "00101011", "00101100", "00101101", "00000100", "00000101", "00001010", "00001011", "01010010", "01010011",
    "01010100", "01010101", "00100100", "00100101", "01011000", "01011001", "01011010", "01011011", "01001010", "01001011", "00110010", "00110011", "00110100", "11011", "10010", "010111",
    "0110111", "00110110", "00110111", "01100100", "01100101", "01101000", "01100111", "011001100", "011001101", "011010010", "011010011", "011010100", "011010101", "011010110", "011010111",
    "011011000", "011011001", "011011010", "011011011", "010011000", "010011001", "010011010", "011000", "010011011", "00000001000", "00000001100", "00000001101", "000000010010", "000000010011",
    "000000010100", "000000010101", "000000010110", "000000010111", "000000011100", "000000011101", "000000011110", "000000011111",
];
const BLACK: [&str; 104] = [
    "0000110111", "010", "11", "10", "011", "0011", "0010", "00011", "000101", "000100", "0000100", "0000101", "0000111", "00000100", "00000111", "000011000", "0000010111", "0000011000",
    "0000001000", "00001100111", "00001101000", "00001101100", "00000110111", "00000101000", "00000010111", "00000011000", "000011001010", "000011001011", "000011001100", "000011001101",
    "000001101000", "000001101001", "000001101010", "000001101011", "000011010010", "000011010011", "000011010100", "000011010101", "000011010110", "000011010111", "000001101100",
    "000001101101", "000011011010", "000011011011", "000001010100", "000001010101", "000001010110", "000001010111", "000001100100", "000001100101", "000001010010", "000001010011",
    "000000100100", "000000110111", "000000111000", "000000100111", "000000101000", "000001011000", "000001011001", "000000101011", "000000101100", "000001011010", "000001100110",
    "000001100111", "0000001111", "000011001000", "000011001001", "000001011011", "000000110011", "000000110100", "000000110101", "0000001101100", "0000001101101", "0000001001010",
    "0000001001011", "0000001001100", "0000001001101", "0000001110010", "0000001110011", "0000001110100", "0000001110101", "0000001110110", "0000001110111", "0000001010010", "0000001010011",
    "0000001010100", "0000001010101", "0000001011010", "0000001011011", "0000001100100", "0000001100101", "00000001000", "00000001100", "00000001101", "000000010010", "000000010011",
    "000000010100", "000000010101", "000000010110", "000000010111", "000000011100", "000000011101", "000000011110", "000000011111",
];

/// By the next 13 bits: length of the code and the run, length 0 where none is.
struct Runs(Vec<(u8, u16)>);

impl Runs {
    fn new(codes: &[&str; 104]) -> Runs {
        let mut t = vec![(0, 0); 1 << 13];
        for (i, c) in codes.iter().enumerate() {
            let run = if i < 64 { i } else { (i - 63) * 64 };
            let free = 13 - c.len();
            let at = c.bytes().fold(0, |a, b| a << 1 | (b - b'0') as usize) << free;
            t[at..at + (1 << free)].fill((c.len() as u8, run as u16));
        }
        Runs(t)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Rows of runs, each from a whole byte on.
    Rows,
    /// The same with marks between them, or also by the row above.
    Group3 { two: bool },
    Group4,
}

struct Bits<'a> {
    d: &'a [u8],
    /// In bits.
    at: usize,
}

impl Bits<'_> {
    /// The next `n`, at most 16; zeros behind the end.
    fn peek(&self, n: usize) -> usize {
        let v = (0..3).fold(0, |a, i| a << 8 | self.d.get(self.at / 8 + i).copied().unwrap_or(0) as usize);
        v >> (24 - self.at % 8 - n) & ((1 << n) - 1)
    }

    fn over(&self) -> bool {
        self.at >= self.d.len() * 8
    }

    fn run(&mut self, t: &Runs) -> Option<usize> {
        let mut sum = 0;
        loop {
            let (len, run) = t.0[self.peek(13)];
            if len == 0 || self.over() {
                return None;
            }
            self.at += len as usize;
            sum += run as usize;
            if run < 64 {
                return Some(sum);
            }
        }
    }

    /// Past the mark between rows, if it is next, with the zeros that fill up before it.
    fn mark(&mut self) -> bool {
        let mut at = Bits { d: self.d, at: self.at };
        while at.peek(12) == 0 && !at.over() {
            at.at += 1;
        }
        if at.peek(12) != 1 {
            return false;
        }
        self.at = at.at + 12;
        true
    }
}

/// `rows` rows of `width` bits, each from a whole byte on; black is 1. Behind damage all is
/// white.
pub fn unpack(d: &[u8], width: usize, rows: usize, kind: Kind) -> Vec<u8> {
    let (white, black) = (Runs::new(&WHITE), Runs::new(&BLACK));
    let stride = width.div_ceil(8);
    let mut out = vec![0; stride * rows];
    let mut b = Bits { d, at: 0 };
    // Where the colour changes, starting from white; ends with the width.
    let (mut above, mut now) = (vec![width], Vec::new());
    for row in out.chunks_exact_mut(stride.max(1)) {
        now.clear();
        let two = match kind {
            Kind::Rows => {
                b.at = b.at.next_multiple_of(8);
                false
            }
            Kind::Group3 { two } => {
                b.mark();
                // A bit behind the mark tells which way this row goes.
                let one = two && b.peek(1) == 1;
                b.at += two as usize;
                two && !one
            }
            Kind::Group4 => true,
        };
        let whole = if two { by_above(&mut b, &above, &mut now, width, &white, &black) } else { by_runs(&mut b, &mut now, width, &white, &black) };
        if whole.is_none() && now.is_empty() {
            break;
        }
        for c in now.chunks(2) {
            let (from, to) = (c[0].min(width), c.get(1).map_or(width, |v| *v).min(width));
            (from..to).for_each(|x| row[x / 8] |= 0x80 >> (x % 8));
        }
        if whole.is_none() && (kind == Kind::Group4 || b.over()) {
            break;
        }
        if whole.is_none() {
            // On from the next mark.
            while !b.over() && b.peek(12) != 1 {
                b.at += 1;
            }
        }
        now.push(width);
        std::mem::swap(&mut above, &mut now);
    }
    out
}

fn by_runs(b: &mut Bits, now: &mut Vec<usize>, width: usize, white: &Runs, black: &Runs) -> Option<()> {
    let (mut x, mut dark) = (0, false);
    while x < width {
        x += b.run(if dark { black } else { white })?;
        now.push(x);
        dark = !dark;
    }
    Some(())
}

/// Each change by where the row above has its own.
fn by_above(b: &mut Bits, above: &[usize], now: &mut Vec<usize>, width: usize, white: &Runs, black: &Runs) -> Option<()> {
    let (mut x, mut dark, mut i) = (0, false, 0);
    let mut begun = false;
    while x < width {
        // The first change above behind this place that is to the other colour.
        while i > 0 && above.get(i - 1).is_some_and(|v| *v > x) {
            i -= 1;
        }
        while above.get(i).is_some_and(|v| *v < x || *v == x && begun) || i % 2 != dark as usize {
            i += 1;
        }
        let first = above.get(i).copied().unwrap_or(width);
        let v = b.peek(7);
        if b.over() {
            return None;
        }
        let (len, by) = match v {
            0b100_0000.. => (1, 0),
            0b011_0000..=0b011_1111 => (3, 1),
            0b010_0000..=0b010_1111 => (3, -1),
            0b001_0000..=0b001_1111 => {
                b.at += 3;
                let (one, other) = if dark { (black, white) } else { (white, black) };
                let from = x + b.run(one)?;
                let to = from + b.run(other)?;
                now.extend([from, to]);
                x = to;
                begun = true;
                continue;
            }
            0b000_1000..=0b000_1111 => {
                b.at += 4;
                x = above.get(i + 1).copied().unwrap_or(width);
                begun = true;
                continue;
            }
            0b000_0110 | 0b000_0111 => (6, 2),
            0b000_0100 | 0b000_0101 => (6, -2),
            0b000_0011 => (7, 3),
            0b000_0010 => (7, -3),
            _ => return None,
        };
        b.at += len;
        let to = first.checked_add_signed(by).filter(|t| *t >= x)?;
        now.push(to);
        x = to;
        dark = !dark;
        begun = true;
    }
    Some(())
}
