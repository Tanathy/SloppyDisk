//! Colours for source code, by the rules in `syntax.ini`: a line at a time, with what goes
//! on over its end (a comment, a string) as a number.

use guirust::geom::Color;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

const KINDS: [&str; 9] = ["comment", "string", "number", "keyword", "type", "func", "key", "meta", "name"];
const STRING: u8 = 1;
const NUMBER: u8 = 2;
const KEYWORD: u8 = 3;
const TYPE: u8 = 4;
const FUNC: u8 = 5;
const KEY: u8 = 6;

struct Span {
    kind: u8,
    open: String,
    /// None: the end of the line.
    close: Option<String>,
    escape: Option<char>,
    multi: bool,
    nest: bool,
    start: bool,
    col0: bool,
    word: bool,
}

#[derive(Default)]
pub struct Language {
    name: String,
    files: Vec<String>,
    names: Vec<String>,
    spans: Vec<Span>,
    words: HashMap<String, u8>,
    sigils: Vec<(u8, char)>,
    /// Tags with another language between them, and its name.
    embeds: Vec<(String, String)>,
    linekey: Vec<char>,
    key: Vec<char>,
    ident: Vec<char>,
    func: bool,
    caps: bool,
    nocase: bool,
    markup: bool,
}

struct Rules {
    colors: [(Color, Color); KINDS.len()],
    languages: Vec<Language>,
}

fn kind(name: &str) -> Option<u8> {
    KINDS.iter().position(|k| *k == name).map(|k| k as u8)
}

fn rules() -> &'static Rules {
    static R: OnceLock<Rules> = OnceLock::new();
    R.get_or_init(|| {
        let mut r = Rules { colors: [(Color::WHITE, Color::BLACK); KINDS.len()], languages: Vec::new() };
        for l in include_str!("syntax.ini").lines().filter(|l| !l.starts_with('#')) {
            if let Some(name) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                r.languages.push(Language { name: name.into(), ..Language::default() });
                continue;
            }
            let (Some((k, v)), Some(to)) = (l.split_once(" ="), r.languages.last_mut()) else { continue };
            let mut w = v.split_whitespace();
            if to.name == "colors" {
                let mut color = || w.next().and_then(|h| u32::from_str_radix(h, 16).ok()).map(|v| Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
                if let (Some(k), Some(dark), Some(light)) = (kind(k), color(), color()) {
                    r.colors[k as usize] = (dark, light);
                }
                continue;
            }
            to.read(k, &mut w);
        }
        r.languages.retain(|l| l.name != "colors");
        for l in &mut r.languages {
            // The longest start first: `"""` before `"`.
            l.spans.sort_by_key(|s| std::cmp::Reverse(s.open.len()));
        }
        r
    })
}

/// The colour of a kind; `dark`: on a dark page.
pub fn color(kind: u8, dark: bool) -> Color {
    let c = rules().colors[kind as usize % KINDS.len()];
    if dark { c.0 } else { c.1 }
}

/// Style classes of `html`.
pub fn css(dark: bool) -> String {
    (0..KINDS.len() as u8).map(|k| (k, color(k, dark))).map(|(k, c)| format!(".c{k} {{ color: #{:02x}{:02x}{:02x}; }}\n", c.r, c.g, c.b)).collect()
}

/// Every extension and file name with rules.
pub fn files() -> impl Iterator<Item = &'static str> {
    rules().languages.iter().flat_map(|l| &l.files).map(String::as_str)
}

