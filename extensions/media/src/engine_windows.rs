//! Media Foundation: Windows' own decoders and sound; Direct3D scales the frames.

use guirust::image::Image;
use std::fs::File;
use std::path::Path;
use windows::core::{implement, Interface, BSTR, HRESULT};
use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT, S_OK};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

use crate::player::{Event, Frame, Info, Notify};
use crate::stream::FileStream;

/// Shown when `System::start` fails.
pub const MISSING: &str = "media_no_codec";

/// The player thread's hold on Media Foundation.
pub struct System {
    device: Option<Device>,
}

impl System {
    pub fn start() -> Option<Self> {
        // SAFETY: the thread's own apartment and MF reference; both last as long as the thread.
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() && MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() };
        ok.then_some(System { device: None })
    }
}

impl Drop for System {
    fn drop(&mut self) {
        // SAFETY: pairs with MFStartup; the engine is gone.
        unsafe {
            let _ = MFShutdown();
        }
    }
}

#[implement(IMFMediaEngineNotify)]
struct Callback(Notify);

impl IMFMediaEngineNotify_Impl for Callback_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> windows::core::Result<()> {
        self.0.send(event as i32);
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

pub struct Engine {
    engine: IMFMediaEngine,
    target: Option<Target>,
    /// Time stamp of the last frame drawn.
    pts: Option<i64>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the engine is ours; it stops its threads and lets the file go.
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

impl Engine {
    pub fn load(sys: &mut System, file: &Path, play: bool, volume: f64, muted: bool, notify: Notify) -> Option<Self> {
        Self::try_load(sys, file, play, volume, muted, notify).ok()
    }

    fn try_load(sys: &mut System, file: &Path, play: bool, volume: f64, muted: bool, notify: Notify) -> windows::core::Result<Self> {
        let stream = FileStream::open(File::open(file).map_err(|_| E_FAIL)?);
        if sys.device.is_none() {
            sys.device = Some(device()?);
        }
        let Some(dev) = &sys.device else { return Err(E_FAIL.into()) };
        let notify: IMFMediaEngineNotify = Callback(notify).into();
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
            let open = Engine { engine, target: None, pts: None };
            let e = &open.engine;
            open.volume(volume, muted);
            e.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC)?;
            e.SetAutoPlay(play)?;
            // The name tells the format where the content alone does not.
            let bytes = MFCreateMFByteStreamOnStreamEx(&stream)?;
            e.cast::<IMFMediaEngineEx>()?.SetSourceFromByteStream(&bytes, &BSTR::from_wide(&wide(file))?)?;
            Ok(open)
        }
    }

    pub fn event(&mut self, e: i32) -> Option<Event> {
        Some(match MF_MEDIA_ENGINE_EVENT(e) {
            MF_MEDIA_ENGINE_EVENT_ERROR | MF_MEDIA_ENGINE_EVENT_STREAMRENDERINGERROR => Event::Failed,
            MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA | MF_MEDIA_ENGINE_EVENT_DURATIONCHANGE | MF_MEDIA_ENGINE_EVENT_FORMATCHANGE => Event::Loaded,
            MF_MEDIA_ENGINE_EVENT_PLAY | MF_MEDIA_ENGINE_EVENT_PLAYING => Event::Playing,
            MF_MEDIA_ENGINE_EVENT_PAUSE => Event::Paused,
            MF_MEDIA_ENGINE_EVENT_ENDED => Event::Ended,
            MF_MEDIA_ENGINE_EVENT_LOADEDDATA | MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY | MF_MEDIA_ENGINE_EVENT_SEEKED => Event::Look,
            _ => return None,
        })
    }

    pub fn info(&self) -> Info {
        // SAFETY: calls on our own engine.
        let (d, has_video, has_audio) = unsafe { (self.engine.GetDuration(), self.engine.HasVideo().as_bool(), self.engine.HasAudio().as_bool()) };
        Info { duration: if d.is_finite() { d } else { 0.0 }, has_video, has_audio }
    }

    pub fn time(&mut self) -> f64 {
        // SAFETY: a call on our own engine.
        unsafe { self.engine.GetCurrentTime() }
    }

    pub fn play(&mut self) {
        // SAFETY: as above.
        unsafe {
            let _ = self.engine.Play();
        }
    }

    pub fn pause(&mut self) {
        // SAFETY: as above.
        unsafe {
            let _ = self.engine.Pause();
        }
    }

    pub fn seek(&mut self, t: f64) {
        // SAFETY: as above.
        unsafe {
            let _ = self.engine.SetCurrentTime(t);
        }
    }

    /// A jump ends only when its picture is asked for, also while paused.
    pub fn waits_for_frame(&self) -> bool {
        // SAFETY: as above.
        unsafe { self.engine.IsSeeking().as_bool() && self.engine.HasVideo().as_bool() }
    }

    pub fn volume(&self, volume: f64, muted: bool) {
        // SAFETY: as above.
        unsafe {
            let _ = self.engine.SetVolume(volume.clamp(0.0, 1.0));
            let _ = self.engine.SetMuted(muted);
        }
    }

    /// The current picture, at most `fit` large. `again`: also the one drawn before (a new size).
    pub fn frame(&mut self, sys: &mut System, fit: (u32, u32), again: bool) -> Frame {
        let Some(dev) = &sys.device else { return Frame::Same };
        // SAFETY: calls on our own engine; the raw call tells "no new frame" (S_FALSE)
        // from a new one, which the wrapper does not.
        unsafe {
            if !self.engine.HasVideo().as_bool() || fit.0 == 0 || fit.1 == 0 {
                return Frame::Same;
            }
            let mut pts = 0i64;
            let hr = (Interface::vtable(&self.engine).OnVideoStreamTick)(self.engine.as_raw(), &mut pts);
            if hr == S_OK {
                self.pts = Some(pts);
            } else if !(again && self.pts.is_some()) {
                return Frame::Same;
            }
        }
        match grab(self, dev, fit) {
            Ok(img) => Frame::New(img),
            // The graphics device was reset (driver update, sleep): the next file gets a new one.
            Err(e) if device_lost(e.code()) => {
                sys.device = None;
                Frame::Lost
            }
            Err(_) => Frame::Same,
        }
    }
}

fn device_lost(e: HRESULT) -> bool {
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
    [DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET].contains(&e)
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
fn fitted(video: (u32, u32), aspect: (u32, u32), room: (u32, u32)) -> (u32, u32) {
    let h = video.1.max(1) as f64;
    let w = if aspect.0 > 0 && aspect.1 > 0 { h * aspect.0 as f64 / aspect.1 as f64 } else { video.0.max(1) as f64 };
    let s = (room.0 as f64 / w).min(room.1 as f64 / h).min(1.0);
    (((w * s).round() as u32).max(1), ((h * s).round() as u32).max(1))
}

fn grab(o: &mut Engine, dev: &Device, fit: (u32, u32)) -> windows::core::Result<Image> {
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

#[cfg(test)]
mod tests {
    #[test]
    fn fits_the_room() {
        assert_eq!(super::fitted((720, 576), (16, 9), (512, 1000)), (512, 288));
        assert_eq!(super::fitted((100, 50), (2, 1), (500, 500)), (100, 50));
    }
}
