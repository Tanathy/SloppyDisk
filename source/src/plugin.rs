//! Native extensions: Rust modules behind one small interface, registered in
//! `all()`. Next to the data extensions of `extensions.rs` (external programs),
//! these can draw inside the app. Extension points:
//! - commands: menu items (Commands menu) with optional default keys;
//! - panes: views in the third column (tabs next to the terminal);
//! - folder sources: virtual folders with a drive bar button (network...).
//!
//! Adding one: implement `Plugin`, add it to `all()`, its texts go to `extensions/<id>/langs/<code>.lang`.
//! Each can be switched off in Preferences → Extensions.

use guirust::ui::Ui;
use guirust::RepaintHandle;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub use sc_api::{ColumnJob, Command, Ctx, Outcome, Pane, Plugin, Power, PreviewJob, RemoteFs, VEntry, ViewKind, Viewer};

/// The app's services for extensions (`sc_api::host()`), in the app and in every library.
static HOST: sc_api::Host = sc_api::Host {
    tr: crate::i18n::tr,
    palette: crate::theme::p,
    layout: crate::theme::l,
    fmt_size: crate::util::fmt_size,
    notify,
    request_repaint,
    mapped_drives: crate::util::mapped_drives,
    config_file: crate::util::config_file,
    players: crate::discover::players,
    trash: crate::ops::trash_item,
};

static LOAD_ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Every loaded extension; indices stay valid (extensions are only ever added).
pub fn all() -> Vec<&'static dyn Plugin> {
    loaded().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn loaded() -> &'static Mutex<Vec<&'static dyn Plugin>> {
    static ALL: OnceLock<Mutex<Vec<&'static dyn Plugin>>> = OnceLock::new();
    ALL.get_or_init(|| {
        sc_api::set_host(&HOST);
        // Data extensions with tools or folder sources, and native libraries.
        Mutex::new(crate::extensions::load_all().into_iter().filter_map(instantiate).collect())
    })
}

static GROUP_OF: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// `group` of the extension's `extension.ini`.
pub fn group(id: &str) -> String {
    GROUP_OF.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|g| g.0 == id).map(|g| g.1.clone()).unwrap_or_default()
}

fn instantiate(x: crate::extensions::Extension) -> Option<&'static dyn Plugin> {
    GROUP_OF.lock().unwrap_or_else(|e| e.into_inner()).push((x.id.clone(), x.group.clone()));
    let p: Box<dyn Plugin> = if let crate::extensions::Kind::Native { library } = &x.kind {
        match load_native(&x.dir, library, &x.id) {
            Ok(p) => p,
            Err(e) => {
                LOAD_ERRORS.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{}: {e}", x.id));
                return None;
            }
        }
    } else {
        Box::new(crate::plugins::ini::IniExt::from(x)?)
    };
    // Never dropped: native code and vtables live as long as the app.
    Some(Box::leak(p))
}

/// Loads an extension installed while the app runs; false if it could not be loaded.
pub fn add(dir: &Path) -> bool {
    let Some(x) = crate::extensions::load_dir(dir) else { return false };
    let mut all = loaded().lock().unwrap_or_else(|e| e.into_inner());
    if all.iter().any(|p| p.id() == x.id) {
        return true;
    }
    // Its texts first: the extension's name and menu labels are looked up right away.
    crate::i18n::load_extension(dir);
    let Some(p) = instantiate(x) else { return false };
    all.push(p);
    drop(all);
    crate::columns::invalidate();
    notify();
    true
}

