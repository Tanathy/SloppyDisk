//! A disk as a grid of small blocks: where its data is, and how far the copying got with it.

use guirust::geom::{pos, vec2, Color, Rect};
use guirust::ui::Ui;
use std::ops::Range;

/// Side of a block and the room between two, in points.
const SIDE: f32 = 6.0;
const GAP: f32 = 1.0;
/// A map keeps no detail finer than this part of its disk: no grid has as many blocks.
const FINEST: u64 = 1 << 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Block {
    Free,
    /// Data nothing was done with yet.
    Waiting,
    /// Where the work is.
    Now,
    Copied,
    Verified,
    Faulty,
}

impl Block {
    pub const ALL: [Block; 6] = [Block::Free, Block::Waiting, Block::Now, Block::Copied, Block::Verified, Block::Faulty];

    pub fn color(self) -> Color {
        let c = sc_api::palette();
        match self {
            Block::Free => mix(c.button, c.text, 0.04),
            Block::Waiting => mix(c.button, c.text, 0.2),
            Block::Now => c.text,
            Block::Copied => c.block,
            Block::Verified => c.block_done,
            Block::Faulty => c.warn,
        }
    }
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::rgb(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b))
}

/// `used` with the gaps closed that no grid of a disk of `size` bytes can show; in order.
pub fn coarse(used: &[Range<u64>], size: u64) -> Vec<Range<u64>> {
    let grain = (size / FINEST).max(1);
    let mut v: Vec<Range<u64>> = Vec::new();
    for r in used {
        match v.last_mut() {
            Some(l) if r.start < l.end + grain => l.end = l.end.max(r.end),
            _ => v.push(r.clone()),
        }
    }
    v
}

/// Columns and rows of the grid in a room of this size.
fn grid(w: f32, h: f32) -> (usize, usize) {
    let n = |x: f32| (((x + GAP) / (SIDE + GAP)) as usize).max(1);
    (n(w), n(h))
}

/// `h` without what is too little for one more row.
pub fn whole(h: f32) -> f32 {
    grid(0.0, h).1 as f32 * (SIDE + GAP) - GAP
}

/// How many blocks a grid of this size has.
pub fn count(w: f32, h: f32) -> usize {
    let (cols, rows) = grid(w, h);
    cols * rows
}

/// First byte of block `i` of `n`.
fn start(i: usize, n: usize, size: u64) -> u64 {
    (i as u128 * size as u128).div_ceil(n as u128) as u64
}

/// The blocks a stretch lies in.
fn within(r: &Range<u64>, n: usize, size: u64) -> Range<usize> {
    let at = |b: u64| (b as u128 * n as u128 / size.max(1) as u128) as usize;
    if r.start >= r.end { 0..0 } else { at(r.start).min(n)..(at(r.end - 1) + 1).min(n) }
}

/// Which of `n` blocks have anything of `data` in them.
pub fn filled(n: usize, size: u64, data: impl IntoIterator<Item = Range<u64>>) -> Vec<bool> {
    let mut v = vec![false; n];
    for r in data {
        v[within(&r, n, size)].fill(true);
    }
    v
}

/// When the copying comes to each block, counted in the bytes done before; an empty range:
/// it never does.
pub struct Turns(Vec<Range<u64>>);

