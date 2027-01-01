//! Fonts of a PDF file: the characters a string stands for, and how wide they are.

use super::object::{Dict, File, Lexer, Object};
use std::collections::HashMap;
use std::sync::OnceLock;

/// By the code: bytes, one or more.
#[derive(Default)]
struct Map {
    chars: HashMap<u32, String>,
    /// (first, last, the character of the first)
    ranges: Vec<(u32, u32, u32)>,
    /// How long codes are: (bytes, first, last).
    lengths: Vec<(usize, u32, u32)>,
}

pub struct Font {
    /// Codes of two bytes, or as `codes` says.
    wide: bool,
    codes: Option<Map>,
    unicode: Option<Map>,
    /// Of a font with one-byte codes.
    simple: Vec<Option<String>>,
    widths: HashMap<u32, f32>,
    other: f32,
    /// Codes are UTF-16 themselves.
    plain: bool,
}

pub struct Glyph {
    pub text: String,
    /// In units of the font size.
    pub width: f32,
    /// A space of one byte: word spacing is for it.
    pub space: bool,
}

fn value(b: &[u8]) -> u32 {
    b.iter().fold(0, |v, b| v << 8 | *b as u32)
}

fn utf16(b: &[u8]) -> String {
    let u: Vec<u16> = b.chunks(2).map(|c| value(c) as u16).collect();
    String::from_utf16_lossy(&u)
}

