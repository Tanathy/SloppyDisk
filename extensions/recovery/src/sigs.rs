//! File signatures for carving, built in from `sigs.bin`: where a file starts
//! (magic bytes), how its length is found, what else its header must hold, and
//! which extension its contents tell. All of it is data: byte tests, integer
//! fields and arithmetic on them, frame chains; only walks over a structure of
//! any depth (MP4 boxes, PE sections, EBML) are code, named by the data.

use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Image,
    Raw,
    Video,
    Audio,
    Document,
    Archive,
    Design,
    Other,
}

impl Group {
    pub const ALL: [Group; 8] = [Group::Image, Group::Raw, Group::Video, Group::Audio, Group::Document, Group::Archive, Group::Design, Group::Other];

    pub fn key(self) -> &'static str {
        match self {
            Group::Image => "rec_g_image",
            Group::Raw => "rec_g_raw",
            Group::Video => "rec_g_video",
            Group::Audio => "rec_g_audio",
            Group::Document => "rec_g_document",
            Group::Archive => "rec_g_archive",
            Group::Design => "rec_g_design",
            Group::Other => "rec_g_other",
        }
    }
}

/// A number from a header. Offsets count from the header's start, or inside a
/// frame chain from the frame's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expr {
    Num(u64),
    /// An integer of `width` bytes (1, 2, 4, 8) at `off`.
    Field { off: usize, width: u8, big: bool },
    /// `width` bits from bit `off`, the first byte's highest bit first.
    Bits { off: usize, width: u8 },
    Sum(Vec<Expr>),
    Prod(Vec<Expr>),
    Div(Box<Expr>, Box<Expr>),
    Shl(Box<Expr>, Box<Expr>),
    Shr(Box<Expr>, Box<Expr>),
    /// The value, or `to` when it is `from` (SQLite's page size 1 means 65536).
    Map(Box<Expr>, u64, u64),
    /// The value as an index into a table.
    Table(Box<Expr>, Vec<u64>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cond {
    /// These bytes where the expression points.
    At(Expr, Vec<u8>),
    /// These bytes anywhere in the header read.
    Has(Vec<u8>),
    /// min ≤ value ≤ max.
    In(Expr, u64, u64),
    /// One value below the other.
    Lt(Expr, Expr),
    /// The bytes at `off`, `off + stride`, ... `count` times.
    Every { off: usize, stride: usize, count: usize, bytes: Vec<u8> },
    /// `len` bytes at `off`, each one of `set`.
    Class { off: usize, len: usize, set: Vec<u8> },
    Any(Vec<Cond>),
    /// `count` frames in a row, each passing `frame` and as long as `len` says
    /// (at least `min`), the next one where it ends.
    Chain { count: usize, min: u64, frame: Vec<Cond>, len: Expr },
}

/// All of these.
pub type Test = Vec<Cond>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule {
    /// Ends after `pat` (plus `extra` bytes), searched up to `max`; with `tail`,
    /// plus the little-endian integer (offset from that end, width) there.
    Footer { pat: Vec<u8>, extra: u64, max: u64, tail: Option<(i64, u8)> },
    /// The length from the header.
    Size(Expr),
    /// A walk over the file's structure, written in code: "mp4", "pe", "ebml", "unityfs", "mp3", "ogg", "flac".
    Walk(String),
    /// No length in the file: this many bytes are saved.
    Cap(u64),
}

#[derive(Debug, PartialEq)]
pub struct Sig {
    pub ext: &'static str,
    pub group: Group,
    pub magic: &'static [u8],
    /// Offset of `magic` in the file.
    pub at: usize,
    pub rule: Rule,
    /// What a header must also pass: common byte pairs ("BM", "MZ", "RIFF") are no find alone.
    pub need: Test,
    /// The first extension whose test passes names the find, in its own group;
    /// else `ext`.
    pub refine: Vec<(&'static str, Group, Test)>,
}

static SIGS: OnceLock<Vec<Sig>> = OnceLock::new();

/// The signatures, built into the library from `sigs.bin`: nothing to find at run time.
pub fn sigs() -> &'static [Sig] {
    SIGS.get_or_init(|| decode(include_bytes!("sigs.bin")).unwrap_or_default())
}

/// Where the tests read and write the data file.
#[cfg(test)]
fn path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join("sigs.bin")
}