impl Language {
    fn read<'a>(&mut self, k: &str, w: &mut dyn Iterator<Item = &'a str>) {
        let chars = |w: &mut dyn Iterator<Item = &'a str>| w.filter_map(|c| c.chars().next()).collect();
        match k {
            "files" => self.files = w.map(str::to_string).collect(),
            "names" => self.names = w.map(str::to_string).collect(),
            "span" => {
                let (Some(kind), Some(open), Some(close), Some(escape)) = (w.next().and_then(kind), w.next(), w.next(), w.next()) else { return };
                let flags: Vec<&str> = w.collect();
                let on = |f: &str| flags.contains(&f);
                self.spans.push(Span {
                    kind,
                    open: open.into(),
                    close: (close != "EOL").then(|| close.into()),
                    escape: escape.chars().next().filter(|_| escape != "-"),
                    multi: on("multi"),
                    nest: on("nest"),
                    start: on("start"),
                    col0: on("col0"),
                    word: on("word"),
                });
            }
            "keyword" => self.words.extend(w.map(|w| (w.to_string(), KEYWORD))),
            "type" => self.words.extend(w.map(|w| (w.to_string(), TYPE))),
            "const" => self.words.extend(w.map(|w| (w.to_string(), NUMBER))),
            "sigil" => self.sigils.extend(w.next().and_then(kind).zip(w.next().and_then(|c| c.chars().next()))),
            "embed" => self.embeds.extend(w.next().zip(w.next()).map(|(t, l)| (t.to_string(), l.to_string()))),
            "linekey" => self.linekey = chars(w),
            "key" => self.key = chars(w),
            "ident" => self.ident = chars(w),
            "on" => w.for_each(|f| match f {
                "func" => self.func = true,
                "caps" => self.caps = true,
                "nocase" => self.nocase = true,
                "markup" => self.markup = true,
                _ => {}
            }),
            _ => {}
        }
    }

    fn part(&self, c: char) -> bool {
        c.is_alphanumeric() || c == '_' || self.ident.contains(&c)
    }

    /// Colours of a line that starts in `state` (0: nothing goes on): its parts in order, and
    /// the state behind it.
    pub fn line(&self, state: u32, s: &str, out: &mut Vec<(Range<usize>, u8)>) -> u32 {
        let first = s.len() - s.trim_start().len();
        let mut at = 0;
        let mut tag = false;
        let mut inside = (state >> EMBED) as usize;
        if state & 0xffff == TAG {
            tag = true;
        } else if inside > 0 {
            match self.embedded(inside, state & !(u32::MAX << EMBED), s, 0, out) {
                Ok(end) => at = end,
                Err(state) => return state,
            }
        } else if state != 0 {
            // The low half: which span; the high one: how deep.
            let Some(span) = self.spans.get((state & 0xffff) as usize - 1) else { return 0 };
            let (end, depth) = span.end(s, 0, (state >> 16) + 1);
            out.push((0..end, span.kind));
            if depth > 0 {
                return state & 0xffff | (depth - 1) << 16;
            }
            at = end;
        } else if let Some(end) = self.line_key(s, first) {
            out.push((first..end, KEY));
            at = end;
        }
        'next: while let Some(c) = s[at..].chars().next() {
            if c.is_whitespace() {
                at += c.len_utf8();
                continue;
            }
            if tag {
                (at, tag) = self.tag(s, at, out);
                if !tag && inside > 0 && !s[..at].ends_with("/>") {
                    match self.embedded(inside, 0, s, at, out) {
                        Ok(end) => at = end,
                        Err(state) => return state,
                    }
                }
                continue;
            }
            for (i, span) in self.spans.iter().enumerate() {
                if !span.starts(s, at, first, self) {
                    continue;
                }
                let (end, depth) = span.end(s, at + span.open.len(), 1);
                // A string that does not end in its line is a stray quote, or an apostrophe.
                if depth > 0 && !span.multi && span.close.is_some() && (span.open == "'" || span.kind != STRING) {
                    continue;
                }
                let key = span.kind == STRING && self.before_key(s, end);
                out.push((at..end, if key { KEY } else { span.kind }));
                at = end;
                if depth > 0 && span.multi {
                    return (i as u32 + 1) | (depth - 1) << 16;
                }
                continue 'next;
            }
            if self.markup {
                if c == '<' && s[at + 1..].starts_with(|c: char| c.is_alphabetic() || matches!(c, '/' | '?' | '!')) {
                    // Behind the first character, which may be the '/' of an end tag.
                    let name = s[at + 1..].char_indices().skip(1).find(|x| x.1.is_whitespace() || matches!(x.1, '>' | '/')).map_or(s.len(), |x| at + 1 + x.0);
                    out.push((at..name, KEYWORD));
                    inside = self.embeds.iter().position(|e| e.0.eq_ignore_ascii_case(&s[at + 1..name])).map_or(0, |i| i + 1);
                    (at, tag) = (name, true);
                } else if let Some(n) = s[at..].starts_with('&').then(|| s[at..].find(';')).flatten().filter(|n| *n < 12) {
                    out.push((at..at + n + 1, NUMBER));
                    at += n + 1;
                } else {
                    at = s[at + c.len_utf8()..].find(['<', '&']).map_or(s.len(), |n| at + c.len_utf8() + n);
                }
                continue;
            }
            let word = |from: usize| s[from..].find(|c| !self.part(c)).map_or(s.len(), |n| from + n);
            if let Some((kind, _)) = self.sigils.iter().find(|x| x.1 == c) {
                let end = word(at + c.len_utf8());
                let inside = s[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
                if end > at + c.len_utf8() && !inside {
                    out.push((at..end, *kind));
                    at = end;
                    continue;
                }
            }
            if c.is_ascii_digit() {
                let mut end = at;
                let b = s.as_bytes();
                while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_' || b[end] == b'.' && b.get(end + 1).is_some_and(u8::is_ascii_digit) || matches!(b[end], b'+' | b'-') && matches!(b[end - 1], b'e' | b'E') && !s[at..].starts_with("0x")) {
                    end += 1;
                }
                out.push((at..end, NUMBER));
                at = end;
            } else if self.part(c) {
                let end = word(at).max(at + c.len_utf8());
                let w = &s[at..end];
                let found = if self.nocase { self.words.get(&w.to_lowercase()) } else { self.words.get(w) };
                let kind = match found {
                    _ if self.before_key(s, end) => Some(KEY),
                    Some(k) => Some(*k),
                    None if self.func && s[end..].starts_with('(') => Some(FUNC),
                    None if self.caps && c.is_uppercase() => Some(TYPE),
                    None => None,
                };
                out.extend(kind.map(|k| (at..end, k)));
                at = end;
            } else {
                at += c.len_utf8();
            }
        }
        if tag { TAG | (inside as u32) << EMBED } else { 0 }
    }

    /// The other language from `at` on, up to its end tag; Err: the line ends before that.
    fn embedded(&self, inside: usize, state: u32, s: &str, at: usize, out: &mut Vec<(Range<usize>, u8)>) -> Result<usize, u32> {
        let Some((tag, language)) = self.embeds.get(inside - 1).and_then(|(t, l)| Some((t, named(l)?))) else { return Ok(at) };
        let close = s[at..].match_indices("</").map(|(n, _)| at + n).find(|n| s.as_bytes()[n + 2..].get(..tag.len()).is_some_and(|t| t.eq_ignore_ascii_case(tag.as_bytes())));
        let mut parts = Vec::new();
        let state = language.line(state, &s[at..close.unwrap_or(s.len())], &mut parts);
        out.extend(parts.into_iter().map(|(r, k)| (r.start + at..r.end + at, k)));
        close.ok_or(state | (inside as u32) << EMBED)
    }

    /// Inside `<...>`: goes one attribute, value or end on.
    fn tag(&self, s: &str, at: usize, out: &mut Vec<(Range<usize>, u8)>) -> (usize, bool) {
        let left = &s[at..];
        let c = left.chars().next().unwrap_or(' ');
        match c {
            '>' => {
                out.push((at..at + 1, KEYWORD));
                (at + 1, false)
            }
            '/' | '?' if left[1..].starts_with('>') => {
                out.push((at..at + 2, KEYWORD));
                (at + 2, false)
            }
            '"' | '\'' => {
                let end = left[1..].find(c).map_or(s.len(), |n| at + n + 2);
                out.push((at..end, STRING));
                (end, true)
            }
            _ => {
                let n = left.find(|c: char| c.is_whitespace() || matches!(c, '=' | '>' | '"' | '\'' | '/' | '?')).unwrap_or(left.len()).max(c.len_utf8());
                if c != '=' {
                    out.push((at..at + n, KEY));
                }
                (at + n, true)
            }
        }
    }

    fn before_key(&self, s: &str, end: usize) -> bool {
        !self.key.is_empty() && s[end..].trim_start().starts_with(|c| self.key.contains(&c))
    }

    /// The end of the key at the start of a line.
    fn line_key(&self, s: &str, first: usize) -> Option<usize> {
        if self.linekey.is_empty() || self.spans.iter().any(|x| !x.open.starts_with(['"', '\'']) && x.starts(s, first, first, self)) {
            return None;
        }
        let from = s[first..].strip_prefix("- ").map_or(first, |_| first + 2);
        for (i, c) in s[from..].char_indices() {
            if matches!(c, '{' | '}' | '(' | ';' | '#') {
                return None;
            }
            // `a:hover` and `C:\x` have no space behind the colon.
            if self.linekey.contains(&c) && (c != ':' || s[from + i + 1..].chars().next().is_none_or(char::is_whitespace) || self.linekey.contains(&'=')) {
                let end = from + s[from..from + i].trim_end().len();
                return (end > from).then_some(end);
            }
        }
        None
    }
}

