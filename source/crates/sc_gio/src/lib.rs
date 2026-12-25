//! GVfs by URI ("smb://nas/media", "mtp://..."), over the system's GIO library.
//! Every call blocks, so none belongs on the UI thread. Empty on Windows.
#![cfg(not(windows))]

mod sys;

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use sys::{gio, Gio, Obj};

/// GIO is there and GVfs answers for `scheme` ("smb", "mtp").
pub fn supports(scheme: &str) -> bool {
    let Ok(g) = gio() else { return false };
    // SAFETY: the default VFS is a static object; the array of static strings ends with null.
    unsafe {
        let mut p = (g.vfs_schemes)((g.vfs_default)());
        while !p.is_null() && !(*p).is_null() {
            if CStr::from_ptr(*p).to_bytes() == scheme.as_bytes() {
                return true;
            }
            p = p.add(1);
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Part of the URI; `label` is for people.
    pub name: String,
    pub label: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Where a shortcut leads: a computer or a share in a network listing.
    pub target: Option<String>,
}

const ATTRS: &CStr = c"standard::name,standard::display-name,standard::type,standard::size,standard::target-uri,time::modified";

fn cstr(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::ErrorKind::InvalidInput.into())
}

/// SAFETY: `p` is null or a NUL-terminated string.
unsafe fn text(p: *const c_char) -> Option<String> {
    (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
}

/// The same for a string the caller has to free.
unsafe fn owned(g: &Gio, p: *mut c_char) -> Option<String> {
    let s = text(p);
    (g.free)(p.cast());
    s
}

fn file(g: &'static Gio, uri: &str) -> io::Result<Obj> {
    let u = cstr(uri)?;
    // SAFETY: never null; an unknown scheme gives a file whose calls fail.
    Ok(Obj(g, unsafe { (g.file_new_for_uri)(u.as_ptr()) }))
}

/// `name` below `uri`, escaped as the scheme wants it.
pub fn child(uri: &str, name: &str) -> io::Result<String> {
    let g = gio()?;
    let (f, n) = (file(g, uri)?, cstr(name)?);
    // SAFETY: live arguments; both results are ours.
    unsafe {
        let c = Obj(g, (g.file_child)(f.1, n.as_ptr()));
        owned(g, (g.file_uri)(c.1)).ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }
}

/// SAFETY: `i` is a live GFileInfo queried with ATTRS.
unsafe fn item(g: &Gio, i: *mut c_void) -> Item {
    let kind = (g.info_type)(i);
    let t = (g.info_u64)(i, c"time::modified".as_ptr());
    let name = text((g.info_name)(i)).unwrap_or_default();
    Item {
        label: text((g.info_display)(i)).unwrap_or_else(|| name.clone()),
        name,
        is_dir: kind == sys::TYPE_DIRECTORY || kind == sys::TYPE_MOUNTABLE,
        size: (g.info_u64)(i, c"standard::size".as_ptr()),
        modified: (t > 0).then(|| UNIX_EPOCH + Duration::from_secs(t)),
        target: text((g.info_string)(i, c"standard::target-uri".as_ptr())),
    }
}

pub fn list(uri: &str) -> io::Result<Vec<Item>> {
    let g = gio()?;
    let f = file(g, uri)?;
    let mut e = null_mut();
    // SAFETY: live arguments; the enumerator and each info are ours.
    unsafe {
        let en = (g.enumerate)(f.1, ATTRS.as_ptr(), 0, null_mut(), &mut e);
        g.check(e)?;
        let en = Obj(g, en);
        let mut v = Vec::new();
        loop {
            let i = (g.next_file)(en.1, null_mut(), &mut e);
            g.check(e)?;
            if i.is_null() {
                return Ok(v);
            }
            let i = Obj(g, i);
            v.push(item(g, i.1));
        }
    }
}

/// None: there is no such file.
pub fn stat(uri: &str) -> io::Result<Option<Item>> {
    let g = gio()?;
    let f = file(g, uri)?;
    let mut e = null_mut();
    // SAFETY: live arguments; the info is ours.
    unsafe {
        let i = (g.query_info)(f.1, ATTRS.as_ptr(), 0, null_mut(), &mut e);
        match g.check(e) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            r => r?,
        }
        let i = Obj(g, i);
        Ok(Some(item(g, i.1)))
    }
}

/// The folder other programs see it under; None without gvfs-fuse, or not mounted.
pub fn path(uri: &str) -> Option<PathBuf> {
    let g = gio().ok()?;
    let f = file(g, uri).ok()?;
    // SAFETY: live argument; the string is ours.
    unsafe { owned(g, (g.file_path)(f.1)) }.map(PathBuf::from)
}

#[derive(Clone, Default)]
pub struct Login {
    /// "DOMAIN\user" names the domain, too.
    pub user: String,
    pub password: String,
    /// Kept in the desktop's keyring.
    pub remember: bool,
}

struct Mounting<'a> {
    g: &'static Gio,
    login: Option<&'a Login>,
    /// The login was given once; asked again means it was refused.
    used: bool,
    asked: bool,
    done: Option<io::Result<()>>,
}

