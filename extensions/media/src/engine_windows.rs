//! Media Foundation: Windows' own decoders and sound; Direct3D scales the frames.

use crate::player::{Event, Frame, Info, Notify};
use crate::stream::FileStream;
use guirust::image::Image;
use sc_base::com;
use sc_base::com::{check, out, Error, Guid, Object, Raw, Result, Serve, Served, E_FAIL};
use std::ffi::c_void;
use std::fs::File;
use std::path::Path;
use std::ptr::{null, null_mut};

const ENGINE_FACTORY: Guid = Guid::new(0xb44392da_499b_446b_a4cb_005fead0e6d5);
const I_ENGINE_FACTORY: Guid = Guid::new(0x4d645ace_26aa_4688_9be1_df3516990b93);
const I_ENGINE_EX: Guid = Guid::new(0x83015ead_b1e6_40d0_a98a_37145ffe1ad1);
const I_ENGINE_NOTIFY: Guid = Guid::new(0xfee7c112_e776_42b5_9bbf_0048524e2bd5);
const I_MULTITHREAD: Guid = Guid::new(0x9b7e4e00_342c_4106_a19f_4f2704f689f0);
/// Attributes of an engine.
const CALLBACK: Guid = Guid::new(0xc60381b8_83a4_41f8_a3d0_de05076849a9);
const DXGI_MANAGER: Guid = Guid::new(0x065702da_1094_486d_8617_ee7cc4ee4648);
const OUTPUT_FORMAT: Guid = Guid::new(0x5066893c_8cf9_42bc_8b8a_472212e52726);
/// DXGI_FORMAT_B8G8R8A8_UNORM.
const BGRA: u32 = 87;

#[link(name = "mfplat")]
extern "system" {
    fn MFStartup(version: u32, flags: u32) -> i32;
    fn MFShutdown() -> i32;
    fn MFCreateAttributes(out: *mut Raw, size: u32) -> i32;
    fn MFCreateDXGIDeviceManager(token: *mut u32, out: *mut Raw) -> i32;
    fn MFCreateMFByteStreamOnStreamEx(stream: Raw, out: *mut Raw) -> i32;
}

#[link(name = "d3d11")]
extern "system" {
    fn D3D11CreateDevice(adapter: Raw, kind: u32, software: Raw, flags: u32, levels: *const u32, n: u32, sdk: u32, device: *mut Raw, level: *mut u32, context: *mut Raw) -> i32;
}

#[link(name = "oleaut32")]
extern "system" {
    fn SysAllocStringLen(s: *const u16, n: u32) -> *mut u16;
    fn SysFreeString(s: *mut u16);
}

/// D3D11_TEXTURE2D_DESC.
#[repr(C)]
struct TextureDesc {
    width: u32,
    height: u32,
    levels: u32,
    count: u32,
    format: u32,
    /// Count and quality.
    samples: [u32; 2],
    usage: u32,
    bind: u32,
    cpu: u32,
    misc: u32,
}

/// D3D11_MAPPED_SUBRESOURCE.
#[repr(C)]
struct Mapped {
    data: *const u8,
    row: u32,
    depth: u32,
}

/// Shown when `System::start` fails.
pub const MISSING: &str = "media_no_codec";

/// The player thread's hold on Media Foundation.
pub struct System {
    device: Option<Device>,
}

impl System {
    pub fn start() -> Option<Self> {
        const VERSION: u32 = 0x2_0070;
        // SAFETY: the MF reference lasts as long as the thread.
        let ok = com::start().is_ok() && check(unsafe { MFStartup(VERSION, 0) }).is_ok();
        ok.then_some(System { device: None })
    }
}

impl Drop for System {
    fn drop(&mut self) {
        // SAFETY: pairs with MFStartup; the engine is gone.
        unsafe {
            MFShutdown();
        }
    }
}

/// IMFMediaEngineNotify.
struct Callback(Notify);

