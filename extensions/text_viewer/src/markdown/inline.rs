//! The text of a paragraph: emphasis, code, links, pictures, line breaks.

use super::{escape, Refs, Target};

/// A part of the output. Emphasis is found late, so its marks are parts of their own.
struct Piece {
    html: String,
    /// Left of the mark's characters, and right of them: tags that close and open.
    before: String,
    after: String,
}

/// A run of '*', '_' or '~' that may open or close emphasis.
struct Mark {
    piece: usize,
    c: u8,
    left: usize,
    whole: usize,
    opens: bool,
    closes: bool,
    prev: Option<usize>,
    next: Option<usize>,
}

struct Bracket {
    piece: usize,
    /// The last mark before it.
    mark: Option<usize>,
    image: bool,
    /// Off: there may be no link in a link.
    on: bool,
    /// Where its text starts.
    at: usize,
    /// Another bracket came behind it: its text is no label of its own.
    nested: bool,
}

struct Line<'a> {
    s: &'a str,
    at: usize,
    pieces: Vec<Piece>,
    marks: Vec<Mark>,
    last: Option<usize>,
    brackets: Vec<Bracket>,
    /// Runs of backticks that have no end: their lengths, from here on.
    lone: std::collections::HashSet<usize>,
    lone_known: bool,
}

pub fn write(s: &str, refs: &mut Refs, out: &mut String) {
    let mut l = Line { s: s.trim_end(), at: 0, pieces: Vec::new(), marks: Vec::new(), last: None, brackets: Vec::new(), lone: Default::default(), lone_known: false };
    while l.at < l.s.len() {
        l.step(refs);
    }
    l.emphasis(None);
    for p in l.pieces {
        out.push_str(&p.before);
        out.push_str(&p.html);
        out.push_str(&p.after);
    }
}

fn punctuation(c: char) -> bool {
    c.is_ascii_punctuation() || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace() && !c.is_control())
}

