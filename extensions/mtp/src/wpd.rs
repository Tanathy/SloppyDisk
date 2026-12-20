//! Windows Portable Devices on one COM thread: WPD interface pointers are not `Send`,
//! so every call is a job run there, and open streams are kept there by handle.

use sc_api::{tr, RStat};
use std::collections::HashMap;
use std::io;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::{w, GUID, HSTRING, PROPVARIANT, PWSTR};
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::System::Com::StructuredStorage::{PropVariantChangeType, PropVariantToFileTime, PROPVAR_CHANGE_FLAGS};
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::{PSTF_UTC, VT_LPWSTR};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

#[derive(Clone)]
pub struct Obj {
    pub name: String,
    id: String,
    pub stat: RStat,
}

struct Dev {
    pnp: String,
    content: Option<IPortableDeviceContent>,
    /// Folder path → its children, as last listed.
    dirs: HashMap<String, Vec<Obj>>,
}

#[derive(Default)]
struct State {
    devs: HashMap<String, Dev>,
    streams: HashMap<u64, IStream>,
    /// Uploads: the stream, the folder, and the object it replaces.
    uploads: HashMap<u64, (IStream, String, String, Option<String>)>,
    next: u64,
}

type Job = Box<dyn FnOnce(&mut State) + Send>;

fn sender() -> &'static Mutex<Sender<Job>> {
    static TX: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        std::thread::spawn(move || {
            // SAFETY: plain COM initialisation of this thread.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let mut st = State::default();
            for job in rx {
                job(&mut st);
            }
        });
        Mutex::new(tx)
    })
}

fn call<R: Send + 'static>(f: impl FnOnce(&mut State) -> R + Send + 'static) -> R {
    let (tx, rx) = channel();
    let job: Job = Box::new(move |st| {
        let _ = tx.send(f(st));
    });
    sender().lock().unwrap_or_else(|e| e.into_inner()).send(job).expect("WPD thread");
    rx.recv().expect("WPD thread")
}

fn err(e: windows::core::Error) -> io::Error {
    io::Error::other(e.message())
}

fn not_found() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, tr("mtp_not_found"))
}

fn take(p: PWSTR) -> String {
    // SAFETY: a string WPD allocated for us; freed once read.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn create<T: windows::core::Interface>(clsid: &GUID) -> io::Result<T> {
    // SAFETY: in-process WPD class objects.
    unsafe { CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER) }.map_err(err)
}

/// Mass-storage volumes are also WPD devices; they already have drive letters.
pub fn is_storage(pnp: &str) -> bool {
    pnp.to_ascii_lowercase().contains("wpdbusenum")
}

/// A name usable as one path segment; device names may hold anything.
pub fn clean(name: &str) -> String {
    let s: String = name.trim().chars().map(|c| if matches!(c, '/' | '\\' | ':') || c.is_control() { '_' } else { c }).collect();
    if s.is_empty() || s == "." || s == ".." {
        "_".into()
    } else {
        s
    }
}

/// Unique, path-safe names for (pnp id, friendly name) pairs, in order.
pub fn names(list: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (pnp, friendly) in list {
        let base = clean(friendly);
        let mut name = base.clone();
        let mut n = 2;
        while out.iter().any(|(_, x)| x.eq_ignore_ascii_case(&name)) {
            name = format!("{base} ({n})");
            n += 1;
        }
        out.push((pnp.clone(), name));
    }
    out
}

/// Re-reads the connected devices; open ones that are still there stay open.
pub fn refresh() -> Vec<String> {
    call(|st| {
        let found = enumerate().unwrap_or_default();
        let named = names(&found);
        let mut old = std::mem::take(&mut st.devs);
        for (pnp, name) in &named {
            let dev = match old.remove(name) {
                Some(d) if d.pnp == *pnp => d,
                _ => Dev { pnp: pnp.clone(), content: None, dirs: HashMap::new() },
            };
            st.devs.insert(name.clone(), dev);
        }
        named.into_iter().map(|(_, n)| n).collect()
    })
}

