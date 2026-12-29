//! A cloning at work. It goes on without its window: then a job of the app stands for it,
//! and the window comes back at the end.

use crate::clone::{Done, Fail, Note};
use crate::device::Info;
use crate::engine::{Phase, Run, Step, Watch};
use crate::icons::Kind;
use crate::map::{Block, Turns};
use crate::window::View;
use sc_api::{tr, JobProgress, Outcome, Power};
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Every cloning not yet over, and those whose end nobody has seen.
static ALL: Mutex<Vec<Arc<Running>>> = Mutex::new(Vec::new());

/// The source or the target: a disk, a partition or a file.
#[derive(Clone, Default)]
pub struct Side {
    pub kind: Option<Kind>,
    pub name: String,
    /// All of it or which part, how large.
    pub what: String,
    /// Label and value, for the report.
    pub facts: Vec<(&'static str, String)>,
    /// Where on its disk it begins.
    pub base: u64,
    pub size: u64,
    /// Where its partitions begin, from `base`.
    pub borders: Vec<u64>,
}

impl Side {
    pub fn icon(&self) -> Kind {
        self.kind.unwrap_or(Kind::Image)
    }

    pub fn disk(i: Option<&Info>) -> Side {
        Side { kind: Some(Kind::of(i)), ..Default::default() }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum After {
    Stay,
    Sleep,
    Off,
}

impl After {
    pub const ALL: [After; 3] = [After::Stay, After::Sleep, After::Off];

    pub fn name(self) -> &'static str {
        tr(match self {
            After::Stay => "dcl_after_stay",
            After::Sleep => "dcl_after_sleep",
            After::Off => "dcl_after_off",
        })
    }
}

pub struct State {
    /// The steps begun, by the key of their name.
    times: Vec<(&'static str, Instant)>,
    phase: Phase,
    /// The beginning of the phase; moved on by the time spent resting.
    since: Instant,
    paused: Option<Instant>,
    runs: Vec<Run>,
    /// Counted as the bytes copied; in order and apart.
    faults: Vec<Range<u64>>,
    pub unread: u64,
    pub after: After,
    ended: Option<Instant>,
}

/// What a cloning is, for whoever shows it.
#[derive(Default)]
pub struct Task {
    pub sides: [Side; 2],
    /// Where the data will be on the target, before the copying says it.
    pub soon: Vec<Range<u64>>,
    /// Keys of all the steps to come.
    pub steps: Vec<&'static str>,
    pub verify: bool,
    /// Sector of the source.
    pub sector: u64,
    /// The source's partitions: where on the disk, name.
    pub parts: Vec<(Range<u64>, String)>,
}

pub struct Running {
    pub task: Task,
    state: Mutex<State>,
    turns: Mutex<[Option<Turns>; 2]>,
    done: AtomicU64,
    total: AtomicU64,
    stop: AtomicBool,
    pub out: Mutex<Option<Result<Done, Fail>>>,
    /// How many windows show it.
    windows: AtomicUsize,
    /// A job of the app stands for it.
    job: AtomicBool,
    /// The job was told to end: the window has to ask.
    ask: AtomicBool,
}

impl Watch for Running {
    fn step(&self, s: Step) {
        self.begin(match s {
            Step::Shrink => "dcl_s_shrink",
            Step::Prepare => "dcl_s_prepare",
            Step::Copy => "dcl_s_copy",
            Step::Finish => "dcl_s_finish",
            Step::Tidy => "dcl_s_tidy",
        });
        (sc_api::host().request_repaint)();
    }
    fn at(&self, phase: Phase, done: u64, total: u64) {
        let mut s = self.state();
        if done == 0 || s.phase != phase {
            (s.phase, s.since) = (phase, Instant::now());
        }
        drop(s);
        if phase == Phase::Verify {
            self.begin("dcl_s_verify");
        }
        self.done.store(done, Relaxed);
        self.total.store(total, Relaxed);
    }
    fn laid(&self, r: Vec<Run>) {
        self.state().runs = r;
        *lock(&self.turns) = [None, None];
    }
    fn fault(&self, phase: Phase, at: u64, len: u64) {
        let mut s = self.state();
        if phase == Phase::Copy {
            s.unread += len;
        }
        put(&mut s.faults, at..at + len);
    }
    fn rest(&self) {
        while self.paused() && !self.stopped() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }
}

/// Adds a stretch to those in `v`, joined with the ones it touches.
fn put(v: &mut Vec<Range<u64>>, mut r: Range<u64>) {
    let a = v.partition_point(|x| x.end < r.start);
    let b = v.partition_point(|x| x.start <= r.end);
    if a < b {
        r = r.start.min(v[a].start)..r.end.max(v[b - 1].end);
    }
    v.splice(a..b, [r]);
}

impl Running {
    pub fn new(task: Task) -> Arc<Running> {
        let state = State { times: Vec::new(), phase: Phase::Copy, since: Instant::now(), paused: None, runs: Vec::new(), faults: Vec::new(), unread: 0, after: After::Stay, ended: None };
        Arc::new(Running {
            task,
            state: Mutex::new(state),
            turns: Mutex::new([None, None]),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            out: Mutex::new(None),
            windows: AtomicUsize::new(0),
            job: AtomicBool::new(false),
            ask: AtomicBool::new(false),
        })
    }

