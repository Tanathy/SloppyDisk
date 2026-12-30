//! Makes the groups of a finished search, without reading a file: which picture is kept,
//! what goes with it above the wanted score. Quick enough to follow a slider.

use crate::scan::{Found, Pic};
use crate::turn::Turn;
use std::cmp::{Ordering, Reverse};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// What makes a picture the one that is kept; the first rule that tells two apart decides.
#[derive(Clone, Debug, PartialEq)]
pub enum Rule {
    Folder(PathBuf),
    Resolution,
    Size,
    Oldest,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Same,
    /// With visible loss: noise, compression, blur.
    Worse,
    Differs,
    /// A cut-out of the picture kept.
    Part,
    /// The picture kept is a cut-out of this one.
    Whole,
}

impl Kind {
    pub fn is_copy(self) -> bool {
        matches!(self, Kind::Same | Kind::Worse)
    }
}

/// How a picture goes with the one kept (or the one it is a copy of).
#[derive(Clone, Debug, PartialEq)]
pub struct Rel {
    pub kind: Kind,
    pub score: f32,
    /// Turns it the way the kept one is.
    pub turn: Turn,
    /// With both the kept one's way (0..1): where they differ, or the part of the whole one
    /// that the cut-out shows.
    pub regions: Vec<[f32; 4]>,
}

pub struct Member {
    pub pic: usize,
    pub rel: Rel,
    /// A copy of this other member, itself no copy of the kept one; `rel` is to it.
    pub of: Option<usize>,
}

pub struct Group {
    pub kept: usize,
    pub members: Vec<Member>,
}

#[derive(Clone, Copy)]
pub struct Wanted<'a> {
    pub score: f32,
    pub rules: &'a [Rule],
    /// What is in this root is kept.
    pub primary: Option<usize>,
    /// Only pictures of different roots go together.
    pub across: bool,
    /// Kept by hand, before any rule.
    pub pinned: &'a HashSet<usize>,
    /// Groups said to be no duplicates.
    pub skipped: &'a Skipped,
    /// Pictures moved away since the search.
    pub gone: &'a HashSet<usize>,
}

/// Groups that never show again: their pictures do not go together.
#[derive(Default)]
pub struct Skipped {
    /// By picture, the groups it is in.
    of: HashMap<PathBuf, Vec<usize>>,
    n: usize,
}

impl Skipped {
    /// A line is a group, its paths apart by tabs.
    pub fn read(text: &str) -> Skipped {
        let mut s = Skipped::default();
        for line in text.lines().filter(|l| !l.is_empty()) {
            s.add(line.split('\t').map(PathBuf::from));
        }
        s
    }

    pub fn line<'a>(group: impl Iterator<Item = &'a Path>) -> String {
        group.map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\t") + "\n"
    }

    pub fn add(&mut self, group: impl Iterator<Item = PathBuf>) {
        for p in group {
            self.of.entry(p).or_default().push(self.n);
        }
        self.n += 1;
    }

    pub fn len(&self) -> usize {
        self.n
    }

    fn apart(&self, a: &Path, b: &Path) -> bool {
        match (self.of.get(a), self.of.get(b)) {
            (Some(a), Some(b)) => a.iter().any(|g| b.contains(g)),
            _ => false,
        }
    }
}

/// `Found` with what is looked up again and again.
pub struct Index {
    /// By picture that is no copy: it and its copies.
    class: Vec<Vec<usize>>,
    /// By picture that is no copy: (the other one, index in `Found::alike`).
    alike: Vec<Vec<(usize, usize)>>,
}

fn first(f: &Found, i: usize) -> usize {
    f.copies[i].as_ref().map_or(i, |c| c.of)
}

impl Index {
    pub fn new(f: &Found) -> Index {
        let mut class = vec![Vec::new(); f.pics.len()];
        for i in 0..f.pics.len() {
            class[first(f, i)].push(i);
        }
        let mut alike = vec![Vec::new(); f.pics.len()];
        for (k, l) in f.alike.iter().enumerate() {
            alike[l.a].push((l.b, k));
            alike[l.b].push((l.a, k));
        }
        Index { class, alike }
    }