fn enumerate() -> io::Result<Vec<(String, String)>> {
    let m: IPortableDeviceManager = create(&PortableDeviceManager)?;
    // SAFETY: two-call pattern: count, then a buffer of that many PWSTRs.
    unsafe {
        let _ = m.RefreshDeviceList();
        let mut n = 0u32;
        m.GetDevices(std::ptr::null_mut(), &mut n).map_err(err)?;
        let mut ids = vec![PWSTR::null(); n as usize];
        if n > 0 {
            m.GetDevices(ids.as_mut_ptr(), &mut n).map_err(err)?;
        }
        let mut out = Vec::new();
        for id in ids.into_iter().take(n as usize) {
            let pnp = take(id);
            if is_storage(&pnp) {
                continue;
            }
            let key = HSTRING::from(pnp.as_str());
            let mut len = 0u32;
            let _ = m.GetDeviceFriendlyName(&key, PWSTR::null(), &mut len);
            let mut buf = vec![0u16; len.max(1) as usize];
            let friendly = match m.GetDeviceFriendlyName(&key, PWSTR(buf.as_mut_ptr()), &mut len) {
                Ok(()) => String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]),
                Err(_) => String::new(),
            };
            let friendly = if friendly.trim().is_empty() { "MTP".to_string() } else { friendly };
            out.push((pnp, friendly));
        }
        Ok(out)
    }
}

fn content(st: &mut State, dev: &str) -> io::Result<IPortableDeviceContent> {
    let d = st.devs.get_mut(dev).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, tr("mtp_gone")))?;
    if let Some(c) = &d.content {
        return Ok(c.clone());
    }
    let device: IPortableDevice = create(&PortableDeviceFTM)?;
    let info: IPortableDeviceValues = create(&PortableDeviceValues)?;
    // SAFETY: COM calls with live arguments.
    let c = unsafe {
        info.SetStringValue(&WPD_CLIENT_NAME, w!("Sloppy Disk")).map_err(err)?;
        device.Open(&HSTRING::from(d.pnp.as_str()), &info).map_err(err)?;
        device.Content().map_err(err)?
    };
    d.content = Some(c.clone());
    Ok(c)
}

/// OLE automation date → time, via the system's own conversion.
fn time_of(v: &PROPVARIANT) -> Option<SystemTime> {
    // SAFETY: reads a PROPVARIANT we own.
    let ft = unsafe { PropVariantToFileTime(v, PSTF_UTC) }.ok()?;
    let t = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    // FILETIME counts 100 ns from 1601; Unix time starts 11644473600 s later.
    let secs = (t / 10_000_000).checked_sub(11_644_473_600)?;
    Some(UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_nanos((t % 10_000_000) * 100))
}

fn children(c: &IPortableDeviceContent, parent: &str) -> io::Result<Vec<Obj>> {
    // SAFETY: COM calls; returned strings are freed by `take`.
    unsafe {
        let props = c.Properties().map_err(err)?;
        let keys: IPortableDeviceKeyCollection = create(&PortableDeviceKeyCollection)?;
        for k in [WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_SIZE, WPD_OBJECT_CONTENT_TYPE, WPD_OBJECT_DATE_MODIFIED] {
            keys.Add(&k).map_err(err)?;
        }
        let e = c.EnumObjects(0, &HSTRING::from(parent), None).map_err(err)?;
        let mut out = Vec::new();
        loop {
            let mut ids = [PWSTR::null(); 64];
            let mut got = 0u32;
            let hr = e.Next(&mut ids, &mut got);
            for &id in &ids[..got as usize] {
                let id = take(id);
                let Ok(v) = props.GetValues(&HSTRING::from(id.as_str()), &keys) else { continue };
                let s = |k: &PROPERTYKEY| v.GetStringValue(k).ok().map(take).filter(|s| !s.is_empty());
                let Some(name) = s(&WPD_OBJECT_ORIGINAL_FILE_NAME).or_else(|| s(&WPD_OBJECT_NAME)) else { continue };
                let kind = v.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE).unwrap_or_default();
                let is_dir = kind == WPD_CONTENT_TYPE_FOLDER || kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT;
                let size = if is_dir { 0 } else { v.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE).unwrap_or(0) };
                let modified = v.GetValue(&WPD_OBJECT_DATE_MODIFIED).ok().and_then(|p| time_of(&p));
                out.push(Obj { name: clean(&name), id, stat: RStat { is_dir, size, modified } });
            }
            if hr.is_err() || hr.0 != 0 || got == 0 {
                hr.ok().map_err(err)?;
                break;
            }
        }
        Ok(out)
    }
}

