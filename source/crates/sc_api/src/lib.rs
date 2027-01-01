//! The interface between Sloppy Disk and its native extensions.
//!
//! An extension is a `cdylib` (`<id>.dll`) in
//! `extensions/<id>/`, built from the same workspace as the app. It runs at native
//! speed inside the app and draws with GUIRUST directly. The interface is plain Rust
//! (trait objects), so the library must come from the same compiler and the same
//! sources of this crate and GUIRUST: `ABI` is compared at load time. A change of GUIRUST changes it by itself;
//! bump this crate's version on every trait or struct change here.
//!
//! An extension implements `Plugin` and calls `export!(MyPlugin)`. What it needs from
//! the app (translations, colors, sizes...) it gets through `host()`.

pub mod look;

use guirust::geom::Color;
use guirust::ui::Ui;
use guirust::RepaintHandle;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

#[cfg(not(debug_assertions))]
const BUILD: &str = concat!(env!("CARGO_PKG_VERSION"), " | ", env!("SC_RUSTC"), " | release | guirust ");
#[cfg(debug_assertions)]
const BUILD: &str = concat!(env!("CARGO_PKG_VERSION"), " | ", env!("SC_RUSTC"), " | debug | guirust ");

const ABI_BYTES: [u8; BUILD.len() + guirust::SOURCE_ID.len()] = {
    let (a, b) = (BUILD.as_bytes(), guirust::SOURCE_ID.as_bytes());
    let mut out = [0; BUILD.len() + guirust::SOURCE_ID.len()];
    let mut i = 0;
    while i < out.len() {
        out[i] = if i < a.len() { a[i] } else { b[i - a.len()] };
        i += 1;
    }
    out
};

/// Compared at load: a library from another compiler, build profile, API version or
/// GUIRUST is refused.
pub const ABI: &str = match std::str::from_utf8(&ABI_BYTES) {
    Ok(s) => s,
    Err(_) => panic!("two strings joined"),
};

/// What a command sees of the app. Not every extension reads every field.
pub struct Ctx<'a> {
    /// The file under the cursor (None on a folder or `..`).
    pub file: Option<&'a Path>,
    /// Active panel's folder and the other panel's.
    pub dir: &'a Path,
    pub other: &'a Path,
    /// Marked items, else the one under the cursor (`%S`).
    pub selected: &'a [PathBuf],
    pub repaint: &'a RepaintHandle,
}

