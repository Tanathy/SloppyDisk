//! The search, on threads: list the pictures, read them all (each is looked up among those
//! already read by its hash), compare the candidates, optionally find cut-outs. The result
//! is which pictures go together and how much; `groups` makes the groups of it.

use crate::compare::{self, Probe, Verdict};
use crate::hash::{self, Hash};
use crate::turn::Turn;
use sc_base::image::{self, Limits, Picture};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::SystemTime;

const EXTS: [&str; 11] = ["jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "ico", "tga", "jfif"];
const THUMB: u32 = 144;
/// Largest hash distance of two pictures worth comparing. On 12 000 pictures copies were
/// under 30, and hardly any look-alikes above 60.
pub const CANDIDATE: u32 = 79;
/// The same for a turned one: the best of eight tries comes this near by chance less often.
const TURNED: u32 = 47;
/// Compared versions kept in memory for the next comparison.
const PROBES: usize = 512 << 20;

pub struct Opts {
    pub roots: Vec<PathBuf>,
    pub recursive: bool,
    /// Pictures with a shorter side under this are left out.
    pub min_side: u32,
    /// Turned and mirrored pictures match, too.
    pub turned: bool,
    pub crops: bool,
    /// Pictures of one root are not compared with each other.
    pub across: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Debug, Default)]
pub enum Phase {
    #[default]
    Listing,
    Reading,
    Comparing,
    Crops,
    Done,
}

/// Shared with the view: progress while running, the result at the end.
#[derive(Default)]
pub struct State {
    pub phase: Mutex<Phase>,
    pub cancel: AtomicBool,
    pub listed: AtomicUsize,
    /// Of the running phase.
    pub total: AtomicUsize,
    pub done: AtomicUsize,
    pub read: AtomicUsize,
    pub unreadable: AtomicUsize,
    /// Pictures with a candidate, and their size.
    pub possible: AtomicUsize,
    pub possible_bytes: AtomicU64,
    pub found: Mutex<Option<Found>>,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Width, height, RGBA.
pub type Thumb = (u32, u32, Vec<u8>);

pub struct Pic {
    pub path: PathBuf,
    /// Index in `Opts::roots`.
    pub root: usize,
    pub w: u32,
    pub h: u32,
    pub bytes: u64,
    pub modified: Option<SystemTime>,
    pub format: &'static str,
    /// At most THUMB px.
    pub thumb: Option<Thumb>,
}

/// A picture that is a copy of another.
#[derive(Clone, Debug, PartialEq)]
pub struct Copy {
    pub of: usize,
    /// Turns it the way the other one is.
    pub turn: Turn,
    pub same: bool,
    pub score: f32,
}

/// Two pictures, copies of none, that look alike.
#[derive(Clone, Debug, PartialEq)]
pub struct Alike {
    pub a: usize,
    pub b: usize,
    /// Turns `b` the way `a` is.
    pub turn: Turn,
    pub score: f32,
    /// Where they differ, on `a` (0..1); of a cut-out the one part of `a` it shows.
    pub regions: Vec<[f32; 4]>,
    pub crop: bool,
}

/// Only pictures that go with another.
#[derive(Default)]
pub struct Found {
    pub pics: Vec<Pic>,
    /// By picture.
    pub copies: Vec<Option<Copy>>,
    pub alike: Vec<Alike>,
    /// Pictures that could not be read, with their size.
    pub unreadable: Vec<(PathBuf, u64)>,
}

/// The pictures under the roots, each with the root it is in (the innermost).
fn list(roots: &[PathBuf], recursive: bool, st: &State) -> Vec<(PathBuf, usize)> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = roots.to_vec();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    while let Some(d) = stack.pop() {
        if st.cancel.load(Relaxed) {
            break;
        }
        // A root inside another is come upon twice.
        if !seen.insert(d.clone()) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let root = (0..roots.len()).filter(|&i| d.starts_with(&roots[i])).max_by_key(|&i| roots[i].components().count()).unwrap_or(0);
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() {
                if recursive {
                    stack.push(p);
                }
            } else if is_picture(&p) {
                out.push((p, root));
            }
        }
        st.listed.store(out.len(), Relaxed);
    }
    out.sort();
    out
}