/// The value of `e` on header `h`, offsets from `base`; None past the header or on a bad value.
pub fn eval(e: &Expr, h: &[u8], base: usize) -> Option<u64> {
    let ev = |x: &Expr| eval(x, h, base);
    Some(match e {
        Expr::Num(n) => *n,
        Expr::Field { off, width, big } => {
            let b = h.get(base + off..base + off + *width as usize)?;
            let mut v = [0u8; 8];
            if *big {
                v[8 - b.len()..].copy_from_slice(b);
                u64::from_be_bytes(v)
            } else {
                v[..b.len()].copy_from_slice(b);
                u64::from_le_bytes(v)
            }
        }
        Expr::Bits { off, width } => {
            let (first, last) = (base + off / 8, base + (off + *width as usize - 1) / 8);
            let mut v = 0u64;
            for &b in h.get(first..=last)? {
                v = v << 8 | b as u64;
            }
            let spare = (last - first + 1) * 8 - off % 8 - *width as usize;
            (v >> spare) & ((1u64 << width) - 1)
        }
        Expr::Sum(v) => v.iter().try_fold(0u64, |a, x| a.checked_add(ev(x)?))?,
        Expr::Prod(v) => v.iter().try_fold(1u64, |a, x| a.checked_mul(ev(x)?))?,
        Expr::Div(a, b) => ev(a)?.checked_div(ev(b)?)?,
        Expr::Shl(a, b) => ev(a)?.checked_shl(u32::try_from(ev(b)?).ok()?)?,
        Expr::Shr(a, b) => ev(a)?.checked_shr(u32::try_from(ev(b)?).ok()?)?,
        Expr::Map(a, from, to) => Some(ev(a)?).map(|v| if v == *from { *to } else { v })?,
        Expr::Table(a, t) => *t.get(usize::try_from(ev(a)?).ok()?)?,
    })
}

fn holds(c: &Cond, h: &[u8], base: usize) -> bool {
    match c {
        Cond::At(o, t) => eval(o, h, base).and_then(|o| usize::try_from(o).ok()).is_some_and(|o| h.get(base + o..base + o + t.len()) == Some(t.as_slice())),
        Cond::Has(t) => !t.is_empty() && h.windows(t.len()).any(|w| w == t.as_slice()),
        Cond::In(e, min, max) => eval(e, h, base).is_some_and(|v| (*min..=*max).contains(&v)),
        Cond::Lt(a, b) => matches!((eval(a, h, base), eval(b, h, base)), (Some(a), Some(b)) if a < b),
        Cond::Every { off, stride, count, bytes } => (0..*count).all(|k| h.get(base + off + k * stride..base + off + k * stride + bytes.len()) == Some(bytes.as_slice())),
        Cond::Class { off, len, set } => h.get(base + off..base + off + len).is_some_and(|b| b.iter().all(|c| set.contains(c))),
        Cond::Any(v) => v.iter().any(|c| holds(c, h, base)),
        Cond::Chain { count, min, frame, len } => {
            let mut at = base;
            for _ in 0..*count {
                if !frame.iter().all(|c| holds(c, h, at)) {
                    return false;
                }
                match eval(len, h, at) {
                    Some(l) if l >= *min => at += l as usize,
                    _ => return false,
                }
            }
            true
        }
    }
}

/// A header that matched by its magic, checked further.
pub fn plausible(s: &Sig, h: &[u8]) -> bool {
    s.need.iter().all(|c| holds(c, h, 0))
}

/// The extension a find is saved with: containers say what they hold.
pub fn refine(s: &Sig, h: &[u8]) -> &'static str {
    s.refine.iter().find(|r| r.2.iter().all(|c| holds(c, h, 0))).map_or(s.ext, |r| r.0)
}

/// The group of a file by its extension (any case), as the signatures sort it;
/// an extension they do not know is Other.
pub fn group_of(ext: &str) -> Group {
    static BY_EXT: OnceLock<std::collections::HashMap<&'static str, Group>> = OnceLock::new();
    let m = BY_EXT.get_or_init(|| {
        let mut m = std::collections::HashMap::new();
        for s in sigs() {
            m.entry(s.ext).or_insert(s.group);
            for r in &s.refine {
                m.entry(r.0).or_insert(r.1);
            }
        }
        for (_, e, g) in crate::carve::GZ_KINDS {
            m.entry(e).or_insert(g);
        }
        m
    });
    m.get(ext.to_ascii_lowercase().as_str()).copied().unwrap_or(Group::Other)
}

