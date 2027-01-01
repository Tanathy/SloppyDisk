//! Which lines of two texts belong together.

use std::collections::HashMap;

/// Edits Myers' search goes up to before the rest counts as replaced.
const MOST_EDITS: usize = 2000;

/// Pairs (of `a`, of `b`) of equal items, both ascending.
pub fn matches(a: &[u32], b: &[u32]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    // Parts still to compare; the later one lies below.
    let mut todo = vec![(0, a.len(), 0, b.len())];
    while let Some((mut a0, mut a1, mut b0, mut b1)) = todo.pop() {
        while a0 < a1 && b0 < b1 && a[a0] == b[b0] {
            out.push((a0, b0));
            (a0, b0) = (a0 + 1, b0 + 1);
        }
        while a0 < a1 && b0 < b1 && a[a1 - 1] == b[b1 - 1] {
            (a1, b1) = (a1 - 1, b1 - 1);
            out.push((a1, b1));
        }
        if a0 == a1 || b0 == b1 {
            continue;
        }
        let fixed = anchors(&a[a0..a1], &b[b0..b1]);
        if fixed.is_empty() {
            myers(&a[a0..a1], &b[b0..b1], |x, y| out.push((a0 + x, b0 + y)));
            continue;
        }
        let (mut x, mut y) = (a0, b0);
        for (i, j) in fixed {
            let (i, j) = (a0 + i, b0 + j);
            todo.push((x, i, y, j));
            out.push((i, j));
            (x, y) = (i + 1, j + 1);
        }
        todo.push((x, a1, y, b1));
    }
    out.sort_unstable();
    out
}

/// Items that are in both exactly once, in the longest order they share.
fn anchors(a: &[u32], b: &[u32]) -> Vec<(usize, usize)> {
    let mut at: HashMap<u32, (usize, usize, usize, usize)> = HashMap::new();
    for (i, x) in a.iter().enumerate() {
        let e = at.entry(*x).or_default();
        (e.0, e.1) = (e.0 + 1, i);
    }
    for (j, x) in b.iter().enumerate() {
        if let Some(e) = at.get_mut(x) {
            (e.2, e.3) = (e.2 + 1, j);
        }
    }
    let mut once: Vec<(usize, usize)> = at.values().filter(|e| e.0 == 1 && e.2 == 1).map(|e| (e.1, e.3)).collect();
    once.sort_unstable();
    // `piles[k]`: the last pair of the best row of length k + 1.
    let (mut piles, mut before): (Vec<usize>, Vec<Option<usize>>) = (Vec::new(), Vec::with_capacity(once.len()));
    for (n, p) in once.iter().enumerate() {
        let k = piles.partition_point(|&t| once[t].1 < p.1);
        before.push(k.checked_sub(1).map(|k| piles[k]));
        if k == piles.len() { piles.push(n) } else { piles[k] = n }
    }
    let mut out: Vec<(usize, usize)> = std::iter::successors(piles.last().copied(), |&n| before[n]).map(|n| once[n]).collect();
    out.reverse();
    out
}

