//! Media Foundation player: one thread owns the engine, takes commands and hands out
//! frames of the size the view asks for. The thread sleeps while nothing plays.

use guirust::image::Image;
use guirust::RepaintHandle;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::core::{implement, Interface, BSTR, HRESULT};
use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT, S_OK};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

use crate::stream::FileStream;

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
    /// Windows cannot play it.
    pub failed: bool,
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
            // SAFETY: the thread's own apartment and MF reference; both last as long as the thread.
            let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() && MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() };
            if !ok {
                lock(&out).failed = true;
                repaint.request();
                return;
            }
            Worker { tx: own, rx, shown: out, repaint, device: None, open: None, gen: 0, volume, muted, quiet: false, fit: (0, 0), clock: Instant::now() }.run();
            // SAFETY: pairs with MFStartup; the engine is gone.
            unsafe {
                let _ = MFShutdown();
            }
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

#[implement(IMFMediaEngineNotify)]
struct Notify {
    tx: Sender<Cmd>,
    gen: u64,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> windows::core::Result<()> {
        let _ = self.tx.send(Cmd::Event(self.gen, event as i32));
        Ok(())
    }
}

struct Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    manager: IMFDXGIDeviceManager,
}

/// Where frames of one size are drawn, and the copy the CPU reads.
struct Target {
    size: (u32, u32),
    texture: ID3D11Texture2D,
    staging: ID3D11Texture2D,
}

