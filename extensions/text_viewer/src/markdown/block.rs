//! Lines to a tree of blocks, by the algorithm in the appendix of the CommonMark specification.

use super::{inline, Refs};

/// Deeper quotes and lists are text: the tree is walked by recursion.
const DEPTH: usize = 40;

#[derive(Clone, PartialEq, Debug)]
pub enum Kind {
    Document,
    Quote,
    List { ordered: bool, mark: u8, start: u64, tight: bool },
    /// `indent`: columns its text is moved in.
    Item { indent: usize, task: Option<bool> },
    Paragraph,
    Heading(u8),
    Code { fence: Option<(u8, usize, usize)>, info: String },
    /// Which of the seven ways it started.
    Html(u8),
    Rule,
    /// Alignment of its columns; the lines of the text are its rows.
    Table(Vec<Option<&'static str>>),
    Note(String),
}

pub struct Node {
    pub kind: Kind,
    pub parent: usize,
    pub kids: Vec<usize>,
    pub text: String,
    open: bool,
    /// The last line in it was blank.
    gap: bool,
}

struct Parser<'a> {
    nodes: Vec<Node>,
    refs: Refs,
    tip: usize,
    /// Where the parser is in the line: byte, column (tabs are four wide).
    line: &'a str,
    at: usize,
    col: usize,
    /// Columns left of a tab that was used in part.
    tab: bool,
    /// The next character that is no space.
    next: usize,
    next_col: usize,
}

pub fn parse(text: &str) -> (Vec<Node>, Refs) {
    let mut p = Parser { nodes: Vec::new(), refs: Refs::default(), tip: 0, line: "", at: 0, col: 0, tab: false, next: 0, next_col: 0 };
    p.nodes.push(Node { kind: Kind::Document, parent: 0, kids: Vec::new(), text: String::new(), open: true, gap: false });
    for l in text.lines() {
        p.add_line(l);
    }
    while p.tip != 0 {
        p.close(p.tip);
    }
    p.tight();
    (p.nodes, p.refs)
}