impl Callback {
    unsafe extern "system" fn event(o: Raw, event: u32, _: usize, _: u32) -> i32 {
        // SAFETY: called on ours.
        unsafe { Served::<Self>::of(o) }.0.send(event as i32);
        0
    }
}

impl Serve for Callback {
    const IDS: &'static [Guid] = &[I_ENGINE_NOTIFY];
    const TABLE: &'static [*const ()] = &[Served::<Self>::query as *const (), Served::<Self>::add as *const (), Served::<Self>::release as *const (), Self::event as *const ()];
}

struct Device {
    /// ID3D11Device, ID3D11DeviceContext, IMFDXGIDeviceManager.
    device: Object,
    context: Object,
    manager: Object,
}

/// Where frames of one size are drawn, and the copy the CPU reads.
struct Target {
    size: (u32, u32),
    texture: Object,
    staging: Object,
}

pub struct Engine {
    /// IMFMediaEngineEx.
    engine: Object,
    target: Option<Target>,
    /// Time stamp of the last frame drawn.
    pts: Option<i64>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the engine is ours; it stops its threads and lets the file go.
        unsafe {
            com!(self.engine, 42, () -> i32);
        }
    }
}

impl Engine {
    pub fn load(sys: &mut System, file: &Path, play: bool, volume: f64, muted: bool, notify: Notify) -> Option<Self> {
        Self::try_load(sys, file, play, volume, muted, notify).ok()
    }

    fn try_load(sys: &mut System, file: &Path, play: bool, volume: f64, muted: bool, notify: Notify) -> Result<Self> {
        let stream = FileStream::open(File::open(file).map_err(|_| E_FAIL)?);
        if sys.device.is_none() {
            sys.device = Some(device()?);
        }
        let Some(dev) = &sys.device else { return Err(E_FAIL) };
        let notify = Served::object(Callback(notify));
        const PRELOAD_AUTOMATIC: u32 = 4;
        // SAFETY: calls with live objects; the engine keeps its own references.
        unsafe {
            let attrs = out(|o| MFCreateAttributes(o, 3))?;
            for (key, o) in [(CALLBACK, &notify), (DXGI_MANAGER, &dev.manager)] {
                check(com!(attrs, 27, (&key => *const Guid, o.raw() => Raw) -> i32))?;
            }
            check(com!(attrs, 21, (&OUTPUT_FORMAT => *const Guid, BGRA => u32) -> i32))?;
            let factory = com::create(&ENGINE_FACTORY, &I_ENGINE_FACTORY)?;
            let engine = out(|o| com!(factory, 3, (0 => u32, attrs.raw() => Raw, o => *mut Raw) -> i32))?;
            let open = Engine { engine: engine.query(&I_ENGINE_EX)?, target: None, pts: None };
            let e = &open.engine;
            open.volume(volume, muted);
            check(com!(e, 10, (PRELOAD_AUTOMATIC => u32) -> i32))?;
            check(com!(e, 29, (play.into() => i32) -> i32))?;
            // The name tells the format where the content alone does not.
            let bytes = out(|o| MFCreateMFByteStreamOnStreamEx(stream.raw(), o))?;
            let name = wide(file);
            let name = SysAllocStringLen(name.as_ptr(), name.len() as u32);
            let set = check(com!(e, 45, (bytes.raw() => Raw, name => *mut u16) -> i32));
            SysFreeString(name);
            set.map(|()| open)
        }
    }

    pub fn event(&mut self, e: i32) -> Option<Event> {
        // MF_MEDIA_ENGINE_EVENT_...
        Some(match e {
            // ERROR, STREAMRENDERINGERROR
            5 | 1014 => Event::Failed,
            // LOADEDMETADATA, DURATIONCHANGE, FORMATCHANGE
            10 | 21 | 1000 => Event::Loaded,
            // PLAY, PLAYING
            8 | 13 => Event::Playing,
            // PAUSE
            9 => Event::Paused,
            // ENDED
            19 => Event::Ended,
            // LOADEDDATA, FIRSTFRAMEREADY, SEEKED
            11 | 1009 | 17 => Event::Look,
            _ => return None,
        })
    }