    /// How `m` goes with `kept`, by link `k` between the pictures they are copies of (None:
    /// they are copies of the same one).
    pub fn rel(&self, f: &Found, kept: usize, m: usize, k: Option<usize>) -> Rel {
        let of = |i: usize| f.copies[i].as_ref().map_or((Turn::NONE, true, 1.0f32), |c| (c.turn, c.same, c.score));
        let ((tk, ck, sk), (tm, cm, sm)) = (of(kept), of(m));
        let back = tk.inverse();
        let Some(l) = k.map(|k| &f.alike[k]) else {
            let kind = if ck && cm { Kind::Same } else { Kind::Worse };
            return Rel { kind, score: sk.min(sm), turn: tm.then(back), regions: Vec::new() };
        };
        let forth = l.a == first(f, kept);
        // From the link's `a`, where the regions are, to the kept picture.
        let to_kept = if forth { back } else { l.turn.inverse().then(back) };
        let turn = tm.then(if forth { l.turn } else { l.turn.inverse() }).then(back);
        let kind = match (l.crop, forth) {
            (false, _) => Kind::Differs,
            (true, true) => Kind::Part,
            (true, false) => Kind::Whole,
        };
        Rel { kind, score: l.score.min(sk).min(sm), turn, regions: l.regions.iter().map(|r| to_kept.region(*r)).collect() }
    }

    pub fn groups(&self, f: &Found, w: &Wanted) -> Vec<Group> {
        let part: HashSet<usize> = f.alike.iter().filter(|l| l.crop && l.score >= w.score).flat_map(|l| self.class[l.b].iter().copied()).collect();
        let mut order: Vec<usize> = (0..f.pics.len()).collect();
        order.sort_by(|&a, &b| {
            let hard = |i: usize| (!w.pinned.contains(&i), w.primary != Some(f.pics[i].root), part.contains(&i));
            hard(a).cmp(&hard(b)).then_with(|| by_rules(&f.pics[a], &f.pics[b], w.rules))
        });
        let mut place = vec![0; order.len()];
        order.iter().enumerate().for_each(|(k, &i)| place[i] = k);
        // Around a centre, no chains (a~b, b~c does not make a~c): the best picture still
        // free is kept, everything that goes with it joins.
        let mut free: Vec<bool> = (0..f.pics.len()).map(|i| !w.gone.contains(&i)).collect();
        let mut out = Vec::new();
        for &c in &order {
            if !std::mem::replace(&mut free[c], false) {
                continue;
            }
            let of = first(f, c);
            let mut members: Vec<Member> = Vec::new();
            for (other, link) in std::iter::once((of, None)).chain(self.alike[of].iter().map(|&(o, k)| (o, Some(k)))) {
                for &i in &self.class[other] {
                    if !free[i] || w.across && f.pics[i].root == f.pics[c].root || w.skipped.apart(&f.pics[i].path, &f.pics[c].path) {
                        continue;
                    }
                    let rel = self.rel(f, c, i, link);
                    if rel.score >= w.score {
                        free[i] = false;
                        members.push(Member { pic: i, rel, of: None });
                    }
                }
            }
            if members.is_empty() {
                continue;
            }
            // Copies first, then the closest look-alikes; copies of the same one together.
            let mut best: HashMap<usize, (Reverse<bool>, f32)> = HashMap::new();
            for m in &members {
                let e = best.entry(first(f, m.pic)).or_insert((Reverse(m.rel.kind.is_copy()), 0.0));
                e.1 = e.1.max(m.rel.score);
            }
            members.sort_by(|a, b| {
                let (x, y) = (first(f, a.pic), first(f, b.pic));
                let (p, q) = (best[&x], best[&y]);
                p.0.cmp(&q.0).then(q.1.total_cmp(&p.1)).then(x.cmp(&y)).then(place[a.pic].cmp(&place[b.pic]))
            });
            for k in 1..members.len() {
                if members[k].rel.kind.is_copy() {
                    continue;
                }
                let same = |m: &Member| m.of.is_none() && first(f, m.pic) == first(f, members[k].pic);
                let Some(of) = members[..k].iter().find(|m| same(m)).map(|m| m.pic) else { continue };
                let rel = self.rel(f, of, members[k].pic, None);
                if rel.score >= w.score {
                    (members[k].rel, members[k].of) = (rel, Some(of));
                }
            }
            out.push(Group { kept: c, members });
        }
        out
    }
}