/// Mounts what `uri` is on. Without a login: as a guest, or with what the keyring has.
/// PermissionDenied: a user and a password are needed, or were wrong.
pub fn mount(uri: &str, login: Option<&Login>) -> io::Result<()> {
    let g = gio()?;
    let f = file(g, uri)?;
    let mut m = Mounting { g, login, used: false, asked: false, done: None };
    let data: *mut c_void = (&mut m as *mut Mounting).cast();
    // SAFETY: the callbacks run inside `iteration` below, on this thread, while `m` lives;
    // the operation is over before its context goes.
    unsafe {
        let ctx = (g.context_new)();
        (g.context_push)(ctx);
        {
            let op = Obj(g, (g.mount_op_new)());
            (g.connect)(op.1, c"ask-password".as_ptr(), ask as *const c_void, data, null(), 0);
            (g.mount)(f.1, 0, op.1, null_mut(), Some(mounted), data);
            while (*data.cast::<Mounting>()).done.is_none() {
                (g.context_iteration)(ctx, 1);
            }
        }
        (g.context_pop)(ctx);
        (g.context_unref)(ctx);
    }
    match m.done.take() {
        Some(Err(e)) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Some(Err(_)) if m.asked => Err(io::ErrorKind::PermissionDenied.into()),
        Some(r) => r,
        None => Ok(()),
    }
}

unsafe extern "C" fn mounted(f: *mut c_void, res: *mut c_void, data: *mut c_void) {
    let m = &mut *data.cast::<Mounting>();
    let mut e = null_mut();
    (m.g.mount_finish)(f, res, &mut e);
    m.done = Some(m.g.check(e));
}

unsafe extern "C" fn ask(op: *mut c_void, _message: *const c_char, _user: *const c_char, _domain: *const c_char, flags: c_int, data: *mut c_void) {
    let m = &mut *data.cast::<Mounting>();
    let g = m.g;
    let first = !std::mem::replace(&mut m.used, true);
    let set = |f: unsafe extern "C" fn(*mut c_void, *const c_char), s: &str| {
        if let Ok(s) = cstr(s) {
            f(op, s.as_ptr());
        }
    };
    let answer = match m.login {
        Some(l) if first => {
            let (domain, user) = l.user.split_once('\\').unwrap_or(("", &l.user));
            set(g.op_user, user);
            if !domain.is_empty() {
                set(g.op_domain, domain);
            }
            set(g.op_password, &l.password);
            (g.op_save)(op, if l.remember { sys::SAVE_PERMANENTLY } else { sys::SAVE_FOR_SESSION });
            sys::HANDLED
        }
        None if first && flags & sys::ANONYMOUS_SUPPORTED != 0 => {
            (g.op_anonymous)(op, 1);
            sys::HANDLED
        }
        _ => {
            m.asked = true;
            sys::ABORTED
        }
    };
    (g.op_reply)(op, answer);
}