/// The line ends inside a tag.
const TAG: u32 = 0xffff;
/// From this bit on: which of `embeds` the line ends in.
const EMBED: u32 = 28;

impl Span {
    fn starts(&self, s: &str, at: usize, first: usize, l: &Language) -> bool {
        let Some(head) = s.as_bytes().get(at..at + self.open.len()) else { return false };
        let same = if l.nocase { head.eq_ignore_ascii_case(self.open.as_bytes()) } else { head == self.open.as_bytes() };
        if !same || self.start && at != first || self.col0 && at != 0 {
            return false;
        }
        // A letter in front of it: no word of its own (`#` in `a#b`, `rem` in `remove`).
        !self.word || if self.open.starts_with(|c: char| c.is_alphabetic() || c == '@') { !s[at + self.open.len()..].starts_with(|c| l.part(c)) } else { at == 0 || s[..at].ends_with(char::is_whitespace) }
    }

    /// Where it ends from `at` on, and how deep it is there (0: closed).
    fn end(&self, s: &str, mut at: usize, mut depth: u32) -> (usize, u32) {
        let Some(close) = &self.close else { return (s.len(), 0) };
        let b = s.as_bytes();
        while at < b.len() {
            if self.escape.is_some_and(|e| b[at] == e as u8) {
                at += 2;
            } else if b[at..].starts_with(close.as_bytes()) {
                at += close.len();
                depth -= 1;
                if depth == 0 {
                    return (at, 0);
                }
            } else if self.nest && depth < 1000 && b[at..].starts_with(self.open.as_bytes()) {
                at += self.open.len();
                depth += 1;
            } else {
                at += 1;
            }
        }
        (s.len(), depth)
    }
}

