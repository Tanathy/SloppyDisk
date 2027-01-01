//! The text of PDF files. They have no lines or words, only characters at places: lines are
//! put together in the order of the page's drawing.

mod crypt;
mod font;
mod object;

use super::{Fault, BAD};
use font::Font;
use object::{Dict, File, Lexer, Object};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Nothing but pictures in it: a scanned page.
pub const EMPTY: Fault = "text_no_text";

pub fn read(b: &[u8]) -> Result<String, Fault> {
    let f = File::open(b)?;
    let root = f.get(&f.trailer, "Root");
    let mut pages = Vec::new();
    collect(&f, &f.get(root.dict().ok_or(BAD)?, "Pages"), &Object::Null, &mut pages, &mut Default::default(), 0);
    if pages.is_empty() {
        return Err(BAD);
    }
    let mut r = Reader { f: &f, fonts: HashMap::new(), runs: Vec::new(), steps: 0 };
    let (mut out, mut any) = (String::new(), false);
    for (i, (page, resources)) in pages.iter().enumerate() {
        if crate::load::stale() {
            break;
        }
        let text = r.page(page, resources);
        if i > 0 {
            out.push_str(&format!("\n———— {} ————\n\n", i + 1));
        }
        any |= !text.trim().is_empty();
        out.push_str(&text);
    }
    if any { Ok(out) } else { Err(EMPTY) }
}

/// The pages under `node` in order, each with the resources it inherits.
fn collect(f: &File, node: &Object, resources: &Object, out: &mut Vec<(Rc<Dict>, Object)>, seen: &mut HashSet<u32>, depth: usize) {
    let Some(d) = node.dict() else { return };
    if depth > 40 || out.len() > 100_000 {
        return;
    }
    let own = f.get(d, "Resources");
    let resources = if own == Object::Null { resources } else { &own };
    match f.get(d, "Kids") {
        Object::List(kids) => {
            for k in &kids {
                // A tree that holds itself has no end.
                if matches!(k, Object::Ref(n, _) if !seen.insert(*n)) {
                    continue;
                }
                collect(f, &f.whole(k), resources, out, seen, depth + 1);
            }
        }
        _ => out.push((d.clone(), resources.clone())),
    }
}

type Matrix = [f32; 6];
const SAME: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// First `a`, then `b`.
fn times(a: &Matrix, b: &Matrix) -> Matrix {
    [a[0] * b[0] + a[1] * b[2], a[0] * b[1] + a[1] * b[3], a[2] * b[0] + a[3] * b[2], a[2] * b[1] + a[3] * b[3], a[4] * b[0] + a[5] * b[2] + b[4], a[4] * b[1] + a[5] * b[3] + b[5]]
}

#[derive(Clone)]
struct State {
    to_page: Matrix,
    font: Option<Rc<Font>>,
    size: f32,
    between: f32,
    words: f32,
    /// 1: as wide as the font says.
    stretch: f32,
    leading: f32,
    rise: f32,
}

/// Characters in a row, with gaps of no more than a space.
struct Run {
    text: String,
    /// Along the direction of the text, and across it (down).
    from: f32,
    to: f32,
    y: f32,
    size: f32,
    /// Degrees.
    turn: i32,
}

struct Reader<'a> {
    f: &'a File<'a>,
    fonts: HashMap<(usize, String), Rc<Font>>,
    runs: Vec<Run>,
    /// Operators of the page so far: a small file can ask for endless work.
    steps: usize,
}

const MAX_STEPS: usize = 20_000_000;

