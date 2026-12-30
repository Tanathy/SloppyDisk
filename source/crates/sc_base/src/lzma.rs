//! LZMA and LZMA2. Reading is a stream; writing takes blocks in memory, each packed on its
//! own, so that they can be packed on threads.

use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

const STATES: usize = 12;
const LITERAL: usize = 0x300;
const MIN: usize = 2;
const MAX: usize = 273;
/// Distances from this slot on have their low four bits coded with contexts of their own.
const ALIGNED: u32 = 14;
const EVEN: u16 = 1 << 10;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged LZMA data")
}

/// What the last symbols were, as 0 to 11; below 7 the last one was a literal.
fn after_literal(s: usize) -> usize {
    match s {
        0..4 => 0,
        4..10 => s - 3,
        _ => s - 6,
    }
}

fn after_match(s: usize) -> usize {
    if s < 7 { 7 } else { 10 }
}

fn after_rep(s: usize) -> usize {
    if s < 7 { 8 } else { 11 }
}

fn after_short_rep(s: usize) -> usize {
    if s < 7 { 9 } else { 11 }
}

#[derive(Clone)]
struct Lens {
    long: u16,
    longer: u16,
    low: [[u16; 8]; 16],
    mid: [[u16; 8]; 16],
    high: [u16; 256],
}

/// The chances (of 2048) that a bit is 0.
#[derive(Clone)]
struct Model {
    is_match: [[u16; 16]; STATES],
    is_rep: [u16; STATES],
    /// Not the last distance; then not the one before; then not the third.
    is_rep0: [u16; STATES],
    is_rep1: [u16; STATES],
    is_rep2: [u16; STATES],
    rep0_long: [[u16; 16]; STATES],
    slot: [[u16; 64]; 4],
    /// Of the slots 4 to 13, a tree each.
    low: [[u16; 32]; 10],
    align: [u16; 16],
    lens: Lens,
    rep_lens: Lens,
    literal: Vec<[u16; LITERAL]>,
}

impl Model {
    fn new(p: Props) -> Box<Model> {
        let lens = Lens { long: EVEN, longer: EVEN, low: [[EVEN; 8]; 16], mid: [[EVEN; 8]; 16], high: [EVEN; 256] };
        Box::new(Model {
            is_match: [[EVEN; 16]; STATES],
            is_rep: [EVEN; STATES],
            is_rep0: [EVEN; STATES],
            is_rep1: [EVEN; STATES],
            is_rep2: [EVEN; STATES],
            rep0_long: [[EVEN; 16]; STATES],
            slot: [[EVEN; 64]; 4],
            low: [[EVEN; 32]; 10],
            align: [EVEN; 16],
            lens: lens.clone(),
            rep_lens: lens,
            literal: vec![[EVEN; LITERAL]; 1 << (p.lc + p.lp)],
        })
    }
}

#[derive(Clone, Copy)]
struct Props {
    lc: u32,
    lp: u32,
    pb: u32,
}

impl Props {
    fn new(b: u8) -> io::Result<Props> {
        let b = b as u32;
        if b >= 9 * 5 * 5 { Err(bad()) } else { Ok(Props { lc: b % 9, lp: b / 9 % 5, pb: b / 45 }) }
    }

    /// Which literal model: from the place and the byte before.
    #[inline(always)]
    fn literal(&self, at: usize, before: u8) -> usize {
        (at & ((1 << self.lp) - 1)) << self.lc | before as usize >> (8 - self.lc)
    }
}

// ---- reading ----

struct Range<'a> {
    src: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl Range<'_> {
    /// Past the end come zeros, and `pos` tells that it happened.
    #[inline(always)]
    fn fill(&mut self) {
        if self.range < 1 << 24 {
            self.range <<= 8;
            self.code = self.code << 8 | self.src.get(self.pos).copied().unwrap_or(0) as u32;
            self.pos += 1;
        }
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16) -> usize {
        self.fill();
        let bound = (self.range >> 11) * *p as u32;
        if self.code < bound {
            self.range = bound;
            *p += (2048 - *p) >> 5;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> 5;
            1
        }
    }

    /// `bit` without a jump: better where the value cannot be guessed.
    #[inline(always)]
    fn even_bit(&mut self, p: &mut u16) -> usize {
        self.fill();
        let v = *p as u32;
        let bound = (self.range >> 11) * v;
        let (rest, over) = self.code.overflowing_sub(bound);
        // All ones for a 0.
        let zero = (over as u32).wrapping_neg();
        self.range = (self.range - bound) ^ ((self.range - bound) ^ bound) & zero;
        self.code = rest.wrapping_add(bound & zero);
        *p = v.wrapping_sub(v.wrapping_sub(2017 & zero).cast_signed().wrapping_shr(5).cast_unsigned()) as u16;
        !over as usize
    }

    #[inline(always)]
    fn tree<const N: usize>(&mut self, p: &mut [u16; N]) -> usize {
        let mut m = 1;
        while m < N {
            m = m << 1 | self.even_bit(&mut p[m & (N - 1)]);
        }
        m - N
    }

    /// `n` bits, the lowest first.
    #[inline(always)]
    fn tree_back(&mut self, p: &mut [u16], n: u32) -> u32 {
        let (mut m, mut v) = (1, 0);
        for i in 0..n {
            let b = self.bit(&mut p[m]);
            m = m << 1 | b;
            v |= (b as u32) << i;
        }
        v
    }

    fn direct(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            self.fill();
            self.range >>= 1;
            let b = (self.code >= self.range) as u32;
            self.code -= self.range & b.wrapping_neg();
            v = v << 1 | b;
        }
        v
    }

    fn len(&mut self, l: &mut Lens, pos: usize) -> usize {
        MIN + if self.bit(&mut l.long) == 0 {
            self.tree(&mut l.low[pos])
        } else if self.bit(&mut l.longer) == 0 {
            8 + self.tree(&mut l.mid[pos])
        } else {
            16 + self.tree(&mut l.high)
        }
    }
}

/// No symbol takes more bytes than this.
const AHEAD: usize = 32;

enum Stop {
    /// Input runs low.
    Hungry,
    /// As far as asked.
    Full,
    /// The end mark.
    End,
}

struct Decoder {
    model: Box<Model>,
    props: Props,
    state: usize,
    reps: [u32; 4],
    range: u32,
    code: u32,
    /// Of the last match, still to be copied.
    left: usize,
    /// The dictionary goes round in it once it has its full size.
    dict: Vec<u8>,
    size: usize,
    at: usize,
    round: bool,
    given: usize,
    /// Bytes since the start, for the contexts.
    total: usize,
}

impl Decoder {
    fn new(props: Props, dict: u32) -> Decoder {
        Decoder {
            model: Model::new(props),
            props,
            state: 0,
            reps: [0; 4],
            range: !0,
            code: 0,
            left: 0,
            dict: Vec::new(),
            size: (dict as usize).max(4096),
            at: 0,
            round: false,
            given: 0,
            total: 0,
        }
    }

    fn reset(&mut self, props: Props) {
        self.model = Model::new(props);
        self.props = props;
        self.state = 0;
        self.reps = [0; 4];
    }