impl Line<'_> {
    fn push(&mut self, html: String) {
        self.pieces.push(Piece { html, before: String::new(), after: String::new() });
    }

    fn text(&mut self, s: &str) {
        let mut h = String::with_capacity(s.len());
        escape(s, &mut h);
        self.push(h);
    }

    fn step(&mut self, refs: &mut Refs) {
        let s = self.s;
        let left = &s[self.at..];
        let c = left.as_bytes()[0];
        match c {
            b'\n' => self.newline(),
            b'\\' => {
                let next = left[1..].chars().next();
                match next {
                    Some('\n') => {
                        self.push("<br />\n".into());
                        self.at += 2;
                        self.skip_spaces();
                    }
                    Some(c) if c.is_ascii_punctuation() => {
                        self.text(&left[1..2]);
                        self.at += 2;
                    }
                    _ => {
                        self.text("\\");
                        self.at += 1;
                    }
                }
            }
            b'`' => self.code(),
            b'*' | b'_' | b'~' => self.mark(c),
            b'!' if left.as_bytes().get(1) == Some(&b'[') => {
                self.at += 2;
                self.bracket(true);
            }
            b'[' => {
                self.at += 1;
                self.bracket(false);
            }
            b']' => self.link(refs),
            b'<' => {
                if let Some((url, used)) = autolink(left) {
                    self.anchor(&url, &left[1..used - 1]);
                    self.at += used;
                } else if let Some(used) = html(left) {
                    self.push(left[..used].to_string());
                    self.at += used;
                } else {
                    self.text("<");
                    self.at += 1;
                }
            }
            b'&' => {
                match entity(left) {
                    Some(n) => {
                        self.text(&crate::page::entities(&left[..n]));
                        self.at += n;
                    }
                    None => {
                        self.text("&");
                        self.at += 1;
                    }
                }
            }
            _ => {
                if let Some(n) = self.bare_link(left) {
                    let url = &left[..n];
                    let full = if url.starts_with("www.") { format!("http://{url}") } else { url.to_string() };
                    self.anchor(&full, url);
                    self.at += n;
                    return;
                }
                // Plain text up to what may mean something.
                let b = left.as_bytes();
                let mut n = 1;
                while n < b.len() && !matches!(b[n], b'\n' | b'\\' | b'`' | b'*' | b'_' | b'~' | b'!' | b'[' | b']' | b'<' | b'&') && !(matches!(b[n], b'h' | b'w') && !b[n - 1].is_ascii_alphanumeric()) {
                    n += 1;
                }
                while !left.is_char_boundary(n) {
                    n += 1;
                }
                self.text(&left[..n]);
                self.at += n;
            }
        }
    }

    fn skip_spaces(&mut self) {
        let left = &self.s[self.at..];
        self.at += left.len() - left.trim_start_matches([' ', '\t']).len();
    }

    /// Two spaces before it make a break.
    fn newline(&mut self) {
        let mut hard = false;
        if let Some(p) = self.pieces.last_mut().filter(|p| p.after.is_empty()) {
            hard = self.s[..self.at].ends_with("  ");
            let end = p.html.trim_end_matches(' ').len();
            p.html.truncate(end);
        }
        self.push(if hard { "<br />\n".into() } else { "\n".into() });
        self.at += 1;
        self.skip_spaces();
    }

    fn code(&mut self) {
        let left = &self.s[self.at..];
        let run = |s: &str| s.bytes().take_while(|b| *b == b'`').count();
        let n = run(left);
        let mut at = n;
        // Once the rest of the text was looked through, the runs without an end are known.
        if !(self.lone_known && self.lone.contains(&n)) {
            while let Some(i) = left[at..].find('`') {
                let m = run(&left[at + i..]);
                if m == n {
                    let inner = left[n..at + i].replace('\n', " ");
                    let one = inner.starts_with(' ') && inner.ends_with(' ') && !inner.trim_matches(' ').is_empty();
                    let inner = if one { &inner[1..inner.len() - 1] } else { &inner };
                    let mut h = String::from("<code>");
                    escape(inner, &mut h);
                    self.push(h + "</code>");
                    self.at += at + i + m;
                    return;
                }
                at += i + m;
            }
            self.lone.insert(n);
            self.lone_known = true;
        }
        self.text(&left[..n]);
        self.at += n;
    }

    fn mark(&mut self, c: u8) {
        let left = &self.s[self.at..];
        let n = left.bytes().take_while(|b| *b == c).count();
        let before = self.s[..self.at].chars().next_back().unwrap_or('\n');
        let after = left[n..].chars().next().unwrap_or('\n');
        let (ws_b, ws_a, p_b, p_a) = (before.is_whitespace(), after.is_whitespace(), punctuation(before), punctuation(after));
        let l = !ws_a && (!p_a || ws_b || p_b);
        let r = !ws_b && (!p_b || ws_a || p_a);
        let (opens, closes) = match c {
            b'_' => (l && (!r || p_b), r && (!l || p_a)),
            b'~' => (l && n <= 2, r && n <= 2),
            _ => (l, r),
        };
        self.text(&left[..n]);
        self.at += n;
        if opens || closes {
            let i = self.marks.len();
            self.marks.push(Mark { piece: self.pieces.len() - 1, c, left: n, whole: n, opens, closes, prev: self.last, next: None });
            if let Some(p) = self.last {
                self.marks[p].next = Some(i);
            }
            self.last = Some(i);
        }
    }

    fn drop_mark(&mut self, i: usize) {
        let (prev, next) = (self.marks[i].prev, self.marks[i].next);
        if let Some(p) = prev {
            self.marks[p].next = next;
        }
        match next {
            Some(n) => self.marks[n].prev = prev,
            None => self.last = prev,
        }
    }

    /// Pairs the marks behind `bottom`.
    fn emphasis(&mut self, bottom: Option<usize>) {
        // Where the search for an opener can stop: by character, length and side of the closer.
        let mut floor = [[bottom; 6]; 3];
        let mut closer = self.last;
        while let Some(c) = closer {
            if self.marks[c].prev == bottom {
                break;
            }
            closer = self.marks[c].prev;
        }
        if self.last == bottom {
            closer = None;
        }
        while let Some(c) = closer {
            if !self.marks[c].closes {
                closer = self.marks[c].next;
                continue;
            }
            let (ch, whole, both) = (self.marks[c].c, self.marks[c].whole, self.marks[c].opens);
            let kind = match ch {
                b'*' => 0,
                b'_' => 1,
                _ => 2,
            };
            let slot = whole % 3 + if both { 3 } else { 0 };
            let mut opener = self.marks[c].prev;
            let mut found = None;
            while let Some(o) = opener.filter(|o| Some(*o) != bottom && Some(*o) != floor[kind][slot]) {
                let m = &self.marks[o];
                let odd = (both || m.closes) && whole % 3 != 0 && (m.whole + whole).is_multiple_of(3);
                if m.c == ch && m.opens && if ch == b'~' { m.left == self.marks[c].left } else { !odd } {
                    found = Some(o);
                    break;
                }
                opener = m.prev;
            }
            let next = self.marks[c].next;
            let Some(o) = found else {
                floor[kind][slot] = self.marks[c].prev;
                if !both {
                    self.drop_mark(c);
                }
                closer = next;
                continue;
            };
            let n = if ch == b'~' { self.marks[c].left } else if self.marks[c].left >= 2 && self.marks[o].left >= 2 { 2 } else { 1 };
            let tag = if ch == b'~' { "del" } else if n == 2 { "strong" } else { "em" };
            for i in [o, c] {
                self.marks[i].left -= n;
                let p = self.marks[i].piece;
                let keep = self.marks[i].left;
                self.pieces[p].html.truncate(keep);
            }
            let (po, pc) = (self.marks[o].piece, self.marks[c].piece);
            self.pieces[po].after.insert_str(0, &format!("<{tag}>"));
            self.pieces[pc].before.push_str(&format!("</{tag}>"));
            // Marks between the two are text.
            let mut i = self.marks[c].prev;
            while let Some(k) = i.filter(|k| *k != o) {
                i = self.marks[k].prev;
                self.drop_mark(k);
            }
            if self.marks[o].left == 0 {
                self.drop_mark(o);
            }
            if self.marks[c].left == 0 {
                self.drop_mark(c);
                closer = next;
            }
        }
        while let Some(l) = self.last.filter(|l| Some(*l) != bottom) {
            self.drop_mark(l);
        }
    }

    fn bracket(&mut self, image: bool) {
        self.text(if image { "![" } else { "[" });
        if let Some(b) = self.brackets.last_mut() {
            b.nested = true;
        }
        self.brackets.push(Bracket { piece: self.pieces.len() - 1, mark: self.last, image, on: true, at: self.at, nested: false });
    }

    /// At a ']': a link, a picture, a footnote or just a bracket.
    fn link(&mut self, refs: &mut Refs) {
        let s = self.s;
        let end = self.at;
        self.at += 1;
        let Some(b) = self.brackets.pop() else { return self.text("]") };
        if !b.on {
            return self.text("]");
        }
        let inner = &s[b.at..end];
        let left = &s[self.at..];
        let mut target = None;
        let mut used = 0;
        if let Some(t) = left.strip_prefix('(').and_then(|_| destination(left)) {
            used = t.1;
            target = Some(t.0);
        } else {
            // [text][label], [label][] or [label].
            let given = left.starts_with('[').then(|| label_end(left)).flatten();
            let name = match given {
                Some(n) if n > 2 => Some(&left[1..n - 1]),
                _ if b.nested => None,
                _ => Some(inner),
            };
            if let Some(t) = name.filter(|n| n.len() < 1000).and_then(|n| refs.links.get(&label(n))) {
                used = given.unwrap_or(0);
                target = Some(Target { url: t.url.clone(), title: t.title.clone() });
            } else if let Some(n) = inner.strip_prefix('^').filter(|_| !b.image).map(label) {
                if let Some(no) = refs.notes.get_mut(&n) {
                    let first = no.is_none();
                    let no = *no.get_or_insert_with(|| {
                        refs.used.push(n);
                        refs.used.len()
                    });
                    self.pieces.truncate(b.piece);
                    self.cut(b.mark);
                    let id = if first { format!(" id=\"fnref-{no}\"") } else { String::new() };
                    return self.push(format!("<sup><a href=\"#fn-{no}\"{id}>{no}</a></sup>"));
                }
            }
        }
        let Some(t) = target else { return self.text("]") };
        self.at += used;
        self.emphasis(b.mark);
        let mut title = String::new();
        if let Some(t) = &t.title {
            title.push_str(" title=\"");
            escape(t, &mut title);
            title.push('"');
        }
        let url = encode(&t.url);
        if b.image {
            let html: String = self.pieces.drain(b.piece + 1..).flat_map(|p| [p.before, p.html, p.after]).collect();
            self.pieces.pop();
            self.push(format!("<img src=\"{url}\" alt=\"{}\"{title} />", plain(&html)));
        } else {
            self.pieces[b.piece].html = format!("<a href=\"{url}\"{title}>");
            self.push("</a>".into());
            self.brackets.iter_mut().filter(|b| !b.image).for_each(|b| b.on = false);
        }
    }

    /// Forgets the marks behind `to`.
    fn cut(&mut self, to: Option<usize>) {
        while let Some(l) = self.last.filter(|l| Some(*l) != to) {
            self.drop_mark(l);
        }
    }

    fn anchor(&mut self, url: &str, text: &str) {
        let mut h = format!("<a href=\"{}\">", encode(url));
        escape(text, &mut h);
        self.push(h + "</a>");
    }

    /// The length of an address without brackets at the start of `s`.
    fn bare_link(&self, s: &str) -> Option<usize> {
        let head = ["http://", "https://", "www."].into_iter().find(|h| s.starts_with(h))?;
        let before = self.s[..self.at].chars().next_back().unwrap_or(' ');
        if before.is_alphanumeric() || matches!(before, '/' | '.' | ':' | '@') || self.brackets.iter().any(|b| b.on && !b.image) {
            return None;
        }
        let mut n = s.find(|c: char| c.is_whitespace() || c == '<').unwrap_or(s.len());
        loop {
            let u = &s[..n];
            let last = u.chars().next_back()?;
            if "?!.,:*_~'\"".contains(last) || last == ')' && u.matches(')').count() > u.matches('(').count() {
                n -= 1;
            } else if last == ';' && u.rfind('&').is_some_and(|i| u[i + 1..n - 1].bytes().all(|b| b.is_ascii_alphanumeric()) && i + 2 < n) {
                n = u.rfind('&')?;
            } else {
                break;
            }
        }
        let host = s[head.len().min(n)..n].split(['/', '?', '#', ':']).next().unwrap_or("");
        (host.starts_with(|c: char| c.is_alphanumeric()) && (head != "www." || host.contains('.'))).then_some(n)
    }
}

