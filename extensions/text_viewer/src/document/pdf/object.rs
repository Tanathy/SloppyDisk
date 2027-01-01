//! The objects of a PDF file: reading them, finding them by number, unpacking streams.

use super::crypt::Crypt;
use crate::document::{Fault, BAD};
use sc_base::deflate::Inflate;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::rc::Rc;

pub type Dict = HashMap<String, Object>;

#[derive(Clone, Debug, PartialEq)]
pub enum Object {
    Null,
    Bool(bool),
    Num(f64),
    Text(Vec<u8>),
    Name(String),
    List(Vec<Object>),
    Dict(Rc<Dict>),
    /// Its data is still packed, but no longer encrypted.
    Stream(Rc<Dict>, Rc<Vec<u8>>),
    Ref(u32, u32),
    /// An operator of a page.
    Word(String),
}

impl Object {
    pub fn num(&self) -> Option<f64> {
        if let Object::Num(n) = self { Some(*n) } else { None }
    }
    pub fn name(&self) -> Option<&str> {
        if let Object::Name(n) = self { Some(n) } else { None }
    }
    pub fn list(&self) -> &[Object] {
        if let Object::List(l) = self { l } else { &[] }
    }
    pub fn dict(&self) -> Option<&Rc<Dict>> {
        match self {
            Object::Dict(d) | Object::Stream(d, _) => Some(d),
            _ => None,
        }
    }
}

/// Deeper nesting is refused.
const DEPTH: usize = 64;
/// What a stream may unpack to.
const MAX_STREAM: usize = 256 << 20;

pub struct Lexer<'a> {
    pub b: &'a [u8],
    pub at: usize,
}

