//! The player: one thread owns the engine, takes commands and hands out
//! frames of the size the view asks for. The thread sleeps while nothing plays.

use guirust::image::Image;
use guirust::RepaintHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use crate::engine::{Engine, System};

/// Between two looks for a new frame.
const TICK: Duration = Duration::from_millis(8);
/// Between two repaints of the time while only sound plays.
const CLOCK: Duration = Duration::from_millis(250);
/// The cursor may run over many files: a file is opened when it stays this long.
const SETTLE: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Start {
    /// First frame, paused.
    #[default]
    First,
    Play,
    Muted,
}

/// What the view shows; written by the player's thread.
#[derive(Clone, Default)]
pub struct Shown {
    pub frame: Option<Arc<Image>>,
    pub playing: bool,
    pub time: f64,
    /// 0: not known yet.
    pub duration: f64,
    pub has_video: bool,
    pub has_audio: bool,
    /// Loaded: the values above are true.
    pub ready: bool,
    /// The system cannot play it.
    pub failed: bool,
    /// Because what plays (Media Foundation, GStreamer) is not there.
    pub missing: bool,
}

/// What an engine's own events mean here.
pub enum Event {
    Failed,
    /// `Engine::info` is known, or changed.
    Loaded,
    Playing,
    Paused,
    Ended,
    /// There may be a new picture.
    Look,
}

pub struct Info {
    /// 0: not known.
    pub duration: f64,
    pub has_video: bool,
    pub has_audio: bool,
}

pub enum Frame {
    Same,
    New(Image),
    /// The engine is of no more use (Windows: the graphics device was reset).
    #[cfg_attr(not(windows), allow(dead_code))]
    Lost,
}

/// Brings an engine's events, from any thread, to the player's.
pub struct Notify {
    tx: Sender<Cmd>,
    gen: u64,
}

impl Notify {
    pub fn send(&self, event: i32) {
        let _ = self.tx.send(Cmd::Event(self.gen, event));
    }
}

enum Cmd {
    Open(Option<PathBuf>, Start),
    Toggle,
    Seek(f64),
    Volume(f64, bool),
    /// Largest frame wanted, in pixels.
    Fit(u32, u32),
    /// From the engine of this generation.
    Event(u64, i32),
    Quit,
}

pub struct Player {
    tx: Sender<Cmd>,
    shown: Arc<Mutex<Shown>>,
    fit: (u32, u32),
}

fn lock(s: &Mutex<Shown>) -> MutexGuard<'_, Shown> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

impl Player {
    pub fn new(repaint: RepaintHandle, volume: f64, muted: bool) -> Self {
        let (tx, rx) = channel();
        let shown = Arc::new(Mutex::new(Shown::default()));
        let (own, out) = (tx.clone(), shown.clone());
        std::thread::spawn(move || {
            let system = System::start();
            Worker { tx: own, rx, shown: out, repaint, open: None, system, gen: 0, volume, muted, quiet: false, fit: (0, 0), clock: Instant::now() }.run();
        });
        Player { tx, shown, fit: (0, 0) }
    }

    fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    pub fn open(&self, file: Option<&Path>, start: Start) {
        *lock(&self.shown) = Shown::default();
        self.send(Cmd::Open(file.map(Path::to_path_buf), start));
    }

    pub fn shown(&self) -> Shown {
        lock(&self.shown).clone()
    }

    /// Play or pause; at the end it starts over.
    pub fn toggle(&self) {
        self.send(Cmd::Toggle);
    }

    pub fn seek(&self, to: f64) {
        self.send(Cmd::Seek(to));
    }

    pub fn volume(&self, v: f64, muted: bool) {
        self.send(Cmd::Volume(v, muted));
    }

    pub fn fit(&mut self, w: u32, h: u32) {
        if self.fit != (w, h) {
            self.fit = (w, h);
            self.send(Cmd::Fit(w, h));
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.send(Cmd::Quit);
    }
}

struct Open {
    engine: Engine,
    playing: bool,
    ended: bool,
}

struct Worker {
    tx: Sender<Cmd>,
    rx: Receiver<Cmd>,
    shown: Arc<Mutex<Shown>>,
    repaint: RepaintHandle,
    /// Goes before the system it runs on.
    open: Option<Open>,
    system: Option<System>,
    gen: u64,
    volume: f64,
    muted: bool,
    /// Started muted by the preference; the volume control ends it.
    quiet: bool,
    fit: (u32, u32),
    clock: Instant,
}

impl Worker {
    fn run(&mut self) {
        loop {
            let ticks = self.open.as_ref().is_some_and(|o| o.playing || o.engine.waits_for_frame());
            let cmd = if ticks {
                match self.rx.recv_timeout(TICK) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match self.rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => return,
                }
            };
            match cmd {
                Some(Cmd::Quit) => return,
                Some(c) => {
                    if !self.command(c) {
                        return;
                    }
                }
                None => self.tick(),
            }
        }
    }