/// E. W. Myers, An O(ND) Difference Algorithm and Its Variations (1986).
fn myers(a: &[u32], b: &[u32], mut hit: impl FnMut(usize, usize)) {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let most = (a.len() + b.len()).min(MOST_EDITS) as isize;
    let mid = most + 1;
    let mut v = vec![0isize; 2 * mid as usize + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let down = |v: &[isize], at: &dyn Fn(isize) -> usize, d: isize, k: isize| k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]);
    for d in 0..=most {
        // Only what this step can reach.
        trace.push(v[(mid - d - 1) as usize..=(mid + d + 1) as usize].to_vec());
        for k in (-d..=d).step_by(2) {
            let at = |k: isize| (mid + k) as usize;
            let mut x = if down(&v, &at, d, k) { v[at(k + 1)] } else { v[at(k - 1)] + 1 };
            while x < n && x - k < m && x - k >= 0 && a[x as usize] == b[(x - k) as usize] {
                x += 1;
            }
            v[at(k)] = x;
            if x < n || x - k < m {
                continue;
            }
            let (mut x, mut y) = (n, m);
            for d in (0..=d).rev() {
                let (v, k) = (&trace[d as usize], x - y);
                let at = |k: isize| (k + d + 1) as usize;
                let from = if down(v, &at, d, k) { k + 1 } else { k - 1 };
                let (x0, y0) = if d == 0 { (0, 0) } else { (v[at(from)], v[at(from)] - from) };
                while x > x0 && y > y0 {
                    (x, y) = (x - 1, y - 1);
                    hit(x as usize, y as usize);
                }
                (x, y) = (x0, y0);
            }
            return;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Row {
    pub left: Option<u32>,
    pub right: Option<u32>,
    pub same: bool,
}

/// The two texts in rows: equal lines beside each other, those between them in pairs as far as they go.
pub fn rows(a: &[u32], b: &[u32]) -> Vec<Row> {
    let mut out = Vec::with_capacity(a.len().max(b.len()));
    let (mut i, mut j) = (0, 0);
    for (x, y) in matches(a, b).into_iter().chain([(a.len(), b.len())]) {
        for k in 0..(x - i).max(y - j) {
            let of = |from: usize, to: usize| (from + k < to).then_some((from + k) as u32);
            out.push(Row { left: of(i, x), right: of(j, y), same: false });
        }
        if x < a.len() {
            out.push(Row { left: Some(x as u32), right: Some(y as u32), same: true });
        }
        (i, j) = (x + 1, y + 1);
    }
    out
}

/// Numbers that are equal where `key` is.
pub fn numbered<'a>(lines: impl Iterator<Item = &'a str>, known: &mut HashMap<String, u32>, key: impl Fn(&str) -> String) -> Vec<u32> {
    lines
        .map(|l| {
            let n = known.len() as u32;
            *known.entry(key(l)).or_insert(n)
        })
        .collect()
}

/// The characters of two lines that the other one does not have, as ranges.
pub fn inside(a: &str, b: &str) -> [Vec<std::ops::Range<usize>>; 2] {
    // Words stay whole: single letters that happen to be in both tell nothing.
    let words = |s: &str| {
        let mut v: Vec<(usize, String)> = Vec::new();
        let mut last = false;
        for (i, c) in s.chars().enumerate() {
            let word = c.is_alphanumeric() || c == '_';
            match v.last_mut() {
                Some(w) if word && last => w.1.push(c),
                _ => v.push((i, c.into())),
            }
            last = word;
        }
        v
    };
    let (wa, wb) = (words(a), words(b));
    let mut known = HashMap::new();
    let mut ids = |w: &[(usize, String)]| numbered(w.iter().map(|w| w.1.as_str()), &mut known, str::to_string);
    let (ia, ib) = (ids(&wa), ids(&wb));
    let m = matches(&ia, &ib);
    let other = |w: &[(usize, String)], hit: std::collections::HashSet<usize>| {
        let mut v: Vec<std::ops::Range<usize>> = Vec::new();
        for (_, (at, t)) in w.iter().enumerate().filter(|(k, _)| !hit.contains(k)) {
            let r = *at..*at + t.chars().count();
            match v.last_mut() {
                Some(l) if l.end == r.start => l.end = r.end,
                _ => v.push(r),
            }
        }
        v
    };
    [other(&wa, m.iter().map(|m| m.0).collect()), other(&wb, m.iter().map(|m| m.1).collect())]
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    fn told(a: &str, b: &str) -> String {
        let ids = |s: &str| s.bytes().map(u32::from).collect::<Vec<_>>();
        let c = |s: &str, i: Option<u32>| i.map_or('.', |i| s.as_bytes()[i as usize] as char);
        rows(&ids(a), &ids(b)).iter().map(|r| if r.same { c(a, r.left).to_string() } else { format!("({}{})", c(a, r.left), c(b, r.right)) }).collect()
    }

    #[test]
    fn lines_are_paired() {
        for (a, b, want) in [
            ("", "", ""),
            ("abc", "abc", "abc"),
            ("", "ab", "(.a)(.b)"),
            ("abc", "", "(a.)(b.)(c.)"),
            ("abcd", "abxd", "ab(cx)d"),
            ("abcd", "acd", "a(b.)cd"),
            ("aaa", "aaaa", "aaa(.a)"),
        ] {
            assert_eq!(told(a, b), want, "{a} {b}");
        }
    }

    /// Against the plain table of the longest common part.
    #[test]
    fn as_many_as_can_be() {
        let mut x = 7u32;
        let mut next = |n: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x % n
        };
        for _ in 0..300 {
            let (la, lb, kinds) = (next(30), next(30), 2 + next(4));
            // No item is unique: nothing is fixed in advance.
            let a: Vec<u32> = (0..la).map(|_| next(kinds)).flat_map(|v| [v, v]).collect();
            let b: Vec<u32> = (0..lb).map(|_| next(kinds)).flat_map(|v| [v, v]).collect();
            let m = matches(&a, &b);
            assert!(m.iter().all(|(i, j)| a[*i] == b[*j]) && m.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1), "{a:?} {b:?} {m:?}");
            let mut t = vec![vec![0; b.len() + 1]; a.len() + 1];
            for i in 0..a.len() {
                for j in 0..b.len() {
                    t[i + 1][j + 1] = if a[i] == b[j] { t[i][j] + 1 } else { t[i][j + 1].max(t[i + 1][j]) };
                }
            }
            assert_eq!(m.len(), t[a.len()][b.len()], "{a:?} {b:?}");
        }
    }

    #[test]
    fn large_and_different() {
        let a: Vec<u32> = (0..200_000).map(|i| i % 7).collect();
        let b: Vec<u32> = (0..200_000).map(|i| i % 5 + 100).collect();
        assert!(matches(&a, &b).is_empty());
        let c: Vec<u32> = (0..200_000).filter(|i| i % 1000 != 0).collect();
        assert_eq!(matches(&(0..200_000).collect::<Vec<_>>(), &c).len(), c.len());
    }

    #[test]
    fn words_of_a_line() {
        assert_eq!(inside("let a = 1;", "let bb = 1;"), [vec![4..5], vec![4..6]]);
        assert_eq!(inside("same", "same"), [vec![], vec![]]);
        assert_eq!(inside("", "ő b"), [vec![], vec![0..3]]);
    }
}
