//! Bytes to text: which encoding a file is in, and the tables of the single-byte ones.

use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// Of `pages()`.
    Page(usize),
}

struct Page {
    name: &'static str,
    /// Bytes from 0x80 on.
    high: [char; 128],
}

fn pages() -> &'static [Page] {
    static P: OnceLock<Vec<Page>> = OnceLock::new();
    P.get_or_init(|| {
        let lines = include_str!("codepages.txt").lines().filter(|l| !l.starts_with('#'));
        let code = |h: &str| u32::from_str_radix(h, 16).ok().and_then(char::from_u32).unwrap_or(char::REPLACEMENT_CHARACTER);
        lines
            .filter_map(|l| l.split_once(" = "))
            .map(|(name, codes)| {
                let mut high = [char::REPLACEMENT_CHARACTER; 128];
                high.iter_mut().zip(codes.split(' ')).for_each(|(to, h)| *to = code(h));
                Page { name, high }
            })
            .collect()
    })
}

impl Encoding {
    pub fn all() -> impl Iterator<Item = Encoding> {
        [Encoding::Utf8, Encoding::Utf16Le, Encoding::Utf16Be].into_iter().chain((0..pages().len()).map(Encoding::Page))
    }

    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Page(i) => pages().get(i).map_or("", |p| p.name),
        }
    }

    pub fn named(name: &str) -> Option<Encoding> {
        Encoding::all().find(|e| e.name().eq_ignore_ascii_case(name))
    }

    /// Text without its byte order mark.
    pub fn read(self, b: &[u8]) -> String {
        match self {
            Encoding::Utf8 => String::from_utf8_lossy(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b)).into_owned(),
            Encoding::Utf16Le | Encoding::Utf16Be => {
                let unit = |c: &[u8; 2]| if self == Encoding::Utf16Le { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) };
                let units = b.as_chunks::<2>().0.iter().map(unit);
                char::decode_utf16(units.skip_while(|u| *u == 0xfeff)).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
            }
            Encoding::Page(i) => match pages().get(i) {
                Some(p) => b.iter().map(|c| if *c < 0x80 { *c as char } else { p.high[*c as usize - 0x80] }).collect(),
                None => String::new(),
            },
        }
    }

    /// The bytes of `s`, with a byte order mark if asked for and there is one. None: a character it does not have.
    pub fn write(self, s: &str, mark: bool) -> Option<Vec<u8>> {
        let units = |f: fn(u16) -> [u8; 2]| mark.then_some(0xfeff).into_iter().chain(s.encode_utf16()).flat_map(f).collect();
        match self {
            Encoding::Utf8 => Some([if mark { &b"\xef\xbb\xbf"[..] } else { b"" }, s.as_bytes()].concat()),
            Encoding::Utf16Le => Some(units(u16::to_le_bytes)),
            Encoding::Utf16Be => Some(units(u16::to_be_bytes)),
            Encoding::Page(i) => {
                let high = &pages().get(i)?.high;
                let byte = |c: char| if c.is_ascii() { Some(c as u8) } else { high.iter().position(|h| *h == c && c != char::REPLACEMENT_CHARACTER).map(|k| 0x80 + k as u8) };
                s.chars().map(byte).collect()
            }
        }
    }

    /// `read`, its lines ended by '\n' alone. NUL becomes a space.
    pub fn decode(self, b: &[u8]) -> String {
        let s = self.read(b);
        if !s.contains(['\r', '\0']) {
            return s;
        }
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => {
                    chars.next_if_eq(&'\n');
                    out.push('\n');
                }
                '\0' => out.push(' '),
                c => out.push(c),
            }
        }
        out
    }
}

/// How much of a file is looked at.
const SAMPLE: usize = 256 << 10;

/// The encoding of a file that starts with `b`; None: not text.
pub fn detect(b: &[u8]) -> Option<Encoding> {
    let whole = b.len() <= SAMPLE;
    let b = &b[..b.len().min(SAMPLE)];
    if b.starts_with(b"\xef\xbb\xbf") {
        return Some(Encoding::Utf8);
    }
    if b.starts_with(b"\xff\xfe") && !b.starts_with(b"\xff\xfe\0\0") {
        return Some(Encoding::Utf16Le);
    }
    if b.starts_with(b"\xfe\xff") {
        return Some(Encoding::Utf16Be);
    }
    if b.contains(&0) {
        return wide(b);
    }
    // Form feed, escape (colours of a terminal) and the DOS end mark belong to texts.
    let odd = b.iter().filter(|c| **c < 0x20 && !matches!(c, b'\t' | b'\n' | b'\r' | 0x0c | 0x1b | 0x1a | 0x08)).count();
    if odd * 200 > b.len() {
        return None;
    }
    match std::str::from_utf8(b) {
        Ok(_) => Some(Encoding::Utf8),
        // Cut in the middle of a character.
        Err(e) if !whole && e.error_len().is_none() => Some(Encoding::Utf8),
        // In CP437 art nearly every byte is high; in random bytes control characters were.
        Err(_) => Some(guess(b, &system())),
    }
}