// The file: "SRSIGS", a version, then the signatures; little-endian, each list and
// byte string after its length, each expression and condition after its kind.
const MAGIC: &[u8; 8] = b"SRSIGS\x00\x03";

fn leak(b: Vec<u8>) -> &'static [u8] {
    Box::leak(b.into_boxed_slice())
}

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

struct In<'a>(&'a [u8]);

impl In<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (a, b) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<usize> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize)
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()?;
        Some(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
    fn list<T>(&mut self, f: impl Fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        (0..self.u32()?).map(|_| f(self)).collect()
    }
    fn expr(&mut self) -> Option<Expr> {
        let b = |r: &mut Self| Some(Box::new(r.expr()?));
        Some(match self.u8()? {
            0 => Expr::Num(self.u64()?),
            1 => Expr::Field { off: self.u32()?, width: self.u8()?, big: self.u8()? != 0 },
            2 => Expr::Bits { off: self.u32()?, width: self.u8()? },
            3 => Expr::Sum(self.list(Self::expr)?),
            4 => Expr::Prod(self.list(Self::expr)?),
            5 => Expr::Div(b(self)?, b(self)?),
            6 => Expr::Shl(b(self)?, b(self)?),
            7 => Expr::Shr(b(self)?, b(self)?),
            8 => Expr::Map(b(self)?, self.u64()?, self.u64()?),
            9 => Expr::Table(b(self)?, self.list(Self::u64)?),
            _ => return None,
        })
    }
    fn cond(&mut self) -> Option<Cond> {
        Some(match self.u8()? {
            0 => Cond::At(self.expr()?, self.bytes()?),
            1 => Cond::Has(self.bytes()?),
            2 => Cond::In(self.expr()?, self.u64()?, self.u64()?),
            3 => Cond::Lt(self.expr()?, self.expr()?),
            4 => Cond::Every { off: self.u32()?, stride: self.u32()?, count: self.u32()?, bytes: self.bytes()? },
            5 => Cond::Class { off: self.u32()?, len: self.u32()?, set: self.bytes()? },
            6 => Cond::Any(self.list(Self::cond)?),
            7 => Cond::Chain { count: self.u32()?, min: self.u64()?, frame: self.list(Self::cond)?, len: self.expr()? },
            _ => return None,
        })
    }
}

pub fn decode(b: &[u8]) -> Option<Vec<Sig>> {
    let mut r = In(b);
    if r.take(8)? != MAGIC {
        return None;
    }
    r.list(|r| {
        let ext = leak_str(r.str()?);
        let group = *Group::ALL.get(r.u8()? as usize)?;
        let at = r.u32()?;
        let magic = leak(r.bytes()?);
        let rule = match r.u8()? {
            0 => {
                let (pat, extra, max) = (r.bytes()?, r.u64()?, r.u64()?);
                let tail = match r.u8()? {
                    0 => None,
                    _ => Some((r.u64()? as i64, r.u8()?)),
                };
                Rule::Footer { pat, extra, max, tail }
            }
            1 => Rule::Size(r.expr()?),
            2 => Rule::Walk(r.str()?),
            3 => Rule::Cap(r.u64()?),
            _ => return None,
        };
        let need = r.list(In::cond)?;
        let refine = r.list(|r| Some((leak_str(r.str()?), *Group::ALL.get(r.u8()? as usize)?, r.list(In::cond)?)))?;
        (!magic.is_empty()).then_some(Sig { ext, group, magic, at, rule, need, refine })
    })
}

#[cfg(test)]
#[derive(Default)]
struct Out(Vec<u8>);