fn space(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

impl<'a> Parser<'a> {
    fn byte(&self, at: usize) -> u8 {
        self.line.as_bytes().get(at).copied().unwrap_or(0)
    }

    fn look(&mut self) {
        (self.next, self.next_col) = (self.at, self.col);
        loop {
            match self.byte(self.next) {
                b' ' => self.next_col += 1,
                b'\t' => self.next_col += 4 - self.next_col % 4,
                _ => break,
            }
            self.next += 1;
        }
    }

    fn indent(&self) -> usize {
        self.next_col - self.col
    }
    fn blank(&self) -> bool {
        self.next >= self.line.len()
    }
    /// What is left from the first character that is no space.
    fn rest(&self) -> &'a str {
        &self.line[self.next..]
    }

    fn skip_spaces(&mut self) {
        (self.at, self.col, self.tab) = (self.next, self.next_col, false);
    }

    /// Goes on by columns of white space.
    fn skip_cols(&mut self, mut n: usize) {
        while n > 0 && self.at < self.line.len() {
            if self.byte(self.at) == b'\t' {
                let wide = 4 - self.col % 4;
                self.tab = wide > n;
                self.col += wide.min(n);
                self.at += !self.tab as usize;
                n -= wide.min(n);
            } else {
                self.tab = false;
                self.at += 1;
                self.col += 1;
                n -= 1;
            }
        }
    }

    /// One optional space behind a '>'.
    fn skip_one(&mut self) {
        if space(self.byte(self.at)) {
            self.skip_cols(1);
        }
    }

    fn depth(&self, mut n: usize) -> usize {
        let mut d = 0;
        while n != 0 {
            n = self.nodes[n].parent;
            d += 1;
        }
        d
    }

    fn holds(&self, n: usize, kid: &Kind) -> bool {
        match self.nodes[n].kind {
            Kind::List { .. } => matches!(kid, Kind::Item { .. }),
            Kind::Document | Kind::Quote | Kind::Item { .. } | Kind::Note(_) => !matches!(kid, Kind::Item { .. }),
            _ => false,
        }
    }

    fn add(&mut self, kind: Kind) -> usize {
        while !self.holds(self.tip, &kind) {
            self.close(self.tip);
        }
        let n = self.nodes.len();
        self.nodes.push(Node { kind, parent: self.tip, kids: Vec::new(), text: String::new(), open: true, gap: false });
        self.nodes[self.tip].kids.push(n);
        self.tip = n;
        n
    }

    fn add_text(&mut self) {
        let n = self.tip;
        if self.tab {
            // The rest of the tab, as spaces.
            self.at += 1;
            let wide = 4 - self.col % 4;
            self.nodes[n].text.push_str(&"    "[..wide]);
        }
        self.nodes[n].text.push_str(&self.line[self.at..]);
        self.nodes[n].text.push('\n');
    }

    fn close(&mut self, n: usize) {
        self.nodes[n].open = false;
        self.tip = self.nodes[n].parent;
        let node = &mut self.nodes[n];
        match &mut node.kind {
            Kind::Paragraph => {
                let text = std::mem::take(&mut self.nodes[n].text);
                let mut left = &text[..];
                while left.starts_with('[') {
                    match inline::definition(left, &mut self.refs) {
                        Some(used) => left = &left[used..],
                        None => break,
                    }
                }
                if left.trim().is_empty() {
                    let of = self.nodes[n].parent;
                    self.nodes[of].kids.retain(|k| *k != n);
                } else {
                    self.nodes[n].text = left.trim_end().to_string();
                }
            }
            Kind::Code { fence: None, .. } => {
                let t = &mut self.nodes[n].text;
                let end = t.trim_end_matches(['\n', ' ', '\t']).len();
                // To the end of the last line that has something.
                let end = t[end..].find('\n').map_or(t.len(), |i| end + i);
                t.truncate(end);
                t.push('\n');
            }
            Kind::Code { fence: Some(_), info } => {
                let t = std::mem::take(&mut node.text);
                let (first, rest) = t.split_once('\n').unwrap_or((&t, ""));
                *info = first.trim().to_string();
                node.text = rest.to_string();
            }
            _ => {}
        }
    }

    /// Does the open block `n` go on in this line? None: the line is used up.
    fn goes_on(&mut self, n: usize) -> Option<bool> {
        self.look();
        let (indent, blank) = (self.indent(), self.blank());
        Some(match &self.nodes[n].kind {
            Kind::Document | Kind::List { .. } => true,
            Kind::Quote => {
                let yes = indent < 4 && self.byte(self.next) == b'>';
                if yes {
                    self.skip_spaces();
                    self.skip_cols(1);
                    self.skip_one();
                }
                yes
            }
            Kind::Item { indent: want, .. } => {
                let want = *want;
                if blank {
                    // An item that starts with a blank line ends with the second.
                    let any = !self.nodes[n].kids.is_empty();
                    if any {
                        self.skip_spaces();
                    }
                    any
                } else {
                    let yes = indent >= want;
                    if yes {
                        self.skip_cols(want);
                    }
                    yes
                }
            }
            Kind::Note(_) => {
                if blank {
                    self.skip_spaces();
                    true
                } else {
                    let yes = indent >= 4;
                    if yes {
                        self.skip_cols(4);
                    }
                    yes
                }
            }
            Kind::Heading(_) | Kind::Rule => false,
            Kind::Code { fence: Some((c, len, inset)), .. } => {
                let (c, len, inset) = (*c, *len, *inset);
                let rest = self.rest().trim_end_matches([' ', '\t']);
                if indent < 4 && rest.len() >= len && rest.bytes().all(|b| b == c) {
                    self.close(n);
                    return None;
                }
                let n = inset.min(indent);
                self.skip_cols(n);
                true
            }
            Kind::Code { fence: None, .. } => {
                if indent >= 4 {
                    self.skip_cols(4);
                    true
                } else {
                    if blank {
                        self.skip_spaces();
                    }
                    blank
                }
            }
            Kind::Html(how) => !(blank && matches!(how, 6 | 7)),
            Kind::Paragraph | Kind::Table(_) => !blank,
        })
    }

    fn add_line(&mut self, line: &'a str) {
        (self.line, self.at, self.col, self.tab) = (line, 0, 0, false);
        let old = self.tip;
        let mut n = 0;
        // Into the open blocks, as far as they go on.
        while let Some(&kid) = self.nodes[n].kids.last().filter(|k| self.nodes[**k].open) {
            match self.goes_on(kid) {
                None => return,
                Some(true) => n = kid,
                Some(false) => break,
            }
        }
        let matched = n;
        // Blocks that did not go on are closed only if this line does not belong to the last paragraph.
        let mut closed = n == old;
        let close = |p: &mut Self, closed: &mut bool| {
            if !*closed {
                while p.tip != matched {
                    p.close(p.tip);
                }
                *closed = true;
            }
        };
        let mut leaf = matches!(self.nodes[n].kind, Kind::Code { .. } | Kind::Html(_) | Kind::Heading(_) | Kind::Rule);
        // The line has nothing for the block but its start.
        let (mut new, mut used) = (false, false);
        while !leaf {
            self.look();
            let Some(start) = self.starts(n) else {
                self.skip_spaces_unless_code();
                break;
            };
            close(self, &mut closed);
            match start {
                Start::Setext(level) => {
                    self.nodes[n].kind = Kind::Heading(level);
                    let end = self.nodes[n].text.trim_end().len();
                    self.nodes[n].text.truncate(end);
                    (leaf, new, used) = (true, true, true);
                }
                Start::Heading(level, text) => {
                    n = self.add(Kind::Heading(level));
                    self.nodes[n].text = text;
                    (leaf, new, used) = (true, true, true);
                }
                Start::Table(aligns) => {
                    let t = self.nodes[n].text.trim_end_matches('\n').to_string();
                    match t.rsplit_once('\n') {
                        Some((before, head)) => {
                            self.nodes[n].text = before.into();
                            n = self.add(Kind::Table(aligns));
                            self.nodes[n].text = format!("{}\n", head.trim());
                        }
                        None => {
                            self.nodes[n].kind = Kind::Table(aligns);
                            self.nodes[n].text = format!("{}\n", t.trim());
                        }
                    }
                    (leaf, new, used) = (true, true, true);
                }
                Start::Container(k) => n = self.add(k),
                Start::Item { list, item } => {
                    let fits = |k: &Kind| matches!((k, &list), (Kind::List { ordered: a, mark: b, .. }, Kind::List { ordered: c, mark: d, .. }) if (a, b) == (c, d));
                    if !fits(&self.nodes[self.tip].kind) {
                        self.add(list);
                    }
                    n = self.add(item);
                }
                Start::Leaf(k) => {
                    n = self.add(k);
                    (leaf, new) = (true, true);
                }
            }
        }
        self.look();
        let blank = !new && self.blank();
        if !closed && !blank && matches!(self.nodes[self.tip].kind, Kind::Paragraph) {
            // A lazy line of the paragraph.
            self.skip_spaces();
            return self.add_text();
        }
        close(self, &mut closed);
        // Blank lines between items make a list loose.
        if blank {
            if let Some(k) = self.nodes[n].kids.last().copied() {
                self.nodes[k].gap = true;
            }
        }
        let fenced = matches!(self.nodes[n].kind, Kind::Code { fence: Some(_), .. });
        let empty_item = matches!(self.nodes[n].kind, Kind::Item { .. }) && self.nodes[n].kids.is_empty();
        let gap = blank && !(matches!(self.nodes[n].kind, Kind::Quote) || fenced || empty_item);
        let mut up = n;
        loop {
            self.nodes[up].gap = gap;
            if up == 0 {
                break;
            }
            up = self.nodes[up].parent;
        }
        if used {
            return;
        }
        match self.nodes[n].kind {
            Kind::Code { .. } => self.add_text(),
            Kind::Html(how) => {
                self.add_text();
                if html_ends(how, self.line) {
                    self.close(n);
                }
            }
            Kind::Paragraph | Kind::Table(_) => {
                self.skip_spaces();
                self.add_text();
            }
            Kind::Heading(_) | Kind::Rule => {}
            _ if !blank => {
                let n = self.add(Kind::Paragraph);
                self.skip_spaces();
                self.task(n);
                self.add_text();
            }
            _ => {}
        }
    }

    fn skip_spaces_unless_code(&mut self) {
        if self.indent() < 4 {
            self.skip_spaces();
        }
    }

    /// `[x] ` at the start of an item.
    fn task(&mut self, paragraph: usize) {
        let of = self.nodes[paragraph].parent;
        if self.nodes[of].kids.len() != 1 {
            return;
        }
        let Kind::Item { task, .. } = &mut self.nodes[of].kind else { return };
        let b = self.line.as_bytes().get(self.at..).unwrap_or_default();
        if let [b'[', c @ (b' ' | b'x' | b'X'), b']', b' ' | b'\t', _, ..] = b {
            *task = Some(*c != b' ');
            self.at += 4;
        }
    }

    /// The block that starts here inside `n`, whose mark is used up.
    fn starts(&mut self, n: usize) -> Option<Start> {
        if self.blank() {
            return None;
        }
        let paragraph = matches!(self.nodes[n].kind, Kind::Paragraph);
        let indent = self.indent();
        if indent >= 4 {
            if matches!(self.nodes[self.tip].kind, Kind::Paragraph) || matches!(self.nodes[n].kind, Kind::Table(_)) {
                return None;
            }
            self.skip_cols(4);
            return Some(Start::Leaf(Kind::Code { fence: None, info: String::new() }));
        }
        let rest = self.rest();
        let b = rest.as_bytes();
        let nests = self.depth(n) < DEPTH;
        match b[0] {
            b'>' if nests => {
                self.skip_spaces();
                self.skip_cols(1);
                self.skip_one();
                return Some(Start::Container(Kind::Quote));
            }
            b'#' => {
                let level = b.iter().take_while(|c| **c == b'#').count();
                if level <= 6 && b.get(level).is_none_or(|c| space(*c)) {
                    let text = rest[level..].trim_matches([' ', '\t']);
                    let cut = text.trim_end_matches('#');
                    // Closing marks stand behind a space.
                    let text = if cut.is_empty() || cut.ends_with([' ', '\t']) { cut.trim_end_matches([' ', '\t']) } else { text };
                    return Some(Start::Heading(level as u8, text.to_string()));
                }
            }
            c @ (b'`' | b'~') => {
                let len = b.iter().take_while(|x| **x == c).count();
                if len >= 3 && !(c == b'`' && rest[len..].contains('`')) {
                    self.skip_spaces();
                    self.skip_cols(len);
                    return Some(Start::Leaf(Kind::Code { fence: Some((c, len, indent)), info: String::new() }));
                }
            }
            b'<' => {
                if let Some(how) = html_starts(rest, paragraph || matches!(self.nodes[self.tip].kind, Kind::Paragraph)) {
                    // With its indentation.
                    return Some(Start::Leaf(Kind::Html(how)));
                }
            }
            b'[' if nests && !paragraph => {
                if let Some((label, used)) = note(rest) {
                    self.skip_spaces();
                    self.skip_cols(used);
                    self.refs.notes.entry(label.clone()).or_insert(None);
                    return Some(Start::Container(Kind::Note(label)));
                }
            }
            _ => {}
        }
        if paragraph {
            let line = rest.trim_end_matches([' ', '\t']);
            let all = |c: u8| line.bytes().all(|b| b == c);
            if all(b'=') || all(b'-') {
                // Definitions in front of it are no heading.
                let text = std::mem::take(&mut self.nodes[n].text);
                let mut left = &text[..];
                while let Some(used) = left.starts_with('[').then(|| inline::definition(left, &mut self.refs)).flatten() {
                    left = &left[used..];
                }
                self.nodes[n].text = left.to_string();
                if !left.trim().is_empty() {
                    return Some(Start::Setext(if all(b'=') { 1 } else { 2 }));
                }
            }
            if let Some(a) = aligns(line) {
                let head = self.nodes[n].text.lines().last().unwrap_or("");
                if (head.contains('|') || a.len() == 1 && line.contains('|')) && cells(head).len() == a.len() {
                    return Some(Start::Table(a));
                }
            }
        }
        if rule(rest) {
            self.at = self.line.len();
            return Some(Start::Leaf(Kind::Rule));
        }
        if nests { self.item(n) } else { None }
    }

    fn item(&mut self, n: usize) -> Option<Start> {
        let b = self.rest().as_bytes();
        let paragraph = matches!(self.nodes[n].kind, Kind::Paragraph);
        let (ordered, mark, start, len) = match b[0] {
            c @ (b'-' | b'+' | b'*') => (false, c, 1, 1),
            b'0'..=b'9' => {
                let d = b.iter().take_while(|c| c.is_ascii_digit()).count();
                let c = *b.get(d).filter(|c| matches!(c, b'.' | b')'))?;
                if d > 9 {
                    return None;
                }
                (true, c, self.rest()[..d].parse().ok()?, d + 1)
            }
            _ => return None,
        };
        if b.get(len).is_some_and(|c| !space(*c)) {
            return None;
        }
        // Only a full item, and only number one, ends a paragraph.
        if paragraph && (b[len..].iter().all(|c| space(*c)) || ordered && start != 1) {
            return None;
        }
        let inset = self.indent();
        self.skip_spaces();
        self.skip_cols(len);
        let from = self.col;
        let (at, tab) = (self.at, self.tab);
        // One to four columns behind the mark; with five the item starts with code.
        self.look();
        let wide = self.next_col - from;
        let pad = if self.blank() || !(1..5).contains(&wide) { 1 } else { wide };
        (self.at, self.col, self.tab) = (at, from, tab);
        if self.blank() {
            self.skip_spaces();
        } else {
            self.skip_cols(pad);
        }
        Some(Start::Item { list: Kind::List { ordered, mark, start, tight: true }, item: Kind::Item { indent: inset + len + pad, task: None } })
    }

    /// A list is loose if a blank line stands between two of its items, or two blocks of one.
    fn tight(&mut self) {
        for n in 0..self.nodes.len() {
            if !matches!(self.nodes[n].kind, Kind::List { .. }) {
                continue;
            }
            let items = &self.nodes[n].kids;
            let loose = items.iter().enumerate().any(|(i, item)| {
                let last = i + 1 == items.len();
                let kids = &self.nodes[*item].kids;
                (self.ends_blank(*item) && !last) || kids.iter().enumerate().any(|(j, k)| self.ends_blank(*k) && !(last && j + 1 == kids.len()))
            });
            if let Kind::List { tight, .. } = &mut self.nodes[n].kind {
                *tight = !loose;
            }
        }
    }

    fn ends_blank(&self, mut n: usize) -> bool {
        loop {
            if self.nodes[n].gap {
                return true;
            }
            match (&self.nodes[n].kind, self.nodes[n].kids.last()) {
                (Kind::List { .. } | Kind::Item { .. }, Some(k)) => n = *k,
                _ => return false,
            }
        }
    }
}