fn by_rules(a: &Pic, b: &Pic, rules: &[Rule]) -> Ordering {
    let px = |p: &Pic| u64::from(p.w) * u64::from(p.h);
    // A picture without a date is the newest.
    let old = |a: &Pic, b: &Pic| (a.modified.is_none(), a.modified).cmp(&(b.modified.is_none(), b.modified));
    let by = |r: &Rule| match r {
        Rule::Folder(d) => b.path.starts_with(d).cmp(&a.path.starts_with(d)),
        Rule::Resolution => px(b).cmp(&px(a)),
        Rule::Size => b.bytes.cmp(&a.bytes),
        Rule::Oldest => old(a, b),
    };
    rules.iter().map(by).find(|o| o.is_ne()).unwrap_or_else(|| px(b).cmp(&px(a)).then(b.bytes.cmp(&a.bytes)).then_with(|| old(a, b)).then_with(|| a.path.cmp(&b.path)))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::scan::{Alike, Copy};
    use std::time::{Duration, SystemTime};

    pub fn pic(path: &str, root: usize, w: u32, h: u32) -> Pic {
        Pic { path: path.into(), root, w, h, bytes: u64::from(w * h) / 4, modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + u64::from(w))), format: "JPEG", thumb: None }
    }

    /// 0 with its copies 1 (exact), 2 (worse); 3 looks like 0, 4 is a copy of 3; 5 is a
    /// cut-out of 0; 6 and 7 are copies of each other.
    pub fn found() -> Found {
        let pics = vec![pic("D:/p/a.jpg", 0, 800, 600), pic("D:/q/a.jpg", 1, 800, 600), pic("D:/p/a small.jpg", 0, 400, 300), pic("D:/p/hat.jpg", 0, 790, 600), pic("D:/q/hat 2.jpg", 1, 780, 600), pic("D:/p/part.jpg", 0, 300, 300), pic("D:/p/z.jpg", 0, 900, 600), pic("D:/p/z (1).jpg", 0, 590, 900)];
        let copy = |of, turn, same, score| Some(Copy { of, turn, same, score });
        Found {
            pics,
            copies: vec![None, copy(0, Turn::NONE, true, 1.0), copy(0, Turn::NONE, false, 0.95), None, copy(3, Turn::NONE, true, 0.99), None, None, copy(6, Turn(1), true, 0.98)],
            alike: vec![
                Alike { a: 0, b: 3, turn: Turn::NONE, score: 0.8, regions: vec![[0.1, 0.2, 0.3, 0.4]], crop: false },
                Alike { a: 0, b: 5, turn: Turn::NONE, score: 0.2, regions: vec![[0.5, 0.5, 0.9, 1.0]], crop: true },
            ],
            unreadable: Vec::new(),
        }
    }

    fn shown(f: &Found, w: &Wanted) -> Vec<(usize, Vec<usize>)> {
        Index::new(f).groups(f, w).iter().map(|g| (g.kept, g.members.iter().map(|m| m.pic).collect())).collect()
    }

    #[test]
    fn the_score_decides_who_is_in() {
        let f = found();
        let (pinned, none, skipped) = (HashSet::new(), HashSet::new(), Skipped::default());
        let w = |score| Wanted { score, rules: &[], primary: None, across: false, pinned: &pinned, skipped: &skipped, gone: &none };
        assert_eq!(shown(&f, &w(0.0)), [(6, vec![7]), (0, vec![1, 2, 3, 4, 5])]);
        assert_eq!(shown(&f, &w(0.5)), [(6, vec![7]), (0, vec![1, 2, 3, 4])]);
        assert_eq!(shown(&f, &w(0.9)), [(6, vec![7]), (0, vec![1, 2]), (3, vec![4])], "copies only");
        assert_eq!(shown(&f, &w(0.985)), [(0, vec![1]), (3, vec![4])]);
        let g = Index::new(&f).groups(&f, &w(0.0));
        let m = &g[1].members;
        assert_eq!(m.iter().map(|m| m.of).collect::<Vec<_>>(), [None, None, None, Some(3), None]);
        assert_eq!(m.iter().map(|m| m.rel.kind).collect::<Vec<_>>(), [Kind::Same, Kind::Worse, Kind::Differs, Kind::Same, Kind::Part]);
        assert_eq!(m[4].rel.regions, [[0.5, 0.5, 0.9, 1.0]]);
    }

    #[test]
    fn who_is_kept() {
        let f = found();
        let (none, skipped) = (HashSet::new(), Skipped::default());
        let w = Wanted { score: 0.9, rules: &[], primary: None, across: false, pinned: &none, skipped: &skipped, gone: &none };
        let kept = |w: &Wanted| Index::new(&f).groups(&f, w).iter().map(|g| g.kept).collect::<HashSet<_>>();
        assert_eq!(kept(&w), HashSet::from([0, 3, 6]));
        let rules = [Rule::Folder("D:/q".into()), Rule::Resolution];
        assert_eq!(kept(&Wanted { rules: &rules, ..w }), HashSet::from([1, 4, 6]));
        // The oldest: the smallest width, in this set.
        assert_eq!(kept(&Wanted { rules: &[Rule::Oldest], ..w }), HashSet::from([2, 4, 7]));
        assert_eq!(kept(&Wanted { primary: Some(1), ..w }), HashSet::from([1, 4, 6]));
        let pinned = HashSet::from([2]);
        assert_eq!(kept(&Wanted { pinned: &pinned, primary: Some(1), ..w }), HashSet::from([2, 4, 6]));
        // A cut-out is not kept instead of its whole, however the rules are.
        assert!(!kept(&Wanted { score: 0.0, rules: &[Rule::Oldest], ..w }).contains(&5));
    }

    #[test]
    fn only_between_folders() {
        let f = found();
        let (none, skipped) = (HashSet::new(), Skipped::default());
        let w = Wanted { score: 0.5, rules: &[], primary: None, across: true, pinned: &none, skipped: &skipped, gone: &none };
        assert_eq!(shown(&f, &w), [(0, vec![1, 4])]);
    }

    #[test]
    fn a_skipped_group_stays_away() {
        let f = found();
        let none = HashSet::new();
        let line = Skipped::line([6, 7].iter().map(|&i| &*f.pics[i].path));
        let skipped = Skipped::read(&line);
        assert_eq!(skipped.len(), 1);
        let w = Wanted { score: 0.9, rules: &[], primary: None, across: false, pinned: &none, skipped: &skipped, gone: &none };
        assert_eq!(shown(&f, &w), [(0, vec![1, 2]), (3, vec![4])]);
    }

    /// Regions and turns seen from a kept picture that lies differently.
    #[test]
    fn a_turned_kept_picture() {
        let mut f = found();
        // 1 is 0 turned right by 90°; it is the one kept.
        f.copies[1].as_mut().unwrap().turn = Turn(1).inverse();
        let (pinned, none, skipped) = (HashSet::from([1]), HashSet::new(), Skipped::default());
        let g = Index::new(&f).groups(&f, &Wanted { score: 0.5, rules: &[], primary: None, across: false, pinned: &pinned, skipped: &skipped, gone: &none });
        let g = g.iter().find(|g| g.kept == 1).unwrap();
        let hat = &g.members.iter().find(|m| m.pic == 3).unwrap().rel;
        assert_eq!(hat.turn, Turn(1));
        let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5);
        assert!(near(hat.regions[0], Turn(1).region([0.1, 0.2, 0.3, 0.4])), "{hat:?}");
    }
}