#[cfg(test)]
impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: usize) {
        self.0.extend_from_slice(&(v as u32).to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len());
        self.0.extend_from_slice(b);
    }
    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Num(n) => {
                self.u8(0);
                self.u64(*n);
            }
            Expr::Field { off, width, big } => {
                self.u8(1);
                self.u32(*off);
                self.u8(*width);
                self.u8(*big as u8);
            }
            Expr::Bits { off, width } => {
                self.u8(2);
                self.u32(*off);
                self.u8(*width);
            }
            Expr::Sum(v) | Expr::Prod(v) => {
                self.u8(if matches!(e, Expr::Sum(_)) { 3 } else { 4 });
                self.u32(v.len());
                v.iter().for_each(|x| self.expr(x));
            }
            Expr::Div(a, b) | Expr::Shl(a, b) | Expr::Shr(a, b) => {
                self.u8(match e {
                    Expr::Div(..) => 5,
                    Expr::Shl(..) => 6,
                    _ => 7,
                });
                self.expr(a);
                self.expr(b);
            }
            Expr::Map(a, from, to) => {
                self.u8(8);
                self.expr(a);
                self.u64(*from);
                self.u64(*to);
            }
            Expr::Table(a, t) => {
                self.u8(9);
                self.expr(a);
                self.u32(t.len());
                t.iter().for_each(|&x| self.u64(x));
            }
        }
    }
    fn conds(&mut self, v: &[Cond]) {
        self.u32(v.len());
        v.iter().for_each(|c| self.cond(c));
    }
    fn cond(&mut self, c: &Cond) {
        match c {
            Cond::At(o, b) => {
                self.u8(0);
                self.expr(o);
                self.bytes(b);
            }
            Cond::Has(b) => {
                self.u8(1);
                self.bytes(b);
            }
            Cond::In(e, min, max) => {
                self.u8(2);
                self.expr(e);
                self.u64(*min);
                self.u64(*max);
            }
            Cond::Lt(a, b) => {
                self.u8(3);
                self.expr(a);
                self.expr(b);
            }
            Cond::Every { off, stride, count, bytes } => {
                self.u8(4);
                self.u32(*off);
                self.u32(*stride);
                self.u32(*count);
                self.bytes(bytes);
            }
            Cond::Class { off, len, set } => {
                self.u8(5);
                self.u32(*off);
                self.u32(*len);
                self.bytes(set);
            }
            Cond::Any(v) => {
                self.u8(6);
                self.conds(v);
            }
            Cond::Chain { count, min, frame, len } => {
                self.u8(7);
                self.u32(*count);
                self.u64(*min);
                self.conds(frame);
                self.expr(len);
            }
        }
    }
}

#[cfg(test)]
/// Only the tests write sigs.bin: the app ships it and reads it.
pub fn encode(v: &[Sig]) -> Vec<u8> {
    let mut w = Out(MAGIC.to_vec());
    w.u32(v.len());
    for s in v {
        w.bytes(s.ext.as_bytes());
        w.u8(Group::ALL.iter().position(|g| *g == s.group).unwrap() as u8);
        w.u32(s.at);
        w.bytes(s.magic);
        match &s.rule {
            Rule::Footer { pat, extra, max, tail } => {
                w.u8(0);
                w.bytes(pat);
                w.u64(*extra);
                w.u64(*max);
                match tail {
                    None => w.u8(0),
                    Some((o, width)) => {
                        w.u8(1);
                        w.u64(*o as u64);
                        w.u8(*width);
                    }
                }
            }
            Rule::Size(e) => {
                w.u8(1);
                w.expr(e);
            }
            Rule::Walk(n) => {
                w.u8(2);
                w.bytes(n.as_bytes());
            }
            Rule::Cap(c) => {
                w.u8(3);
                w.u64(*c);
            }
        }
        w.conds(&s.need);
        w.u32(s.refine.len());
        for (e, g, t) in &s.refine {
            w.bytes(e.as_bytes());
            w.u8(Group::ALL.iter().position(|x| x == g).unwrap() as u8);
            w.conds(t);
        }
    }
    w.0
}

/// The signatures as text, to edit them: `SR_SIGS_EXPORT=<file> cargo test sigs_text -- --ignored`
/// writes it, `SR_SIGS_IMPORT=<file>` makes `sigs.bin` from it. One form per signature:
///
/// ```text
/// (sig zip Archive 0 "PK\x03\x04" (footer "PK\x05\x06" 18 4G (tail -2 2))
///   (as docx (any (has "[Content_Types].xml") (has "_rels/.rels")) (has "word/")))
/// (sig exe Other 0 "MZ" (walk pe) (need (at (le32 60) "PE\x00\x00")))
/// ```
/// Rules: `(footer <bytes> <extra> <max> [(tail <offset> <width>)])`, `(size <expr>)`,
/// `(walk mp4|pe|ebml|unityfs|mp3|ogg|flac)`, `(cap <n>)`. Expressions: numbers (K, M, G), `(le16 <off>)`
/// and le8..be64, `(bits <bit offset> <width>)`, `(+ ..)`, `(* ..)`, `(/ a b)`,
/// `(<< a b)`, `(>> a b)`, `(map e <from> <to>)`, `(table e v0 v1 ..)`. Conditions:
/// `(at <expr> <bytes>)`, `(has <bytes>)`, `(in <expr> <min> <max>)`, `(lt a b)`,
/// `(every <off> <stride> <count> <bytes>)`, `(class <off> <len> <bytes>)`, `(any ..)`,
/// `(chain <count> <min length> (frame <cond>..) <length expr>)`. Bytes: `"text\xFF"`,
/// `u16"text"` (UTF-16LE). `;` starts a comment.
#[cfg(test)]
pub mod text {
    use super::*;