/// HTML without its tags.
pub fn plain(html: &str) -> String {
    let mut out = String::new();
    let mut left = html;
    while let Some(i) = left.find('<') {
        out.push_str(&left[..i]);
        left = &left[i..];
        let n = left.find('>').map_or(left.len(), |n| n + 1);
        // The description of a picture stands for it.
        if let Some(a) = left[..n].strip_prefix("<img").and_then(|t| t.split_once(" alt=\"")) {
            out.push_str(a.1.split('"').next().unwrap_or(""));
        }
        left = &left[n..];
    }
    out + left
}

/// Case and white space do not count.
pub fn label(s: &str) -> String {
    let s: Vec<&str> = s.split_whitespace().collect();
    // 'ẞ' and "SS" are the same.
    s.join(" ").to_lowercase().to_uppercase()
}

/// Length of `[...]` at the start of `s`.
fn label_end(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 1;
    while i < b.len() && i < 1001 {
        match b[i] {
            b'\\' => i += 1,
            b'[' => return None,
            b']' => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

/// `[label]: url "title"` at the start of a paragraph: its length.
pub fn definition(s: &str, refs: &mut Refs) -> Option<usize> {
    let n = label_end(s)?;
    let name = &s[1..n - 1];
    if name.trim().is_empty() || name.starts_with('^') {
        return None;
    }
    let after = s[n..].strip_prefix(':')?;
    let at = |left: &str| s.len() - left.len();
    let after = spaces(after);
    let (url, used) = url(after)?;
    if used == 0 {
        return None;
    }
    let rest = &after[used..];
    // A title stands behind a space, and alone to the end of its line.
    let line_end = |l: &str| {
        let t = l.trim_start_matches([' ', '\t']);
        if t.is_empty() { Some(at(t)) } else { t.strip_prefix('\n').map(at) }
    };
    let gap = spaces(rest);
    let titled = (gap.len() < rest.len()).then(|| title(gap)).flatten().and_then(|(t, n)| Some((t, line_end(&gap[n..])?)));
    let (title, end) = match titled {
        Some((t, end)) => (Some(t), end),
        None => (None, line_end(rest)?),
    };
    refs.links.entry(label(name)).or_insert(Target { url, title });
    Some(end)
}

/// Behind white space with at most one line end.
fn spaces(s: &str) -> &str {
    let t = s.trim_start_matches([' ', '\t']);
    t.strip_prefix('\n').map_or(t, |t| t.trim_start_matches([' ', '\t']))
}

/// `(url "title")`.
fn destination(s: &str) -> Option<(Target, usize)> {
    let t = s[1..].trim_start_matches(is_space);
    let (url, n) = url(t)?;
    let rest = &t[n..];
    let gap = rest.trim_start_matches(is_space);
    let (title, rest) = match (gap.len() < rest.len()).then(|| title(gap)).flatten() {
        Some((t, n)) => (Some(t), gap[n..].trim_start_matches(is_space)),
        None => (None, gap),
    };
    let rest = rest.strip_prefix(')')?;
    Some((Target { url, title }, s.len() - rest.len()))
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n')
}

fn url(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if b.first() == Some(&b'<') {
        let mut i = 1;
        while i < b.len() {
            match b[i] {
                b'\\' => i += 1,
                b'\n' | b'<' => return None,
                b'>' => return Some((unescape(&s[1..i]), i + 1)),
                _ => {}
            }
            i += 1;
        }
        return None;
    }
    let (mut i, mut depth) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'\\' if b.get(i + 1).is_some_and(u8::is_ascii_punctuation) => i += 1,
            b'(' => {
                depth += 1;
                if depth > 32 {
                    return None;
                }
            }
            b')' if depth == 0 => break,
            b')' => depth -= 1,
            c if c <= b' ' => break,
            _ => {}
        }
        i += 1;
    }
    (depth == 0).then(|| (unescape(&s[..i]), i))
}

fn title(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    let end = match b.first()? {
        b'(' => b')',
        c @ (b'"' | b'\'') => *c,
        _ => return None,
    };
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            c if c == end => return Some((unescape(&s[1..i]), i + 1)),
            b'(' if end == b')' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Without backslashes before punctuation, entities as characters.
pub fn unescape(s: &str) -> String {
    if !s.contains(['\\', '&']) {
        return s.into();
    }
    let mut out = String::new();
    let mut left = s;
    while let Some(c) = left.chars().next() {
        let next = left[c.len_utf8()..].chars().next();
        if c == '\\' && next.is_some_and(|c| c.is_ascii_punctuation()) {
            out.extend(next);
            left = &left[2..];
        } else if let Some(n) = entity(left) {
            out.push_str(&crate::page::entities(&left[..n]));
            left = &left[n..];
        } else {
            out.push(c);
            left = &left[c.len_utf8()..];
        }
    }
    out
}

/// Length of `&name;` or `&#1;`.
fn entity(s: &str) -> Option<usize> {
    let inner = s.strip_prefix('&')?;
    let end = inner.bytes().take(33).position(|b| b == b';')?;
    let inner = &inner[..end];
    let ok = match inner.strip_prefix('#') {
        Some(n) => match n.strip_prefix(['x', 'X']) {
            Some(h) => (1..=6).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit()),
            None => (1..=7).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()),
        },
        None => inner.starts_with(|c: char| c.is_ascii_alphabetic()) && inner.bytes().all(|b| b.is_ascii_alphanumeric()) && crate::page::entities(&s[..end + 2]) != s[..end + 2],
    };
    ok.then_some(end + 2)
}