enum Start {
    Container(Kind),
    Item { list: Kind, item: Kind },
    Leaf(Kind),
    Heading(u8, String),
    Setext(u8),
    Table(Vec<Option<&'static str>>),
}

/// `***`, `- - -`, `___`.
fn rule(s: &str) -> bool {
    let c = s.as_bytes()[0];
    matches!(c, b'*' | b'-' | b'_') && s.bytes().all(|b| b == c || space(b)) && s.bytes().filter(|b| *b == c).count() >= 3
}

/// The row under a table's head: `|:--|--:|`.
fn aligns(s: &str) -> Option<Vec<Option<&'static str>>> {
    if !s.contains('-') || !s.bytes().all(|b| matches!(b, b'|' | b'-' | b':') || space(b)) {
        return None;
    }
    cells(s)
        .iter()
        .map(|c| {
            let (l, r) = (c.starts_with(':'), c.ends_with(':'));
            let line = c.trim_matches(':');
            (!line.is_empty() && line.bytes().all(|b| b == b'-') && c.len() - line.len() == l as usize + r as usize).then_some(match (l, r) {
                (true, true) => Some("center"),
                (true, false) => Some("left"),
                (false, true) => Some("right"),
                _ => None,
            })
        })
        .collect()
}

/// The cells of a row; `\|` is no border.
pub fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let (mut out, mut cell, mut chars) = (Vec::new(), String::new(), line.chars().peekable());
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.next_if_eq(&'|').is_some() => cell.push('|'),
            '\\' => {
                cell.push(c);
                cell.extend(chars.next());
            }
            '|' => out.push(std::mem::take(&mut cell).trim().to_string()),
            c => cell.push(c),
        }
    }
    if !cell.trim().is_empty() {
        out.push(cell.trim().to_string());
    }
    out
}