/// Native extensions that could not be loaded: "id: reason".
pub fn load_errors() -> Vec<String> {
    LOAD_ERRORS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Loads `<library>.dll` from the extension's folder (or, in a
/// development build, from next to the exe, where cargo puts it).
fn load_native(dir: &Path, library: &str, id: &str) -> Result<Box<dyn Plugin>, String> {
    let file = sc_base::dylib::file_name(library);
    let exe = crate::util::exe_dir();
    // A test runs somewhere below that folder.
    let path = std::iter::once(dir)
        .chain(exe.ancestors().take(if cfg!(test) { 5 } else { 1 }))
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
        .ok_or_else(|| format!("{} not found", file))?;
    // SAFETY: the library is one of ours (extensions/ next to the exe); its ABI string
    // is checked before anything else of it is used.
    unsafe {
        let lib = sc_base::dylib::Library::open(&path)?;
        let abi = lib.get::<sc_api::AbiFn>(sc_api::SYM_ABI)?;
        let theirs = abi();
        if theirs != sc_api::ABI {
            return Err(format!("built for {theirs}, the app is {}", sc_api::ABI));
        }
        let create = lib.get::<sc_api::CreateFn>(sc_api::SYM_CREATE)?;
        let p = create(&HOST, Box::new(crate::vault::Scoped(id.to_string())));
        // Never unloaded: the plugin's code and vtable live in it.
        std::mem::forget(lib);
        Ok(p)
    }
}

static DISABLED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REPAINT: OnceLock<RepaintHandle> = OnceLock::new();

/// The app's repaint handle, for extensions that finish work in the background.
pub fn set_repaint(h: &RepaintHandle) {
    let _ = REPAINT.get_or_init(|| h.clone());
}

/// An extension's virtual folders changed (a background scan ended): panels re-list.
pub fn notify() {
    GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Some(h) = REPAINT.get() {
        h.request();
    }
}

/// Bumped by `notify`; the app compares it once a frame.
pub fn generation() -> u64 {
    GEN.load(std::sync::atomic::Ordering::Relaxed)
}

/// Ids switched off in the preferences (`ext_disabled`).
pub fn set_disabled(ids: &[String]) {
    *DISABLED.lock().unwrap_or_else(|e| e.into_inner()) = ids.to_vec();
    crate::columns::invalidate();
}

pub fn enabled() -> impl Iterator<Item = &'static dyn Plugin> {
    let off = DISABLED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    all().into_iter().filter(move |p| !off.iter().any(|d| d == p.id()))
}

pub fn list(path: &Path) -> Option<std::io::Result<Vec<VEntry>>> {
    enabled().find_map(|p| p.list(path))
}

pub fn enter(path: &Path) {
    enabled().for_each(|p| p.enter(path));
}

pub fn delete(items: &[PathBuf]) -> Option<std::io::Result<()>> {
    enabled().find_map(|p| p.delete(items))
}

pub fn parent(path: &Path) -> Option<PathBuf> {
    enabled().find_map(|p| p.parent(path))
}

/// The remote file system (FTP, SFTP, S3...) a virtual path belongs to.
pub fn remote(path: &Path) -> Option<std::sync::Arc<dyn RemoteFs>> {
    enabled().find_map(|p| p.remote(path))
}

/// Asks for a frame from a background thread (no-op before the first frame).
pub fn request_repaint() {
    if let Some(h) = REPAINT.get() {
        h.request();
    }
}

/// The first enabled extension that previews `file`: (its name, the job).
pub fn preview(file: &Path, dir: &Path) -> Option<(String, PreviewJob)> {
    enabled().find_map(|p| p.preview(file, dir).map(|j| (p.name(), j)))
}

/// Files with this extension (any case) are pictures an enabled extension shows: they have thumbnails.
pub fn picture(ext: &str) -> bool {
    viewer_of(ext).is_some_and(|p| p.view_kind() == ViewKind::Picture)
}

/// Shown by the extension that shows PNG: a program for images can open it, a 3D model not.
pub fn image(ext: &str) -> bool {
    viewer_of(ext).map(|p| p.id()) == viewer_of("png").map(|p| p.id())
}

fn viewer_of(ext: &str) -> Option<&'static dyn Plugin> {
    let ext = ext.to_lowercase();
    enabled().find(|p| p.view_formats().contains(&ext.as_str()))
}

/// A thumbnail by the first enabled extension that shows such files.
pub fn thumbnail(file: &Path, side: u32) -> Option<(Vec<u8>, u32, u32)> {
    let ext = file.extension()?.to_string_lossy().to_lowercase();
    enabled().filter(|p| p.view_formats().contains(&ext.as_str())).find_map(|p| p.thumbnail(file, side))
}

