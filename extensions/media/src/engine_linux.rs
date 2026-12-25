//! GStreamer: the system's decoders and sound; the frames are scaled by it and taken by us.

use guirust::image::Image;
use std::ffi::{c_int, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;

use crate::gst::{self, gst, Gst, Message, Obj, P};
use crate::player::{Event, Frame, Info, Notify};

/// Shown when `System::start` fails.
pub const MISSING: &str = "media_no_gstreamer";

/// The picture's way to us. Phones store it turned and say so (`videoflip`);
/// `room` holds the largest size wanted, and the scaler keeps the shape within it.
const SINK: &CStr = c"videoconvert ! videoflip video-direction=auto ! videoscale ! videoconvert ! capsfilter name=room ! appsink name=out max-buffers=1 drop=true wait-on-eos=false enable-last-sample=false";
const ELEMENTS: [&CStr; 6] = [c"playbin", c"appsink", c"videoconvert", c"videoscale", c"videoflip", c"autoaudiosink"];
/// GstPlayFlags: video, audio, soft-volume, deinterlace.
const FLAGS: &CStr = c"video+audio+soft-volume+deinterlace";

/// Our own events, beside GStreamer's message types.
const PLAY: c_int = -1;
const PAUSE: c_int = -2;

pub struct System(&'static Gst);

impl System {
    pub fn start() -> Option<Self> {
        let g = gst()?;
        for e in ELEMENTS {
            // SAFETY: a valid name; the reference found is given back.
            unsafe {
                let f = (g.factory_find)(e.as_ptr());
                if f.is_null() {
                    return None;
                }
                (g.unref)(f);
            }
        }
        Some(System(g))
    }
}

pub struct Engine {
    g: &'static Gst,
    pipe: Obj,
    room: Obj,
    out: Obj,
    notify: std::sync::Arc<Notify>,
    fit: (u32, u32),
    /// Plays as soon as it is loaded.
    autoplay: bool,
    loaded: bool,
    has_video: bool,
    playing: bool,
    /// Loading, or on the way to this place; one jump at a time.
    busy: Option<f64>,
    /// Where to go after that.
    next: Option<f64>,
    /// The size wanted changed while loading.
    stale: bool,
    /// Where the last picture was taken.
    at: f64,
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: our own pipeline; it stops its threads and lets the file go.
        unsafe { (self.g.set_state)(self.pipe.1, gst::NULL) };
    }
}

unsafe extern "C" fn on_message(_: P, m: *mut Message, notify: P) -> c_int {
    // SAFETY: GStreamer gives a live message, which is ours to free, and the Arc's
    // content that `forget` keeps until the bus goes.
    unsafe {
        let kind = (*m).kind as c_int;
        if matches!(kind, gst::EOS | gst::ERROR | gst::CLOCK_LOST | gst::DURATION_CHANGED | gst::ASYNC_DONE) {
            (*notify.cast::<Notify>()).send(kind);
        }
        if let Some(g) = gst() {
            (g.mini_unref)(m.cast());
        }
    }
    gst::DROP
}

unsafe extern "C" fn forget(notify: P) {
    // SAFETY: from Arc::into_raw in `load`.
    drop(unsafe { std::sync::Arc::from_raw(notify.cast::<Notify>()) });
}

impl Engine {
    pub fn load(sys: &mut System, file: &Path, play: bool, volume: f64, muted: bool, notify: Notify) -> Option<Self> {
        let g = sys.0;
        let name = CString::new(file.as_os_str().as_bytes()).ok()?;
        let notify = std::sync::Arc::new(notify);
        // SAFETY: valid strings; every object made is checked, and is owned by an `Obj`
        // or by the pipeline.
        unsafe {
            let make = |p: P| (!p.is_null()).then(|| Obj(g, p));
            let sink = (g.parse_bin)(SINK.as_ptr(), 1, null_mut());
            // A new element belongs to nobody yet: the pipeline takes it over.
            let (room, out) = (!sink.is_null()).then(|| (make((g.by_name)(sink, c"room".as_ptr())), make((g.by_name)(sink, c"out".as_ptr()))))?;
            let pipe = make((g.factory_make)(c"playbin".as_ptr(), std::ptr::null()))?;
            (g.object_set)(pipe.1, c"video-sink".as_ptr(), sink, null_mut::<u8>());
            (g.set_arg)(pipe.1, c"flags".as_ptr(), FLAGS.as_ptr());
            let uri = (g.filename_to_uri)(name.as_ptr(), null_mut());
            if uri.is_null() {
                return None;
            }
            (g.set_arg)(pipe.1, c"uri".as_ptr(), uri);
            (g.free)(uri.cast());
            let bus = make((g.bus)(pipe.1))?;
            (g.on_message)(bus.1, on_message, std::sync::Arc::into_raw(notify.clone()).cast_mut().cast(), forget);
            let e = Engine { g, pipe, room: room?, out: out?, notify, fit: (0, 0), autoplay: play, loaded: false, has_video: false, playing: false, busy: Some(0.0), next: None, stale: false, at: 0.0 };
            e.caps();
            e.volume(volume, muted);
            (g.set_state)(e.pipe.1, gst::PAUSED);
            Some(e)
        }
    }

    fn set(&self, o: &Obj, name: &CStr, value: &str) {
        let Ok(v) = CString::new(value) else { return };
        // SAFETY: valid strings, a live object.
        unsafe { (self.g.set_arg)(o.1, name.as_ptr(), v.as_ptr()) };
    }

    fn caps(&self) {
        let mut caps = "video/x-raw,format=RGBA,pixel-aspect-ratio=1/1".to_string();
        if self.fit.0 > 0 && self.fit.1 > 0 {
            // A range needs two ends.
            caps += &format!(",width=[1,{}],height=[1,{}]", self.fit.0.max(2), self.fit.1.max(2));
        }
        self.set(&self.room, c"caps", &caps);
    }

    fn count(&self, name: &CStr) -> bool {
        let mut n: c_int = 0;
        // SAFETY: an int property of playbin; the list ends with null.
        unsafe { (self.g.object_get)(self.pipe.1, name.as_ptr(), &mut n as *mut c_int, null_mut::<u8>()) };
        n > 0
    }

    pub fn event(&mut self, e: i32) -> Option<Event> {
        match e {
            gst::ERROR => Some(Event::Failed),
            gst::EOS => Some(Event::Ended),
            gst::DURATION_CHANGED => self.loaded.then_some(Event::Loaded),
            gst::CLOCK_LOST => {
                if self.playing {
                    // SAFETY: a live pipeline; this makes it choose a new clock.
                    unsafe {
                        (self.g.set_state)(self.pipe.1, gst::PAUSED);
                        (self.g.set_state)(self.pipe.1, gst::PLAYING);
                    }
                }
                None
            }
            gst::ASYNC_DONE => {
                self.busy = None;
                let first = !std::mem::replace(&mut self.loaded, true);
                if first {
                    self.has_video = self.count(c"n-video");
                    if self.stale && self.has_video {
                        self.next.get_or_insert(0.0);
                    }
                }
                if let Some(t) = self.next.take() {
                    self.seek(t);
                }
                if first && self.autoplay {
                    self.play();
                }
                Some(if first { Event::Loaded } else { Event::Look })
            }
            PLAY => Some(Event::Playing),
            PAUSE => Some(Event::Paused),
            _ => None,
        }
    }

    pub fn info(&self) -> Info {
        let mut d = 0i64;
        // SAFETY: a live pipeline, an out pointer to a local.
        let known = unsafe { (self.g.duration)(self.pipe.1, gst::TIME, &mut d) } != 0;
        Info { duration: if known { d.max(0) as f64 / 1e9 } else { 0.0 }, has_video: self.has_video, has_audio: self.count(c"n-audio") }
    }

    pub fn time(&mut self) -> f64 {
        if let Some(t) = self.next.or(self.busy) {
            return t;
        }
        let mut t = 0i64;
        // SAFETY: as above.
        if unsafe { (self.g.position)(self.pipe.1, gst::TIME, &mut t) } != 0 { t.max(0) as f64 / 1e9 } else { self.at }
    }

    pub fn play(&mut self) {
        self.playing = true;
        // SAFETY: a live pipeline.
        unsafe { (self.g.set_state)(self.pipe.1, gst::PLAYING) };
        self.notify.send(PLAY);
    }

    pub fn pause(&mut self) {
        self.playing = false;
        // SAFETY: as above.
        unsafe { (self.g.set_state)(self.pipe.1, gst::PAUSED) };
        self.notify.send(PAUSE);
    }

    pub fn seek(&mut self, t: f64) {
        if self.busy.is_some() {
            self.next = Some(t);
            return;
        }
        // SAFETY: as above.
        let on = unsafe { (self.g.seek)(self.pipe.1, gst::TIME, gst::FLUSH | gst::ACCURATE, (t.max(0.0) * 1e9) as i64) } != 0;
        self.busy = on.then_some(t);
    }

    /// The end of a jump is told by itself.
    pub fn waits_for_frame(&self) -> bool {
        false
    }

    pub fn volume(&self, volume: f64, muted: bool) {
        self.set(&self.pipe, c"volume", &volume.clamp(0.0, 1.0).to_string());
        self.set(&self.pipe, c"mute", if muted { "true" } else { "false" });
    }

    /// The current picture, at most `fit` large.
    pub fn frame(&mut self, _: &mut System, fit: (u32, u32), _: bool) -> Frame {
        if fit != self.fit {
            self.fit = fit;
            self.caps();
            if !self.loaded {
                self.stale = true;
            } else if self.has_video && !self.playing {
                // A still picture comes in the new size only if it is asked for again.
                let t = self.next.or(self.busy).unwrap_or(self.at);
                self.seek(t);
            }
        }
        if !self.has_video || fit.0 == 0 || fit.1 == 0 {
            return Frame::Same;
        }
        // SAFETY: a live sink; no waiting.
        let sample = unsafe { if self.playing { (self.g.try_sample)(self.out.1, 0) } else { (self.g.try_preroll)(self.out.1, 0) } };
        if sample.is_null() {
            return Frame::Same;
        }
        let img = self.image(sample);
        // SAFETY: the sample is ours.
        unsafe { (self.g.mini_unref)(sample) };
        match img {
            Some(img) => {
                self.at = self.time();
                Frame::New(img)
            }
            None => Frame::Same,
        }
    }

    /// None also for one still in an older, larger size.
    fn image(&self, sample: P) -> Option<Image> {
        let g = self.g;
        // SAFETY: a live sample, whose caps and buffer live as long; the copy is
        // bounded by the room it is given.
        unsafe {
            let (caps, buffer) = ((g.sample_caps)(sample), (g.sample_buffer)(sample));
            if caps.is_null() || buffer.is_null() {
                return None;
            }
            let s = (g.caps_structure)(caps, 0);
            let int = |name: &CStr| {
                let mut v: c_int = 0;
                ((g.structure_int)(s, name.as_ptr(), &mut v) != 0 && v > 0).then_some(v as u32)
            };
            let (w, h) = (int(c"width")?, int(c"height")?);
            if w > self.fit.0.max(2) || h > self.fit.1.max(2) {
                return None;
            }
            let mut px = vec![[0u8; 4]; w as usize * h as usize];
            let size = px.len() * 4;
            if (g.buffer_extract)(buffer, 0, px.as_mut_ptr().cast(), size) != size {
                return None;
            }
            px.iter_mut().for_each(|p| p[3] = 255);
            Some(Image::from_premultiplied(w as usize, h as usize, px))
        }
    }
}