struct Open {
    engine: IMFMediaEngine,
    target: Option<Target>,
    /// Time stamp of the last frame drawn.
    pts: Option<i64>,
    playing: bool,
    ended: bool,
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the engine is ours; it stops its threads and lets the file go.
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

struct Worker {
    tx: Sender<Cmd>,
    rx: Receiver<Cmd>,
    shown: Arc<Mutex<Shown>>,
    repaint: RepaintHandle,
    device: Option<Device>,
    open: Option<Open>,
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
            let playing = self.open.as_ref().is_some_and(|o| o.playing);
            let cmd = if playing {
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
                        Ok(o) => self.open = Some(o),
                        Err(_) => self.fail(),
                    }
                }
            }
            Cmd::Toggle => {
                if let Some(o) = &mut self.open {
                    // SAFETY: calls on our own engine.
                    unsafe {
                        if o.playing {
                            let _ = o.engine.Pause();
                        } else {
                            if o.ended {
                                let _ = o.engine.SetCurrentTime(0.0);
                            }
                            let _ = o.engine.Play();
                        }
                    }
                }
            }
            Cmd::Seek(t) => {
                if let Some(o) = &mut self.open {
                    o.ended = false;
                    // SAFETY: as above.
                    unsafe {
                        let _ = o.engine.SetCurrentTime(t);
                    }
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
            Cmd::Event(gen, e) if gen == self.gen => self.event(MF_MEDIA_ENGINE_EVENT(e)),
            Cmd::Event(..) => {}
            Cmd::Quit => return false,
        }
        true
    }

    fn event(&mut self, e: MF_MEDIA_ENGINE_EVENT) {
        let Some(o) = &mut self.open else { return };
        match e {
            MF_MEDIA_ENGINE_EVENT_ERROR | MF_MEDIA_ENGINE_EVENT_STREAMRENDERINGERROR => {
                self.open = None;
                self.fail();
                return;
            }
            MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA | MF_MEDIA_ENGINE_EVENT_DURATIONCHANGE | MF_MEDIA_ENGINE_EVENT_FORMATCHANGE => {
                // SAFETY: calls on our own engine.
                let (d, v, a) = unsafe { (o.engine.GetDuration(), o.engine.HasVideo().as_bool(), o.engine.HasAudio().as_bool()) };
                let mut s = lock(&self.shown);
                (s.duration, s.has_video, s.has_audio, s.ready) = (if d.is_finite() { d } else { 0.0 }, v, a, true);
            }
            MF_MEDIA_ENGINE_EVENT_PLAY | MF_MEDIA_ENGINE_EVENT_PLAYING => (o.playing, o.ended) = (true, false),
            MF_MEDIA_ENGINE_EVENT_PAUSE => o.playing = false,
            MF_MEDIA_ENGINE_EVENT_ENDED => {
                (o.playing, o.ended) = (false, true);
                // Else a seek back would play on by itself.
                // SAFETY: a call on our own engine.
                unsafe {
                    let _ = o.engine.Pause();
                }
            }
            MF_MEDIA_ENGINE_EVENT_LOADEDDATA | MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY | MF_MEDIA_ENGINE_EVENT_SEEKED => {}
            _ => return,
        }
        let playing = o.playing;
        lock(&self.shown).playing = playing;
        self.draw(true);
        self.show_time();
    }

    fn fail(&self) {
        *lock(&self.shown) = Shown { failed: true, ..Shown::default() };
        self.repaint.request();
    }

    fn show_time(&mut self) {
        if let Some(o) = &self.open {
            // SAFETY: a call on our own engine.
            lock(&self.shown).time = unsafe { o.engine.GetCurrentTime() };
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
            set_volume(&o.engine, self.volume, self.muted || self.quiet);
        }
    }

    fn load(&mut self, file: &Path, start: Start) -> windows::core::Result<Open> {
        let stream = FileStream::open(File::open(file).map_err(|_| E_FAIL)?);
        if self.device.is_none() {
            self.device = Some(device()?);
        }
        let Some(dev) = &self.device else { return Err(E_FAIL.into()) };
        let notify: IMFMediaEngineNotify = Notify { tx: self.tx.clone(), gen: self.gen }.into();
        // SAFETY: COM calls with live objects; the engine keeps its own references.
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 3)?;
            let attrs = attrs.ok_or(E_FAIL)?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &dev.manager)?;
            attrs.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &attrs)?;
            let open = Open { engine, target: None, pts: None, playing: false, ended: false };
            let e = &open.engine;
            set_volume(e, self.volume, self.muted || self.quiet);
            e.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC)?;
            e.SetAutoPlay(start != Start::First)?;
            // The name tells the format where the content alone does not.
            let bytes = MFCreateMFByteStreamOnStreamEx(&stream)?;
            e.cast::<IMFMediaEngineEx>()?.SetSourceFromByteStream(&bytes, &BSTR::from_wide(&wide(file))?)?;
            Ok(open)
        }
    }

    /// Takes the engine's current frame. `again`: also the one drawn before (a new
    /// size). True: there is a new picture.
    fn draw(&mut self, again: bool) -> bool {
        let (Some(o), Some(dev)) = (&mut self.open, &self.device) else { return false };
        // SAFETY: calls on our own engine; the raw call tells "no new frame" (S_FALSE)
        // from a new one, which the wrapper does not.
        unsafe {
            if !o.engine.HasVideo().as_bool() || self.fit.0 == 0 || self.fit.1 == 0 {
                return false;
            }
            let mut pts = 0i64;
            let hr = (Interface::vtable(&o.engine).OnVideoStreamTick)(o.engine.as_raw(), &mut pts);
            if hr == S_OK {
                o.pts = Some(pts);
            } else if !(again && o.pts.is_some()) {
                return false;
            }
        }
        match grab(o, dev, self.fit) {
            Ok(img) => {
                lock(&self.shown).frame = Some(Arc::new(img));
                self.repaint.request();
                true
            }
            Err(e) => {
                // The graphics device was reset (driver update, sleep): the next file gets a new one.
                if device_lost(e.code()) {
                    (self.open, self.device) = (None, None);
                    self.fail();
                }
                false
            }
        }
    }
}

fn device_lost(e: HRESULT) -> bool {
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
    [DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET].contains(&e)
}