pub fn is_picture(p: &Path) -> bool {
    p.extension().and_then(|x| x.to_str()).is_some_and(|x| EXTS.contains(&x.to_ascii_lowercase().as_str()))
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16)
}

/// Runs `f(i)` for 0..n on every core; progress counts finished items.
fn parallel<T: Send>(n: usize, st: &State, f: impl Fn(usize) -> T + Sync) -> Vec<Option<T>> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<T>>> = Mutex::new((0..n).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..cores() {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Relaxed);
                if i >= n || st.cancel.load(Relaxed) {
                    break;
                }
                let r = f(i);
                lock(&out)[i] = Some(r);
            });
        }
    });
    out.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// None: not a picture that can be read. Some(None): smaller than `min_side`.
fn read(p: &Path, min_side: u32) -> Option<Option<(Picture, &'static str)>> {
    let d = std::fs::read(p).ok()?;
    let i = image::info(&d, Some(p)).ok()?;
    if i.width.min(i.height) < min_side {
        return Some(None);
    }
    let img = image::decode(&d, Some(p), &Limits::default()).ok()?;
    // Cameras save the picture as the sensor lies and only note how to turn it.
    Some(Some((img.upright(i.orientation), i.format.name())))
}

pub fn open(p: &Path) -> Option<Picture> {
    read(p, 0).flatten().map(|r| r.0)
}

fn thumbnail(img: &Picture) -> Option<Thumb> {
    let t = img.thumbnail(THUMB, THUMB).to_rgba();
    Some((t.width(), t.height(), t.into_data()))
}

/// Compared versions by picture; the ones used longest ago go when they take too much.
#[derive(Default)]
struct Probes {
    kept: HashMap<usize, (Arc<Probe>, u64)>,
    bytes: usize,
    clock: u64,
}

impl Probes {
    fn get(&mut self, i: usize) -> Option<Arc<Probe>> {
        self.clock += 1;
        let e = self.kept.get_mut(&i)?;
        e.1 = self.clock;
        Some(e.0.clone())
    }

    fn put(&mut self, i: usize, p: &Arc<Probe>) {
        self.clock += 1;
        self.bytes += p.bytes();
        if let Some(old) = self.kept.insert(i, (p.clone(), self.clock)) {
            self.bytes -= old.0.bytes();
        }
        while self.bytes > PROBES && self.kept.len() > 1 {
            let Some((&k, _)) = self.kept.iter().min_by_key(|e| e.1 .1) else { break };
            self.bytes -= self.kept.remove(&k).map_or(0, |e| e.0.bytes());
        }
    }
}

/// A candidate: another picture, how to turn this one to match it, the hash distance.
#[derive(Clone, std::marker::Copy)]
struct Near {
    to: usize,
    turn: Turn,
    dist: u32,
}

/// Sets of pictures joined by candidates.
fn sets(near: &[Vec<Near>]) -> Vec<Vec<usize>> {
    let mut seen = vec![false; near.len()];
    let mut out = Vec::new();
    for i in 0..near.len() {
        if seen[i] || near[i].is_empty() {
            continue;
        }
        seen[i] = true;
        let mut set = vec![i];
        let mut k = 0;
        while k < set.len() {
            for n in &near[set[k]] {
                if !std::mem::replace(&mut seen[n.to], true) {
                    set.push(n.to);
                }
            }
            k += 1;
        }
        out.push(set);
    }
    out
}