/// (name, root URI) of the attached devices with one of these schemes, mounted or not.
pub fn devices(schemes: &[&str]) -> Vec<(String, String)> {
    let Some(m) = monitor() else { return Vec::new() };
    let g = m.0;
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |name: Option<String>, uri: Option<String>| {
        if let (Some(n), Some(u)) = (name, uri) {
            if schemes.iter().any(|s| u.strip_prefix(s).is_some_and(|r| r.starts_with("://"))) && !out.iter().any(|x| x.1 == u) {
                out.push((n, u));
            }
        }
    };
    // SAFETY: lists of new references; `root` is a new reference or null.
    unsafe {
        for (list, name, root) in [(g.monitor_volumes, g.volume_name, g.volume_root), (g.monitor_mounts, g.mount_name, g.mount_root)] {
            let head = list(m.1);
            let mut l = head;
            while !l.is_null() {
                let o = Obj(g, (*l).data);
                let r = root(o.1);
                if !r.is_null() {
                    let r = Obj(g, r);
                    add(owned(g, name(o.1)), owned(g, (g.file_uri)(r.1)));
                }
                l = (*l).next;
            }
            (g.list_free)(head);
        }
    }
    out
}

struct Monitor(&'static Gio, *mut c_void);
// SAFETY: a process-wide object; GIO locks its lists.
unsafe impl Send for Monitor {}
unsafe impl Sync for Monitor {}

/// The volume monitor lives on a thread of its own, which runs GLib's default context:
/// its news arrives there, and the thread sleeps in between.
fn monitor() -> Option<&'static Monitor> {
    static M: OnceLock<Option<Monitor>> = OnceLock::new();
    M.get_or_init(|| {
        let g = gio().ok()?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: the monitor is never released.
            unsafe {
                let _ = tx.send(Monitor(g, (g.monitor_get)()));
                loop {
                    (g.context_iteration)(null_mut(), 1);
                }
            }
        });
        rx.recv().ok()
    })
    .as_ref()
}

/// Calls `changed` when a device or a mount comes or goes.
pub fn watch(changed: fn()) {
    unsafe extern "C" fn cb(_: *mut c_void, _: *mut c_void, f: *mut c_void) {
        std::mem::transmute::<*mut c_void, fn()>(f)();
    }
    let Some(m) = monitor() else { return };
    for s in [c"volume-added", c"volume-removed", c"volume-changed", c"mount-added", c"mount-removed"] {
        // SAFETY: the handler's signature is that of these signals.
        unsafe { (m.0.connect)(m.1, s.as_ptr(), cb as *const c_void, changed as *mut c_void, null(), 0) };
    }
}

/// A whole file; one of the two may be on a device that has no streams.
pub fn copy(from: &str, to: &str) -> io::Result<()> {
    let g = gio()?;
    let (a, b) = (file(g, from)?, file(g, to)?);
    let mut e = null_mut();
    // SAFETY: live arguments, no progress callback.
    unsafe {
        (g.copy)(a.1, b.1, sys::OVERWRITE, null_mut(), null(), null_mut(), &mut e);
        g.check(e)
    }
}

/// The URI of a local file.
pub fn local(path: &std::path::Path) -> io::Result<String> {
    use std::os::unix::ffi::OsStrExt;
    let g = gio()?;
    let p = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: live argument; both results are ours.
    unsafe {
        let f = Obj(g, (g.file_new_for_path)(p.as_ptr()));
        owned(g, (g.file_uri)(f.1)).ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }
}

fn simple(uri: &str, f: impl FnOnce(&Gio, *mut c_void, *mut *mut sys::GError)) -> io::Result<()> {
    let g = gio()?;
    let o = file(g, uri)?;
    let mut e = null_mut();
    f(g, o.1, &mut e);
    // SAFETY: null, or the error GIO made for us.
    unsafe { g.check(e) }
}

pub fn mkdir(uri: &str) -> io::Result<()> {
    // SAFETY (here and below): live arguments.
    simple(uri, |g, f, e| unsafe {
        (g.make_directory)(f, null_mut(), e);
    })
}

/// A file or an empty folder.
pub fn remove(uri: &str) -> io::Result<()> {
    simple(uri, |g, f, e| unsafe {
        (g.delete)(f, null_mut(), e);
    })
}

