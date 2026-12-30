//! Regular expressions: the leftmost match, by the first alternative that fits, in time
//! linear to the text (all possible states advance together, nothing is tried again).
//!
//! Known: `.`, classes with ranges and `[:alpha:]`, `\d \w \s \b \B \A \z` (ASCII), `* + ? {n,m}`
//! and their lazy forms, named groups, the flags `i m s x U`. Not known: `\p{..}`, sets in sets.

use std::borrow::Cow;

/// Most instructions a pattern may need: counted repeats are written out.
const MAX_CODE: usize = 1 << 16;
const MAX_DEPTH: usize = 200;

#[derive(Debug)]
pub struct Bad;

#[derive(Clone, Debug)]
struct Class {
    /// Sorted out for ASCII, the flags applied.
    ascii: u128,
    ranges: Vec<(char, char)>,
    not: bool,
    fold: bool,
}

impl Class {
    fn new(ranges: Vec<(char, char)>, not: bool, fold: bool) -> Class {
        let mut c = Class { ascii: 0, ranges, not, fold };
        for b in 0..128u8 {
            c.ascii |= (c.slow(b as char) as u128) << b;
        }
        c
    }

    fn slow(&self, c: char) -> bool {
        let listed = |c: char| self.ranges.iter().any(|r| r.0 <= c && c <= r.1);
        let hit = listed(c) || self.fold && (one(c.to_lowercase()).is_some_and(listed) || one(c.to_uppercase()).is_some_and(listed));
        hit != self.not
    }

    #[inline]
    fn has(&self, c: char) -> bool {
        if c.is_ascii() { self.ascii >> c as u32 & 1 == 1 } else { self.slow(c) }
    }
}