pub fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(0) => ("/", &path[1..]),
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("/", path),
    }
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The children of `dir`; `fresh` lists again instead of using the last listing.
fn list_in(st: &mut State, dev: &str, dir: &str, fresh: bool) -> io::Result<Vec<Obj>> {
    if !fresh {
        if let Some(v) = st.devs.get(dev).and_then(|d| d.dirs.get(dir)) {
            return Ok(v.clone());
        }
    }
    let id = id_of(st, dev, dir)?;
    let c = content(st, dev)?;
    let v = match children(&c, &id) {
        Ok(v) => v,
        Err(e) => {
            // A device unplugged and back: reopen once.
            if let Some(d) = st.devs.get_mut(dev) {
                d.content = None;
                d.dirs.clear();
            }
            let c = content(st, dev).map_err(|_| e)?;
            let id = id_of(st, dev, dir)?;
            children(&c, &id)?
        }
    };
    if let Some(d) = st.devs.get_mut(dev) {
        d.dirs.insert(dir.to_string(), v.clone());
    }
    Ok(v)
}

fn find(st: &mut State, dev: &str, path: &str, fresh: bool) -> io::Result<Option<Obj>> {
    let (dir, name) = split(path);
    let (dir, name) = (dir.to_string(), name.to_string());
    Ok(list_in(st, dev, &dir, fresh)?.into_iter().find(|o| o.name == name))
}

fn id_of(st: &mut State, dev: &str, path: &str) -> io::Result<String> {
    if path == "/" {
        // SAFETY: a static wide string.
        return Ok(unsafe { WPD_DEVICE_OBJECT_ID.to_string() }.unwrap_or_default());
    }
    let o = match find(st, dev, path, false)? {
        Some(o) => Some(o),
        None => find(st, dev, path, true)?,
    };
    o.map(|o| o.id).ok_or_else(not_found)
}

fn forget(st: &mut State, dev: &str, dir: &str) {
    if let Some(d) = st.devs.get_mut(dev) {
        d.dirs.remove(dir);
        // Deeper listings may hold a removed or renamed folder.
        let prefix = join(dir, "");
        d.dirs.retain(|k, _| !k.starts_with(&prefix));
    }
}

pub fn list(dev: &str, dir: &str) -> io::Result<Vec<Obj>> {
    let (dev, dir) = (dev.to_string(), dir.to_string());
    call(move |st| list_in(st, &dev, &dir, true))
}

pub fn stat(dev: &str, path: &str) -> io::Result<Option<RStat>> {
    if path == "/" {
        return Ok(Some(RStat { is_dir: true, size: 0, modified: None }));
    }
    let (dev, path) = (dev.to_string(), path.to_string());
    call(move |st| Ok(find(st, &dev, &path, true)?.map(|o| o.stat)))
}

pub fn open(dev: &str, path: &str) -> io::Result<u64> {
    let (dev, path) = (dev.to_string(), path.to_string());
    call(move |st| {
        let id = id_of(st, &dev, &path)?;
        let c = content(st, &dev)?;
        let mut stream = None;
        let mut optimal = 0u32;
        // SAFETY: COM calls with live arguments.
        unsafe {
            let r = c.Transfer().map_err(err)?;
            r.GetStream(&HSTRING::from(id.as_str()), &WPD_RESOURCE_DEFAULT, STGM_READ.0, &mut optimal, &mut stream).map_err(err)?;
        }
        st.next += 1;
        st.streams.insert(st.next, stream.ok_or_else(not_found)?);
        Ok(st.next)
    })
}

pub fn read(h: u64, max: usize) -> io::Result<Vec<u8>> {
    call(move |st| {
        let s = st.streams.get(&h).ok_or_else(not_found)?;
        let mut buf = vec![0u8; max];
        let mut got = 0u32;
        // SAFETY: the buffer outlives the call and holds `max` bytes.
        unsafe { s.Read(buf.as_mut_ptr().cast(), max as u32, Some(&mut got)) }.ok().map_err(err)?;
        buf.truncate(got as usize);
        Ok(buf)
    })
}

pub fn close(h: u64) {
    call(move |st| {
        st.streams.remove(&h);
    })
}