    /// The first five bytes of the coded data.
    fn start(&mut self, b: &[u8; 5]) -> io::Result<()> {
        self.range = !0;
        self.code = u32::from_be_bytes([b[1], b[2], b[3], b[4]]);
        if b[0] == 0 { Ok(()) } else { Err(bad()) }
    }

    /// Makes room when all of it was handed over. Gives the place up to which it can be filled.
    fn room(&mut self) -> usize {
        if self.at == self.dict.len() {
            if self.dict.len() < self.size {
                self.dict.resize((self.dict.len() * 2).max(1 << 16).min(self.size), 0);
            } else {
                self.at = 0;
                self.round = true;
            }
            self.given = self.at;
        }
        self.dict.len()
    }

    fn take(&mut self, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.at - self.given);
        buf[..n].copy_from_slice(&self.dict[self.given..][..n]);
        self.given += n;
        n
    }

    /// Unpacks up to the place `limit`. `whole`: nothing follows `src`.
    fn run(&mut self, src: &[u8], pos: &mut usize, whole: bool, limit: usize) -> io::Result<Stop> {
        let mut r = Range { src, pos: *pos, range: self.range, code: self.code };
        let mut o = Out { dict: &mut self.dict, at: self.at, size: self.size, reach: if self.round { self.size } else { self.at } };
        let (mut state, mut reps, mut left) = (self.state, self.reps, self.left);
        let m = &mut *self.model;
        let props = self.props;
        let pos_mask = (1 << props.pb) - 1;
        // From a place in the dictionary to the bytes so far.
        let before = self.total.wrapping_sub(self.at);
        let end = 'all: {
            if left > 0 && !o.copy(reps[0], &mut left, limit) {
                break 'all Err(bad());
            }
            while o.at < limit {
                if r.pos + AHEAD > src.len() && (!whole || r.pos > src.len()) {
                    break 'all Ok(Stop::Hungry);
                }
                let total = o.at.wrapping_add(before);
                let pos = total & pos_mask & 15;
                if r.bit(&mut m.is_match[state][pos]) == 0 {
                    let p = &mut m.literal[props.literal(total, o.back(0).unwrap_or(0))];
                    let mut sym = 1;
                    if state >= 7 {
                        let Some(like) = o.back(reps[0]) else { break 'all Err(bad()) };
                        let mut like = like as usize;
                        // As long as it is like the byte after the last match, that byte helps.
                        let mut same = 0x100;
                        while sym < 0x100 {
                            like <<= 1;
                            let hint = like & same;
                            let b = r.even_bit(&mut p[same + hint + sym]);
                            sym = sym << 1 | b;
                            same &= !(hint ^ b.wrapping_neg());
                        }
                    } else {
                        while sym < 0x100 {
                            sym = sym << 1 | r.even_bit(&mut p[sym]);
                        }
                    }
                    o.push(sym as u8);
                    state = after_literal(state);
                    continue;
                }
                if r.bit(&mut m.is_rep[state]) == 0 {
                    left = r.len(&mut m.lens, pos);
                    state = after_match(state);
                    let slot = r.tree(&mut m.slot[(left - MIN).min(3)]) as u32;
                    let dist = if slot < 4 {
                        slot
                    } else {
                        let n = slot / 2 - 1;
                        let top = (2 | slot & 1) << n;
                        if slot < ALIGNED {
                            top + r.tree_back(&mut m.low[slot as usize - 4], n)
                        } else {
                            top.wrapping_add(r.direct(n - 4) << 4).wrapping_add(r.tree_back(&mut m.align, 4))
                        }
                    };
                    if dist == !0 {
                        left = 0;
                        r.fill();
                        break 'all Ok(Stop::End);
                    }
                    reps = [dist, reps[0], reps[1], reps[2]];
                } else {
                    if r.bit(&mut m.is_rep0[state]) == 0 {
                        if r.bit(&mut m.rep0_long[state][pos]) == 0 {
                            state = after_short_rep(state);
                            let Some(b) = o.back(reps[0]) else { break 'all Err(bad()) };
                            o.push(b);
                            continue;
                        }
                    } else if r.bit(&mut m.is_rep1[state]) == 0 {
                        reps = [reps[1], reps[0], reps[2], reps[3]];
                    } else if r.bit(&mut m.is_rep2[state]) == 0 {
                        reps = [reps[2], reps[0], reps[1], reps[3]];
                    } else {
                        reps = [reps[3], reps[0], reps[1], reps[2]];
                    }
                    left = r.len(&mut m.rep_lens, pos);
                    state = after_rep(state);
                }
                if !o.copy(reps[0], &mut left, limit) {
                    break 'all Err(bad());
                }
            }
            Ok(Stop::Full)
        };
        self.total = o.at.wrapping_add(before);
        self.at = o.at;
        (self.state, self.reps, self.left) = (state, reps, left);
        (*pos, self.range, self.code) = (r.pos, r.range, r.code);
        if r.pos > src.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        end
    }
}

/// The dictionary while it is written to.
struct Out<'a> {
    dict: &'a mut [u8],
    at: usize,
    size: usize,
    /// Bytes that can be looked back at.
    reach: usize,
}

impl Out<'_> {
    /// The byte before the last `d` ones.
    #[inline(always)]
    fn back(&self, d: u32) -> Option<u8> {
        let d = d as usize;
        if d >= self.reach {
            return None;
        }
        self.dict.get(if d < self.at { self.at - d - 1 } else { self.at + self.size - d - 1 }).copied()
    }

    #[inline(always)]
    fn push(&mut self, b: u8) {
        self.dict[self.at] = b;
        self.at += 1;
        self.reach = self.reach.max(self.at);
    }

    /// Repeats `left` bytes from before the last `d`, as far as `limit`. False: there are none.
    #[inline(always)]
    fn copy(&mut self, d: u32, left: &mut usize, limit: usize) -> bool {
        let d = d as usize + 1;
        if d > self.reach {
            return false;
        }
        while *left > 0 && self.at < limit {
            let n = (*left).min(limit - self.at);
            let n = if d > self.at {
                let from = self.at + self.size - d;
                let n = n.min(d - self.at);
                self.dict.copy_within(from..from + n, self.at);
                n
            } else if n <= 16 {
                let to = &mut self.dict[self.at - d..self.at + n];
                (0..n).for_each(|i| to[d + i] = to[i]);
                n
            } else {
                let n = n.min(d);
                self.dict.copy_within(self.at - d..self.at - d + n, self.at);
                n
            };
            self.at += n;
            *left -= n;
        }
        self.reach = self.reach.max(self.at);
        true
    }
}