/// A new name in the same folder.
pub fn rename(uri: &str, name: &str) -> io::Result<()> {
    let n = cstr(name)?;
    simple(uri, |g, f, e| unsafe {
        let new = (g.set_display_name)(f, n.as_ptr(), null_mut(), e);
        if !new.is_null() {
            (g.unref)(new);
        }
    })
}

pub struct Reader(Obj);

pub fn open(uri: &str) -> io::Result<Reader> {
    let g = gio()?;
    let f = file(g, uri)?;
    let mut e = null_mut();
    // SAFETY: live arguments; the stream is ours.
    unsafe {
        let s = (g.read)(f.1, null_mut(), &mut e);
        g.check(e)?;
        Ok(Reader(Obj(g, s)))
    }
}

impl io::Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut e = null_mut();
        // SAFETY: writes at most `buf.len()` bytes.
        unsafe {
            let n = (self.0 .0.stream_read)(self.0 .1, buf.as_mut_ptr().cast(), buf.len(), null_mut(), &mut e);
            self.0 .0.check(e)?;
            Ok(n.max(0) as usize)
        }
    }
}

/// `finish` completes the file; dropped without it, the file may be there in part.
pub struct Writer(Obj);

/// Replaces a file of the same name.
pub fn create(uri: &str) -> io::Result<Writer> {
    let g = gio()?;
    let f = file(g, uri)?;
    let mut e = null_mut();
    // SAFETY: live arguments; the stream is ours.
    unsafe {
        let s = (g.replace)(f.1, null(), 0, 0, null_mut(), &mut e);
        g.check(e)?;
        Ok(Writer(Obj(g, s)))
    }
}

impl io::Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (mut e, mut n) = (null_mut(), 0usize);
        // SAFETY: reads at most `buf.len()` bytes.
        unsafe {
            (self.0 .0.write_all)(self.0 .1, buf.as_ptr().cast(), buf.len(), &mut n, null_mut(), &mut e);
            self.0 .0.check(e)?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Writer {
    pub fn finish(self) -> io::Result<()> {
        let mut e = null_mut();
        // SAFETY: the stream is live; closing reports what was still unwritten.
        unsafe {
            (self.0 .0.close)(self.0 .1, null_mut(), &mut e);
            self.0 .0.check(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Everything on a local folder: the same calls GVfs serves. Passes without GIO, too.
    #[test]
    fn files_by_uri() {
        if gio().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("sc_gio_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = local(&dir).unwrap();
        let sub = child(&root, "a b#1").unwrap();
        assert!(sub.ends_with("/a%20b%231"), "{sub}");
        mkdir(&sub).unwrap();
        assert_eq!(mkdir(&sub).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let f = child(&sub, "x.txt").unwrap();
        assert_eq!(stat(&f).unwrap(), None);
        assert_eq!(open(&f).err().unwrap().kind(), io::ErrorKind::NotFound);
        let mut w = create(&f).unwrap();
        w.write_all(b"hello").unwrap();
        w.finish().unwrap();
        let v = list(&sub).unwrap();
        assert_eq!((v.len(), v[0].name.as_str(), v[0].size, v[0].is_dir), (1, "x.txt", 5, false));
        assert!(v[0].modified.is_some_and(|t| t.elapsed().unwrap_or_default().as_secs() < 60));
        let mut s = String::new();
        open(&f).unwrap().read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello");
        let twin = child(&root, "twin").unwrap();
        copy(&f, &twin).unwrap();
        assert_eq!(std::fs::read(dir.join("twin")).unwrap(), b"hello");
        remove(&twin).unwrap();
        rename(&f, "y.txt").unwrap();
        assert_eq!(path(&child(&sub, "y.txt").unwrap()), Some(dir.join("a b#1/y.txt")));
        assert!(remove(&sub).is_err(), "not empty");
        remove(&child(&sub, "y.txt").unwrap()).unwrap();
        remove(&sub).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn schemes_and_devices() {
        if gio().is_err() {
            return;
        }
        assert!(supports("file"));
        assert!(!supports("nonsense"));
        assert!(devices(&["nonsense"]).is_empty());
        assert!(mount("nonsense://x/", None).is_err());
    }
}
