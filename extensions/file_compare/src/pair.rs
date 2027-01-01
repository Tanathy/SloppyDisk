//! Two texts, the rows they make together, and the edits that bring them closer.

use crate::diff::{self, Row};
use crate::text::{Line, Text};
use std::collections::HashMap;
use std::ops::Range;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Opts {
    pub ignore_case: bool,
    pub ignore_space: bool,
}

/// What one edit replaced: enough to take it back.
struct Edit {
    side: usize,
    at: usize,
    old: Vec<Line>,
    new: usize,
    state: usize,
}

/// Lines as numbers, equal where the lines count as equal.
#[derive(Default)]
pub struct Ids {
    known: HashMap<String, u32>,
    of: [Vec<u32>; 2],
}

pub struct Pair {
    pub text: [Text; 2],
    pub rows: Vec<Row>,
    /// Rows that differ, in runs.
    pub blocks: Vec<Range<usize>>,
    ids: Ids,
    opts: Opts,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    edits: usize,
    /// Characters that differ within changed rows, for those already drawn.
    inside: HashMap<usize, [Vec<Range<usize>>; 2]>,
}

fn key(l: &str, o: Opts) -> String {
    let s = if o.ignore_space { l.split_whitespace().collect::<Vec<_>>().join(" ") } else { l.to_string() };
    if o.ignore_case { s.to_lowercase() } else { s }
}

pub fn compare(text: [&[Line]; 2], opts: Opts) -> (Ids, Vec<Row>) {
    let mut ids = Ids::default();
    for (t, of) in text.into_iter().zip(&mut ids.of) {
        *of = diff::numbered(t.iter().map(|l| l.text.as_str()), &mut ids.known, |l| key(l, opts));
    }
    let rows = diff::rows(&ids.of[0], &ids.of[1]);
    (ids, rows)
}

fn blocks(rows: &[Row]) -> Vec<Range<usize>> {
    let mut v: Vec<Range<usize>> = Vec::new();
    for (i, _) in rows.iter().enumerate().filter(|(_, r)| !r.same) {
        match v.last_mut() {
            Some(b) if b.end == i => b.end += 1,
            _ => v.push(i..i + 1),
        }
    }
    v
}

impl Pair {
    pub fn new(text: [Text; 2], opts: Opts) -> Pair {
        let (ids, rows) = compare([&text[0].lines, &text[1].lines], opts);
        let mut p = Pair { text, rows: Vec::new(), blocks: Vec::new(), ids, opts, undo: Vec::new(), redo: Vec::new(), edits: 0, inside: HashMap::new() };
        p.show(rows);
        p
    }

    /// The result of a `compare` with other options.
    pub fn take(&mut self, (ids, rows): (Ids, Vec<Row>), opts: Opts) {
        (self.ids, self.opts) = (ids, opts);
        self.show(rows);
    }

    fn show(&mut self, rows: Vec<Row>) {
        self.blocks = blocks(&rows);
        self.rows = rows;
        self.inside.clear();
    }

    pub fn line(&self, row: usize, side: usize) -> Option<usize> {
        self.rows.get(row).and_then(|r| if side == 0 { r.left } else { r.right }).map(|l| l as usize)
    }

    /// The lines of `side` in some rows; where they would be if there are none.
    pub fn lines(&self, rows: Range<usize>, side: usize) -> Range<usize> {
        let mut own = rows.clone().filter_map(|r| self.line(r, side));
        match own.next() {
            Some(a) => a..own.next_back().unwrap_or(a) + 1,
            None => {
                let at = (0..rows.start).rev().find_map(|r| self.line(r, side)).map_or(0, |l| l + 1);
                at..at
            }
        }
    }

    pub fn inside(&mut self, row: usize) -> &[Vec<Range<usize>>; 2] {
        let (a, b) = (self.line(row, 0), self.line(row, 1));
        self.inside.entry(row).or_insert_with(|| match (a, b) {
            (Some(a), Some(b)) => diff::inside(&self.text[0].lines[a].text, &self.text[1].lines[b].text),
            _ => Default::default(),
        })
    }

    /// Replaces lines; what was there.
    fn put(&mut self, side: usize, at: usize, n: usize, new: Vec<Line>) -> Vec<Line> {
        let ids = diff::numbered(new.iter().map(|l| l.text.as_str()), &mut self.ids.known, |l| key(l, self.opts));
        self.ids.of[side].splice(at..at + n, ids);
        let old = self.text[side].replace(at, n, new);
        self.show(diff::rows(&self.ids.of[0], &self.ids.of[1]));
        old
    }

    fn edit(&mut self, side: usize, at: Range<usize>, new: Vec<Line>) {
        let n = new.len();
        let old = self.put(side, at.start, at.len(), new);
        self.undo.push(Edit { side, at: at.start, old, new: n, state: self.text[side].state });
        self.redo.clear();
        self.edits += 1;
        self.text[side].state = self.edits;
    }