/// Reads until `b` is full or the stream ends.
fn fill(r: &mut impl Read, b: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < b.len() {
        match r.read(&mut b[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// An LZMA stream without a header of its own.
pub struct Reader<R> {
    from: R,
    d: Decoder,
    input: Vec<u8>,
    pos: usize,
    len: usize,
    whole: bool,
    begun: bool,
    /// Bytes still to come; None: until the end mark.
    left: Option<u64>,
}

impl<R: Read> Reader<R> {
    /// `props` is the byte with lc, lp and pb.
    pub fn new(from: R, props: u8, dict: u32, size: Option<u64>) -> io::Result<Self> {
        Ok(Reader { from, d: Decoder::new(Props::new(props)?, dict), input: vec![0; 1 << 16], pos: 0, len: 0, whole: false, begun: false, left: size })
    }

    fn feed(&mut self) -> io::Result<()> {
        if !self.whole && self.len - self.pos < AHEAD * 2 {
            self.input.copy_within(self.pos..self.len, 0);
            self.len -= self.pos;
            self.pos = 0;
            self.len += fill(&mut self.from, &mut self.input[self.len..])?;
            self.whole = self.len < self.input.len();
        }
        Ok(())
    }
}

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.d.given == self.d.at {
            if self.left == Some(0) {
                return Ok(0);
            }
            self.feed()?;
            if !self.begun {
                let b = self.input[..self.len].first_chunk::<5>().ok_or(io::ErrorKind::UnexpectedEof)?;
                self.d.start(b)?;
                self.pos = 5;
                self.begun = true;
            }
            let mut limit = self.d.room();
            let from = self.d.at;
            if let Some(left) = self.left {
                limit = limit.min(from + left.min(usize::MAX as u64 / 2) as usize);
            }
            let stop = self.d.run(&self.input[..self.len], &mut self.pos, self.whole, limit)?;
            if let Some(left) = &mut self.left {
                *left -= (self.d.at - from) as u64;
            }
            if let Stop::End = stop {
                if self.left.is_some_and(|n| n > 0) {
                    return Err(bad());
                }
                self.left = Some(0);
            }
        }
        Ok(self.d.take(buf))
    }
}

/// An LZMA2 stream, up to its end mark.
pub struct Reader2<R> {
    from: R,
    /// None before the first dictionary reset.
    d: Option<Decoder>,
    dict: u32,
    props: Option<Props>,
    chunk: Vec<u8>,
    pos: usize,
    /// Bytes the chunk still unpacks to; stored: bytes still in the stream.
    left: usize,
    stored: bool,
    /// The next coded chunk has to start a new model.
    fresh: bool,
    done: bool,
}

impl<R: Read> Reader2<R> {
    pub fn new(from: R, dict: u32) -> Self {
        Reader2 { from, d: None, dict, props: None, chunk: Vec::new(), pos: 0, left: 0, stored: false, fresh: true, done: false }
    }

    pub fn into_inner(self) -> R {
        self.from
    }

    /// Reads a chunk's header, and its data when coded.
    fn next_chunk(&mut self) -> io::Result<()> {
        let mut h = [0u8; 6];
        self.from.read_exact(&mut h[..1])?;
        let kind = h[0];
        if kind == 0 {
            self.done = true;
            return Ok(());
        }
        if kind == 1 || kind >= 0xe0 {
            // Bytes of the dictionary before are out of reach.
            match &mut self.d {
                Some(d) => (d.at, d.given, d.round, d.total) = (0, 0, false, 0),
                None => self.d = Some(Decoder::new(Props { lc: 0, lp: 0, pb: 0 }, self.dict)),
            }
            self.fresh = true;
        }
        let d = self.d.as_mut().ok_or_else(bad)?;
        self.stored = kind < 0x80;
        if self.stored {
            if kind > 2 {
                return Err(bad());
            }
            self.from.read_exact(&mut h[1..3])?;
            self.left = u16::from_be_bytes([h[1], h[2]]) as usize + 1;
            return Ok(());
        }
        let new_props = kind >= 0xc0;
        self.from.read_exact(&mut h[1..if new_props { 6 } else { 5 }])?;
        self.left = ((kind as usize & 31) << 16 | (h[1] as usize) << 8 | h[2] as usize) + 1;
        if new_props {
            let p = Props::new(h[5])?;
            if p.lc + p.lp > 4 {
                return Err(bad());
            }
            self.props = Some(p);
        }
        if kind >= 0xa0 {
            d.reset(self.props.ok_or_else(bad)?);
            self.fresh = false;
        } else if self.fresh {
            return Err(bad());
        }
        self.chunk.resize(u16::from_be_bytes([h[3], h[4]]) as usize + 1, 0);
        self.from.read_exact(&mut self.chunk)?;
        d.start(self.chunk.first_chunk().ok_or_else(bad)?)?;
        self.pos = 5;
        Ok(())
    }
}

impl<R: Read> Read for Reader2<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if let Some(d) = self.d.as_mut().filter(|d| d.given < d.at) {
                return Ok(d.take(buf));
            }
            if self.done {
                return Ok(0);
            }
            if self.left == 0 {
                self.next_chunk()?;
                continue;
            }
            let d = self.d.as_mut().ok_or_else(bad)?;
            let limit = d.room().min(d.at + self.left);
            let from = d.at;
            if self.stored {
                self.from.read_exact(&mut d.dict[from..limit])?;
                d.at = limit;
                d.total += limit - from;
            } else if let Stop::End = d.run(&self.chunk, &mut self.pos, true, limit)? {
                return Err(bad());
            }
            self.left -= d.at - from;
            if self.left == 0 && !self.stored {
                let mut r = Range { src: &self.chunk, pos: self.pos, range: d.range, code: d.code };
                r.fill();
                if r.code != 0 || r.pos != self.chunk.len() || d.left > 0 {
                    return Err(bad());
                }
            }
        }
    }
}

type Job = JoinHandle<io::Result<Vec<u8>>>;

/// An LZMA2 stream whose parts that stand on their own are unpacked on threads.
pub struct Threads2<R: Read> {
    /// None when `plain` has it.
    from: Option<R>,
    dict: u32,
    threads: usize,
    /// Bytes all of it may take.
    memory: u64,
    jobs: VecDeque<Job>,
    stop: Arc<AtomicBool>,
    now: Vec<u8>,
    given: usize,
    /// The first byte of the next part.
    next: Option<u8>,
    done: bool,
    /// The rest, from a part that is too large to be held or the only one.
    plain: Option<Reader2<io::Chain<io::Cursor<Vec<u8>>, R>>>,
}

impl<R: Read> Threads2<R> {
    pub fn new(from: R, dict: u32, threads: usize, memory: u64) -> Self {
        let (jobs, stop) = (VecDeque::new(), Arc::default());
        Threads2 { from: Some(from), dict, threads, memory, jobs, stop, now: Vec::new(), given: 0, next: None, done: false, plain: None }
    }

    /// The next part, what it unpacks to, and whether it is whole.
    fn part(&mut self) -> io::Result<(Vec<u8>, usize, bool)> {
        let from = self.from.as_mut().ok_or_else(bad)?;
        let mut byte = || {
            let mut b = [0];
            from.read_exact(&mut b).map(|_| b[0])
        };
        let mut kind = match self.next.take() {
            Some(k) => k,
            None => byte()?,
        };
        let from = self.from.as_mut().ok_or_else(bad)?;
        let (mut part, mut size) = (vec![kind], 0);
        loop {
            let at = part.len();
            let head = match kind {
                0 => {
                    self.done = true;
                    return Ok((part, size, true));
                }
                0x01..0x80 => 2,
                0x80..0xc0 => 4,
                _ => 5,
            };
            part.resize(at + head, 0);
            from.read_exact(&mut part[at..])?;
            let two = |i: usize| u16::from_be_bytes([part[at + i], part[at + i + 1]]) as usize + 1;
            let n = if head == 2 { two(0) } else { two(2) };
            size += two(0) + if head == 2 { 0 } else { (kind as usize & 31) << 16 };
            let at = part.len();
            part.resize(at + n + 1, 0);
            from.read_exact(&mut part[at..])?;
            kind = part[at + n];
            if kind == 1 || kind >= 0xe0 {
                self.next = Some(kind);
                part[at + n] = END;
                return Ok((part, size, true));
            }
            if (size + part.len()) as u64 > self.memory / 4 {
                return Ok((part, size, false));
            }
        }
    }