    #[derive(Debug)]
    enum S {
        Atom(String),
        List(Vec<S>),
    }

    fn lex(src: &str) -> Result<Vec<S>, String> {
        let mut stack: Vec<Vec<S>> = vec![Vec::new()];
        let mut it = src.chars().peekable();
        while let Some(&c) = it.peek() {
            match c {
                ';' => {
                    for c in it.by_ref() {
                        if c == '\n' {
                            break;
                        }
                    }
                }
                '(' => {
                    it.next();
                    stack.push(Vec::new());
                }
                ')' => {
                    it.next();
                    let l = stack.pop().ok_or("unbalanced )")?;
                    stack.last_mut().ok_or("unbalanced )")?.push(S::List(l));
                }
                c if c.is_whitespace() => {
                    it.next();
                }
                _ => {
                    let (mut a, mut quoted, mut esc) = (String::new(), false, false);
                    while let Some(&c) = it.peek() {
                        if !quoted && (c.is_whitespace() || c == '(' || c == ')') {
                            break;
                        }
                        it.next();
                        a.push(c);
                        match c {
                            _ if esc => esc = false,
                            '\\' if quoted => esc = true,
                            '"' => quoted = !quoted,
                            _ => {}
                        }
                    }
                    stack.last_mut().unwrap().push(S::Atom(a));
                }
            }
        }
        match (stack.pop(), stack.is_empty()) {
            (Some(v), true) => Ok(v),
            _ => Err("unbalanced (".into()),
        }
    }

    fn atom(s: &S) -> Result<&str, String> {
        match s {
            S::Atom(a) => Ok(a),
            S::List(_) => Err(format!("a value, not a list: {s:?}")),
        }
    }

    fn num(s: &S) -> Result<u64, String> {
        let a = atom(s)?;
        let (n, mul) = match a.as_bytes().last() {
            Some(b'K') => (&a[..a.len() - 1], 1u64 << 10),
            Some(b'M') => (&a[..a.len() - 1], 1 << 20),
            Some(b'G') => (&a[..a.len() - 1], 1 << 30),
            _ => (a, 1),
        };
        let v = match n.strip_prefix("0x") {
            Some(h) => u64::from_str_radix(h, 16),
            None => n.parse::<u64>(),
        };
        v.map(|v| v * mul).map_err(|_| format!("number: {a}"))
    }

    fn int(s: &S) -> Result<i64, String> {
        let a = atom(s)?;
        a.parse().map_err(|_| format!("number: {a}"))
    }

    fn bytes(s: &S) -> Result<Vec<u8>, String> {
        let a = atom(s)?;
        let (wide, body) = match a.strip_prefix("u16") {
            Some(r) => (true, r),
            None => (false, a),
        };
        let body = body.strip_prefix('"').and_then(|b| b.strip_suffix('"')).ok_or(format!("bytes in quotes: {a}"))?;
        let mut out = Vec::new();
        let mut it = body.chars();
        while let Some(c) = it.next() {
            if c != '\\' {
                let mut b = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                continue;
            }
            match it.next() {
                Some('x') => {
                    let h: String = it.by_ref().take(2).collect();
                    out.push(u8::from_str_radix(&h, 16).map_err(|_| format!("\\x{h} in {a}"))?);
                }
                Some('n') => out.push(b'\n'),
                Some('r') => out.push(b'\r'),
                Some('t') => out.push(b'\t'),
                Some(c) => out.push(c as u8),
                None => return Err(format!("lone \\ in {a}")),
            }
        }
        Ok(if wide { String::from_utf8_lossy(&out).encode_utf16().flat_map(|c| c.to_le_bytes()).collect() } else { out })
    }

    fn head(s: &S) -> Result<(&str, &[S]), String> {
        match s {
            S::List(v) if !v.is_empty() => Ok((atom(&v[0])?, &v[1..])),
            _ => Err(format!("a form: {s:?}")),
        }
    }