    fn has_video(&self) -> bool {
        // SAFETY: a call on our own engine.
        unsafe { com!(self.engine, 38, () -> i32) != 0 }
    }

    pub fn info(&self) -> Info {
        // SAFETY: as above.
        let (d, sound) = unsafe { (com!(self.engine, 19, () -> f64), com!(self.engine, 39, () -> i32)) };
        Info { duration: if d.is_finite() { d } else { 0.0 }, has_video: self.has_video(), has_audio: sound != 0 }
    }

    pub fn time(&mut self) -> f64 {
        // SAFETY: as above.
        unsafe { com!(self.engine, 16, () -> f64) }
    }

    pub fn play(&mut self) {
        // SAFETY: as above.
        unsafe { com!(self.engine, 32, () -> i32) };
    }

    pub fn pause(&mut self) {
        // SAFETY: as above.
        unsafe { com!(self.engine, 33, () -> i32) };
    }

    pub fn seek(&mut self, t: f64) {
        // SAFETY: as above.
        unsafe { com!(self.engine, 17, (t => f64) -> i32) };
    }

    /// A jump ends only when its picture is asked for, also while paused.
    pub fn waits_for_frame(&self) -> bool {
        // SAFETY: as above.
        unsafe { com!(self.engine, 15, () -> i32) != 0 && self.has_video() }
    }

    pub fn volume(&self, volume: f64, muted: bool) {
        // SAFETY: as above.
        unsafe {
            com!(self.engine, 37, (volume.clamp(0.0, 1.0) => f64) -> i32);
            com!(self.engine, 35, (muted.into() => i32) -> i32);
        }
    }

    /// The current picture, at most `fit` large. `again`: also the one drawn before (a new size).
    pub fn frame(&mut self, sys: &mut System, fit: (u32, u32), again: bool) -> Frame {
        let Some(dev) = &sys.device else { return Frame::Same };
        if !self.has_video() || fit.0 == 0 || fit.1 == 0 {
            return Frame::Same;
        }
        let mut pts = 0i64;
        // SAFETY: a call on our own engine; 1 (S_FALSE): no new frame.
        let new = unsafe { com!(self.engine, 44, (&mut pts => *mut i64) -> i32) } == 0;
        if new {
            self.pts = Some(pts);
        } else if !(again && self.pts.is_some()) {
            return Frame::Same;
        }
        match grab(self, dev, fit) {
            Ok(img) => Frame::New(img),
            // The graphics device was reset (driver update, sleep): the next file gets a new one.
            Err(e) if device_lost(e) => {
                sys.device = None;
                Frame::Lost
            }
            Err(_) => Frame::Same,
        }
    }
}

fn device_lost(e: Error) -> bool {
    // DXGI_ERROR_DEVICE_REMOVED, _HUNG, _RESET
    (0x887A_0005..=0x887A_0007).contains(&(e.0 as u32))
}

fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().collect()
}

/// The graphics card, or Windows' software device where there is none.
fn device() -> Result<Device> {
    const HARDWARE: u32 = 1;
    const WARP: u32 = 5;
    const VIDEO: u32 = 0x800;
    const BGRA_TARGETS: u32 = 0x20;
    const SDK_VERSION: u32 = 7;
    let make = |kind: u32| -> Result<Device> {
        // SAFETY: out pointers to locals; the objects are used only when the calls succeed.
        unsafe {
            let mut context = Err(E_FAIL);
            let device = out(|d| {
                let mut made = 0;
                context = out(|c| {
                    made = D3D11CreateDevice(null_mut(), kind, null_mut(), VIDEO | BGRA_TARGETS, null(), 0, SDK_VERSION, d, null_mut(), c);
                    made
                });
                made
            })?;
            let context = context?;
            // The engine draws with it on its own threads.
            com!(device.query(&I_MULTITHREAD)?, 5, (1 => i32) -> i32);
            let mut token = 0;
            let manager = out(|o| MFCreateDXGIDeviceManager(&mut token, o))?;
            check(com!(manager, 7, (device.raw() => Raw, token => u32) -> i32))?;
            Ok(Device { device, context, manager })
        }
    };
    make(HARDWARE).or_else(|_| make(WARP))
}