/// The same for a file whose name says it is a text: gaps of zeros, as a crash leaves in a log, are no objection.
pub fn detect_listed(b: &[u8]) -> Option<Encoding> {
    detect(b).or_else(|| {
        let rest: Vec<u8> = b.iter().take(SAMPLE).copied().filter(|c| *c != 0).collect();
        detect(&rest).filter(|_| !rest.is_empty())
    })
}

/// UTF-16 without a mark: every second byte of Latin text is zero, and nothing is a control character.
fn wide(b: &[u8]) -> Option<Encoding> {
    let (mut zero, mut n) = ([0usize; 2], 0);
    for c in b.as_chunks::<2>().0 {
        n += 1;
        zero[0] += (c[0] == 0) as usize;
        zero[1] += (c[1] == 0) as usize;
    }
    let (e, hit, miss) = if zero[1] > zero[0] { (Encoding::Utf16Le, zero[1], zero[0]) } else { (Encoding::Utf16Be, zero[0], zero[1]) };
    if n < 2 || hit * 10 < n * 4 || miss * 100 > n {
        return None;
    }
    let s = e.decode(&b[..b.len() & !1]);
    let bad = s.chars().filter(|c| (c.is_control() && !c.is_whitespace()) || *c == char::REPLACEMENT_CHARACTER).count();
    (bad * 50 <= s.len()).then_some(e)
}

/// The one of `from` (the likelier first) whose reading looks most like words or line drawing.
fn guess(b: &[u8], from: &[Encoding]) -> Encoding {
    let score = |e: &Encoding| {
        let Encoding::Page(i) = e else { return 0i64 };
        let high = &pages()[*i].high;
        let char_at = |at: Option<usize>| at.and_then(|at| b.get(at)).map_or(' ', |c| if *c < 0x80 { *c as char } else { high[*c as usize - 0x80] });
        let boxes = |c: char| ('\u{2500}'..='\u{259f}').contains(&c);
        let mut sum = 0;
        for (i, _) in b.iter().enumerate().filter(|x| *x.1 >= 0x80) {
            let (before, c, after) = (char_at(i.checked_sub(1)), char_at(Some(i)), char_at(Some(i + 1)));
            sum += if c.is_alphabetic() {
                let inside = before.is_alphabetic() || after.is_alphabetic();
                // "szõlÕ": a capital behind a small letter.
                if before.is_lowercase() && c.is_uppercase() { -2 } else if inside { 2 } else { 0 }
            } else if boxes(c) {
                if boxes(before) || boxes(after) { 3 } else { -2 }
            } else if c == char::REPLACEMENT_CHARACTER || c.is_control() {
                -4
            } else if before.is_alphabetic() && after.is_alphabetic() {
                if c == '\u{2019}' { 2 } else { -2 }
            } else if ('\u{2013}'..='\u{2026}').contains(&c) {
                // Dashes and quotes, where they belong.
                3
            } else {
                0
            };
        }
        sum
    };
    let mut best = (i64::MIN, from[0]);
    for e in from {
        let s = score(e);
        if s > best.0 {
            best = (s, *e);
        }
    }
    best.1
}

/// The code pages of the system: of its windows, then of its console.
fn system() -> [Encoding; 2] {
    let (ansi, oem) = system_pages();
    let page = |names: [String; 2], other: &str| names.iter().chain([&other.to_string()]).find_map(|n| Encoding::named(n)).unwrap_or(Encoding::Utf8);
    [page([format!("windows-{ansi}"), format!("CP{ansi}")], "windows-1252"), page([format!("CP{oem}"), format!("windows-{oem}")], "CP437")]
}

#[cfg(windows)]
fn system_pages() -> (u32, u32) {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetACP() -> u32;
        fn GetOEMCP() -> u32;
    }
    // SAFETY: no arguments, no state.
    unsafe { (GetACP(), GetOEMCP()) }
}