pub enum Outcome {
    None,
    /// Show a view in the third column (as a new tab).
    Pane(Box<dyn Pane>),
    /// Show a view in a window of its own (the app's title bar, movable outside
    /// the main window); closed with its title bar or when `closed()` says so.
    Window(Box<dyn Pane>),
    /// One-line message in the status area.
    Message(String),
    /// Open a folder in the active panel.
    Navigate(PathBuf),
    /// Show a file as F3 does: the active panel goes to it.
    View(PathBuf),
    /// These files and folders as the active panel's list.
    List(Vec<PathBuf>),
    /// Run work in the background as a job (progress tile, Abort); `open` is opened
    /// with the system when it ends well.
    Job { label: String, open: Option<PathBuf>, work: JobWork },
    /// Files written over others (from, to), files to the recycle bin and folders removed
    /// where they are empty by then, as one job in this order; `then` runs when it ended.
    Sync { label: String, copies: Vec<(PathBuf, PathBuf)>, trash: Vec<PathBuf>, prune: Vec<PathBuf>, then: Box<dyn FnOnce() + Send> },
    /// Another extension's command (`<extension>.<command>`) on these files.
    Command { id: &'static str, selected: Vec<PathBuf> },
    /// The computer goes to sleep or off, once no other work is running in the app.
    Power(Power),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Power {
    Sleep,
    Off,
}

pub type JobWork = Box<dyn FnOnce(&(dyn JobProgress + 'static)) -> io::Result<()> + Send>;

pub struct Command {
    pub id: &'static str,
    /// i18n key of the menu text.
    pub label: &'static str,
    /// Default shortcut ("Ctrl+F3"); empty: none.
    pub keys: &'static str,
}

/// An entry of a virtual folder.
#[derive(Clone)]
pub struct VEntry {
    pub name: String,
    /// Where Enter goes; `command:<extension>.<command>` runs that command instead.
    pub path: PathBuf,
    pub is_dir: bool,
    /// Shown in the size column ("<SHARE>", "Z:"...); empty: the size.
    pub note: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl VEntry {
    /// A folder with a note in the size column.
    pub fn folder(name: String, path: PathBuf, note: &str) -> Self {
        VEntry { name, path, is_dir: true, note: note.into(), size: 0, modified: None }
    }
}

/// What a remote file system knows of one path.
#[derive(Clone, Copy, Debug)]
pub struct RStat {
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// How a remote file system takes uploads.
#[derive(Clone, Copy, Debug)]
pub struct RCaps {
    /// `create` with an offset continues a file (FTP REST/APPE, SFTP).
    pub resume: bool,
    /// A file appears only when complete (S3, WebDAV PUT): no temporary name needed.
    pub atomic: bool,
}

/// An upload in progress: `finish` commits it (a dropped writer is an abort).
pub trait RemoteWriter: io::Write + Send {
    fn finish(self: Box<Self>) -> io::Result<()>;
}

/// A file system an extension serves (FTP, SFTP, S3...), addressed by the app's
/// virtual paths. Calls block on the network: only job threads use it.
pub trait RemoteFs: Send + Sync {
    fn caps(&self) -> RCaps;
    /// None: the path does not exist.
    fn stat(&self, path: &Path) -> io::Result<Option<RStat>>;
    /// A fresh listing (not the panel's cached one).
    fn list(&self, path: &Path) -> io::Result<Vec<VEntry>>;
    fn open(&self, path: &Path, offset: u64) -> io::Result<Box<dyn io::Read + Send>>;
    /// `size` = the whole file's length (S3 needs it up front); `offset` > 0 only with `caps().resume`.
    fn create(&self, path: &Path, offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>>;
    fn mkdir(&self, path: &Path) -> io::Result<()>;
    fn remove(&self, path: &Path, is_dir: bool) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
}

pub type PreviewJob = Box<dyn FnOnce() -> String + Send>;
pub type ColumnJob = Box<dyn FnOnce() -> std::collections::HashMap<String, String> + Send>;

/// A column of the file list an extension can fill.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Stays the same in every language; kept in the settings.
    pub key: String,
    pub label: String,
    /// What it belongs to ("Photo", "Audio"), as shown.
    pub group: String,
}

/// What a file has for one field.
#[derive(Clone, Debug, PartialEq)]
pub struct Value {
    pub key: String,
    pub text: String,
    /// What the list sorts by (pixels, seconds, a date as seconds since 1970);
    /// None: by the text.
    pub order: Option<f64>,
}

/// What an extension's viewer shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewKind {
    /// They have thumbnails.
    Picture,
    /// Played in the quick view only: F3 opens them in a player.
    Media,
    /// F3 opens them in the text viewer from Preferences, if there is one.
    Text,
}

pub trait Plugin: Send + Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> String;
    fn description(&self) -> String;
    fn commands(&self) -> Vec<Command> {
        Vec::new()
    }
    fn run(&self, _cmd: &str, _ctx: &Ctx) -> Outcome {
        Outcome::None
    }
    /// Automatic preview of the file under the cursor: a job (run on a thread)
    /// producing text for the third column; None when the file is not ours.
    fn preview(&self, _file: &Path, _dir: &Path) -> Option<PreviewJob> {
        None
    }
    /// Custom column (a list view of its own): header text; None = no column.
    fn column(&self) -> Option<&'static str> {
        None
    }
    /// Values for a folder's entries (lowercase name → text), run on a thread.
    fn column_job(&self, _dir: &Path) -> Option<ColumnJob> {
        None
    }
    /// What `metadata` can tell, for the list's own columns. Run on a thread.
    fn fields(&self) -> Vec<Field> {
        Vec::new()
    }
    /// What this extension knows of one file (GPS, author, signature...).
    /// `want`: the keys asked for; empty: what is worth a column in the file. Run on a thread, for every file of a folder.
    fn metadata(&self, _file: &Path, _want: &[String]) -> Vec<Value> {
        Vec::new()
    }
    /// Something the extension asks the app to do on its own (a login window when a
    /// connection needs a password); polled once a frame, so it must cost nothing
    /// when there is nothing. `host().notify` brings the next frame.
    fn take_outcome(&self) -> Option<Outcome> {
        None
    }
    /// The user goes to `path` (one it lists); a re-listing of the folder shown does not call it.
    fn enter(&self, _path: &Path) {}
    /// Delete (F8/Del, after the app's question) of items in its virtual folders that
    /// are no files (saved connections...); None: not ours.
    fn delete(&self, _items: &[PathBuf]) -> Option<io::Result<()>> {
        None
    }
    /// Toolbar buttons: (command index, style icon name).
    fn toolbar(&self) -> Vec<(usize, &'static str)> {
        Vec::new()
    }
    /// Drive bar buttons: (label, folder).
    fn roots(&self) -> Vec<(String, PathBuf)> {
        Vec::new()
    }
    /// Lists a folder the file system cannot (None: not ours).
    fn list(&self, _path: &Path) -> Option<std::io::Result<Vec<VEntry>>> {
        None
    }
    /// Parent of a folder the file system has none for (share root → server...).
    fn parent(&self, _path: &Path) -> Option<PathBuf> {
        None
    }
    /// File extensions (lower case) its `viewer` shows (F3, Ctrl+Q).
    fn view_formats(&self) -> &'static [&'static str] {
        &[]
    }
    /// Its `viewer` shows files of this name (lower case).
    fn views(&self, name: &str) -> bool {
        name.rsplit_once('.').is_some_and(|(_, ext)| self.view_formats().contains(&ext))
    }
    /// `file` is what its name says; asked when more than one extension shows such names, and by F3. Reads a few bytes at most.
    fn claims(&self, _file: &Path) -> bool {
        true
    }
    /// The quick view may give its `viewer` files of any other name; what it is, `Viewer::shows` tells.
    fn views_any(&self) -> bool {
        false
    }
    /// Its `viewer` shows folders of the file system, too (Ctrl+Q).
    fn views_folders(&self) -> bool {
        false
    }
    /// A picture of `view_formats` scaled to fit `side` × `side`: straight RGBA, width,
    /// height. Run on a thread.
    fn thumbnail(&self, _file: &Path, _side: u32) -> Option<(Vec<u8>, u32, u32)> {
        None
    }
    fn view_kind(&self) -> ViewKind {
        ViewKind::Picture
    }
    /// A quick view for the other panel's area (None: no viewer).
    fn viewer(&self) -> Option<Box<dyn Viewer>> {
        None
    }
    /// Its commands for a context menu on these items (files, or a drive's root):
    /// indices into `commands()`, shown above the shell's entries.
    fn context_items(&self, _targets: &[PathBuf]) -> Vec<usize> {
        Vec::new()
    }
    /// A page of its own in the Preferences window (after the app's pages).
    fn has_settings(&self) -> bool {
        false
    }
    /// Draws that page; the extension keeps and saves its own settings
    /// (`host().config_file`). True: something changed.
    fn settings_ui(&self, _ui: &mut Ui) -> bool {
        false
    }
    /// Archives as folders (zip, 7z, tar...); the app knows the formats by suffix.
    fn archiver(&self) -> Option<&dyn Archiver> {
        None
    }
    /// The file system behind a virtual path it lists (copy, delete, mkdir there).
    fn remote(&self, _path: &Path) -> Option<Arc<dyn RemoteFs>> {
        None
    }
    /// The app is closing: stop threads, delete temp files. Called once, also for
    /// disabled extensions.
    fn exit(&self) {}
}

/// A background job's progress, as an extension reports it.
pub trait JobProgress: Sync {
    fn set_total(&self, n: u64);
    fn advance(&self, n: u64);
    /// Abort asked: stop soon and leave nothing half-written.
    fn cancelled(&self) -> bool;
    /// The item being worked on, for the job window.
    fn set_current(&self, s: &str);
}

pub struct ArcEntry {
    /// Path inside the archive, '/' separated, no leading or trailing slash.
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
    pub encrypted: bool,
}

/// Archive work; runs on job threads. A wrong or missing password is an error of
/// kind `PermissionDenied`, so the app can ask for one.
/// What an archiver handles; the app knows no format of its own.
pub struct ArcFormats {
    /// Suffixes opened as folders, with the dot, lowercase (".zip", ".tar.gz").
    pub open: Vec<&'static str>,
    pub pack: Vec<PackFormat>,
}

#[derive(Clone, Copy)]
pub struct PackFormat {
    /// Suffix without the dot ("zip", "tar.gz").
    pub ext: &'static str,
    pub password: bool,
    /// Can be packed as several standalone archives of a size limit.
    pub separate: bool,
}

/// What a pack job writes.
pub struct PackSpec<'a> {
    /// Suffix without the dot ("zip", "tar.gz").
    pub format: &'a str,
    /// 0 = store .. 9 = best.
    pub level: u32,
    /// Empty = no encryption.
    pub password: &'a str,
    pub volumes: Volumes,
}

/// How a pack job cuts its output by size (bytes).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Volumes {
    One,
    /// One archive cut into "name.ext.001", ".002"...; opened as one by its first part.
    Split(u64),
    /// Standalone archives ("name_001.zip"...), none larger than the limit.
    Separate(u64),
}