    fn start(&mut self) -> io::Result<()> {
        while !self.done && self.plain.is_none() && self.jobs.len() < self.threads {
            let (mut part, size, whole) = self.part()?;
            let alone = self.done && self.jobs.is_empty() && self.now.is_empty();
            if !whole || alone {
                let from = self.from.take().ok_or_else(bad)?;
                self.plain = Some(Reader2::new(io::Cursor::new(part).chain(from), self.dict));
                break;
            }
            self.threads = self.threads.min((self.memory / (size + part.len()).max(1) as u64) as usize).max(1);
            part.shrink_to_fit();
            let (dict, stop) = (self.dict.min(size as u32), self.stop.clone());
            self.jobs.push_back(std::thread::Builder::new().spawn(move || {
                let mut r = Reader2::new(&part[..], dict);
                let mut v = Vec::with_capacity(size);
                while (&mut r).take(1 << 20).read_to_end(&mut v)? > 0 {
                    if stop.load(Ordering::Relaxed) {
                        return Err(io::Error::other("stopped"));
                    }
                }
                Ok(v)
            })?);
        }
        Ok(())
    }
}

impl<R: Read> Read for Threads2<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.given == self.now.len() {
            self.start()?;
            match self.jobs.pop_front().map(|j| j.join()) {
                Some(Ok(v)) => (self.now, self.given) = (v?, 0),
                Some(Err(_)) => return Err(io::Error::other("an unpacking thread ended")),
                None => return self.plain.as_mut().map_or(Ok(0), |p| p.read(buf)),
            }
        }
        let n = buf.len().min(self.now.len() - self.given);
        buf[..n].copy_from_slice(&self.now[self.given..][..n]);
        self.given += n;
        Ok(n)
    }
}

/// No thread outlives it.
impl<R: Read> Drop for Threads2<R> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.jobs.drain(..).for_each(|j| drop(j.join()));
    }
}

// ---- writing ----

/// How a block is packed.
#[derive(Clone, Copy)]
pub struct Options {
    pub dict: u32,
    /// Weighs every way of coding, else takes what looks best at once.
    pub(crate) thorough: bool,
    /// Older places looked at.
    pub(crate) depth: u32,
    /// A match this long is taken without looking further.
    pub(crate) nice: usize,
}

impl Options {
    /// The presets 0 to 9 of xz.
    pub fn level(level: u8) -> Options {
        let (dict, thorough, depth, nice) = match level {
            0 => (18, false, 4, 128),
            1 => (20, false, 8, 128),
            2 => (21, false, 24, 273),
            3 => (22, false, 48, 273),
            4 => (22, true, 24, 16),
            5 => (23, true, 32, 32),
            6 => (23, true, 48, 64),
            7 => (24, true, 48, 64),
            8 => (25, true, 48, 64),
            _ => (26, true, 48, 64),
        };
        Options { dict: 1 << dict, thorough, depth, nice }
    }

    /// Bytes the tables take while a long block is packed.
    pub fn memory(&self) -> u64 {
        self.dict as u64 * if self.thorough { 8 } else { 4 } + (4 << self.hash_bits(usize::MAX)) + (2 << 20)
    }

    /// The dictionary's size as LZMA2 streams are told it.
    pub fn dict_code(&self) -> u8 {
        (0..40).find(|v| (2 | v & 1) << (v / 2 + 11) >= self.dict).unwrap_or(40) as u8
    }

    fn hash_bits(&self, len: usize) -> u32 {
        (len.min(self.dict as usize).max(2).ilog2() - 1).clamp(10, 23)
    }
}

const PROPS: Props = Props { lc: 3, lp: 0, pb: 2 };
const POS_MASK: usize = 3;

struct Coder {
    low: u64,
    range: u32,
    /// The last byte, as long as a carry may change it, and how many 0xff follow it.
    held: u8,
    more: usize,
    out: Vec<u8>,
}

impl Coder {
    fn new() -> Coder {
        Coder { low: 0, range: !0, held: 0, more: 0, out: Vec::with_capacity(1 << 16) }
    }

    fn shift(&mut self) {
        if self.low < 0xff00_0000 || self.low >> 32 != 0 {
            let carry = (self.low >> 32) as u8;
            self.out.push(self.held.wrapping_add(carry));
            self.out.resize(self.out.len() + self.more, 0xffu8.wrapping_add(carry));
            self.more = 0;
            self.held = (self.low >> 24) as u8;
        } else {
            self.more += 1;
        }
        self.low = (self.low & 0xff_ffff) << 8;
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16, b: usize) {
        let bound = (self.range >> 11) * *p as u32;
        if b == 0 {
            self.range = bound;
            *p += (2048 - *p) >> 5;
        } else {
            self.low += bound as u64;
            self.range -= bound;
            *p -= *p >> 5;
        }
        if self.range < 1 << 24 {
            self.range <<= 8;
            self.shift();
        }
    }

    fn tree<const N: usize>(&mut self, p: &mut [u16; N], v: usize) {
        let mut m = 1;
        for i in (0..N.ilog2()).rev() {
            let b = v >> i & 1;
            self.bit(&mut p[m], b);
            m = m << 1 | b;
        }
    }

    fn tree_back(&mut self, p: &mut [u16], n: u32, v: u32) {
        let mut m = 1;
        for i in 0..n {
            let b = (v >> i & 1) as usize;
            self.bit(&mut p[m], b);
            m = m << 1 | b;
        }
    }

    fn direct(&mut self, n: u32, v: u32) {
        for i in (0..n).rev() {
            self.range >>= 1;
            self.low += (self.range & (v >> i & 1).wrapping_neg()) as u64;
            if self.range < 1 << 24 {
                self.range <<= 8;
                self.shift();
            }
        }
    }

    fn len(&mut self, l: &mut Lens, pos: usize, len: usize) {
        let v = len - MIN;
        self.bit(&mut l.long, (v >= 8) as usize);
        if v < 8 {
            return self.tree(&mut l.low[pos], v);
        }
        self.bit(&mut l.longer, (v >= 16) as usize);
        if v < 16 { self.tree(&mut l.mid[pos], v - 8) } else { self.tree(&mut l.high, v - 16) }
    }

    fn size(&self) -> usize {
        self.out.len() + self.more + 5
    }
}

/// The cost of a bit, in 16ths, from the chance (in 16ths of 2048) that it is as it is.
const PRICES: [u8; 128] = {
    let mut t = [0u8; 128];
    let mut i = 0;
    while i < 128 {
        let mut w = (i as u32 * 2 + 1) << 3;
        let mut bits = 0;
        let mut k = 0;
        while k < 4 {
            w *= w;
            bits <<= 1;
            while w >= 1 << 16 {
                w >>= 1;
                bits += 1;
            }
            k += 1;
        }
        t[i] = ((11 << 4) - 15 - bits) as u8;
        i += 1;
    }
    t
};