fn values(parent: &str, name: &str) -> io::Result<IPortableDeviceValues> {
    let v: IPortableDeviceValues = create(&PortableDeviceValues)?;
    let (parent, name) = (HSTRING::from(parent), HSTRING::from(name));
    // SAFETY: COM calls with live arguments.
    unsafe {
        v.SetStringValue(&WPD_OBJECT_PARENT_ID, &parent).map_err(err)?;
        v.SetStringValue(&WPD_OBJECT_NAME, &name).map_err(err)?;
        v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &name).map_err(err)?;
    }
    Ok(v)
}

pub fn create_file(dev: &str, path: &str, size: u64) -> io::Result<u64> {
    let (dev, path) = (dev.to_string(), path.to_string());
    call(move |st| {
        let (dir, name) = split(&path);
        let (dir, name) = (dir.to_string(), name.to_string());
        let parent = id_of(st, &dev, &dir)?;
        let old = find(st, &dev, &path, true)?.map(|o| o.id);
        let c = content(st, &dev)?;
        let v = values(&parent, &name)?;
        let mut stream = None;
        let mut optimal = 0u32;
        let mut cookie = PWSTR::null();
        // SAFETY: COM calls with live arguments.
        unsafe {
            v.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size).map_err(err)?;
            v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_GENERIC_FILE).map_err(err)?;
            v.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_UNSPECIFIED).map_err(err)?;
            c.CreateObjectWithPropertiesAndData(&v, &mut stream, &mut optimal, &mut cookie).map_err(err)?;
        }
        if !cookie.is_null() {
            take(cookie);
        }
        st.next += 1;
        st.uploads.insert(st.next, (stream.ok_or_else(not_found)?, dev, dir, old));
        Ok(st.next)
    })
}

pub fn write(h: u64, data: Vec<u8>) -> io::Result<()> {
    call(move |st| {
        let s = &st.uploads.get(&h).ok_or_else(not_found)?.0;
        let mut at = 0;
        while at < data.len() {
            let mut put = 0u32;
            // SAFETY: the slice is live for the call.
            unsafe { s.Write(data[at..].as_ptr().cast(), (data.len() - at) as u32, Some(&mut put)) }.ok().map_err(err)?;
            if put == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            at += put as usize;
        }
        Ok(())
    })
}

/// Commits an upload (`keep`) or drops it; a committed file replaces its namesake.
pub fn finish(h: u64, keep: bool) -> io::Result<()> {
    call(move |st| {
        let (s, dev, dir, old) = st.uploads.remove(&h).ok_or_else(not_found)?;
        if !keep {
            // SAFETY: COM call on a live stream.
            let _ = unsafe { s.Revert() };
            return Ok(());
        }
        // SAFETY: as above.
        unsafe { s.Commit(STGC_DEFAULT) }.map_err(err)?;
        drop(s);
        forget(st, &dev, &dir);
        if let Some(old) = old {
            delete(st, &dev, &old)?;
        }
        Ok(())
    })
}

pub fn mkdir(dev: &str, path: &str) -> io::Result<()> {
    let (dev, path) = (dev.to_string(), path.to_string());
    call(move |st| {
        let (dir, name) = split(&path);
        let (dir, name) = (dir.to_string(), name.to_string());
        let parent = id_of(st, &dev, &dir)?;
        let c = content(st, &dev)?;
        let v = values(&parent, &name)?;
        let mut id = PWSTR::null();
        // SAFETY: COM calls with live arguments.
        unsafe {
            v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER).map_err(err)?;
            v.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_PROPERTIES_ONLY).map_err(err)?;
            c.CreateObjectWithPropertiesOnly(&v, &mut id).map_err(err)?;
        }
        if !id.is_null() {
            take(id);
        }
        forget(st, &dev, &dir);
        Ok(())
    })
}

fn delete(st: &mut State, dev: &str, id: &str) -> io::Result<()> {
    let c = content(st, dev)?;
    let ids: IPortableDevicePropVariantCollection = create(&PortableDevicePropVariantCollection)?;
    // SAFETY: COM calls; WPD wants object ids as VT_LPWSTR.
    unsafe {
        let bstr = PROPVARIANT::from(id);
        let mut v = PROPVARIANT::default();
        PropVariantChangeType(&mut v, &bstr, PROPVAR_CHANGE_FLAGS(0), VT_LPWSTR).map_err(err)?;
        ids.Add(&v).map_err(err)?;
        c.Delete(PORTABLE_DEVICE_DELETE_WITH_RECURSION.0 as u32, &ids, std::ptr::null_mut()).map_err(err)
    }
}

