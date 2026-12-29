//! The Linux side: computers and shares through GVfs. `net:<host>` is a computer; a share
//! opens as the folder gvfs-fuse shows it under, mounted when somebody goes there.

use crate::ROOT;
use guirust::ui::{TextEdit, Ui};
use sc_api::{look, tr, trf, Outcome, Pane, VEntry};
use sc_gio::Login;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What is known of a virtual folder. It is read once per visit: a re-listing takes it
/// from here, so a failure does not start the next try.
#[derive(Default)]
struct Folder {
    entries: Vec<VEntry>,
    error: Option<String>,
    running: bool,
    stale: bool,
}

#[derive(Default)]
struct State {
    folders: HashMap<PathBuf, Folder>,
    news: Option<News>,
}

/// For the app to pick up.
enum News {
    Login { path: PathBuf, place: Place, why: String, user: String },
    Message(&'static str),
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(Default::default);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a virtual folder stands for.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    Root,
    Host(String),
    Share(String, String),
}

impl Place {
    fn of(path: &Path) -> Option<Place> {
        let s = path.to_str()?;
        if s == ROOT {
            return Some(Place::Root);
        }
        if let Some(h) = s.strip_prefix(ROOT).or_else(|| s.strip_prefix("smb://")) {
            let h = h.trim_end_matches('/');
            return (!h.is_empty() && !h.contains('/')).then(|| Place::Host(h.to_string()));
        }
        share_of(path)
    }

    fn uri(&self) -> String {
        match self {
            Place::Root => "network:///".into(),
            Place::Host(h) => format!("smb://{h}/"),
            Place::Share(h, s) => format!("smb://{h}/{}/", escape(s)),
        }
    }

    fn label(&self) -> String {
        match self {
            Place::Root => String::new(),
            Place::Host(h) => h.clone(),
            Place::Share(h, s) => format!("{h}/{s}"),
        }
    }
}

/// $XDG_RUNTIME_DIR/gvfs: where gvfs-fuse shows the mounts.
fn fuse_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("gvfs")
}

/// GVfs writes a mount's folder "smb-share:server=nas,share=my%20files", in lower case.
fn share_dir(host: &str, share: &str) -> PathBuf {
    fuse_dir().join(format!("smb-share:server={},share={}", host.to_lowercase(), escape(&share.to_lowercase())))
}

/// The share whose own folder `path` is.
fn share_of(path: &Path) -> Option<Place> {
    if path.parent()? != fuse_dir() {
        return None;
    }
    let (server, share) = path.file_name()?.to_str()?.strip_prefix("smb-share:server=")?.split_once(",share=")?;
    let share = share.split(',').next()?;
    Some(Place::Share(server.to_string(), unescape(share)))
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        // What GVfs leaves as it is.
        if c.is_ascii_alphanumeric() || !c.is_ascii() || "-._~$&'()*+".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02x}", c as u32));
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let code = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn list(path: &Path) -> Option<io::Result<Vec<VEntry>>> {
    let place = Place::of(path)?;
    let mut st = state();
    let f = st.folders.entry(path.to_path_buf()).or_insert_with(|| Folder { stale: true, ..Default::default() });
    if f.stale && !f.running {
        (f.stale, f.running, f.error) = (false, true, None);
        start(path.to_path_buf(), place, None);
    }
    Some(match &f.error {
        Some(e) => Err(io::Error::other(e.clone())),
        None => Ok(f.entries.clone()),
    })
}

/// The user goes there: what is known is looked up again.
pub fn enter(path: &Path) {
    if Place::of(path).is_some() {
        if let Some(f) = state().folders.get_mut(path) {
            f.stale = true;
        }
    }
}

pub fn parent(path: &Path) -> Option<PathBuf> {
    match Place::of(path)? {
        Place::Root => None,
        Place::Host(_) => Some(ROOT.into()),
        Place::Share(h, _) => Some(format!("{ROOT}{h}").into()),
    }
}

pub fn take_outcome() -> Option<Outcome> {
    let news = state().news.take()?;
    Some(match news {
        News::Login { path, place, why, user } => Outcome::Window(Box::new(Ask { path, place, why, login: Login { user, ..Default::default() }, done: false, out: None })),
        News::Message(m) => Outcome::Message(m.into()),
    })
}

fn start(path: PathBuf, place: Place, login: Option<Login>) {
    std::thread::spawn(move || {
        let r = read(&place, login.as_ref());
        let mut st = state();
        let f = st.folders.entry(path.clone()).or_default();
        f.running = false;
        match r {
            Ok(v) => (f.entries, f.error) = (v, None),
            Err(e) => {
                let refused = e.kind() == io::ErrorKind::PermissionDenied && place != Place::Root;
                let why = if refused { tr("net_refused").to_string() } else { e.to_string() };
                f.error = Some(why.clone());
                if refused {
                    let why = if login.is_some() { why } else { String::new() };
                    st.news = Some(News::Login { path, place, why, user: login.map(|l| l.user).unwrap_or_default() });
                }
            }
        }
        drop(st);
        (sc_api::host().notify)();
    });
}