#[inline(always)]
fn price(p: u16, b: usize) -> u32 {
    PRICES[((p as usize ^ (0usize.wrapping_sub(b) & 2047)) >> 4) & 127] as u32
}

fn tree_price<const N: usize>(p: &[u16; N], v: usize) -> u32 {
    let mut m = v + N;
    let mut sum = 0;
    while m > 1 {
        sum += price(p[m >> 1], m & 1);
        m >>= 1;
    }
    sum
}

fn back_price(p: &[u16], n: u32, v: u32) -> u32 {
    let (mut m, mut sum) = (1, 0);
    for i in 0..n {
        let b = (v >> i & 1) as usize;
        sum += price(p[m], b);
        m = m << 1 | b;
    }
    sum
}

fn slot_of(dist: u32) -> u32 {
    if dist < 4 {
        return dist;
    }
    let top = dist.ilog2();
    top * 2 + (dist >> (top - 1) & 1)
}

/// Costs worked out ahead; the model moves on, so they are renewed now and then.
struct Costs {
    lens: [[u32; MAX + 1]; 4],
    rep_lens: [[u32; MAX + 1]; 4],
    slot: [[u32; 64]; 4],
    near: [[u32; 128]; 4],
    align: [u32; 16],
}

impl Costs {
    fn new() -> Box<Costs> {
        Box::new(Costs { lens: [[0; MAX + 1]; 4], rep_lens: [[0; MAX + 1]; 4], slot: [[0; 64]; 4], near: [[0; 128]; 4], align: [0; 16] })
    }

    fn renew(&mut self, m: &Model) {
        for (to, l) in [(&mut self.lens, &m.lens), (&mut self.rep_lens, &m.rep_lens)] {
            for (pos, to) in to.iter_mut().enumerate() {
                let (short, long) = (price(l.long, 0), price(l.long, 1));
                for v in 0..8 {
                    to[MIN + v] = short + tree_price(&l.low[pos], v);
                    to[MIN + 8 + v] = long + price(l.longer, 0) + tree_price(&l.mid[pos], v);
                }
                for v in 0..256 {
                    to[MIN + 16 + v] = long + price(l.longer, 1) + tree_price(&l.high, v);
                }
            }
        }
        for (v, to) in self.align.iter_mut().enumerate() {
            *to = back_price(&m.align, 4, v as u32);
        }
        let mut low = [0; 128];
        for (d, low) in low.iter_mut().enumerate().skip(4) {
            let slot = slot_of(d as u32);
            let n = slot / 2 - 1;
            *low = back_price(&m.low[slot as usize - 4], n, d as u32 & ((1 << n) - 1));
        }
        for i in 0..4 {
            for (s, to) in self.slot[i].iter_mut().enumerate() {
                let direct = if s >= ALIGNED as usize { (s as u32 / 2 - 5) << 4 } else { 0 };
                *to = tree_price(&m.slot[i], s) + direct;
            }
            for (d, low) in low.iter().enumerate() {
                self.near[i][d] = self.slot[i][slot_of(d as u32) as usize] + low;
            }
        }
    }

    #[inline(always)]
    fn dist(&self, dist: u32, len: usize) -> u32 {
        let i = (len - MIN).min(3);
        if dist < 128 { self.near[i][dist as usize] } else { self.slot[i][slot_of(dist) as usize] + self.align[dist as usize & 15] }
    }
}

/// Finds earlier places that go on like the current one. Places are kept one up, 0 is none.
pub(crate) struct Finder<'a> {
    d: &'a [u8],
    pub(crate) at: usize,
    two: Vec<u32>,
    three: Vec<u32>,
    four: Vec<u32>,
    bits: u32,
    /// Per place in the dictionary: the one before with the same hash, or two branches of a
    /// tree sorted by what follows.
    links: Vec<u32>,
    mask: usize,
    tree: bool,
    depth: u32,
    nice: usize,
}

const MIX: u32 = 0x9e37_79b1;

impl Finder<'_> {
    pub(crate) fn new<'a>(d: &'a [u8], o: &Options) -> Finder<'a> {
        let size = d.len().clamp(1, o.dict as usize).next_power_of_two();
        let bits = o.hash_bits(d.len());
        let tree = o.thorough;
        Finder { d, at: 0, two: vec![0; 1 << 10], three: vec![0; 1 << 16], four: vec![0; 1 << bits], bits, links: vec![0; size << tree as u32], mask: size - 1, tree, depth: o.depth, nice: o.nice }
    }

    /// Goes past the current place. With `found`: gives the length and distance (0 is the
    /// byte before) of matches there, each longer than the one before.
    #[inline(always)]
    pub(crate) fn step(&mut self, mut found: Option<&mut Vec<(u32, u32)>>) {
        let (d, at) = (self.d, self.at);
        self.at += 1;
        if let Some(f) = &mut found {
            f.clear();
        }
        let most = (d.len() - at).min(MAX);
        if most < 4 {
            return;
        }
        let limit = most.min(self.nice);
        let v = u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]]);
        let here = at as u32 + 1;
        let two = std::mem::replace(&mut self.two[((v << 16).wrapping_mul(MIX) >> 22) as usize], here);
        let three = std::mem::replace(&mut self.three[((v << 8).wrapping_mul(MIX) >> 16) as usize], here);
        let four = std::mem::replace(&mut self.four[(v.wrapping_mul(MIX) >> (32 - self.bits)) as usize], here);
        let mut best = 1;
        if let Some(f) = &mut found {
            for (p, least) in [(two, 2), (three, 3)] {
                let p = p as usize;
                if p > 0 && at + 1 - p <= self.mask && best < least && d[p - 1..][..least] == d[at..][..least] {
                    best = common(&d[p - 1..], &d[at..], limit);
                    f.push((best as u32, (at - p) as u32));
                }
            }
        }
        if self.tree { self.in_tree(at, four as usize, best, limit, &mut found) } else { self.in_chain(at, four as usize, best, limit, &mut found) }
        if let Some((len, dist)) = found.and_then(|f| f.last_mut()) {
            if *len as usize == limit {
                *len = common(&d[at - *dist as usize - 1..], &d[at..], most) as u32;
            }
        }
    }

    #[inline(always)]
    fn in_chain(&mut self, at: usize, mut p: usize, mut best: usize, limit: usize, found: &mut Option<&mut Vec<(u32, u32)>>) {
        self.links[at & self.mask] = p as u32;
        let Some(f) = found else { return };
        if best >= limit {
            return;
        }
        for _ in 0..self.depth {
            if p == 0 || at + 1 - p > self.mask {
                return;
            }
            if self.d[p - 1 + best] == self.d[at + best] {
                let n = common(&self.d[p - 1..], &self.d[at..], limit);
                if n > best {
                    best = n;
                    f.push((n as u32, (at - p) as u32));
                    if n == limit {
                        return;
                    }
                }
            }
            p = self.links[(p - 1) & self.mask] as usize;
        }
    }

    #[inline(always)]
    fn in_tree(&mut self, at: usize, mut p: usize, mut best: usize, limit: usize, found: &mut Option<&mut Vec<(u32, u32)>>) {
        let d = self.d;
        // Where the next smaller and the next larger one have to be noted.
        let (mut less, mut more) = ((at & self.mask) * 2, (at & self.mask) * 2 + 1);
        let (mut less_len, mut more_len) = (0, 0);
        for _ in 0..self.depth {
            if p == 0 || at + 1 - p > self.mask {
                break;
            }
            let pair = ((p - 1) & self.mask) * 2;
            let mut n = less_len.min(more_len);
            if d[p - 1 + n] == d[at + n] {
                n += common(&d[p - 1 + n..], &d[at + n..], limit - n);
                if n > best {
                    best = n;
                    if let Some(f) = found {
                        f.push((n as u32, (at - p) as u32));
                    }
                }
                if n == limit {
                    self.links[less] = self.links[pair];
                    self.links[more] = self.links[pair + 1];
                    return;
                }
            }
            if d[p - 1 + n] < d[at + n] {
                self.links[less] = p as u32;
                less = pair + 1;
                p = self.links[less] as usize;
                less_len = n;
            } else {
                self.links[more] = p as u32;
                more = pair;
                p = self.links[more] as usize;
                more_len = n;
            }
        }
        self.links[less] = 0;
        self.links[more] = 0;
    }
}

