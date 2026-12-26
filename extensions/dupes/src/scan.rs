//! The search, on threads: list the pictures, hash them all (in parallel), group the
//! look-alikes, optionally find cut-outs, then compare every group member with the
//! picture kept. Only group members are decoded a second time (thumbnail, probe).

use crate::compare::{self, Verdict};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

pub const EXTS: [&str; 11] = ["jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "ico", "tga", "jfif"];
const THUMB: u32 = 144;

pub struct Opts {
    pub roots: Vec<PathBuf>,
    pub recursive: bool,
    /// Largest hash distance in one group (0..64).
    pub max_dist: u32,
    pub crops: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Listing,
    Hashing,
    Crops,
    Comparing,
    Done,
}

/// Shared with the view: progress while running, the groups at the end.
#[derive(Default)]
pub struct State {
    pub phase: Mutex<Option<Phase>>,
    pub total: AtomicUsize,
    pub done: AtomicUsize,
    pub cancel: AtomicBool,
    pub groups: Mutex<Vec<Group>>,
    /// Pictures that could not be read.
    pub failed: AtomicUsize,
}

pub struct Member {
    pub path: PathBuf,
    pub w: u32,
    pub h: u32,
    pub bytes: u64,
    /// RGBA, at most THUMB px.
    pub thumb: Option<(u32, u32, Vec<u8>)>,
    /// None: the picture kept.
    pub verdict: Option<Verdict>,
    /// A copy of this member (an index; 0 is the picture kept).
    pub dup_of: Option<usize>,
}

pub struct Group {
    /// The picture kept first.
    pub members: Vec<Member>,
}

struct Pic {
    path: PathBuf,
    w: u32,
    h: u32,
    bytes: u64,
    modified: Option<SystemTime>,
    hash: u64,
    shape: Option<compare::Shape>,
}

fn list(roots: &[PathBuf], recursive: bool, st: &State) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = roots.to_vec();
    while let Some(d) = stack.pop() {
        if st.cancel.load(Ordering::Relaxed) {
            break;
        }
        if d.is_file() {
            out.push(d);
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() {
                if recursive {
                    stack.push(p);
                }
            } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| EXTS.contains(&x.to_ascii_lowercase().as_str())) {
                out.push(p);
            }
        }
        st.total.store(out.len(), Ordering::Relaxed);
    }
    out.sort();
    out.dedup();
    out
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16)
}

/// Runs `f(i)` for 0..n on every core; progress counts finished items.
fn parallel<T: Send>(n: usize, st: &State, f: impl Fn(usize) -> T + Sync) -> Vec<Option<T>> {
    st.total.store(n, Ordering::Relaxed);
    st.done.store(0, Ordering::Relaxed);
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<T>>> = Mutex::new((0..n).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..cores() {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n || st.cancel.load(Ordering::Relaxed) {
                    break;
                }
                let r = f(i);
                out.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
                st.done.fetch_add(1, Ordering::Relaxed);
            });
        }
    });
    out.into_inner().unwrap_or_else(|e| e.into_inner())
}

pub fn open(p: &Path) -> Option<image::DynamicImage> {
    image::ImageReader::open(p).ok()?.with_guessed_format().ok()?.decode().ok()
}