/// For an attribute: what an address cannot have as %XX.
fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'&' => out.push_str("&amp;"),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' | b';' | b'/' | b'?' | b':' | b'@' | b'=' | b'+' | b'$' | b',' | b'#' | b'%' => out.push(b as char),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `<https://...>` or `<name@host>`: address, length.
fn autolink(s: &str) -> Option<(String, usize)> {
    let end = s[1..].find(|c: char| c == '>' || c == '<' || c <= ' ')? + 1;
    if s.as_bytes()[end] != b'>' {
        return None;
    }
    let inner = &s[1..end];
    if let Some((scheme, _)) = inner.split_once(':') {
        let ok = (2..=32).contains(&scheme.len()) && scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b));
        return ok.then(|| (inner.to_string(), end + 1));
    }
    let (name, host) = inner.split_once('@')?;
    let ok = !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&b))
        && host.split('.').all(|p| !p.is_empty() && p.len() < 64 && !p.starts_with('-') && !p.ends_with('-') && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    ok.then(|| (format!("mailto:{inner}"), end + 1))
}

/// Length of the tag, comment or declaration at the start of `s`.
pub fn html(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let until = |from: usize, end: &str| s.get(from..)?.find(end).map(|i| from + i + end.len());
    match *b.get(1)? {
        b'!' if s.starts_with("<!-->") => Some(5),
        b'!' if s.starts_with("<!--->") => Some(6),
        b'!' if s.starts_with("<!--") => until(4, "-->"),
        b'!' if s.starts_with("<![CDATA[") => until(9, "]]>"),
        b'!' if b.get(2)?.is_ascii_alphabetic() => until(3, ">"),
        b'?' => until(2, "?>"),
        b'/' => {
            let n = 2 + name(&b[2..])?;
            let n = n + blank(&b[n..]);
            (b.get(n) == Some(&b'>')).then_some(n + 1)
        }
        _ => {
            let mut i = 1 + name(&b[1..])?;
            loop {
                let gap = blank(&b[i..]);
                let j = i + gap;
                match *b.get(j)? {
                    b'>' => return Some(j + 1),
                    b'/' => return (b.get(j + 1) == Some(&b'>')).then_some(j + 2),
                    c if gap > 0 && (c.is_ascii_alphabetic() || c == b'_' || c == b':') => {}
                    _ => return None,
                }
                i = j + b[j..].iter().take_while(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(c)).count();
                let j = i + blank(&b[i..]);
                if b.get(j) != Some(&b'=') {
                    continue;
                }
                let j = j + 1 + blank(&b[j + 1..]);
                i = match *b.get(j)? {
                    q @ (b'"' | b'\'') => j + 2 + b[j + 1..].iter().position(|c| *c == q)?,
                    _ => {
                        let n = b[j..].iter().take_while(|c| **c > b' ' && !b"\"'=<>`".contains(c)).count();
                        if n == 0 {
                            return None;
                        }
                        j + n
                    }
                };
            }
        }
    }
}

fn name(b: &[u8]) -> Option<usize> {
    b.first().filter(|c| c.is_ascii_alphabetic())?;
    Some(b.iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'-').count())
}

fn blank(b: &[u8]) -> usize {
    b.iter().take_while(|c| matches!(c, b' ' | b'\t' | b'\n')).count()
}
