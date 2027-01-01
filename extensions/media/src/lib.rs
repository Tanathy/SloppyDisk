//! Native extension (sc_api): the quick view (Ctrl+Q) plays video and audio, in the
//! other panel's area. The file under the cursor is loaded by the system's own decoders;
//! what they do not know is shown by an installed player, embedded.

#[cfg_attr(windows, path = "engine_windows.rs")]
#[cfg_attr(not(windows), path = "engine_linux.rs")]
mod engine;
mod external;
#[cfg(not(windows))]
mod gst;
mod player;
#[cfg(windows)]
mod stream;

use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::text::Family;
use guirust::ui::{Response, Sense, Ui};
use guirust::RepaintHandle;
use external::External;
use player::{Player, Shown, Start};
use sc_api::{tr, Plugin, ViewKind, Viewer};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Media;

sc_api::export!(Media);

/// What the systems can play (some need further codecs), and what players take.
const VIDEO: &[&str] = &["mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "asf", "mpg", "mpeg", "mpe", "ts", "m2ts", "mts", "vob", "3gp", "3g2", "flv", "ogv"];
const FORMATS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "asf", "mpg", "mpeg", "mpe", "ts", "m2ts", "mts", "vob", "3gp", "3g2", "flv", "ogv", // video
    "mp3", "m4a", "m4b", "aac", "flac", "wav", "wma", "ogg", "oga", "opus", "aif", "aiff", "ac3", "ec3", "amr", "mka", "mp2", "ape", "wv", // audio
];

/// Source files have the same extension. Packets of 188 bytes begin with a sync byte, those of
/// 192 with a time in front of it.
fn transport_stream(file: &Path) -> bool {
    let mut b = Vec::new();
    let read = std::fs::File::open(file).and_then(|f| f.take(200).read_to_end(&mut b));
    let sync = |i: usize| b.get(i) == Some(&0x47);
    read.is_ok() && (sync(0) && (sync(188) || b.len() <= 188) || sync(4) && sync(196))
}

impl Plugin for Media {
    fn id(&self) -> &'static str {
        "media"
    }
    fn name(&self) -> String {
        tr("media").into()
    }
    fn description(&self) -> String {
        tr("media_desc").into()
    }
    fn view_formats(&self) -> &'static [&'static str] {
        FORMATS
    }
    fn claims(&self, file: &Path) -> bool {
        let stream = ["ts", "mts", "m2ts"].iter().any(|x| file.extension().is_some_and(|e| e.eq_ignore_ascii_case(x)));
        !stream || transport_stream(file)
    }
    fn view_kind(&self) -> ViewKind {
        ViewKind::Media
    }
    fn viewer(&self) -> Option<Box<dyn Viewer>> {
        Some(Box::new(View::default()))
    }
    fn has_settings(&self) -> bool {
        true
    }
    fn settings_ui(&self, ui: &mut Ui) -> bool {
        let mut cfg = config();
        let before = cfg.start;
        let label = |s: Start| tr(START.iter().find(|x| x.0 == s).map_or("", |x| x.2));
        ui.form_row(tr("media_start"), 230.0, |ui| {
            ui.combo_box("media_start", label(cfg.start), ui.available_width(), |ui| {
                for (s, ..) in START {
                    ui.selectable_value(&mut cfg.start, s, label(s));
                }
            });
        });
        if cfg.start != before {
            save(cfg);
        }
        cfg.start != before
    }
}

/// (value, its name in media.ini, its text)
const START: [(Start, &str, &str); 3] = [(Start::First, "first", "media_first"), (Start::Play, "play", "media_play"), (Start::Muted, "muted", "media_muted")];

#[derive(Clone, Copy, PartialEq, Debug)]
struct Config {
    start: Start,
    /// 0..=1
    volume: f32,
    muted: bool,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);

fn ini() -> PathBuf {
    (sc_api::host().config_file)("media.ini")
}

fn config() -> Config {
    *CONFIG.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| parse(&std::fs::read_to_string(ini()).unwrap_or_default()))
}