fn viewers(name: &str) -> Vec<&'static dyn Plugin> {
    let name = name.to_lowercase();
    enabled().filter(|p| p.views(&name)).collect()
}

/// How files of this name are viewed. Without `file` the name alone decides, and what the
/// quick view shows comes before what it plays.
pub fn view_kind(name: &str, file: Option<&Path>) -> Option<ViewKind> {
    let all = viewers(name);
    match file {
        Some(f) => all.iter().find(|p| p.claims(f)).map(|p| p.view_kind()),
        None => all.iter().map(|p| p.view_kind()).min_by_key(|k| *k == ViewKind::Media),
    }
}

/// The id of the extension whose quick view shows files of this name, and a new view unless
/// `now` is its own already. `file`: where its content is, once it is known; `any`: an
/// extension that looks into all files may have it, too.
pub fn viewer_for(name: &str, file: Option<&Path>, any: bool, now: Option<&str>) -> Option<(&'static str, Option<Box<dyn Viewer>>)> {
    /// Asked every frame: the file is read once.
    static CLAIMED: Mutex<Option<(PathBuf, Option<&'static str>)>> = Mutex::new(None);
    let all = viewers(name);
    let p = match file {
        Some(f) if all.len() > 1 => {
            let mut last = CLAIMED.lock().unwrap_or_else(|e| e.into_inner());
            let known = last.as_ref().filter(|(p, id)| p == f && id.is_none_or(|id| all.iter().any(|p| p.id() == id))).map(|l| l.1);
            let id = known.unwrap_or_else(|| all.iter().find(|p| p.claims(f)).map(|p| p.id()));
            if known.is_none() {
                *last = Some((f.to_path_buf(), id));
            }
            all.iter().find(|p| Some(p.id()) == id).copied()
        }
        _ => all.first().copied(),
    };
    Some(view_of(p.or_else(|| enabled().find(|p| any && p.views_any()))?, now))
}

/// The same for a folder of the file system.
pub fn folder_viewer(now: Option<&str>) -> Option<(&'static str, Option<Box<dyn Viewer>>)> {
    Some(view_of(enabled().find(|p| p.views_folders())?, now))
}

fn view_of(p: &'static dyn Plugin, now: Option<&str>) -> (&'static str, Option<Box<dyn Viewer>>) {
    (p.id(), if now == Some(p.id()) { None } else { p.viewer() })
}

pub fn roots() -> Vec<(String, PathBuf)> {
    enabled().flat_map(|p| p.roots()).collect()
}

/// Third column: terminal and extension views as tabs.
pub enum Tab {
    Term(guirust::term::Terminal),
    Pane(Box<dyn Pane>),
}

impl Tab {
    pub fn title(&self) -> String {
        match self {
            Tab::Term(t) => {
                let t = t.title();
                if t.is_empty() { crate::util::shell_name() } else { t }
            }
            Tab::Pane(p) => p.title(),
        }
    }
}

/// Another program's window as a third-column tab (an external editor next to the
/// terminal). Hidden with its tab; closing the tab gives the window back as a
/// window of its own, so nothing unsaved in it is lost. Store apps (the Windows 11
/// Notepad) cannot be embedded: they open in their own window, the tab says so.
pub struct EmbedPane {
    name: String,
    e: guirust::embed::Embedded,
}

impl EmbedPane {
    /// Starts `program` with `args` (already expanded: `extensions::expand`).
    pub fn spawn(name: String, program: &str, args: &[String], repaint: &RepaintHandle) -> std::io::Result<Self> {
        Ok(EmbedPane { name, e: guirust::embed::Embedded::spawn(program, args, repaint)? })
    }

    /// The program closed its window: the tab can go.
    pub fn gone(&self) -> bool {
        self.e.gone() && self.e.reason().is_empty()
    }
}

impl Pane for EmbedPane {
    fn title(&self) -> String {
        let t = self.e.title();
        if t.is_empty() { self.name.clone() } else { t }
    }

    fn ui(&mut self, ui: &mut Ui) {
        let size = guirust::geom::vec2(ui.available_width(), ui.available_height());
        ui.embedded(&mut self.e, size);
    }

    fn closed(&self) -> bool {
        self.gone()
    }
}
