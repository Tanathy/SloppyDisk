use crate::archive::{self, ArcEntry};
use crate::i18n::{tr, trf};
use crate::icons::Icons;
use crate::pics::{Kind, Pics, THUMB};
use std::time::{Duration, Instant};
use crate::tabs::{Tab, Tabs};
use crate::theme;
use crate::util::{disk_space, fmt_attr, fmt_date, fmt_grouped, fmt_kb, fmt_size};
use crate::gfx::{self, Chip};
use guirust::geom::{pos, vec2, Pos, Rect};
use guirust::keyboard::{Key, NamedKey};
use guirust::ui::{ScrollArea, Sense, TextEdit, Ui};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// How long a click on a crumb waits for the second one of a double click (GUIRUST's limit).
const CRUMB_WAIT: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Ext,
    Size,
    Modified,
    /// A metadata column: `Panel::sort_field`.
    Field,
    /// Ctrl+F7: the order the file system returned.
    Unsorted,
}

/// How the list is shown: Ctrl+F1 brief, Ctrl+F2 full, Ctrl+Shift+F1 thumbnails.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Full,
    Brief,
    Thumbs,
    /// Name, Ext and a column filled by an extension (index in `plugin::all()`).
    Custom(usize),
}

/// Files whose own icon is shown (Windows; from the icon cache).
const OWN_ICON: &[&str] = if cfg!(windows) { &["exe", "ico", "lnk", "cur", "scr"] } else { &[] };

/// Ctrl+F10 / F11 / F12: which files are listed (folders always are).
#[derive(Clone, PartialEq)]
pub enum Filter {
    All,
    Programs,
    Mask(String),
    /// Not the files the other panel has too, as long as they stay as they were.
    Same(PathBuf, std::collections::HashMap<String, (u64, Option<SystemTime>)>),
    /// Only these, in the folder they were marked in.
    Only(PathBuf, std::collections::HashSet<PathBuf>),
}

/// Extensions Ctrl+F11 counts as programs.
const PROGRAMS: &[&str] = &["exe", "com", "bat", "cmd", "ps1", "msi", "sh", "appimage", "run"];

/// Marks the files that are newer than in the other panel or not there at all; both where
/// only the size differs. With `hide`, those that are the same disappear.
pub fn compare(a: &mut Panel, b: &mut Panel, hide: bool) {
    use std::collections::HashMap;
    // A difference FAT can store.
    const NEAR: std::time::Duration = std::time::Duration::from_secs(2);
    type Files = HashMap<String, (u64, Option<SystemTime>)>;
    let files = |p: &Panel| -> Files { p.entries.iter().filter(|e| !e.is_dir).map(|e| (e.lname.clone(), (e.size, e.modified))).collect() };
    let (fa, fb) = (files(a), files(b));
    for (p, own, other) in [(&mut *a, &fa, &fb), (&mut *b, &fb, &fa)] {
        let near = |x: SystemTime, y: SystemTime| x.duration_since(y).unwrap_or_else(|e| e.duration()) <= NEAR;
        let equal_time = |x: Option<SystemTime>, y: Option<SystemTime>| x == y || x.zip(y).is_some_and(|(x, y)| near(x, y));
        for e in p.entries.iter_mut() {
            e.marked = !e.is_dir && other.get(&e.lname).is_none_or(|o| if equal_time(e.modified, o.1) { e.size != o.0 } else { e.modified > o.1 });
        }
        if hide {
            let same = own.iter().filter(|(n, f)| other.get(*n).is_some_and(|o| o.0 == f.0 && equal_time(f.1, o.1))).map(|(n, f)| (n.clone(), *f)).collect();
            p.set_filter(Filter::Same(p.path.clone(), same));
        }
    }
}

/// The list shows something other than one folder: a branch (Ctrl+B) or search results.
enum ListSrc {
    Branch(Vec<PathBuf>),
    Feed(Vec<PathBuf>),
}

/// One item found by a branch walk: (path, is_dir, size, modified, attributes).
type Found = (PathBuf, bool, u64, Option<SystemTime>, String);

/// A running branch walk: its result slot and stop flag.
type BranchJob = (Arc<Mutex<Option<Vec<Found>>>>, Arc<AtomicBool>);

/// Mouse events of one row (or brief-view cell), handled after drawing.
struct Ev {
    i: usize,
    clicked: bool,
    double: bool,
    drag: bool,
    hovered: bool,
}

pub enum PanelAction {
    Activate,
    Open,
    Navigate(PathBuf),
    /// A path typed into the path row.
    GoTo(String),
    /// A drive chip: its root.
    Drive(PathBuf),
    /// Column widths dragged in the header (Ext, Size, Date, Attr); 0 = default.
    ColWidths([f32; 4]),
    /// A row (index) started being dragged.
    DragStart(usize),
    /// Context menu for a row: right button held (or right click in left-button mode).
    ContextMenu(usize),
    /// Context menu for a drive chip (right click): its root.
    DriveMenu(PathBuf),
    /// Right click on a tab.
    TabMenu(usize),
    /// The metadata columns changed (header menu).
    Fields(Vec<String>),
    /// The window with every column to choose from.
    Columns,
}

enum ColPick {
    Settings,
    Set(Vec<String>),
    Discover,
}

/// What a metadata cell shows, and what it sorts by where that is not the text.
type MetaVal = (String, Option<f64>);
/// Values the extensions read from inside the files: lowercase name → key of the field → value.
type MetaMap = std::collections::HashMap<String, std::collections::HashMap<String, MetaVal>>;
/// What a reading (`Panel::read_meta`) has so far; the last one of a discovery has the
/// fields found and the number of files with each.
struct MetaPart {
    run: u64,
    files: MetaMap,
    done: Option<Vec<(String, usize)>>,
}

/// A discovery or the columns stop at this many files: a folder of 100 000 photos
/// would keep a thread busy for minutes.
const META_MAX: usize = 5000;
/// The values show up this often while they are read.
const META_EVERY: std::time::Duration = std::time::Duration::from_millis(200);

/// The most common fields a discovery offers in the menu; the window has them all.
const FOUND_MAX: usize = 20;

/// Icon opacity of hidden entries.
const HIDDEN_ALPHA: u8 = 110;

pub struct Entry {
    pub name: String,
    lname: String,
    /// Where the extension starts in `name` and in `lname`; 0: there is none.
    ext_at: (u32, u32),
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_parent: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    // Display strings are built once at load; rows only paint them.
    /// The name column's text where it is not simply the name without its extension.
    shown: Option<Box<str>>,
    size_str: Box<str>,
    date_str: Box<str>,
    attr: Arc<str>,
    /// An extension's column value (custom view).
    custom: Box<str>,
    pub marked: bool,
    /// Hidden attribute or a dot name: drawn dimmed.
    pub hidden: bool,
    /// Which of the style's colours for files its name has.
    color: Option<guirust::geom::Color>,
}

impl Entry {
    pub fn ext(&self) -> &str {
        tail(&self.name, self.ext_at.0)
    }

    /// Lowercase, for icon lookup (no per-frame lowercasing).
    fn lext(&self) -> &str {
        tail(&self.lname, self.ext_at.1)
    }

    /// The name column: without the extension, which has its own.
    fn disp(&self) -> &str {
        self.shown.as_deref().unwrap_or(if self.ext_at.0 == 0 { &self.name } else { &self.name[..self.ext_at.0 as usize - 1] })
    }

    /// The name as shown; `ext`: with the extension, where it has no column of its own.
    fn label(&self, ext: bool) -> std::borrow::Cow<'_, str> {
        if !ext || self.ext().is_empty() {
            self.disp().into()
        } else if self.shown.is_none() {
            (&self.name).into()
        } else {
            format!("{}.{}", self.disp(), self.ext()).into()
        }
    }
}

fn tail(name: &str, at: u32) -> &str {
    if at == 0 { "" } else { &name[at as usize..] }
}

/// The status line's numbers: folders, files, their bytes, marked ones, their bytes.
type Sums = (usize, usize, u64, usize, u64);

/// The rows of a panel, and their sums until a row may have changed.
#[derive(Default)]
pub struct Entries {
    v: Vec<Entry>,
    sums: std::cell::Cell<Option<Sums>>,
}

impl Entries {
    fn sums(&self) -> Sums {
        let s = self.sums.get().unwrap_or_else(|| {
            self.v.iter().filter(|e| !e.is_parent).fold((0, 0, 0, 0, 0), |(d, f, b, m, mb), e| {
                let (dir, mark) = (usize::from(e.is_dir), usize::from(e.marked));
                (d + dir, f + 1 - dir, b + if e.is_dir { 0 } else { e.size }, m + mark, mb + if e.marked { e.size } else { 0 })
            })
        });
        self.sums.set(Some(s));
        s
    }
}

impl From<Vec<Entry>> for Entries {
    fn from(v: Vec<Entry>) -> Self {
        Entries { v, sums: Default::default() }
    }
}

impl std::ops::Deref for Entries {
    type Target = Vec<Entry>;
    fn deref(&self) -> &Vec<Entry> {
        &self.v
    }
}

impl std::ops::DerefMut for Entries {
    fn deref_mut(&mut self) -> &mut Vec<Entry> {
        self.sums.set(None);
        &mut self.v
    }
}

/// Custom column values from a thread: (folder, lowercase name → text).
type CustomOut = Arc<Mutex<Option<(PathBuf, std::collections::HashMap<String, String>)>>>;

/// What a loading thread sends back.
enum Loaded {
    Dir(Result<(Vec<Entry>, String), String>),
    Archive(ArcListing),
}

/// An archive's listing, with what the panel needs to show it.
struct ArcListing {
    file: PathBuf,
    inner: String,
    stamp: (u64, Option<SystemTime>),
    password: Option<String>,
    list: std::io::Result<Vec<ArcEntry>>,
}

struct Loading {
    path: PathBuf,
    focus: Option<String>,
    rx: std::sync::mpsc::Receiver<Loaded>,
    count: Arc<std::sync::atomic::AtomicUsize>,
    stop: Arc<AtomicBool>,
}

pub struct Panel {
    pub path: PathBuf,
    pub entries: Entries,
    pub cursor: usize,
    pub sort: SortKey,
    sort_field: String,
    /// The values of the sorted metadata column have arrived: the rows get their order
    /// when no pointer gesture holds a row.
    resort_due: bool,
    pub asc: bool,
    pub show_hidden: bool,
    /// Ext, Size, Date, Attr widths; 0 = the style's default.
    pub col_w: [f32; 4],
    /// Which of Ext, Size, Date and Attr are shown.
    pub cols: [bool; 4],
    /// Those no row of an extension's own listing (network, servers) fills: not shown.
    bare: [bool; 4],
    pub dirs_first: bool,
    pub error: Option<String>,
    /// The current tab follows navigation.
    pub tabs: Tabs,
    /// The tab being dragged.
    tab_drag: Option<usize>,
    /// Where the tabs and then the new-tab button were drawn, for pointer tests.
    #[cfg(test)]
    pub tab_rects: Vec<Rect>,
    crumbs: Vec<(String, PathBuf)>,
    /// The path row as a text field: the folder it was opened in, and the text.
    path_edit: Option<(PathBuf, String)>,
    /// A clicked crumb waiting out a double click: the folder it was clicked in, the target, when.
    crumb_go: Option<(PathBuf, PathBuf, Instant)>,
    /// "[C:] 178.1 GB / 958.6 GB free", computed at load.
    space: String,
    scroll_to_cursor: bool,
    scroll_y: f32,
    /// Follows what other programs do in the shown folder.
    watch: Option<crate::watch::Watch>,
    /// The next listing of the same folder comes from a change told by `watch`.
    quiet: bool,
    /// A listing still being read on a thread.
    loading: Option<Loading>,
    keep_marks: std::collections::HashSet<String>,
    /// First visible entry, kept per view so a folder can be shown where it was left.
    top_idx: usize,
    /// Set on load: the first visible entry of the new listing, applied before it is painted.
    scroll_top: Option<usize>,
    /// Where each visited folder was scrolled to (first visible entry).
    scroll_mem: std::collections::HashMap<PathBuf, usize>,
    view_h: f32,
    search: String,
    search_time: Option<Instant>,
    /// Set while the panel shows the inside of an archive.
    pub arc: Option<ArcView>,
    /// The archive needs a password; the app asks and calls `set_password`.
    pub need_password: bool,
    /// Path to open once the password is known.
    pending: Option<PathBuf>,
    /// Last drawn geometry, for drag & drop hit tests.
    pub full_rect: Rect,
    list_rect: Rect,
    /// During Shift+movement: the state every passed row gets (the first row's new state).
    shift_mark: Option<bool>,
    /// During a right-button drag: the state painted onto the rows under the pointer.
    right_mark: Option<bool>,
    /// Selection saved before the last file operation (Num /).
    saved: Vec<String>,
    /// Folders whose size Space asked for, and results from the counting threads.
    count_queue: Vec<PathBuf>,
    counted: Arc<Mutex<Vec<(PathBuf, u64)>>>,
    pub filter: Filter,
    /// Ctrl+S quick filter: the typed text (Some = active, typing goes here).
    pub quick: Option<String>,
    last_quick: String,
    /// Visited folders (Alt+Left/Right/Down); hist is the current one.
    history: Vec<PathBuf>,
    hist: usize,
    replay: bool,
    list_src: Option<ListSrc>,
    branch_queue: Option<Vec<PathBuf>>,
    branch_job: Option<BranchJob>,
    pub view: View,
    colors: Vec<crate::filecolor::Rule>,
    /// Ctrl+F8: a folder tree in place of the list.
    pub tree: Option<crate::tree::Tree>,
    /// Thumbnails, and own icons of exe/ico/lnk files. RefCell: rows paint through `&self`.
    pics: std::cell::RefCell<Pics>,
    /// Where the tree column's rows are (tests aim at it).
    tree_rect: Rect,
    /// Custom column values from an extension's thread: (folder, lowercase name → text).
    custom_out: CustomOut,
    /// Keys of the metadata columns after the standard ones (full view).
    pub fields: Vec<String>,
    meta: MetaMap,
    meta_out: Arc<Mutex<Vec<MetaPart>>>,
    /// The reading under way; one with another number stops.
    meta_run: Arc<std::sync::atomic::AtomicU64>,
    meta_busy: bool,
    /// The fields read, or being read, in this folder.
    meta_read: Vec<String>,
    /// Which list of columns the widths were measured with.
    meta_names: u64,
    /// The last discovery in this folder: field, number of files with it.
    found: Vec<(String, usize)>,
    /// Width of each metadata column, measured with the rest.
    meta_w: Vec<f32>,
    thumb_cols: usize,
    thumb_rows: usize,
    brief_rows: usize,
    brief_vis: usize,
    brief_first: usize,
    /// Sideways scrolling not yet worth a column, in points.
    brief_side: f32,
    /// The same of the wheel.
    brief_turn: f32,
    brief_w: Option<f32>,
    /// Widest name, ext, size, date, attr (custom value) of this listing, measured once.
    meas: Option<[f32; 5]>,
    /// Width each column header needs: its label, room for the sort arrow if it sorts, padding.
    head: [f32; 5],
    /// Horizontal scroll of the full view when its columns are wider than the panel.
    hoff: f32,
    hgrab: Option<f32>,
    /// Left button marks, right click opens the menu.
    pub left_mode: bool,
    /// Space moves the cursor down after marking; off: it stays.
    pub space_moves: bool,
    /// Bumped when another folder is shown: row ids include it, so a press that
    /// began on the old list (the 2nd click of a double click) cannot click the new one.
    list_gen: u32,
    /// Left-button rubber band: the row the drag started on.
    band: Option<usize>,
    /// Right button pressed on a row and still held: (row, since).
    right_hold: Option<(usize, Instant)>,
    right_menu: bool,
    /// A column border being dragged: which one, and the widths when it was grabbed.
    col_drag: Option<(usize, [f32; 4])>,
}

pub struct ArcView {
    pub file: PathBuf,
    /// Folder inside the archive ('/' separated, "" = root).
    pub inner: String,
    list: Arc<Vec<ArcEntry>>,
    pub stamp: (u64, Option<SystemTime>),
    pub password: Option<String>,
}

/// Per-load display settings, read once instead of per entry.
struct Fmt {
    brackets: bool,
    bytes: bool,
    date: String,
    dir: &'static str,
}

impl Fmt {
    fn new() -> Self {
        let lay = theme::l();
        Fmt { brackets: lay.dir_brackets, bytes: lay.size_bytes, date: theme::date_format(), dir: tr("dir") }
    }
    fn bracket(&self, n: &str) -> String {
        if self.brackets { format!("[{n}]") } else { n.to_string() }
    }
}