/// What Windows would use in the language of the session.
#[cfg(not(windows))]
fn system_pages() -> (u32, u32) {
    let lang = ["LC_ALL", "LC_CTYPE", "LANG"].iter().filter_map(|v| std::env::var(v).ok()).find(|v| !v.is_empty()).unwrap_or_default();
    match lang.get(..2).unwrap_or("") {
        "hu" | "pl" | "cs" | "sk" | "ro" | "sl" | "hr" | "bs" | "sq" => (1250, 852),
        "ru" | "uk" | "be" | "bg" | "mk" | "sr" => (1251, 866),
        "el" => (1253, 737),
        "tr" | "az" => (1254, 857),
        "he" => (1255, 862),
        "lt" | "lv" | "et" => (1257, 775),
        "en" => (1252, 437),
        _ => (1252, 850),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(n: &str) -> Encoding {
        Encoding::named(n).unwrap()
    }

    fn bytes(s: &str, e: Encoding) -> Vec<u8> {
        e.write(s, false).unwrap()
    }

    #[test]
    fn what_is_written_is_read_back() {
        for e in Encoding::all() {
            let s = if e.name() == "windows-1250" || !matches!(e, Encoding::Page(_)) { "árvíztűrő\r\nx" } else { "plain\r\nx" };
            assert_eq!(e.read(&e.write(s, false).unwrap()), s, "{}", e.name());
        }
        assert_eq!(Encoding::Utf8.write("x", true).unwrap(), b"\xef\xbb\xbfx");
        assert_eq!(Encoding::Utf16Le.write("x", true).unwrap(), b"\xff\xfex\0");
        assert_eq!((page("windows-1252").write("ő", false), page("windows-1252").write("\u{fffd}", false)), (None, None));
    }

    #[test]
    fn tables() {
        assert_eq!(pages().len(), 27);
        assert_eq!(page("windows-1250").decode(b"\xe1rv\xedzt\xfbr\xf5 t\xfck\xf6r"), "árvíztűrő tükör");
        assert_eq!(page("CP852").decode(b"\xa0rv\xa1zt\xfbr\x8b"), "árvíztűrő");
        assert_eq!(page("KOI8-R").decode(b"\xd0\xd2\xc9\xd7\xc5\xd4"), "привет");
    }

    #[test]
    fn unicode() {
        assert_eq!(detect("árvíz".as_bytes()), Some(Encoding::Utf8));
        assert_eq!(detect(b"\xef\xbb\xbfx"), Some(Encoding::Utf8));
        assert_eq!(Encoding::Utf8.decode(b"\xef\xbb\xbfa\r\nb\rc\n"), "a\nb\nc\n");
        let w: Vec<u8> = "echo árvíz\r\nx".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(detect(&w), Some(Encoding::Utf16Le));
        assert_eq!(Encoding::Utf16Le.decode(&w), "echo árvíz\nx");
        let w: Vec<u8> = "echo".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(detect(&w), Some(Encoding::Utf16Be));
        assert_eq!(detect(b""), Some(Encoding::Utf8));
        // A character of three bytes across the end of the sample.
        let long = "a".repeat(SAMPLE - 1) + "€€";
        assert_eq!(detect(long.as_bytes()), Some(Encoding::Utf8));
    }

    #[test]
    fn binaries_are_no_text() {
        assert_eq!(detect(b"MZ\x90\0\x03\0\0\0\x04\0\0\0\xff\xff\0\0\xb8"), None);
        assert_eq!(detect(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), None);
        let mut x = 1u32;
        let noise: Vec<u8> = std::iter::repeat_with(|| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; (x as u8).max(1) }).take(4000).collect();
        assert_eq!(detect(&noise), None);
    }

    #[test]
    fn windows_or_console() {
        let from = [page("windows-1250"), page("CP852")];
        for s in ["Árvíztűrő tükörfúrógép", "echo Nem található a fájl: őrült", "Příliš žluťoučký kůň"] {
            for e in from {
                assert_eq!(guess(&bytes(s, e), &from), e, "{s} {}", e.name());
            }
        }
        let art = bytes("╔══════╗\n║ nfo  ║\n╚══════╝", page("CP437"));
        assert_eq!(guess(&art, &[page("windows-1252"), page("CP437")]), page("CP437"));
        assert_eq!(guess(b"\x93quoted\x94 \x96 it\x92s", &[page("windows-1252"), page("CP437")]), page("windows-1252"));
    }
}
