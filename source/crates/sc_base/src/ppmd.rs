//! PPMd, reading only: variant H as in 7z, and variant I as in zip.
//!
//! The model lives in one block of memory: the raw text grows from its start, behind it are
//! units of 12 bytes, all links are offsets. Both ends are part of the format, since running out
//! of memory changes the model.
//!
//! | record  | bytes                                                                         |
//! |---------|-------------------------------------------------------------------------------|
//! | state   | symbol 1, frequency 1, successor 4                                            |
//! | context | states - 1: 1, flags 1, sum of the frequencies 2, states 4, suffix 4          |
//! | context | of one state: 0, flags 1, the state 6, suffix 4                               |
//! | free    | `FREE` 4, next 4, units 4                                                     |

use std::io::{self, Read};

const UNIT: u32 = 12;
const STATE: u32 = 6;
const FREE: u32 = !0;
const MAX_FREQ: u32 = 124;
/// Sizes a block of units can have.
const SIZES: usize = 38;

const RESCALED: u8 = 4;
const PREV_HIGH: u8 = 16;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged ppmd data")
}

fn high3(symbol: u8) -> u8 {
    if symbol >= 0x40 { 8 } else { 0 }
}

fn high4(symbol: u8) -> u8 {
    if symbol >= 0x40 { 16 } else { 0 }
}

struct Range<R> {
    from: R,
    range: u32,
    code: u32,
    /// Variant I only.
    low: u32,
}

impl<R: Read> Range<R> {
    fn byte(&mut self) -> io::Result<()> {
        let mut b = [0];
        self.from.read_exact(&mut b)?;
        self.code = self.code << 8 | b[0] as u32;
        Ok(())
    }
}

/// How sure the escape of contexts like this one is.
#[derive(Clone, Copy, Default)]
struct See {
    sum: u16,
    shift: u8,
    count: u8,
}

/// `I`: the variant of zip.
pub struct Reader<R, const I: bool> {
    rc: Range<R>,
    /// Bytes still to give.
    left: u64,
    started: bool,
    order: u32,
    /// When the memory is full: thin the model out instead of starting anew.
    cut: bool,
    mem: Vec<u8>,
    /// Where the text begins, so that the end of the memory is on a multiple of 4.
    start: u32,

    min: u32,
    max: u32,
    found: u32,
    order_fall: u32,
    init_esc: u32,
    prev_success: bool,
    high: u8,
    run: i32,
    first_run: i32,

    glue_count: u32,
    lo: u32,
    hi: u32,
    text: u32,
    units_start: u32,
    units: [u8; SIZES],
    index: [u8; 128],
    free: [u32; SIZES],
    /// Blocks in each of the lists.
    count: [u32; SIZES],
    nodes: Vec<u32>,

    see_row: [u8; 260],
    see: [[See; 32]; 25],
    bins: [[u16; 64]; 128],
}

/// Of 7z.
pub type ReaderH<R> = Reader<R, false>;

/// Of zip.
pub type ReaderI<R> = Reader<R, true>;

impl<R: Read> ReaderH<R> {
    /// `props`: the five bytes 7z keeps; `size`: what it unpacks to.
    pub fn new(from: R, props: &[u8], size: u64) -> io::Result<Self> {
        let p = props.first_chunk::<5>().ok_or_else(bad)?;
        let memory = u32::from_le_bytes([p[1], p[2], p[3], p[4]]);
        if !(2..=64).contains(&p[0]) || !(1 << 11..=!0 - 12 * 3).contains(&memory) {
            return Err(bad());
        }
        Self::start(from, p[0] as u32, memory, false, size)
    }
}

impl<R: Read> ReaderI<R> {
    /// `from` starts with the two bytes that tell the parameters; `size`: what it unpacks to.
    pub fn new(mut from: R, size: u64) -> io::Result<Self> {
        let mut p = [0; 2];
        from.read_exact(&mut p)?;
        let p = u16::from_le_bytes(p) as u32;
        let (order, memory, method) = ((p & 15) + 1, (p >> 4 & 255) + 1, p >> 12);
        if order < 2 || method > 1 {
            return Err(bad());
        }
        Self::start(from, order, memory << 20, method == 1, size)
    }
}

impl<R: Read, const I: bool> Reader<R, I> {
    fn start(from: R, order: u32, memory: u32, cut: bool, size: u64) -> io::Result<Self> {
        let (mut units, mut index) = ([0; SIZES], [0; 128]);
        let mut k = 0;
        for (i, u) in units.iter_mut().enumerate() {
            for _ in 0..if i >= 12 { 4 } else { i / 4 + 1 } {
                index[k] = i as u8;
                k += 1;
            }
            *u = k as u8;
        }
        // 0, 1, 2 ... each once, from `alone` on in runs of 1, 2, 3 ...
        let alone = if I { 5 } else { 3 };
        let mut see_row = [0; 260];
        let (mut m, mut k) = (alone, 1);
        for (i, r) in see_row.iter_mut().enumerate() {
            if i < alone {
                *r = i as u8;
                continue;
            }
            *r = m as u8;
            k -= 1;
            if k == 0 {
                m += 1;
                k = m + 1 - alone;
            }
        }
        let start = memory.wrapping_neg() & 3;
        let len = start as usize + memory as usize;
        let mut mem = Vec::new();
        mem.try_reserve_exact(len).map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        mem.resize(len, 0);
        let mut r = Reader {
            rc: Range { from, range: !0, code: 0, low: 0 },
            left: size,
            started: false,
            order,
            cut,
            mem,
            start,
            min: 0,
            max: 0,
            found: 0,
            order_fall: 0,
            init_esc: 0,
            prev_success: false,
            high: 0,
            run: 0,
            first_run: 0,
            glue_count: 0,
            lo: 0,
            hi: 0,
            text: 0,
            units_start: 0,
            units,
            index,
            free: [0; SIZES],
            count: [0; SIZES],
            nodes: Vec::new(),
            see_row,
            see: [[See::default(); 32]; 25],
            bins: [[0; 64]; 128],
        };
        r.restart();
        Ok(r)
    }