fn blank(c: u8) -> bool {
    matches!(c, 0 | b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

fn regular(c: u8) -> bool {
    !blank(c) && !matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

impl<'a> Lexer<'a> {
    pub fn new(b: &'a [u8], at: usize) -> Self {
        Lexer { b, at }
    }

    fn peek(&self) -> u8 {
        self.b.get(self.at).copied().unwrap_or(0)
    }

    pub fn skip(&mut self) {
        while let Some(&c) = self.b.get(self.at) {
            if c == b'%' {
                self.at += self.b[self.at..].iter().position(|c| matches!(c, b'\r' | b'\n')).unwrap_or(self.b.len() - self.at);
            } else if blank(c) {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    fn word(&mut self) -> &'a [u8] {
        let from = self.at;
        while self.b.get(self.at).is_some_and(|c| regular(*c)) {
            self.at += 1;
        }
        &self.b[from..self.at]
    }

    /// None: the end, or nothing that can be read.
    pub fn next(&mut self, depth: usize) -> Option<Object> {
        self.skip();
        let c = *self.b.get(self.at)?;
        if depth > DEPTH {
            return None;
        }
        Some(match c {
            b'/' => {
                self.at += 1;
                let w = self.word();
                Object::Name(if w.contains(&b'#') { String::from_utf8_lossy(&unhex(w)).into_owned() } else { String::from_utf8_lossy(w).into_owned() })
            }
            b'(' => Object::Text(self.text()),
            b'<' if self.b.get(self.at + 1) == Some(&b'<') => {
                self.at += 2;
                let mut d = Dict::new();
                loop {
                    self.skip();
                    if self.b[self.at..].starts_with(b">>") {
                        self.at += 2;
                        break;
                    }
                    match self.next(depth + 1)? {
                        Object::Name(k) => {
                            self.skip();
                            if self.b[self.at..].starts_with(b">>") {
                                continue;
                            }
                            let v = self.value(depth + 1)?;
                            d.insert(k, v);
                        }
                        // Damaged: what is no key is left out.
                        Object::Word(w) if matches!(&w[..], "endobj" | "stream") => break,
                        _ => {}
                    }
                }
                Object::Dict(Rc::new(d))
            }
            b'<' => {
                self.at += 1;
                let n = self.b[self.at..].iter().position(|c| *c == b'>').unwrap_or(self.b.len() - self.at);
                let t = hex(&self.b[self.at..self.at + n]);
                self.at = (self.at + n + 1).min(self.b.len());
                Object::Text(t)
            }
            b'[' => {
                self.at += 1;
                let mut l = Vec::new();
                loop {
                    self.skip();
                    if self.at >= self.b.len() {
                        break;
                    }
                    if self.peek() == b']' {
                        self.at += 1;
                        break;
                    }
                    l.push(self.value(depth + 1)?);
                }
                Object::List(l)
            }
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                let w = self.word();
                match number(w) {
                    Some(n) => Object::Num(n),
                    None => Object::Word(String::from_utf8_lossy(w).into_owned()),
                }
            }
            _ if regular(c) => match self.word() {
                b"true" => Object::Bool(true),
                b"false" => Object::Bool(false),
                b"null" => Object::Null,
                w => Object::Word(String::from_utf8_lossy(w).into_owned()),
            },
            c => {
                self.at += 1;
                Object::Word((c as char).to_string())
            }
        })
    }

    /// As `next`, with `1 0 R` as one.
    pub fn value(&mut self, depth: usize) -> Option<Object> {
        let o = self.next(depth)?;
        if let Object::Num(n) = o {
            if n >= 0.0 && n.fract() == 0.0 && n < u32::MAX as f64 {
                let back = self.at;
                if let Some(Object::Num(g)) = self.next(depth) {
                    self.skip();
                    if self.peek() == b'R' && !self.b.get(self.at + 1).is_some_and(|c| regular(*c)) {
                        self.at += 1;
                        return Some(Object::Ref(n as u32, g as u32));
                    }
                }
                self.at = back;
            }
        }
        Some(o)
    }

    fn text(&mut self) -> Vec<u8> {
        self.at += 1;
        let (mut out, mut depth) = (Vec::new(), 1);
        while let Some(&c) = self.b.get(self.at) {
            self.at += 1;
            match c {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                b'\\' => {
                    let c = self.peek();
                    self.at += 1;
                    match c {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'\r' => self.at += (self.peek() == b'\n') as usize,
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = (c - b'0') as u32;
                            for _ in 0..2 {
                                if let d @ b'0'..=b'7' = self.peek() {
                                    v = v * 8 + (d - b'0') as u32;
                                    self.at += 1;
                                }
                            }
                            out.push(v as u8);
                        }
                        c => out.push(c),
                    }
                    continue;
                }
                _ => {}
            }
            out.push(c);
        }
        self.at = self.at.min(self.b.len());
        out
    }
}

fn number(w: &[u8]) -> Option<f64> {
    // Some programs write "--5" or "1.-2".
    let s = std::str::from_utf8(w).ok()?;
    s.parse().ok().filter(|v: &f64| v.is_finite()).or_else(|| {
        let t = s.trim_start_matches(['-', '+']);
        let end = t.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(t.len());
        t[..end].parse::<f64>().ok().map(|v| if s.starts_with('-') { -v } else { v })
    })
}

fn unhex(w: &[u8]) -> Vec<u8> {
    let (mut out, mut i) = (Vec::new(), 0);
    while i < w.len() {
        let h = w.get(i + 1..i + 3).filter(|h| w[i] == b'#' && h.iter().all(u8::is_ascii_hexdigit));
        out.push(h.map_or(w[i], |h| hex(h)[0]));
        i += if h.is_some() { 3 } else { 1 };
    }
    out
}

pub fn hex(b: &[u8]) -> Vec<u8> {
    let d: Vec<u8> = b.iter().filter_map(|c| (*c as char).to_digit(16)).map(|d| d as u8).collect();
    d.chunks(2).map(|d| d[0] << 4 | d.get(1).copied().unwrap_or(0)).collect()
}

#[derive(Clone, Copy)]
enum At {
    File(usize),
    /// The object stream, and its place there.
    Packed(u32, usize),
}

/// An object stream, unpacked, with the numbers and places of its objects.
type Shelf = Rc<(Vec<u8>, Vec<(u32, usize)>)>;

pub struct File<'a> {
    b: &'a [u8],
    places: HashMap<u32, At>,
    pub trailer: Dict,
    crypt: Option<Crypt>,
    known: RefCell<HashMap<u32, Object>>,
    shelves: RefCell<HashMap<u32, Shelf>>,
    /// Being read: a file may name itself as its own length.
    busy: RefCell<Vec<u32>>,
}

impl<'a> File<'a> {
    pub fn open(b: &'a [u8]) -> Result<Self, Fault> {
        // Places count from the start mark.
        let from = sc_base::memfind::Finder::new(b"%PDF-").find_from(&b[..b.len().min(1024)], 0).ok_or(BAD)?;
        let mut f = File { b: &b[from..], places: HashMap::new(), trailer: Dict::new(), crypt: None, known: Default::default(), shelves: Default::default(), busy: Default::default() };
        if f.table().is_none() || !f.sound() {
            f.scan();
        }
        f.unlock()?;
        Ok(f)
    }

    fn sound(&self) -> bool {
        self.get(&self.trailer, "Root").dict().is_some_and(|r| self.get(r, "Pages").dict().is_some())
    }

    fn unlock(&mut self) -> Result<(), Fault> {
        let e = self.get(&self.trailer, "Encrypt");
        let Some(e) = e.dict() else { return Ok(()) };
        let id = match self.get(&self.trailer, "ID").list().first() {
            Some(Object::Text(t)) => t.clone(),
            _ => Vec::new(),
        };
        let own = if let Some(Object::Ref(n, _)) = self.trailer.get("Encrypt") { Some(*n) } else { None };
        let c = Crypt::new(self, e, &id, own)?;
        // Read without the key so far.
        self.known.borrow_mut().clear();
        self.shelves.borrow_mut().clear();
        self.crypt = Some(c);
        Ok(())
    }

    /// The tables at the end of the file, the newest first.
    fn table(&mut self) -> Option<()> {
        let tail = self.b.len().saturating_sub(2048);
        let at = tail + self.b[tail..].windows(9).rposition(|w| w == b"startxref")?;
        let mut next = Some(Lexer::new(self.b, at + 9).next(0)?.num()? as usize);
        let mut seen = Vec::new();
        while let Some(at) = next.take() {
            if seen.contains(&at) || at >= self.b.len() {
                break;
            }
            seen.push(at);
            let d = self.section(at)?;
            // Beside a table, the packed objects of newer versions.
            if let Some(x) = d.get("XRefStm").and_then(Object::num) {
                if !seen.contains(&(x as usize)) {
                    seen.push(x as usize);
                    self.section(x as usize);
                }
            }
            next = d.get("Prev").and_then(Object::num).map(|n| n as usize);
            for (k, v) in d.iter() {
                self.trailer.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        self.trailer.contains_key("Root").then_some(())
    }

    fn section(&mut self, at: usize) -> Option<Rc<Dict>> {
        let mut l = Lexer::new(self.b, at);
        l.skip();
        if !l.b[l.at..].starts_with(b"xref") {
            return self.packed_table(at);
        }
        l.at += 4;
        loop {
            match l.next(0)? {
                Object::Num(first) => {
                    let n = l.next(0)?.num()? as usize;
                    for i in 0..n {
                        let (at, _, kind) = (l.next(0)?.num()? as usize, l.next(0)?, l.next(0)?);
                        if matches!(&kind, Object::Word(k) if k == "n") && at > 0 {
                            self.places.entry(first as u32 + i as u32).or_insert(At::File(at));
                        }
                    }
                }
                Object::Word(w) if w == "trailer" => return l.value(0)?.dict().cloned(),
                _ => return None,
            }
        }
    }

    fn packed_table(&mut self, at: usize) -> Option<Rc<Dict>> {
        let (_, o) = self.object_at(at, None)?;
        let Object::Stream(d, _) = &o else { return None };
        let data = self.data(&o)?;
        let w: Vec<usize> = self.get(d, "W").list().iter().map(|n| n.num().unwrap_or(0.0) as usize).collect();
        let [a, b, c] = w[..] else { return None };
        if a + b + c == 0 || a.max(b).max(c) > 8 {
            return None;
        }
        let size = self.get(d, "Size").num().unwrap_or(0.0);
        let index: Vec<f64> = match self.get(d, "Index") {
            Object::List(l) => l.iter().filter_map(Object::num).collect(),
            _ => vec![0.0, size],
        };
        let mut rows = data.chunks_exact(a + b + c);
        let value = |b: &[u8]| b.iter().fold(0usize, |v, b| v << 8 | *b as usize);
        for r in index.as_chunks::<2>().0 {
            for i in 0..r[1] as u32 {
                let Some(row) = rows.next() else { break };
                let kind = if a == 0 { 1 } else { value(&row[..a]) };
                let (x, y) = (value(&row[a..a + b]), value(&row[a + b..]));
                let place = match kind {
                    1 => At::File(x),
                    2 => At::Packed(x as u32, y),
                    _ => continue,
                };
                self.places.entry((r[0] as u32).wrapping_add(i)).or_insert(place);
            }
        }
        Some(d.clone())
    }

    /// For damaged files: every `1 0 obj` there is. The last one of a number counts.
    fn scan(&mut self) {
        self.places.clear();
        self.known.borrow_mut().clear();
        self.shelves.borrow_mut().clear();
        let b = self.b;
        let mut old = std::mem::take(&mut self.trailer);
        let find = sc_base::memfind::Finder::new(b"obj");
        for at in find.find_iter(b) {
            if b[..at].ends_with(b"end") {
                continue;
            }
            // Backwards: blanks, generation, blanks, number.
            let back = |mut i: usize, f: fn(u8) -> bool| {
                while i > 0 && f(b[i - 1]) {
                    i -= 1;
                }
                i
            };
            let digit = |c: u8| c.is_ascii_digit();
            let g = back(at, blank);
            let gs = back(g, digit);
            let n = back(gs, blank);
            let ns = back(n, digit);
            if g > gs && gs > n && n > ns {
                if let Some(num) = std::str::from_utf8(&b[ns..n]).ok().and_then(|s| s.parse().ok()) {
                    self.places.insert(num, At::File(ns));
                }
            }
        }
        for at in sc_base::memfind::Finder::new(b"trailer").find_iter(b) {
            if let Some(Object::Dict(d)) = Lexer::new(b, at + 7).value(0) {
                old.extend(d.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
        }
        // Object streams, and the trailer of files without one.
        let mut all: Vec<(u32, usize)> = self.places.iter().filter_map(|(n, p)| if let At::File(at) = p { Some((*n, *at)) } else { None }).collect();
        all.sort_by_key(|x| x.1);
        for (n, at) in all {
            let Some((_, o)) = self.object_at(at, None) else { continue };
            let Some(d) = o.dict() else { continue };
            match d.get("Type").and_then(Object::name) {
                Some("ObjStm") => {
                    if let Some(s) = self.shelf(n) {
                        for (i, (k, _)) in s.1.iter().enumerate() {
                            self.places.entry(*k).or_insert(At::Packed(n, i));
                        }
                    }
                }
                Some("XRef") => old.extend(d.iter().filter(|x| matches!(&x.0[..], "Root" | "Encrypt" | "ID")).map(|(k, v)| (k.clone(), v.clone()))),
                Some("Catalog") => drop(old.entry("Root".into()).or_insert(Object::Ref(n, 0))),
                _ => {}
            }
        }
        self.trailer = old;
    }

    /// The object whose `1 0 obj` is at `at`. `want`: the number it must have.
    fn object_at(&self, at: usize, want: Option<u32>) -> Option<(u32, Object)> {
        let mut l = Lexer::new(self.b, at);
        let n = l.next(0)?.num()? as u32;
        let g = l.next(0)?.num()? as u32;
        if !matches!(l.next(0)?, Object::Word(w) if w == "obj") || want.is_some_and(|w| w != n) {
            return None;
        }
        let o = l.value(0)?;
        let o = self.crypt.as_ref().map_or_else(|| o.clone(), |c| c.texts(o.clone(), n, g));
        let Object::Dict(d) = &o else { return Some((n, o)) };
        l.skip();
        if !l.b[l.at..].starts_with(b"stream") {
            return Some((n, o));
        }
        let mut from = l.at + 6;
        from += (self.b.get(from) == Some(&b'\r')) as usize;
        from += (self.b.get(from) == Some(&b'\n')) as usize;
        let said = self.get(d, "Length").num().map(|n| n as usize).and_then(|n| from.checked_add(n));
        let fits = |end: &usize| {
            let mut l = Lexer::new(self.b, *end);
            l.skip();
            *end <= self.b.len() && self.b[l.at..].starts_with(b"endstream")
        };
        let end = said.filter(fits).unwrap_or_else(|| sc_base::memfind::Finder::new(b"endstream").find_from(self.b, from).unwrap_or(self.b.len()));
        let raw = self.b.get(from..end)?;
        let data = match &self.crypt {
            Some(c) => c.stream(d, raw, n, g),
            None => raw.to_vec(),
        };
        Some((n, Object::Stream(d.clone(), Rc::new(data))))
    }

    fn shelf(&self, n: u32) -> Option<Shelf> {
        if let Some(s) = self.shelves.borrow().get(&n) {
            return Some(s.clone());
        }
        let o = self.load(n);
        let d = o.dict()?;
        let (count, first) = (self.get(d, "N").num()? as usize, self.get(d, "First").num()? as usize);
        let data = self.data(&o)?;
        let mut l = Lexer::new(&data, 0);
        let mut at = Vec::new();
        for _ in 0..count.min(data.len()) {
            let (Some(Object::Num(n)), Some(Object::Num(p))) = (l.next(0), l.next(0)) else { break };
            at.push((n as u32, first + p as usize));
        }
        let s = Rc::new((data, at));
        self.shelves.borrow_mut().insert(n, s.clone());
        Some(s)
    }

    pub fn load(&self, n: u32) -> Object {
        if let Some(o) = self.known.borrow().get(&n) {
            return o.clone();
        }
        if self.busy.borrow().contains(&n) || self.busy.borrow().len() > DEPTH {
            return Object::Null;
        }
        self.busy.borrow_mut().push(n);
        let o = match self.places.get(&n) {
            Some(At::File(at)) => self.object_at(*at, Some(n)).map(|x| x.1),
            Some(At::Packed(s, i)) => self.shelf(*s).and_then(|s| {
                let at = s.1.get(*i).filter(|x| x.0 == n).or_else(|| s.1.iter().find(|x| x.0 == n))?;
                Lexer::new(&s.0, at.1).value(0)
            }),
            None => None,
        };
        self.busy.borrow_mut().pop();
        let o = o.unwrap_or(Object::Null);
        // Pages and their streams are read once.
        if !matches!(&o, Object::Stream(_, b) if b.len() > 1 << 20) {
            self.known.borrow_mut().insert(n, o.clone());
        }
        o
    }

    /// Follows references.
    pub fn whole(&self, o: &Object) -> Object {
        let mut o = o.clone();
        for _ in 0..16 {
            let Object::Ref(n, _) = o else { return o };
            o = self.load(n);
        }
        Object::Null
    }

    pub fn get(&self, d: &Dict, k: &str) -> Object {
        d.get(k).map_or(Object::Null, |o| self.whole(o))
    }

    /// A stream's data, unpacked. None: in a form that is not text (a picture).
    pub fn data(&self, o: &Object) -> Option<Vec<u8>> {
        let Object::Stream(d, raw) = o else { return None };
        let one = |o: Object| if let Object::List(l) = o { l.iter().map(|o| self.whole(o)).collect() } else { vec![o] };
        let filters = match self.get(d, "Filter") {
            Object::Null => return Some(raw.to_vec()),
            f => one(f),
        };
        let params = one(self.get(d, "DecodeParms"));
        let mut b = raw.to_vec();
        for (i, f) in filters.iter().enumerate() {
            let p = params.get(i).and_then(Object::dict).cloned().unwrap_or_default();
            let n = |k: &str, or: usize| self.get(&p, k).num().map_or(or, |n| n.max(0.0) as usize);
            b = match f.name()? {
                "FlateDecode" | "Fl" => unpredict(inflate(&b), n("Predictor", 1), n("Colors", 1), n("BitsPerComponent", 8), n("Columns", 1)),
                "LZWDecode" | "LZW" => unpredict(lzw(&b, n("EarlyChange", 1)), n("Predictor", 1), n("Colors", 1), n("BitsPerComponent", 8), n("Columns", 1)),
                "ASCIIHexDecode" | "AHx" => hex(b.split(|c| *c == b'>').next().unwrap_or(&[])),
                "ASCII85Decode" | "A85" => ascii85(&b),
                "RunLengthDecode" | "RL" => run_length(&b),
                "Crypt" => b,
                _ => return None,
            };
        }
        Some(b)
    }
}

/// As far as it goes: damaged files end early.
fn inflate(b: &[u8]) -> Vec<u8> {
    let read = |b: &[u8]| {
        let (mut out, mut part, mut r) = (Vec::new(), vec![0; 1 << 16], Inflate::new(b));
        while let Ok(n @ 1..) = r.read(&mut part) {
            out.extend_from_slice(&part[..n]);
            if out.len() > MAX_STREAM {
                break;
            }
        }
        out
    };
    // Line ends may stand in front of it.
    let b = &b[b.iter().take_while(|c| matches!(c, b'\r' | b'\n')).count()..];
    read(b.get(2..).unwrap_or_default())
}

fn unpredict(b: Vec<u8>, kind: usize, colors: usize, bits: usize, columns: usize) -> Vec<u8> {
    if kind < 2 || colors > 64 || bits > 32 || columns > 1 << 24 {
        return b;
    }
    let (step, row) = ((colors * bits).div_ceil(8).max(1), (colors * bits * columns).div_ceil(8).max(1));
    if kind == 2 {
        let mut b = b;
        if bits == 8 {
            for r in b.chunks_mut(row) {
                (step..r.len()).for_each(|i| r[i] = r[i].wrapping_add(r[i - step]));
            }
        }
        return b;
    }
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    for r in b.chunks(row + 1) {
        let from = out.len();
        for (i, c) in r[1..].iter().enumerate() {
            let left = if i >= step { out[from + i - step] } else { 0 };
            let up = if from >= row { out[from - row + i] } else { 0 };
            let corner = if i >= step && from >= row { out[from - row + i - step] } else { 0 };
            let add = match r[0] {
                1 => left,
                2 => up,
                3 => ((left as u16 + up as u16) / 2) as u8,
                4 => {
                    let p = left as i32 + up as i32 - corner as i32;
                    let (a, b, c) = ((p - left as i32).abs(), (p - up as i32).abs(), (p - corner as i32).abs());
                    if a <= b && a <= c { left } else if b <= c { up } else { corner }
                }
                _ => 0,
            };
            out.push(c.wrapping_add(add));
        }
        // A last row that is cut off.
        out.resize(from + row, 0);
    }
    out
}

fn lzw(b: &[u8], early: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    // Each code as a part of the output.
    let mut table: Vec<(usize, usize)> = Vec::new();
    let (mut bits, mut n, mut width) = (0u32, 0, 9);
    let mut last: Option<(usize, usize)> = None;
    for c in b {
        bits = bits << 8 | *c as u32;
        n += 8;
        if n < width {
            continue;
        }
        n -= width;
        let code = (bits >> n & ((1 << width) - 1)) as usize;
        let at = out.len();
        match code {
            256 => {
                table.clear();
                (width, last) = (9, None);
                continue;
            }
            257 => break,
            0..=255 => out.push(code as u8),
            _ => match (table.get(code - 258).copied(), last) {
                (Some((from, len)), _) => (from..from + len).for_each(|i| out.push(out[i])),
                (None, Some((from, len))) if code == 258 + table.len() => {
                    (from..from + len).for_each(|i| out.push(out[i]));
                    out.push(out[from]);
                }
                _ => break,
            },
        }
        if let Some((from, len)) = last {
            // The code before, and the first byte of this one: they stand side by side.
            if table.len() < 4096 - 258 {
                table.push((from, len + 1));
            }
        }
        last = Some((at, out.len() - at));
        width = match table.len() + 258 + early + 1 {
            0..=512 => 9,
            513..=1024 => 10,
            1025..=2048 => 11,
            _ => 12,
        };
        if out.len() > MAX_STREAM {
            break;
        }
    }
    out
}

fn ascii85(b: &[u8]) -> Vec<u8> {
    let (mut out, mut v, mut n) = (Vec::new(), 0u32, 0);
    for c in b {
        match c {
            b'z' if n == 0 => out.extend([0; 4]),
            b'!'..=b'u' => {
                v = v.wrapping_mul(85).wrapping_add((c - b'!') as u32);
                n += 1;
                if n == 5 {
                    out.extend(v.to_be_bytes());
                    (v, n) = (0, 0);
                }
            }
            b'~' => break,
            _ => {}
        }
    }
    if n > 1 {
        (n..5).for_each(|_| v = v.wrapping_mul(85).wrapping_add(84));
        out.extend(&v.to_be_bytes()[..n - 1]);
    }
    out
}

fn run_length(b: &[u8]) -> Vec<u8> {
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some(&n) = b.get(i) {
        match n {
            0..=127 => {
                let end = (i + 2 + n as usize).min(b.len());
                out.extend(&b[i + 1..end]);
                i = end;
            }
            128 => break,
            _ => {
                let Some(c) = b.get(i + 1) else { break };
                out.extend(std::iter::repeat_n(*c, 257 - n as usize));
                i += 2;
            }
        }
        if out.len() > MAX_STREAM {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects() {
        let b = b"<</A#42 [1 0 R -.5 (a\\(b\\051(c)\\101\\\n) <4a4>]/C<</D true>>/E/F>> % x\nT*";
        let mut l = Lexer::new(b, 0);
        let o = l.value(0).unwrap();
        let d = o.dict().unwrap();
        assert_eq!(d["AB"].list(), [Object::Ref(1, 0), Object::Num(-0.5), Object::Text(b"a(b)(c)A".to_vec()), Object::Text(b"J@".to_vec())]);
        assert_eq!((d["C"].dict().unwrap()["D"].clone(), d["E"].name()), (Object::Bool(true), Some("F")));
        assert_eq!(l.value(0), Some(Object::Word("T*".into())));
        assert!(Lexer::new(&b"[".repeat(100_000), 0).value(0).is_none());
    }

    #[test]
    fn packings() {
        assert_eq!(ascii85(b"87cURD]i,\"Ebo80~>"), b"Hello World!");
        assert_eq!(ascii85(b"z!!"), [0, 0, 0, 0, 0]);
        assert_eq!(run_length(&[2, 1, 2, 3, 254, 9, 128, 7]), [1, 2, 3, 9, 9, 9]);
        // From the specification.
        assert_eq!(lzw(&[0x80, 0x0b, 0x60, 0x50, 0x22, 0x0c, 0x0c, 0x85, 0x01], 1), [45, 45, 45, 45, 45, 65, 45, 45, 45, 66]);
        assert_eq!(unpredict(vec![1, 1, 1, 1, 2, 1, 1, 1], 15, 1, 8, 3), [1, 2, 3, 2, 3, 4]);
        assert_eq!(inflate(&sc_base::deflate::deflate_zlib(b"abc", 5)), b"abc");
    }
}