/// One folder read on a thread: entries (sorted) and the free-space label.
fn read_listing(rd: fs::ReadDir, path: &Path, show_hidden: bool, key: (SortKey, bool, bool), count: &std::sync::atomic::AtomicUsize, stop: &AtomicBool) -> (Vec<Entry>, String) {
    let fm = Fmt::new();
    let mut v = Vec::with_capacity(64);
    // The few different attribute texts, shared by the rows.
    let mut attrs: Vec<Arc<str>> = Vec::new();
    if let Some(parent) = path.parent().map(Path::to_path_buf).or_else(|| crate::plugin::parent(path)) {
        v.push(parent_entry(&parent, &fm));
    }
    for de in rd.flatten() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        count.fetch_add(1, Ordering::Relaxed);
        let name = de.file_name().to_string_lossy().into_owned();
        let p = de.path();
        let md = de.metadata().ok();
        // Hidden flag and attributes come from the link itself (Windows hidden junctions).
        let link_hidden = md.as_ref().is_some_and(os_hidden);
        let attr = md.as_ref().map(|m| fmt_attr(m, &name)).unwrap_or_default();
        let attr = attrs.iter().find(|a| ***a == *attr).cloned().unwrap_or_else(|| {
            attrs.push(attr.into());
            attrs[attrs.len() - 1].clone()
        });
        // Symlinks are shown as what they point to.
        let md = match md {
            Some(m) if m.file_type().is_symlink() => fs::metadata(&p).ok().or(Some(m)),
            m => m,
        };
        let hidden = name.starts_with('.') || link_hidden;
        if hidden && !show_hidden {
            continue;
        }
        let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
        let size = if is_dir { 0 } else { md.as_ref().map_or(0, |m| m.len()) };
        let modified = md.as_ref().and_then(|m| m.modified().ok());
        let mut e = make_entry(name, p, is_dir, size, modified, attr, &fm);
        e.hidden = hidden;
        v.push(e);
    }
    let space = match disk_space(path) {
        Some((free, total)) => {
            let root = path.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned()).unwrap_or_default();
            let root = root.trim_end_matches('\\').to_string();
            let root = if root.is_empty() { "/".to_string() } else { root };
            trf("space", &[&root, &fmt_size(free), &fmt_size(total)])
        }
        None => String::new(),
    };
    sort_slice(&mut v, key);
    v.shrink_to_fit();
    (v, space)
}

/// Least width of the name column in the full view.
const NAME_MIN: f32 = 120.0;
/// The widest name the columns of the brief view make room for.
const BRIEF_MAX: f32 = 360.0;
/// Wheel points that turn the brief view by a column; a notch of the default three lines is more.
const BRIEF_TURN: f32 = 40.0;
/// The sort arrow at the right end of a column header, with the gap before it.
const ARROW_ROOM: f32 = 20.0;

/// A column header; `sorted`: by this column, upwards or not.
fn head_label(p: &guirust::paint::Painter, r: Rect, label: &str, sorted: Option<bool>, hovered: bool) {
    let c = theme::p();
    let col = if sorted.is_some() || hovered { c.text } else { c.text_dim };
    // Solid arrow at the column's right edge, as the tables have it; the label ends before it.
    let arrow = Rect::from_min_size(pos((r.right() - ARROW_ROOM + 6.0).round(), (r.center().y - 3.0).round()), vec2(8.0, 6.0));
    let room = if sorted.is_some() { Rect::from_min_max(r.min, pos(arrow.left() - 6.0, r.bottom())) } else { r };
    gfx::text_left(&p.with_clip(room), r.left(), r.center().y, label, col);
    if let Some(asc) = sorted {
        let (tip, base) = if asc { (arrow.top(), arrow.bottom()) } else { (arrow.bottom(), arrow.top()) };
        p.convex(vec![pos(arrow.left(), base), pos(arrow.right(), base), pos(arrow.center().x, tip)], col);
    }
}

fn sort_slice(entries: &mut [Entry], (key, asc, dirs_first): (SortKey, bool, bool)) {
    let start = usize::from(entries.first().is_some_and(|e| e.is_parent));
    entries[start..].sort_by(|a, b| {
        let dirs = if dirs_first { b.is_dir.cmp(&a.is_dir) } else { std::cmp::Ordering::Equal };
        dirs.then_with(|| {
            let o = match key {
                // A metadata column: `sort_entries` goes on from the names.
                SortKey::Name | SortKey::Field => a.lname.cmp(&b.lname),
                SortKey::Ext => a.lext().cmp(b.lext()).then(a.lname.cmp(&b.lname)),
                SortKey::Size => a.size.cmp(&b.size).then(a.lname.cmp(&b.lname)),
                SortKey::Modified => a.modified.cmp(&b.modified).then(a.lname.cmp(&b.lname)),
                // Stable sort: the read order stays.
                SortKey::Unsorted => std::cmp::Ordering::Equal,
            };
            if asc { o } else { o.reverse() }
        })
    });
}

/// Texts as people order them: any case, numbers inside by their value.
fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut a, mut b) = (a, b);
    let digits = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    loop {
        let (n, m) = (digits(a), digits(b));
        if n > 0 && m > 0 {
            let (x, y) = (a[..n].trim_start_matches('0'), b[..m].trim_start_matches('0'));
            let o = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if o != Ordering::Equal {
                return o;
            }
            (a, b) = (&a[n..], &b[m..]);
            continue;
        }
        let (mut i, mut j) = (a.chars(), b.chars());
        match (i.next(), j.next()) {
            (Some(x), Some(y)) => match x.to_lowercase().cmp(y.to_lowercase()) {
                Ordering::Equal => (a, b) = (i.as_str(), j.as_str()),
                o => return o,
            },
            (x, y) => return x.is_some().cmp(&y.is_some()),
        }
    }
}

/// Order of two metadata values; files without one come last both ways.
fn by_value(a: Option<&MetaVal>, b: Option<&MetaVal>, asc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (Some(a), Some(b)) = (a, b) else { return b.is_some().cmp(&a.is_some()) };
    let o = match (a.1, b.1) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        (None, None) => natural(&a.0, &b.0),
        // A number the extension could not make out: after the known ones.
        (x, _) => if x.is_some() { Ordering::Less } else { Ordering::Greater },
    };
    if asc { o } else { o.reverse() }
}

fn parent_entry(parent: &Path, fm: &Fmt) -> Entry {
    Entry {
        name: "..".into(),
        lname: "..".into(),
        ext_at: (0, 0),
        path: parent.to_path_buf(),
        is_dir: true,
        is_parent: true,
        size: 0,
        modified: None,
        shown: Some(fm.bracket("..").into()),
        size_str: fm.dir.into(),
        date_str: Default::default(),
        attr: Default::default(),
        custom: Default::default(),
        marked: false,
        color: None,
        hidden: false,
    }
}

fn make_entry(name: String, path: PathBuf, is_dir: bool, size: u64, modified: Option<SystemTime>, attr: Arc<str>, fm: &Fmt) -> Entry {
    let lname = name.to_lowercase();
    // A dot at either end starts no extension.
    let after_dot = |s: &str| s.rfind('.').filter(|&i| !is_dir && i > 0 && i + 1 < s.len()).map_or(0, |i| i as u32 + 1);
    let size_str = if is_dir {
        fm.dir.to_string()
    } else if fm.bytes {
        fmt_grouped(size)
    } else {
        fmt_size(size)
    };
    Entry {
        ext_at: (after_dot(&name), after_dot(&lname)),
        lname,
        shown: (is_dir && fm.brackets).then(|| fm.bracket(&name).into()),
        path,
        is_dir,
        is_parent: false,
        size,
        modified,
        size_str: size_str.into(),
        date_str: fmt_date(modified, &fm.date).into(),
        attr,
        custom: Default::default(),
        marked: false,
        color: None,
        hidden: false,
        name,
    }
}

#[cfg(windows)]
fn os_hidden(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x2 != 0
}
#[cfg(not(windows))]
fn os_hidden(_: &fs::Metadata) -> bool {
    false
}

/// How long `load` waits for a listing before it goes on in the background. A test acts on
/// the files right after `load`: with the old folder still shown it would act on that.
const QUICK_WAIT: Duration = Duration::from_millis(if cfg!(test) { 60_000 } else { 150 });

impl Panel {
    pub fn new(path: PathBuf, s: &crate::settings::Settings) -> Self {
        let mut p = Panel {
            path: PathBuf::new(),
            entries: Default::default(),
            cursor: 0,
            sort: SortKey::Name,
            sort_field: String::new(),
            resort_due: false,
            asc: true,
            show_hidden: s.show_hidden,
            col_w: s.col_w,
            cols: s.cols,
            bare: [false; 4],
            dirs_first: s.dirs_first,
            error: None,
            tabs: Default::default(),
            tab_drag: None,
            #[cfg(test)]
            tab_rects: Vec::new(),
            crumbs: Vec::new(),
            path_edit: None,
            crumb_go: None,
            space: String::new(),
            scroll_to_cursor: false,
            scroll_y: 0.0,
            watch: None,
            quiet: false,
            loading: None,
            keep_marks: Default::default(),
            top_idx: 0,
            scroll_top: None,
            scroll_mem: Default::default(),
            view_h: 0.0,
            search: String::new(),
            search_time: None,
            arc: None,
            need_password: false,
            pending: None,
            full_rect: Rect::NOTHING,
            list_rect: Rect::NOTHING,
            shift_mark: None,
            right_mark: None,
            saved: Vec::new(),
            count_queue: Vec::new(),
            counted: Arc::new(Mutex::new(Vec::new())),
            filter: Filter::All,
            quick: None,
            last_quick: String::new(),
            history: Vec::new(),
            hist: 0,
            replay: false,
            list_src: None,
            branch_queue: None,
            branch_job: None,
            view: View::Full,
            colors: Vec::new(),
            tree: None,
            pics: Default::default(),
            tree_rect: Rect::NOTHING,
            custom_out: Default::default(),
            fields: Vec::new(),
            meta: Default::default(),
            meta_out: Default::default(),
            meta_run: Default::default(),
            meta_busy: false,
            meta_read: Vec::new(),
            meta_names: 0,
            found: Vec::new(),
            meta_w: Vec::new(),
            thumb_cols: 1,
            thumb_rows: 1,
            brief_rows: 1,
            brief_vis: 1,
            brief_first: 0,
            brief_side: 0.0,
            brief_turn: 0.0,
            brief_w: None,
            meas: None,
            head: [0.0; 5],
            hoff: 0.0,
            hgrab: None,
            left_mode: s.left_button,
            space_moves: s.space_moves,
            list_gen: 0,
            band: None,
            right_hold: None,
            right_menu: false,
            col_drag: None,
        };
        if p.load(&path, None).is_err() {
            let _ = p.load(&crate::util::home(), None);
        }
        p
    }