pub fn remove(dev: &str, path: &str) -> io::Result<()> {
    let (dev, path) = (dev.to_string(), path.to_string());
    call(move |st| {
        let id = id_of(st, &dev, &path)?;
        delete(st, &dev, &id)?;
        forget(st, &dev, split(&path).0);
        forget(st, &dev, &path);
        Ok(())
    })
}

/// Renames in place; WPD has no portable move between folders.
pub fn rename(dev: &str, from: &str, to: &str) -> io::Result<()> {
    let (dev, from, to) = (dev.to_string(), from.to_string(), to.to_string());
    call(move |st| {
        let ((a, _), (b, name)) = (split(&from), split(&to));
        if a != b {
            return Err(io::Error::new(io::ErrorKind::Unsupported, tr("mtp_move")));
        }
        let dir = a.to_string();
        let id = id_of(st, &dev, &from)?;
        let c = content(st, &dev)?;
        let v: IPortableDeviceValues = create(&PortableDeviceValues)?;
        let name = HSTRING::from(name);
        // SAFETY: COM calls with live arguments.
        unsafe {
            v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &name).map_err(err)?;
            v.SetStringValue(&WPD_OBJECT_NAME, &name).map_err(err)?;
            c.Properties().map_err(err)?.SetValues(&HSTRING::from(id.as_str()), &v).map_err(err)?;
        }
        forget(st, &dev, &dir);
        forget(st, &dev, &from);
        Ok(())
    })
}

/// Device arrival and removal (WPD interface class) → `on_change`, on a system thread.
pub fn watch(on_change: fn()) {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    static CB: OnceLock<fn()> = OnceLock::new();
    if CB.set(on_change).is_err() {
        return;
    }
    unsafe extern "system" fn cb(_: HCMNOTIFICATION, _: *const core::ffi::c_void, _: CM_NOTIFY_ACTION, _: *const CM_NOTIFY_EVENT_DATA, _: u32) -> u32 {
        if let Some(f) = CB.get() {
            f();
        }
        0
    }
    let mut filter = CM_NOTIFY_FILTER { cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32, FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, ..Default::default() };
    filter.u.DeviceInterface.ClassGuid = GUID::from_u128(0x6ac27878_a6fa_4155_ba85_f98f491d4f33);
    let mut h = HCMNOTIFICATION::default();
    // SAFETY: the filter is read during the call; the callback is a plain function.
    // The registration lives as long as the process.
    let _ = unsafe { CM_Register_Notification(&filter, None, Some(cb), &mut h) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names() {
        assert!(is_storage(r"\\?\SWD#WPDBUSENUM#_??_USBSTOR#DISK&VEN_SANDISK#{53f56307-b6bf-11d0-94f2-00a0c91efb8b}"));
        assert!(!is_storage(r"\\?\usb#vid_18d1&pid_4ee1#abc#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"));
        let n = names(&[("a".into(), "Pixel 8".into()), ("b".into(), "pixel 8".into()), ("c".into(), "A/B: C".into()), ("d".into(), " ".into())]);
        let n: Vec<_> = n.into_iter().map(|x| x.1).collect();
        assert_eq!(n, ["Pixel 8", "pixel 8 (2)", "A_B_ C", "_"]);
    }

    #[test]
    fn paths() {
        assert_eq!(split("/"), ("/", ""));
        assert_eq!(split("/a"), ("/", "a"));
        assert_eq!(split("/a/b"), ("/a", "b"));
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/a", "b"), "/a/b");
    }

    /// Lists every connected MTP device's top level; a no-op without one.
    #[test]
    fn enumerate_devices() {
        assert!(call(|_| enumerate()).is_ok());
        for name in refresh() {
            let top = list(&name, "/");
            println!("{name}: {:?}", top.map(|v| v.into_iter().map(|o| o.name).collect::<Vec<_>>()));
        }
    }
}