fn parse(text: &str) -> Config {
    let get = |k: &str| text.lines().filter_map(|l| l.split_once('=')).find(|x| x.0.trim() == k).map_or("", |x| x.1.trim());
    Config {
        start: START.iter().find(|s| s.1 == get("start")).map_or(Start::First, |s| s.0),
        volume: get("volume").parse().ok().filter(|v| (0.0..=1.0).contains(v)).unwrap_or(1.0),
        muted: get("muted") == "1",
    }
}

fn text(c: Config) -> String {
    let start = START.iter().find(|s| s.0 == c.start).map_or("", |s| s.1);
    format!("start={start}\nvolume={}\nmuted={}\n", c.volume, c.muted as u8)
}

fn save(c: Config) {
    *CONFIG.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
    let _ = std::fs::write(ini(), text(c));
}

#[derive(Default)]
struct View {
    /// Made for the first file; its thread lives as long as the view.
    player: Option<Player>,
    path: Option<PathBuf>,
    start: Start,
    /// Where the seek bar is held.
    seeking: Option<f32>,
    /// In place of ours for a file the system has no codec for.
    external: Option<External>,
    repaint: Option<RepaintHandle>,
}

impl Viewer for View {
    fn set(&mut self, file: Option<&Path>, repaint: &RepaintHandle) {
        if self.path.as_deref() == file {
            return;
        }
        self.path = file.map(Path::to_path_buf);
        self.seeking = None;
        self.external = None;
        self.repaint = Some(repaint.clone());
        let cfg = config();
        self.start = cfg.start;
        if self.player.is_none() && file.is_none() {
            return;
        }
        self.player.get_or_insert_with(|| Player::new(repaint.clone(), cfg.volume as f64, cfg.muted)).open(file, cfg.start);
    }

    fn ui(&mut self, ui: &mut Ui) {
        let (c, lay) = (sc_api::palette(), sc_api::layout());
        let full = ui.available_rect();
        if let Some(e) = self.external.as_mut().and_then(External::window) {
            ui.embedded(e, full.size());
            return;
        }
        ui.allocate(full.size());
        let p = ui.painter().with_clip(full);
        p.rect(full, lay.radius, c.panel);
        let Some(player) = &mut self.player else { return };
        let bar = Rect::from_min_max(pos(full.min.x, full.max.y - lay.row_height - 4.0), full.max);
        let body = Rect::from_min_max(full.min, pos(full.max.x, bar.min.y)).shrink(6.0);
        // The picture has the pixels of the screen, not of the layout.
        let k = ui.scale();
        player.fit((body.width() * k).max(1.0) as u32, (body.height() * k).max(1.0) as u32);
        let s = player.shown();
        let center = |t: &str| {
            let (fs, f) = (lay.font_size, Family::Proportional);
            p.text(pos(body.center().x - p.text_width(t, fs, f) * 0.5, body.center().y - p.line_height(fs, f) * 0.5), t, fs, f, c.text_dim);
        };
        if s.failed {
            if let (None, Some(file), Some(rp)) = (&self.external, &self.path, &self.repaint) {
                self.external = Some(External::find(file, START.iter().find(|s| s.0 == self.start).map_or("", |s| s.1), rp));
            }
            if self.external.as_ref().is_some_and(External::none) {
                center(tr(if s.missing { engine::MISSING } else { "media_no_codec" }));
            }
            return;
        }
        if !s.ready {
            return;
        }
        let video = self.path.as_deref().and_then(Path::extension).is_some_and(|e| VIDEO.iter().any(|v| e.eq_ignore_ascii_case(v)));
        if let Some(img) = &s.frame {
            p.image(Rect::from_center_size(body.center(), vec2(img.w as f32 / k, img.h as f32 / k)), img, 255);
        } else if video && !s.has_video {
            center(tr("media_no_video"));
        }
        let hit = ui.interact(body, ui.make_id("media_body"), Sense::CLICK);
        if !s.playing && (s.frame.is_some() || !video) {
            p.circle(body.center(), 26.0, c.button);
            play_mark(&p, body.center(), 11.0, c.text);
        }
        if hit.clicked {
            player.toggle();
        }
        p.hline(full.left(), full.right(), bar.top(), 1.0, c.cursor_inactive);
        self.controls(ui, bar, &s);
    }
}

fn play_mark(p: &guirust::paint::Painter, at: Pos, r: f32, c: Color) {
    p.convex(vec![pos(at.x - r * 0.6, at.y - r), pos(at.x + r, at.y), pos(at.x - r * 0.6, at.y + r)], c);
}