    /// Does `work` on a thread of its own.
    pub fn start(self: &Arc<Self>, work: impl FnOnce(&Running) -> Result<Done, Fail> + Send + 'static) {
        lock(&ALL).push(self.clone());
        let r = self.clone();
        std::thread::spawn(move || {
            let out = work(&r);
            r.end(out);
        });
    }

    pub fn end(&self, out: Result<Done, Fail>) {
        self.state().ended = Some(Instant::now());
        *lock(&self.out) = Some(out);
        (sc_api::host().request_repaint)();
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn begin(&self, step: &'static str) {
        let mut s = self.state();
        if s.times.last().is_none_or(|t| t.0 != step) {
            s.times.push((step, Instant::now()));
        }
    }

    /// The key of the step it is at.
    pub fn now(&self) -> &'static str {
        self.state().times.last().map_or("dcl_s_prepare", |t| t.0)
    }

    /// How long a step took, or takes so far; None: not begun.
    pub fn took(&self, step: &str) -> Option<Duration> {
        let s = self.state();
        let i = s.times.iter().position(|t| t.0 == step)?;
        let end = s.times.get(i + 1).map(|t| t.1).or(s.ended).unwrap_or_else(Instant::now);
        Some(end - s.times[i].1)
    }

    /// From the first step to the end, or until now.
    pub fn took_all(&self) -> Duration {
        let s = self.state();
        s.times.first().map_or(Duration::ZERO, |t| s.ended.unwrap_or_else(Instant::now) - t.1)
    }

    pub fn over(&self) -> bool {
        lock(&self.out).is_some()
    }

    /// (done, total) of the phase it is in.
    pub fn bytes(&self) -> (u64, u64) {
        (self.done.load(Relaxed), self.total.load(Relaxed))
    }

    /// Bytes in a second; None: too early to say.
    pub fn speed(&self) -> Option<f64> {
        let s = self.state();
        let secs = (s.paused.or(s.ended).unwrap_or_else(Instant::now) - s.since).as_secs_f64();
        let done = self.bytes().0 as f64;
        (secs > 1.0 && done > 0.0).then(|| done / secs)
    }

    /// Until everything is copied and read back; the reading is taken to be as fast.
    pub fn left(&self) -> Option<Duration> {
        let ((done, total), v) = (self.bytes(), self.speed()?);
        let again = if self.task.verify && self.state().phase == Phase::Copy { total } else { 0 };
        Some(Duration::from_secs_f64((total.saturating_sub(done) + again) as f64 / v))
    }

    pub fn paused(&self) -> bool {
        self.state().paused.is_some()
    }