pub fn run(o: Opts, st: Arc<State>) {
    let phase = |p: Phase, total: usize| {
        st.total.store(total, Relaxed);
        st.done.store(0, Relaxed);
        *lock(&st.phase) = p;
    };
    let files = list(&o.roots, o.recursive, &st);
    phase(Phase::Reading, files.len());

    struct Read {
        pic: Pic,
        shape: Option<compare::Shape>,
        near: Vec<Near>,
    }
    let turns: Vec<Turn> = if o.turned { Turn::all().collect() } else { vec![Turn::NONE] };
    // Read so far. An index here is not yet the picture's.
    let hashes: RwLock<Vec<(usize, Hash)>> = RwLock::default();
    let has_near: Vec<AtomicBool> = files.iter().map(|_| AtomicBool::new(false)).collect();
    let sizes: Vec<AtomicU64> = files.iter().map(|_| AtomicU64::new(0)).collect();
    let mut unreadable = Vec::new();
    let mut reads: Vec<Option<Read>> = Vec::with_capacity(files.len());
    let all = parallel(files.len(), &st, |i| {
        let (p, root) = &files[i];
        let md = std::fs::metadata(p).ok();
        let bytes = md.as_ref().map_or(0, |m| m.len());
        let r = read(p, o.min_side);
        st.done.fetch_add(1, Relaxed);
        let Some((img, format)) = (match r {
            None => {
                st.unreadable.fetch_add(1, Relaxed);
                return Err(bytes);
            }
            Some(r) => r,
        }) else {
            return Ok(None);
        };
        st.read.fetch_add(1, Relaxed);
        sizes[i].store(bytes, Relaxed);
        let s = hash::spectrum(&img);
        let mine: Vec<(Turn, Hash)> = turns.iter().map(|&t| (t, s.hash(t))).collect();
        let before = {
            let mut h = hashes.write().unwrap_or_else(|e| e.into_inner());
            h.push((i, mine[0].1));
            h.len() - 1
        };
        let mut near = Vec::new();
        for (to, h) in &hashes.read().unwrap_or_else(|e| e.into_inner())[..before] {
            let best = mine.iter().map(|(t, m)| (hash::distance(m, h), *t)).min_by_key(|d| (d.0, d.1 != Turn::NONE));
            if let Some((dist, turn)) = best.filter(|b| b.0 <= if b.1 == Turn::NONE { CANDIDATE } else { TURNED }) {
                near.push(Near { to: *to, turn, dist });
                for k in [i, *to] {
                    if !has_near[k].swap(true, Relaxed) {
                        st.possible.fetch_add(1, Relaxed);
                        st.possible_bytes.fetch_add(sizes[k].load(Relaxed), Relaxed);
                    }
                }
            }
        }
        let pic = Pic { path: p.clone(), root: *root, w: img.width(), h: img.height(), bytes, modified: md.and_then(|m| m.modified().ok()), format, thumb: None };
        Ok(Some(Read { pic, shape: o.crops.then(|| compare::shape(&img)), near }))
    });
    for (r, (path, _)) in all.into_iter().zip(&files) {
        reads.push(match r {
            Some(Ok(r)) => r,
            Some(Err(bytes)) => {
                unreadable.push((path.clone(), bytes));
                None
            }
            None => None,
        });
    }
    if st.cancel.load(Relaxed) {
        return;
    }
    // Pictures that were read only, their candidates both ways.
    let mut at = vec![0; files.len()];
    let (mut pics, mut shapes, mut one_way) = (Vec::new(), Vec::new(), Vec::new());
    for (i, r) in reads.into_iter().enumerate() {
        let Some(r) = r else { continue };
        at[i] = pics.len();
        pics.push(r.pic);
        shapes.push(r.shape);
        one_way.push(r.near);
    }
    let mut near: Vec<Vec<Near>> = vec![Vec::new(); pics.len()];
    for (i, v) in one_way.into_iter().enumerate() {
        for n in v {
            let to = at[n.to];
            near[i].push(Near { to, ..n });
            near[to].push(Near { to: i, turn: n.turn.inverse(), dist: n.dist });
        }
    }

    let apart = |a: usize, b: usize| !o.across || pics[a].root != pics[b].root;
    let mut sets: Vec<Vec<usize>> = sets(&near).into_iter().filter(|s| s.iter().any(|&i| apart(s[0], i))).collect();
    // A large set takes long, one picture after the other: it starts first and gets more cores.
    sets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let total: usize = sets.iter().map(Vec::len).sum();
    phase(Phase::Comparing, total);
    let probes: Mutex<Probes> = Mutex::default();
    let thumbs: Vec<Mutex<Option<Thumb>>> = pics.iter().map(|_| Mutex::default()).collect();
    let probe = |i: usize| -> Option<Arc<Probe>> {
        if let Some(p) = lock(&probes).get(i) {
            return Some(p);
        }
        let img = open(&pics[i].path)?;
        lock(&thumbs[i]).get_or_insert_with(|| thumbnail(&img).unwrap_or_default());
        let p = Arc::new(compare::probe(&img));
        lock(&probes).put(i, &p);
        Some(p)
    };
    let compared = parallel(sets.len(), &st, |s| {
        let mut set = sets[s].clone();
        let threads = (cores() * set.len()).div_ceil(total).min(8);
        set.sort_by_key(|&i| std::cmp::Reverse((u64::from(pics[i].w) * u64::from(pics[i].h), pics[i].bytes)));
        let (mut copies, mut alike): (Vec<(usize, Copy)>, Vec<Alike>) = Default::default();
        // Those that are copies of none: only these are compared with the next ones.
        let mut firsts: HashSet<usize> = HashSet::new();
        for &i in &set {
            if st.cancel.load(Relaxed) {
                break;
            }
            let mut with: Vec<Near> = near[i].iter().filter(|n| firsts.contains(&n.to)).copied().collect();
            with.sort_by_key(|n| n.dist);
            let mut variants = Vec::new();
            let mut copy = None;
            for n in with {
                let (Some(a), Some(b)) = (probe(n.to), probe(i)) else { continue };
                let v = if n.turn == Turn::NONE { compare::verdict(&a, &b, threads) } else { compare::verdict(&a, &b.turned(n.turn), threads) };
                match v {
                    Some((Verdict::Differs(regions), score)) => variants.push(Alike { a: n.to, b: i, turn: n.turn, score, regions, crop: false }),
                    Some((v, score)) => {
                        copy = Some(Copy { of: n.to, turn: n.turn, same: v == Verdict::Same, score });
                        break;
                    }
                    None => {}
                }
            }
            match copy {
                Some(c) => copies.push((i, c)),
                None => {
                    alike.extend(variants);
                    firsts.insert(i);
                }
            }
            st.done.fetch_add(1, Relaxed);
        }
        (copies, alike)
    });
    let mut copies: Vec<Option<Copy>> = vec![None; pics.len()];
    let mut alike = Vec::new();
    for (c, a) in compared.into_iter().flatten() {
        c.into_iter().for_each(|(i, c)| copies[i] = Some(c));
        alike.extend(a);
    }

    if o.crops && !st.cancel.load(Relaxed) {
        // Every picture that is no copy, and one copy for each other way it is turned: (first,
        // the picture looked at, its turn).
        let mut views: Vec<(usize, usize, Turn)> = Vec::new();
        // The roots a picture and its copies are in.
        let mut roots: Vec<HashSet<usize>> = pics.iter().map(|p| HashSet::from([p.root])).collect();
        let mut seen = HashSet::new();
        for (i, c) in copies.iter().enumerate() {
            let (of, turn) = c.as_ref().map_or((i, Turn::NONE), |c| (c.of, c.turn));
            roots[of].insert(pics[i].root);
            if c.is_none() || turn != Turn::NONE && seen.insert((of, turn)) {
                views.push((of, i, turn));
            }
        }
        phase(Phase::Crops, views.len());
        let known: HashSet<(usize, usize)> = alike.iter().flat_map(|l| [(l.a, l.b), (l.b, l.a)]).collect();
        let found = parallel(views.len(), &st, |k| {
            let (b, i, ti) = views[k];
            let (mut v, mut cut) = (Vec::new(), None);
            if let Some(mut part) = shapes[i].as_ref().map(compare::Part::new) {
                for &(a, j, tj) in &views {
                    if a == b || known.contains(&(a, b)) || o.across && roots[a] == roots[b] && roots[a].len() == 1 {
                        continue;
                    }
                    let Some(r) = shapes[j].as_ref().and_then(|w| compare::crop_of(w, &mut part)) else { continue };
                    let (Some(whole), Some(cut)) = (open(&pics[j].path), cut.get_or_insert_with(|| open(&pics[i].path))) else { continue };
                    let Some(r) = compare::crop_holds(&whole, cut, r) else { continue };
                    let score = (r[2] - r[0]) * (r[3] - r[1]) * compare::COPY;
                    v.push(Alike { a, b, turn: ti.inverse().then(tj), score, regions: vec![tj.region(r)], crop: true });
                }
            }
            st.done.fetch_add(1, Relaxed);
            v
        });
        let mut once = HashSet::new();
        alike.extend(found.into_iter().flatten().flatten().filter(|l| once.insert((l.a, l.b))));
    }
    if st.cancel.load(Relaxed) {
        return;
    }

    // Only what goes with something stays.
    let mut used = vec![false; pics.len()];
    for (i, c) in copies.iter().enumerate().filter_map(|(i, c)| Some((i, c.as_ref()?))) {
        (used[i], used[c.of]) = (true, true);
    }
    alike.iter().for_each(|l| (used[l.a], used[l.b]) = (true, true));
    let missing = |i: usize| used[i] && lock(&thumbs[i]).is_none();
    parallel(pics.len(), &st, |i| {
        if missing(i) {
            let t = open(&pics[i].path).and_then(|img| thumbnail(&img));
            *lock(&thumbs[i]) = t;
        }
    });
    let mut at = vec![0; pics.len()];
    let mut n = 0;
    for (i, u) in used.iter().enumerate() {
        at[i] = n;
        n += usize::from(*u);
    }
    let mut found = Found { unreadable, ..Default::default() };
    for (i, ((mut p, c), t)) in pics.into_iter().zip(copies).zip(thumbs).enumerate() {
        if used[i] {
            p.thumb = t.into_inner().unwrap_or_else(|e| e.into_inner());
            found.pics.push(p);
            found.copies.push(c.map(|c| Copy { of: at[c.of], ..c }));
        }
    }
    found.alike = alike.into_iter().map(|l| Alike { a: at[l.a], b: at[l.b], ..l }).collect();
    *lock(&st.found) = Some(found);
    phase(Phase::Done, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::tests::{jpeg, noisy, save, scene};
    use sc_base::image::Filter;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_image_dupes_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a")).unwrap();
        std::fs::create_dir_all(d.join("b")).unwrap();
        d
    }

    fn search(o: Opts) -> Found {
        let st = Arc::new(State::default());
        run(o, st.clone());
        assert_eq!(*lock(&st.phase), Phase::Done);
        let f = lock(&st.found).take().unwrap();
        f
    }

    fn opts(roots: Vec<PathBuf>) -> Opts {
        Opts { roots, recursive: true, min_side: 64, turned: true, crops: true, across: false }
    }

    fn at(f: &Found, name: &str) -> usize {
        f.pics.iter().position(|p| p.path.file_name().unwrap() == name).unwrap_or_else(|| panic!("{name}"))
    }

    #[test]
    fn a_folder_of_every_kind() {
        let d = dir("kinds");
        let base = noisy(&scene(900, 600), 12);
        let img = base.clone();
        save(&img, d.join("a/orig.png"));
        std::fs::copy(d.join("a/orig.png"), d.join("b/copy.png")).unwrap();
        save(&jpeg(&base, 70).fitted(450, 300, Filter::Triangle), d.join("b/small.jpg"));
        save(&img.turned(1), d.join("b/turned.png"));
        save(&img.mirrored(), d.join("b/mirrored.png"));
        let mut hat = base.clone();
        for y in 60..150 {
            for x in 350..560 {
                hat.put(x, y, [20, 160, 40]);
            }
        }
        save(&hat, d.join("b/hat.png"));
        save(&base.crop(180, 120, 450, 300), d.join("b/part.png"));
        save(&Picture::from_fn(400, 300, |x, y| [((x / 23 + y / 31) % 3 * 90) as u8, (x * y % 200) as u8, 40]), d.join("b/other.png"));
        save(&img.fitted(40, 40, Filter::Triangle), d.join("b/icon.png"));
        std::fs::write(d.join("b/broken.png"), "no picture").unwrap();
        std::fs::write(d.join("b/notes.txt"), "text").unwrap();

        let f = search(opts(vec![d.clone()]));
        assert_eq!(f.unreadable, [(d.join("b/broken.png"), 10)]);
        assert_eq!(f.pics.len(), 7, "{:?}", f.pics.iter().map(|p| &p.path).collect::<Vec<_>>());
        assert!(f.pics.iter().all(|p| p.thumb.is_some()));
        // One of the full-size ones is the first, the others its copies.
        let root = |i: usize| f.copies[i].as_ref().map_or(i, |c| c.of);
        let orig = root(at(&f, "orig.png"));
        for n in ["copy.png", "small.jpg", "turned.png", "mirrored.png"] {
            assert_eq!(root(at(&f, n)), orig, "{n}");
        }
        // The turn makes the one look as the other.
        let turn = |i: usize| f.copies[i].as_ref().map_or(Turn::NONE, |c| c.turn);
        let to = |a: &str, b: &str| turn(at(&f, a)).then(turn(at(&f, b)).inverse());
        assert_eq!(to("orig.png", "turned.png"), Turn(1));
        assert_eq!(to("orig.png", "mirrored.png"), Turn(4));
        assert_eq!(f.pics[at(&f, "small.jpg")].format, "JPEG");
        let hat = f.alike.iter().find(|l| !l.crop).unwrap();
        assert_eq!([hat.a, hat.b].map(|i| i == at(&f, "hat.png")).iter().filter(|b| **b).count(), 1);
        assert!(hat.score < compare::COPY && hat.regions.len() == 1);
        assert!(f.alike.iter().any(|l| l.crop && l.a == orig && l.b == at(&f, "part.png")), "{:?}", f.alike);

        // Without turns the turned ones are other pictures.
        let f = search(Opts { turned: false, crops: false, ..opts(vec![d.clone()]) });
        assert!(!f.pics.iter().any(|p| p.path.ends_with("b/part.png")));
        let of = |n: &str| f.pics.iter().position(|p| p.path.ends_with(n)).map(|i| f.copies[i].as_ref().map_or(i, |c| c.of));
        assert!(of("b/turned.png").is_none() && of("a/orig.png").is_some() && of("a/orig.png") == of("b/small.jpg"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A camera's file and the same picture saved upright are copies as they are shown.
    #[test]
    fn the_noted_turn_is_applied() {
        let d = dir("exif");
        let img = noisy(&scene(600, 400), 8);
        let buf = image::jpeg::encode(&img.turned(3), 75);
        // Exif with the one entry 0x0112 (orientation) = 6: turn right by 90°.
        let tiff = [&b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0"[..]].concat();
        let mut file = vec![0xFF, 0xD8, 0xFF, 0xE1];
        file.extend(((tiff.len() + 2) as u16).to_be_bytes());
        file.extend(tiff);
        file.extend(&buf[2..]);
        std::fs::write(d.join("a/camera.jpg"), file).unwrap();
        save(&img, d.join("b/upright.png"));
        let f = search(Opts { turned: false, ..opts(vec![d.clone()]) });
        assert_eq!(f.pics.iter().map(|p| (p.w, p.h)).collect::<Vec<_>>(), [(600, 400); 2]);
        assert!(f.copies.iter().any(Option::is_some));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn nothing_within_one_folder_when_two_are_compared() {
        let d = dir("across");
        let img = noisy(&scene(300, 200), 8);
        for n in ["a/1.png", "a/2.png"] {
            save(&img, d.join(n));
        }
        let two = || Opts { across: true, ..opts(vec![d.join("a"), d.join("b")]) };
        assert!(search(two()).pics.is_empty());
        save(&img, d.join("b/3.png"));
        let f = search(two());
        assert_eq!(f.pics.iter().map(|p| p.root).collect::<Vec<_>>(), [0, 0, 1]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// How far the hashes of a folder's true pairs are, and how long a search takes:
    /// SC_SET=<folder> cargo test -p ext_image_dupes --release measure -- --ignored --nocapture
    #[test]
    #[ignore]
    fn measure() {
        let Some(dir) = std::env::var_os("SC_SET") else { return };
        let crops = std::env::var_os("SC_CROPS").is_some();
        let st = Arc::new(State::default());
        let t = std::time::Instant::now();
        let s2 = st.clone();
        let run = std::thread::spawn(move || run(Opts { crops, ..opts(vec![dir.into()]) }, s2));
        let mut last = Phase::Listing;
        while !run.is_finished() {
            let p = *lock(&st.phase);
            if p != last {
                println!("{p:?} at {:?}, {} items", t.elapsed(), st.total.load(Relaxed));
                last = p;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let f = lock(&st.found).take().unwrap();
        println!("done {:?}: read {}, possible {}, copies {}, alike {}, of them cut-outs {}, unreadable {}", t.elapsed(), st.read.load(Relaxed), st.possible.load(Relaxed), f.copies.iter().flatten().count(), f.alike.len(), f.alike.iter().filter(|l| l.crop).count(), f.unreadable.len());
    }
}
