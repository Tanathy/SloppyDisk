//! Windows Portable Devices on one COM thread: WPD interface pointers are not `Send`,
//! so every call is a job run there, and open streams are kept there by handle.

use crate::{clean, join, names, split};
use sc_api::{tr, RStat, RemoteWriter};
use sc_base::com;
use sc_base::com::{check, out, out_text, wide, Guid, Key, Object, Raw, Variant};
use std::collections::HashMap;
use std::io;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Classes, each with the interface asked of it.
const MANAGER: [Guid; 2] = [Guid::new(0x0af10cec_2ecd_4b92_9581_34f6ae0637f3), Guid::new(0xa1567595_4c2f_4574_a6fa_ecef917b9a40)];
const DEVICE: [Guid; 2] = [Guid::new(0xf7c0039a_4762_488a_b4b3_760ef9a1ba9b), Guid::new(0x625e2df8_6392_4cf0_9ad1_3cfa5f17775c)];
const VALUES: [Guid; 2] = [Guid::new(0x0c15d503_d017_47ce_9016_7b3f978721cc), Guid::new(0x6848f6f2_3155_4f86_b6f5_263eeeab3143)];
const KEYS: [Guid; 2] = [Guid::new(0xde2d022d_2480_43be_97f0_d1fa2cf98f4f), Guid::new(0xdada2357_e0ad_492e_98db_dd61c53ba353)];
const VARIANTS: [Guid; 2] = [Guid::new(0x08a99e2f_6d6d_4b80_af5a_baf2bcbe4cb9), Guid::new(0x89b2e422_4f1b_4316_bcef_a44afea83eb3)];

const fn object_key(id: u32) -> Key {
    Key { set: Guid::new(0xef6b490d_5cd8_437a_affc_da8b60ee4a3c), id }
}
const PARENT_ID: Key = object_key(3);
const NAME: Key = object_key(4);
const FORMAT: Key = object_key(6);
const CONTENT_TYPE: Key = object_key(7);
const SIZE: Key = object_key(11);
const FILE_NAME: Key = object_key(12);
const MODIFIED: Key = object_key(19);
const CLIENT_NAME: Key = Key { set: Guid::new(0x204d9f0c_2292_4080_9f42_40664e70f859), id: 2 };
const DEFAULT_RESOURCE: Key = Key { set: Guid::new(0xe81e79be_34f0_41bf_b53f_f1a06ae87842), id: 0 };

const FOLDER: Guid = Guid::new(0x27e2e392_a111_48e0_ab0c_e17705a05f85);
const FUNCTIONAL_OBJECT: Guid = Guid::new(0x99ed0160_17ff_4c44_9d98_1d7a6f941921);
const GENERIC_FILE: Guid = Guid::new(0x0085e0a6_8d34_45d7_bc5c_447e59c73d48);
const UNSPECIFIED: Guid = Guid::new(0x30000000_ae6c_4804_98ba_c57b46965fe7);
const PROPERTIES_ONLY: Guid = Guid::new(0x30010000_ae6c_4804_98ba_c57b46965fe7);

#[link(name = "propsys")]
extern "system" {
    fn PropVariantToFileTime(v: *const Variant, zone: u32, out: *mut [u32; 2]) -> i32;
}

#[derive(Clone)]
pub struct Obj {
    pub name: String,
    id: String,
    pub stat: RStat,
}

struct Dev {
    pnp: String,
    /// IPortableDeviceContent.
    content: Option<Object>,
    /// Folder path → its children, as last listed.
    dirs: HashMap<String, Vec<Obj>>,
}

#[derive(Default)]
struct State {
    devs: HashMap<String, Dev>,
    /// Of type IStream, here and below.
    streams: HashMap<u64, Object>,
    /// Uploads: the stream, the folder, and the object it replaces.
    uploads: HashMap<u64, (Object, String, String, Option<String>)>,
    next: u64,
}

type Job = Box<dyn FnOnce(&mut State) + Send>;

fn sender() -> &'static Mutex<Sender<Job>> {
    static TX: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        std::thread::spawn(move || {
            let _ = com::start();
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

fn err(e: com::Error) -> io::Error {
    io::Error::other(e.to_string())
}

fn not_found() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, tr("mtp_not_found"))
}

fn create([class, id]: &[Guid; 2]) -> io::Result<Object> {
    com::create(class, id).map_err(err)
}

/// IPortableDeviceValues.
struct Values(Object);