/// The other case of a letter, when it is one character.
fn one(mut i: impl Iterator<Item = char>) -> Option<char> {
    let c = i.next()?;
    i.next().is_none().then_some(c)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum At {
    Start,
    End,
    LineStart,
    LineEnd,
    Word,
    NotWord,
}

#[derive(Clone, Debug)]
enum Node {
    Empty,
    Char(char),
    Class(Box<Class>),
    At(At),
    Group(Box<Node>, Option<usize>),
    Repeat(Box<Node>, u32, Option<u32>, bool),
    Then(Vec<Node>),
    Or(Vec<Node>),
}

impl Node {
    fn can_be_empty(&self) -> bool {
        match self {
            Node::Empty | Node::At(_) => true,
            Node::Char(_) | Node::Class(_) => false,
            Node::Group(n, _) => n.can_be_empty(),
            Node::Repeat(n, lo, hi, _) => *lo == 0 || *hi == Some(0) || n.can_be_empty(),
            Node::Then(v) => v.iter().all(Node::can_be_empty),
            Node::Or(v) => v.iter().any(Node::can_be_empty),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Flags {
    i: bool,
    m: bool,
    s: bool,
    x: bool,
    swap: bool,
}

struct Parser<'a> {
    p: &'a str,
    flags: Flags,
    names: Vec<Option<String>>,
    depth: usize,
}

const DIGIT: &[(char, char)] = &[('0', '9')];
const WORD: &[(char, char)] = &[('0', '9'), ('A', 'Z'), ('_', '_'), ('a', 'z')];
const SPACE: &[(char, char)] = &[('\t', '\r'), (' ', ' ')];

fn posix(name: &str) -> Option<&'static [(char, char)]> {
    Some(match name {
        "alnum" => &[('0', '9'), ('A', 'Z'), ('a', 'z')],
        "alpha" => &[('A', 'Z'), ('a', 'z')],
        "ascii" => &[('\0', '\x7f')],
        "blank" => &[('\t', '\t'), (' ', ' ')],
        "cntrl" => &[('\0', '\x1f'), ('\x7f', '\x7f')],
        "digit" => DIGIT,
        "graph" => &[('!', '~')],
        "lower" => &[('a', 'z')],
        "print" => &[(' ', '~')],
        "punct" => &[('!', '/'), (':', '@'), ('[', '`'), ('{', '~')],
        "space" => SPACE,
        "upper" => &[('A', 'Z')],
        "word" => WORD,
        "xdigit" => &[('0', '9'), ('A', 'F'), ('a', 'f')],
        _ => return None,
    })
}

/// All characters outside sorted, separate ranges.
fn outside(r: &[(char, char)]) -> Vec<(char, char)> {
    let mut out = Vec::new();
    let mut from = Some('\0');
    for &(a, b) in r {
        if let (Some(f), Some(to)) = (from, before(a)) {
            if f <= to {
                out.push((f, to));
            }
        }
        from = after(b);
    }
    out.extend(from.map(|f| (f, char::MAX)));
    out
}

fn before(c: char) -> Option<char> {
    if c == '\u{e000}' { Some('\u{d7ff}') } else { char::from_u32((c as u32).checked_sub(1)?) }
}

fn after(c: char) -> Option<char> {
    if c == '\u{d7ff}' { Some('\u{e000}') } else { char::from_u32(c as u32 + 1) }
}

enum Escape {
    Char(char),
    Set(Vec<(char, char)>),
    At(At),
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.p.chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.p = &self.p[c.len_utf8()..];
        Some(c)
    }

    fn eat(&mut self, s: &str) -> bool {
        let rest = self.p.strip_prefix(s);
        self.p = rest.unwrap_or(self.p);
        rest.is_some()
    }

    /// With the flag x: blanks and comments.
    fn skip(&mut self) {
        while self.flags.x {
            let t = self.p.trim_start();
            self.p = if t.starts_with('#') { t.split_once('\n').map_or("", |s| s.1) } else { t };
            if !t.starts_with('#') {
                return;
            }
        }
    }

    fn either(&mut self) -> Result<Node, Bad> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Bad);
        }
        // Flags set inside a group end with it.
        let flags = self.flags;
        let mut ways = vec![self.chain()?];
        while self.eat("|") {
            ways.push(self.chain()?);
        }
        self.flags = flags;
        self.depth -= 1;
        Ok(if ways.len() == 1 { ways.remove(0) } else { Node::Or(ways) })
    }

    fn chain(&mut self) -> Result<Node, Bad> {
        let mut v = Vec::new();
        loop {
            self.skip();
            let sign = match self.peek() {
                None | Some('|' | ')') => break,
                Some('(') => {
                    v.extend(self.group()?);
                    continue;
                }
                Some(c @ ('*' | '+' | '?' | '{')) => c,
                _ => {
                    v.push(self.single()?);
                    continue;
                }
            };
            self.next();
            let (lo, hi) = match sign {
                '*' => (0, None),
                '+' => (1, None),
                '?' => (0, Some(1)),
                _ => {
                    let n = self.counts()?;
                    self.skip();
                    n
                }
            };
            let greedy = self.eat("?") == self.flags.swap;
            let n = v.pop().ok_or(Bad)?;
            v.push(Node::Repeat(Box::new(n), lo, hi, greedy));
        }
        Ok(if v.is_empty() { Node::Empty } else { Node::Then(v) })
    }

    /// `n}`, `n,}` or `n,m}`.
    fn counts(&mut self) -> Result<(u32, Option<u32>), Bad> {
        let (s, rest) = self.p.split_once('}').ok_or(Bad)?;
        self.p = rest;
        let num = |s: &str| s.trim().parse::<u32>().map_err(|_| Bad);
        let (lo, hi) = match s.split_once(',') {
            None => (num(s)?, Some(num(s)?)),
            Some((a, b)) if b.trim().is_empty() => (num(a)?, None),
            Some((a, b)) => (num(a)?, Some(num(b)?)),
        };
        if hi.is_some_and(|h| h < lo) { Err(Bad) } else { Ok((lo, hi)) }
    }

    /// None: only flags were set.
    fn group(&mut self) -> Result<Option<Node>, Bad> {
        self.next();
        let mut slot = None;
        let mut flags = self.flags;
        if self.eat("?P<") || self.eat("?<") {
            let (name, rest) = self.p.split_once('>').ok_or(Bad)?;
            let ok = name.starts_with(|c: char| c == '_' || c.is_alphabetic()) && name.chars().all(|c| c.is_alphanumeric() || "_.[]".contains(c));
            if !ok || self.names.iter().flatten().any(|n| n == name) {
                return Err(Bad);
            }
            self.p = rest;
            slot = Some(self.names.len());
            self.names.push(Some(name.to_string()));
        } else if self.eat("?") {
            let mut on = true;
            let mut any = false;
            loop {
                match self.next().ok_or(Bad)? {
                    '-' if on => (on, any) = (false, false),
                    'i' => (flags.i, any) = (on, true),
                    'm' => (flags.m, any) = (on, true),
                    's' => (flags.s, any) = (on, true),
                    'x' => (flags.x, any) = (on, true),
                    'U' => (flags.swap, any) = (on, true),
                    ':' if any || on => break,
                    ')' if any => {
                        self.flags = flags;
                        return Ok(None);
                    }
                    _ => return Err(Bad),
                }
            }
        } else {
            slot = Some(self.names.len());
            self.names.push(None);
        }
        let outer = std::mem::replace(&mut self.flags, flags);
        let n = self.either()?;
        self.flags = outer;
        if self.eat(")") { Ok(Some(Node::Group(Box::new(n), slot))) } else { Err(Bad) }
    }

    fn class(&self, r: Vec<(char, char)>, not: bool) -> Node {
        Node::Class(Box::new(Class::new(r, not, self.flags.i)))
    }

    fn single(&mut self) -> Result<Node, Bad> {
        Ok(match self.next().ok_or(Bad)? {
            '.' if self.flags.s => self.class(Vec::new(), true),
            '.' => self.class(vec![('\n', '\n')], true),
            '^' => Node::At(if self.flags.m { At::LineStart } else { At::Start }),
            '$' => Node::At(if self.flags.m { At::LineEnd } else { At::End }),
            '[' => self.set()?,
            '\\' => match self.escape()? {
                Escape::Char(c) => self.letter(c),
                Escape::Set(r) => self.class(r, false),
                Escape::At(a) => Node::At(a),
            },
            c => self.letter(c),
        })
    }

    fn letter(&self, c: char) -> Node {
        if self.flags.i && (c.is_lowercase() || c.is_uppercase()) { self.class(vec![(c, c)], false) } else { Node::Char(c) }
    }

    fn escape(&mut self) -> Result<Escape, Bad> {
        let c = self.next().ok_or(Bad)?;
        Ok(match c {
            'd' => Escape::Set(DIGIT.into()),
            'D' => Escape::Set(outside(DIGIT)),
            'w' => Escape::Set(WORD.into()),
            'W' => Escape::Set(outside(WORD)),
            's' => Escape::Set(SPACE.into()),
            'S' => Escape::Set(outside(SPACE)),
            'b' => Escape::At(At::Word),
            'B' => Escape::At(At::NotWord),
            'A' => Escape::At(At::Start),
            'z' => Escape::At(At::End),
            'n' => Escape::Char('\n'),
            'r' => Escape::Char('\r'),
            't' => Escape::Char('\t'),
            'f' => Escape::Char('\x0c'),
            'v' => Escape::Char('\x0b'),
            'a' => Escape::Char('\x07'),
            'x' | 'u' | 'U' => {
                let hex = if self.eat("{") {
                    let (h, rest) = self.p.split_once('}').ok_or(Bad)?;
                    self.p = rest;
                    h
                } else {
                    let (h, rest) = self.p.split_at_checked(match c {
                        'x' => 2,
                        'u' => 4,
                        _ => 8,
                    }).ok_or(Bad)?;
                    self.p = rest;
                    h
                };
                if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Bad);
                }
                Escape::Char(u32::from_str_radix(hex, 16).ok().and_then(char::from_u32).ok_or(Bad)?)
            }
            c if c.is_ascii() && !c.is_ascii_alphanumeric() => Escape::Char(c),
            _ => return Err(Bad),
        })
    }

    /// After the opening bracket.
    fn set(&mut self) -> Result<Node, Bad> {
        let not = self.eat("^");
        let mut r: Vec<(char, char)> = Vec::new();
        let mut first = true;
        loop {
            self.skip();
            if self.p.starts_with("[:") {
                let (name, rest) = self.p[2..].split_once(":]").ok_or(Bad)?;
                self.p = rest;
                match name.strip_prefix('^') {
                    Some(n) => r.extend(outside(posix(n).ok_or(Bad)?)),
                    None => r.extend(posix(name).ok_or(Bad)?),
                }
                first = false;
                continue;
            }
            let from = match self.next().ok_or(Bad)? {
                ']' if !first => break,
                // Reserved: nested sets and operations on sets.
                '[' => return Err(Bad),
                c @ ('&' | '~' | '-') if self.peek() == Some(c) => return Err(Bad),
                '\\' => match self.escape()? {
                    Escape::Char(c) => c,
                    Escape::Set(s) => {
                        r.extend(s);
                        first = false;
                        continue;
                    }
                    Escape::At(_) => return Err(Bad),
                },
                c => c,
            };
            first = false;
            self.skip();
            let to = if self.p.starts_with('-') && !self.p.starts_with("-]") && !self.p.starts_with("--") {
                self.next();
                self.skip();
                match self.next().ok_or(Bad)? {
                    '\\' => match self.escape()? {
                        Escape::Char(c) => c,
                        _ => return Err(Bad),
                    },
                    c => c,
                }
            } else {
                from
            };
            if to < from {
                return Err(Bad);
            }
            r.push((from, to));
        }
        Ok(self.class(r, not))
    }
}