/// How many of the first `max` bytes are the same.
#[inline(always)]
pub(crate) fn common(a: &[u8], b: &[u8], max: usize) -> usize {
    let (a, b) = (&a[..max], &b[..max]);
    let mut n = 0;
    for (x, y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        let diff = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if diff != 0 {
            return n + (diff.trailing_zeros() / 8) as usize;
        }
        n += 8;
    }
    n + a[n..].iter().zip(&b[n..]).take_while(|(x, y)| x == y).count()
}

/// `Op::back` of a literal; else 0 to 3 is a repeated distance, and 4 up a new one.
const LIT: u32 = !0;

/// One symbol. Length 1 with a repeated distance is a single byte like the last match.
#[derive(Clone, Copy)]
struct Op {
    back: u32,
    len: u32,
}

/// The cheapest way to a place, and what is known once it is reached.
#[derive(Clone, Copy)]
struct Node {
    cost: u32,
    from: u32,
    op: Op,
    /// After `op` a literal and this many bytes with the last distance; 0: neither.
    tail: u32,
    state: usize,
    reps: [u32; 4],
}

const FAR: Node = Node { cost: u32::MAX, from: 0, op: Op { back: LIT, len: 1 }, tail: 0, state: 0, reps: [0; 4] };
/// Places weighed at once.
const PLAN: usize = 4096;

fn after(state: usize, reps: &mut [u32; 4], op: Op) -> usize {
    match (op.back, op.len) {
        (LIT, _) => after_literal(state),
        (0, 1) => after_short_rep(state),
        (i @ 0..4, _) => {
            reps[..=i as usize].rotate_right(1);
            after_rep(state)
        }
        (b, _) => {
            *reps = [b - 4, reps[0], reps[1], reps[2]];
            after_match(state)
        }
    }
}

struct Packer<'a> {
    d: &'a [u8],
    at: usize,
    finder: Finder<'a>,
    /// Of the place before `finder.at`.
    found: Vec<(u32, u32)>,
    model: Box<Model>,
    costs: Box<Costs>,
    /// Matches coded since the costs were worked out.
    old: u32,
    state: usize,
    reps: [u32; 4],
    nodes: Vec<Node>,
    ops: Vec<Op>,
}