impl Values {
    fn new() -> io::Result<Values> {
        create(&VALUES).map(Values)
    }

    fn set_text(&self, k: &Key, v: &str) -> io::Result<()> {
        // SAFETY: a call with live arguments, here and below.
        check(unsafe { com!(self.0, 7, (k => *const Key, wide(v).as_ptr() => *const u16) -> i32) }).map_err(err)
    }

    fn set_size(&self, v: u64) -> io::Result<()> {
        check(unsafe { com!(self.0, 13, (&SIZE => *const Key, v => u64) -> i32) }).map_err(err)
    }

    fn set_guid(&self, k: &Key, v: &Guid) -> io::Result<()> {
        check(unsafe { com!(self.0, 27, (k => *const Key, v => *const Guid) -> i32) }).map_err(err)
    }

    fn text(&self, k: &Key) -> Option<String> {
        out_text(|o| unsafe { com!(self.0, 8, (k => *const Key, o => *mut *mut u16) -> i32) }).ok().filter(|s| !s.is_empty())
    }

    fn size(&self) -> Option<u64> {
        let mut v = 0;
        check(unsafe { com!(self.0, 14, (&SIZE => *const Key, &mut v => *mut u64) -> i32) }).ok()?;
        Some(v)
    }

    fn guid(&self, k: &Key) -> Option<Guid> {
        let mut v = Guid::default();
        check(unsafe { com!(self.0, 28, (k => *const Key, &mut v => *mut Guid) -> i32) }).ok()?;
        Some(v)
    }

    fn value(&self, k: &Key) -> Option<Variant> {
        let mut v = Variant::default();
        check(unsafe { com!(self.0, 6, (k => *const Key, &mut v => *mut Variant) -> i32) }).ok()?;
        Some(v)
    }
}

/// The IPortableDeviceProperties of a content.
fn properties(c: &Object) -> io::Result<Object> {
    // SAFETY: a call on an object we hold.
    out(|o| unsafe { com!(c, 4, (o => *mut Raw) -> i32) }).map_err(err)
}

/// WPD is part of Windows.
pub fn available() -> bool {
    true
}

/// Mass-storage volumes are also WPD devices; they already have drive letters.
fn is_storage(pnp: &str) -> bool {
    pnp.to_ascii_lowercase().contains("wpdbusenum")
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
    let m = create(&MANAGER)?;
    // SAFETY: two-call pattern: count, then a buffer of that many strings, ours to free.
    unsafe {
        com!(m, 4, () -> i32);
        let mut n = 0u32;
        check(com!(m, 3, (null_mut() => *mut *mut u16, &mut n => *mut u32) -> i32)).map_err(err)?;
        let mut ids = vec![null_mut(); n as usize];
        if n > 0 {
            check(com!(m, 3, (ids.as_mut_ptr() => *mut *mut u16, &mut n => *mut u32) -> i32)).map_err(err)?;
        }
        let mut found = Vec::new();
        for id in ids.into_iter().take(n as usize) {
            let pnp = com::take_text(id);
            if is_storage(&pnp) {
                continue;
            }
            let key = wide(&pnp);
            let mut len = 0u32;
            com!(m, 5, (key.as_ptr() => *const u16, null_mut() => *mut u16, &mut len => *mut u32) -> i32);
            let mut buf = vec![0u16; len.max(1) as usize];
            let got = check(com!(m, 5, (key.as_ptr() => *const u16, buf.as_mut_ptr() => *mut u16, &mut len => *mut u32) -> i32));
            let friendly = match got {
                Ok(()) => String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]),
                Err(_) => String::new(),
            };
            let friendly = if friendly.trim().is_empty() { "MTP".to_string() } else { friendly };
            found.push((pnp, friendly));
        }
        Ok(found)
    }
}

fn content(st: &mut State, dev: &str) -> io::Result<Object> {
    let d = st.devs.get_mut(dev).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, tr("mtp_gone")))?;
    if let Some(c) = &d.content {
        return Ok(c.clone());
    }
    let device = create(&DEVICE)?;
    let info = Values::new()?;
    info.set_text(&CLIENT_NAME, "Sloppy Disk")?;
    // SAFETY: calls with live arguments.
    let c = unsafe {
        check(com!(device, 3, (wide(&d.pnp).as_ptr() => *const u16, info.0.raw() => Raw) -> i32)).map_err(err)?;
        out(|o| com!(device, 5, (o => *mut Raw) -> i32)).map_err(err)?
    };
    d.content = Some(c.clone());
    Ok(c)
}