#[derive(Clone, Debug)]
enum Op {
    Char(char),
    Class(Box<Class>),
    At(At),
    /// The first is preferred.
    Split(usize, usize),
    Jump(usize),
    Save(usize),
    Match,
}

struct Code(Vec<Op>);

impl Code {
    fn push(&mut self, op: Op) -> Result<usize, Bad> {
        if self.0.len() >= MAX_CODE {
            return Err(Bad);
        }
        self.0.push(op);
        Ok(self.0.len() - 1)
    }

    /// A split whose other way is set later.
    fn split(&mut self, greedy: bool, inner: usize) -> Result<usize, Bad> {
        self.push(if greedy { Op::Split(inner, 0) } else { Op::Split(0, inner) })
    }

    fn leave(&mut self, split: usize, greedy: bool) {
        let end = self.0.len();
        if let Op::Split(a, b) = &mut self.0[split] {
            *(if greedy { b } else { a }) = end;
        }
    }

    fn add(&mut self, n: &Node) -> Result<(), Bad> {
        match n {
            Node::Empty => {}
            Node::Char(c) => {
                self.push(Op::Char(*c))?;
            }
            Node::Class(c) => {
                self.push(Op::Class(c.clone()))?;
            }
            Node::At(a) => {
                self.push(Op::At(*a))?;
            }
            Node::Group(n, None) => self.add(n)?,
            Node::Group(n, Some(i)) => {
                self.push(Op::Save(i * 2))?;
                self.add(n)?;
                self.push(Op::Save(i * 2 + 1))?;
            }
            Node::Then(v) => v.iter().try_for_each(|n| self.add(n))?,
            Node::Or(v) => {
                let mut ends = Vec::new();
                for (i, n) in v.iter().enumerate() {
                    if i + 1 == v.len() {
                        self.add(n)?;
                        break;
                    }
                    let s = self.split(true, self.0.len() + 1)?;
                    self.add(n)?;
                    ends.push(self.push(Op::Jump(0))?);
                    self.leave(s, true);
                }
                let end = self.0.len();
                ends.into_iter().for_each(|e| self.0[e] = Op::Jump(end));
            }
            Node::Repeat(n, lo, hi, greedy) => {
                for _ in 0..if hi.is_none() { lo.saturating_sub(1) } else { *lo } {
                    // An empty body would never reach the limit.
                    let was = self.0.len();
                    self.add(n)?;
                    if self.0.len() == was {
                        break;
                    }
                }
                match hi {
                    None if *lo == 0 && !n.can_be_empty() => {
                        let s = self.split(*greedy, self.0.len() + 1)?;
                        self.add(n)?;
                        self.push(Op::Jump(s))?;
                        self.leave(s, *greedy);
                    }
                    // `(x+)?` for an x that can be empty: in the loop above its empty way would
                    // lead back to the split and be lost.
                    None => {
                        let skip = if *lo == 0 { Some(self.split(*greedy, self.0.len() + 1)?) } else { None };
                        let start = self.0.len();
                        self.add(n)?;
                        let again = self.split(*greedy, start)?;
                        self.leave(again, *greedy);
                        skip.into_iter().for_each(|s| self.leave(s, *greedy));
                    }
                    Some(hi) => {
                        let mut splits = Vec::new();
                        for _ in *lo..*hi {
                            let s = self.split(*greedy, self.0.len() + 1)?;
                            splits.push(s);
                            self.add(n)?;
                            if self.0.len() == s + 1 {
                                break;
                            }
                        }
                        splits.into_iter().for_each(|s| self.leave(s, *greedy));
                    }
                }
            }
        }
        Ok(())
    }
}