fn read(place: &Place, login: Option<&Login>) -> io::Result<Vec<VEntry>> {
    let gvfs = sc_gio::supports("smb");
    if *place == Place::Root {
        let mut v = kernel_mounts(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default());
        if !gvfs {
            state().news = Some(News::Message(tr("net_no_gvfs")));
            return Ok(v);
        }
        v.extend(mounted());
        v.extend(computers()?.into_iter().map(|h| VEntry::folder(h.clone(), format!("{ROOT}{h}").into(), "<HOST>")));
        return Ok(v);
    }
    if !gvfs {
        return Err(io::Error::other(tr("net_no_gvfs")));
    }
    let uri = place.uri();
    sc_gio::mount(&uri, login)?;
    let Place::Host(h) = place else {
        // Shown from here on by the file system itself.
        return if appears(&uri) { Ok(Vec::new()) } else { Err(io::Error::other(tr("net_no_fuse"))) };
    };
    // The administrative ones end with "$".
    let mut v: Vec<String> = sc_gio::list(&uri)?.into_iter().map(|i| i.label).filter(|n| !n.ends_with('$')).collect();
    v.sort_by_key(|n| n.to_lowercase());
    Ok(v.into_iter().map(|n| VEntry::folder(n.clone(), share_dir(h, &n), "<SHARE>")).collect())
}