/// OLE automation date → time, via the system's own conversion.
fn time_of(v: &Variant) -> Option<SystemTime> {
    let mut t = [0; 2];
    // SAFETY: reads a value we own; 0 is UTC.
    check(unsafe { PropVariantToFileTime(v, 0, &mut t) }).ok()?;
    let t = u64::from(t[1]) << 32 | u64::from(t[0]);
    // FILETIME counts 100 ns from 1601; Unix time starts 11644473600 s later.
    let secs = (t / 10_000_000).checked_sub(11_644_473_600)?;
    Some(UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_nanos((t % 10_000_000) * 100))
}

fn children(c: &Object, parent: &str) -> io::Result<Vec<Obj>> {
    let props = properties(c)?;
    let keys = create(&KEYS)?;
    // SAFETY: calls with live arguments; the strings handed over are freed.
    unsafe {
        for k in [NAME, FILE_NAME, SIZE, CONTENT_TYPE, MODIFIED] {
            check(com!(keys, 5, (&k => *const Key) -> i32)).map_err(err)?;
        }
        let e = out(|o| com!(c, 3, (0 => u32, wide(parent).as_ptr() => *const u16, null_mut() => Raw, o => *mut Raw) -> i32)).map_err(err)?;
        let mut found = Vec::new();
        loop {
            let mut ids = [null_mut(); 64];
            let mut got = 0u32;
            let hr = com!(e, 3, (ids.len() as u32 => u32, ids.as_mut_ptr() => *mut *mut u16, &mut got => *mut u32) -> i32);
            for &id in &ids[..got as usize] {
                let id = com::take_text(id);
                let Ok(v) = out(|o| com!(props, 5, (wide(&id).as_ptr() => *const u16, keys.raw() => Raw, o => *mut Raw) -> i32)).map(Values) else { continue };
                let Some(name) = v.text(&FILE_NAME).or_else(|| v.text(&NAME)) else { continue };
                let is_dir = matches!(v.guid(&CONTENT_TYPE), Some(FOLDER | FUNCTIONAL_OBJECT));
                let size = if is_dir { 0 } else { v.size().unwrap_or(0) };
                let modified = v.value(&MODIFIED).and_then(|v| time_of(&v));
                found.push(Obj { name: clean(&name), id, stat: RStat { is_dir, size, modified } });
            }
            if hr != 0 || got == 0 {
                check(hr).map_err(err)?;
                break;
            }
        }
        Ok(found)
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
        return Ok("DEVICE".into());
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

pub fn open(dev: &str, path: &str) -> io::Result<Box<dyn io::Read + Send>> {
    let (dev, path) = (dev.to_string(), path.to_string());
    call(move |st| {
        let id = id_of(st, &dev, &path)?;
        let c = content(st, &dev)?;
        const READ: u32 = 0;
        let mut optimal = 0u32;
        // SAFETY: calls with live arguments.
        let stream = unsafe {
            let r = out(|o| com!(c, 5, (o => *mut Raw) -> i32)).map_err(err)?;
            out(|o| com!(r, 5, (wide(&id).as_ptr() => *const u16, &DEFAULT_RESOURCE => *const Key, READ => u32, &mut optimal => *mut u32, o => *mut Raw) -> i32)).map_err(err)?
        };
        st.next += 1;
        st.streams.insert(st.next, stream);
        Ok(st.next)
    })
    .map(|h| Box::new(Reader { h }) as _)
}

fn read(h: u64, max: usize) -> io::Result<Vec<u8>> {
    call(move |st| {
        let s = st.streams.get(&h).ok_or_else(not_found)?;
        let mut buf = vec![0u8; max];
        let mut got = 0u32;
        // SAFETY: the buffer outlives the call and holds `max` bytes.
        check(unsafe { com!(s, 3, (buf.as_mut_ptr() => *mut u8, max as u32 => u32, &mut got => *mut u32) -> i32) }).map_err(err)?;
        buf.truncate(got as usize);
        Ok(buf)
    })
}

fn close(h: u64) {
    call(move |st| {
        st.streams.remove(&h);
    })
}

struct Reader {
    h: u64,
}

impl io::Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let got = read(self.h, buf.len().min(1 << 20))?;
        buf[..got.len()].copy_from_slice(&got);
        Ok(got.len())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        close(self.h);
    }
}