pub struct Regex {
    code: Vec<Op>,
    names: Vec<Option<String>>,
    /// The bytes a match can start with; None when it can be empty or start at a place only.
    first: Option<Box<[bool; 256]>>,
}

/// The states alive at one place, the preferred first.
struct States {
    list: Vec<u32>,
    /// Marked with the step they were added in.
    seen: Vec<u32>,
    slots: Vec<usize>,
}

const NONE: usize = usize::MAX;

fn word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl At {
    fn holds(self, prev: Option<char>, next: Option<char>) -> bool {
        match self {
            At::Start => prev.is_none(),
            At::End => next.is_none(),
            At::LineStart => prev.is_none_or(|c| c == '\n'),
            At::LineEnd => next.is_none_or(|c| c == '\n'),
            At::Word => word(prev) != word(next),
            At::NotWord => word(prev) == word(next),
        }
    }
}

enum Step {
    Go(usize),
    Restore(usize, usize),
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, Bad> {
        let mut p = Parser { p: pattern, flags: Flags::default(), names: vec![None], depth: 0 };
        let n = p.either()?;
        if !p.p.is_empty() {
            return Err(Bad);
        }
        let mut code = Code(Vec::new());
        code.add(&Node::Group(Box::new(n), Some(0)))?;
        code.push(Op::Match)?;
        let mut re = Regex { code: code.0, names: p.names, first: None };
        re.first = re.first_bytes();
        Ok(re)
    }