pub fn run(o: Opts, st: Arc<State>) {
    let set_phase = |p: Phase| *st.phase.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    set_phase(Phase::Listing);
    let files = list(&o.roots, o.recursive, &st);
    set_phase(Phase::Hashing);
    let pics: Vec<Pic> = parallel(files.len(), &st, |i| {
        let p = &files[i];
        let img = open(p)?;
        let md = std::fs::metadata(p).ok();
        Some(Pic {
            path: p.clone(),
            w: img.width(),
            h: img.height(),
            bytes: md.as_ref().map_or(0, |m| m.len()),
            modified: md.and_then(|m| m.modified().ok()),
            hash: compare::dhash(&img),
            shape: o.crops.then(|| compare::shape(&img)),
        })
    })
    .into_iter()
    .filter_map(|r| {
        // Some(None): read but not a picture this build can decode.
        if matches!(r, Some(None)) {
            st.failed.fetch_add(1, Ordering::Relaxed);
        }
        r.flatten()
    })
    .collect();
    if st.cancel.load(Ordering::Relaxed) {
        return;
    }
    let n = pics.len();
    // Groups around a centre, not chains (a~b, b~c does not make a~c): the best
    // picture still free is a centre, everything close enough to it joins.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| std::cmp::Reverse((pics[i].w as u64 * pics[i].h as u64, pics[i].bytes)));
    let mut group_of: Vec<Option<usize>> = vec![None; n];
    let mut sets: Vec<Vec<usize>> = Vec::new();
    for &c in &order {
        if group_of[c].is_some() {
            continue;
        }
        let g = sets.len();
        let mut set = vec![c];
        group_of[c] = Some(g);
        for &j in &order {
            if group_of[j].is_none() && compare::distance(pics[c].hash, pics[j].hash) <= o.max_dist {
                group_of[j] = Some(g);
                set.push(j);
            }
        }
        sets.push(set);
    }
    // Cut-outs: (part, whole, region of whole); a cut-out joins its whole's group.
    let mut crops: Vec<(usize, usize, [f32; 4])> = Vec::new();
    if o.crops {
        set_phase(Phase::Crops);
        let found = parallel(n, &st, |i| {
            let part = pics[i].shape.as_ref()?;
            pics.iter().enumerate().find_map(|(j, whole)| {
                (j != i && group_of[i] != group_of[j]).then_some(())?;
                whole.shape.as_ref().and_then(|w| compare::crop_of(w, part)).map(|r| (i, j, r))
            })
        });
        crops = found.into_iter().flatten().flatten().collect();
        for &(i, j, _) in &crops {
            let (from, to) = (group_of[i].unwrap_or(0), group_of[j].unwrap_or(0));
            sets[from].retain(|&k| k != i);
            sets[to].push(i);
            group_of[i] = Some(to);
        }
    }
    if st.cancel.load(Ordering::Relaxed) {
        return;
    }
    let sets: Vec<Vec<usize>> = sets.into_iter().filter(|v| v.len() > 1).collect();
    set_phase(Phase::Comparing);
    // Few groups leave cores free: those help inside a comparison.
    let threads = cores().div_ceil(sets.len().max(1)).min(8);
    let groups = parallel(sets.len(), &st, |g| {
        let set = &sets[g];
        let crop_of = |i: usize| crops.iter().find(|c| c.0 == i);
        // Kept: a picture that is no cut-out, the most pixels, then the largest file, then the oldest.
        let keep = *set
            .iter()
            .max_by(|&&a, &&b| {
                let k = |i: usize| (crop_of(i).is_none(), pics[i].w as u64 * pics[i].h as u64, pics[i].bytes, std::cmp::Reverse(pics[i].modified));
                k(a).cmp(&k(b))
            })
            .unwrap_or(&set[0]);
        let mut rest: Vec<usize> = set.iter().copied().filter(|&i| i != keep).collect();
        rest.sort_by_key(|&i| std::cmp::Reverse((pics[i].w as u64 * pics[i].h as u64, pics[i].bytes)));
        let mut members: Vec<Member> = Vec::new();
        // Pictures others are copies of: the kept one and every variant (index, probe).
        let mut originals: Vec<(usize, compare::Probe)> = Vec::new();
        for i in std::iter::once(keep).chain(rest) {
            let p = &pics[i];
            let Some(img) = open(&p.path) else { continue };
            let (verdict, dup_of) = if i == keep {
                originals.push((0, compare::probe(&img)));
                (None, None)
            } else if let Some(&(_, whole, r)) = crop_of(i) {
                // The region is the whole one's; shown on the kept picture when that is it.
                (Some(Verdict::Crop(if whole == keep { r } else { [0.0, 0.0, 1.0, 1.0] })), None)
            } else {
                let probe = compare::probe(&img);
                let copy = originals.iter().find_map(|(k, o)| match compare::verdict(o, &probe, threads) {
                    Some(v @ (Verdict::Same | Verdict::Worse)) => Some((v, *k)),
                    _ => None,
                });
                match copy {
                    Some((v, k)) => (Some(v), Some(k)),
                    // Not a copy of any: a variant of the kept one, or (hash-alike but
                    // another picture) left out.
                    None => match compare::verdict(&originals[0].1, &probe, threads) {
                        Some(v @ Verdict::Differs(_)) => {
                            originals.push((members.len(), probe));
                            (Some(v), None)
                        }
                        _ => continue,
                    },
                }
            };
            let t = img.thumbnail(THUMB, THUMB).to_rgba8();
            let thumb = Some((t.width(), t.height(), t.into_raw()));
            members.push(Member { path: p.path.clone(), w: p.w, h: p.h, bytes: p.bytes, thumb, verdict, dup_of });
        }
        (members.len() > 1).then_some(Group { members })
    });
    let mut groups: Vec<Group> = groups.into_iter().flatten().flatten().collect();
    // Real copies first, then by the space they take.
    groups.sort_by_key(|g| std::cmp::Reverse(g.members.iter().skip(1).map(|m| m.bytes).sum::<u64>()));
    *st.groups.lock().unwrap_or_else(|e| e.into_inner()) = groups;
    set_phase(Phase::Done);
}