impl Reader<'_> {
    fn page(&mut self, page: &Dict, resources: &Object) -> String {
        let mut b = Vec::new();
        match self.f.get(page, "Contents") {
            Object::List(l) => {
                for o in &l {
                    b.extend(self.f.data(&self.f.whole(o)).unwrap_or_default());
                    b.push(b'\n');
                }
            }
            o => b = self.f.data(&o).unwrap_or_default(),
        }
        self.runs.clear();
        self.steps = 0;
        let s = State { to_page: SAME, font: None, size: 1.0, between: 0.0, words: 0.0, stretch: 1.0, leading: 0.0, rise: 0.0 };
        let none = Rc::new(Dict::new());
        self.draw(&b, resources.dict().unwrap_or(&none), s, 0);
        lines(&self.runs)
    }

    fn font(&mut self, resources: &Rc<Dict>, name: &str) -> Option<Rc<Font>> {
        let fonts = self.f.get(resources, "Font");
        let fonts = fonts.dict()?;
        // The same object has the same font on every page.
        let key = match fonts.get(name)? {
            Object::Ref(n, _) => (*n as usize, String::new()),
            _ => (Rc::as_ptr(fonts) as usize, name.to_string()),
        };
        if let Some(f) = self.fonts.get(&key) {
            return Some(f.clone());
        }
        let d = self.f.get(fonts, name);
        let font = Rc::new(Font::read(self.f, d.dict()?));
        // A font written into the page itself has no number that stays.
        if key.1.is_empty() {
            self.fonts.insert(key, font.clone());
        }
        Some(font)
    }

    fn draw(&mut self, b: &[u8], resources: &Rc<Dict>, mut s: State, depth: usize) {
        let (mut l, mut args, mut kept) = (Lexer::new(b, 0), Vec::new(), Vec::new());
        let (mut line, mut at) = (SAME, SAME);
        while let Some(o) = l.next(0) {
            let Object::Word(w) = &o else {
                if args.len() < 4096 {
                    args.push(o);
                }
                continue;
            };
            self.steps += 1;
            if self.steps > MAX_STEPS {
                return;
            }
            let n = |i: usize| args.get(i).and_then(Object::num).unwrap_or(0.0) as f32;
            let matrix = || [n(0), n(1), n(2), n(3), n(4), n(5)];
            let mut show = None;
            match &w[..] {
                "q" if kept.len() < 1000 => kept.push(s.clone()),
                "Q" => s = kept.pop().unwrap_or(s),
                "cm" => s.to_page = times(&matrix(), &s.to_page),
                "BT" => (line, at) = (SAME, SAME),
                "Tc" => s.between = n(0),
                "Tw" => s.words = n(0),
                "Tz" => s.stretch = n(0) / 100.0,
                "TL" => s.leading = n(0),
                "Ts" => s.rise = n(0),
                "Tf" => {
                    s.font = args.first().and_then(Object::name).and_then(|f| self.font(resources, f));
                    s.size = n(1);
                }
                "Td" | "TD" => {
                    if w == "TD" {
                        s.leading = -n(1);
                    }
                    line = times(&[1.0, 0.0, 0.0, 1.0, n(0), n(1)], &line);
                    at = line;
                }
                "Tm" => {
                    line = matrix();
                    at = line;
                }
                "T*" | "'" | "\"" => {
                    if w == "\"" {
                        (s.words, s.between) = (n(0), n(1));
                    }
                    line = times(&[1.0, 0.0, 0.0, 1.0, 0.0, -s.leading], &line);
                    at = line;
                    if w != "T*" {
                        show = args.last();
                    }
                }
                "Tj" | "TJ" => show = args.last(),
                // A picture in the page: its data is no text.
                "ID" => l.at = end_of_picture(b, l.at),
                "Do" if depth < 12 => {
                    let all = self.f.get(resources, "XObject");
                    let o = all.dict().zip(args.first().and_then(Object::name)).map_or(Object::Null, |(x, n)| self.f.get(x, n));
                    if let Some(d) = o.dict().filter(|d| d.get("Subtype").and_then(Object::name) == Some("Form")) {
                        let m: Vec<f32> = self.f.get(d, "Matrix").list().iter().filter_map(Object::num).map(|n| n as f32).collect();
                        let mut inner = s.clone();
                        if let Ok(m) = Matrix::try_from(m) {
                            inner.to_page = times(&m, &s.to_page);
                        }
                        let own = self.f.get(d, "Resources");
                        if let Some(b) = self.f.data(&o) {
                            self.draw(&b, own.dict().unwrap_or(resources), inner, depth + 1);
                        }
                    }
                }
                _ => {}
            }
            match show {
                Some(Object::Text(t)) => self.show(&s, &mut at, t),
                Some(Object::List(l)) => {
                    for o in l {
                        match o {
                            Object::Text(t) => self.show(&s, &mut at, t),
                            Object::Num(k) => at = times(&[1.0, 0.0, 0.0, 1.0, -*k as f32 / 1000.0 * s.size * s.stretch, 0.0], &at),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            args.clear();
        }
    }

    fn show(&mut self, s: &State, at: &mut Matrix, b: &[u8]) {
        let Some(font) = s.font.clone() else { return };
        for g in font.glyphs(b) {
            let m = times(at, &s.to_page);
            let wide = g.width * s.size * s.stretch;
            let scale = m[0].hypot(m[1]);
            let step = wide + (s.between + if g.space { s.words } else { 0.0 }) * s.stretch;
            *at = times(&[1.0, 0.0, 0.0, 1.0, step, 0.0], at);
            if g.text.is_empty() || !scale.is_finite() || scale == 0.0 {
                continue;
            }
            // Turned so that the text runs to the right.
            let (cos, sin) = (m[0] / scale, m[1] / scale);
            let (px, py) = (m[4] + s.rise * m[2], m[5] + s.rise * m[3]);
            let (x, y) = (px * cos + py * sin, px * sin - py * cos);
            let mut text = String::new();
            letters(&g.text, &mut text);
            let size = (s.size * m[2].hypot(m[3])).abs().max(0.1);
            let turn = sin.atan2(cos).to_degrees().round() as i32;
            self.put(Run { text, from: x, to: x + wide * scale, y, size, turn }, font.measured());
        }
    }

    /// `measured`: the width is that of the letters, not a guess that can be far too wide.
    fn put(&mut self, new: Run, measured: bool) {
        if let Some(r) = self.runs.last_mut().filter(|r| r.turn == new.turn && (r.y - new.y).abs() < new.size.max(r.size) * 0.35) {
            let gap = (new.from - r.to) / new.size;
            // Between letters a little; a space is a fifth of the size and more.
            if gap > if measured { -0.5 } else { -1.2 } && gap < 1.2 {
                if gap > 0.17 && !r.text.ends_with(' ') && new.text != " " {
                    r.text.push(' ');
                }
                r.text += &new.text;
                r.to = if measured { new.to.max(r.to) } else { new.to };
                r.size = r.size.max(new.size);
                return;
            }
        }
        if !new.text.trim().is_empty() {
            self.runs.push(new);
        }
    }
}

/// Without ligatures, so that words are found.
fn letters(s: &str, to: &mut String) {
    for c in s.chars() {
        match c {
            '\u{fb00}' => to.push_str("ff"),
            '\u{fb01}' => to.push_str("fi"),
            '\u{fb02}' => to.push_str("fl"),
            '\u{fb03}' => to.push_str("ffi"),
            '\u{fb04}' => to.push_str("ffl"),
            '\u{a0}' => to.push(' '),
            '\u{ad}' => to.push('-'),
            c if c.is_control() => {}
            c => to.push(c),
        }
    }
}

/// Behind the `EI` of a picture in the page.
fn end_of_picture(b: &[u8], from: usize) -> usize {
    let blank = |c: Option<&u8>| c.is_none_or(|c| c.is_ascii_whitespace() || *c == 0);
    let mut at = from + 1;
    while let Some(i) = b.get(at..).and_then(|b| b.windows(2).position(|w| w == b"EI")) {
        at += i + 2;
        // The same two letters in the data are followed by more of it.
        let next = &b[at..(at + 12).min(b.len())];
        if blank(b.get(at - 3)) && blank(b.get(at)) && next.iter().all(|c| matches!(c, b'\t' | b'\n' | b'\r' | b' '..=b'~')) {
            return at;
        }
    }
    b.len()
}

/// Runs as lines of text.
fn lines(runs: &[Run]) -> String {
    let mut out = String::new();
    let mut last: Option<&Run> = None;
    for r in runs {
        if let Some(l) = last {
            let size = r.size.max(l.size);
            let same = r.turn == l.turn && (r.y - l.y).abs() < size * 0.35;
            if same && r.text == l.text && (r.from - l.from).abs() < size * 0.3 {
                // Drawn twice, to look bold.
                continue;
            }
            if same && r.from >= l.to - size * 0.5 {
                out.push_str("  ");
            } else {
                trim(&mut out);
                out.push('\n');
                // More than a line and a half down, or up again: another paragraph.
                if r.turn == l.turn && !(-size * 0.5..size * 1.9).contains(&(r.y - l.y)) {
                    out.push('\n');
                }
            }
        }
        out.push_str(&r.text);
        last = Some(r);
    }
    trim(&mut out);
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn trim(s: &mut String) {
    s.truncate(s.trim_end_matches(' ').len());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::LOCKED;

    /// A file of these objects, numbered from 1; the first is the catalog.
    fn file(objects: &[&[u8]], table: bool, trailer: &str) -> Vec<u8> {
        let mut b = b"%PDF-1.4\n".to_vec();
        let mut at = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            at.push(b.len());
            b.extend(format!("{} 0 obj\n", i + 1).bytes());
            b.extend(*o);
            b.extend(b"\nendobj\n");
        }
        let xref = b.len();
        if table {
            b.extend(format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1).bytes());
            at.iter().for_each(|a| b.extend(format!("{a:010} 00000 n \n").bytes()));
        }
        b.extend(format!("trailer\n<</Root 1 0 R{trailer}>>\nstartxref\n{xref}\n%%EOF").bytes());
        b
    }

    fn stream(b: &[u8]) -> Vec<u8> {
        [format!("<</Length {}>>\nstream\n", b.len()).as_bytes(), b, b"\nendstream"].concat()
    }

    const PAGES: [&[u8]; 4] = [
        b"<</Type/Catalog/Pages 2 0 R>>",
        b"<</Kids[3 0 R]/Resources<</Font<</F 4 0 R>>>>>>",
        b"<</Type/Page/Contents 5 0 R>>",
        b"<</Type/Font/Subtype/Type1/BaseFont/Courier/Encoding<</Differences[1/ohungarumlaut/fi]>>>>",
    ];

    #[test]
    fn text_of_a_page() {
        let c = stream(b"BT /F 10 Tf 50 700 Td (Els\\001) Tj [(\\002)-50(x) -400 (sz\\363)] TJ 0 -12 Td (sor) Tj 0 -40 Td (Uj) Tj 200 0 Td (oszlop) Tj ET BI /W 1 ID \x01(EI( EI q 0 1 -1 0 0 0 cm BT /F 10 Tf 5 5 Td (turned) Tj ET Q");
        let objects = [&PAGES[..], &[&c[..]]].concat();
        let want = "Elsőfix sz\nsor\n\nUj  oszlop\nturned\n";
        assert_eq!(read(&file(&objects, true, "")).unwrap(), want);
        // Without a table, and with a wrong one, all objects are searched for.
        assert_eq!(read(&file(&objects, false, "")).unwrap(), want);
        let mut moved = b"junk\n".to_vec();
        moved.extend(file(&objects, true, ""));
        assert_eq!(read(&moved).unwrap(), want);
    }

    #[test]
    fn a_font_without_widths() {
        let font = b"<< /Type /Font /Subtype /Type0 /Encoding /UniGB-UCS2-H /DescendantFonts [<< /Subtype /CIDFontType2 >>] >>";
        let mut c = b"BT /F 10 Tf 50 700 Td ".to_vec();
        for (t, step) in [("006b", "4.9"), ("0069", "2.2"), ("0073", "5"), ("0020", "2.8"), ("006d", "8.5"), ("0061", "5")] {
            c.extend(format!("<{t}> Tj {step} 0 Td ").bytes());
        }
        c.extend(b"ET");
        let c = stream(&c);
        let mut objects = [&PAGES[..], &[&c[..]]].concat();
        objects[3] = font;
        assert_eq!(read(&file(&objects, true, "")).unwrap(), "kis ma\n");
    }

    #[test]
    fn nothing_to_read() {
        let c = stream(b"q Q");
        let objects = [&PAGES[..], &[&c[..]]].concat();
        assert_eq!(read(&file(&objects, true, "")), Err(EMPTY));
        assert_eq!(read(b"%PDF-1.4 nothing"), Err(BAD));
        let locked = "/ID[(x)]/Encrypt<</Filter/Standard/V 1/R 2/P -4/O(00000000000000000000000000000000)/U(00000000000000000000000000000000)>>";
        assert_eq!(read(&file(&objects, true, locked)), Err(LOCKED));
    }

    /// A page tree and a form that hold themselves, and every beginning of a file.
    #[test]
    fn hostile() {
        let c = stream(b"/X Do /X Do");
        let form: &[u8] = b"<</Subtype/Form/Length 6 0 R>>\nstream\n/X Do /X Do\nendstream";
        let objects: [&[u8]; 6] = [b"<</Type/Catalog/Pages 2 0 R>>", b"<</Kids[2 0 R 3 0 R 2 0 R]>>", b"<</Contents 4 0 R/Resources<</XObject<</X 5 0 R>>>>>>", &c, form, b"6 0 R"];
        let b = file(&objects, true, "");
        let _ = read(&b);
        let c = stream(b"BT /F 10 Tf (a) Tj ET");
        let b = file(&[&PAGES[..], &[&c[..]]].concat(), true, "");
        for n in 5..b.len() {
            let _ = read(&b[..n]);
        }
    }
}