impl Map {
    fn read(b: &[u8]) -> Map {
        let (mut m, mut l, mut args) = (Map::default(), Lexer::new(b, 0), Vec::new());
        while let Some(o) = l.next(0) {
            let Object::Word(w) = &o else {
                args.push(o);
                continue;
            };
            let code = |o: &Object| if let Object::Text(t) = o { Some(value(t)) } else { None };
            match &w[..] {
                "endcodespacerange" => {
                    for p in args.as_chunks::<2>().0 {
                        if let (Object::Text(a), Some(z)) = (&p[0], code(&p[1])) {
                            m.lengths.push((a.len(), value(a), z));
                        }
                    }
                }
                "endbfchar" => {
                    for p in args.as_chunks::<2>().0 {
                        if let (Some(a), Object::Text(t)) = (code(&p[0]), &p[1]) {
                            m.chars.insert(a, utf16(t));
                        }
                    }
                }
                "endbfrange" => {
                    for p in args.as_chunks::<3>().0 {
                        let (Some(a), Some(z)) = (code(&p[0]), code(&p[1])) else { continue };
                        match &p[2] {
                            Object::List(l) => {
                                for (i, t) in l.iter().enumerate().take(z.saturating_sub(a) as usize + 1) {
                                    if let Object::Text(t) = t {
                                        m.chars.insert(a + i as u32, utf16(t));
                                    }
                                }
                            }
                            Object::Text(t) if t.len() <= 2 => m.ranges.push((a, z, value(t))),
                            // Of more characters only the last one counts up.
                            Object::Text(t) => {
                                for c in a..=z.min(a.saturating_add(255)) {
                                    let mut t = t.clone();
                                    if let Some(x) = t.last_mut() {
                                        *x = x.wrapping_add((c - a) as u8);
                                    }
                                    m.chars.insert(c, utf16(&t));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "endcidrange" => {
                    for p in args.as_chunks::<3>().0 {
                        if let (Some(a), Some(z), Some(n)) = (code(&p[0]), code(&p[1]), p[2].num()) {
                            m.ranges.push((a, z, n as u32));
                        }
                    }
                }
                "endcidchar" => {
                    for p in args.as_chunks::<2>().0 {
                        if let (Some(a), Some(n)) = (code(&p[0]), p[1].num()) {
                            m.ranges.push((a, a, n as u32));
                        }
                    }
                }
                _ => {}
            }
            args.clear();
        }
        m.ranges.sort_unstable();
        m
    }

    fn number(&self, code: u32) -> Option<u32> {
        let i = self.ranges.partition_point(|r| r.0 <= code);
        let r = self.ranges[..i].last().filter(|r| code <= r.1)?;
        Some(r.2 + (code - r.0))
    }

    fn text(&self, code: u32) -> Option<String> {
        self.chars.get(&code).cloned().or_else(|| self.number(code).and_then(char::from_u32).map(String::from))
    }

    /// The code at the start of `b`, and its length.
    fn code(&self, b: &[u8]) -> (u32, usize) {
        for n in 1..=b.len().min(4) {
            let v = value(&b[..n]);
            if self.lengths.iter().any(|l| l.0 == n && v >= l.1 && v <= l.2) {
                return (v, n);
            }
        }
        let n = self.lengths.iter().map(|l| l.0).min().unwrap_or(2).clamp(1, b.len());
        (value(&b[..n]), n)
    }
}

/// The character a glyph is named after.
fn glyph(name: &str) -> Option<String> {
    static NAMES: OnceLock<HashMap<&str, char>> = OnceLock::new();
    let names = NAMES.get_or_init(|| include_str!("glyphs.txt").lines().filter_map(|l| l.split_once(' ')).filter_map(|(n, c)| Some((n, char::from_u32(u32::from_str_radix(c, 16).ok()?)?))).collect());
    if let Some(c) = names.get(name) {
        return Some(c.to_string());
    }
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() {
        return Some(name.into());
    }
    // A variant: "a.sc"; a ligature: "f_t".
    let base = name.split('.').next().unwrap_or("");
    if base.len() < name.len() {
        return if base.is_empty() { None } else { glyph(base) };
    }
    if name.contains('_') {
        return name.split('_').map(glyph).collect();
    }
    let hex = |h: &str| u32::from_str_radix(h, 16).ok().and_then(char::from_u32).map(String::from);
    if let Some(h) = name.strip_prefix("uni").filter(|h| h.len() >= 4 && h.len() % 4 == 0 && h.bytes().all(|b| b.is_ascii_hexdigit())) {
        return h.as_bytes().chunks(4).map(|c| hex(std::str::from_utf8(c).ok()?)).collect();
    }
    name.strip_prefix('u').filter(|h| (4..=6).contains(&h.len())).and_then(hex)
}

const SYMBOL_CAPITAL: &str = "ΑΒΧΔΕΦΓΗΙϑΚΛΜΝΟΠΘΡΣΤΥςΩΞΨΖ";
const SYMBOL_SMALL: &str = "αβχδεφγηιϕκλμνοπθρστυϖωξψζ";

/// The upper half of Adobe's standard encoding, from 0xA1.
const STANDARD: &str = "¡¢£⁄¥ƒ§¤'“«‹›ﬁﬂ –†‡· ¶•‚„”»…‰ ¿ `´ˆ˜¯˘˙¨ ˚¸ ˝˛ˇ—                Æ ª    ŁØŒº     æ   ı  łøœß";

fn base(encoding: Option<&str>, font: &str, embedded: bool) -> Vec<Option<String>> {
    use crate::encoding::Encoding;
    let page = |n: &str| {
        let e = Encoding::named(n);
        (0..=255u8).map(|c| e.map(|e| e.decode(&[c])).filter(|s| c >= 32 && s != "\u{fffd}")).collect::<Vec<_>>()
    };
    if font.contains("Symbol") && encoding.is_none() {
        let mut v = page("windows-1252");
        for (i, (a, z)) in SYMBOL_CAPITAL.chars().zip(SYMBOL_SMALL.chars()).enumerate() {
            (v[65 + i], v[97 + i]) = (Some(a.into()), Some(z.into()));
        }
        for (c, t) in [(0x22, "∀"), (0x24, "∃"), (0x27, "∋"), (0x2a, "∗"), (0x2d, "−"), (0xa2, "′"), (0xa3, "≤"), (0xa5, "∞"), (0xab, "↔"), (0xac, "←"), (0xad, "↑"), (0xae, "→"), (0xaf, "↓"), (0xb3, "≥"), (0xb4, "×"), (0xb5, "∝"), (0xb6, "∂"), (0xb7, "•"), (0xb8, "÷"), (0xb9, "≠"), (0xba, "≡"), (0xbb, "≈"), (0xbc, "…"), (0xce, "∈"), (0xd1, "∇"), (0xd5, "∏"), (0xd6, "√"), (0xd7, "⋅"), (0xe5, "∑"), (0xf2, "∫")] {
            v[c] = Some(t.into());
        }
        return v;
    }
    match encoding {
        Some("MacRomanEncoding") => page("Mac OS Roman"),
        // A font of the file mostly has its codes as Windows does.
        Some("WinAnsiEncoding") => page("windows-1252"),
        None if embedded => page("windows-1252"),
        _ => {
            let mut v = page("windows-1252");
            (v[0x27], v[0x60]) = (Some("’".into()), Some("‘".into()));
            v[0x80..].iter_mut().for_each(|c| *c = None);
            for (i, c) in STANDARD.chars().enumerate().filter(|c| c.1 != ' ') {
                v[0xa1 + i] = Some(c.into());
            }
            v
        }
    }
}

impl Font {
    pub fn read(f: &File, d: &Dict) -> Font {
        let map = |o: Object| f.data(&o).map(|b| Map::read(&b));
        let unicode = map(f.get(d, "ToUnicode")).filter(|m| !m.chars.is_empty() || !m.ranges.is_empty());
        let encoding = f.get(d, "Encoding");
        let mut font = Font { wide: false, codes: None, unicode, simple: Vec::new(), widths: HashMap::new(), other: 0.0, plain: false };
        if f.get(d, "Subtype").name() == Some("Type0") {
            font.wide = true;
            font.plain = encoding.name().is_some_and(|n| n.starts_with("Uni") && (n.contains("UCS2") || n.contains("UTF16")));
            font.codes = map(encoding);
            let of = f.get(d, "DescendantFonts").list().first().map(|o| f.whole(o)).unwrap_or(Object::Null);
            if let Some(of) = of.dict() {
                font.other = f.get(of, "DW").num().unwrap_or(1000.0) as f32 / 1000.0;
                let w = f.get(of, "W");
                let w: Vec<Object> = w.list().iter().map(|o| f.whole(o)).collect();
                let mut i = 0;
                while i + 1 < w.len() {
                    let Some(first) = w[i].num().map(|n| n as u32) else { break };
                    match (&w[i + 1], w.get(i + 2)) {
                        (Object::List(l), _) => {
                            for (k, v) in l.iter().enumerate() {
                                font.widths.insert(first.saturating_add(k as u32), f.whole(v).num().unwrap_or(0.0) as f32 / 1000.0);
                            }
                            i += 2;
                        }
                        (Object::Num(last), Some(Object::Num(v))) => {
                            for c in first..=(*last as u32).min(first.saturating_add(0xffff)) {
                                font.widths.insert(c, *v as f32 / 1000.0);
                            }
                            i += 3;
                        }
                        _ => break,
                    }
                }
            }
            return font;
        }
        let about = f.get(d, "FontDescriptor");
        let about = about.dict().cloned().unwrap_or_default();
        let name = f.get(d, "BaseFont").name().unwrap_or("").to_string();
        let embedded = ["FontFile", "FontFile2", "FontFile3"].iter().any(|k| about.contains_key(*k));
        let (named, more) = match &encoding {
            Object::Name(n) => (Some(n.clone()), Object::Null),
            Object::Dict(e) => (f.get(e, "BaseEncoding").name().map(str::to_string), f.get(e, "Differences")),
            _ => (None, Object::Null),
        };
        font.simple = base(named.as_deref(), &name, embedded);
        if named.is_none() {
            font.built_in(&f.data(&f.get(&about, "FontFile")).unwrap_or_default());
        }
        let mut code = 0;
        for o in more.list() {
            match f.whole(o) {
                Object::Num(n) => code = n as usize,
                Object::Name(n) => {
                    if let Some(to) = font.simple.get_mut(code) {
                        // ".notdef", "g12": nothing is known of it.
                        *to = glyph(&n);
                    }
                    code += 1;
                }
                _ => {}
            }
        }
        // Type 3 fonts have units of their own.
        let unit = match f.get(d, "FontMatrix").list().first().and_then(Object::num) {
            Some(m) if f.get(d, "Subtype").name() == Some("Type3") => m as f32,
            _ => 0.001,
        };
        font.other = f.get(&about, "MissingWidth").num().unwrap_or(0.0) as f32 * 0.001;
        let first = f.get(d, "FirstChar").num().unwrap_or(0.0) as u32;
        for (i, w) in f.get(d, "Widths").list().iter().enumerate().take(256) {
            font.widths.insert(first.saturating_add(i as u32), f.whole(w).num().unwrap_or(0.0) as f32 * unit);
        }
        if font.widths.is_empty() {
            // One of the fonts every reader has: about as wide as Helvetica.
            for c in 32..=255u32 {
                let w = match font.simple[c as usize].as_ref().and_then(|s| s.chars().next()).unwrap_or(' ') {
                    _ if name.contains("Courier") => 0.6,
                    'i' | 'j' | 'l' | '\'' | '|' => 0.222,
                    ' ' | '!' | ',' | '.' | '/' | ':' | ';' | 'I' | '[' | ']' | 'f' | 't' => 0.278,
                    '(' | ')' | '-' | 'r' => 0.333,
                    'm' | 'M' | 'W' | 'w' | '%' | '@' => 0.85,
                    c if c.is_uppercase() => 0.69,
                    _ => 0.556,
                };
                font.widths.insert(c, w);
            }
        }
        font
    }

    /// `dup 65 /A put` in the readable part of a Type 1 font.
    fn built_in(&mut self, b: &[u8]) {
        let end = b.windows(5).position(|w| w == b"eexec").unwrap_or(0);
        let s = String::from_utf8_lossy(&b[..end]);
        let Some(at) = s.find("/Encoding").filter(|at| !s[*at..].starts_with("/Encoding StandardEncoding")) else { return };
        let mut w = s[at..].split_whitespace().peekable();
        let mut any = false;
        while let Some(x) = w.next() {
            if x == "def" && any {
                break;
            }
            if x != "dup" {
                continue;
            }
            // "65/A" stands for "65 /A", too.
            let Some(n) = w.next() else { break };
            let (n, name) = match n.split_once('/') {
                Some((n, name)) => (n, name),
                None => (n, w.peek().map_or("", |n| n.trim_start_matches('/'))),
            };
            if let Some(to) = n.parse::<usize>().ok().and_then(|n| self.simple.get_mut(n)) {
                *to = glyph(name);
                any = true;
            }
        }
    }

    /// False: every letter is given the same width, as the file has none.
    pub fn measured(&self) -> bool {
        !self.wide || !self.widths.is_empty()
    }

    pub fn glyphs(&self, b: &[u8]) -> Vec<Glyph> {
        let (mut out, mut at) = (Vec::with_capacity(b.len()), 0);
        while at < b.len() {
            let (code, n) = match &self.codes {
                _ if !self.wide => (b[at] as u32, 1),
                Some(m) if !m.lengths.is_empty() => m.code(&b[at..]),
                _ => (value(&b[at..(at + 2).min(b.len())]), 2),
            };
            let cid = self.codes.as_ref().and_then(|m| m.number(code)).unwrap_or(code);
            let text = self.unicode.as_ref().and_then(|m| m.text(code)).or_else(|| match self.wide {
                true if self.plain => char::from_u32(code).map(String::from),
                true => None,
                false => self.simple.get(code as usize).cloned().flatten(),
            });
            let text = text.unwrap_or_else(|| if code == 32 || code == 3 && self.wide { " ".into() } else { String::new() });
            out.push(Glyph { text, width: self.widths.get(&cid).copied().unwrap_or(self.other), space: n == 1 && code == 32 });
            at += n;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for (n, t) in [("ohungarumlaut", "ő"), ("A", "A"), ("a.sc", "a"), ("f_f_i", "ﬃ"), ("f_t", "ft"), ("uni01510061", "őa"), ("u1F600", "😀"), ("afii10017", "А"), ("Udieresis", "Ü"), ("space", " ")] {
            assert_eq!(glyph(n).as_deref(), Some(t), "{n}");
        }
        assert_eq!((glyph(".notdef"), glyph("g12"), glyph("")), (None, None, None));
    }

    #[test]
    fn maps() {
        let m = Map::read(b"1 begincodespacerange <00> <7f> <8000> <ffff> endcodespacerange 2 beginbfchar <01> <00660069> <8001> <D83DDE00> endbfchar 2 beginbfrange <10> <12> <0041> <20> <21> [<0151> <0171>] endbfrange");
        assert_eq!([1, 0x8001, 0x11, 0x21, 0x30].map(|c| m.text(c)), [Some("fi".into()), Some("😀".into()), Some("B".into()), Some("ű".into()), None]);
        assert_eq!((m.code(&[0x10, 0x20]), m.code(&[0x80, 0x01])), ((0x10, 1), (0x8001, 2)));
    }

    #[test]
    fn standard_encoding() {
        let v = base(None, "Times-Roman", false);
        let at = |c: usize| v[c].as_deref().unwrap_or("");
        assert_eq!([0x27, 0xa1, 0xae, 0xb7, 0xd0, 0xe1, 0xe8, 0xf1, 0xfb].map(at), ["’", "¡", "ﬁ", "•", "—", "Æ", "Ł", "æ", "ß"]);
    }
}