/// `video` scaled into `room`, never enlarged; `aspect` is the shape of the picture
/// (pixels need not be square).
fn fitted(video: (u32, u32), aspect: (u32, u32), room: (u32, u32)) -> (u32, u32) {
    let h = video.1.max(1) as f64;
    let w = if aspect.0 > 0 && aspect.1 > 0 { h * aspect.0 as f64 / aspect.1 as f64 } else { video.0.max(1) as f64 };
    let s = (room.0 as f64 / w).min(room.1 as f64 / h).min(1.0);
    (((w * s).round() as u32).max(1), ((h * s).round() as u32).max(1))
}

fn grab(o: &mut Engine, dev: &Device, fit: (u32, u32)) -> Result<Image> {
    const MAP_READ: u32 = 1;
    // SAFETY: calls on our own objects; the mapped rows are read inside their pitch
    // and before Unmap.
    unsafe {
        let (mut w, mut h, mut ax, mut ay) = (0, 0, 0, 0);
        check(com!(o.engine, 40, (&mut w => *mut u32, &mut h => *mut u32) -> i32))?;
        com!(o.engine, 41, (&mut ax => *mut u32, &mut ay => *mut u32) -> i32);
        let size = fitted((w, h), (ax, ay), fit);
        if o.target.as_ref().is_none_or(|t| t.size != size) {
            o.target = Some(target(&dev.device, size)?);
        }
        let Some(t) = &o.target else { return Err(E_FAIL) };
        let all = [0, 0, size.0 as i32, size.1 as i32];
        // Blue, green, red, alpha.
        let black = [0u8, 0, 0, 255];
        check(com!(o.engine, 43, (t.texture.raw() => Raw, null() => *const c_void, &all => *const [i32; 4], &black => *const [u8; 4]) -> i32))?;
        com!(dev.context, 47, (t.staging.raw() => Raw, t.texture.raw() => Raw) -> ());
        let mut m = Mapped { data: null(), row: 0, depth: 0 };
        check(com!(dev.context, 14, (t.staging.raw() => Raw, 0 => u32, MAP_READ => u32, 0 => u32, &mut m => *mut Mapped) -> i32))?;
        let mut px = Vec::with_capacity(size.0 as usize * size.1 as usize);
        for y in 0..size.1 as usize {
            let row = std::slice::from_raw_parts(m.data.add(y * m.row as usize).cast::<[u8; 4]>(), size.0 as usize);
            px.extend(row.iter().map(|&[b, g, r, _]| [r, g, b, 255]));
        }
        com!(dev.context, 15, (t.staging.raw() => Raw, 0 => u32) -> ());
        Ok(Image::from_premultiplied(size.0 as usize, size.1 as usize, px))
    }
}

fn target(device: &Object, size: (u32, u32)) -> Result<Target> {
    const RENDER_TARGET: u32 = 0x20;
    const STAGING: u32 = 3;
    const CPU_READ: u32 = 0x2_0000;
    let make = |usage, bind, cpu| {
        let desc = TextureDesc { width: size.0, height: size.1, levels: 1, count: 1, format: BGRA, samples: [1, 0], usage, bind, cpu, misc: 0 };
        // SAFETY: the description lives through the call.
        out(|o| unsafe { com!(device, 5, (&desc => *const TextureDesc, null() => *const c_void, o => *mut Raw) -> i32) })
    };
    Ok(Target { size, texture: make(0, RENDER_TARGET, 0)?, staging: make(STAGING, 0, CPU_READ)? })
}

#[cfg(test)]
mod tests {
    #[test]
    fn fits_the_room() {
        assert_eq!(super::fitted((720, 576), (16, 9), (512, 1000)), (512, 288));
        assert_eq!(super::fitted((100, 50), (2, 1), (500, 500)), (100, 50));
    }
}