    /// Reads a directory (or a folder inside an archive); on failure the panel keeps
    /// its old content and `error` is set.
    pub fn load(&mut self, path: &Path, focus: Option<&str>) -> Result<(), ()> {
        // A share mapped to a letter is shown under the letter, as in Explorer.
        let mapped = crate::util::to_drive_path(path);
        let path = mapped.as_path();
        self.stop_branch();
        self.stop_load();
        // Opened and listed on a thread: a dead or sleeping drive never freezes the UI.
        // A folder that is read quickly is shown at once and whole; a huge or slow one
        // shows a counter and appears when it is complete and sorted.
        let (tx, rx) = std::sync::mpsc::channel();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, hidden, key) = (path.to_path_buf(), self.show_hidden, (self.sort, self.asc, self.dirs_first));
        let (c2, s2) = (count.clone(), stop.clone());
        std::thread::spawn(move || {
            let r = fs::read_dir(&dir).map(|rd| read_listing(rd, &dir, hidden, key, &c2, &s2)).map_err(|e| e.to_string());
            if let Some(root) = crate::drives::root_of(&dir) {
                // A folder that cannot be read says nothing about the drive.
                if cfg!(windows) || r.is_ok() {
                    crate::drives::report(&root, r.is_ok());
                }
            }
            if !s2.load(Ordering::Relaxed) {
                let _ = tx.send(Loaded::Dir(r));
                crate::plugin::request_repaint();
            }
        });
        match rx.recv_timeout(QUICK_WAIT) {
            Ok(Loaded::Dir(Ok((v, space)))) => {
                self.arc = None;
                self.finish_load(path, v, focus, space);
            }
            Ok(Loaded::Archive(_)) => unreachable!(),
            Ok(Loaded::Dir(Err(e))) => return self.not_a_dir(path, e, focus),
            Err(_) => {
                self.loading = Some(Loading { path: path.to_path_buf(), focus: focus.map(str::to_string), rx, count, stop });
            }
        }
        Ok(())
    }

    /// The OS could not list `path`: an archive, or a folder only an extension lists
    /// (network, remote:...); else the OS error.
    fn not_a_dir(&mut self, path: &Path, e: String, focus: Option<&str>) -> Result<(), ()> {
        if let Some((file, inner)) = archive::split(path) {
            return self.load_archive(path, file, inner, focus);
        }
        if path != self.path {
            crate::plugin::enter(path);
        }
        if let Some(r) = crate::plugin::list(path) {
            return self.load_virtual(path, r, focus);
        }
        self.error = Some(format!("{}: {e}", path.display()));
        Err(())
    }

    fn stop_load(&mut self) {
        if let Some(l) = self.loading.take() {
            l.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Picks up a listing that took longer than the quick wait; repaints while counting.
    fn poll_load(&mut self, rp: &guirust::RepaintHandle) {
        let Some(l) = &self.loading else { return };
        match l.rx.try_recv() {
            Ok(r) => {
                let l = self.loading.take().unwrap();
                match r {
                    Loaded::Dir(Ok((v, space))) => {
                        self.arc = None;
                        self.finish_load(&l.path, v, l.focus.as_deref(), space);
                    }
                    Loaded::Dir(Err(e)) => {
                        let _ = self.not_a_dir(&l.path, e, l.focus.as_deref());
                    }
                    Loaded::Archive(a) => {
                        let _ = self.show_archive(&l.path, a, l.focus.as_deref());
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => rp.request_after(Duration::from_millis(150)),
            Err(_) => self.loading = None,
        }
    }

    /// Rereads the folder after a change, not while a button is held on a row.
    fn follow(&mut self, ui: &Ui) {
        let real = self.arc.is_none() && self.list_src.is_none() && self.path.is_absolute();
        if !real {
            self.watch = None;
        } else if self.watch.as_ref().is_none_or(|w| w.dir != self.path) {
            self.watch = crate::watch::Watch::new(&self.path, crate::plugin::request_repaint);
        }
        if self.loading.is_none() && ui.input().down == [false; 3] && self.watch.as_ref().is_some_and(|w| w.take()) {
            self.quiet = true;
            self.refresh();
        }
    }

    /// "Reading: N" while a slow listing is on its way (Esc or another folder cancels).
    pub fn loading_text(&self) -> Option<String> {
        let l = self.loading.as_ref()?;
        Some(trf("reading_dir", &[&l.path.display().to_string(), &fmt_grouped(l.count.load(Ordering::Relaxed) as u64)]))
    }

    pub fn cancel_load(&mut self) -> bool {
        let busy = self.loading.is_some();
        self.stop_load();
        busy
    }

    /// A folder listed by an extension: folders/items with a note in the size column.
    fn load_virtual(&mut self, path: &Path, r: std::io::Result<Vec<crate::plugin::VEntry>>, focus: Option<&str>) -> Result<(), ()> {
        let list = match r {
            Ok(l) => l,
            Err(e) => {
                self.error = Some(format!("{}: {e}", path.display()));
                return Err(());
            }
        };
        let fm = Fmt::new();
        let mut v = Vec::with_capacity(list.len() + 1);
        if let Some(parent) = crate::plugin::parent(path) {
            v.push(parent_entry(&parent, &fm));
        }
        for e in list {
            let mut en = make_entry(e.name, e.path, e.is_dir, e.size, e.modified, Default::default(), &fm);
            if !e.note.is_empty() {
                en.size_str = e.note.into();
            }
            v.push(en);
        }
        self.arc = None;
        let has = |f: fn(&Entry) -> bool| v.iter().all(|e| e.is_parent) || v.iter().any(|e| !e.is_parent && f(e));
        let bare = [!has(|e| !e.ext().is_empty()), !has(|e| !e.size_str.is_empty()), !has(|e| !e.date_str.is_empty()), !has(|e| !e.attr.is_empty())];
        self.finish_load(path, v, focus, String::new());
        self.bare = bare;
        Ok(())
    }

    /// Lists one folder of an archive. The archive listing is cached and reused
    /// while the file's size and mtime stay the same.
    fn load_archive(&mut self, path: &Path, file: PathBuf, inner: String, focus: Option<&str>) -> Result<(), ()> {
        let md = fs::metadata(&file).ok();
        let stamp = (md.as_ref().map_or(0, |m| m.len()), md.as_ref().and_then(|m| m.modified().ok()));
        let cached = self.arc.as_ref().filter(|a| a.file == file && a.stamp == stamp).map(|a| (a.list.clone(), a.password.clone()));
        let password = cached.as_ref().and_then(|c| c.1.clone()).or_else(|| self.arc.as_ref().filter(|a| a.file == file).and_then(|a| a.password.clone()));
        if let Some((l, _)) = cached {
            return self.show_listed(path, file, inner, l, stamp, password, focus);
        }
        // Listing may decode the whole stream (tar.gz, solid 7z): on a thread, like folders.
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let mut job = ArcListing { file, inner, stamp, password, list: Ok(Vec::new()) };
        std::thread::spawn(move || {
            job.list = archive::list(&job.file, job.password.as_deref());
            if !s2.load(Ordering::Relaxed) {
                let _ = tx.send(Loaded::Archive(job));
                crate::plugin::request_repaint();
            }
        });
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(Loaded::Archive(a)) => self.show_archive(path, a, focus),
            Ok(Loaded::Dir(_)) => unreachable!(),
            Err(_) => {
                let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                self.loading = Some(Loading { path: path.to_path_buf(), focus: focus.map(str::to_string), rx, count, stop });
                Ok(())
            }
        }
    }

    fn show_archive(&mut self, path: &Path, a: ArcListing, focus: Option<&str>) -> Result<(), ()> {
        match a.list {
            Ok(l) => self.show_listed(path, a.file, a.inner, Arc::new(l), a.stamp, a.password, focus),
            Err(e) => {
                // 7z with encrypted names: the listing itself needs the password.
                self.need_password = archive::is_password_error(&e);
                self.pending = self.need_password.then(|| path.to_path_buf());
                self.error = Some(format!("{}: {e}", a.file.display()));
                Err(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_listed(&mut self, path: &Path, file: PathBuf, inner: String, list: Arc<Vec<ArcEntry>>, stamp: (u64, Option<SystemTime>), password: Option<String>, focus: Option<&str>) -> Result<(), ()> {
        let fm = Fmt::new();
        let mut v = Vec::with_capacity(64);
        if let Some(parent) = path.parent() {
            v.push(parent_entry(parent, &fm));
        }
        for e in list.iter() {
            let (dir, name) = match e.name.rfind('/') {
                Some(i) => (&e.name[..i], &e.name[i + 1..]),
                None => ("", e.name.as_str()),
            };
            if dir != inner || (!self.show_hidden && name.starts_with('.')) {
                continue;
            }
            let p = file.join(e.name.replace('/', std::path::MAIN_SEPARATOR_STR));
            let attr = if e.encrypted { "+" } else { "" };
            v.push(make_entry(name.to_string(), p, e.is_dir, e.size, e.modified, attr.into(), &fm));
        }
        if password.is_none() && list.iter().any(|e| e.encrypted) && self.arc.as_ref().is_none_or(|a| a.file != file) {
            self.need_password = true;
            self.pending = None;
        }
        let name = file.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let suffix = name.get(archive::stem(&file).len()..).unwrap_or("").trim_start_matches('.').to_string();
        let space = format!("[{suffix}] {}", fmt_size(stamp.0));
        self.arc = Some(ArcView { file, inner, list, stamp, password });
        self.finish_load(path, v, focus, space);
        Ok(())
    }

    /// Reads `want` of every file and folder on a thread, through every extension that
    /// has fields; `discover`: what the files have is found out too; `only`: of these
    /// (lowercase) names.
    fn read_meta(&mut self, discover: bool, want: Vec<String>, only: Option<std::collections::HashSet<String>>) {
        let run = self.meta_run.fetch_add(1, Ordering::Relaxed) + 1;
        self.meta_busy = false;
        self.meta_read = want.clone();
        if (want.is_empty() && !discover) || self.arc.is_some() || !self.path.is_dir() {
            return;
        }
        let files: Vec<(String, PathBuf, bool)> = self.entries.iter().filter(|e| !e.is_parent).take(META_MAX).filter(|e| only.as_ref().is_none_or(|o| o.contains(&e.lname))).map(|e| (e.lname.clone(), e.path.clone(), e.is_dir)).collect();
        let (out, now) = (self.meta_out.clone(), self.meta_run.clone());
        self.meta_busy = true;
        std::thread::spawn(move || {
            let send = |files, done| {
                out.lock().unwrap_or_else(|e| e.into_inner()).push(MetaPart { run, files, done });
                crate::plugin::request_repaint();
            };
            let mut part = MetaMap::new();
            let mut comments: (PathBuf, std::collections::HashMap<String, String>) = Default::default();
            let mut found: std::collections::HashMap<String, usize> = Default::default();
            let mut sent = Instant::now();
            for (name, path, dir) in files {
                if now.load(Ordering::Relaxed) != run {
                    return;
                }
                let mut vals = std::collections::HashMap::new();
                if discover || want.iter().any(|w| w == crate::comments::FIELD) {
                    // In a branch every row has a folder of its own.
                    if let Some(dir) = path.parent().filter(|d| comments.0 != **d) {
                        comments = (dir.into(), crate::comments::of_folder(dir));
                    }
                    if let Some(text) = comments.1.get(&name) {
                        *found.entry(crate::comments::FIELD.into()).or_default() += 1;
                        vals.insert(crate::comments::FIELD.to_string(), (text.clone(), None));
                    }
                }
                for p in crate::plugin::enabled() {
                    let all = if discover && !dir { p.metadata(&path, &[]) } else { Vec::new() };
                    all.iter().for_each(|v| *found.entry(v.key.clone()).or_default() += 1);
                    let asked = if want.is_empty() { Vec::new() } else { p.metadata(&path, &want) };
                    for v in all.into_iter().chain(asked) {
                        // One line a cell.
                        let text = v.text.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !text.is_empty() {
                            vals.entry(v.key).or_insert((text, v.order));
                        }
                    }
                }
                part.insert(name, vals);
                if sent.elapsed() > META_EVERY {
                    send(std::mem::take(&mut part), None);
                    sent = Instant::now();
                }
            }
            let mut found: Vec<(String, usize)> = found.into_iter().collect();
            found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            send(part, Some(found));
        });
    }

    /// Metadata that arrived for this folder.
    fn poll_meta(&mut self) {
        if !self.fields.is_empty() {
            let names = crate::columns::get().0;
            if names != self.meta_names {
                self.meta_names = names;
                self.meas = None;
            }
        }
        let parts = std::mem::take(&mut *self.meta_out.lock().unwrap_or_else(|e| e.into_inner()));
        for part in parts.into_iter().filter(|p| p.run == self.meta_run.load(Ordering::Relaxed)) {
            for (name, vals) in part.files {
                let old = self.meta.entry(name).or_default();
                old.retain(|k, _| !self.meta_read.contains(k));
                old.extend(vals);
            }
            if let Some(found) = part.done {
                self.meta_busy = false;
                if !found.is_empty() {
                    self.found = found;
                }
                // Not before: the rows would jump about while the values arrive.
                self.resort_due = self.sort == SortKey::Field;
            }
            self.meas = None;
        }
        if self.resort_due && self.band.is_none() && self.right_hold.is_none() {
            self.resort_due = false;
            let seen = (self.top_idx..self.top_idx + self.page_rows().max(1) as usize).contains(&self.cursor);
            self.resort();
            self.scroll_to_cursor |= seen && self.cursor > 0;
        }
    }

    /// The values of untouched files are read again too.
    pub fn reread_fields(&mut self) {
        self.read_meta(false, self.fields.clone(), None);
    }

    pub fn set_fields(&mut self, f: Vec<String>) {
        self.fields = f;
        self.meas = None;
        if self.sort == SortKey::Field && !self.fields.contains(&self.sort_field) {
            self.set_sort(SortKey::Name);
        }
        if !self.fields.is_empty() {
            self.set_view(View::Full);
            if self.fields.iter().any(|f| !self.meta_read.contains(f)) {
                self.read_meta(false, self.fields.clone(), None);
            }
        }
    }

    /// Width the metadata columns take (full view only).
    fn meta_total(&self) -> f32 {
        if matches!(self.view, View::Full) {
            self.meta_w.iter().sum()
        } else {
            0.0
        }
    }

    fn meta_val(&self, e: &Entry, f: &str) -> &str {
        self.meta.get(&e.lname).and_then(|m| m.get(f)).map_or("", |v| v.0.as_str())
    }

    fn finish_load(&mut self, path: &Path, mut v: Vec<Entry>, focus: Option<&str>, space: String) {
        self.bare = [false; 4];
        self.filter_entries(path, &mut v);
        self.color_entries(&mut v);
        if let View::Custom(pi) = self.view {
            // The extension's command may be slow: values arrive on a thread.
            if let Some(job) = crate::plugin::all().get(pi).and_then(|p| p.column_job(path)) {
                let (out, dir) = (self.custom_out.clone(), path.to_path_buf());
                std::thread::spawn(move || {
                    let map = job();
                    *out.lock().unwrap_or_else(|e| e.into_inner()) = Some((dir, map));
                    crate::plugin::request_repaint();
                });
            }
        }
        let moved = self.path != path;
        let rows = self.page_rows().max(1) as usize;
        // Scrolled away from the cursor: a reread does not pull the list back to it.
        let away = !(self.top_idx..self.top_idx + rows).contains(&self.cursor);
        let at = self.entries.get(self.cursor).map(|e| e.name.clone());
        if moved {
            self.list_gen = self.list_gen.wrapping_add(1);
            if self.scroll_mem.len() > 500 {
                self.scroll_mem.clear();
            }
            self.scroll_mem.insert(self.path.clone(), self.top_idx);
            self.pics.get_mut().clear();
        }
        self.path = path.to_path_buf();
        self.tabs.went(path);
        self.list_src = None;
        self.brief_w = None;
        self.meas = None;
        if !self.replay && self.history.get(self.hist) != Some(&self.path) {
            self.history.truncate(self.hist + 1);
            self.history.push(self.path.clone());
            if self.history.len() > 50 {
                self.history.remove(0);
            }
            self.hist = self.history.len() - 1;
        }
        let quiet = std::mem::take(&mut self.quiet) && !moved;
        let old = std::mem::replace(&mut self.entries, v.into());
        if moved {
            self.meta.clear();
        }
        if quiet && !self.meta_busy {
            // The values of untouched files hold.
            let had: std::collections::HashMap<&str, _> = old.iter().map(|e| (e.lname.as_str(), (e.size, e.modified))).collect();
            let new = self.entries.iter().filter(|e| had.get(e.lname.as_str()) != Some(&(e.size, e.modified))).map(|e| e.lname.clone()).collect();
            self.read_meta(false, self.fields.clone(), Some(new));
        } else {
            self.found.clear();
            self.read_meta(false, self.fields.clone(), None);
        }
        if !self.keep_marks.is_empty() {
            let keep = std::mem::take(&mut self.keep_marks);
            for e in self.entries.iter_mut() {
                e.marked = keep.contains(&e.name);
            }
        }
        self.error = None;
        self.sort_entries();
        self.build_crumbs();
        self.space = space;
        // The item under the cursor may be gone from a reread folder: the one in its place.
        let stay = if moved { 0 } else { self.cursor.min(self.entries.len().saturating_sub(1)) };
        self.cursor = focus.and_then(|f| self.entries.iter().position(|e| e.name == f)).unwrap_or(stay);
        // Decide the scroll position now, so the first painted frame is already final:
        // a new folder starts at the top, a revisited one where it was left, otherwise
        // the focused entry is centred. A reread of the same folder keeps its place.
        if moved {
            let top = match (focus, self.scroll_mem.get(&self.path)) {
                (None, _) => 0,
                (Some(_), Some(&t)) if self.cursor >= t && self.cursor < t + rows => t,
                _ => self.cursor.saturating_sub(rows / 2),
            };
            self.scroll_top = Some(top);
            self.top_idx = top;
        }
        // One asked for and not drawn yet stays.
        self.scroll_to_cursor |= moved || !away || self.entries.get(self.cursor).map(|e| &e.name) != at.as_ref();
    }

    /// Password given in the prompt: remembered for this archive, listing retried.
    pub fn set_password(&mut self, pw: String) {
        self.need_password = false;
        let path = self.pending.take().unwrap_or_else(|| self.path.clone());
        if let Some((file, inner)) = archive::split(&path) {
            let list = Arc::new(Vec::new());
            // Force a re-read with the password (stamp None never matches).
            self.arc = Some(ArcView { file, inner, list, stamp: (u64::MAX, None), password: Some(pw) });
        }
        let _ = self.load(&path, None);
    }

    pub fn refresh(&mut self) {
        match &self.list_src {
            Some(ListSrc::Branch(roots)) => {
                self.branch_queue = Some(roots.clone());
                return;
            }
            Some(ListSrc::Feed(paths)) => {
                let paths: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
                self.feed(paths);
                return;
            }
            None => {}
        }
        // A folder is on its way already: rereading the old one would drop it.
        if self.loading.is_some() {
            return;
        }
        let focus = self.current().map(|e| e.name.clone());
        let path = self.path.clone();
        // Reread keeps the selection; applied when the listing arrives.
        self.keep_marks = self.entries.iter().filter(|e| e.marked).map(|e| e.name.clone()).collect();
        if self.load(&path, focus.as_deref()).is_err() {
            self.keep_marks.clear();
            // Directory vanished: walk up to the nearest existing ancestor. A virtual
            // folder (remote:...) has none: its own error stays, not a parent's.
            let own = self.error.clone();
            let mut p = path.as_path();
            let mut found = false;
            while let Some(parent) = p.parent().filter(|x| !x.as_os_str().is_empty()) {
                if self.load(parent, None).is_ok() {
                    found = true;
                    break;
                }
                p = parent;
            }
            if !found {
                self.error = own;
            }
        }
    }

    pub fn new_tab(&mut self) {
        self.tabs.open(&self.path, true);
    }

    pub fn close_tab(&mut self, i: usize) {
        if self.tabs.close(i) {
            self.select_tab(self.tabs.at());
        }
    }

    pub fn select_tab(&mut self, i: usize) {
        let p = self.tabs.select(i);
        if p != self.path {
            let _ = self.load(&p, None);
        }
    }

    /// One of the tabs closed lately.
    pub fn reopen_tab(&mut self, k: usize) {
        if let Some(p) = self.tabs.reopen(k) {
            let _ = self.load(&p, None);
        }
    }

    /// The tabs and the visited folders of the last run.
    pub fn restore(&mut self, tabs: &[String], history: &[String]) {
        self.tabs = Tabs::restore(tabs, &self.path);
        let mut h: Vec<PathBuf> = history.iter().map(PathBuf::from).filter(|p| *p != self.path).collect();
        h.push(self.path.clone());
        (self.hist, self.history) = (h.len() - 1, h);
    }

    fn build_crumbs(&mut self) {
        self.crumbs.clear();
        let mut acc = PathBuf::new();
        for c in self.path.components() {
            acc.push(c.as_os_str());
            match c {
                // "C:" + "\" collapse into one crumb.
                Component::RootDir if !self.crumbs.is_empty() => {
                    self.crumbs.last_mut().unwrap().1 = acc.clone();
                }
                Component::RootDir => self.crumbs.push(("/".into(), acc.clone())),
                _ => self.crumbs.push((c.as_os_str().to_string_lossy().into_owned(), acc.clone())),
            }
        }
    }

    pub fn sort_entries(&mut self) {
        sort_slice(&mut self.entries, (self.sort, self.asc || self.sort == SortKey::Field, self.dirs_first));
        if self.sort != SortKey::Field {
            return;
        }
        let v = std::mem::take(&mut self.entries.v);
        let mut v: Vec<(Option<&MetaVal>, Entry)> = v.into_iter().map(|e| (self.meta.get(&e.lname).and_then(|m| m.get(&self.sort_field)), e)).collect();
        let (start, asc, dirs_first) = (usize::from(v.first().is_some_and(|e| e.1.is_parent)), self.asc, self.dirs_first);
        // Stable: equal values stay by name.
        v[start..].sort_by(|a, b| {
            let dirs = if dirs_first { b.1.is_dir.cmp(&a.1.is_dir) } else { std::cmp::Ordering::Equal };
            dirs.then_with(|| by_value(a.0, b.0, asc))
        });
        self.entries = v.into_iter().map(|e| e.1).collect::<Vec<_>>().into();
    }

    /// Sorts again, the cursor staying on its file.
    fn resort(&mut self) {
        let focus = self.current().map(|e| e.path.clone());
        self.sort_entries();
        if let Some(f) = focus {
            self.cursor = self.entries.iter().position(|e| e.path == f).unwrap_or(0);
        }
    }

    /// What the list is sorted by, the metadata column if it is one, and upwards or not.
    pub fn order(&self) -> (SortKey, &str, bool) {
        (self.sort, if self.sort == SortKey::Field { &self.sort_field } else { "" }, self.asc)
    }

    pub fn set_order(&mut self, key: SortKey, field: &str, asc: bool) {
        if key == SortKey::Field {
            self.sort_field = field.to_string();
        }
        (self.sort, self.asc) = (key, !asc);
        // By the same one again: the other way round.
        self.set_sort(key);
    }

    /// By a metadata column; by the same one again: the other way round.
    fn set_sort_field(&mut self, field: &str) {
        if self.sort_field != field {
            self.sort_field = field.to_string();
            // So that `set_sort` starts upwards.
            self.sort = SortKey::Name;
        }
        self.set_sort(SortKey::Field);
    }

    pub fn set_sort(&mut self, key: SortKey) {
        if key == SortKey::Unsorted {
            // The read order is gone after a sort: read again.
            self.sort = key;
            self.asc = true;
            self.refresh();
            return;
        }
        if self.sort == key {
            self.asc = !self.asc;
        } else {
            self.sort = key;
            self.asc = true;
        }
        self.resort();
        self.scroll_to_cursor = true;
    }

    pub fn current(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    pub fn move_cursor(&mut self, delta: isize, mark: bool) {
        if self.entries.is_empty() {
            return;
        }
        if mark {
            self.toggle_mark();
        }
        let max = self.entries.len() as isize - 1;
        self.cursor = (self.cursor as isize + delta).clamp(0, max) as usize;
        self.scroll_to_cursor = true;
    }

    pub fn page_rows(&self) -> isize {
        match self.view {
            View::Brief => return (self.brief_rows * self.brief_vis).saturating_sub(1).max(1) as isize,
            View::Thumbs => return (self.thumb_cols * self.thumb_rows.saturating_sub(1)).max(1) as isize,
            _ => {}
        }
        ((self.view_h / theme::l().row_height) as isize - 1).max(1)
    }

    pub fn toggle_mark(&mut self) {
        if let Some(e) = self.entries.get_mut(self.cursor) {
            if !e.is_parent {
                e.marked = !e.marked;
            }
        }
    }

    /// Shift+movement: the rows passed (and with `include_target` the target too)
    /// all get the state the first one toggles to.
    pub fn shift_move(&mut self, delta: isize, include_target: bool) {
        if self.entries.is_empty() {
            return;
        }
        let cur = self.cursor;
        let state = match self.shift_mark {
            Some(s) => s,
            None => !self.entries[cur].marked,
        };
        self.shift_mark = Some(state);
        let to = (cur as isize + delta).clamp(0, self.entries.len() as isize - 1) as usize;
        let (a, b) = if to >= cur { (cur, to) } else { (to, cur) };
        for i in a..=b {
            if i != to || include_target || to == cur {
                self.set_mark(i, state);
            }
        }
        self.cursor = to;
        self.scroll_to_cursor = true;
    }

    /// Shift released: the next Shift+movement starts a new run.
    pub fn end_shift(&mut self) {
        self.shift_mark = None;
    }

    fn set_mark(&mut self, i: usize, on: bool) {
        if let Some(e) = self.entries.get_mut(i).filter(|e| !e.is_parent) {
            e.marked = on;
        }
    }

    /// Space: toggles the row and (if set) moves down; an unmarked folder gets its size counted.
    pub fn space(&mut self) {
        if let Some(e) = self.current().filter(|e| e.is_dir && !e.is_parent && !e.marked) {
            self.count_queue.push(e.path.clone());
        }
        self.move_cursor(isize::from(self.space_moves), true);
    }

    /// Num+ / Num-: (un)marks names matching `mask` (`*.txt *.doc|*.bak`); folders only with `dirs`.
    pub fn mark_mask(&mut self, mask: &str, on: bool, dirs: bool) {
        let m = crate::util::Mask::new(mask);
        for e in self.entries.iter_mut().filter(|e| !e.is_parent && (dirs || !e.is_dir)) {
            if m.matches(&e.lname) {
                e.marked = on;
            }
        }
    }

    /// Alt+Num+ / Alt+Num-: files with the extension of the one under the cursor.
    pub fn mark_same_ext(&mut self, on: bool) {
        let Some(ext) = self.current().filter(|e| !e.is_dir).map(|e| e.lext().to_string()) else { return };
        for e in self.entries.iter_mut().filter(|e| !e.is_dir && e.lext() == ext) {
            e.marked = on;
        }
    }

    pub fn mark_where(&mut self, on: bool, dirs: bool) {
        for e in self.entries.iter_mut().filter(|e| !e.is_parent && (dirs || !e.is_dir)) {
            e.marked = on;
        }
    }

    pub fn invert_where(&mut self, dirs: bool) {
        for e in self.entries.iter_mut().filter(|e| !e.is_parent && (dirs || !e.is_dir)) {
            e.marked = !e.marked;
        }
    }

    /// Remembers the selection (before a file operation), for Num /.
    pub fn save_selection(&mut self) {
        let names: Vec<String> = self.entries.iter().filter(|e| e.marked).map(|e| e.name.clone()).collect();
        if !names.is_empty() {
            self.saved = names;
        }
    }

    pub fn restore_selection(&mut self) {
        for e in self.entries.iter_mut() {
            e.marked = self.saved.contains(&e.name);
        }
    }

    /// Starts counting queued folders and applies finished counts.
    fn poll_counts(&mut self, rp: guirust::RepaintHandle) {
        for dir in self.count_queue.drain(..) {
            let (out, rp) = (self.counted.clone(), rp.clone());
            std::thread::spawn(move || {
                let n = crate::util::dir_size(&dir);
                out.lock().unwrap_or_else(|e| e.into_inner()).push((dir, n));
                rp.request();
            });
        }
        let done = std::mem::take(&mut *self.counted.lock().unwrap_or_else(|e| e.into_inner()));
        let bytes = theme::l().size_bytes;
        for (dir, n) in done {
            if let Some(e) = self.entries.iter_mut().find(|e| e.path == dir) {
                e.size = n;
                e.size_str = if bytes { fmt_grouped(n) } else { fmt_size(n) }.into();
            }
        }
    }

    pub fn mark_all(&mut self, on: bool) {
        for e in self.entries.iter_mut().filter(|e| !e.is_parent) {
            e.marked = on;
        }
    }

    pub fn invert_marks(&mut self) {
        for e in self.entries.iter_mut().filter(|e| !e.is_parent) {
            e.marked = !e.marked;
        }
    }

    /// Marked entries, or the entry under the cursor when nothing is marked.
    pub fn targets(&self) -> Vec<PathBuf> {
        let marked: Vec<PathBuf> = self.entries.iter().filter(|e| e.marked).map(|e| e.path.clone()).collect();
        if !marked.is_empty() {
            return marked;
        }
        self.current().filter(|e| !e.is_parent).map(|e| vec![e.path.clone()]).unwrap_or_default()
    }

    /// The targets as text, a line each.
    pub fn text_of(&self, what: crate::CopyText) -> String {
        use crate::CopyText as T;
        if what == T::Folder {
            return self.path.to_string_lossy().into_owned();
        }
        let any = self.entries.iter().any(|e| e.marked);
        let all = self.entries.iter().enumerate().filter(|(i, e)| if any { e.marked } else { *i == self.cursor && !e.is_parent });
        let line = |e: &Entry| match what {
            T::Names => e.name.clone(),
            T::Details => [&*e.name, &*e.size_str, &*e.date_str, &*e.attr].join("\t"),
            _ => e.path.to_string_lossy().into_owned(),
        };
        all.map(|(_, e)| line(e)).collect::<Vec<_>>().join(if cfg!(windows) { "\r\n" } else { "\n" })
    }

    /// What a drag of row `i` carries: the marked items if the row is marked, else the row.
    pub fn drag_paths(&mut self, i: usize) -> Vec<PathBuf> {
        let Some(e) = self.entries.get(i) else { return Vec::new() };
        if e.marked {
            return self.targets();
        }
        self.cursor = i;
        vec![e.path.clone()]
    }

    /// Drop target under `pos`: a folder row, else the panel's own folder; with the
    /// rect to highlight. None outside this panel.
    pub fn drop_target(&self, at: Pos) -> Option<(PathBuf, Rect)> {
        if !self.full_rect.contains(at) {
            return None;
        }
        let l = self.list_rect;
        if l.contains(at) && matches!(self.view, View::Full | View::Custom(_)) {
            let row = theme::l().row_height;
            let i = ((at.y - l.top() + self.scroll_y) / row) as usize;
            if let Some(e) = self.entries.get(i).filter(|e| e.is_dir) {
                let y = l.top() + i as f32 * row - self.scroll_y;
                return Some((e.path.clone(), Rect::from_min_size(pos(l.left(), y), vec2(l.width(), row)).intersect(l)));
            }
        }
        Some((self.path.clone(), self.full_rect))
    }

    pub fn go_parent(&mut self) {
        // From a branch or result list back to the folder itself.
        if self.list_src.is_some() || self.branch_job.is_some() {
            let p = self.path.clone();
            let _ = self.load(&p, None);
            return;
        }
        // An extension's folders know their parent; "remote:" would have "" as OS parent.
        let os_parent = self.path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
        if let Some(parent) = crate::plugin::parent(&self.path).or(os_parent) {
            let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned());
            let _ = self.load(&parent, name.as_deref());
        }
    }

    pub fn go_root(&mut self) {
        // In a locked tab its own folder is the root.
        if self.tabs.list()[self.tabs.at()].lock == crate::tabs::Lock::Home {
            self.select_tab(self.tabs.at());
        } else if let Some(root) = self.path.ancestors().last().map(Path::to_path_buf) {
            let _ = self.load(&root, None);
        }
    }

    /// Type-to-find: jumps to the first entry starting with the typed prefix.
    pub fn quick_search(&mut self, text: &str) {
        if self.search_time.is_none_or(|t| t.elapsed().as_secs_f32() > 1.0) {
            self.search.clear();
        }
        self.search_time = Some(Instant::now());
        self.search.push_str(&text.to_lowercase());
        if let Some(i) = self.entries.iter().position(|e| !e.is_parent && e.lname.starts_with(&self.search)) {
            self.cursor = i;
            self.scroll_to_cursor = true;
        }
    }

    /// The colours of the names, by the first mask that matches.
    fn color_entries(&self, v: &mut [Entry]) {
        for e in v.iter_mut().filter(|e| !e.is_parent) {
            e.color = self.colors.iter().find(|c| c.matches(&e.lname, e.is_dir)).map(|c| c.color);
        }
    }

    pub fn set_colors(&mut self, s: &crate::settings::Settings) {
        self.colors = crate::filecolor::rules(s);
        let mut v = std::mem::take(&mut *self.entries);
        self.color_entries(&mut v);
        *self.entries = v;
    }

    /// Type filter (files) and quick filter (files and folders).
    fn filter_entries(&self, dir: &Path, v: &mut Vec<Entry>) {
        let fmask = match &self.filter {
            Filter::Mask(m) => Some(crate::util::Mask::new(m)),
            _ => None,
        };
        let qmask = self.quick.as_deref().filter(|q| !q.is_empty()).map(|q| {
            // Plain text matches anywhere in the name.
            let pat = if q.contains(['*', '?', '|', '<']) { q.to_string() } else { format!("*{q}*") };
            crate::util::Mask::new(&pat)
        });
        v.retain(|e| {
            let typ = e.is_dir && !matches!(self.filter, Filter::Only(..))
                || match &self.filter {
                    Filter::All => true,
                    Filter::Only(of, paths) => of != dir || paths.contains(&e.path),
                    Filter::Programs => PROGRAMS.contains(&e.lext()),
                    Filter::Mask(_) => fmask.as_ref().is_some_and(|m| m.matches(&e.lname)),
                    Filter::Same(dir, files) => e.path.parent() != Some(dir) || files.get(&e.lname) != Some(&(e.size, e.modified)),
                };
            e.is_parent || (typ && qmask.as_ref().is_none_or(|m| m.matches(&e.lname)))
        });
    }

    /// Hides everything that is not marked.
    pub fn only_marked(&mut self) {
        let marked: std::collections::HashSet<PathBuf> = self.marked_paths().into_iter().collect();
        if !marked.is_empty() {
            self.set_filter(Filter::Only(self.path.clone(), marked));
        }
    }

    pub fn set_filter(&mut self, f: Filter) {
        self.filter = f;
        // Ctrl+F10 also ends the quick filter.
        if self.filter == Filter::All {
            self.quick = None;
        }
        self.refresh();
    }

    /// Ctrl+S: starts the quick filter (with last, the previous text).
    pub fn quick_start(&mut self, last: bool) {
        self.quick = Some(if last { self.last_quick.clone() } else { String::new() });
        self.refresh();
    }

    pub fn quick_type(&mut self, s: &str) {
        if let Some(q) = &mut self.quick {
            q.push_str(&s.to_lowercase());
            self.last_quick = q.clone();
            self.refresh();
        }
    }

    pub fn quick_back(&mut self) {
        if let Some(q) = &mut self.quick {
            q.pop();
            self.last_quick = q.clone();
            self.refresh();
        }
    }

    pub fn quick_end(&mut self) {
        if self.quick.take().is_some() {
            self.refresh();
        }
    }

    /// Alt+Left / Alt+Right.
    pub fn history_step(&mut self, d: isize) {
        let i = self.hist as isize + d;
        if i < 0 || i as usize >= self.history.len() {
            return;
        }
        let p = self.history[i as usize].clone();
        self.replay = true;
        if self.load(&p, None).is_ok() {
            self.hist = i as usize;
        }
        self.replay = false;
    }

    /// Visited folders, newest first, each once.
    pub fn history(&self) -> Vec<PathBuf> {
        let mut seen = std::collections::HashSet::new();
        self.history.iter().rev().filter(|p| seen.insert(*p)).cloned().collect()
    }

    /// Ctrl+B: every file and folder under `roots` in one list (read on a thread).
    pub fn branch(&mut self, roots: Vec<PathBuf>) {
        self.branch_queue = Some(roots);
    }

    fn stop_branch(&mut self) {
        if let Some((_, stop)) = self.branch_job.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.branch_queue = None;
    }

    /// Starts a queued branch walk; shows the result when it is done.
    fn poll_branch(&mut self, rp: &guirust::RepaintHandle) {
        if let Some(roots) = self.branch_queue.take() {
            self.stop_branch();
            let (out, stop) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
            let (o, s, rp, r) = (out.clone(), stop.clone(), rp.clone(), roots.clone());
            std::thread::spawn(move || {
                let mut found: Vec<Found> = Vec::new();
                let mut stack = r;
                while let Some(dir) = stack.pop() {
                    if s.load(Ordering::Relaxed) {
                        return;
                    }
                    let Ok(rd) = fs::read_dir(&dir) else { continue };
                    for de in rd.flatten() {
                        let p = de.path();
                        let name = de.file_name().to_string_lossy().into_owned();
                        let Ok(md) = de.metadata() else { continue };
                        if md.is_dir() {
                            stack.push(p.clone());
                        }
                        let attr = fmt_attr(&md, &name);
                        found.push((p, md.is_dir(), if md.is_dir() { 0 } else { md.len() }, md.modified().ok(), attr));
                    }
                }
                *o.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
                rp.request();
            });
            self.branch_job = Some((out, stop));
            self.list_src = Some(ListSrc::Branch(roots));
            let fm = Fmt::new();
            self.entries = vec![parent_entry(&self.path, &fm)].into();
            self.cursor = 0;
        }
        let done = self.branch_job.as_ref().and_then(|(o, _)| o.lock().unwrap_or_else(|e| e.into_inner()).take());
        if let Some(found) = done {
            self.branch_job = None;
            let src = self.list_src.take().unwrap_or(ListSrc::Branch(Vec::new()));
            self.show_list(found, src);
        }
    }

    /// Search results as the panel's list (Alt+F7 "Feed to listbox").
    pub fn feed(&mut self, paths: Vec<PathBuf>) {
        self.stop_branch();
        let found: Vec<Found> = paths
            .iter()
            .filter_map(|p| {
                let md = fs::metadata(p).ok()?;
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                Some((p.clone(), md.is_dir(), if md.is_dir() { 0 } else { md.len() }, md.modified().ok(), fmt_attr(&md, &name)))
            })
            .collect();
        self.show_list(found, ListSrc::Feed(paths));
    }

    /// Names are shown relative to the panel's folder (full path outside it).
    fn show_list(&mut self, found: Vec<Found>, src: ListSrc) {
        let fm = Fmt::new();
        let mut v = Vec::with_capacity(found.len() + 1);
        v.push(parent_entry(&self.path, &fm));
        for (p, is_dir, size, modified, attr) in found {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let rel = p.strip_prefix(&self.path).map(Path::to_path_buf).unwrap_or_else(|_| p.clone());
            let mut e = make_entry(name, p, is_dir, size, modified, attr.into(), &fm);
            let shown = rel.to_string_lossy().into_owned();
            let ext = e.ext().len();
            e.shown = Some(if is_dir { fm.bracket(&shown).into() } else { shown[..shown.len() - if ext > 0 { ext + 1 } else { 0 }].into() });
            v.push(e);
        }
        self.filter_entries(&self.path, &mut v);
        self.color_entries(&mut v);
        self.entries = v.into();
        self.list_src = Some(src);
        self.brief_w = None;
        self.meas = None;
        self.sort_entries();
        self.cursor = 0;
        self.scroll_y = 0.0;
        self.scroll_to_cursor = true;
    }

    /// Alt+Shift+Enter: sizes of all folders here.
    pub fn count_all_dirs(&mut self) {
        let dirs: Vec<PathBuf> = self.entries.iter().filter(|e| e.is_dir && !e.is_parent).map(|e| e.path.clone()).collect();
        self.count_queue.extend(dirs);
    }

    /// Ctrl+T / Ctrl+Shift+T / Ctrl+Up: a new tab after the current one.
    pub fn open_tab(&mut self, path: PathBuf, activate: bool) {
        self.tabs.open(&path, activate);
        if activate {
            let _ = self.load(&path, None);
        }
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab.
    pub fn cycle_tab(&mut self, d: isize) {
        let n = self.tabs.list().len() as isize;
        if n > 1 {
            self.select_tab((self.tabs.at() as isize + d).rem_euclid(n) as usize);
        }
    }

    pub fn marked_paths(&self) -> Vec<PathBuf> {
        self.entries.iter().filter(|e| e.marked).map(|e| e.path.clone()).collect()
    }

    /// Marks entries whose name or full path is listed (selection loaded from a file).
    pub fn mark_listed(&mut self, items: &[String]) {
        for e in self.entries.iter_mut().filter(|e| !e.is_parent) {
            let full = e.path.to_string_lossy();
            if items.iter().any(|i| i.eq_ignore_ascii_case(&e.name) || i.eq_ignore_ascii_case(&full)) {
                e.marked = true;
            }
        }
    }

    pub fn set_view(&mut self, v: View) {
        // Custom column values are read with the listing.
        let reload = (v != self.view) && (matches!(v, View::Custom(_)) || matches!(self.view, View::Custom(_)));
        self.view = v;
        self.scroll_to_cursor = true;
        if reload {
            self.meas = None;
            self.refresh();
        }
    }

    /// Up/Down step: a whole row of the thumbnail grid.
    pub fn vstep(&self) -> isize {
        if self.view == View::Thumbs { self.thumb_cols.max(1) as isize } else { 1 }
    }

    /// Left/Right step: a column (brief), a cell (thumbnails); None in the full view.
    pub fn hstep(&self) -> Option<isize> {
        match self.view {
            View::Brief => Some(self.brief_rows.max(1) as isize),
            View::Thumbs => Some(1),
            _ => None,
        }
    }

    fn tree_column(&mut self, ui: &mut Ui, r: Rect, id: usize, active: bool, roots: &[(String, PathBuf)], out: &mut Vec<PanelAction>) {
        let (c, lay) = (theme::p(), theme::l());
        let Some(t) = &mut self.tree else { return };
        ui.painter().rect(r, lay.radius, if active { c.panel_active } else { c.panel });
        let inner = r.shrink(lay.padding);
        self.tree_rect = inner;
        out.extend(t.column(ui, (inner, id), &self.path, roots, self.show_hidden, active).map(PanelAction::Navigate));
    }

    /// Ctrl+F8: shows or hides the folder tree before this panel.
    pub fn toggle_tree(&mut self, roots: &[(String, PathBuf)]) {
        self.tree = match self.tree.take() {
            Some(_) => None,
            None => Some(crate::tree::Tree::new(&self.path, roots, self.show_hidden)),
        };
    }

    pub fn ui(&mut self, ui: &mut Ui, id: usize, active: bool, roots: &[(String, PathBuf)], icons: &mut Icons, out: &mut Vec<PanelAction>) {
        let (c, lay) = (theme::p(), theme::l());
        let mut full = ui.available_rect();
        if self.tree.is_some() {
            // The folder tree: its own column before the panel, following its folder.
            let w = (full.width() * 0.35).clamp(140.0, 320.0).round();
            let tr_ = Rect::from_min_size(full.min, vec2(w, full.height()));
            full = Rect::from_min_max(pos(tr_.right() + lay.padding, full.top()), full.max);
            self.tree_column(ui, tr_, id, active, roots, out);
        }
        // Layer-aware: a press on a menu or window above the panel is not the panel's.
        let over = ui.interact(full, ui.make_id(("panel_over", id)), Sense::HOVER).hovered;
        if ui.input().pressed.iter().any(|b| *b) && over {
            out.push(PanelAction::Activate);
        }
        ui.painter().rect(full, lay.radius, if active { c.panel_active } else { c.panel });
        // Every part gets an exact rect, so nothing can grow past the bottom edge.
        let inner = full.shrink(lay.padding);
        let row = lay.row_height;
        // Tab, drive and path rows: a button and bar_pad around it.
        let bar = lay.button_height + lay.bar_pad;
        let mut y = inner.min.y;
        let mut take = |h: f32| {
            let r = Rect::from_min_size(pos(inner.min.x, y), vec2(inner.width(), h));
            y += h;
            r
        };
        // Tabs, drive buttons and path crumbs wrap to more rows: every one stays visible.
        let tab_w = self.tab_widths(ui);
        let tab_slots = flow(&tab_w, inner.width(), lay.chip_gap);
        let tabs = take(bar * rows_of(&tab_slots) as f32);
        let drive_w = self.drive_widths(ui, roots, icons, inner.width());
        let drive_slots = flow(&drive_w, inner.width(), lay.chip_gap);
        let drives = take(bar * rows_of(&drive_slots) as f32);
        let crumb_w = self.crumb_widths(ui);
        let crumb_slots = flow(&crumb_w, inner.width() - CRUMB_BTNS, lay.chip_gap);
        let crumbs = take(bar * rows_of(&crumb_slots) as f32);
        let head = take(row);
        let status = Rect::from_min_max(pos(inner.min.x, inner.max.y - row), inner.max);
        let list = Rect::from_min_max(pos(inner.min.x, head.max.y), pos(inner.max.x, status.min.y));
        (self.full_rect, self.list_rect) = (full, list);
        self.tabs_ui(ui, tabs, &tab_slots, id, active, icons, out);
        self.drives_ui(ui, drives, &drive_slots, id, roots, active, icons, out);
        self.crumbs_ui(ui, crumbs, &crumb_slots, id, active, out);
        self.measure(ui);
        self.hoff = self.hoff.clamp(0.0, (self.content_w(list.width()) - list.width()).max(0.0));
        self.header(ui, head, id, out);
        self.pics.get_mut().begin();
        ui.scope_at(list, ("list-area", id), |ui| self.list(ui, id, active, icons, out));
        self.pics.get_mut().end(&ui.repaint_handle());
        self.status(ui, status);
        ui.allocate(full.size());
    }

    /// Widths of the tabs (the cross only from two tabs on), then of the new-tab button.
    fn tab_widths(&self, ui: &Ui) -> Vec<f32> {
        let lay = theme::l();
        let cross = |t: &Tab| if self.tab_closes(t) { 18.0 } else { 0.0 };
        let mut v: Vec<f32> = self.tabs.list().iter().map(|t| gfx::width(ui.painter(), &t.label()) + lay.icon_size + lay.icon_gap + lay.chip_pad_x * 2.0 + cross(t)).collect();
        v.push(lay.button_height);
        v
    }

    fn tab_closes(&self, t: &Tab) -> bool {
        self.tabs.list().len() > 1 && t.lock == crate::tabs::Lock::Free
    }

    #[allow(clippy::too_many_arguments)]
    fn tabs_ui(&mut self, ui: &mut Ui, r: Rect, slots: &[(f32, usize, f32)], id: usize, active: bool, icons: &mut Icons, out: &mut Vec<PanelAction>) {
        let (c, lay) = (theme::p(), theme::l());
        let folder = icons.named("folder");
        let bar = r.height() / rows_of(slots) as f32;
        let at = |&(sx, row, w): &(f32, usize, f32)| Rect::from_min_size(pos(r.left() + sx, r.top() + bar * (row as f32 + 0.5) - lay.button_height * 0.5), vec2(w, lay.button_height));
        let (mut select, mut close) = (None, None);
        #[cfg(test)]
        {
            self.tab_rects = slots.iter().map(at).collect();
        }
        for (i, slot) in slots.iter().enumerate().take(self.tabs.list().len()) {
            let (label, has_x) = (self.tabs.list()[i].label(), self.tab_closes(&self.tabs.list()[i]));
            let tr_ = at(slot);
            let on = i == self.tabs.at();
            // The first interact takes a press, so the close cross comes before the tab.
            let cr = Rect::from_center_size(pos(tr_.right() - 12.0, tr_.center().y), vec2(14.0, 14.0));
            let cresp = has_x.then(|| ui.interact(cr, ui.make_id(("tabx", id, i)), Sense::CLICK));
            let resp = ui.interact(tr_, ui.make_id(("tab", id, i)), Sense::CLICK_AND_DRAG);
            let fill = match (on, active) {
                (true, true) => c.accent,
                (true, false) => c.cursor_inactive,
                _ if resp.hovered => theme::over(c.button, c.hover),
                _ => c.button,
            };
            let p = ui.painter().with_clip(tr_);
            p.rect(tr_, lay.radius_tab, fill);
            let txt = if on && active { c.cursor_text } else { c.text };
            let cy = tr_.center().y;
            let mut tx = tr_.left() + lay.chip_pad_x;
            if let Some(img) = &folder {
                let s = lay.icon_size;
                p.image(Rect::from_min_size(pos(tx, cy - s * 0.5), vec2(s, s)), img, 255);
                tx += s + lay.icon_gap;
            }
            let text_clip = Rect::from_min_max(tr_.min, pos(if has_x { cr.left() - 2.0 } else { tr_.right() }, tr_.bottom()));
            gfx::text_left(&p.with_clip(text_clip), tx, cy, &label, txt);
            if let Some(cresp) = cresp {
                gfx::cross(&p, cr.center(), 3.5, 1.2, txt);
                if cresp.clicked {
                    close = Some(i);
                    continue;
                }
            }
            if resp.drag_started {
                self.tab_drag = Some(i);
            }
            if resp.middle_clicked {
                close = Some(i);
            } else if resp.secondary_clicked {
                out.push(PanelAction::TabMenu(i));
            } else if resp.clicked {
                select = Some(i);
            }
        }
        let pr = at(&slots[self.tabs.list().len()]);
        let chip = Chip { text: "", icon: None, fill: Some(c.button), hover: Some(theme::over(c.button, c.hover)), color: c.text, center: true };
        let new = gfx::chip(ui, pr, ("tab+", id), chip).clicked;
        let (m, d) = (pr.center(), 5.0);
        ui.painter().line(pos(m.x - d, m.y), pos(m.x + d, m.y), 1.5, c.text);
        ui.painter().line(pos(m.x, m.y - d), pos(m.x, m.y + d), 1.5, c.text);
        if !ui.input().down[0] {
            self.tab_drag = None;
        }
        // Over the far half of another tab: with tabs of different widths nothing jumps back.
        let over = ui.input().pointer.and_then(|p| slots.iter().take(self.tabs.list().len()).position(|s| at(s).contains(p)).map(|k| (k, p.x > at(&slots[k]).center().x)));
        if let (Some(from), Some((to, right))) = (self.tab_drag, over) {
            let same_row = slots[from].1 == slots[to].1;
            if (to > from && (right || !same_row)) || (to < from && (!right || !same_row)) {
                self.tabs.shift(from, to);
                self.tab_drag = Some(to);
                ui.request_repaint();
            }
        }
        if new {
            self.new_tab();
        } else if let Some(i) = close {
            self.close_tab(i);
        } else if let Some(i) = select {
            self.select_tab(i);
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// Widths of the drive buttons, then of the free-space text.
    fn drive_widths(&self, ui: &Ui, roots: &[(String, PathBuf)], icons: &mut Icons, avail: f32) -> Vec<f32> {
        let (c, lay) = (theme::p(), theme::l());
        let icon_w = if icons.tinted("drive", c.text).is_some() { lay.icon_size + lay.icon_gap } else { 0.0 };
        let pad = lay.chip_pad_x * 2.0;
        let mut v: Vec<f32> = roots.iter().map(|(l, _)| gfx::width(ui.painter(), l) + pad + icon_w).collect();
        // The free-space text stays in one piece (it moves to the next row whole);
        // only a panel narrower than the text wraps it word by word.
        // Padded like the list cells below it.
        let whole = gfx::width(ui.painter(), &self.space) + 2.0 * lay.cell_pad_x;
        if whole <= avail {
            if !self.space.is_empty() {
                v.push(whole);
            }
        } else {
            v.extend(self.space.split_whitespace().map(|w| gfx::width(ui.painter(), w)));
        }
        v
    }

    /// Drive buttons and the free space, laid out by `slots` (see `flow`).
    #[allow(clippy::too_many_arguments)]
    fn drives_ui(&mut self, ui: &mut Ui, r: Rect, slots: &[(f32, usize, f32)], id: usize, roots: &[(String, PathBuf)], active: bool, icons: &mut Icons, out: &mut Vec<PanelAction>) {
        let (c, lay) = (theme::p(), theme::l());
        let bar = r.height() / rows_of(slots) as f32;
        let h = lay.button_height;
        // One may lie within another ("/" and "/media/x"): the nearest one is lit.
        let here = roots.iter().filter(|(l, p)| self.path.starts_with(p) && (l != "~" || self.path == *p)).map(|r| &r.1).max_by_key(|p| p.as_os_str().len());
        for ((label, p), &(sx, row, w)) in roots.iter().zip(slots) {
            let on = here == Some(p);
            // Slow drive: a faint tint of warn; a dead one is dimmed.
            let drive = crate::drives::root_of(p);
            let health = drive.as_ref().map(|d| {
                let rp = ui.repaint_handle();
                crate::drives::state_or_probe(d, move || rp.request())
            });
            let base = match health {
                Some(crate::drives::State::Slow) => theme::mix(c.button, c.warn, 0.22),
                _ => c.button,
            };
            let fill = if on && active { c.accent } else if on { c.cursor_inactive } else { base };
            let tint = if on && active { c.cursor_text } else if matches!(health, Some(crate::drives::State::Dead)) { c.text_dim } else { c.text };
            // A virtual root ("net:", "mtp:Phone/") may have its own icon: `root_<scheme>`.
            let scheme = p.to_str().and_then(|s| s.split_once(':')).map(|s| s.0).filter(|s| s.len() > 1);
            // A drive: the icon of its kind (NVMe, pen drive, DVD writer...), found
            // on a thread; the plain drive icon until then and for a dead drive.
            let kind = drive.filter(|_| !matches!(health, Some(crate::drives::State::Dead))).and_then(|d| {
                let rp = ui.repaint_handle();
                crate::volume::kind_of(&d, move || rp.request())
            });
            let icon = scheme
                .and_then(|s| icons.tinted(&format!("root_{s}"), tint))
                .or_else(|| kind.and_then(|k| icons.tinted(k.icon(), tint)))
                .or_else(|| icons.tinted("drive", tint));
            let cy = r.top() + bar * (row as f32 + 0.5);
            let br = Rect::from_min_size(pos(r.left() + sx, cy - h * 0.5), vec2(w, h));
            let chip = Chip { text: label, icon, fill: Some(fill), hover: Some(if on { fill } else { c.cursor_inactive }), color: tint, center: true };
            let resp = gfx::chip(ui, br, ("drive", id, label), chip);
            if let Some(k) = kind.filter(|k| *k != crate::volume::Kind::Unknown) {
                ui.tooltip(&resp, k.label());
            }
            if resp.clicked {
                out.push(PanelAction::Drive(p.clone()));
            } else if resp.secondary_clicked && health.is_some() {
                out.push(PanelAction::DriveMenu(p.clone()));
            }
        }
        let whole = [self.space.as_str()];
        let words_whole = slots.len() == roots.len() + 1;
        let words: Vec<&str> = if words_whole { whole.to_vec() } else { self.space.split_whitespace().collect() };
        for (word, &(sx, row, _)) in words.into_iter().zip(slots.iter().skip(roots.len())) {
            let pad = if words_whole { lay.cell_pad_x } else { 0.0 };
            gfx::text_left(ui.painter(), r.left() + sx + pad, r.top() + bar * (row as f32 + 0.5), word, c.text_dim);
        }
    }

    /// Room each crumb takes in the row (an arrow overlaps the next one's notch).
    fn crumb_widths(&self, ui: &Ui) -> Vec<f32> {
        let lay = theme::l();
        let extra = lay.chip_pad_x * 2.0 + if lay.crumb_arrow > 0.0 { 2.0 } else { 0.0 };
        self.crumbs.iter().map(|(l, _)| gfx::width(ui.painter(), l) + extra).collect()
    }

    /// The path as crumbs: a click goes there, a double click anywhere in the row turns it into a text field.
    fn crumbs_ui(&mut self, ui: &mut Ui, r: Rect, slots: &[(f32, usize, f32)], id: usize, active: bool, out: &mut Vec<PanelAction>) {
        let (c, lay) = (theme::p(), theme::l());
        let bar = r.height() / rows_of(slots) as f32;
        // \ and .. at the right end of the first row.
        let bw = CRUMB_BTNS * 0.5 - 1.0;
        let up_r = Rect::from_min_size(pos(r.right() - bw - 2.0, r.top()), vec2(bw, bar));
        let root_r = up_r.translate(vec2(-bw, 0.0));
        let flat = |t| Chip { text: t, icon: None, fill: None, hover: Some(c.cursor_inactive), color: c.text, center: true };
        let up = gfx::chip(ui, up_r, ("crumb_up", id), flat("..")).clicked;
        let root = gfx::chip(ui, root_r, ("crumb_root", id), flat(std::path::MAIN_SEPARATOR_STR)).clicked;
        if root || up {
            (self.path_edit, self.crumb_go) = (None, None);
            if root {
                self.go_root();
            } else {
                self.go_parent();
            }
            return;
        }
        let h = lay.button_height;
        let row = Rect::from_min_max(r.min, pos(root_r.left(), r.bottom()));
        let field = ui.make_id(("path_edit", id));
        // Another folder in the meantime: the text is not this one's any more.
        self.path_edit.take_if(|(at, _)| *at != self.path);
        self.crumb_go.take_if(|(at, ..)| *at != self.path);
        if let Some((_, text)) = &mut self.path_edit {
            let fr = Rect::from_min_size(pos(row.left(), row.top() + (bar - h) * 0.5), vec2(row.width() - lay.chip_gap, h));
            let resp = ui.scope_at(fr, ("path_edit_at", id), |ui| TextEdit::new(text).id(field).width(fr.width()).show(ui));
            if resp.lost_focus && ui.input().key_pressed(&Key::Named(NamedKey::Enter)) {
                out.push(PanelAction::GoTo(std::mem::take(text)));
            }
            if !resp.has_focus {
                self.path_edit = None;
                ui.request_repaint();
            }
            return;
        }
        // Before the crumbs: a pressed one keeps the pointer to itself.
        let twice = ui.interact(row, ui.make_id(("path_row", id)), Sense::HOVER).hovered && ui.input().double_clicked[0];
        let n = self.crumbs.len();
        let a = lay.crumb_arrow;
        let mut go = None;
        for (i, ((label, p), &(sx, row, w))) in self.crumbs.iter().zip(slots).enumerate() {
            let last = i + 1 == n;
            let col = if last && active { c.text } else { c.text_dim };
            let cy = r.top() + bar * (row as f32 + 0.5);
            let chip = Chip { text: label, icon: None, fill: Some(c.button), hover: Some(c.cursor_inactive), color: col, center: true };
            let clicked = if a > 0.0 {
                // The arrow reaches `a` into the next crumb's notch; a row starts flat.
                let br = Rect::from_min_size(pos(r.left() + sx, cy - h * 0.5), vec2(w - 2.0 + a, h));
                gfx::arrow_chip(ui, br, (a, sx == 0.0), ("crumb", id, i), chip).clicked
            } else {
                let br = Rect::from_min_size(pos(r.left() + sx, cy - h * 0.5), vec2(w, h));
                gfx::chip(ui, br, ("crumb", id, i), chip).clicked
            };
            if clicked {
                go = Some(p.clone());
            }
        }
        if twice {
            self.crumb_go = None;
            self.path_edit = Some((self.path.clone(), self.path.display().to_string()));
            ui.memory().request_focus(field);
            ui.request_repaint();
        } else if let Some(p) = go {
            self.crumb_go = Some((self.path.clone(), p, Instant::now()));
        }
        let Some((_, p, at)) = &self.crumb_go else { return };
        if let Some(left) = CRUMB_WAIT.checked_sub(at.elapsed()).filter(|d| !d.is_zero()) {
            ui.repaint_handle().request_after(left);
        } else {
            let p = p.clone();
            self.crumb_go = None;
            let focus = self.path.strip_prefix(&p).ok().and_then(|r| r.components().next()).map(|c| c.as_os_str().to_string_lossy().into_owned());
            let _ = self.load(&p, focus.as_deref());
        }
    }

    /// The text of the path row while it is a field, for tests.
    #[cfg(test)]
    pub fn path_text(&self) -> Option<&str> {
        self.path_edit.as_ref().map(|e| e.1.as_str())
    }

    /// Column rects: Name, Ext, Size, Date, Attr.
    fn widths(&self) -> [f32; 4] {
        let lay = theme::l();
        let def = [lay.col_ext, lay.col_size, lay.col_date, lay.col_attr];
        std::array::from_fn(|k| if self.col_w[k] > 0.0 { self.col_w[k] } else { def[k] })
    }

    /// Column widths that fit their widest value: nothing is cut. A hidden one has none.
    fn fit_widths(&self) -> [f32; 4] {
        let mut ws = self.widths();
        for (k, w) in ws.iter_mut().enumerate() {
            *w = if self.shown(k) { w.max(self.col_min(k)) } else { 0.0 };
        }
        ws
    }

    /// Whether the column after the name's (0 = extension) is shown. The custom view's
    /// own column stands in the place of Size and the rest.
    fn shown(&self, k: usize) -> bool {
        (self.cols[k] && !self.bare[k]) || (k > 0 && matches!(self.view, View::Custom(_)))
    }

    pub fn show_cols(&mut self, cols: [bool; 4]) {
        self.cols = cols;
        self.meas = None;
    }

    /// The narrowest the column after the name's may be (0 = extension): its widest
    /// value and its header with the sort arrow both stay whole.
    fn col_min(&self, k: usize) -> f32 {
        self.meas.map_or(0.0, |m| m[k + 1]).max(self.head[k + 1])
    }

    /// Header labels of the standard columns, or of the custom view's.
    fn labels(&self) -> [&'static str; 5] {
        match self.view {
            View::Custom(pi) => [tr("name"), tr("ext"), crate::plugin::all().get(pi).and_then(|p| p.column()).unwrap_or(""), "", ""],
            _ => [tr("name"), tr("ext"), tr("size"), tr("modified"), tr("attr")],
        }
    }

    /// Width the full view needs; wider than `vis`, it scrolls sideways.
    fn content_w(&self, vis: f32) -> f32 {
        let ws = self.fit_widths();
        let custom_view = matches!(self.view, View::Custom(_));
        let rest = if custom_view { ws[0] + ws[1] } else { ws.iter().sum::<f32>() + self.meta_total() };
        // The name column may hide the end of a long name (the user's choice): the
        // other columns stay in view instead of being pushed out.
        vis.max(NAME_MIN + rest)
    }

    /// `r` widened to the content and shifted by the horizontal scroll.
    fn wide(&self, r: Rect) -> Rect {
        Rect::from_min_size(pos(r.left() - self.hoff, r.top()), vec2(self.content_w(r.width()), r.height()))
    }

    fn measure(&mut self, ui: &Ui) {
        let lay = theme::l();
        let p = ui.painter();
        let pad = lay.cell_pad_x * 2.0 + 4.0;
        // Every time: the labels follow the language and the view.
        let labels = self.labels();
        // The last column, the attributes, does not sort.
        self.head = std::array::from_fn(|i| if labels[i].is_empty() { 0.0 } else { gfx::width(p, labels[i]) + if i < 4 { ARROW_ROOM } else { 0.0 } + pad });
        if self.meas.is_some() {
            return;
        }
        let mut m = [0.0f32; 5];
        let custom_view = matches!(self.view, View::Custom(_));
        // Neighbours often have the same text: measured once.
        let mut last = [""; 5];
        let mut widen = |k: usize, s| {
            if last[k] != s {
                last[k] = s;
                m[k] = m[k].max(gfx::width(p, s));
            }
        };
        let mut name = 0.0f32;
        for e in self.entries.iter() {
            widen(1, e.ext());
            if custom_view {
                // Only here the name column takes no more than its widest.
                name = name.max(gfx::width(p, &e.label(!self.shown(0))));
                widen(2, &e.custom);
            } else {
                widen(2, &e.size_str);
                widen(3, &e.date_str);
                widen(4, &e.attr);
            }
        }
        m[0] = name;
        m[0] += lay.icon_size + lay.icon_gap + pad;
        for v in &mut m[1..] {
            *v += pad;
        }
        self.meas = Some(m);
        self.meta_w = self
            .fields
            .iter()
            .map(|f| self.entries.iter().map(|e| gfx::width(p, self.meta_val(e, f))).fold(gfx::width(p, &crate::columns::label(f)) + ARROW_ROOM, f32::max) + pad + 8.0)
            .collect();
    }

    /// The metadata columns, after the standard ones.
    fn meta_cols(&self, r: Rect) -> Vec<Rect> {
        let p = theme::l().cell_pad_x;
        let mut x = r.right() - self.meta_total();
        self.meta_w
            .iter()
            .map(|w| {
                let c = Rect::from_min_max(pos(x + p, r.top()), pos(x + w - p, r.bottom()));
                x += w;
                c
            })
            .collect()
    }

    fn columns(&self, r: Rect) -> [Rect; 5] {
        let r = Rect::from_min_max(r.min, pos(r.right() - self.meta_total(), r.bottom()));
        let ws = self.fit_widths();
        let custom_view = matches!(self.view, View::Custom(_));
        // The custom column takes the size, date and attribute columns.
        let ws = if custom_view { [ws[0], (r.width() - ws[0] - self.meas.map_or(0.0, |m| m[0])).max(ws[1]), 0.0, 0.0] } else { ws };
        let x4 = r.right() - ws[3];
        let x3 = x4 - ws[2];
        let x2 = x3 - ws[1];
        let x1 = (x2 - ws[0]).max(r.left() + 40.0);
        let span = |a: f32, b: f32| Rect::from_min_max(pos(a, r.top()), pos(b.max(a), r.bottom()));
        let p = theme::l().cell_pad_x;
        [span(r.left() + p, x1 - p), span(x1, x2 - p), span(x2, x3 - p * 2.0), span(x3, x4 - p), span(x4, r.right() - p)]
    }

    /// The tree column's row showing `p` and its open/close marker, for scripted pointer tests.
    #[cfg(test)]
    pub fn tree_row_pos(&self, p: &Path) -> Option<(Pos, Pos)> {
        let (mx, y) = self.tree.as_ref()?.row_at(p)?;
        let (l, t) = (self.tree_rect.left(), self.tree_rect.top() + y);
        Some((pos(l + mx + 40.0, t), pos(l + mx, t)))
    }

    /// A metadata cell and the fields the last discovery found, for tests.
    #[cfg(test)]
    pub fn discover(&mut self) {
        self.read_meta(true, self.fields.clone(), None);
    }

    #[cfg(test)]
    pub fn meta_settled(&self) -> bool {
        !self.meta_busy && !self.resort_due
    }

    #[cfg(test)]
    pub fn meta_cell(&self, name: &str, field: &str) -> (String, Vec<String>) {
        let v = self.entries.iter().find(|e| e.name == name).map(|e| self.meta_val(e, field).to_string()).unwrap_or_default();
        (v, self.found.iter().map(|f| f.0.clone()).collect())
    }

    #[cfg(test)]
    pub fn tree_selected(&self) -> Option<PathBuf> {
        self.tree.as_ref()?.selected().map(Path::to_path_buf)
    }

    /// Middle of list row `i`, for scripted pointer tests.
    #[cfg(test)]
    pub fn row_pos(&self, i: usize) -> Pos {
        let row = theme::l().row_height;
        pos(self.list_rect.left() + 40.0, self.list_rect.top() + (i as f32 + 0.5) * row - self.scroll_y)
    }

    /// For interaction tests: x of the borders before Ext, Size, Date and Attr, the
    /// header's middle y, and the list's left and right edge.
    #[cfg(test)]
    pub fn header_borders(&self) -> ([f32; 4], f32, f32, f32) {
        let c = self.columns(self.wide(self.list_rect));
        let xs = [c[1].left() - 4.0, c[2].left() - 4.0, c[3].left() - 4.0, c[4].left() - 4.0];
        (xs, self.list_rect.top() - theme::l().row_height * 0.5, self.list_rect.left(), self.list_rect.right())
    }

    /// For interaction tests: the width each header has, and what its label and arrow take.
    #[cfg(test)]
    pub fn header_room(&self) -> [(f32, f32); 5] {
        let c = self.columns(self.wide(self.list_rect));
        let pad = theme::l().cell_pad_x * 2.0 + 4.0;
        std::array::from_fn(|i| (c[i].width(), self.head[i] - pad))
    }

    fn header(&mut self, ui: &mut Ui, head: Rect, id: usize, out: &mut Vec<PanelAction>) {
        let c = theme::p();
        let vis = Rect::from_min_max(head.min, pos(self.list_rect.right(), head.bottom()));
        let r = self.wide(vis);
        let cols = self.columns(r);
        // Draggable borders before Ext, Size, Date, Attr; registered first so the
        // sort clicks of the columns stay where the border is not.
        let mut ws = self.widths();
        let mut moved = false;
        // Widest the extension column may be with every column still in view.
        let ext_room = vis.width() - NAME_MIN - self.fit_widths()[1..].iter().sum::<f32>();
        if self.shown(0) && ws[0] > ext_room.max(theme::l().col_ext) {
            // A width saved in a wider window (or by an older version): brought back in.
            ws[0] = ext_room.max(theme::l().col_ext).round();
            self.col_w = ws;
            moved = true;
        }
        for (i, col) in cols.iter().enumerate().skip(1) {
            if !self.shown(i - 1) || (col.width() <= 0.0 && i > 1) {
                continue;
            }
            let x = col.left() - 4.0;
            let hit = Rect::from_min_max(pos(x - 4.0, r.top()), pos(x + 4.0, r.bottom())).intersect(vis);
            let resp = ui.interact(hit, ui.make_id(("hdr_edge", id, i)), Sense::CLICK_AND_DRAG);
            if resp.hovered || resp.dragged {
                ui.set_cursor_icon(guirust::window::CursorIcon::ColResize);
            }
            if resp.double_clicked {
                ws = [0.0; 4];
                moved = true;
            } else if resp.dragged {
                if let (Some(p), Some(at)) = (ui.input().pointer, ui.input().press_pos) {
                    // Measured from where the border was grabbed: it moves exactly with
                    // the pointer, from the first frame on.
                    let start = match self.col_drag {
                        Some((j, w)) if j == i => w,
                        _ => {
                            let w = self.fit_widths();
                            self.col_drag = Some((i, w));
                            w
                        }
                    };
                    let d = (p.x - at.x).round();
                    // Only the two columns at the border change: what one gains the other
                    // gives, so nothing else moves. None goes below its widest value
                    // (the name column below its minimum).
                    let min = |k: usize| self.col_min(k).max(30.0);
                    for k in (0..4).filter(|&k| self.shown(k)) {
                        ws[k] = start[k];
                    }
                    let k = i - 1;
                    if let Some(left) = (0..k).rev().find(|&j| self.shown(j)) {
                        let sum = start[k] + start[left];
                        ws[k] = (start[k] - d).clamp(min(k), (sum - min(left)).max(min(k)));
                        ws[left] = sum - ws[k];
                    } else {
                        let room = vis.width() - NAME_MIN - (start.iter().sum::<f32>() - start[k]);
                        ws[k] = (start[k] - d).clamp(min(k), room.max(min(k)));
                    }
                    self.col_w = ws;
                }
            }
            if resp.drag_stopped {
                self.col_drag = None;
            }
            moved |= resp.drag_stopped;
        }
        if moved {
            self.col_w = ws;
            out.push(PanelAction::ColWidths(ws));
        }
        let keys = [Some(SortKey::Name), Some(SortKey::Ext), Some(SortKey::Size), Some(SortKey::Modified), None];
        let labels = self.labels();
        ui.painter().hline(head.left(), head.right(), head.bottom() - 0.5, 1.0, c.cursor_inactive);
        let p = ui.painter().with_clip(vis);
        let mut menu = false;
        let mut by = None;
        if matches!(self.view, View::Full) {
            for (k, (f, mc)) in self.fields.iter().zip(self.meta_cols(r)).enumerate() {
                let resp = ui.interact(mc.intersect(vis), ui.make_id(("hdr_meta", id, k)), Sense::CLICK);
                menu |= resp.secondary_clicked;
                let on = self.sort == SortKey::Field && self.sort_field == *f;
                head_label(&p, mc, &crate::columns::label(f), on.then_some(self.asc), resp.hovered);
                if resp.clicked {
                    by = Some(f.clone());
                }
            }
        }
        if let Some(f) = by {
            self.set_sort_field(&f);
        }
        for i in 0..5 {
            if i > 0 && !self.shown(i - 1) {
                continue;
            }
            let resp = ui.interact(cols[i].intersect(vis), ui.make_id(("hdr", id, i)), Sense::CLICK);
            menu |= resp.secondary_clicked;
            let on = keys[i] == Some(self.sort);
            head_label(&p, cols[i], labels[i], on.then_some(self.asc), resp.hovered);
            if resp.clicked {
                if let Some(k) = keys[i] {
                    self.set_sort(k);
                }
            }
        }
        let at = if menu { ui.input().pointer } else { None };
        if let Some(Some(pick)) = ui.context_menu(&format!("cols{id}"), at, |ui| self.columns_menu(ui)) {
            match pick {
                ColPick::Set(f) => {
                    self.set_fields(f);
                    out.push(PanelAction::Fields(self.fields.clone()));
                }
                ColPick::Settings => out.push(PanelAction::Columns),
                ColPick::Discover => self.read_meta(true, self.fields.clone(), None),
            }
        }
    }

    /// The header's right-click menu: every column to choose from, the metadata ones shown,
    /// a discovery in this folder.
    fn columns_menu(&self, ui: &mut Ui) -> Option<ColPick> {
        let mut pick = None;
        let with = |f: &str| {
            let mut v = self.fields.clone();
            v.push(f.to_string());
            ColPick::Set(v)
        };
        if ui.menu_item(tr("col_settings"), "").clicked {
            pick = Some(ColPick::Settings);
        }
        gfx::menu_line(ui);
        for f in &self.fields {
            if ui.menu_item(&crate::columns::label(f), "✓").clicked {
                pick = Some(ColPick::Set(self.fields.iter().filter(|x| *x != f).cloned().collect()));
            }
        }
        if !self.fields.is_empty() {
            gfx::menu_line(ui);
        }
        let busy = if self.meta_busy { "…" } else { "" };
        if ui.menu_item(tr("col_discover"), busy).clicked {
            pick = Some(ColPick::Discover);
        }
        for (f, n) in self.found.iter().filter(|(f, _)| !self.fields.contains(f)).take(FOUND_MAX) {
            if ui.menu_item(&crate::columns::label(f), &n.to_string()).clicked {
                pick = Some(with(f));
            }
        }
        if !self.fields.is_empty() {
            gfx::menu_line(ui);
            if ui.menu_item(tr("col_clear"), "").clicked {
                pick = Some(ColPick::Set(Vec::new()));
            }
        }
        pick
    }

    /// Paints one entry into `r` (row of the full view or cell of the brief view).
    /// The file's own icon (exe, ico, lnk) or, for a picture, its thumbnail; from the
    /// cache or a thread, None meanwhile.
    fn own_icon(&self, i: usize) -> Option<(Arc<guirust::image::Image>, Kind)> {
        let e = &self.entries[i];
        if e.is_dir || self.arc.is_some() {
            return None;
        }
        let kind = if crate::plugin::picture(e.lext()) {
            Kind::Thumb
        } else if OWN_ICON.contains(&e.lext()) {
            Kind::Icon
        } else {
            return None;
        };
        Some((self.pics.borrow_mut().get(&e.path, kind)?, kind))
    }

    /// The colour of a name that is neither marked nor under the cursor.
    fn name_color(e: &Entry) -> guirust::geom::Color {
        let c = theme::p();
        match e.color {
            Some(own) if e.hidden => own.with_alpha(HIDDEN_ALPHA),
            Some(own) => own,
            None if e.hidden => c.text_dim,
            None if e.is_dir => c.dir,
            None => c.text,
        }
    }

    fn paint_entry(&self, ui: &Ui, r: Rect, i: usize, (active, hovered, brief): (bool, bool, bool), icons: &mut Icons) {
        let (c, lay) = (theme::p(), theme::l());
        let base = if active { c.panel_active } else { c.panel };
        let e = &self.entries[i];
        let p = ui.painter().clone();
        if i == self.cursor {
            cursor_fill(&p, r, active, base);
        } else if hovered {
            p.rect(r, lay.radius, theme::over(base, c.hover));
        } else if i % 2 == 1 && !brief {
            p.rect(r, 0.0, theme::over(base, c.row_alt));
        }
        let on_cursor = i == self.cursor && active;
        let col = if e.marked {
            c.marked
        } else if on_cursor {
            c.cursor_text
        } else {
            Self::name_color(e)
        };
        let cy = r.center().y;
        let isz = lay.icon_size;
        let x0 = r.left() + lay.cell_pad_x;
        let icon = self.own_icon(i).map(|p| p.0).or_else(|| icons.for_entry(e.is_dir, e.is_parent, e.lext()));
        if let Some(img) = icon {
            // Thumbnails keep their aspect ratio inside the icon square.
            let k = isz / (img.w.max(img.h) as f32).max(1.0);
            p.image(Rect::from_center_size(pos(x0 + isz * 0.5, cy), vec2(img.w as f32 * k, img.h as f32 * k)), &img, if e.hidden { HIDDEN_ALPHA } else { 255 });
        }
        let tx = x0 + isz + lay.icon_gap;
        if brief {
            // Brief view: the whole name in one cell.
            let clip = Rect::from_min_max(pos(tx - 2.0, r.top()), pos(r.right() - 4.0, r.bottom()));
            gfx::text_elided(&p.with_clip(clip), tx, cy, clip.right() - tx, &e.label(true), col);
            return;
        }
        let dim = if on_cursor { c.cursor_text } else { c.text_dim };
        let cols = self.columns(r);
        let name_clip = Rect::from_min_max(pos(tx - 2.0, r.top()), pos(cols[0].right(), r.bottom()));
        gfx::text_elided(&p.with_clip(name_clip), tx, cy, name_clip.right() - tx, &e.label(!self.shown(0)), col);
        if self.shown(0) {
            gfx::text_elided(&p.with_clip(cols[1]), cols[1].left(), cy, cols[1].width(), e.ext(), col);
        }
        if matches!(self.view, View::Custom(_)) {
            // The custom column takes the size, date and attribute columns.
            let span = Rect::from_min_max(cols[2].min, pos(r.right() - 6.0, r.bottom()));
            gfx::text_left(&p.with_clip(span), span.left(), cy, &e.custom, dim);
            return;
        }
        if self.shown(1) {
            gfx::text_right(&p, cols[2].right(), cy, &e.size_str, col);
        }
        gfx::text_left(&p.with_clip(cols[3]), cols[3].left(), cy, &e.date_str, dim);
        gfx::text_left(&p.with_clip(cols[4]), cols[4].left(), cy, &e.attr, dim);
        if matches!(self.view, View::Full) {
            for (f, mc) in self.fields.iter().zip(self.meta_cols(r)) {
                gfx::text_left(&p.with_clip(mc), mc.left(), cy, self.meta_val(e, f), dim);
            }
        }
    }

    fn list(&mut self, ui: &mut Ui, id: usize, active: bool, icons: &mut Icons, out: &mut Vec<PanelAction>) {
        let row_h = theme::l().row_height;
        // Custom column values that arrived for this folder.
        if let Some((dir, map)) = self.custom_out.lock().unwrap_or_else(|e| e.into_inner()).take() {
            if dir == self.path {
                for e in self.entries.iter_mut() {
                    e.custom = map.get(&e.lname).map_or("", String::as_str).into();
                }
                self.meas = None;
            }
        }
        self.poll_meta();
        let rp = ui.repaint_handle();
        self.poll_counts(rp.clone());
        self.poll_branch(&rp);
        self.poll_load(&rp);
        self.follow(ui);
        if let Some(t) = self.loading_text() {
            ui.label_dim(t);
        }
        match self.view {
            View::Brief => return self.list_brief(ui, id, active, icons, out),
            View::Thumbs => return self.list_thumbs(ui, id, active, icons, out),
            _ => {}
        }
        let area = ui.available_rect();
        let vis = self.list_rect.width();
        let need = self.content_w(vis);
        let sb = if need > vis + 0.5 { theme::l().scrollbar_size } else { 0.0 };
        let list_h = (area.height() - sb).max(row_h);
        let mut sa = ScrollArea::vertical().id(&format!("list{id}")).max_height(list_h);
        if let Some(t) = self.scroll_top.take() {
            sa = sa.offset(t as f32 * row_h);
        }
        if self.follow_cursor(ui) {
            let top = self.cursor as f32 * row_h;
            sa = sa.keep_visible(top, top + row_h);
        }
        let mut evs = Vec::new();
        let res = sa.show_rows(ui, row_h, self.entries.len(), |ui, range| {
            for i in range {
                let w = ui.available_width();
                let r = ui.allocate(vec2(w, row_h));
                let resp = ui.interact(r, ui.make_id(("row", self.list_gen, i)), Sense::CLICK_AND_DRAG.after_hold());
                let wr = self.wide(r);
                self.paint_entry(ui, wr, i, (active, resp.hovered, false), icons);
                evs.push(Ev { i, clicked: resp.clicked, double: resp.double_clicked, drag: resp.drag_started, hovered: resp.hovered });
            }
        });
        self.scroll_y = res.offset;
        self.top_idx = (res.offset / row_h).round() as usize;
        self.view_h = res.viewport.height();
        if sb > 0.0 {
            self.hbar(ui, Rect::from_min_size(pos(area.left(), area.bottom() - sb), vec2(vis, sb)), need);
        }
        self.mouse(ui, &evs, out);
    }

    /// The full view's horizontal scroll bar (drag, or a sideways or Shift+wheel over the list).
    fn hbar(&mut self, ui: &mut Ui, track: Rect, need: f32) {
        let c = theme::p();
        let max_off = (need - track.width()).max(0.0);
        if ui.interact(self.list_rect, ui.make_id("hbar_wheel"), Sense::HOVER).hovered {
            let d = ui.input().scroll;
            self.hoff -= if ui.input().mods.shift { d.x + d.y } else { d.x };
        }
        ui.scrolls_sideways(self.list_rect);
        let thumb_w = (track.width() / need * track.width()).max(20.0);
        let thumb_x = |off: f32| track.left() + off / max_off.max(1.0) * (track.width() - thumb_w);
        let resp = ui.interact(track, ui.make_id(("hbar", self.list_gen)), Sense::CLICK_AND_DRAG);
        if let (true, Some(p)) = (resp.pressed, ui.input().pointer) {
            let tx = thumb_x(self.hoff);
            let g = *self.hgrab.get_or_insert(if p.x >= tx && p.x < tx + thumb_w { p.x - tx } else { thumb_w * 0.5 });
            self.hoff = ((p.x - g - track.left()) / (track.width() - thumb_w).max(1.0)).clamp(0.0, 1.0) * max_off;
        } else {
            self.hgrab = None;
        }
        self.hoff = self.hoff.clamp(0.0, max_off);
        let col = if self.hgrab.is_some() { c.text_dim } else { c.cursor_inactive };
        ui.painter().rect(Rect::from_min_size(pos(thumb_x(self.hoff), track.top()), vec2(thumb_w, track.height())), 0.0, col);
    }

    /// Ctrl+F1: names in columns (top to bottom, then the next column).
    fn list_brief(&mut self, ui: &mut Ui, id: usize, active: bool, icons: &mut Icons, out: &mut Vec<PanelAction>) {
        let lay = theme::l();
        let row_h = lay.row_height;
        let area = ui.available_rect();
        ui.allocate(area.size());
        let n = self.entries.len();
        let rows = ((area.height() / row_h).floor() as usize).max(1);
        // Column width from the longest name, measured once per listing.
        let widest = match self.brief_w {
            Some(w) => w,
            None => {
                let p = ui.painter();
                let mut w = 60.0f32;
                for e in self.entries.iter() {
                    w = w.max(gfx::width(p, e.disp()) + gfx::width(p, e.ext())).min(BRIEF_MAX);
                    if w == BRIEF_MAX {
                        break;
                    }
                }
                *self.brief_w.insert(w + lay.icon_size + 30.0)
            }
        };
        let vis = ((area.width() / widest).floor() as usize).max(1);
        let colw = area.width() / vis as f32;
        let ncols = n.div_ceil(rows).max(1);
        (self.brief_rows, self.brief_vis) = (rows, vis);
        let max_first = ncols.saturating_sub(vis);
        // Wheel scrolls by columns; the cursor stays where it is.
        let wheel = ui.input().scroll.y;
        if wheel != 0.0 && ui.interact(area, ui.make_id(("brief_wheel", id)), Sense::HOVER).hovered {
            // A finger or a touchpad sends many small steps, a wheel one big one.
            self.brief_turn += wheel;
            if self.brief_turn.abs() >= BRIEF_TURN {
                self.brief_first = if self.brief_turn < 0.0 { self.brief_first + 1 } else { self.brief_first.saturating_sub(1) };
                self.brief_turn = 0.0;
            }
        }
        // Sideways the columns follow the finger: one step per column width.
        if max_first > 0 {
            ui.scrolls_sideways(area);
            if ui.interact(area, ui.make_id(("brief_side", id)), Sense::HOVER).hovered {
                self.brief_side -= ui.input().scroll.x;
                let steps = (self.brief_side / colw).trunc();
                self.brief_side -= steps * colw;
                self.brief_first = self.brief_first.saturating_add_signed(steps as isize);
            }
        }
        if let Some(t) = self.scroll_top.take() {
            self.brief_first = t / rows;
        }
        if self.follow_cursor(ui) {
            let cc = self.cursor / rows;
            if cc < self.brief_first {
                self.brief_first = cc;
            } else if cc >= self.brief_first + vis {
                self.brief_first = cc + 1 - vis;
            }
        }
        self.brief_first = self.brief_first.min(max_first);
        self.top_idx = self.brief_first * rows;
        self.view_h = area.height();
        let mut evs = Vec::new();
        for col in self.brief_first..(self.brief_first + vis).min(ncols) {
            let x = area.left() + (col - self.brief_first) as f32 * colw;
            for r in 0..rows {
                let i = col * rows + r;
                if i >= n {
                    break;
                }
                let cell = Rect::from_min_size(pos(x, area.top() + r as f32 * row_h), vec2(colw - 2.0, row_h));
                let resp = ui.interact(cell, ui.make_id(("cell", id, self.list_gen, i)), Sense::CLICK_AND_DRAG.after_hold());
                self.paint_entry(ui, cell, i, (active, resp.hovered, true), icons);
                evs.push(Ev { i, clicked: resp.clicked, double: resp.double_clicked, drag: resp.drag_started, hovered: resp.hovered });
            }
        }
        self.mouse(ui, &evs, out);
    }

    /// Ctrl+Shift+F1: a grid of pictures; only visible ones are decoded, on a thread.
    /// The cursor has to come into view; a reread that asks for it while the user scrolls does not.
    fn follow_cursor(&mut self, ui: &Ui) -> bool {
        let inp = ui.input();
        let scrolls = inp.scroll != vec2(0.0, 0.0) && inp.pointer.is_some_and(|p| self.list_rect.contains(p));
        std::mem::take(&mut self.scroll_to_cursor) && !scrolls
    }

    fn list_thumbs(&mut self, ui: &mut Ui, id: usize, active: bool, icons: &mut Icons, out: &mut Vec<PanelAction>) {
        let (c, lay) = (theme::p(), theme::l());
        let box_s = THUMB as f32;
        let cell_h = box_s + lay.row_height + 12.0;
        let width = self.list_rect.width();
        let cols = ((width / (box_s + 24.0)).floor() as usize).max(1);
        let colw = width / cols as f32;
        let n = self.entries.len();
        let rows = n.div_ceil(cols);
        self.thumb_cols = cols;
        self.thumb_rows = ((ui.available_height() / cell_h) as usize).max(1);
        let mut sa = ScrollArea::vertical().id(&format!("thumbs{id}")).max_height(ui.available_height().max(cell_h));
        if let Some(t) = self.scroll_top.take() {
            sa = sa.offset((t / cols) as f32 * cell_h);
        }
        if self.follow_cursor(ui) {
            let top = (self.cursor / cols) as f32 * cell_h;
            sa = sa.keep_visible(top, top + cell_h);
        }
        let mut evs = Vec::new();
        let res = sa.show_rows(ui, cell_h, rows, |ui, range| {
            for row in range {
                let rr = ui.allocate(vec2(width, cell_h));
                for k in 0..cols {
                    let i = row * cols + k;
                    let Some(e) = self.entries.get(i) else { break };
                    let cell = Rect::from_min_size(pos(rr.left() + k as f32 * colw, rr.top()), vec2(colw - 4.0, cell_h - 4.0));
                    let resp = ui.interact(cell, ui.make_id(("thumb", id, self.list_gen, i)), Sense::CLICK_AND_DRAG.after_hold());
                    let p = ui.painter().clone();
                    if i == self.cursor {
                        cursor_fill(&p, cell, active, if active { c.panel_active } else { c.panel });
                    } else if resp.hovered {
                        p.rect(cell, lay.radius, c.cursor_inactive);
                    }
                    let frame = Rect::from_center_size(pos(cell.center().x, cell.top() + 6.0 + box_s / 2.0), vec2(box_s, box_s));
                    match self.own_icon(i) {
                        Some((img, Kind::Thumb)) => {
                            // Fit inside the square, keep the aspect ratio.
                            let (w, h) = (img.w as f32, img.h as f32);
                            let s = (box_s / w.max(h)).min(1.0);
                            p.image(Rect::from_center_size(frame.center(), vec2(w * s, h * s)), &img, if e.hidden { HIDDEN_ALPHA } else { 255 });
                        }
                        own => {
                            if let Some(img) = own.map(|p| p.0).or_else(|| icons.for_entry(e.is_dir, e.is_parent, e.lext())) {
                                p.image(Rect::from_center_size(frame.center(), vec2(48.0, 48.0)), &img, if e.hidden { HIDDEN_ALPHA } else { 255 });
                            }
                        }
                    }
                    let col = if e.marked { c.marked } else if i == self.cursor && active { c.cursor_text } else { Self::name_color(e) };
                    let full = e.label(true);
                    let tr_ = Rect::from_min_max(pos(cell.left() + 4.0, frame.bottom() + 2.0), pos(cell.right() - 4.0, cell.bottom()));
                    let tw = gfx::width(&p, &full).min(tr_.width());
                    gfx::text_elided(&p.with_clip(tr_), tr_.center().x - tw / 2.0, tr_.center().y, tr_.width(), &full, col);
                    evs.push(Ev { i, clicked: resp.clicked, double: resp.double_clicked, drag: resp.drag_started, hovered: resp.hovered });
                }
            }
        });
        self.top_idx = (res.offset / cell_h).round() as usize * cols;
        self.scroll_y = res.offset;
        self.view_h = res.viewport.height();
        self.mouse(ui, &evs, out);
    }
    /// Clicks, drags and right-button marking for the rows just drawn.
    fn mouse(&mut self, ui: &mut Ui, evs: &[Ev], out: &mut Vec<PanelAction>) {
        let inp = ui.input();
        let (ctrl, shift) = (inp.mods.ctrl, inp.mods.shift);
        let (l_down, r_press, r_down) = (inp.down[0], inp.pressed[1], inp.down[1]);
        let hovered = evs.iter().find(|e| e.hovered).map(|e| e.i);
        if !r_down {
            self.right_mark = None;
            self.right_hold = None;
            self.right_menu = false;
        }
        if !l_down {
            self.band = None;
        }
        for e in evs.iter().filter(|e| e.drag && !self.entries[e.i].is_parent) {
            // Left-button mode: dragging from an unmarked row draws a selection band.
            if self.left_mode && !self.entries[e.i].marked {
                self.band = Some(e.i);
            } else {
                out.push(PanelAction::DragStart(e.i));
            }
        }
        if let (Some(a), Some(b), true) = (self.band, hovered, l_down) {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            for (j, en) in self.entries.iter_mut().enumerate().filter(|(_, e)| !e.is_parent) {
                en.marked = (lo..=hi).contains(&j);
            }
            self.cursor = b;
        }
        if self.left_mode {
            if let Some(i) = hovered.filter(|_| r_press) {
                self.cursor = i;
                out.push(PanelAction::ContextMenu(i));
            }
        } else if let Some(i) = hovered.filter(|_| !self.right_menu) {
            if r_press {
                let state = !self.entries[i].marked;
                self.right_mark = Some(state);
                self.set_mark(i, state);
                self.cursor = i;
                // Held for half a second on the same row: context menu.
                self.right_hold = Some((i, Instant::now()));
                ui.repaint_handle().request_after(Duration::from_millis(520));
            } else if let (true, Some(state)) = (r_down, self.right_mark) {
                if self.right_hold.is_some_and(|(h, _)| h != i) {
                    self.right_hold = None;
                }
                match self.right_hold {
                    Some((h, t)) if t.elapsed() >= Duration::from_millis(500) => {
                        self.right_hold = None;
                        self.right_menu = true;
                        out.push(PanelAction::ContextMenu(h));
                    }
                    // An earlier frame (another repaint) must not eat the wake-up:
                    // ask again for the rest of the half second.
                    Some((_, t)) => ui.repaint_handle().request_after(Duration::from_millis(520).saturating_sub(t.elapsed())),
                    None => {
                        self.set_mark(i, state);
                        self.cursor = i;
                    }
                }
            }
        }
        let Some(e) = evs.iter().find(|e| e.clicked || e.double) else { return };
        let i = e.i;
        if e.double {
            self.cursor = i;
            out.push(PanelAction::Open);
            return;
        }
        if ctrl {
            self.cursor = i;
            self.toggle_mark();
        } else if shift {
            if self.left_mode {
                self.mark_all(false);
            }
            let (a, b) = if i >= self.cursor { (self.cursor, i) } else { (i, self.cursor) };
            for j in a..=b {
                self.set_mark(j, true);
            }
        } else if self.left_mode {
            // Left-button mode: a click selects just this item.
            self.mark_all(false);
            self.set_mark(i, true);
        }
        self.cursor = i;
    }
    /// Status line: own strip on its own background, text vertically centered.
    fn status(&self, ui: &mut Ui, r: Rect) {
        let c = theme::p();
        let p = ui.painter().with_clip(r);
        p.hline(r.left(), r.right(), r.top() + 0.5, 1.0, c.cursor_inactive);
        let (x, cy) = (r.left() + theme::l().cell_pad_x, r.center().y);
        if let Some(err) = &self.error {
            gfx::text_left(&p, x, cy, err, c.text);
            return;
        }
        if self.branch_job.is_some() {
            gfx::text_left(&p, x, cy, tr("branch_reading"), c.text_dim);
            return;
        }
        // Quick filter text first, in the accent so it is seen.
        let mut x = x;
        if let Some(q) = &self.quick {
            let r = gfx::text_left(&p, x, cy, &trf("quick_filter", &[q]), c.accent_text());
            x = r.right() + 12.0;
        }
        let (dirs, files, bytes, marked, mbytes) = self.entries.sums();
        let txt = if marked > 0 {
            trf("status_marked", &[&marked.to_string(), &fmt_kb(mbytes)])
        } else {
            trf("status", &[&dirs.to_string(), &files.to_string(), &fmt_kb(bytes)])
        };
        gfx::text_left(&p, x, cy, &txt, if marked > 0 { c.marked } else { c.text_dim });
    }
}

/// Drive button layout: (x offset, row, width) per root, wrapped at `width`.
/// Room for the \\ and .. buttons at the right of the path row.
const CRUMB_BTNS: f32 = 48.0;

/// Left-to-right flow that wraps: (x, row, width) per item. An item wider than
/// the whole row gets a row of its own, narrowed to fit.
pub fn flow(widths: &[f32], width: f32, gap: f32) -> Vec<(f32, usize, f32)> {
    let width = width.max(1.0);
    let (mut x, mut row) = (0.0, 0);
    widths
        .iter()
        .map(|&w| {
            let w = w.min(width);
            if x > 0.0 && x + w > width {
                x = 0.0;
                row += 1;
            }
            let slot = (x, row, w);
            x += w + gap;
            slot
        })
        .collect()
}

pub fn rows_of(slots: &[(f32, usize, f32)]) -> usize {
    slots.last().map_or(1, |s| s.1 + 1)
}

/// Cursor row background: solid accent, or (style `cursor_border`) an accent-tinted
/// fill. Never an outline. The inactive panel's cursor is a plain fill.
fn cursor_fill(p: &guirust::paint::Painter, r: Rect, active: bool, base: guirust::geom::Color) {
    let (c, lay) = (theme::p(), theme::l());
    if !active {
        p.rect(r, lay.radius_cursor, c.cursor_inactive);
    } else if lay.cursor_border > 0.0 {
        p.rect(r, lay.radius_cursor, theme::over(base, c.accent.with_alpha(72)));
    } else {
        p.rect(r, lay.radius_cursor, c.accent);
    }
}

#[cfg(test)]
mod load_tests {
    use super::*;

    #[test]
    fn metadata_values_sort_by_what_they_mean() {
        use std::cmp::Ordering::*;
        for (a, b, o) in [("track 2", "Track 10", Less), ("a", "B", Less), ("007", "7", Equal), ("x", "x1", Less), ("", "", Equal), ("é2", "é1", Greater)] {
            assert_eq!(natural(a, b), o, "{a} {b}");
        }
        let v = |s: &str, n| (s.to_string(), n);
        let (small, big, text) = (v("900 × 10", Some(9e3)), v("80 × 800", Some(64e3)), v("?", None));
        for (asc, o) in [(true, Less), (false, Greater)] {
            assert_eq!(by_value(Some(&small), Some(&big), asc), o);
            assert_eq!(by_value(Some(&big), Some(&text), asc), o);
            assert_eq!(by_value(Some(&small), None, asc), Less, "a file without the value is last both ways");
            assert_eq!(by_value(None, Some(&small), asc), Greater);
        }
        assert_eq!(by_value(None, None, true), Equal);
    }

    /// A listing of an extension shows only the columns it fills; a folder shows all.
    #[test]
    fn columns_nothing_fills_are_not_shown() {
        let dir = std::env::temp_dir();
        let mut p = Panel::new(dir.clone(), &crate::settings::Settings::load());
        let all = p.cols;
        let shown = |p: &Panel| std::array::from_fn::<_, 4, _>(|k| p.shown(k));
        let rows = |note: &str, size| Ok(vec![crate::plugin::VEntry { note: note.into(), size, ..crate::plugin::VEntry::folder("New connection...".into(), "x:a".into(), "") }]);
        p.load_virtual(Path::new("x:"), rows("<HOST>", 0), None).unwrap();
        assert_eq!(shown(&p), [false, all[1], false, false]);
        p.load_virtual(Path::new("x:"), Ok(Vec::new()), None).unwrap();
        assert_eq!(shown(&p), all, "an empty listing keeps its header");
        p.load(&dir, None).unwrap();
        assert_eq!(shown(&p), all);
    }

    /// A refresh while a slow first listing is on its way does not drop it.
    #[test]
    fn a_refresh_leaves_a_slow_listing_alone() {
        let dir = std::env::temp_dir().join(format!("sc_slowlist_{}", std::process::id()));
        fs::create_dir_all(dir.join("sub")).unwrap();
        let mut p = Panel::new(dir.clone(), &crate::settings::Settings::load());
        p.path = PathBuf::new();
        p.entries.clear();
        let (tx, rx) = std::sync::mpsc::channel();
        p.loading = Some(Loading { path: dir.clone(), focus: None, rx, count: Default::default(), stop: Default::default() });
        p.refresh();
        assert!(p.error.is_none());
        let (count, stop) = (Default::default(), AtomicBool::new(false));
        tx.send(Loaded::Dir(Ok(read_listing(fs::read_dir(&dir).unwrap(), &dir, true, (SortKey::Name, true, true), &count, &stop)))).unwrap();
        p.poll_load(&guirust::RepaintHandle::headless());
        assert_eq!(p.path, dir);
        assert!(p.entries.iter().any(|e| e.name == "sub"));
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod entry_tests {
    use super::*;

    fn entry(name: &str, is_dir: bool, brackets: bool) -> Entry {
        let fm = Fmt { brackets, bytes: true, date: "%Y".into(), dir: "<DIR>" };
        make_entry(name.into(), name.into(), is_dir, 10, None, "a".into(), &fm)
    }

    #[test]
    fn names_and_extensions() {
        let texts = |n: &str, dir, brackets| {
            let e = entry(n, dir, brackets);
            [e.disp(), e.ext(), e.lext(), &e.label(true)].map(str::to_string)
        };
        assert_eq!(texts("A.b.TXT", false, true), ["A.b", "TXT", "txt", "A.b.TXT"]);
        // Lowercase is longer than the name.
        assert_eq!(texts("İİ.JPG", false, true), ["İİ", "JPG", "jpg", "İİ.JPG"]);
        for n in [".profile", "none", "end."] {
            assert_eq!(texts(n, false, true), [n, "", "", n]);
        }
        assert_eq!(texts("dir.d", true, true), ["[dir.d]", "", "", "[dir.d]"]);
        assert_eq!(texts("dir.d", true, false), ["dir.d", "", "", "dir.d"]);
        let mut e = entry("x.txt", false, true);
        e.shown = Some("sub/x".into());
        assert_eq!(e.label(true), "sub/x.txt");
    }

    /// The status line's sums follow every change of the rows.
    #[test]
    fn sums_follow_the_rows() {
        let fm = Fmt { brackets: true, bytes: true, date: "%Y".into(), dir: "<DIR>" };
        let mut v: Entries = vec![parent_entry(Path::new("/"), &fm), entry("d", true, true), entry("a.txt", false, true), entry("b", false, true)].into();
        v[1].size = 0;
        assert_eq!(v.sums(), (1, 2, 20, 0, 0));
        v[2].marked = true;
        assert_eq!(v.sums(), (1, 2, 20, 1, 10));
        // A counted folder adds to the marked bytes only.
        v.iter_mut().filter(|e| e.is_dir && !e.is_parent).for_each(|e| (e.size, e.marked) = (5, true));
        assert_eq!(v.sums(), (1, 2, 20, 2, 15));
        v.pop();
        assert_eq!(v.sums(), (1, 1, 10, 2, 15));
        v = Vec::new().into();
        assert_eq!(v.sums(), (0, 0, 0, 0, 0));
    }
}

#[cfg(test)]
mod touch_tests {
    use super::*;
    use guirust::testing::Harness;

    /// One finger, landed on a row in the middle of the first panel's list, goes by `by`.
    fn pan(h: &mut Harness<crate::App>, by: guirust::geom::Vec2) {
        let c = h.app.panels[0].list_rect.center();
        h.finger_down(1, c);
        for i in 1..=10 {
            h.finger_move(1, c + by * (i as f32 / 10.0));
        }
        // Rests before it is lifted: no momentum.
        h.wait(std::time::Duration::from_millis(300));
        h.finger_up(1, c + by);
        h.step();
    }

    /// The folder changes while the list is scrolled away from the cursor: it stays where it is.
    #[test]
    fn a_reread_keeps_the_scroll_position() {
        crate::INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sc_reread_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..200 {
            fs::write(dir.join(format!("{i:03}.txt")), b"").unwrap();
        }
        let mut h = Harness::new(crate::App::new(), (900.0, 600.0));
        h.step();
        h.app.panels[0].load(&dir, None).unwrap();
        h.app.panels[0].set_view(View::Full);
        h.step();
        h.app.panels[0].scroll_top = Some(100);
        h.app.panels[0].top_idx = 100;
        // The folder watch may reread before the next frame.
        h.app.panels[0].refresh();
        h.step();
        h.step();
        let at = h.app.panels[0].scroll_y;
        assert!(at > 0.0 && h.app.panels[0].cursor == 0);
        fs::write(dir.join("zzz.txt"), b"").unwrap();
        h.app.panels[0].refresh();
        h.step();
        h.step();
        assert!(h.app.panels[0].entries.iter().any(|e| e.name == "zzz.txt"));
        assert_eq!(h.app.panels[0].scroll_y, at);
        // A focus asked for is still scrolled to.
        h.app.panels[0].load(&dir, Some("005.txt")).unwrap();
        // Another reread before it is drawn does not drop it.
        h.app.panels[0].refresh();
        h.step();
        h.step();
        assert!(h.app.panels[0].scroll_y < at);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A finger on a row scrolls the list, sideways too; the brief view turns by whole
    /// columns. Only a held finger drags the file.
    #[test]
    fn a_finger_scrolls_and_a_held_one_drags() {
        crate::INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sc_sideways_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for i in 0..400 {
            fs::write(dir.join(format!("{i:03}{}.txt", "x".repeat(if i == 0 { 150 } else { 10 }))), b"").unwrap();
        }
        let mut h = Harness::new(crate::App::new(), (560.0, 600.0));
        h.step();
        let _ = h.app.panels[0].load(&dir, None);
        for _ in 0..200 {
            h.step();
            if h.app.panels[0].entries.len() > 400 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(h.app.panels[0].entries.len() >= 400);

        h.app.panels[0].set_view(View::Full);
        h.step();
        h.step();
        let p = &mut h.app.panels[0];
        // Columns at their full width, wider than the panel.
        assert!(p.content_w(p.list_rect.width()) > p.list_rect.width(), "the list is wide enough to scroll");
        p.hoff = 0.0;
        pan(&mut h, vec2(-60.0, 0.0));
        assert!(h.app.panels[0].hoff > 20.0, "full view: {}", h.app.panels[0].hoff);
        h.app.panels[0].scroll_top = Some(0);
        h.step();
        let top = h.app.panels[0].scroll_y;
        pan(&mut h, vec2(0.0, -100.0));
        assert!(h.app.panels[0].scroll_y > top + 50.0, "down the list");
        assert!(h.app.drag.is_none(), "a moving finger drags no file");

        let c = h.app.panels[0].list_rect.center();
        h.finger_down(1, c);
        h.wait(std::time::Duration::from_millis(500));
        h.finger_move(1, c + vec2(0.0, 20.0));
        h.finger_move(1, c + vec2(0.0, 40.0));
        assert!(h.app.drag.is_some(), "a held finger drags the file");
        h.finger_lost(1);
        h.step();
        h.app.drag = None;

        // In the first column: a reread by the folder watcher moves nothing.
        h.app.panels[0].cursor = 0;
        h.app.panels[0].set_view(View::Brief);
        h.step();
        h.step();
        h.app.panels[0].brief_first = 0;
        pan(&mut h, vec2(-20.0, 0.0));
        assert_eq!(h.app.panels[0].brief_first, 0, "less than a column");
        let w = h.app.panels[0].list_rect.width();
        pan(&mut h, vec2(-w, 0.0));
        assert!(h.app.panels[0].brief_first > 0, "brief view");
        h.app.panels[0].brief_first = 0;
        pan(&mut h, vec2(0.0, -100.0));
        assert!((1..=3).contains(&h.app.panels[0].brief_first), "{} columns", h.app.panels[0].brief_first);
        h.app.panels[0].brief_first = 0;
        h.move_to(c);
        // As a reread that arrives in the same frame.
        h.app.panels[0].scroll_to_cursor = true;
        h.scroll(-60.0);
        assert_eq!(h.app.panels[0].brief_first, 1, "a notch, a column");
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod big_tests {
    /// Time to read a big folder: BIG_DIR=<folder> cargo test --release big_listing -- --ignored --nocapture
    #[test]
    #[ignore]
    fn big_listing() {
        let dir = std::path::PathBuf::from(std::env::var("BIG_DIR").unwrap());
        let (c, s) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicBool::new(false));
        let t = std::time::Instant::now();
        let (v, _) = super::read_listing(std::fs::read_dir(&dir).unwrap(), &dir, true, (super::SortKey::Name, true, true), &c, &s);
        eprintln!("{} entries in {:?}", v.len(), t.elapsed());
        let mut h = guirust::testing::Harness::new(crate::App::new(), (1280.0, 820.0));
        h.step();
        h.app.panels[0].load(&dir, None).unwrap();
        let t = std::time::Instant::now();
        h.step();
        eprintln!("first frame {:?}", t.elapsed());
        let t = std::time::Instant::now();
        (0..100).for_each(|_| h.named(guirust::keyboard::NamedKey::ArrowDown));
        eprintln!("a step of the cursor {:?}", t.elapsed() / 100);
    }

    #[test]
    fn changes_from_outside_show_up() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("sc_follow_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["a", "b", "c", "d"] {
            std::fs::write(dir.join(n), "x").unwrap();
        }
        let mut h = guirust::testing::Harness::new(crate::App::new(), (1000.0, 600.0));
        h.app.panels[0].load(&dir, None).unwrap();
        h.step();
        let c = h.app.panels[0].entries.iter().position(|e| e.name == "c").unwrap();
        h.app.panels[0].cursor = c;
        h.app.panels[0].entries[c + 1].marked = true;
        std::thread::sleep(Duration::from_millis(400));
        let wait = |h: &mut guirust::testing::Harness<crate::App>, ok: &dyn Fn(&Panel) -> bool| {
            let t = Instant::now();
            while !ok(&h.app.panels[0]) {
                assert!(t.elapsed().as_secs() < 10, "{:?}", h.app.panels[0].entries.iter().map(|e| &e.name).collect::<Vec<_>>());
                std::thread::sleep(Duration::from_millis(20));
                h.step();
            }
        };
        let has = |p: &Panel, n: &str| p.entries.iter().any(|e| e.name == n);
        std::fs::write(dir.join("aa"), "new").unwrap();
        wait(&mut h, &|p| has(p, "aa"));
        let p = &h.app.panels[0];
        assert!(p.current().unwrap().name == "c" && p.marked_paths() == [dir.join("d")], "the cursor and the marks stay");
        // The item under the cursor goes: the next one takes its place.
        std::fs::remove_file(dir.join("c")).unwrap();
        wait(&mut h, &|p| !has(p, "c"));
        assert_eq!(h.app.panels[0].current().unwrap().name, "d");
        std::fs::remove_dir_all(&dir).unwrap();
        wait(&mut h, &|p| p.path != dir);
    }
}