fn set_volume(e: &IMFMediaEngine, volume: f64, muted: bool) {
    // SAFETY: calls on a live engine.
    unsafe {
        let _ = e.SetVolume(volume.clamp(0.0, 1.0));
        let _ = e.SetMuted(muted);
    }
}

fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().collect()
}

/// The graphics card, or Windows' software device where there is none.
fn device() -> windows::core::Result<Device> {
    let make = |kind: D3D_DRIVER_TYPE| -> windows::core::Result<Device> {
        let (mut device, mut context, mut manager, mut token) = (None, None, None, 0u32);
        // SAFETY: out pointers to locals; the objects are used only when the calls succeed.
        unsafe {
            D3D11CreateDevice(None, kind, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
            let (device, context): (ID3D11Device, ID3D11DeviceContext) = (device.ok_or(E_FAIL)?, context.ok_or(E_FAIL)?);
            // The engine draws with it on its own threads.
            let _ = device.cast::<ID3D10Multithread>()?.SetMultithreadProtected(true);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.ok_or(E_FAIL)?;
            manager.ResetDevice(&device, token)?;
            Ok(Device { device, context, manager })
        }
    };
    make(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| make(D3D_DRIVER_TYPE_WARP))
}

/// `video` scaled into `room`, never enlarged; `aspect` is the shape of the picture
/// (pixels need not be square).
pub fn fitted(video: (u32, u32), aspect: (u32, u32), room: (u32, u32)) -> (u32, u32) {
    let h = video.1.max(1) as f64;
    let w = if aspect.0 > 0 && aspect.1 > 0 { h * aspect.0 as f64 / aspect.1 as f64 } else { video.0.max(1) as f64 };
    let s = (room.0 as f64 / w).min(room.1 as f64 / h).min(1.0);
    (((w * s).round() as u32).max(1), ((h * s).round() as u32).max(1))
}

fn grab(o: &mut Open, dev: &Device, fit: (u32, u32)) -> windows::core::Result<Image> {
    // SAFETY: calls on our own objects; the mapped rows are read inside their pitch
    // and before Unmap.
    unsafe {
        let (mut w, mut h, mut ax, mut ay) = (0, 0, 0, 0);
        o.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h))?;
        let _ = o.engine.GetVideoAspectRatio(Some(&mut ax), Some(&mut ay));
        let size = fitted((w, h), (ax, ay), fit);
        if o.target.as_ref().is_none_or(|t| t.size != size) {
            o.target = Some(target(&dev.device, size)?);
        }
        let Some(t) = &o.target else { return Err(E_FAIL.into()) };
        let all = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
        let black = MFARGB { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbAlpha: 255 };
        o.engine.TransferVideoFrame(&t.texture, None, &all, Some(&black))?;
        dev.context.CopyResource(&t.staging, &t.texture);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        dev.context.Map(&t.staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let mut px = Vec::with_capacity(size.0 as usize * size.1 as usize);
        for y in 0..size.1 as usize {
            let row = std::slice::from_raw_parts(m.pData.cast::<u8>().add(y * m.RowPitch as usize).cast::<[u8; 4]>(), size.0 as usize);
            px.extend(row.iter().map(|&[b, g, r, _]| [r, g, b, 255]));
        }
        dev.context.Unmap(&t.staging, 0);
        Ok(Image::from_premultiplied(size.0 as usize, size.1 as usize, px))
    }
}

fn target(device: &ID3D11Device, size: (u32, u32)) -> windows::core::Result<Target> {
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let (mut texture, mut staging) = (None, None);
    // SAFETY: the description lives through the calls.
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        (desc.Usage, desc.BindFlags, desc.CPUAccessFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32);
        device.CreateTexture2D(&desc, None, Some(&mut staging))?;
    }
    Ok(Target { size, texture: texture.ok_or(E_FAIL)?, staging: staging.ok_or(E_FAIL)? })
}