impl Packer<'_> {
    /// Bytes from `at` on that are the same with the distance `rep`.
    #[inline(always)]
    fn same(&self, at: usize, rep: u32, max: usize) -> usize {
        match at.checked_sub(rep as usize + 1) {
            Some(p) if max > 0 => common(&self.d[p..], &self.d[at..], max),
            _ => 0,
        }
    }

    /// Has the matches at `at` in `found`.
    fn look(&mut self, at: usize) {
        while self.finder.at < at {
            self.finder.step(None);
        }
        if self.finder.at == at {
            self.finder.step(Some(&mut self.found));
        }
    }

    fn literal_cost(&self, at: usize, state: usize, rep: u32) -> u32 {
        let before = if at > 0 { self.d[at - 1] } else { 0 };
        let p = &self.model.literal[PROPS.literal(at, before)];
        let v = self.d[at] as usize | 0x100;
        let mut sum = 0;
        if state < 7 {
            for i in (0..8).rev() {
                sum += price(p[v >> (i + 1)], v >> i & 1);
            }
            return sum;
        }
        let mut like = self.d[at - rep as usize - 1] as usize;
        let mut same = 0x100;
        for i in (0..8).rev() {
            like <<= 1;
            let b = v >> i & 1;
            sum += price(p[same + (like & same) + (v >> (i + 1))], b);
            same &= !(like ^ b.wrapping_neg());
        }
        sum
    }

    /// Of a repeated distance without its length.
    fn rep_cost(&self, i: usize, state: usize, pos: usize) -> u32 {
        let m = &self.model;
        price(m.is_match[state][pos], 1)
            + price(m.is_rep[state], 1)
            + if i == 0 {
                price(m.is_rep0[state], 0) + price(m.rep0_long[state][pos], 1)
            } else {
                price(m.is_rep0[state], 1) + if i == 1 { price(m.is_rep1[state], 0) } else { price(m.is_rep1[state], 1) + price(m.is_rep2[state], i - 2) }
            }
    }

    #[inline(always)]
    fn set(&mut self, to: usize, cost: u32, from: usize, op: Op, tail: usize) {
        while self.nodes.len() <= to {
            self.nodes.push(FAR);
        }
        let n = &mut self.nodes[to];
        if cost < n.cost {
            (n.cost, n.from, n.op, n.tail) = (cost, from as u32, op, tail as u32);
        }
    }

    /// Tries a literal at `at`, then the distance `rep` again; `cost` is that of all before.
    fn try_tail(&mut self, at: usize, rep: u32, state: usize, cost: u32, most: usize, node: (usize, Op)) {
        if most < 3 {
            return;
        }
        let n = self.same(at + 1, rep, (most - 1).min(self.finder.nice));
        if n < 2 {
            return;
        }
        let (from, op) = node;
        let cost = cost + price(self.model.is_match[state][at & POS_MASK], 0) + self.literal_cost(at, state, rep);
        let (s, pos) = (after_literal(state), (at + 1) & POS_MASK);
        let cost = cost + self.rep_cost(0, s, pos) + self.costs.rep_lens[pos][n];
        let before = if op.back == LIT { 0 } else { op.len as usize };
        self.set(from + before + 1 + n, cost, from, op, n);
    }

    /// Weighs everything that can be coded at node `cur`.
    fn weigh(&mut self, cur: usize) {
        let at = self.at + cur;
        let Node { cost, state, reps, .. } = self.nodes[cur];
        let pos = at & POS_MASK;
        let most = (self.d.len() - at).min(PLAN - 1 - cur).min(MAX);
        if most == 0 {
            return;
        }
        let lit = cost + price(self.model.is_match[state][pos], 0) + self.literal_cost(at, state, reps[0]);
        self.set(cur + 1, lit, cur, Op { back: LIT, len: 1 }, 0);
        let same = self.same(at, reps[0], 1) == 1;
        if same {
            let m = &self.model;
            let short = cost + price(m.is_match[state][pos], 1) + price(m.is_rep[state], 1) + price(m.is_rep0[state], 0) + price(m.rep0_long[state][pos], 0);
            self.set(cur + 1, short, cur, Op { back: 0, len: 1 }, 0);
        } else {
            self.try_tail(at, reps[0], state, cost, most, (cur, Op { back: LIT, len: 1 }));
        }
        let mut least = MIN;
        for (i, rep) in reps.into_iter().enumerate() {
            let len = self.same(at, rep, most);
            if len < MIN {
                continue;
            }
            let base = cost + self.rep_cost(i, state, pos);
            for l in (MIN..=len).rev() {
                self.set(cur + l, base + self.costs.rep_lens[pos][l], cur, Op { back: i as u32, len: l as u32 }, 0);
            }
            if i == 0 {
                least = len + 1;
            }
            let sum = base + self.costs.rep_lens[pos][len];
            self.try_tail(at + len, rep, after_rep(state), sum, most - len, (cur, Op { back: i as u32, len: len as u32 }));
        }
        let base = cost + price(self.model.is_match[state][pos], 1) + price(self.model.is_rep[state], 0);
        let mut l = least;
        for k in 0..self.found.len() {
            let (len, dist) = self.found[k];
            let len = (len as usize).min(most);
            while l <= len {
                self.set(cur + l, base + self.costs.lens[pos][l] + self.costs.dist(dist, l), cur, Op { back: dist + 4, len: l as u32 }, 0);
                l += 1;
            }
            if len >= least {
                let sum = base + self.costs.lens[pos][len] + self.costs.dist(dist, len);
                self.try_tail(at + len, dist, after_match(state), sum, most - len, (cur, Op { back: dist + 4, len: len as u32 }));
            }
        }
    }

    /// What has to be taken at once at `at`: something so long that weighing does not pay.
    fn long(&self, at: usize, reps: &[u32; 4]) -> Option<Op> {
        let most = (self.d.len() - at).min(MAX);
        let (i, len) = (0..4).map(|i| (i, self.same(at, reps[i], most))).max_by_key(|r| (r.1, 3 - r.0))?;
        if len >= self.finder.nice {
            return Some(Op { back: i as u32, len: len as u32 });
        }
        self.found.last().filter(|m| m.0 as usize >= self.finder.nice).map(|m| Op { back: m.1 + 4, len: m.0 })
    }

    /// Fills `ops` with the next symbols, the last one first.
    fn plan(&mut self) {
        self.ops.clear();
        self.look(self.at);
        if let Some(op) = self.long(self.at, &self.reps) {
            return self.ops.push(op);
        }
        if self.old >= 64 {
            self.costs.renew(&self.model);
            self.old = 0;
        }
        self.nodes.clear();
        self.nodes.push(Node { cost: 0, state: self.state, reps: self.reps, ..FAR });
        self.weigh(0);
        let mut cur = 1;
        while cur + 1 < self.nodes.len() {
            let n = self.nodes[cur];
            let mut reps = self.nodes[n.from as usize].reps;
            let mut state = after(self.nodes[n.from as usize].state, &mut reps, n.op);
            if n.tail > 0 {
                if n.op.back != LIT {
                    state = after_literal(state);
                }
                state = after_rep(state);
            }
            (self.nodes[cur].state, self.nodes[cur].reps) = (state, reps);
            self.look(self.at + cur);
            if self.found.last().is_some_and(|m| m.0 as usize >= self.finder.nice) {
                break;
            }
            self.weigh(cur);
            cur += 1;
        }
        while cur > 0 {
            let n = self.nodes[cur];
            if n.tail > 0 {
                self.ops.push(Op { back: 0, len: n.tail });
                if n.op.back != LIT {
                    self.ops.push(Op { back: LIT, len: 1 });
                }
            }
            self.ops.push(n.op);
            cur = n.from as usize;
        }
    }

    /// `plan` for the fast levels: one symbol.
    fn pick(&mut self) {
        self.ops.clear();
        let at = self.at;
        self.look(at);
        let most = (self.d.len() - at).min(MAX);
        let lit = Op { back: LIT, len: 1 };
        if let Some(op) = self.long(at, &self.reps) {
            return self.ops.push(op);
        }
        let reps = self.reps;
        let (rep, rep_len) = (0..4).map(|i| (i, self.same(at, reps[i], most))).max_by_key(|r| (r.1, 3 - r.0)).unwrap_or((0, 0));
        // Whether the first distance is so much smaller that it is worth a byte.
        let nearer = |a: u32, b: u32| a < b >> 7;
        let f = &self.found;
        let (mut len, mut dist) = f.last().map_or((0, 0), |m| (m.0 as usize, m.1));
        for m in f.iter().rev().skip(1) {
            if len != m.0 as usize + 1 || !nearer(m.1, dist) {
                break;
            }
            (len, dist) = (m.0 as usize, m.1);
        }
        if len == 2 && dist >= 0x80 {
            len = 1;
        }
        if rep_len >= 2 && (rep_len + 1 >= len || rep_len + 2 >= len && dist > 1 << 9 || rep_len + 3 >= len && dist > 1 << 15) {
            return self.ops.push(Op { back: rep as u32, len: rep_len as u32 });
        }
        if len < 2 || most <= 2 {
            return self.ops.push(lit);
        }
        self.look(at + 1);
        if let Some(&(n, d)) = self.found.last() {
            let n = n as usize;
            if n >= 2 && (n >= len && d < dist || n == len + 1 && !nearer(dist, d) || n > len + 1 || n + 1 >= len && len >= 3 && nearer(d, dist)) {
                return self.ops.push(lit);
            }
        }
        let limit = (len - 1).max(2);
        if reps.iter().any(|r| self.same(at + 1, *r, limit.min(most - 1)) == limit) {
            return self.ops.push(lit);
        }
        self.ops.push(Op { back: dist + 4, len: len as u32 });
    }

    fn code(&mut self, c: &mut Coder, op: Op) {
        let m = &mut *self.model;
        let (at, s) = (self.at, self.state);
        let pos = at & POS_MASK;
        self.at += op.len as usize;
        c.bit(&mut m.is_match[s][pos], (op.back != LIT) as usize);
        if op.back == LIT {
            let before = if at > 0 { self.d[at - 1] } else { 0 };
            let p = &mut m.literal[PROPS.literal(at, before)];
            let v = self.d[at] as usize | 0x100;
            let mut same = 0x100;
            let mut like = if s >= 7 { self.d[at - self.reps[0] as usize - 1] as usize } else { 0 };
            for i in (0..8).rev() {
                let b = v >> i & 1;
                if s >= 7 {
                    like <<= 1;
                    c.bit(&mut p[same + (like & same) + (v >> (i + 1))], b);
                    same &= !(like ^ b.wrapping_neg());
                } else {
                    c.bit(&mut p[v >> (i + 1)], b);
                }
            }
        } else if op.back < 4 {
            let i = op.back as usize;
            c.bit(&mut m.is_rep[s], 1);
            c.bit(&mut m.is_rep0[s], (i > 0) as usize);
            if i == 0 {
                c.bit(&mut m.rep0_long[s][pos], (op.len > 1) as usize);
            } else {
                c.bit(&mut m.is_rep1[s], (i > 1) as usize);
                if i > 1 {
                    c.bit(&mut m.is_rep2[s], i - 2);
                }
            }
            if op.len > 1 {
                c.len(&mut m.rep_lens, pos, op.len as usize);
            }
            self.old += 1;
        } else {
            let (dist, len) = (op.back - 4, op.len as usize);
            c.bit(&mut m.is_rep[s], 0);
            c.len(&mut m.lens, pos, len);
            let slot = slot_of(dist);
            c.tree(&mut m.slot[(len - MIN).min(3)], slot as usize);
            if slot >= 4 {
                let n = slot / 2 - 1;
                let low = dist & ((1 << n) - 1);
                if slot < ALIGNED {
                    c.tree_back(&mut m.low[slot as usize - 4], n, low);
                } else {
                    c.direct(n - 4, low >> 4);
                    c.tree_back(&mut m.align, 4, low & 15);
                }
            }
            self.old += 1;
        }
        self.state = after(s, &mut self.reps, op);
    }
}