/// The folder of a new mount is there: gvfs-fuse hears of it a little later.
fn appears(uri: &str) -> bool {
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        if sc_gio::path(uri).is_some_and(|p| p.is_dir()) {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Shares and servers the desktop has mounted.
fn mounted() -> Vec<VEntry> {
    sc_gio::devices(&["smb", "sftp", "ftp", "ftps", "dav", "davs", "nfs", "afp"])
        .into_iter()
        .filter_map(|(name, uri)| Some(VEntry::folder(name, sc_gio::path(&uri).filter(|p| p.is_dir())?, "<LINK>")))
        .collect()
}

/// Network file systems the kernel or a FUSE program has mounted: "source" at its folder.
fn kernel_mounts(mountinfo: &str) -> Vec<VEntry> {
    const FS: [&str; 7] = ["cifs", "smb3", "nfs", "nfs4", "fuse.sshfs", "davfs", "fuse.rclone"];
    let line = |l: &str| {
        let (a, b) = l.split_once(" - ")?;
        let mut b = b.split(' ');
        let (fs, source) = (b.next()?, b.next()?);
        // Spaces are written as "\040".
        FS.contains(&fs).then(|| Some(VEntry::folder(source.replace("\\040", " "), a.split(' ').nth(4)?.replace("\\040", " ").into(), "<LINK>")))?
    };
    mountinfo.lines().filter_map(line).collect()
}

/// Computers that offer SMB, as the desktop's own network folder finds them.
fn computers() -> io::Result<Vec<String>> {
    let mut v: Vec<String> = Vec::new();
    for i in sc_gio::list("network:///")? {
        let Some(mut target) = i.target else { continue };
        if target.starts_with("dns-sd://") {
            // An announced service: its own shortcut has the address.
            target = sc_gio::stat(&target).ok().flatten().and_then(|i| i.target).unwrap_or_default();
        }
        let host = target.strip_prefix("smb://").unwrap_or_default().trim_end_matches('/').to_string();
        if !host.is_empty() && !host.contains('/') && !v.iter().any(|x| x.eq_ignore_ascii_case(&host)) {
            v.push(host);
        }
    }
    v.sort_by_key(|h| h.to_lowercase());
    Ok(v)
}

/// Asks for the user and password of a computer or a share.
struct Ask {
    path: PathBuf,
    place: Place,
    why: String,
    login: Login,
    done: bool,
    out: Option<Outcome>,
}

impl Pane for Ask {
    fn title(&self) -> String {
        trf("net_login_title", &[&self.place.label()])
    }
    fn closed(&self) -> bool {
        self.done
    }
    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
    fn ui(&mut self, ui: &mut Ui) {
        let enter = look::body(ui, |ui| {
        if !self.why.is_empty() {
            ui.label_wrapped(&self.why);
            ui.add_space(4.0);
        }
        look::field(ui, tr("net_user"), |ui| {
            let w = ui.available_width();
            TextEdit::new(&mut self.login.user).width(w).show(ui);
        });
        let enter = look::field(ui, tr("net_password"), |ui| {
            let w = ui.available_width();
            let r = TextEdit::new(&mut self.login.password).password(true).width(w).show(ui);
            r.lost_focus && ui.input().key_pressed(&guirust::keyboard::Key::Named(guirust::keyboard::NamedKey::Enter))
        });
        ui.checkbox(&mut self.login.remember, tr("net_remember"));
        enter
        });
        look::footer(ui, |ui| {
            let ready = !self.login.user.trim().is_empty();
            if look::main_button(ui, tr("net_connect"), ready).clicked || (enter && ready) {
                self.accept();
            }
            if ui.button(tr("cancel")).clicked {
                // Back out of the folder that cannot be listed.
                self.out = parent(&self.path).map(Outcome::Navigate);
                self.done = true;
            }
        });
    }
}

impl Ask {
    fn accept(&mut self) {
        self.login.user = self.login.user.trim().to_string();
        let mut st = state();
        let f = st.folders.entry(self.path.clone()).or_default();
        if !f.running {
            (f.running, f.error) = (true, None);
            start(self.path.clone(), self.place.clone(), Some(std::mem::take(&mut self.login)));
        }
        self.done = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places() {
        assert_eq!(Place::of(Path::new("net:")), Some(Place::Root));
        assert_eq!(Place::of(Path::new("net:nas")), Some(Place::Host("nas".into())));
        assert_eq!(Place::of(Path::new("smb://nas/")), Some(Place::Host("nas".into())));
        assert_eq!(Place::of(Path::new("/home/me")), None);
        let dir = share_dir("NAS", "My Files, árvíz");
        assert!(dir.ends_with("smb-share:server=nas,share=my%20files%2c%20árvíz"), "{dir:?}");
        assert_eq!(Place::of(&dir), Some(Place::Share("nas".into(), "my files, árvíz".into())));
        assert_eq!(Place::of(&dir.join("sub")), None);
        assert_eq!(parent(&dir), Some("net:nas".into()));
        assert_eq!(parent(Path::new("net:nas")), Some("net:".into()));
        assert_eq!(parent(Path::new("net:")), None);
    }

    #[test]
    fn mounts_of_the_kernel() {
        let v = kernel_mounts("29 1 8:32 / / rw - ext4 /dev/sdc rw\n77 29 0:50 / /mnt/my\\040nas rw - cifs //nas/media rw\n");
        assert_eq!(v.iter().map(|e| (e.name.as_str(), e.path.to_str().unwrap())).collect::<Vec<_>>(), [("//nas/media", "/mnt/my nas")]);
    }

    struct T(Ask);
    impl guirust::App for T {
        fn update(&mut self, f: &mut guirust::Frame) {
            f.ui(|ui| self.0.ui(ui));
        }
    }

    #[test]
    fn login_window() {
        sc_net::testing::host();
        let ask = Ask { path: "net:nas".into(), place: Place::Host("nas".into()), why: "x".into(), login: Login::default(), done: false, out: None };
        let mut h = guirust::testing::Harness::new(T(ask), (360.0, 260.0));
        h.step();
        h.click(h.text_rects(tr("net_connect"))[0].center());
        assert!(!h.app.0.done, "no user yet");
        h.click(h.text_rects(tr("cancel"))[0].center());
        assert!(h.app.0.done && matches!(h.app.0.take_outcome(), Some(Outcome::Navigate(p)) if p == Path::new("net:")));
    }

    fn wait(path: &Path) -> io::Result<Vec<VEntry>> {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let r = list(path).unwrap();
            if !state().folders[path].running {
                return list(path).unwrap_or(r);
            }
            assert!(Instant::now() < end, "{path:?} hangs");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// SC_SMB=<host>: a server with a guest share "Public Files" and "private" for SC_SMB_USER / SC_SMB_PASSWORD.
    #[test]
    #[ignore]
    fn a_real_server() {
        let env = |k| std::env::var(k).unwrap();
        sc_net::testing::host();
        let host = env("SC_SMB");
        let v = wait(Path::new(&format!("net:{host}"))).unwrap();
        assert_eq!(v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["private", "Public Files"]);
        wait(&v[1].path).unwrap();
        assert!(v[1].path.join("My Folder/a.txt").is_file());
        assert!(wait(&v[0].path).is_err());
        assert!(matches!(take_outcome(), Some(Outcome::Window(_))));
        for (password, good) in [("wrong".to_string(), false), (env("SC_SMB_PASSWORD"), true)] {
            let mut a = Ask { path: v[0].path.clone(), place: Place::of(&v[0].path).unwrap(), why: String::new(), login: Login { user: env("SC_SMB_USER"), password, remember: false }, done: false, out: None };
            a.accept();
            assert_eq!(wait(&v[0].path).is_ok(), good);
            assert_eq!(take_outcome().is_some(), !good);
            assert_eq!(v[0].path.join("b.txt").is_file(), good);
        }
        let root = wait(Path::new(ROOT)).unwrap();
        assert!(root.iter().any(|e| e.path == v[1].path), "{:?}", root.iter().map(|e| &e.path).collect::<Vec<_>>());
    }
}