    pub fn pause(&self, on: bool) {
        let mut s = self.state();
        match s.paused {
            None if on => s.paused = Some(Instant::now()),
            Some(at) if !on => {
                s.since += at.elapsed();
                s.paused = None;
            }
            _ => {}
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    /// The blocks of a grid of `n` for the source (0) or the target (1).
    pub fn blocks(&self, side: usize, n: usize) -> Vec<Block> {
        let (s, mut turns) = (self.state(), lock(&self.turns));
        let at = &self.task.sides[side];
        if turns[side].as_ref().is_none_or(|t| t.len() != n) {
            let mut before = 0;
            let runs = s.runs.iter().map(|r| {
                let from = if side == 0 { r.from } else { r.to }.saturating_sub(at.base);
                before += r.len;
                (from..from + r.len, before - r.len)
            });
            turns[side] = Some(Turns::new(n, at.size, runs));
        }
        let t = turns[side].as_ref().expect("made above");
        let done = self.bytes().0;
        (0..n).map(|i| t.block(i, done, s.phase == Phase::Verify, &s.faults)).collect()
    }

    /// Everything is there, and nothing has to be told.
    fn clean(&self) -> bool {
        matches!(&*lock(&self.out), Some(Ok(d)) if d.report.whole() && d.notes.iter().all(|n| matches!(n, Note::Offline | Note::Twins)))
    }

    /// A window shows it; true: the window has to ask whether to stop.
    pub fn shown(&self) -> bool {
        self.windows.fetch_add(1, Relaxed);
        self.ask.swap(false, Relaxed)
    }

    /// The window is gone; an end that was seen is not shown again.
    pub fn hidden(self: &Arc<Self>) {
        self.windows.fetch_sub(1, Relaxed);
        if self.over() {
            lock(&ALL).retain(|r| !Arc::ptr_eq(r, self));
        }
        (sc_api::host().request_repaint)();
    }

    /// The app's job, for as long as no window shows the cloning.
    fn stand_in(&self, p: &dyn JobProgress) {
        let mut told = 0;
        while !self.over() && self.windows.load(Relaxed) == 0 {
            if p.cancelled() {
                self.ask.store(true, Relaxed);
                break;
            }
            let (done, total) = self.bytes();
            let again = self.state().phase == Phase::Verify;
            p.set_current(tr(self.now()));
            p.set_total(if self.task.verify { total * 2 } else { total });
            let all = done + if again { total } else { 0 };
            p.advance(all.saturating_sub(told));
            told = told.max(all);
            std::thread::sleep(Duration::from_millis(100));
        }
        self.job.store(false, Relaxed);
        (sc_api::host().request_repaint)();
    }

    fn wants(self: &Arc<Self>) -> Option<Outcome> {
        let over = self.over();
        if over {
            let after = std::mem::replace(&mut self.state().after, After::Stay);
            // With something to tell the computer stays on.
            if after != After::Stay && self.clean() {
                return Some(Outcome::Power(if after == After::Off { Power::Off } else { Power::Sleep }));
            }
        }
        if self.windows.load(Relaxed) > 0 {
            return None;
        }
        if over || self.ask.load(Relaxed) {
            return Some(Outcome::Window(Box::new(View::of(self.clone()))));
        }
        if self.job.swap(true, Relaxed) {
            return None;
        }
        let r = self.clone();
        let label = format!("{} → {}", self.task.sides[0].name, self.task.sides[1].name);
        Some(Outcome::Job {
            label,
            open: None,
            work: Box::new(move |p| {
                r.stand_in(p);
                io::Result::Ok(())
            }),
        })
    }
}

/// What the app has to do for the clonings; asked in every frame.
pub fn outcome() -> Option<Outcome> {
    lock(&ALL).iter().find_map(Running::wants)
}

/// One that no window shows.
pub fn unseen() -> Option<Arc<Running>> {
    lock(&ALL).iter().find(|r| r.windows.load(Relaxed) == 0).cloned()
}

/// The app ends: what is half done is cleared away, as far as that takes no longer.
pub fn exit() {
    let all = lock(&ALL).clone();
    for r in &all {
        r.state().after = After::Stay;
        r.stop();
    }
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && all.iter().any(|r| !r.over()) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::engine::Report;

    /// So many bytes copied `secs` ago in one run.
    pub fn at_work(task: Task, runs: Vec<Run>, phase: Phase, done: u64, secs: u64) -> Arc<Running> {
        let total = runs.iter().map(|r| r.len).sum();
        let r = Running::new(task);
        r.step(Step::Prepare);
        r.step(Step::Copy);
        r.laid(runs);
        r.at(phase, done, total);
        r.state().since -= Duration::from_secs(secs);
        r
    }

    pub fn fine() -> Result<Done, Fail> {
        Ok(Done { report: Report { copied: 1, verified: true, ..Default::default() }, notes: Vec::new() })
    }

    struct Tile {
        at: AtomicU64,
        cancel: AtomicBool,
    }
    impl JobProgress for Tile {
        fn set_total(&self, _: u64) {}
        fn advance(&self, n: u64) {
            self.at.fetch_add(n, Relaxed);
        }
        fn cancelled(&self) -> bool {
            self.cancel.load(Relaxed)
        }
        fn set_current(&self, _: &str) {}
    }

    #[test]
    fn faults_stay_in_order() {
        let mut v = Vec::new();
        for r in [10..20, 40..50, 20..25, 0..5, 24..41, 60..61] {
            put(&mut v, r);
        }
        assert_eq!(v, [0..5, 10..50, 60..61]);
    }

    #[test]
    fn resting_costs_no_speed() {
        sc_net::testing::host();
        let r = at_work(Task { verify: true, ..Default::default() }, vec![Run { from: 0, to: 0, len: 1000 }], Phase::Copy, 500, 10);
        let v = r.speed().unwrap();
        assert!((v - 50.0).abs() < 2.0, "{v}");
        // 500 left to copy, 1000 to read back.
        assert!((r.left().unwrap().as_secs_f64() - 30.0).abs() < 1.0);
        r.pause(true);
        std::thread::sleep(Duration::from_millis(300));
        assert!(r.paused() && r.speed().unwrap() > 49.0);
        r.pause(false);
        assert!(!r.paused() && r.speed().unwrap() > 49.0);
        // Stopping wakes it.
        r.pause(true);
        r.stop();
        r.rest();
    }

    #[test]
    fn a_job_stands_for_it_without_a_window() {
        sc_net::testing::host();
        let r = at_work(Task { verify: true, ..Default::default() }, vec![Run { from: 0, to: 0, len: 1000 }], Phase::Verify, 500, 10);
        r.shown();
        assert!(r.wants().is_none(), "its window shows it");
        r.hidden();
        let Some(Outcome::Job { work, .. }) = r.wants() else { panic!("no job") };
        assert!(r.wants().is_none(), "one is enough");
        // Told to end, the job goes, the cloning does not: the window comes to ask.
        let t = Tile { at: AtomicU64::new(0), cancel: AtomicBool::new(false) };
        std::thread::scope(|s| {
            let job = s.spawn(|| work(&t));
            std::thread::sleep(Duration::from_millis(250));
            t.cancel.store(true, Relaxed);
            job.join().unwrap().unwrap();
        });
        assert_eq!(t.at.load(Relaxed), 1500);
        assert!(!r.stopped());
        assert!(matches!(r.wants(), Some(Outcome::Window(_))));
    }

    #[test]
    fn off_only_after_a_clean_end() {
        sc_net::testing::host();
        for (out, off) in [(fine(), true), (Err(Fail::Stopped), false), (Err(Fail::Gone), false)] {
            let r = Running::new(Task::default());
            r.shown();
            r.state().after = After::Off;
            assert!(r.wants().is_none());
            r.end(out);
            assert_eq!(matches!(r.wants(), Some(Outcome::Power(Power::Off))), off);
            assert!(r.wants().is_none(), "once");
        }
    }
}