    fn arg<'a>(a: &'a [S], i: usize, what: &str) -> Result<&'a S, String> {
        a.get(i).ok_or(format!("{what}: too few values"))
    }

    fn expr(s: &S) -> Result<Expr, String> {
        if let S::Atom(_) = s {
            return Ok(Expr::Num(num(s)?));
        }
        let (h, a) = head(s)?;
        let b = |i: usize| -> Result<Box<Expr>, String> { Ok(Box::new(expr(arg(a, i, h)?)?)) };
        Ok(match h {
            "+" => Expr::Sum(a.iter().map(expr).collect::<Result<_, _>>()?),
            "*" => Expr::Prod(a.iter().map(expr).collect::<Result<_, _>>()?),
            "/" => Expr::Div(b(0)?, b(1)?),
            "<<" => Expr::Shl(b(0)?, b(1)?),
            ">>" => Expr::Shr(b(0)?, b(1)?),
            "map" => Expr::Map(b(0)?, num(arg(a, 1, h)?)?, num(arg(a, 2, h)?)?),
            "table" => Expr::Table(b(0)?, a[1..].iter().map(num).collect::<Result<_, _>>()?),
            "bits" => Expr::Bits { off: num(arg(a, 0, h)?)? as usize, width: num(arg(a, 1, h)?)? as u8 },
            f => {
                let big = match &f[..2] {
                    "le" => false,
                    "be" => true,
                    _ => return Err(format!("expression {f}")),
                };
                let width = match &f[2..] {
                    "8" => 1,
                    "16" => 2,
                    "32" => 4,
                    "64" => 8,
                    _ => return Err(format!("expression {f}")),
                };
                Expr::Field { off: num(arg(a, 0, f)?)? as usize, width, big }
            }
        })
    }

    fn cond(s: &S) -> Result<Cond, String> {
        let (h, a) = head(s)?;
        let n = |i: usize| -> Result<u64, String> { num(arg(a, i, h)?) };
        Ok(match h {
            "at" => Cond::At(expr(arg(a, 0, h)?)?, bytes(arg(a, 1, h)?)?),
            "has" => Cond::Has(bytes(arg(a, 0, h)?)?),
            "in" => Cond::In(expr(arg(a, 0, h)?)?, n(1)?, n(2)?),
            "lt" => Cond::Lt(expr(arg(a, 0, h)?)?, expr(arg(a, 1, h)?)?),
            "every" => Cond::Every { off: n(0)? as usize, stride: n(1)? as usize, count: n(2)? as usize, bytes: bytes(arg(a, 3, h)?)? },
            "class" => Cond::Class { off: n(0)? as usize, len: n(1)? as usize, set: ranges(&bytes(arg(a, 2, h)?)?) },
            "any" => Cond::Any(a.iter().map(cond).collect::<Result<_, _>>()?),
            "chain" => {
                let (fh, fa) = head(arg(a, 2, h)?)?;
                if fh != "frame" {
                    return Err("chain: (frame <cond>..) third".into());
                }
                Cond::Chain { count: n(0)? as usize, min: n(1)?, frame: fa.iter().map(cond).collect::<Result<_, _>>()?, len: expr(arg(a, 3, h)?)? }
            }
            c => return Err(format!("condition {c}")),
        })
    }

    /// A class's members: "a..z" stands for the whole range; any other byte for itself.
    fn ranges(b: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b.get(i + 1..i + 3) == Some(b"..") && i + 3 < b.len() {
                v.extend(b[i]..=b[i + 3]);
                i += 4;
            } else {
                v.push(b[i]);
                i += 1;
            }
        }
        v
    }

    pub fn read(src: &str) -> Result<Vec<Sig>, String> {
        let mut out = Vec::new();
        for f in lex(src)? {
            let (h, a) = head(&f)?;
            if h != "sig" {
                return Err(format!("(sig ..) expected, not {h}"));
            }
            let ext = atom(arg(a, 0, "sig")?)?.to_string();
            let err = |e: String| format!("{ext}: {e}");
            let g = atom(arg(a, 1, "sig")?)?;
            let group = *Group::ALL.iter().find(|x| format!("{x:?}") == g).ok_or(err(format!("group {g}")))?;
            let at = num(arg(a, 2, "sig")?).map_err(err)? as usize;
            let magic = bytes(arg(a, 3, "sig")?).map_err(err)?;
            if magic.is_empty() {
                return Err(err("empty magic".into()));
            }
            let (rh, ra) = head(arg(a, 4, "sig")?).map_err(err)?;
            let rule = match rh {
                "footer" => {
                    let tail = match ra.get(3) {
                        Some(t) => {
                            let (th, ta) = head(t).map_err(err)?;
                            if th != "tail" {
                                return Err(err("footer: (tail <offset> <width>)".into()));
                            }
                            Some((int(arg(ta, 0, th)?).map_err(err)?, num(arg(ta, 1, th)?).map_err(err)? as u8))
                        }
                        None => None,
                    };
                    Rule::Footer { pat: bytes(arg(ra, 0, rh)?).map_err(err)?, extra: num(arg(ra, 1, rh)?).map_err(err)?, max: num(arg(ra, 2, rh)?).map_err(err)?, tail }
                }
                "size" => Rule::Size(expr(arg(ra, 0, rh)?).map_err(err)?),
                "walk" => Rule::Walk(atom(arg(ra, 0, rh)?)?.into()),
                "cap" => Rule::Cap(num(arg(ra, 0, rh)?).map_err(err)?),
                r => return Err(err(format!("rule {r}"))),
            };
            let mut s = Sig { ext: leak_str(ext.clone()), group, magic: leak(magic), at, rule, need: Vec::new(), refine: Vec::new() };
            for x in &a[5..] {
                let (xh, xa) = head(x).map_err(err)?;
                match xh {
                    "need" => s.need.extend(xa.iter().map(cond).collect::<Result<Vec<_>, _>>().map_err(err)?),
                    "as" => {
                        // An optional group after the extension; else the signature's.
                        let named = xa.get(1).and_then(|x| atom(x).ok()).and_then(|g| Group::ALL.into_iter().find(|x| format!("{x:?}") == g));
                        let conds = &xa[1 + named.is_some() as usize..];
                        s.refine.push((leak_str(atom(arg(xa, 0, "as")?)?.into()), named.unwrap_or(group), conds.iter().map(cond).collect::<Result<_, _>>().map_err(err)?))
                    }
                    o => return Err(err(format!("{o}: need or as"))),
                }
            }
            out.push(s);
        }
        Ok(out)
    }

    fn q(b: &[u8]) -> String {
        let mut s = String::from("\"");
        for &c in b {
            match c {
                b'"' => s.push_str("\\\""),
                b'\\' => s.push_str("\\\\"),
                0x20..=0x7E => s.push(c as char),
                _ => s.push_str(&format!("\\x{c:02X}")),
            }
        }
        s + "\""
    }

    fn n(v: u64) -> String {
        match v {
            v if v >= 1 << 30 && v % (1 << 30) == 0 => format!("{}G", v >> 30),
            v if v >= 1 << 20 && v % (1 << 20) == 0 => format!("{}M", v >> 20),
            v if v >= 1 << 10 && v % (1 << 10) == 0 => format!("{}K", v >> 10),
            v => v.to_string(),
        }
    }

    fn e(x: &Expr) -> String {
        let all = |v: &[Expr]| v.iter().map(e).collect::<Vec<_>>().join(" ");
        match x {
            Expr::Num(v) => n(*v),
            Expr::Field { off, width, big } => format!("({}{} {off})", if *big { "be" } else { "le" }, *width as u32 * 8),
            Expr::Bits { off, width } => format!("(bits {off} {width})"),
            Expr::Sum(v) => format!("(+ {})", all(v)),
            Expr::Prod(v) => format!("(* {})", all(v)),
            Expr::Div(a, b) => format!("(/ {} {})", e(a), e(b)),
            Expr::Shl(a, b) => format!("(<< {} {})", e(a), e(b)),
            Expr::Shr(a, b) => format!("(>> {} {})", e(a), e(b)),
            Expr::Map(a, f, t) => format!("(map {} {} {})", e(a), n(*f), n(*t)),
            Expr::Table(a, t) => format!("(table {} {})", e(a), t.iter().map(|&v| n(v)).collect::<Vec<_>>().join(" ")),
        }
    }

    fn c(x: &Cond) -> String {
        let all = |v: &[Cond]| v.iter().map(c).collect::<Vec<_>>().join(" ");
        match x {
            Cond::At(o, b) => format!("(at {} {})", e(o), q(b)),
            Cond::Has(b) => format!("(has {})", q(b)),
            Cond::In(x, a, b) => format!("(in {} {} {})", e(x), n(*a), n(*b)),
            Cond::Lt(a, b) => format!("(lt {} {})", e(a), e(b)),
            Cond::Every { off, stride, count, bytes } => format!("(every {off} {stride} {count} {})", q(bytes)),
            Cond::Class { off, len, set } => format!("(class {off} {len} {})", q(set)),
            Cond::Any(v) => format!("(any {})", all(v)),
            Cond::Chain { count, min, frame, len } => format!("(chain {count} {min} (frame {}) {})", all(frame), e(len)),
        }
    }

    pub fn write(v: &[Sig]) -> String {
        let mut out = String::new();
        for s in v {
            let rule = match &s.rule {
                Rule::Footer { pat, extra, max, tail } => {
                    let t = tail.map_or(String::new(), |(o, w)| format!(" (tail {o} {w})"));
                    format!("(footer {} {extra} {}{t})", q(pat), n(*max))
                }
                Rule::Size(x) => format!("(size {})", e(x)),
                Rule::Walk(w) => format!("(walk {w})"),
                Rule::Cap(x) => format!("(cap {})", n(*x)),
            };
            out += &format!("(sig {} {:?} {} {} {rule}", s.ext, s.group, s.at, q(s.magic));
            if !s.need.is_empty() {
                out += &format!("\n  (need {})", s.need.iter().map(c).collect::<Vec<_>>().join(" "));
            }
            for (x, g, t) in &s.refine {
                let g = if *g == s.group { String::new() } else { format!(" {g:?}") };
                out += &format!("\n  (as {x}{g} {})", t.iter().map(c).collect::<Vec<_>>().join(" "));
            }
            out += ")\n";
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shipped file reads, and its text reads back to the same file.
    #[test]
    fn shipped_signatures_round_trip() {
        let v = sigs();
        assert!(v.len() > 100, "sigs.bin missing or damaged");
        let back = text::read(&text::write(v)).unwrap();
        assert_eq!(encode(&back), std::fs::read(path()).unwrap());
        for s in v {
            if let Rule::Walk(w) = &s.rule {
                assert!(["mp4", "pe", "ebml", "unityfs", "mp3", "ogg", "flac"].contains(&w.as_str()), "{}: walk {w}", s.ext);
            }
        }
        // A kind found inside a container sorts by what it is, not by the container.
        for (e, g) in [("docx", Group::Document), ("3MF", Group::Design), ("nef", Group::Raw), ("m4a", Group::Audio), ("zip", Group::Archive), ("prproj", Group::Design), ("txt", Group::Other)] {
            assert_eq!(group_of(e), g, "{e}");
        }
    }

    #[test]
    fn expressions_and_chains() {
        let h = [0xFFu8, 0xFB, 0x90, 0x00, 0x12, 0x34];
        assert_eq!(eval(&Expr::Bits { off: 16, width: 4 }, &h, 0), Some(9));
        assert_eq!(eval(&Expr::Bits { off: 22, width: 1 }, &h, 0), Some(0));
        assert_eq!(eval(&Expr::Field { off: 4, width: 2, big: true }, &h, 0), Some(0x1234));
        assert_eq!(eval(&Expr::Field { off: 4, width: 4, big: false }, &h, 0), None, "past the header");
        let t = text::read(r#"(sig x Other 0 "\xFF" (cap 1) (need (chain 3 2 (frame (in (bits 0 8) 255 255)) (+ 1 (le8 1)))))"#).unwrap();
        // Frames of 1 + the next byte's value: 2, 3, 2 bytes.
        assert!(plausible(&t[0], &[0xFF, 1, 0xFF, 2, 0, 0xFF, 1]));
        assert!(!plausible(&t[0], &[0xFF, 1, 0xFF, 2, 0, 0xFE, 1]));
    }

    /// Editing the signatures: export to text, import from text.
    #[test]
    #[ignore]
    fn sigs_text() {
        if let Some(p) = std::env::var_os("SR_SIGS_EXPORT") {
            std::fs::write(p, text::write(sigs())).unwrap();
        }
        if let Some(p) = std::env::var_os("SR_SIGS_IMPORT") {
            let v = text::read(&std::fs::read_to_string(p).unwrap()).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(path(), encode(&v)).unwrap();
            println!("{} signatures written", v.len());
        }
    }
}