impl View {
    fn controls(&mut self, ui: &mut Ui, bar: Rect, s: &Shown) {
        let Some(player) = &self.player else { return };
        let (c, lay) = (sc_api::palette(), sc_api::layout());
        let p = ui.painter().with_clip(bar);
        let cy = bar.center().y;
        let button = |ui: &Ui, x: f32, id: &str| {
            let r = Rect::from_min_max(pos(x, bar.top() + 1.0), pos(x + 26.0, bar.bottom()));
            (r, ui.interact(r, ui.make_id(id), Sense::CLICK))
        };
        let (r, hit) = button(ui, bar.left(), "media_play");
        if s.playing {
            for x in [-4.0, 1.5] {
                p.rect(Rect::from_min_size(pos(r.center().x + x, cy - 5.0), vec2(2.5, 10.0)), 0.0, c.text);
            }
        } else {
            play_mark(&p, r.center(), 5.0, c.text);
        }
        if hit.clicked {
            player.toggle();
        }
        let (fs, f) = (lay.font_size, Family::Proportional);
        let now = self.seeking.map_or(s.time, |v| v as f64 * s.duration);
        let time = format!("{} / {}", clock(now), clock(s.duration));
        // As wide as its longest text, so the bar does not move while it plays.
        let time_w = p.text_width(&format!("{0} / {0}", clock(s.duration)), fs, f) + 12.0;
        let vol_w = if s.has_audio { 26.0 + 60.0 + 8.0 } else { 0.0 };
        let seek = Rect::from_min_max(pos(r.right() + 4.0, bar.top() + 1.0), pos(bar.right() - time_w - vol_w - 6.0, bar.bottom()));
        if seek.width() > 20.0 && s.duration > 0.0 {
            let mut v = self.seeking.unwrap_or((s.time / s.duration) as f32);
            let hit = track(ui, &p, seek, "media_seek", &mut v, 1.0);
            // The picture follows the hand.
            if hit.changed {
                player.seek(v as f64 * s.duration);
            }
            self.seeking = hit.pressed.then_some(v);
        }
        p.text(pos(seek.right() + 10.0, cy - p.line_height(fs, f) * 0.5), &time, fs, f, c.text_dim);
        if !s.has_audio {
            return;
        }
        let mut cfg = config();
        let muted = cfg.muted || (self.start == Start::Muted && cfg.volume > 0.0);
        let (r, hit) = button(ui, bar.right() - vol_w, "media_mute");
        let (x, ink) = (r.center().x - 4.0, if muted { c.text_dim } else { c.text });
        p.rect(Rect::from_min_size(pos(x - 5.0, cy - 2.5), vec2(4.0, 5.0)), 0.0, ink);
        p.convex(vec![pos(x - 2.0, cy - 2.5), pos(x + 3.0, cy - 6.0), pos(x + 3.0, cy + 6.0), pos(x - 2.0, cy + 2.5)], ink);
        if muted {
            p.line(pos(x + 6.0, cy - 3.5), pos(x + 13.0, cy + 3.5), 1.5, ink);
            p.line(pos(x + 6.0, cy + 3.5), pos(x + 13.0, cy - 3.5), 1.5, ink);
        } else {
            p.polyline(vec![pos(x + 6.0, cy - 3.0), pos(x + 7.5, cy), pos(x + 6.0, cy + 3.0)], 1.5, ink);
            p.polyline(vec![pos(x + 9.0, cy - 5.5), pos(x + 11.5, cy), pos(x + 9.0, cy + 5.5)], 1.5, ink);
        }
        let mut changed = hit.clicked;
        if hit.clicked {
            cfg.muted = !muted;
        }
        let vol = Rect::from_min_max(pos(r.right(), bar.top() + 1.0), pos(bar.right() - 8.0, bar.bottom()));
        let hit = track(ui, &p, vol, "media_volume", &mut cfg.volume, if muted { 0.4 } else { 1.0 });
        if hit.changed {
            (cfg.muted, changed) = (false, true);
        }
        if changed {
            // By hand from here on, whatever the preference started with.
            self.start = Start::Play;
            *CONFIG.lock().unwrap_or_else(|e| e.into_inner()) = Some(cfg);
            player.volume(cfg.volume as f64, cfg.muted);
        }
        if hit.drag_stopped || hit.clicked || (changed && !hit.pressed) {
            save(cfg);
        }
    }
}