    // ---- records ----

    #[inline(always)]
    fn get16(&self, at: u32) -> u32 {
        let at = at as usize;
        u16::from_le_bytes([self.mem[at], self.mem[at + 1]]) as u32
    }
    #[inline(always)]
    fn get32(&self, at: u32) -> u32 {
        let at = at as usize;
        let b = &self.mem[at..at + 4];
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }
    #[inline(always)]
    fn put32(&mut self, at: u32, v: u32) {
        self.mem[at as usize..at as usize + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn states(&self, c: u32) -> u32 {
        self.mem[c as usize] as u32 + 1
    }
    fn set_states(&mut self, c: u32, n: u32) {
        self.mem[c as usize] = (n - 1) as u8;
    }
    fn flags(&self, c: u32) -> u8 {
        self.mem[c as usize + 1]
    }
    fn set_flags(&mut self, c: u32, v: u8) {
        self.mem[c as usize + 1] = v;
    }
    #[inline(always)]
    fn sum(&self, c: u32) -> u32 {
        self.get16(c + 2)
    }
    #[inline(always)]
    fn set_sum(&mut self, c: u32, v: u32) {
        self.mem[c as usize + 2..c as usize + 4].copy_from_slice(&(v as u16).to_le_bytes());
    }
    /// The first state of a context with more than one.
    #[inline(always)]
    fn first(&self, c: u32) -> u32 {
        self.get32(c + 4)
    }
    fn set_first(&mut self, c: u32, s: u32) {
        self.put32(c + 4, s);
    }
    #[inline(always)]
    fn suffix(&self, c: u32) -> u32 {
        self.get32(c + 8)
    }

    #[inline(always)]
    fn symbol(&self, s: u32) -> u8 {
        self.mem[s as usize]
    }
    #[inline(always)]
    fn freq(&self, s: u32) -> u32 {
        self.mem[s as usize + 1] as u32
    }
    #[inline(always)]
    fn set_freq(&mut self, s: u32, v: u32) {
        self.mem[s as usize + 1] = v as u8;
    }
    #[inline(always)]
    fn next(&self, s: u32) -> u32 {
        self.get32(s + 2)
    }
    #[inline(always)]
    fn set_next(&mut self, s: u32, v: u32) {
        self.put32(s + 2, v);
    }
    fn state(&self, s: u32) -> [u8; 6] {
        let s = s as usize;
        std::array::from_fn(|i| self.mem[s + i])
    }
    fn set_state(&mut self, s: u32, v: [u8; 6]) {
        self.mem[s as usize..s as usize + 6].copy_from_slice(&v);
    }
    fn swap(&mut self, a: u32, b: u32) {
        let (x, y) = (self.state(a), self.state(b));
        self.set_state(a, y);
        self.set_state(b, x);
    }
    /// Of a context with more than one state that has the symbol.
    fn find(&self, c: u32, symbol: u8) -> u32 {
        let mut s = self.first(c);
        while self.symbol(s) != symbol {
            s += STATE;
        }
        s
    }

    // ---- units ----

    fn give(&mut self, node: u32, i: usize) {
        self.put32(node, FREE);
        self.put32(node + 4, self.free[i]);
        self.put32(node + 8, self.units[i] as u32);
        self.free[i] = node;
        self.count[i] += 1;
    }

    fn take(&mut self, i: usize) -> u32 {
        let node = self.free[i];
        self.free[i] = self.get32(node + 4);
        self.count[i] -= 1;
        node
    }

    fn index(&self, units: u32) -> usize {
        self.index[units as usize - 1] as usize
    }

    /// Gives back any number of units up to 128, as one or two blocks.
    fn give_units(&mut self, node: u32, units: u32) {
        let mut i = self.index(units);
        if self.units[i] as u32 != units {
            i -= 1;
            let k = self.units[i] as u32;
            // The rest is at most four units, which has a size of its own.
            self.give(node + k * UNIT, (units - k - 1) as usize);
        }
        self.give(node, i);
    }

    /// Keeps the start of a block of size `old`, as one of size `new`.
    fn split(&mut self, node: u32, old: usize, new: usize) {
        let keep = self.units[new] as u32;
        self.give_units(node + keep * UNIT, self.units[old] as u32 - keep);
    }

    /// Joins free blocks that lie side by side.
    fn glue(&mut self) {
        self.glue_count = if I { 1 << 13 } else { 255 };
        // What is behind the last unit in use is no free block.
        if self.lo != self.hi {
            self.put32(self.lo, 0);
        }
        let mut nodes = std::mem::take(&mut self.nodes);
        for i in 0..SIZES {
            let mut n = std::mem::take(&mut self.free[i]);
            while n != 0 {
                nodes.push(n);
                n = self.get32(n + 4);
            }
        }
        self.count = [0; SIZES];
        if !I {
            nodes.reverse();
        }
        // One that was joined to another goes: handing out the blocks below writes over it.
        nodes.retain(|&n| {
            let mut units = self.get32(n + 8);
            if units == 0 {
                return false;
            }
            loop {
                let behind = n + units * UNIT;
                if self.get32(behind) != FREE || !I && units + self.get32(behind + 8) >= 0x10000 {
                    break;
                }
                units += self.get32(behind + 8);
                self.put32(behind + 8, 0);
            }
            self.put32(n + 8, units);
            true
        });
        for mut n in nodes.drain(..) {
            let mut units = self.get32(n + 8);
            while units > 128 {
                self.give(n, SIZES - 1);
                n += 128 * UNIT;
                units -= 128;
            }
            if units > 0 {
                self.give_units(n, units);
            }
        }
        self.nodes = nodes;
    }

    fn rare(&mut self, i: usize) -> Option<u32> {
        if self.glue_count == 0 {
            self.glue();
            if self.free[i] != 0 {
                return Some(self.take(i));
            }
        }
        if let Some(j) = (i + 1..SIZES).find(|&j| self.free[j] != 0) {
            let block = self.take(j);
            self.split(block, j, i);
            return Some(block);
        }
        // From the room of the text.
        self.glue_count -= 1;
        let n = self.units[i] as u32 * UNIT;
        (self.units_start - self.text > n).then(|| {
            self.units_start -= n;
            self.units_start
        })
    }

    fn block(&mut self, i: usize) -> Option<u32> {
        if self.free[i] != 0 {
            return Some(self.take(i));
        }
        let n = self.units[i] as u32 * UNIT;
        if self.hi - self.lo >= n {
            self.lo += n;
            return Some(self.lo - n);
        }
        self.rare(i)
    }

    fn context(&mut self) -> Option<u32> {
        if self.hi != self.lo {
            self.hi -= UNIT;
            Some(self.hi)
        } else if self.free[0] != 0 {
            Some(self.take(0))
        } else {
            self.rare(0)
        }
    }

    fn copy_units(&mut self, from: u32, to: u32, units: u32) {
        self.mem.copy_within(from as usize..(from + units * UNIT) as usize, to as usize);
    }

    fn shrink(&mut self, at: u32, old: u32, new: u32) -> u32 {
        let (i, j) = (self.index(old), self.index(new));
        if i == j {
            return at;
        }
        if self.free[j] != 0 {
            let to = self.take(j);
            self.copy_units(at, to, new);
            self.give(at, i);
            return to;
        }
        self.split(at, i, j);
        at
    }

    // ---- model ----

    fn restart(&mut self) {
        self.free = [0; SIZES];
        self.count = [0; SIZES];
        let size = self.mem.len() as u32 - self.start;
        self.text = self.start;
        let end = self.start + size;
        self.units_start = end - size / 8 / UNIT * 7 * UNIT;
        self.lo = self.units_start;
        self.hi = end - UNIT;
        self.glue_count = 0;
        self.order_fall = self.order;
        self.first_run = -(self.order.min(12) as i32) - 1;
        self.run = self.first_run;
        self.prev_success = false;

        let (c, s) = (self.hi, self.lo);
        self.lo += 128 * UNIT;
        (self.min, self.max, self.found) = (c, c, s);
        self.set_flags(c, 0);
        self.set_states(c, 256);
        self.set_sum(c, 257);
        self.set_first(c, s);
        self.put32(c + 8, 0);
        for i in 0..256 {
            self.set_state(s + i * STATE, [i as u8, 1, 0, 0, 0, 0]);
        }

        const BINS: [u32; 8] = [0x3cdd, 0x1f3f, 0x59bf, 0x48f3, 0x64a1, 0x5abc, 0x6632, 0x6051];
        let row_end = |rows: &[u8; 260], m: usize| rows.iter().position(|r| *r as usize > m).unwrap_or(rows.len()) as u32;
        for m in 0..if I { 25 } else { 128 } {
            let by = if I { row_end(&self.see_row, m) + 1 } else { m as u32 + 2 };
            self.bins[m] = std::array::from_fn(|k| ((1 << 14) - BINS[k % 8] / by) as u16);
        }
        for m in 0..if I { 24 } else { 25 } {
            let sum = if I { 2 * (row_end(&self.see_row, m + 3) - 3) + 5 } else { 5 * m as u32 + 10 };
            self.see[m] = [See { sum: (sum << 3) as u16, shift: 3, count: if I { 7 } else { 4 } }; 32];
        }
    }

    /// Makes contexts for the text behind the found state, up from context `c`. `s`: the state
    /// of the found symbol in its suffix, if known.
    fn successors(&mut self, skip: bool, mut s: Option<u32>, mut c: u32) -> Option<u32> {
        let symbol = self.symbol(self.found);
        let text = self.next(self.found);
        let mut chain = [0; 65];
        let mut n = 0;
        if !skip {
            chain[0] = self.found;
            n = 1;
        }
        while self.suffix(c) != 0 {
            c = self.suffix(c);
            let one = self.states(c) == 1;
            let at = match s.take() {
                Some(s) if I => s,
                _ if one => {
                    let s = c + 2;
                    let f = self.freq(s);
                    if I && f < 24 && self.states(self.suffix(c)) == 1 {
                        self.set_freq(s, f + 1);
                    }
                    s
                }
                _ => {
                    let s = self.find(c, symbol);
                    let f = self.freq(s);
                    if I && f < MAX_FREQ - 9 {
                        self.set_freq(s, f + 1);
                        self.set_sum(c, self.sum(c) + 1);
                    }
                    s
                }
            };
            let next = self.next(at);
            if next != text {
                c = next;
                if n == 0 {
                    return Some(c);
                }
                break;
            }
            chain[n] = at;
            n += 1;
        }

        let new = self.symbol(text);
        let flags = if I { high4(symbol) + high3(new) } else { 0 };
        let freq = if self.states(c) == 1 {
            self.freq(c + 2)
        } else {
            let cf = self.freq(self.find(c, new)) - 1;
            let rest = self.sum(c) - self.states(c) - cf + I as u32;
            1 + if 2 * cf <= rest {
                (5 * cf > rest) as u32
            } else if I {
                (cf + 2 * rest - 3) / rest
            } else {
                (2 * cf + rest - 1) / (2 * rest) + 1
            }
        };
        for &from in chain[..n].iter().rev() {
            let c1 = self.context()?;
            let t = (text + 1).to_le_bytes();
            self.set_states(c1, 1);
            self.set_flags(c1, flags);
            self.set_state(c1 + 2, [new, freq as u8, t[0], t[1], t[2], t[3]]);
            self.put32(c1 + 8, c);
            self.set_next(from, c1);
            c = c1;
        }
        Some(c)
    }

    /// Variant I, for a found state without a successor.
    fn reduce_order(&mut self, mut known: Option<u32>, mut c: u32) -> Option<u32> {
        let (c1, text) = (c, self.text);
        let symbol = self.symbol(self.found);
        self.set_next(self.found, text);
        self.order_fall += 1;
        let s = loop {
            let s = if let Some(s) = known.take() {
                c = self.suffix(c);
                s
            } else {
                if self.suffix(c) == 0 {
                    return Some(c);
                }
                c = self.suffix(c);
                if self.states(c) == 1 {
                    let f = self.freq(c + 2);
                    self.set_freq(c + 2, f + (f < 32) as u32);
                    c + 2
                } else {
                    let s = self.find(c, symbol);
                    let f = self.freq(s);
                    if f < MAX_FREQ - 9 {
                        self.set_freq(s, f + 2);
                        self.set_sum(c, self.sum(c) + 2);
                    }
                    s
                }
            };
            if self.next(s) != 0 {
                break s;
            }
            self.set_next(s, text);
            self.order_fall += 1;
        };
        if self.next(s) <= text {
            let found = std::mem::replace(&mut self.found, s);
            let next = self.successors(false, None, c).unwrap_or(0);
            self.set_next(s, next);
            self.found = found;
        }
        let next = self.next(s);
        if self.order_fall == 1 && c1 == self.max {
            self.set_next(self.found, next);
            self.text -= 1;
        }
        (next != 0).then_some(next)
    }

    /// The memory is full: contexts from `self.max` to `failed` have the new symbol already.
    fn full(&mut self, failed: u32) {
        if I {
            self.restore(failed);
        } else {
            self.restart();
        }
    }

    fn update(&mut self) {
        let mc = self.min;
        let (freq, symbol, mut next) = (self.freq(self.found), self.symbol(self.found), self.next(self.found));
        let mut known = None;
        let c = self.suffix(mc);
        if freq < MAX_FREQ / 4 && c != 0 {
            known = Some(if self.states(c) == 1 {
                let f = self.freq(c + 2);
                self.set_freq(c + 2, f + (f < 32) as u32);
                c + 2
            } else {
                let mut s = self.first(c);
                if self.symbol(s) != symbol {
                    s = self.find(c, symbol);
                    if self.freq(s) >= self.freq(s - STATE) {
                        self.swap(s, s - STATE);
                        s -= STATE;
                    }
                }
                let f = self.freq(s);
                if f < MAX_FREQ - 9 {
                    self.set_freq(s, f + 2);
                    self.set_sum(c, self.sum(c) + 2);
                }
                s
            });
        }

        let mut c = self.max;
        if self.order_fall == 0 && next != 0 {
            let made = self.successors(true, known, mc);
            self.set_next(self.found, made.unwrap_or(0));
            match made {
                Some(n) => (self.min, self.max) = (n, n),
                None => self.full(c),
            }
            return;
        }

        self.mem[self.text as usize] = symbol;
        self.text += 1;
        if self.text >= self.units_start {
            return self.full(c);
        }
        let mut new_next = self.text;
        if next == 0 && !I {
            // Only the root has such states: it stays there.
            self.set_next(self.found, new_next);
            next = mc;
        } else {
            let made = if next == 0 {
                self.reduce_order(known, mc)
            } else if next < self.units_start {
                self.successors(false, known, mc)
            } else {
                Some(next)
            };
            let Some(n) = made else { return self.full(c) };
            next = n;
            self.order_fall -= 1;
            if self.order_fall == 0 {
                new_next = next;
                self.text -= (self.max != mc) as u32;
            }
        }

        let n = self.states(mc);
        let rest = self.sum(mc).wrapping_sub(n + freq - 1);
        while c != mc {
            let n1 = self.states(c);
            let mut sum;
            if n1 == 1 {
                let Some(s) = self.block(0) else { return self.full(c) };
                let one = self.state(c + 2);
                self.set_state(s, one);
                self.set_first(c, s);
                let f = one[1] as u32;
                let f = if f < MAX_FREQ / 4 - 1 { f * 2 } else { MAX_FREQ - 4 };
                self.set_freq(s, f);
                sum = f + self.init_esc + (n > 3) as u32;
            } else {
                if n1.is_multiple_of(2) {
                    let units = n1 / 2;
                    let i = self.index(units);
                    if i != self.index(units + 1) {
                        let Some(to) = self.block(i + 1) else { return self.full(c) };
                        let old = self.first(c);
                        self.copy_units(old, to, units);
                        self.give(old, i);
                        self.set_first(c, to);
                    }
                }
                sum = self.sum(c);
                sum += if I { (3 * n1 < n + 1) as u32 } else { (2 * n1 < n) as u32 + 2 * (4 * n1 <= n && sum <= 8 * n1) as u32 };
            }
            let cf = 2 * (sum + 6) * freq;
            let sf = rest.wrapping_add(sum);
            let f = if cf < 6 * sf {
                sum += if I { 4 } else { 3 };
                1 + (cf > sf) as u32 + (cf >= 4 * sf) as u32
            } else {
                let more = |k: u32| (cf + !I as u32 > k * sf) as u32;
                let f = 4 + more(9) + more(12) + more(15);
                sum += f;
                f
            };
            let s = self.first(c) + n1 * STATE;
            let t = new_next.to_le_bytes();
            self.set_state(s, [symbol, f as u8, t[0], t[1], t[2], t[3]]);
            self.set_states(c, n1 + 1);
            self.set_sum(c, sum);
            if I {
                self.set_flags(c, self.flags(c) | high3(symbol));
            }
            c = self.suffix(c);
        }
        (self.min, self.max) = (next, next);
    }

    /// Halves the frequencies of the context.
    fn rescale(&mut self) {
        let c = self.min;
        let first = self.first(c);
        let found = self.state(self.found);
        self.mem.copy_within(first as usize..self.found as usize, (first + STATE) as usize);
        self.set_state(first, found);

        let add = (self.order_fall != 0) as u32;
        let mut esc = self.sum(c) - self.freq(first);
        let mut sum = (self.freq(first) + 4 + add) / 2;
        self.set_freq(first, sum);
        let n = self.states(c);
        for i in 1..n {
            let s = first + i * STATE;
            let mut v = self.state(s);
            esc -= v[1] as u32;
            v[1] = ((v[1] as u32 + add) / 2) as u8;
            sum += v[1] as u32;
            let mut to = s;
            while to != first && v[1] as u32 > self.freq(to - STATE) {
                to -= STATE;
            }
            self.mem.copy_within(to as usize..s as usize, (to + STATE) as usize);
            self.set_state(to, v);
        }

        let gone = (0..n).rev().take_while(|i| self.freq(first + i * STATE) == 0).count() as u32;
        if gone > 0 {
            esc += gone;
            let left = n - gone;
            self.set_states(c, left);
            let units = n.div_ceil(2);
            if left == 1 {
                let mut one = self.state(first);
                let mut f = one[1] as u32;
                if I {
                    f = (2 * f).div_ceil(esc).min(MAX_FREQ / 3);
                    self.set_flags(c, self.flags(c) & PREV_HIGH | high3(one[0]));
                } else {
                    loop {
                        esc /= 2;
                        f = f.div_ceil(2);
                        if esc <= 1 {
                            break;
                        }
                    }
                }
                one[1] = f as u8;
                self.set_state(c + 2, one);
                self.found = c + 2;
                self.give(first, self.index(units));
                return;
            }
            let to = self.shrink(first, units, left.div_ceil(2));
            self.set_first(c, to);
        }
        self.set_sum(c, sum + esc.div_ceil(2));
        if I {
            self.set_flags(c, self.flags(c) | RESCALED);
        }
        self.found = self.first(c);
    }

    // ---- variant I: thinning out ----

    /// Leaves the context with this one state.
    fn single(&mut self, c: u32, s: u32) {
        let mut one = self.state(s);
        one[1] = ((one[1] as u32 + 11) >> 3) as u8;
        self.set_flags(c, self.flags(c) & PREV_HIGH | high3(one[0]));
        self.set_state(c + 2, one);
    }

    fn give_context(&mut self, at: u32) {
        if at == self.units_start {
            self.units_start += UNIT;
        } else {
            self.give(at, 0);
        }
    }

    /// After states were taken from the context.
    fn refresh(&mut self, c: u32, units: u32, scale: bool) {
        let n = self.states(c);
        let first = self.shrink(self.first(c), units, n.div_ceil(2));
        self.set_first(c, first);
        let sum = self.sum(c);
        let scale = (scale || sum >= 1 << 15) as u32;
        let (mut esc, mut new, mut high) = (sum, 0, 0);
        for i in 0..n {
            let s = first + i * STATE;
            let f = self.freq(s);
            esc = esc.wrapping_sub(f);
            let f = (f + scale) >> scale;
            new += f;
            self.set_freq(s, f);
            high |= high3(self.symbol(s));
        }
        self.set_sum(c, new.wrapping_add(esc.wrapping_add(scale) >> scale));
        let keep = PREV_HIGH + if scale == 1 { RESCALED } else { 0 };
        self.set_flags(c, self.flags(c) & keep | high);
    }

    /// Takes away what leads nowhere from the context and those behind it. 0: nothing is left.
    fn cut_off(&mut self, c: u32, order: u32) -> u32 {
        let n = self.states(c);
        if n == 1 {
            let next = self.next(c + 2);
            if next >= self.units_start {
                let next = if order < self.order { self.cut_off(next, order + 1) } else { 0 };
                self.set_next(c + 2, next);
                if next != 0 || order <= 9 {
                    return c;
                }
            }
            self.give_context(c);
            return 0;
        }

        let units = n.div_ceil(2);
        let i = self.index(units);
        let mut first = self.first(c);
        // Away from the text, which gets the room.
        if first.wrapping_sub(self.units_start) <= 1 << 14 && first <= self.free[i] {
            let to = self.take(i);
            self.set_first(c, to);
            self.copy_units(first, to, units);
            if first == self.units_start {
                self.units_start += self.units[i] as u32 * UNIT;
            } else {
                self.give(first, i);
            }
            first = to;
        }

        let mut left = n;
        for k in (0..n).rev() {
            let s = first + k * STATE;
            let next = self.next(s);
            if next < self.units_start {
                left -= 1;
                let last = first + left * STATE;
                if order > 0 {
                    let v = self.state(last);
                    self.set_state(s, v);
                } else {
                    self.swap(s, last);
                    self.set_next(last, 0);
                }
            } else {
                let next = if order < self.order { self.cut_off(next, order + 1) } else { 0 };
                self.set_next(s, next);
            }
        }
        if left != n && order > 0 {
            if left == 0 {
                self.give(first, i);
                self.give_context(c);
                return 0;
            }
            self.set_states(c, left);
            if left == 1 {
                self.single(c, first);
                self.give(first, i);
            } else {
                self.refresh(c, units, self.sum(c) > 16 * (left - 1));
            }
        }
        c
    }

    /// Lets the text have the free blocks behind it.
    fn expand_text(&mut self) {
        if self.lo != self.hi {
            self.put32(self.lo, 0);
        }
        let mut gone = [0; SIZES];
        let mut n = self.units_start;
        while self.get32(n) == FREE {
            self.put32(n, 0);
            let units = self.get32(n + 8);
            gone[self.index(units)] += 1;
            n += units * UNIT;
        }
        self.units_start = n;
        for (i, gone) in gone.iter_mut().enumerate() {
            self.count[i] -= *gone;
            let (mut before, mut n) = (0, self.free[i]);
            while *gone > 0 {
                let next = self.get32(n + 4);
                if self.get32(n) != 0 {
                    before = n;
                } else {
                    *gone -= 1;
                    if before == 0 {
                        self.free[i] = next;
                    } else {
                        self.put32(before + 4, next);
                    }
                }
                n = next;
            }
        }
    }

    fn used(&self) -> u32 {
        let free: u32 = self.count.iter().zip(&self.units).map(|(n, u)| n * *u as u32).sum();
        self.mem.len() as u32 - self.start - (self.hi - self.lo) - (self.units_start - self.text) - free * UNIT
    }

    fn restore(&mut self, failed: u32) {
        self.text = self.start;
        let mut c = self.max;
        while c != failed {
            let n = self.states(c) - 1;
            self.set_states(c, n);
            if n == 1 {
                let s = self.first(c);
                self.single(c, s);
                self.give_context(s);
            } else {
                self.refresh(c, n / 2 + 1, false);
            }
            c = self.suffix(c);
        }
        while c != self.min {
            let n = self.states(c);
            if n == 1 {
                let f = self.freq(c + 2);
                self.set_freq(c + 2, f.div_ceil(2));
            } else {
                self.set_sum(c, self.sum(c) + 4);
                if self.sum(c) > 128 + 4 * (n - 1) {
                    self.refresh(c, n.div_ceil(2), true);
                }
            }
            c = self.suffix(c);
        }
        let size = self.mem.len() as u32 - self.start;
        if !self.cut || self.used() < size / 2 {
            self.restart();
        } else {
            while self.suffix(self.max) != 0 {
                self.max = self.suffix(self.max);
            }
            loop {
                self.cut_off(self.max, 0);
                self.expand_text();
                if self.used() <= size / 4 * 3 {
                    break;
                }
            }
            self.glue_count = 0;
            self.order_fall = self.order;
        }
        self.min = self.max;
    }

    // ---- decoding ----

    fn begin(&mut self) -> io::Result<()> {
        if !I {
            self.rc.byte()?;
            if self.rc.code != 0 {
                return Err(bad());
            }
        }
        (0..4).try_for_each(|_| self.rc.byte())?;
        if self.rc.code == !0 { Err(bad()) } else { Ok(()) }
    }

    #[inline(always)]
    fn normalize(&mut self) -> io::Result<()> {
        let r = &mut self.rc;
        if I {
            loop {
                if r.low ^ r.low.wrapping_add(r.range) >= 1 << 24 {
                    if r.range >= 1 << 15 {
                        break;
                    }
                    r.range = r.low.wrapping_neg() & 0x7fff;
                }
                r.byte()?;
                r.range <<= 8;
                r.low <<= 8;
            }
        } else {
            while r.range < 1 << 24 {
                r.byte()?;
                r.range <<= 8;
            }
        }
        Ok(())
    }

    /// Cuts the range into `total` parts, and gives the one the code is in, and how many it made.
    #[inline(always)]
    fn part(&mut self, total: u32) -> io::Result<(u32, u32)> {
        let r = &mut self.rc;
        let total = if I { total.min(r.range) } else { total };
        r.range = r.range.checked_div(total).ok_or_else(bad)?;
        let at = r.code.checked_div(r.range).ok_or_else(bad)?;
        if at < total { Ok((at, total)) } else { Err(bad()) }
    }

    #[inline(always)]
    fn narrow(&mut self, from: u32, n: u32) {
        let r = &mut self.rc;
        let from = from * r.range;
        r.low = r.low.wrapping_add(from);
        r.code = r.code.wrapping_sub(from);
        r.range = r.range.wrapping_mul(n);
    }

    fn follow(&mut self) {
        let next = self.next(self.found);
        if self.order_fall == 0 && next >= self.units_start {
            (self.min, self.max) = (next, next);
        } else {
            self.update();
        }
    }

    /// None: the end mark.
    fn symbol_in(&mut self) -> io::Result<Option<u8>> {
        let mut masked = [0xffu8; 256];
        let c = self.min;
        let n = self.states(c);
        if n > 1 {
            let (first, sum) = (self.first(c), self.sum(c));
            let (at, total) = self.part(sum)?;
            let mut low = 0;
            let mut hit = None;
            for (i, s) in self.mem[first as usize..][..(n * STATE) as usize].as_chunks::<{ STATE as usize }>().0.iter().enumerate() {
                let f = s[1] as u32;
                if at < low + f {
                    hit = Some((i as u32, s[0], f));
                    break;
                }
                low += f;
            }
            if let Some((i, symbol, f)) = hit {
                self.narrow(low, f);
                self.normalize()?;
                let mut s = first + i * STATE;
                self.set_freq(s, f + 4);
                self.set_sum(c, sum + 4);
                if i == 0 {
                    self.prev_success = 2 * f + I as u32 > sum;
                    self.run += self.prev_success as i32;
                } else {
                    self.prev_success = false;
                    if f + 4 > self.freq(s - STATE) {
                        self.swap(s, s - STATE);
                        s -= STATE;
                    }
                }
                self.found = s;
                // Behind another state it can be over the limit too, then it waits.
                if f + 4 > MAX_FREQ && s == first + i.saturating_sub(1) * STATE {
                    self.rescale();
                }
                self.follow();
                return Ok(Some(symbol));
            }
            self.prev_success = false;
            self.narrow(low, total.wrapping_sub(low));
            self.high = high3(self.symbol(self.found));
            for s in self.mem[first as usize..][..(n * STATE) as usize].as_chunks::<{ STATE as usize }>().0 {
                masked[s[0] as usize] = 0;
            }
        } else {
            let s = c + 2;
            let (symbol, f) = (self.symbol(s), self.freq(s));
            let shape = if I {
                self.flags(c)
            } else {
                self.high = high3(self.symbol(self.found));
                self.high + high4(symbol)
            };
            let wide = match self.states(self.suffix(c)) {
                1 => 0,
                2 => 2,
                3..=11 => 4,
                _ => 6,
            };
            let row = if I { self.see_row[f as usize - 1] as usize } else { f as usize - 1 };
            let bin = &mut self.bins[row][self.prev_success as usize + if self.run < 0 { 32 } else { 0 } + wide + shape as usize];
            let p = *bin as u32;
            let bound = (self.rc.range >> 14) * p;
            let less = p - ((p + 32) >> 7);
            if self.rc.code < bound {
                *bin = (less + 128) as u16;
                self.rc.range = bound;
                self.normalize()?;
                self.found = s;
                self.prev_success = true;
                self.run += 1;
                self.set_freq(s, f + (f < if I { 196 } else { 128 }) as u32);
                self.follow();
                return Ok(Some(symbol));
            }
            *bin = less as u16;
            const ESCAPE: [u8; 16] = [25, 14, 9, 7, 5, 5, 4, 4, 4, 3, 3, 3, 2, 2, 2, 2];
            self.init_esc = ESCAPE[(less >> 10) as usize] as u32;
            let r = &mut self.rc;
            r.low = r.low.wrapping_add(bound);
            r.code -= bound;
            r.range = if I { r.range & !0x3fff } else { r.range } - bound;
            masked[symbol as usize] = 0;
            self.prev_success = false;
        }

        loop {
            self.normalize()?;
            let mut c = self.min;
            let before = self.states(c);
            while self.states(c) == before {
                self.order_fall += 1;
                c = self.suffix(c);
                if c == 0 {
                    return Ok(None);
                }
            }
            self.min = c;
            let (first, n) = (self.first(c), self.states(c));
            let states = first as usize..(first + n * STATE) as usize;
            let known: u32 = self.mem[states.clone()].as_chunks::<{ STATE as usize }>().0.iter().map(|s| (s[1] & masked[s[0] as usize]) as u32).sum();

            let see = (n != 256).then(|| {
                let suffix = self.states(self.suffix(c));
                let sum = self.sum(c);
                if I {
                    let k = (sum > 11 * n) as usize + 2 * (2 * n < suffix + before) as usize + self.flags(c) as usize;
                    (self.see_row[n as usize + 1] as usize - 3, k)
                } else {
                    let new = n - before;
                    let k = (new < suffix.wrapping_sub(n)) as usize + 2 * (sum < 11 * n) as usize + 4 * (before > new) as usize + self.high as usize;
                    (self.see_row[new as usize - 1] as usize, k)
                }
            });
            let esc = see.map_or(1, |(i, k)| {
                let s = &mut self.see[i][k];
                let r = s.sum >> s.shift;
                s.sum -= r;
                r.max(1) as u32
            });
            let (at, total) = self.part(known + esc)?;
            if at < known {
                let (mut low, mut s) = (0, first);
                let f = loop {
                    let f = (self.mem[s as usize + 1] & masked[self.mem[s as usize] as usize]) as u32;
                    if at < low + f {
                        break f;
                    }
                    low += f;
                    s += STATE;
                };
                self.narrow(low, f);
                self.normalize()?;
                if let Some((i, k)) = see {
                    let s = &mut self.see[i][k];
                    if s.shift < 7 {
                        s.count = s.count.wrapping_sub(1);
                        if s.count == 0 {
                            s.sum <<= 1;
                            s.count = 3 << s.shift;
                            s.shift += 1;
                        }
                    }
                }
                let symbol = self.symbol(s);
                self.found = s;
                self.run = self.first_run;
                self.set_sum(c, self.sum(c) + 4);
                self.set_freq(s, f + 4);
                if f + 4 > MAX_FREQ {
                    self.rescale();
                }
                self.update();
                return Ok(Some(symbol));
            }
            self.narrow(known, total.wrapping_sub(known));
            if let Some((i, k)) = see {
                let s = &mut self.see[i][k];
                s.sum = s.sum.wrapping_add((known + esc) as u16);
            }
            for s in self.mem[states].as_chunks::<{ STATE as usize }>().0 {
                masked[s[0] as usize] = 0;
            }
        }
    }
}

impl<R: Read, const I: bool> Read for Reader<R, I> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.left) as usize;
        if n > 0 && !self.started {
            self.begin()?;
            self.started = true;
        }
        for b in &mut buf[..n] {
            *b = self.symbol_in()?.ok_or_else(bad)?;
        }
        self.left -= n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(n: u32) -> Vec<u8> {
        (0..n).flat_map(|i| format!("{} line {}, ", i.wrapping_mul(i).wrapping_mul(7919) % 1000, i % 7).into_bytes()).collect()
    }

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }

    fn all(mut r: impl Read) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        r.read_to_end(&mut v).map(|_| v)
    }

    /// Order 6 in 2 KB, which fill up again and again.
    #[test]
    fn variant_h() {
        let z = bytes(
            "\
            002fefe17f10a82953ca725c92a91757d60015ae3deb170753bfbb1fa0456e9a47d0b1792f282f71b55a89fcfd6873a9391af6e281baeb93677b5866b21efaa5586e52175308aea64b8316\
            efb45e4e131532e9b8efcb864be4ddce9bdf94a068a4f425f2e7a2f9cfc86325fa6eae2c8bcc232b33a51e83105aefd5efaeb31c3157a27c2be6a69d3a3a8928b8f432ab18aea020691a26\
            dafa8d5413cd7b31276b7c6717b0983e161ee1dd28f60007529bd2975963ec1be9ba24078aba40a95aafc58f21f98657c56829229dceab2627ee6ea9a68c27f0a41bcc889649eea13edb80\
            a057b3f6ae204b8a6ae003b76baf7c66afc5e06c131f078178675cd89f776cac1792abf14fa7366aa3a2bb4d3b5d6ec8bdca6828f6f490c8712a842c239d8b3ba96b2a5bc921381aa7eaf8\
            2c6ef6b3194e3d8699175d8b9f20d912ba7c025ee1dd7e6cbe6ce4f0c9e97e3e25e4756211a3ce697cc392c6b72ac427d3e0895f9f10a56d4235d3841c47b3135d50c953777023f3d4487a\
            1559e7ff518e400e22f6e285e25d5a86e48a5e4f74cd8405ac226e9f06c8b9047d1ccd3228b1a35a71474e42f46ce60595c6d8044524881c8367344c0e4d200d88c540c796a88e2c955eb9\
            9fed840335e05c769ac919cd315f472473d1a9ff8045f99ebb73d24903ef74a87d7e3c15c83fcf3205c4d0c09579acb386049f1054db3e30bfe2e09856bec3ea20ec745089fe7ef420476c\
            efcaedc3e5ae7c800b5317c54d205e6571ba5a9efcc7396833bec7c4b267a76e8f7682a761e33bfe8611ec16e297f3b7c6e4d938b04f18158e6454850b768a1c0d1c41074b0619cdb44e73\
            96e67c7bc91343119bbd6c6a560963df862e7dec4fdf1e793ba0700aa6e889edd891cf3e89b7f8d03fe1c65bd261592337d30c6fe69e4fcd3596f998757e8051036aa21ead3d49ca52c85e\
            f36e124c86a2b5bf5321f303bf228c911778ae94c13df8819029655fdf7d7e1d58d73eae5c5b521458e1f54a324f32ea23b3b63af11f5e24a64a9fe55cfa9139bda36ed7ef74a0629a506b\
            1662b656e8092b945b4a73dfec2e7b9fb8d445ae9a78253cd9c2c69e1218ab6f1afc9eaecb34b59a8c857f4d14458e4f28aa5d14bef1850d37ed888aa885a5ca11ae244240e8b6f7210a8a\
            60f2d0879f74edcc467832deca777e06664f7b5cd7e73efc8012fc9385d1a1911e7f596ae087033daf33d351101e67899ab6c1511a5050ba4884511b8b35a640413cab93363c5601be5f8b\
            ce2479b1bb3bf649d0361640b446f81e6011ef3a4c7d90a8bf5035b3daf518208bb54382b342e96454fbdcd79bcd2f35ba18f21a6bb38c40eff42fe047aec011d24f790c5961144002acd8\
            33e7566ef9de7d55a8a8ecf8228d2f68587a49149f992c7d3e19a3ff36302186b5fabcb607e8dfecc4334875fc73b08be5d7e053f2373d3d35e0d488cf1f7027ffcc75675d8446001d7426\
            6dbe97f686ac9affc0103586ff55d6d4cc92f135a64aa9fb9affc7b857aa696974cba87e46a38a5c5573af933ba6db7bc3f304d85ee148646518c680bde4d0a7681f8e054168dc54f41ec2\
            79bc79f5a99f5d43abf15fc5be51b44ce31cf7200230db83d3a9b856fb394c0b3aafcb60126dae2641c4cf8dcb33130c4251a5249299561787f073298d0b140bab0fba885d448344c211e4\
            86ce3979a8475596800850553e942e1bcc59a3fa27900d02fcfb0bf1b0b7854fe9b5120a1b43daa47382eb2e9a29ae1a924c86b67b006bbadcd77782525c6a53e7ed958736f68003a7d3db\
            d4b9a14930ee3542522dc2ac5e843aa851d0d3afeb41b2cb02495277bf147e3f1e6f52af24e9b27d7b7d5682f9df8b0436d60d0864480906a26c614577e0e6ee5fd074d2d4498bc7021505\
            769ebe0c7914ccab2d4e17a5b8a4d25d835d184364468fc9dcf835d13d95cb670d5dcc000f98895463dc5fdca99c316b8d47d1165f639d8f784f797df6260a592d4228d34e113d6d356d37\
            949fd85fcfb3c4375a4f20939fe07b1d14334f8df043706ec991a9e4058bc7129a7168916ee58a3820125ca3bb1066617a73532c05a9f62bf612778ef72ec76227902661c6b65a39e2e141\
            682060212f8bdabc995e995607731d46fc7e16d2cb62a79ded164091c0f4628bcd50449413cf8842f5c3693e553b7c3e1122f70c7803e7e9a7a0af4174c6e781f61706d19aebab02994daf\
            1261b6f76373e4f8d5cc01f46a6a63c98cc3907a24756e63d9f548721362ed02f3a3ff3bb9cb17ef6c19849a339c0bd19fc0df209ba2118b3198beadc3b2d187d1c68f5765408c99be8261\
            4e53ae62aca73b9c136edd6fd4942c1995d1ceaf7d3d917b74d7c3e617b4499be1bc2396714ea409377799a3e22ec23f56d9cc738a563b4bbef9b4c607337e9e152ec636e2663ab84b1ef0\
            b5701b8133d6a9fe89a7817cccd45d75a173d7e715ce78d7e3129d07eea97bbc7a5eb8bfa648cea62585da9c13dabbfa2fff8d2742849d3b020704828f7301cbb12cf71500ab01fff41c59\
            13667e6216b75ac6f7868a1b35c289d8c7bb5f1de473660279aa3e8f6d1a178fd0291c2a855b0d459ff4147171918b2b1246515569c43e80cd328915895e5c91b5057faf947206f4aac20a\
            c439892507799c6c9b0bd423687f42607cca104f486f44bd4a613fe32263b605a5e24ee0c217df54fc8454457730ce4d48ac5aa6e6170a9a06e27131ada40a1b62f9db82b56e4776c17187\
            f0fa9ffcea4ad5ff44d39a905aaa5cb81a222dc747af93d58eb9530274e23160a31cfac89a3dfa0eaaac4e5f56d846336bd704e2036229341d1810c41ae984eb2fb2125b22c704a12e9c5f\
            00",
        );
        let props = [6, 0, 8, 0, 0];
        let d = lines(250);
        let read = |z: &[u8]| all(ReaderH::new(z, &props, d.len() as u64).unwrap());
        assert!(read(&z).unwrap() == d);
        assert!(read(&z[..z.len() / 2]).is_err());
        for at in (0..z.len()).step_by(41) {
            let mut b = z.clone();
            b[at] ^= 0x10;
            assert!(read(&b).map_or(true, |v| v != d), "{at}");
        }
        assert!(ReaderH::new(&z[..], &[1, 0, 8, 0, 0], 1).is_err());
        assert!(ReaderH::new(&z[..], &[6, 0, 0, 0, 0], 1).is_err());
    }

    #[test]
    fn variant_i() {
        let z = bytes(
            "\
            07002fefe171f62859835682ff9d14fde7e3b368cf310fb4e052edf9c06c9e0f9d9b518fe1b97dce64de9f622d1cb5e77f75cf7f9897ee067486ef2ef99ac36290b021838a03b447fe68db\
            4ec5c3288e6e6dd2b37b3df6be1ba43a498c75c1882c080e0bc325e5bce7e751399d639490d515cb45c5a4a4d7308c161f7e42591c5878b16f321d2b6171ea3ea3d4aba01a2a4e2e2c34c7\
            f64c463d922645067ade90ddea5d7966",
        );
        let d = lines(60);
        assert!(all(ReaderI::new(&z[..], d.len() as u64).unwrap()).unwrap() == d);
        assert!(all(ReaderI::new(&z[..z.len() / 2], d.len() as u64).unwrap()).is_err());
        assert!(ReaderI::new(&[7, 0x20][..], 1).is_err());
    }
}