/// By the name in a markdown code block.
pub fn named(name: &str) -> Option<&'static Language> {
    let name = name.to_lowercase();
    let all = &rules().languages;
    all.iter().find(|l| l.name == name || l.names.contains(&name)).or_else(|| all.iter().find(|l| l.files.contains(&name)))
}

/// By the name of the file, or by how its text starts.
pub fn of_file(name: &str, text: &str) -> Option<&'static Language> {
    let name = name.to_lowercase();
    let ext = name.rsplit_once('.').map_or("", |x| x.1);
    let all = &rules().languages;
    if let Some(l) = all.iter().find(|l| l.files.contains(&name)).or_else(|| all.iter().find(|l| l.files.iter().any(|f| f == ext))) {
        return Some(l);
    }
    let first = text.lines().next().unwrap_or("");
    if let Some(run) = first.strip_prefix("#!") {
        let mut words = run.split(['/', ' ']).filter(|w| !w.is_empty());
        let program = words.by_ref().find(|w| !matches!(*w, "usr" | "bin" | "local" | "env" | "-S" | "opt"))?;
        return named(program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.'));
    }
    if first.starts_with("<?xml") {
        return named("xml");
    }
    first.trim_start().get(..9).filter(|s| s.eq_ignore_ascii_case("<!doctype")).and_then(|_| named("html"))
}

/// Code of a markdown block as HTML with style classes.
pub fn html(name: &str, code: &str) -> Option<String> {
    let l = named(name)?;
    let (mut out, mut state, mut parts) = (String::with_capacity(code.len() * 2), 0, Vec::new());
    for line in code.split_inclusive('\n') {
        let text = line.trim_end_matches('\n');
        parts.clear();
        state = l.line(state, text, &mut parts);
        let mut at = 0;
        for (r, k) in &parts {
            crate::markdown::escape(&text[at..r.start], &mut out);
            out.push_str(&format!("<span class=\"c{k}\">"));
            crate::markdown::escape(&text[r.clone()], &mut out);
            out.push_str("</span>");
            at = r.end;
        }
        crate::markdown::escape(&text[at..], &mut out);
        out.push_str(&line[text.len()..]);
    }
    Some(out)
}