impl Turns {
    /// `runs`: (place on the disk, bytes copied before it).
    pub fn new(n: usize, size: u64, runs: impl IntoIterator<Item = (Range<u64>, u64)>) -> Turns {
        let mut v = vec![Range { start: u64::MAX, end: 0 }; n];
        for (r, before) in runs {
            for i in within(&r, n, size) {
                let (a, b) = (r.start.max(start(i, n, size)), r.end.min(start(i + 1, n, size)));
                v[i].start = v[i].start.min(before + a - r.start);
                v[i].end = v[i].end.max(before + b - r.start);
            }
        }
        Turns(v)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// `again`: everything is copied, `done` counts what was read back.
    pub fn block(&self, i: usize, done: u64, again: bool, faults: &[Range<u64>]) -> Block {
        let t = &self.0[i];
        if t.start >= t.end {
            return Block::Free;
        }
        // In order and apart: the first that ends after the block begins is the one to look at.
        let near = faults.partition_point(|f| f.end <= t.start);
        if faults.get(near).is_some_and(|f| f.start < t.end) {
            return Block::Faulty;
        }
        match (t.end <= done, t.start <= done) {
            (true, _) if again => Block::Verified,
            (true, _) => Block::Copied,
            (_, true) => Block::Now,
            _ if again => Block::Copied,
            _ => Block::Waiting,
        }
    }
}

/// Fills `h` points of the width that is left; `size` bytes, a line where each of `borders`
/// is, the colour of each block by its number among all of them.
pub fn show(ui: &mut Ui, h: f32, size: u64, borders: &[u64], color: impl Fn(usize) -> Color) {
    let (cols, rows) = grid(ui.available_width(), h);
    let r = ui.allocate(vec2(ui.available_width(), h));
    let step = SIDE + GAP;
    // What the blocks leave free is the same on both sides.
    let x0 = r.left() + ((r.width() - cols as f32 * step + GAP) * 0.5).floor().max(0.0);
    let at = |c: usize, l: usize| pos(x0 + c as f32 * step, r.top() + l as f32 * step);
    let p = ui.painter();
    for i in 0..cols * rows {
        p.rect(Rect::from_min_size(at(i % cols, i / cols), vec2(SIDE, SIDE)), 0.0, color(i));
    }
    let line = sc_api::palette().text_dim;
    for b in borders {
        let i = within(&(*b..b + 1), cols * rows, size).start;
        if i == 0 || i >= cols * rows {
            continue;
        }
        // Down between the two blocks, and along the rows from there to both edges.
        let (c, l) = (i % cols, i / cols);
        let (a, right) = (at(c, l), at(cols, l).x - GAP);
        let bar = |x0: f32, y0: f32, x1: f32, y1: f32| p.rect(Rect::from_min_max(pos(x0, y0), pos(x1, y1)), 0.0, line);
        if l > 0 {
            bar(a.x - if c > 0 { GAP } else { 0.0 }, a.y - GAP, right, a.y);
        }
        if c > 0 {
            bar(a.x - GAP, a.y, a.x, a.y + SIDE);
            if l + 1 < rows {
                bar(x0, a.y + SIDE, a.x, a.y + step);
            }
        }
    }
}

/// One block of the grid, beside a text.
pub fn sample(ui: &Ui, left: f32, center: f32, color: Color) {
    ui.painter().rect(Rect::from_min_size(pos(left, (center - SIDE * 0.5).round()), vec2(SIDE, SIDE)), 0.0, color);
}

/// Room a `sample` takes, with what keeps it off its text.
pub const SAMPLE: f32 = SIDE + 6.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_is_in_one_block() {
        for (n, size) in [(7, 1000u64), (1000, 7), (4096, 3 << 40), (3, 3)] {
            for i in 0..n {
                let r = start(i, n, size)..start(i + 1, n, size);
                if r.start < r.end {
                    assert_eq!(within(&r, n, size), i..i + 1, "{n} {size} {i}");
                }
            }
            assert_eq!(within(&(0..size), n, size).end, n.min(within(&(size - 1..size), n, size).end));
        }
        assert_eq!(filled(4, 100, [30..40, 90..90, 74..76]), [false, true, true, true]);
    }

    #[test]
    fn a_block_goes_through_the_copying() {
        // Four blocks of 100; the data is copied in the order written here.
        let t = Turns::new(4, 400, [(0..50, 0), (100..300, 50)]);
        let row = |done, again, faults: &[Range<u64>]| (0..4).map(|i| t.block(i, done, again, faults)).collect::<Vec<_>>();
        use Block::*;
        assert_eq!(row(0, false, &[]), [Now, Waiting, Waiting, Free]);
        assert_eq!(row(70, false, &[]), [Copied, Now, Waiting, Free]);
        assert_eq!(row(250, false, &[]), [Copied, Copied, Copied, Free]);
        assert_eq!(row(60, true, &[]), [Verified, Now, Copied, Free]);
        assert_eq!(row(250, true, &[10..11, 160..161]), [Faulty, Verified, Faulty, Free]);
    }

    #[test]
    fn small_gaps_are_not_kept() {
        let size = FINEST * 10;
        assert_eq!(coarse(&[0..5, 9..20, 40..50], size), [0..20, 40..50]);
        assert_eq!(coarse(&[0..5, 9..20], 100), [0..5, 9..20]);
    }
}
