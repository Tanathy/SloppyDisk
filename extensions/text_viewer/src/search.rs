//! Searching a text without regard to case.

use std::ops::Range;

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// The length of the match at the start of `hay`.
fn matches(hay: &str, needle: &[char]) -> Option<usize> {
    let mut chars = hay.chars();
    let same = needle.iter().all(|n| chars.next().is_some_and(|c| fold(c) == *n));
    same.then(|| hay.len() - chars.as_str().len())
}

/// The next match that starts at `from` or behind it, or with `back` the last one in front of
/// it; past the end it goes on at the other.
pub fn find(hay: &str, needle: &str, from: usize, back: bool) -> Option<Range<usize>> {
    let needle: Vec<char> = needle.chars().map(fold).collect();
    let first = *needle.first()?;
    // Only bytes a match can start with are looked at closer.
    let mut starts = [false; 256];
    for c in [first].into_iter().chain(first.to_uppercase()) {
        starts[c.encode_utf8(&mut [0; 4]).as_bytes()[0] as usize] = true;
    }
    let b = hay.as_bytes();
    let hit = |i: usize| if starts[b[i] as usize] { matches(hay.get(i..)?, &needle).map(|n| i..i + n) } else { None };
    let from = from.min(b.len());
    if back {
        (0..from).rev().chain((from..b.len()).rev()).find_map(hit)
    } else {
        (from..b.len()).chain(0..from).find_map(hit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ways_and_around() {
        let t = "Árvíz árvíz ÁRVÍZ x";
        let all: Vec<usize> = t.match_indices(['Á', 'á']).map(|m| m.0).collect();
        let at = |from, back| find(t, "áRvíz", from, back).unwrap().start;
        assert_eq!([at(0, false), at(1, false), at(all[1] + 1, false), at(all[2] + 1, false)], [all[0], all[1], all[2], all[0]]);
        assert_eq!([at(all[1], true), at(all[0], true)], [all[0], all[2]]);
        assert_eq!(&t[find(t, "ÁRVÍZ x", 3, false).unwrap()], "ÁRVÍZ x");
        assert!(find(t, "", 0, false).is_none() && find(t, "nincs", 5, true).is_none() && find("", "a", 9, false).is_none());
        // From inside a character.
        assert_eq!(find("éa", "a", 1, false), Some(2..3));
    }
}