/// The state every line starts in.
pub fn states(l: &Language, text: &str) -> Vec<u32> {
    let (mut out, mut state, mut parts) = (Vec::new(), 0, Vec::new());
    for line in text.split('\n') {
        out.push(state);
        parts.clear();
        state = l.line(state, line, &mut parts);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "keyword:fn func:main" of every coloured part.
    fn told(lang: &str, text: &str) -> String {
        let l = named(lang).unwrap_or_else(|| panic!("{lang}"));
        let (mut state, mut out) = (0, Vec::new());
        for line in text.split('\n') {
            let mut parts = Vec::new();
            state = l.line(state, line, &mut parts);
            let mut at = 0;
            for (r, k) in parts {
                assert!(r.start >= at && r.end > r.start, "{lang} {line:?} {r:?}");
                at = r.end;
                out.push(format!("{}:{}", KINDS[k as usize], &line[r]));
            }
        }
        out.join(" ")
    }

    #[test]
    fn languages() {
        assert_eq!(told("rs", "fn main() { let x = 1.5e-3; } // é"), "keyword:fn func:main keyword:let number:1.5e-3 comment:// é");
        assert_eq!(told("rust", "/* a /* b */\nc */ 'a' &'a str \"x\\\"y\" 0..9"), "comment:/* a /* b */ comment:c */ meta:'a meta:'a type:str string:\"x\\\"y\" number:0 number:9");
        assert_eq!(told("python", "def f(x):\n  '''a\n  b''' # c"), "keyword:def func:f string:'''a string:  b''' comment:# c");
        assert_eq!(told("json", "{\"a\": \"b\", \"c\" : [1, true]}"), "key:\"a\" string:\"b\" key:\"c\" number:1 number:true");
        assert_eq!(told("bat", "@echo off\nREM x\n:: y\n:go\nif \"%1\"==\"\" goto go\nremove %PATH%"), "keyword:echo keyword:off comment:REM x comment::: y key::go keyword:if string:\"%1\" string:\"\" keyword:goto name:%PATH%");
        assert_eq!(told("ini", "; c\n[a]\nk y = v\n"), "comment:; c keyword:[a] key:k y");
        assert_eq!(told("yaml", "- a: 1 # x\n  b: 'c'\nurl: http://x#y"), "key:- a number:1 comment:# x key:b string:'c' key:url");
        assert_eq!(told("css", "a:hover {\n  color: #fff;\n}"), "key:color number:#fff");
        assert_eq!(told("html", "<a href=\"x\"\n b='y'>t &amp; <br/>"), "keyword:<a key:href string:\"x\" key:b string:'y' keyword:> number:&amp; keyword:<br keyword:/>");
        assert_eq!(told("html", "<script\n async>let a = `x\ny`; if</SCRIPT> let <style>a { color: #fff }</style><script/>let"), "keyword:<script key:async keyword:> keyword:let string:`x string:y` keyword:if keyword:</SCRIPT keyword:> keyword:<style keyword:> number:#fff keyword:</style keyword:> keyword:<script keyword:/>");
        assert_eq!(told("xml", "<!-- a\nb --><?xml v?>"), "comment:<!-- a comment:b --> keyword:<?xml key:v keyword:?>");
        assert_eq!(told("diff", "--- a\n+++ b\n@@ 1\n+x\n-y\n z"), "meta:--- a meta:+++ b func:@@ 1 string:+x name:-y");
        assert_eq!(told("sh", "echo \"a\nb\" $x a#b # c"), "keyword:echo string:\"a string:b\" name:$x comment:# c");
        assert_eq!(told("lua", "--[[ a\n]] local x -- y"), "comment:--[[ a comment:]] keyword:local comment:-- y");
    }

    /// Each rule line is understood, and no extension belongs to two languages.
    #[test]
    fn rules_are_sound() {
        let mut seen = HashMap::new();
        for l in &rules().languages {
            for f in &l.files {
                assert_eq!(seen.insert(f.clone(), &l.name), None, "{f}");
                assert_eq!(f.to_lowercase(), *f);
            }
            assert!(l.embeds.iter().all(|e| named(&e.1).is_some_and(|x| x.embeds.is_empty())), "{}", l.name);
            assert!(!l.nocase || l.words.keys().all(|w| *w == w.to_lowercase() || l.name == "cmake"), "{}", l.name);
        }
        let n = include_str!("syntax.ini").lines().filter(|l| l.starts_with("span =")).count();
        assert_eq!(n, rules().languages.iter().map(|l| l.spans.len()).sum::<usize>());
    }

    #[test]
    fn found() {
        let name = |f: &str, t: &str| of_file(f, t).map_or("", |l| &l.name);
        assert_eq!(name("CMakeLists.txt", ""), "cmake");
        assert_eq!(name("a.RS", ""), "rust");
        assert_eq!(name("Makefile", ""), "makefile");
        assert_eq!(name("run", "#!/usr/bin/env python3\n"), "python");
        assert_eq!(name("run", "#!/bin/sh -e\n"), "shell");
        assert_eq!(name("x.txt", "<?xml version='1.0'?>"), "xml");
        assert_eq!(name("x.txt", "é"), "");
    }

    /// Every language on texts of every kind: parts in order, on character borders, no panic.
    #[test]
    fn any_text() {
        let text = include_str!("syntax.rs").to_string() + include_str!("syntax.ini") + "é'ő\"ű\\é</é &é; `ß\\";
        for l in &rules().languages {
            let mut state = 0;
            for line in text.lines().chain(["\\", "'", "\"\\", "<", "&", "é"]) {
                let mut parts = Vec::new();
                state = l.line(state, line, &mut parts);
                let mut at = 0;
                for (r, _) in parts {
                    assert!(r.start >= at && line.get(r.clone()).is_some(), "{} {line:?} {r:?}", l.name);
                    at = r.end;
                }
            }
        }
    }
}