/// A thin bar set by a click or a drag; `v` is 0..=1.
fn track(ui: &Ui, p: &guirust::paint::Painter, r: Rect, id: &str, v: &mut f32, ink: f32) -> Response {
    let c = sc_api::palette();
    let mut hit = ui.interact(r, ui.make_id(id), Sense::CLICK_AND_DRAG);
    if hit.pressed || hit.dragged {
        if let Some(at) = ui.input().pointer {
            let new = ((at.x - r.left()) / r.width().max(1.0)).clamp(0.0, 1.0);
            hit.changed = new != *v;
            *v = new;
        }
    }
    let line = Rect::from_min_max(pos(r.left(), r.center().y - 2.0), pos(r.right(), r.center().y + 2.0));
    p.rect(line, 2.0, c.button);
    let fill = Rect::from_min_max(line.min, pos(line.left() + line.width() * v.clamp(0.0, 1.0), line.max.y));
    p.rect(fill, 2.0, if ink < 1.0 { c.text_dim } else { c.text });
    hit
}

/// "4:07", "1:02:15".
fn clock(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A second of 440 Hz, 8 kHz mono.
    fn wav(p: &Path) {
        let data: Vec<u8> = (0..8000).flat_map(|i| (((i as f32 * 440.0 * std::f32::consts::TAU / 8000.0).sin() * 3000.0) as i16).to_le_bytes()).collect();
        let mut b = b"RIFF".to_vec();
        b.extend((36 + data.len() as u32).to_le_bytes());
        b.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        b.extend(8000u32.to_le_bytes());
        b.extend(16000u32.to_le_bytes());
        b.extend(b"\x02\0\x10\0data");
        b.extend((data.len() as u32).to_le_bytes());
        b.extend(data);
        std::fs::write(p, b).unwrap();
    }

    /// Two seconds of 64x48 at 10 frames/s, uncompressed: the first second red, the second blue.
    fn avi(p: &Path) {
        let le = |v: &[u32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let chunk = |id: &[u8], body: &[u8]| [id, &(body.len() as u32).to_le_bytes(), body].concat();
        const FRAME: u32 = 64 * 48 * 3;
        let main = le(&[100_000, FRAME * 10, 0, 0x10, 20, 0, 1, FRAME, 64, 48, 0, 0, 0, 0]);
        let stream = [b"vidsDIB ".to_vec(), le(&[0, 0, 0, 1, 10, 0, 20, FRAME, u32::MAX, 0, 0, 64 | 48 << 16])].concat();
        let format = le(&[40, 64, 48, 1 | 24 << 16, 0, FRAME, 0, 0, 0, 0]);
        let strl = [b"strl".to_vec(), chunk(b"strh", &stream), chunk(b"strf", &format)].concat();
        let hdrl = [b"hdrl".to_vec(), chunk(b"avih", &main), chunk(b"LIST", &strl)].concat();
        let (mut movi, mut index) = (b"movi".to_vec(), Vec::new());
        for i in 0..20 {
            index.extend([b"00db".to_vec(), le(&[0x10, movi.len() as u32, FRAME])].concat());
            let bgr: [u8; 3] = if i < 10 { [0, 0, 255] } else { [255, 0, 0] };
            movi.extend(chunk(b"00db", &bgr.repeat(64 * 48)));
        }
        let body = [b"AVI ".to_vec(), chunk(b"LIST", &hdrl), chunk(b"LIST", &movi), chunk(b"idx1", &index)].concat();
        std::fs::write(p, chunk(b"RIFF", &body)).unwrap();
    }

    #[track_caller]
    fn wait(p: &Player, f: impl Fn(&Shown) -> bool) -> Shown {
        let t = Instant::now();
        loop {
            let s = p.shown();
            if f(&s) {
                return s;
            }
            assert!(t.elapsed() < Duration::from_secs(15), "ready {} failed {} playing {} time {} frame {:?}", s.ready, s.failed, s.playing, s.time, s.frame.as_ref().map(|f| (f.w, f.h, f.px[f.w * f.h / 2 + f.w / 2])));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_media_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn config_round_trip() {
        let c = Config { start: Start::Muted, volume: 0.25, muted: true };
        assert_eq!(parse(&text(c)), c);
        assert_eq!(parse("start=x\nvolume=7"), Config { start: Start::First, volume: 1.0, muted: false });
        assert_eq!(clock(3735.4), "1:02:15");
    }

    /// Opens paused, plays to the end, starts over; the file can be renamed and deleted meanwhile.
    #[test]
    fn plays_a_sound() {
        let d = dir("sound");
        let file = d.join("a #1 100%.wav");
        wav(&file);
        let p = Player::new(RepaintHandle::headless(), 0.0, true);
        p.open(Some(&file), Start::First);
        let s = wait(&p, |s| s.ready);
        assert!(s.has_audio && !s.has_video && !s.playing && (0.9..1.1).contains(&s.duration), "{}", s.duration);
        std::fs::rename(&file, d.join("b.wav")).unwrap();
        std::fs::remove_file(d.join("b.wav")).unwrap();
        p.toggle();
        wait(&p, |s| s.playing);
        wait(&p, |s| !s.playing && s.time > 0.8);
        p.toggle();
        wait(&p, |s| s.playing && s.time < 0.8);
        p.open(None, Start::First);
        assert!(!p.shown().ready);
        // Junk with a media name is refused.
        let junk = d.join("x.mp4");
        std::fs::write(&junk, b"not a video at all").unwrap();
        p.open(Some(&junk), Start::First);
        wait(&p, |s| s.failed);
        drop(p);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The paused picture is the first frame, comes again in a new size, follows a seek and
    /// is still there to be scaled at the end.
    #[test]
    fn shows_a_picture() {
        let d = dir("picture");
        let file = d.join("a.avi");
        avi(&file);
        let mut p = Player::new(RepaintHandle::headless(), 0.0, true);
        p.fit(500, 500);
        p.open(Some(&file), Start::First);
        let is = |s: &Shown, w: usize, h: usize, blue: bool| {
            s.frame.as_ref().is_some_and(|f| {
                let c = f.px[f.w * f.h / 2 + f.w / 2];
                (f.w, f.h) == (w, h) && (c[2] > 200, c[0] > 200) == (blue, !blue) && c[3] == 255
            })
        };
        let s = wait(&p, |s| s.ready && is(s, 64, 48, false));
        assert!(s.has_video && !s.has_audio && !s.playing && (1.9..2.1).contains(&s.duration), "{}", s.duration);
        p.fit(32, 500);
        wait(&p, |s| is(s, 32, 24, false));
        // Only the last of many matters.
        for t in [0.2, 0.9, 0.4, 1.5] {
            p.seek(t);
        }
        wait(&p, |s| is(s, 32, 24, true) && (1.4..1.6).contains(&s.time));
        p.toggle();
        wait(&p, |s| s.playing);
        wait(&p, |s| !s.playing && s.time > 1.8);
        p.fit(16, 500);
        wait(&p, |s| is(s, 16, 12, true));
        p.toggle();
        wait(&p, |s| s.playing && is(s, 16, 12, false));
        drop(p);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// What the file before still draws does not get into the next one.
    #[test]
    fn a_sound_has_no_picture_of_the_file_before() {
        let d = dir("before");
        let (film, sound) = (d.join("a.avi"), d.join("b.wav"));
        avi(&film);
        wav(&sound);
        let mut p = Player::new(RepaintHandle::headless(), 0.0, true);
        p.fit(60, 500);
        for i in 0..6 {
            p.open(Some(&film), Start::First);
            wait(&p, |s| s.frame.is_some());
            // Each asks for the picture again, some of them after the next file is chosen.
            (0..40).for_each(|k| p.fit(60 - (k + i) % 9, 500));
            p.open(Some(&sound), Start::First);
            assert!(wait(&p, |s| s.ready).frame.is_none());
        }
        drop(p);
        std::fs::remove_dir_all(&d).unwrap();
    }

    struct A(View);

    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }

    const SIZE: (f32, f32) = (640.0, 420.0);

    fn view(file: &Path) -> guirust::testing::Harness<A> {
        sc_net::testing::host();
        let mut v = View::default();
        v.set(Some(file), &RepaintHandle::headless());
        guirust::testing::Harness::new(A(v), SIZE)
    }

    fn until(h: &mut guirust::testing::Harness<A>, f: impl Fn(&Shown) -> bool) {
        h.step();
        wait(h.app.0.player.as_ref().unwrap(), f);
        h.step();
    }

    /// A click on the picture's place plays, one on the bar seeks, the button pauses.
    #[test]
    fn mouse_controls() {
        let d = dir("mouse");
        let file = d.join("a.wav");
        wav(&file);
        let mut h = view(&file);
        h.app.0.player.as_ref().unwrap().volume(0.0, true);
        until(&mut h, |s| s.ready);
        assert!(h.texts().iter().any(|t| t == "0:00 / 0:01"), "{:?}", h.texts());
        h.click(pos(SIZE.0 * 0.5, SIZE.1 * 0.4));
        until(&mut h, |s| s.playing);
        until(&mut h, |s| !s.playing && s.time > 0.8);
        h.click(pos(SIZE.0 * 0.4, SIZE.1 - 16.0));
        until(&mut h, |s| (0.2..0.8).contains(&s.time));
        h.click(pos(16.0, SIZE.1 - 16.0));
        until(&mut h, |s| s.playing);
        h.click(pos(16.0, SIZE.1 - 16.0));
        until(&mut h, |s| !s.playing);
        drop(h);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Without a codec the installed players are asked for, and without one of those it is said.
    #[test]
    fn junk_has_no_player() {
        let d = dir("junk");
        let file = d.join("x.flv");
        std::fs::write(&file, b"not a video at all").unwrap();
        let mut h = view(&file);
        until(&mut h, |s| s.failed);
        for _ in 0..100 {
            h.step();
            if h.texts().iter().any(|t| t == tr("media_no_codec")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(h.texts().iter().any(|t| t == tr("media_no_codec")), "{:?}", h.texts());
        drop(h);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Pictures of the view: SC_MEDIA=<dir> SC_PICS=<dir> cargo test pictures -- --ignored
    #[test]
    #[ignore]
    fn pictures() {
        let (from, to) = (PathBuf::from(std::env::var("SC_MEDIA").unwrap()), PathBuf::from(std::env::var("SC_PICS").unwrap()));
        for f in ["h264.mp4", "s.mp3", "f.flv"] {
            let mut h = view(&from.join(f));
            until(&mut h, |s| s.failed || (s.ready && (!s.has_video || s.frame.is_some())));
            std::thread::sleep(external::DELAY * 3);
            h.step();
            h.save_png(&to.join(format!("{f}.png")));
            if f == "h264.mp4" {
                h.app.0.player.as_ref().unwrap().toggle();
                until(&mut h, |s| s.time > 1.0);
                h.save_png(&to.join("playing.png"));
            }
        }
    }

    /// Every file of a folder: SC_MEDIA=<dir> cargo test real_files -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_files() {
        let mut p = Player::new(RepaintHandle::headless(), 0.0, true);
        p.fit(640, 480);
        for f in std::fs::read_dir(std::env::var("SC_MEDIA").unwrap()).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()) {
            let name = f.file_name().unwrap().to_string_lossy().into_owned();
            let t = Instant::now();
            p.open(Some(&f), Start::First);
            let s = wait(&p, |s| s.failed || (s.ready && (!s.has_video || s.frame.is_some())));
            if s.failed {
                println!("{name}: no codec");
                continue;
            }
            let (open, first) = (t.elapsed(), s.frame.as_ref().map(|i| (i.w, i.h)));
            p.toggle();
            wait(&p, |s| s.playing);
            let (t, mut frames, mut last) = (Instant::now(), 0, 0);
            while t.elapsed() < Duration::from_secs(1) {
                let id = p.shown().frame.map_or(0, |i| i.id);
                frames += (id != last) as u32;
                last = id;
                std::thread::sleep(Duration::from_millis(2));
            }
            println!("{name}: {} ms, frame {first:?}, {:.1} s, sound {}, {frames} frames/s", open.as_millis(), s.duration, s.has_audio);
        }
    }
}