    /// False: quit.
    fn command(&mut self, c: Cmd) -> bool {
        match c {
            Cmd::Open(file, start) => {
                self.open = None;
                self.gen += 1;
                // The one before may have drawn since.
                *lock(&self.shown) = Shown::default();
                let (mut file, mut start) = (file, start);
                // Only the file the cursor stops on is opened; settings pass.
                while file.is_some() {
                    match self.rx.recv_timeout(SETTLE) {
                        Ok(Cmd::Open(f, s)) => (file, start) = (f, s),
                        Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => return false,
                        Ok(Cmd::Fit(w, h)) => self.fit = (w, h),
                        Ok(Cmd::Volume(v, m)) => (self.volume, self.muted) = (v, m),
                        Ok(_) => {}
                        Err(RecvTimeoutError::Timeout) => break,
                    }
                }
                self.quiet = start == Start::Muted;
                if let Some(f) = file {
                    match self.load(&f, start) {
                        Some(engine) => self.open = Some(Open { engine, playing: false, ended: false }),
                        None => self.fail(),
                    }
                }
            }
            Cmd::Toggle => {
                if let Some(o) = &mut self.open {
                    if o.playing {
                        o.engine.pause();
                    } else {
                        if o.ended {
                            o.engine.seek(0.0);
                        }
                        o.engine.play();
                    }
                }
            }
            Cmd::Seek(t) => {
                if let Some(o) = &mut self.open {
                    o.ended = false;
                    o.engine.seek(t);
                }
            }
            Cmd::Volume(v, muted) => {
                (self.volume, self.muted, self.quiet) = (v, muted, false);
                self.apply_volume();
            }
            Cmd::Fit(w, h) => {
                self.fit = (w, h);
                self.draw(true);
            }
            Cmd::Event(gen, e) if gen == self.gen => self.event(e),
            Cmd::Event(..) => {}
            Cmd::Quit => return false,
        }
        true
    }

    fn event(&mut self, e: i32) {
        let Some(o) = &mut self.open else { return };
        match o.engine.event(e) {
            Some(Event::Failed) => {
                self.open = None;
                self.fail();
                return;
            }
            Some(Event::Loaded) => {
                let i = o.engine.info();
                let mut s = lock(&self.shown);
                (s.duration, s.has_video, s.has_audio, s.ready) = (i.duration, i.has_video, i.has_audio, true);
            }
            Some(Event::Playing) => (o.playing, o.ended) = (true, false),
            Some(Event::Paused) => o.playing = false,
            Some(Event::Ended) => {
                (o.playing, o.ended) = (false, true);
                // Else a seek back would play on by itself.
                o.engine.pause();
            }
            Some(Event::Look) => {}
            None => return,
        }
        let playing = o.playing;
        lock(&self.shown).playing = playing;
        self.draw(true);
        self.show_time();
    }

    fn fail(&self) {
        *lock(&self.shown) = Shown { failed: true, missing: self.system.is_none(), ..Shown::default() };
        self.repaint.request();
    }

    fn show_time(&mut self) {
        if let Some(o) = &mut self.open {
            lock(&self.shown).time = o.engine.time();
            self.clock = Instant::now();
            self.repaint.request();
        }
    }

    fn tick(&mut self) {
        if self.draw(false) || self.clock.elapsed() >= CLOCK {
            self.show_time();
        }
    }

    fn apply_volume(&self) {
        if let Some(o) = &self.open {
            o.engine.volume(self.volume, self.muted || self.quiet);
        }
    }

    fn load(&mut self, file: &Path, start: Start) -> Option<Engine> {
        let notify = Notify { tx: self.tx.clone(), gen: self.gen };
        Engine::load(self.system.as_mut()?, file, start != Start::First, self.volume, self.muted || self.quiet, notify)
    }

    /// `again`: also the picture drawn before (a new size). True: there is a new one.
    fn draw(&mut self, again: bool) -> bool {
        let (Some(o), Some(sys)) = (&mut self.open, &mut self.system) else { return false };
        match o.engine.frame(sys, self.fit, again) {
            Frame::Same => false,
            Frame::New(img) => {
                lock(&self.shown).frame = Some(Arc::new(img));
                self.repaint.request();
                true
            }
            Frame::Lost => {
                self.open = None;
                self.fail();
                false
            }
        }
    }
}