/// The byte an LZMA2 stream ends with, after its last block.
pub const END: u8 = 0;

/// Packs a block as LZMA2, without the end mark; blocks can follow one another. `tell` gets
/// the bytes packed since the last call, and stops it with false.
pub fn pack2(d: &[u8], o: &Options, tell: &mut dyn FnMut(usize) -> bool) -> io::Result<Vec<u8>> {
    let mut p = Packer {
        d,
        at: 0,
        finder: Finder::new(d, o),
        found: Vec::new(),
        model: Model::new(PROPS),
        costs: Costs::new(),
        old: 64,
        state: 0,
        reps: [0; 4],
        nodes: Vec::new(),
        ops: Vec::new(),
    };
    let mut out = Vec::with_capacity(d.len() / 2);
    // What the next coded chunk has to renew; 3: the dictionary, properties and model.
    let mut renew = 3;
    while p.at < d.len() {
        let from = p.at;
        let mut c = Coder::new();
        // A plan may end far on, and takes little more than its bytes at worst.
        while p.at < d.len() && p.at - from < (2 << 20) - PLAN - MAX && c.size() < (64 << 10) - 6000 {
            if o.thorough { p.plan() } else { p.pick() }
            while let Some(op) = p.ops.pop() {
                p.code(&mut c, op);
            }
        }
        (0..5).for_each(|_| c.shift());
        let raw = &d[from..p.at];
        if c.out.len() < raw.len() {
            let (n, z) = (raw.len() - 1, c.out.len() - 1);
            out.extend([0x80 | renew << 5 | (n >> 16) as u8, (n >> 8) as u8, n as u8, (z >> 8) as u8, z as u8]);
            if renew >= 2 {
                out.push(((PROPS.pb * 5 + PROPS.lp) * 9 + PROPS.lc) as u8);
            }
            out.extend(c.out);
            renew = 0;
        } else {
            for part in raw.chunks(1 << 16) {
                let n = part.len() - 1;
                out.extend([if renew == 3 { 1 } else { 2 }, (n >> 8) as u8, n as u8]);
                out.extend(part);
                renew = if renew == 3 { 2 } else { renew.max(1) };
            }
            p.model = Model::new(PROPS);
            p.costs.renew(&p.model);
            (p.state, p.reps) = (0, [0; 4]);
        }
        if !tell(raw.len()) {
            return Err(io::Error::other("stopped"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unpack2(z: &[u8], dict: u32) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        Reader2::new(z, dict).read_to_end(&mut v).map(|_| v)
    }

    #[test]
    fn round_trip_at_every_level() {
        let mut seed = 3u32;
        let mut rnd = move |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) % n
        };
        for n in [0usize, 1, 2, 3, 4, 5, 300, 5000, 150_000] {
            for kind in 0..5 {
                let d: Vec<u8> = (0..n).map(|i| match kind {
                    0 => 7,
                    1 => rnd(256) as u8,
                    2 => (i % 300 / 7) as u8,
                    3 => rnd(1 << 20).trailing_zeros() as u8,
                    _ => if i % 4 == 3 { rnd(5) as u8 } else { (i >> 6) as u8 },
                }).collect();
                for level in 0..=9 {
                    let mut o = Options::level(level);
                    if n > 100_000 {
                        o.dict = 1 << 14;
                    }
                    let mut told = 0;
                    let mut z = pack2(&d, &o, &mut |n| { told += n; true }).unwrap();
                    assert_eq!(told, n);
                    assert!(z.len() <= n + n / 10_000 * 3 + 6, "{n} {kind} {level}: {}", z.len());
                    z.push(END);
                    assert!(unpack2(&z, o.dict).unwrap() == d, "{n} {kind} {level}");
                }
            }
        }
        assert!(pack2(&[1; 10], &Options::level(6), &mut |_| false).is_err());
    }

    #[test]
    fn parts_on_threads() {
        let d: Vec<u8> = (0..700_000u32).map(|i| (i.wrapping_mul(i) / 900 % 251) as u8).collect();
        let mut o = Options::level(1);
        o.dict = 1 << 16;
        let mut z: Vec<u8> = d.chunks(90_000).flat_map(|c| pack2(c, &o, &mut |_| true).unwrap()).collect();
        z.push(END);
        z.extend(b"behind");
        let read = |z: &[u8], threads, memory| {
            let mut v = Vec::new();
            Threads2::new(z, o.dict, threads, memory).read_to_end(&mut v).map(|_| v)
        };
        // Roomy, two parts at a time, and none that fits.
        for memory in [1 << 30, 900_000, 1000] {
            for threads in [1, 3, 20] {
                assert!(read(&z, threads, memory).unwrap() == d, "{threads} {memory}");
            }
            assert!(read(&z[..z.len() - 7], 3, memory).is_err());
            assert!(read(&z[..z.len() / 2], 3, memory).is_err());
        }
        assert_eq!(read(&[END], 3, 1 << 20).unwrap(), b"");
        let mut one = pack2(&d, &o, &mut |_| true).unwrap();
        one.push(END);
        assert!(read(&one, 3, 1 << 30).unwrap() == d);
        // Left in the middle.
        Threads2::new(&z[..], o.dict, 4, 1 << 30).read_exact(&mut [0; 10]).unwrap();
    }

    #[test]
    fn damage_does_not_panic() {
        let d: Vec<u8> = (0..4000u32).map(|i| (i * i / 90) as u8).collect();
        let mut z = pack2(&d, &Options::level(6), &mut |_| true).unwrap();
        // As LZMA without a header: behind the chunk's.
        let raw = z[6..].to_vec();
        z.push(END);
        let mut seed = 9u32;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize % n
        };
        let one = |b: &[u8], size| {
            let mut v = Vec::new();
            Reader::new(b, 93, 1 << 16, size).unwrap().take(1 << 20).read_to_end(&mut v).map(|_| v)
        };
        assert!(one(&raw, Some(4000)).unwrap() == d);
        assert!(one(&raw, Some(9000)).is_err());
        assert!(Reader::new(&raw[..], 225, 4096, None).is_err());
        for _ in 0..3000 {
            let (mut a, mut b) = (z.clone(), raw.clone());
            let at = rnd(a.len());
            a[at] = rnd(256) as u8;
            let at = rnd(b.len());
            b[at] = rnd(256) as u8;
            let _ = unpack2(&a, 4096);
            let _ = one(&b, [None, Some(5000)][rnd(2)]);
        }
        (0..z.len()).for_each(|n| assert!(unpack2(&z[..n], 1 << 16).is_err()));
    }
}