pub trait Archiver: Send + Sync {
    fn formats(&self) -> ArcFormats;
    fn list(&self, arc: &Path, password: Option<&str>) -> std::io::Result<Vec<ArcEntry>>;
    /// `items` (inner paths; empty = all) under inner folder `base` into `dest`;
    /// `dest` None = test only.
    fn extract(&self, arc: &Path, base: &str, items: &[String], dest: Option<&Path>, password: Option<&str>, p: &(dyn JobProgress + 'static)) -> std::io::Result<()>;
    /// Returns the files written (the archive, its volumes or standalone parts).
    fn pack(&self, sources: &[PathBuf], dest: &Path, spec: &PackSpec, p: &(dyn JobProgress + 'static)) -> std::io::Result<Vec<PathBuf>>;
    /// Adds `sources` under inner folder `dir` and/or deletes `delete` (inner paths).
    fn modify(&self, arc: &Path, delete: &[String], sources: &[PathBuf], dir: &str, password: Option<&str>, p: &(dyn JobProgress + 'static)) -> std::io::Result<()>;
}

/// Quick view (Ctrl+Q, F3 on a viewable file): fills the other panel's area and
/// follows the cursor of the active one.
pub trait Viewer {
    /// Points the view at `file`, one that it `views` (or a folder, see `views_folders`), or at nothing. Heavy work
    /// (decoding) belongs on a thread that asks for a frame with `repaint` when done.
    fn set(&mut self, file: Option<&Path>, repaint: &RepaintHandle);
    /// False: the file turned out to be nothing it can show.
    fn shows(&self) -> bool {
        true
    }
    fn ui(&mut self, ui: &mut Ui);
}

/// A view in the third column.
pub trait Pane {
    fn title(&self) -> String;
    fn ui(&mut self, ui: &mut Ui);
    /// How large its window opens.
    fn size(&self) -> (f32, f32) {
        (760.0, 600.0)
    }
    /// The view ended on its own (an embedded program closed): its tab goes.
    fn closed(&self) -> bool {
        false
    }
    /// Work is running in the view (a scan): closing the app asks first.
    fn busy(&self) -> bool {
        false
    }
    /// The user closes its window. False: not yet, it asks about unsaved work first.
    fn closing(&mut self) -> bool {
        true
    }
    /// Something the view asks the app to do (open a folder, start a job); polled each frame it is shown.
    fn take_outcome(&mut self) -> Option<Outcome> {
        None
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color,
    pub panel: Color,
    pub panel_active: Color,
    pub row_alt: Color,
    pub hover: Color,
    pub accent: Color,
    pub cursor_text: Color,
    pub cursor_inactive: Color,
    pub text: Color,
    pub text_dim: Color,
    pub dir: Color,
    pub marked: Color,
    pub error: Color,
    /// Caution (a slow drive); shown as a faint tint.
    pub warn: Color,
    /// A block of a disk map with data, and one that was checked, too.
    pub block: Color,
    pub block_done: Color,
    pub button: Color,
}

impl Palette {
    /// The accent for text: a style whose accent is a fill too close to its page
    /// (contrast under 3:1, WCAG's least for large text) gets the text colour.
    pub fn accent_text(&self) -> Color {
        let light = |c: Color| {
            let k = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * k(c.r) + 0.7152 * k(c.g) + 0.0722 * k(c.b) + 0.05
        };
        let (a, b) = (light(self.accent), light(self.panel));
        if a.max(b) / a.min(b) >= 3.0 { self.accent } else { self.text }
    }
}

#[derive(Clone, Copy)]
pub struct Layout {
    pub font_size: f32,
    pub row_height: f32,
    pub icon_size: f32,
    /// Outer margin of the window and inside each panel.
    pub padding: f32,
    /// Space between panels and between bottom-bar buttons.
    pub gap: f32,
    pub radius: f32,
    pub col_ext: f32,
    pub col_size: f32,
    pub col_date: f32,
    pub col_attr: f32,
    pub button_height: f32,
    /// Folder names shown as [name].
    pub dir_brackets: bool,
    /// Sizes as grouped bytes (1,234,567) instead of 1.2 MB.
    pub size_bytes: bool,
    /// Breadcrumbs as arrows: depth of the point in px (0 = plain chips).
    pub crumb_arrow: f32,
    /// Corner radius of buttons/chips, tabs and the cursor row.
    pub radius_button: f32,
    pub radius_tab: f32,
    pub radius_cursor: f32,
    /// Cursor row drawn as a tinted fill with an accent outline of this width (0 = solid fill).
    pub cursor_border: f32,
    /// Extra height of the tab, drive and path rows over `row_height`.
    pub bar_pad: f32,
    /// Inner left/right padding of tabs, drive buttons and path crumbs.
    pub chip_pad_x: f32,
    /// Space between tabs, drive buttons and path crumbs.
    pub chip_gap: f32,
    /// Space between an icon and its text (tabs, list rows, buttons).
    pub icon_gap: f32,
    /// Inner left/right padding of list cells, the header and the status line.
    pub cell_pad_x: f32,
    /// Button bar: inner left/right padding of a button.
    pub toolbar_pad_x: f32,
    /// Button bar: padding above the icon and below the label.
    pub toolbar_pad_y: f32,
    /// Button bar: space between buttons.
    pub toolbar_gap: f32,
    /// Button bar: smallest button width.
    pub toolbar_min_w: f32,
    /// Space between the panels and the command line.
    pub cmdline_gap: f32,
    /// Space between the command line and the F-key bar.
    pub fkey_gap: f32,
    /// Space below the F-key bar (window bottom edge).
    pub bottom_margin: f32,
    /// Thickness of scroll bars.
    pub scrollbar_size: f32,
    /// A vertical scroll bar shows while the pointer is this close to the right edge.
    pub scrollbar_zone: f32,
    /// Separate windows (preferences, copy details) open centered over the main window.
    pub popup_center: bool,
}

/// A program and its arguments, "%F" standing for the file.
pub type Player = (String, Vec<String>);

/// The app's services. Function pointers, so the library calls back into the app's
/// own state (its language table, current style) instead of a copy of its own.
pub struct Host {
    pub tr: fn(&'static str) -> &'static str,
    pub palette: fn() -> Palette,
    pub layout: fn() -> Layout,
    pub fmt_size: fn(u64) -> String,
    /// Virtual folders changed: panels re-list.
    pub notify: fn(),
    pub request_repaint: fn(),
    /// Mapped network drives: (letter, UNC path).
    pub mapped_drives: fn() -> Vec<(char, String)>,
    /// A file the app keeps under `data/config/` (next to the exe): `config_file("remote.ini")`.
    pub config_file: fn(&str) -> PathBuf,
    /// The installed players that can start a file in the quick view the way asked for
    /// ("first": paused on its first frame, "play", "muted"). Searches the disk: call it on a thread.
    pub players: fn(&str) -> Vec<Player>,
    /// A file or folder to the recycle bin, whole. Blocks: call it on a thread.
    pub trash: fn(&Path) -> io::Result<()>,
}

static HOST: OnceLock<&'static Host> = OnceLock::new();
static VAULT: OnceLock<Box<dyn Vault>> = OnceLock::new();

/// This extension's own share of the app's encrypted vault (one file for all).
/// The app hands each library the handle of its own id: the API reaches no other
/// extension's secrets.
pub trait Vault: Send + Sync {
    /// None: nothing stored yet.
    fn read(&self) -> Result<Option<String>, VaultLocked>;
    fn write(&self, text: &str) -> io::Result<()>;
    /// Shows the app's master password prompt.
    fn ask_unlock(&self);
}

/// The vault has a master password not given yet (the app asks for it).
#[derive(Debug)]
pub struct VaultLocked;

/// Set by `export!` with the library's own handle.
pub fn set_vault(v: Box<dyn Vault>) {
    let _ = VAULT.set(v);
}

/// Panics if the library was not given a vault (a bug, not a user error).
pub fn vault() -> &'static dyn Vault {
    VAULT.get().expect("sc_api::set_vault not called").as_ref()
}

/// Set by the app for its own copy, and by `export!` for a library's.
pub fn set_host(h: &'static Host) {
    // The toolkit's setting is each library's own, too: table headers as written.
    guirust::set_capitals(Some(str::to_string));
    let _ = HOST.set(h);
}

/// The app's services. Panics if called before `set_host` (a bug, not a user error).
pub fn host() -> &'static Host {
    HOST.get().expect("sc_api::set_host not called")
}

pub fn tr(key: &'static str) -> &'static str {
    (host().tr)(key)
}

/// `tr` with `{0}`, `{1}`… replaced by `args`.
pub fn trf(key: &'static str, args: &[&str]) -> String {
    let mut s = tr(key).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

pub fn palette() -> Palette {
    (host().palette)()
}

pub fn layout() -> Layout {
    (host().layout)()
}

pub fn fmt_size(n: u64) -> String {
    (host().fmt_size)(n)
}

/// 12 345 678, with spaces that do not break.
pub fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    out
}

/// Symbols a library exports; the app looks them up by these names.
pub const SYM_ABI: &str = "sc_extension_abi";
pub const SYM_CREATE: &str = "sc_extension_create";

pub type AbiFn = fn() -> &'static str;
pub type CreateFn = fn(&'static Host, Box<dyn Vault>) -> Box<dyn Plugin>;

/// Makes a library an extension: `sc_api::export!(Hex);` (a unit struct or any
/// expression building the plugin).
#[macro_export]
macro_rules! export {
    ($plugin:expr) => {
        #[no_mangle]
        pub fn sc_extension_abi() -> &'static str {
            $crate::ABI
        }
        #[no_mangle]
        pub fn sc_extension_create(host: &'static $crate::Host, vault: Box<dyn $crate::Vault>) -> Box<dyn $crate::Plugin> {
            $crate::set_host(host);
            $crate::set_vault(vault);
            Box::new($plugin)
        }
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn thousands_are_grouped() {
        assert_eq!([0, 999, 1000, 1234567].map(super::grouped), ["0", "999", "1\u{a0}000", "1\u{a0}234\u{a0}567"]);
    }

    #[test]
    fn abi_names_every_part_it_depends_on() {
        let parts: Vec<&str> = super::ABI.split(" | ").collect();
        assert_eq!(parts.len(), 4, "{parts:?}");
        assert_eq!(parts[0], env!("CARGO_PKG_VERSION"));
        assert!(parts[1].starts_with("rustc "));
        assert_eq!(parts[3], format!("guirust {}", guirust::SOURCE_ID));
        assert_eq!(guirust::SOURCE_ID.len(), 16);
    }
}