struct Writer {
    h: u64,
    done: bool,
}

impl io::Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        write(self.h, buf.to_vec())?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl RemoteWriter for Writer {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.done = true;
        finish(self.h, true)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.done {
            let _ = finish(self.h, false);
        }
    }
}

fn values(parent: &str, name: &str) -> io::Result<Values> {
    let v = Values::new()?;
    v.set_text(&PARENT_ID, parent)?;
    v.set_text(&NAME, name)?;
    v.set_text(&FILE_NAME, name)?;
    Ok(v)
}

pub fn create_file(dev: &str, path: &str, size: u64) -> io::Result<Box<dyn RemoteWriter>> {
    let (dev, path) = (dev.to_string(), path.to_string());
    call(move |st| {
        let (dir, name) = split(&path);
        let (dir, name) = (dir.to_string(), name.to_string());
        let parent = id_of(st, &dev, &dir)?;
        let old = find(st, &dev, &path, true)?.map(|o| o.id);
        let c = content(st, &dev)?;
        let v = values(&parent, &name)?;
        v.set_size(size)?;
        v.set_guid(&CONTENT_TYPE, &GENERIC_FILE)?;
        v.set_guid(&FORMAT, &UNSPECIFIED)?;
        let mut optimal = 0u32;
        let mut cookie = null_mut();
        // SAFETY: a call with live arguments; the cookie is ours to free.
        let stream = unsafe {
            let s = out(|o| com!(c, 7, (v.0.raw() => Raw, o => *mut Raw, &mut optimal => *mut u32, &mut cookie => *mut *mut u16) -> i32));
            com::take_text(cookie);
            s.map_err(err)?
        };
        st.next += 1;
        st.uploads.insert(st.next, (stream, dev, dir, old));
        Ok(st.next)
    })
    .map(|h| Box::new(Writer { h, done: false }) as _)
}

fn write(h: u64, data: Vec<u8>) -> io::Result<()> {
    call(move |st| {
        let s = &st.uploads.get(&h).ok_or_else(not_found)?.0;
        let mut at = 0;
        while at < data.len() {
            let mut put = 0u32;
            // SAFETY: the slice is live for the call.
            check(unsafe { com!(s, 4, (data[at..].as_ptr() => *const u8, (data.len() - at) as u32 => u32, &mut put => *mut u32) -> i32) }).map_err(err)?;
            if put == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            at += put as usize;
        }
        Ok(())
    })
}

/// Commits an upload (`keep`) or drops it; a committed file replaces its namesake.
fn finish(h: u64, keep: bool) -> io::Result<()> {
    call(move |st| {
        let (s, dev, dir, old) = st.uploads.remove(&h).ok_or_else(not_found)?;
        if !keep {
            // SAFETY: Revert on a live stream.
            unsafe { com!(s, 9, () -> i32) };
            return Ok(());
        }
        // SAFETY: Commit, as above.
        check(unsafe { com!(s, 8, (0 => u32) -> i32) }).map_err(err)?;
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
        v.set_guid(&CONTENT_TYPE, &FOLDER)?;
        v.set_guid(&FORMAT, &PROPERTIES_ONLY)?;
        // SAFETY: a call with live arguments.
        out_text(|o| unsafe { com!(c, 6, (v.0.raw() => Raw, o => *mut *mut u16) -> i32) }).map_err(err)?;
        forget(st, &dev, &dir);
        Ok(())
    })
}

fn delete(st: &mut State, dev: &str, id: &str) -> io::Result<()> {
    let c = content(st, dev)?;
    const RECURSIVE: u32 = 1;
    let ids = create(&VARIANTS)?;
    // SAFETY: calls with live arguments; the collection copies what is added.
    unsafe {
        Variant::with_text(id, |v| check(com!(ids, 5, (v => *const Variant) -> i32))).map_err(err)?;
        check(com!(c, 8, (RECURSIVE => u32, ids.raw() => Raw, null_mut() => *mut Raw) -> i32)).map_err(err)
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
        let v = Values::new()?;
        v.set_text(&FILE_NAME, name)?;
        v.set_text(&NAME, name)?;
        let props = properties(&c)?;
        // The results by property, which nobody asks for, are still handed over.
        // SAFETY: a call with live arguments.
        out(|o| unsafe { com!(props, 6, (wide(&id).as_ptr() => *const u16, v.0.raw() => Raw, o => *mut Raw) -> i32) }).map_err(err)?;
        forget(st, &dev, &dir);
        forget(st, &dev, &from);
        Ok(())
    })
}