/// `[^label]:`, and its length.
fn note(s: &str) -> Option<(String, usize)> {
    let end = s.find("]:")?;
    let label = s[..end].strip_prefix("[^")?;
    (!label.is_empty() && !label.contains(|c: char| c.is_whitespace() || c == '[' || c == ']')).then(|| (inline::label(label), end + 2))
}

const HTML_BLOCKS: &str = " address article aside base basefont blockquote body caption center col colgroup dd details dialog dir div dl dt fieldset figcaption figure footer form frame frameset h1 h2 h3 h4 h5 h6 head header hr html iframe legend li link main menu menuitem nav noframes ol optgroup option p param search section summary table tbody td tfoot th thead title tr track ul ";

/// Which kind of HTML block starts with `s`.
fn html_starts(s: &str, in_paragraph: bool) -> Option<u8> {
    let b = s.as_bytes();
    if s.starts_with("<!--") {
        return Some(2);
    }
    if s.starts_with("<?") {
        return Some(3);
    }
    if s.starts_with("<![CDATA[") {
        return Some(5);
    }
    if s.starts_with("<!") && b.get(2).is_some_and(u8::is_ascii_alphabetic) {
        return Some(4);
    }
    let close = b.get(1) == Some(&b'/');
    let name = &s[1 + close as usize..];
    let len = name.bytes().take_while(u8::is_ascii_alphanumeric).count();
    let after = name.as_bytes().get(len).copied();
    let name = name[..len].to_ascii_lowercase();
    if !close && matches!(&name[..], "script" | "pre" | "style" | "textarea") && after.is_none_or(|c| space(c) || c == b'>') {
        return Some(1);
    }
    if !name.is_empty() && HTML_BLOCKS.contains(&format!(" {name} ")) && (after.is_none_or(|c| space(c) || c == b'>') || s[1 + close as usize + len..].starts_with("/>")) {
        return Some(6);
    }
    let tag = inline::html(s).filter(|_| b.get(1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'/'))?;
    (!in_paragraph && s[tag..].trim_matches([' ', '\t']).is_empty()).then_some(7)
}

fn html_ends(how: u8, line: &str) -> bool {
    match how {
        1 => {
            let l = line.to_ascii_lowercase();
            ["</script>", "</pre>", "</style>", "</textarea>"].iter().any(|t| l.contains(t))
        }
        2 => line.contains("-->"),
        3 => line.contains("?>"),
        4 => line.contains('>'),
        5 => line.contains("]]>"),
        _ => false,
    }
}