    fn first_bytes(&self) -> Option<Box<[bool; 256]>> {
        let mut set = Box::new([false; 256]);
        let mut seen = vec![false; self.code.len()];
        let mut todo = vec![0];
        while let Some(i) = todo.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            match &self.code[i] {
                Op::Char(c) => set[c.encode_utf8(&mut [0; 4]).as_bytes()[0] as usize] = true,
                Op::Class(c) => {
                    (0..128u8).filter(|b| c.has(*b as char)).for_each(|b| set[b as usize] = true);
                    set[128..].fill(true);
                }
                Op::Split(a, b) => todo.extend([*a, *b]),
                Op::Jump(a) => todo.push(*a),
                // Whether the place fits is checked later; what follows it must fit too.
                Op::At(_) | Op::Save(_) => todo.push(i + 1),
                Op::Match => return None,
            }
        }
        Some(set)
    }

    /// Adds the state at `i` and all it leads to without reading, in order of preference.
    #[allow(clippy::too_many_arguments)]
    fn enter(&self, to: &mut States, mark: u32, i: usize, at: usize, around: (Option<char>, Option<char>), slots: &mut [usize], todo: &mut Vec<Step>) {
        todo.push(Step::Go(i));
        while let Some(s) = todo.pop() {
            let mut i = match s {
                Step::Restore(k, v) => {
                    slots[k] = v;
                    continue;
                }
                Step::Go(i) => i,
            };
            while to.seen[i] != mark {
                to.seen[i] = mark;
                match &self.code[i] {
                    Op::Jump(a) => i = *a,
                    Op::Split(a, b) => {
                        todo.push(Step::Go(*b));
                        i = *a;
                    }
                    Op::At(a) if a.holds(around.0, around.1) => i += 1,
                    Op::At(_) => break,
                    Op::Save(k) => {
                        if *k < slots.len() {
                            todo.push(Step::Restore(*k, slots[*k]));
                            slots[*k] = at;
                        }
                        i += 1;
                    }
                    _ => {
                        to.list.push(i as u32);
                        let n = slots.len();
                        to.slots[i * n..(i + 1) * n].copy_from_slice(slots);
                        break;
                    }
                }
            }
        }
    }

    /// The first match from `from` on, its places in `out`; with no `out` the end is not looked for.
    fn run(&self, text: &str, from: usize, out: &mut [usize]) -> bool {
        let n = out.len();
        let states = || States { list: Vec::new(), seen: vec![0; self.code.len()], slots: vec![0; self.code.len() * n] };
        let (mut now, mut next) = (states(), states());
        let (mut fresh, mut todo) = (vec![NONE; n], Vec::new());
        let bytes = text.as_bytes();
        let (mut at, mut mark, mut found) = (from, 1, false);
        let mut prev = text[..from].chars().next_back();
        loop {
            if now.list.is_empty() {
                if found {
                    return true;
                }
                if let Some(first) = &self.first {
                    // Nothing is under way: on to a byte a match can start with.
                    let Some(skip) = bytes[at..].iter().position(|b| first[*b as usize]) else { return false };
                    // A continuation byte in the set belongs to a character that starts earlier.
                    let mut to = at + skip;
                    while !text.is_char_boundary(to) {
                        to -= 1;
                    }
                    if to > at {
                        at = to;
                        // What was seen belongs to the place left.
                        mark += 1;
                        prev = text[..at].chars().next_back();
                    }
                }
            }
            let c = text[at..].chars().next();
            if !found {
                fresh.fill(NONE);
                self.enter(&mut now, mark, 0, at, (prev, c), &mut fresh, &mut todo);
            }
            mark += 1;
            let after = at + c.map_or(0, char::len_utf8);
            let peek = if after < bytes.len() { text[after..].chars().next() } else { None };
            for k in 0..now.list.len() {
                let i = now.list[k] as usize;
                let hit = match (&self.code[i], c) {
                    (Op::Match, _) => {
                        found = true;
                        out.copy_from_slice(&now.slots[i * n..(i + 1) * n]);
                        if n == 0 {
                            return true;
                        }
                        // What follows is less preferred.
                        break;
                    }
                    (Op::Char(x), Some(c)) => *x == c,
                    (Op::Class(x), Some(c)) => x.has(c),
                    _ => false,
                };
                if hit {
                    self.enter(&mut next, mark, i + 1, after, (c, peek), &mut now.slots[i * n..(i + 1) * n], &mut todo);
                }
            }
            if c.is_none() {
                return found;
            }
            std::mem::swap(&mut now, &mut next);
            next.list.clear();
            (prev, at) = (c, after);
        }
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.run(text, 0, &mut [])
    }

    /// Every match replaced; `$1`, `$name` and `${name}` stand for groups, `$$` for the sign.
    pub fn replace_all<'t>(&self, text: &'t str, with: &str) -> Cow<'t, str> {
        let mut slots = vec![NONE; self.names.len() * 2];
        let mut out = String::new();
        let (mut done, mut from, mut any, mut last) = (0, 0, false, NONE);
        while from <= text.len() && self.run(text, from, &mut slots) {
            let (a, b) = (slots[0], slots[1]);
            if a == b {
                // No empty match right after another match.
                from = b + text[b..].chars().next().map_or(1, char::len_utf8);
                if a == last {
                    continue;
                }
            } else {
                from = b;
            }
            any = true;
            last = b;
            out.push_str(&text[done..a]);
            self.fill(&mut out, with, text, &slots);
            done = b;
        }
        if !any {
            return Cow::Borrowed(text);
        }
        out.push_str(&text[done..]);
        Cow::Owned(out)
    }

    fn fill(&self, out: &mut String, with: &str, text: &str, slots: &[usize]) {
        let mut rest = with;
        while let Some(i) = rest.find('$') {
            out.push_str(&rest[..i]);
            let r = &rest[i + 1..];
            if let Some(r) = r.strip_prefix('$') {
                out.push('$');
                rest = r;
                continue;
            }
            let braced = r.strip_prefix('{').and_then(|r| r.split_once('}'));
            let (name, r) = braced.unwrap_or_else(|| r.split_at(r.bytes().position(|b| !b.is_ascii_alphanumeric() && b != b'_').unwrap_or(r.len())));
            if name.is_empty() && braced.is_none() {
                out.push('$');
                rest = r;
                continue;
            }
            let group = name.parse().ok().or_else(|| self.names.iter().position(|n| n.as_deref() == Some(name)));
            if let Some(&[a, b]) = group.and_then(|g: usize| slots.as_chunks::<2>().0.get(g)) {
                if a != NONE && b != NONE {
                    out.push_str(&text[a..b]);
                }
            }
            rest = r;
        }
        out.push_str(rest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(re: &str, text: &str, with: &str) -> String {
        Regex::new(re).unwrap_or_else(|_| panic!("{re}")).replace_all(text, with).into_owned()
    }

    #[test]
    fn matches() {
        for (re, yes, no) in [
            ("abc", "xabcx", "ab"),
            ("^a.c$", "abc", "xabc"),
            (r"^\d{4}-\d{2}$", "2026-12", "2026-1"),
            ("(?i)szép", "SZÉP", "szep"),
            ("(?i)[à-é]x", "Éx", "zx"),
            ("[^a-c]", "d", "abc"),
            (r"\bfoo\b", "a foo b", "food"),
            ("a|b|", "", "\0never"),
            ("(?m)^b$", "a\nb\nc", "ab"),
            ("(?s)a.b", "a\nb", "ab"),
            ("a.b", "axb", "a\nb"),
            ("[[:digit:]x]+$", "ax1", "a"),
            (r"[]\-a]", "-", "b"),
            (r"c??\b\W", "cx\n", "c1"),
            ("(?x) a b # note\n c", "abc", "a b c"),
            (r"\x41\u{42}", "AB", "ab"),
            ("^(a*)*$", "aaaa", "aab"),
            ("(?:ab){2,3}$", "ababab", "ab"),
        ] {
            let r = Regex::new(re).unwrap_or_else(|_| panic!("{re}"));
            assert!(r.is_match(yes), "{re} in {yes}");
            assert!(no == "\0never" || !r.is_match(no), "{re} not in {no}");
        }
    }

    #[test]
    fn bad_patterns_are_errors() {
        for re in ["(", ")", "[", "[b-a]", "*a", "a{2,1}", "a{", r"\q", "(?z)", "(?<a>x)(?<a>y)", r"\p{L}", "a{99999}", r"(a{500}){500}", "[a&&b]"] {
            assert!(Regex::new(re).is_err(), "{re}");
        }
        assert!(Regex::new(&"(".repeat(100_000)).is_err());
    }

    #[test]
    fn replaces() {
        assert_eq!(sub(r"(\w+)-(\w+)", "one-two three-four", "$2-$1"), "two-one four-three");
        assert_eq!(sub(r"(?P<n>\d+)", "a12b3", "<${n}>$$"), "a<12>$b<3>$");
        assert_eq!(sub("x*", "axb", "-"), "-a-b-");
        assert_eq!(sub("a+?", "aaa", "b"), "bbb");
        assert_eq!(sub("(a)|b", "ab", "[$1]"), "[a][]");
        assert_eq!(sub("a|ab", "ab", "x"), "xb");
        assert_eq!(sub("é", "aéa", "e"), "aea");
        assert_eq!(sub("", "áb", "-"), "-á-b-");
        assert_eq!(sub("z", "abc", "x"), "abc");
        assert_eq!(sub(r".{2}??", "ab", "-"), "-");
        assert_eq!(sub(r"(?:c??)*", "xc", "-"), "-x-c-");
        assert_eq!(sub("a", "a", "$1x $"), " $");
    }

    #[test]
    fn a_hard_pattern_stays_fast() {
        let text = "a".repeat(20_000);
        assert!(!Regex::new("(a*)*(a|aa)*b").unwrap().is_match(&text));
    }
}