/// Device arrival and removal (WPD interface class) → `on_change`, on a system thread.
pub fn watch(on_change: fn()) {
    use std::ffi::c_void;
    type Changed = unsafe extern "system" fn(*mut c_void, *const c_void, u32, *const c_void, u32) -> u32;
    /// CM_NOTIFY_FILTER for a class of interfaces, 0; the longest kind of filter has 400 bytes.
    #[repr(C)]
    struct Filter {
        size: u32,
        flags: u32,
        kind: u32,
        reserved: u32,
        /// With the place of a handle, which lies on 8 bytes.
        align: [usize; 0],
        class: Guid,
        rest: [u8; 384],
    }
    #[link(name = "cfgmgr32")]
    extern "system" {
        fn CM_Register_Notification(filter: *const Filter, context: *const c_void, f: Changed, out: *mut *mut c_void) -> u32;
    }
    static CB: OnceLock<fn()> = OnceLock::new();
    if CB.set(on_change).is_err() {
        return;
    }
    unsafe extern "system" fn cb(_: *mut c_void, _: *const c_void, _: u32, _: *const c_void, _: u32) -> u32 {
        if let Some(f) = CB.get() {
            f();
        }
        0
    }
    let class = Guid::new(0x6ac27878_a6fa_4155_ba85_f98f491d4f33);
    let filter = Filter { size: size_of::<Filter>() as u32, flags: 0, kind: 0, reserved: 0, align: [], class, rest: [0; 384] };
    let mut h = null_mut();
    // SAFETY: the filter is read during the call; the callback is a plain function.
    // The registration lives as long as the process.
    unsafe { CM_Register_Notification(&filter, null(), cb, &mut h) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names() {
        assert!(is_storage(r"\\?\SWD#WPDBUSENUM#_??_USBSTOR#DISK&VEN_SANDISK#{53f56307-b6bf-11d0-94f2-00a0c91efb8b}"));
        assert!(!is_storage(r"\\?\usb#vid_18d1&pid_4ee1#abc#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"));
    }

    /// What a device is asked and told with, without one.
    #[test]
    fn values_come_back() {
        call(|_| {
            let v = values("o1", "é.txt").unwrap();
            v.set_size(5 << 32).unwrap();
            v.set_guid(&CONTENT_TYPE, &FOLDER).unwrap();
            assert_eq!([&PARENT_ID, &NAME, &FILE_NAME].map(|k| v.text(k).unwrap()), ["o1", "é.txt", "é.txt"]);
            assert_eq!((v.size(), v.guid(&CONTENT_TYPE), v.text(&CLIENT_NAME)), (Some(5 << 32), Some(FOLDER), None));
            assert!(v.value(&NAME).is_some_and(|v| !v.is_empty()) && v.value(&MODIFIED).is_none());

            let ids = create(&VARIANTS).unwrap();
            let (mut n, mut got) = (0u32, Variant::default());
            // SAFETY: Add, GetCount and GetAt of the collection.
            unsafe {
                assert_eq!(Variant::with_text("o7", |v| com!(ids, 5, (v => *const Variant) -> i32)), 0);
                assert_eq!(com!(ids, 3, (&mut n => *mut u32) -> i32), 0);
                assert_eq!(com!(ids, 4, (0 => u32, &mut got => *mut Variant) -> i32), 0);
            }
            assert!(n == 1 && !got.is_empty());
            let keys = create(&KEYS).unwrap();
            // SAFETY: Add and GetCount of the keys.
            unsafe {
                assert_eq!(com!(keys, 5, (&SIZE => *const Key) -> i32), 0);
                assert_eq!(com!(keys, 3, (&mut n => *mut u32) -> i32), 0);
            }
            assert_eq!(n, 1);
        });
    }

    #[test]
    fn dates_of_devices() {
        // VT_DATE: days since 1899-12-30.
        let v = [7u64, 45_000.5f64.to_bits(), 0];
        // SAFETY: a value of the same size that holds nothing to free.
        let t = time_of(unsafe { &*v.as_ptr().cast::<Variant>() }).unwrap();
        assert_eq!(t.duration_since(UNIX_EPOCH).unwrap().as_secs(), (45_000 - 25_569) * 86_400 + 43_200);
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