    /// The rows of the other side come to `side`.
    pub fn copy(&mut self, rows: Range<usize>, side: usize) {
        if self.text[side].fixed || rows.clone().all(|r| self.rows[r].same) {
            return;
        }
        let (from, to) = (self.lines(rows.clone(), 1 - side), self.lines(rows, side));
        let new = self.text[side].adopt(&self.text[1 - side].lines[from], to.start, to.len());
        self.edit(side, to, new);
    }

    /// Writes one line, or a new one where the side has none.
    pub fn write(&mut self, row: usize, side: usize, text: String) {
        let at = self.lines(row..row + 1, side);
        let old = self.text[side].lines[at.clone()].first();
        if self.text[side].fixed || old.is_some_and(|l| l.text == text) {
            return;
        }
        let new = match old {
            Some(l) => vec![Line { text, end: l.end }],
            None => self.text[side].adopt(&[Line { text, end: "\n" }], at.start, 0),
        };
        self.edit(side, at, new);
    }

    /// An empty line before the row.
    pub fn insert(&mut self, row: usize, side: usize) {
        let at = self.lines(row..row + 1, side).start;
        if !self.text[side].fixed {
            let new = self.text[side].adopt(&[Line { text: String::new(), end: "\n" }], at, 0);
            self.edit(side, at..at, new);
        }
    }

    pub fn delete(&mut self, rows: Range<usize>, side: usize) {
        let at = self.lines(rows, side);
        if !self.text[side].fixed && !at.is_empty() {
            self.edit(side, at, Vec::new());
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Takes back the last edit, or `again` the last one taken back. Its side and line.
    pub fn undo(&mut self, again: bool) -> Option<(usize, usize)> {
        let e = if again { self.redo.pop() } else { self.undo.pop() }?;
        let n = e.old.len();
        let old = self.put(e.side, e.at, e.new, e.old);
        let state = std::mem::replace(&mut self.text[e.side].state, e.state);
        let back = Edit { side: e.side, at: e.at, old, new: n, state };
        if again { self.undo.push(back) } else { self.redo.push(back) }
        Some((e.side, e.at))
    }

    pub fn changed(&self) -> bool {
        self.text.iter().any(Text::changed)
    }
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    fn pair(name: &str, a: &str, b: &str) -> Pair {
        let load = |s: &str, t: &str| {
            let p = std::env::temp_dir().join(format!("sc_pair_{name}_{s}_{}", std::process::id()));
            std::fs::write(&p, t).unwrap();
            let t = Text::load(&p).unwrap().unwrap();
            std::fs::remove_file(&p).unwrap();
            t
        };
        Pair::new([load("a", a), load("b", b)], Opts::default())
    }

    fn told(p: &Pair, side: usize) -> String {
        p.text[side].lines.iter().flat_map(|l| [l.text.as_str(), l.end]).collect()
    }

    #[test]
    fn blocks_go_over_and_back() {
        let (a, b) = ("1\n2\n3\n4\n5\n", "1\r\nx\r\n3\r\n5\r\n6");
        let mut p = pair("copy", a, b);
        assert_eq!(p.blocks, [1..2, 3..4, 5..6]);
        p.copy(1..2, 1);
        p.copy(3..4, 1);
        assert_eq!(told(&p, 1), "1\r\n2\r\n3\r\n4\r\n5\r\n6");
        assert_eq!(p.blocks, [5..6]);
        // What only the other side has goes.
        p.copy(5..6, 1);
        assert_eq!(told(&p, 1), "1\r\n2\r\n3\r\n4\r\n5\r\n");
        assert!(p.blocks.is_empty() && p.text[1].changed() && !p.text[0].changed());
        while p.undo(false).is_some() {}
        assert_eq!(told(&p, 1), b);
        assert!(!p.changed());
        while p.undo(true).is_some() {}
        assert_eq!(told(&p, 1), "1\r\n2\r\n3\r\n4\r\n5\r\n");
        assert_eq!(told(&p, 0), a);
    }

    #[test]
    fn lines_are_edited() {
        let mut p = pair("edit", "a\nb\nc", "a\nc");
        p.write(1, 1, "b".into());
        assert_eq!(told(&p, 1), "a\nb\nc");
        assert!(p.blocks.is_empty());
        p.insert(0, 0);
        p.write(0, 0, "top".into());
        assert_eq!(told(&p, 0), "top\na\nb\nc");
        p.delete(0..2, 0);
        assert_eq!(told(&p, 0), "b\nc");
        p.write(1, 0, "b".into());
        p.undo(false);
        assert_eq!(told(&p, 0), "top\na\nb\nc");
        p.text[0].fixed = true;
        p.delete(0..1, 0);
        assert_eq!(told(&p, 0), "top\na\nb\nc");
    }

    #[test]
    fn what_does_not_count() {
        let p = pair("ignore", "Let  a = 1;\nx", "let a =\t1; \nX");
        let n = |ignore_case, ignore_space| compare([&p.text[0].lines, &p.text[1].lines], Opts { ignore_case, ignore_space }).1.iter().filter(|r| r.same).count();
        assert_eq!([n(false, false), n(true, false), n(false, true), n(true, true)], [0, 1, 0, 2]);
    }
}
