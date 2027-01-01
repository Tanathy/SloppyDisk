#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod archive;
mod attrs;
mod cache;
mod chrome;
mod columns;
mod comments;
#[cfg_attr(windows, path = "shellmenu_windows.rs")]
#[cfg_attr(not(windows), path = "shellmenu_linux.rs")]
mod shellmenu;
#[cfg(test)]
mod shots;
mod speedtest;
mod copy;
mod discover;
mod extensions;
mod filecolor;
mod find;
mod drives;
#[cfg(test)]
mod gallery;
mod gfx;
mod hotlist;
mod i18n;
mod iconcache;
mod icons;
mod jobs;
mod keys;
mod locks;
mod multirename;
mod ops;
mod panel;
mod peek;
mod pics;
mod plugin;
mod presets;
mod plugins;
mod remote;
mod rules_ui;
mod settings;
mod shortcut;
mod tabs;
mod theme;
mod toolbar;
mod tree;
mod update;
mod util;
mod vault;
mod views;
// The icon pixels are shared with build.rs (the exe's resource icon).
include!("appicon.rs");
mod volume;
mod watch;

use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::input::Input;
use guirust::ui::{Layer, Order, ScrollArea, TextEdit, Ui, Window};
use guirust::keyboard::{Key, NamedKey};
use guirust::Frame;
use i18n::{tr, trf};
use ops::JobKind;
use sc_api::{look, ViewKind};
use panel::{Filter, Panel, PanelAction, SortKey, View};
use settings::Settings;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The drive bar: drive letters, then the extensions' roots (devices, servers...).
fn all_roots() -> Vec<(String, PathBuf)> {
    util::roots().into_iter().chain(plugin::roots()).collect()
}

fn main() -> Result<(), guirust::Error> {
    util::create_app_dirs();
    update::startup();
    drives::watch(plugin::notify);
    let opts = guirust::Options {
        title: util::APP_NAME.into(),
        app_id: Some("sloppydisk".into()),
        size: (1280.0, 820.0),
        min_size: Some((720.0, 420.0)),
        // Our own title bar and border (chrome.rs) so the frame follows the style.
        decorations: false,
        icon: Some(icon_64()),
        // Closing asks first while background jobs run (App::request_quit).
        confirm_close: true,
        ..Default::default()
    };
    // A folder or file to start at, as the desktop passes it.
    let start = std::env::args().nth(1);
    guirust::run(opts, move |_| {
        let mut app = App::new();
        update::set_period(app.settings.update_days);
        update::auto();
        if let Some(s) = start {
            #[cfg(not(windows))]
            let s = util::path_of(&s).map_or(s, |p| p.to_string_lossy().into_owned());
            app.go_to(&std::env::current_dir().unwrap_or_default().join(s).to_string_lossy());
        }
        app
    })
}

/// Tests: dialogs draw in the main window, where the harness sends its keys.
#[cfg(test)]
static INLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Dialogs in their own OS windows.
pub fn detached() -> bool {
    #[cfg(test)]
    return !INLINE.load(std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    true
}

/// What a job could not do.
struct Summary {
    /// Items not done, with the reason.
    report: Vec<(PathBuf, String)>,
    /// The programs that hold them, and the one being closed.
    holders: Vec<locks::Program>,
    closing: Option<(String, std::sync::mpsc::Receiver<std::io::Result<()>>)>,
    /// The sources they belong to, and how to run those again.
    failed: Vec<PathBuf>,
    redo: jobs::Redo,
}

#[derive(Clone, Copy, PartialEq)]
enum Cmd {
    QuickView,
    View,
    Edit,
    Copy,
    Move,
    Mkdir,
    Delete,
    Rename,
    Refresh,
    ToggleHidden,
    GoTo,
    Swap,
    Prefs,
    About,
    CheckUpdates,
    Terminal,
    NewTab,
    CloseTab,
    MarkAll,
    UnmarkAll,
    InvertMarks,
    Attributes,
    /// To the marked items, in the other panel's folder.
    Shortcut,
    /// Ctrl+Z: edits the comment of the file; Ctrl+Shift+F2: their column.
    Comment,
    Comments,
    /// Marks what is newer or only in one panel; true: hides what both have.
    Compare(bool),
    Sort(SortKey),
    /// Custom column view of an extension (index in `plugin::all()`).
    CustomColumn(usize),
    /// The window with every column to choose from.
    Columns,
    /// A saved view: of `Settings::views`.
    SavedView(usize),
    SaveView,
    DropView(usize),
    /// Native extension command: (index in `plugin::all()`, command index).
    Plugin(usize, usize),
    Pack,
    /// Alt+Shift+F5: pack and delete the originals.
    PackMove,
    Unpack,
    Test,
    Quit,
    Open,
    /// Alt+F1 / Alt+F2: drive list for the left (0) or right (1) panel.
    DriveMenu(usize),
    Find,
    LineHistory,
    Tree,
    Back,
    Forward,
    DirHistory,
    NewFile,
    CopySame,
    MkdirTarget,
    /// Shift+F8: the other delete mode (direct vs. recycle bin).
    DeleteAlt,
    ContextMenu,
    Brief,
    Full,
    Thumbs,
    /// Ctrl+F8: folder tree in the active panel.
    TreePanel,
    /// Ctrl+Shift+F8: a common folder tree, one for each panel, none.
    Trees,
    /// The button bar down the left side.
    SideBar,
    /// The panels above each other.
    Stacked,
    /// Ctrl+Shift+Q.
    QuickWindow,
    OnlyMarked,
    /// Alt+Enter.
    Properties,
    FilterAll,
    FilterPrograms,
    FilterCustom,
    Parent,
    OpenDir,
    /// Ctrl+Left / Ctrl+Right: show a folder in the left (0) or right (1) panel.
    OpenIn(usize),
    /// Ctrl+B; with true (Ctrl+Shift+B) only the selected folders.
    Branch(bool),
    Hotlist,
    Target,
    CalcSpace,
    MultiRename,
    PathToLine,
    /// Ctrl+S; with true (Ctrl+Shift+S) the last filter again.
    QuickFilter(bool),
    NewTabBg,
    CloseOtherTabs,
    CycleTab(isize),
    /// Ctrl+Up; with true (Ctrl+Shift+Up) in the other panel.
    TabUnder(bool),
    TabList,
    SwapTabs,
    ClipCopy,
    CopyText(CopyText),
    RunStay,
    ClipCut,
    ClipPaste,
    /// Ctrl+Enter; with true (Ctrl+Shift+Enter) with the full path.
    NameToLine(bool),
    PrevLine,
    DirSizes,
    SaveSel,
    LoadSel,
}

/// Rebindable actions: (settings id, label key, command, default keys).
const ACTIONS: [(&str, &str, Cmd, &str); 101] = [
    ("refresh", "refresh", Cmd::Refresh, "Ctrl+R; F2"),
    ("quick_view", "quick_view", Cmd::QuickView, "Ctrl+Q"),
    ("quick_window", "quick_window", Cmd::QuickWindow, "Ctrl+Shift+Q"),
    ("view", "view", Cmd::View, "F3"),
    ("edit", "edit", Cmd::Edit, "F4"),
    ("copy", "copy", Cmd::Copy, "F5"),
    ("move", "move", Cmd::Move, "F6"),
    ("rename", "rename", Cmd::Rename, "Shift+F6"),
    ("mkdir", "new_folder", Cmd::Mkdir, "F7"),
    ("delete", "delete", Cmd::Delete, "F8; Delete"),
    ("delete_alt", "delete_alt", Cmd::DeleteAlt, "Shift+F8; Shift+Delete"),
    ("pack", "pack", Cmd::Pack, "Alt+F5"),
    ("pack_move", "pack_move", Cmd::PackMove, "Alt+Shift+F5"),
    ("unpack", "unpack", Cmd::Unpack, "Alt+F9; Alt+F6"),
    ("test", "test_archive", Cmd::Test, "Alt+Shift+F9"),
    ("quit", "quit", Cmd::Quit, "Alt+F4"),
    // Enter opens through the list itself; the id is for menus and buttons.
    ("open", "open", Cmd::Open, "Enter"),
    ("run_stay", "run_stay", Cmd::RunStay, "Shift+Enter"),
    ("drive_left", "drive_left", Cmd::DriveMenu(0), "Alt+F1"),
    ("drive_right", "drive_right", Cmd::DriveMenu(1), "Alt+F2"),
    ("find", "find", Cmd::Find, "Alt+F7"),
    ("cmd_history", "cmd_history", Cmd::LineHistory, "Alt+F8; Ctrl+Down"),
    ("tree", "tree", Cmd::Tree, "Alt+F10"),
    ("back", "back", Cmd::Back, "Alt+Left"),
    ("forward", "forward", Cmd::Forward, "Alt+Right"),
    ("dir_history", "dir_history", Cmd::DirHistory, "Alt+Down"),
    ("new_file", "new_file", Cmd::NewFile, "Shift+F4"),
    ("copy_same", "copy_same", Cmd::CopySame, "Shift+F5"),
    ("mkdir_target", "mkdir_target", Cmd::MkdirTarget, "Shift+F7"),
    ("context_menu", "context_menu", Cmd::ContextMenu, "Shift+F10"),
    ("brief", "brief", Cmd::Brief, "Ctrl+F1"),
    ("full", "full", Cmd::Full, "Ctrl+F2"),
    ("thumbs", "thumbs", Cmd::Thumbs, "Ctrl+Shift+F1"),
    ("tree_panel", "tree_panel", Cmd::TreePanel, "Ctrl+F8"),
    ("trees", "trees", Cmd::Trees, "Ctrl+Shift+F8"),
    ("side_bar", "side_bar", Cmd::SideBar, ""),
    ("columns", "col_settings", Cmd::Columns, ""),
    ("save_view", "col_save_view", Cmd::SaveView, ""),
    ("stacked", "stacked", Cmd::Stacked, ""),
    ("properties", "properties", Cmd::Properties, "Alt+Enter"),
    ("attributes", "attributes", Cmd::Attributes, ""),
    ("shortcut", "shortcut", Cmd::Shortcut, "Ctrl+Shift+F5"),
    ("comment", "comment_edit", Cmd::Comment, "Ctrl+Z"),
    ("comments", "comments_show", Cmd::Comments, "Ctrl+Shift+F2"),
    ("sort_name", "sort_name", Cmd::Sort(SortKey::Name), "Ctrl+F3"),
    ("sort_ext", "sort_ext", Cmd::Sort(SortKey::Ext), "Ctrl+F4"),
    ("sort_date", "sort_date", Cmd::Sort(SortKey::Modified), "Ctrl+F5"),
    ("sort_size", "sort_size", Cmd::Sort(SortKey::Size), "Ctrl+F6"),
    ("unsorted", "unsorted", Cmd::Sort(SortKey::Unsorted), "Ctrl+F7"),
    ("filter_all", "filter_all", Cmd::FilterAll, "Ctrl+F10"),
    ("filter_programs", "filter_programs", Cmd::FilterPrograms, "Ctrl+F11"),
    ("filter_custom", "filter_custom", Cmd::FilterCustom, "Ctrl+F12"),
    ("only_marked", "only_marked", Cmd::OnlyMarked, ""),
    ("parent", "parent_dir", Cmd::Parent, "Ctrl+PageUp"),
    ("open_dir", "open_dir", Cmd::OpenDir, "Ctrl+PageDown"),
    ("open_left", "open_left", Cmd::OpenIn(0), "Ctrl+Left"),
    ("open_right", "open_right", Cmd::OpenIn(1), "Ctrl+Right"),
    ("branch", "branch", Cmd::Branch(false), "Ctrl+B"),
    ("branch_selected", "branch_selected", Cmd::Branch(true), "Ctrl+Shift+B"),
    ("hotlist", "hotlist", Cmd::Hotlist, "Ctrl+D"),
    ("target", "to_target", Cmd::Target, "Ctrl+I"),
    ("calc_space", "calc_space", Cmd::CalcSpace, "Ctrl+L"),
    ("multi_rename", "multi_rename", Cmd::MultiRename, "Ctrl+M"),
    ("path_to_cmd", "path_to_cmd", Cmd::PathToLine, "Ctrl+P"),
    ("quick_filter", "quick_filter_cmd", Cmd::QuickFilter(false), "Ctrl+S"),
    ("quick_filter_last", "quick_filter_last", Cmd::QuickFilter(true), "Ctrl+Shift+S"),
    ("new_tab", "new_tab", Cmd::NewTab, "Ctrl+T"),
    ("new_tab_bg", "new_tab_bg", Cmd::NewTabBg, "Ctrl+Shift+T"),
    ("close_tab", "close_tab", Cmd::CloseTab, "Ctrl+W"),
    ("close_other_tabs", "close_other_tabs", Cmd::CloseOtherTabs, "Ctrl+Shift+W"),
    ("next_tab", "next_tab", Cmd::CycleTab(1), "Ctrl+Tab"),
    ("prev_tab", "prev_tab", Cmd::CycleTab(-1), "Ctrl+Shift+Tab"),
    ("tab_under", "tab_under", Cmd::TabUnder(false), "Ctrl+Up"),
    ("tab_under_other", "tab_under_other", Cmd::TabUnder(true), "Ctrl+Shift+Up"),
    ("tab_list", "tab_list", Cmd::TabList, "Ctrl+Shift+A"),
    ("swap", "swap", Cmd::Swap, "Ctrl+U"),
    ("swap_tabs", "swap_tabs", Cmd::SwapTabs, "Ctrl+Shift+U"),
    ("clip_copy", "clip_copy", Cmd::ClipCopy, "Ctrl+C"),
    ("clip_cut", "clip_cut", Cmd::ClipCut, "Ctrl+X"),
    ("clip_paste", "clip_paste", Cmd::ClipPaste, "Ctrl+V"),
    ("copy_names", "copy_names", Cmd::CopyText(CopyText::Names), ""),
    ("copy_paths", "copy_paths", Cmd::CopyText(CopyText::Paths), ""),
    ("copy_details", "copy_details", Cmd::CopyText(CopyText::Details), ""),
    ("copy_source_path", "copy_source_path", Cmd::CopyText(CopyText::Folder), ""),
    ("name_to_cmd", "name_to_cmd", Cmd::NameToLine(false), "Ctrl+Enter"),
    ("path_name_to_cmd", "path_name_to_cmd", Cmd::NameToLine(true), "Ctrl+Shift+Enter"),
    ("prev_cmd", "prev_cmd", Cmd::PrevLine, "Ctrl+E"),
    ("dir_sizes", "dir_sizes", Cmd::DirSizes, "Alt+Shift+Enter"),
    ("toggle_hidden", "show_hidden", Cmd::ToggleHidden, "Ctrl+H"),
    ("mark_all", "mark_all", Cmd::MarkAll, "Ctrl+A; Ctrl+Plus"),
    ("unmark_all", "unmark_all", Cmd::UnmarkAll, "Ctrl+Minus"),
    ("invert_marks", "invert_marks", Cmd::InvertMarks, ""),
    ("compare_panels", "compare_panels", Cmd::Compare(false), "Shift+F2"),
    ("compare_hide", "compare_hide", Cmd::Compare(true), ""),
    ("save_selection", "save_selection", Cmd::SaveSel, ""),
    ("load_selection", "load_selection", Cmd::LoadSel, ""),
    ("goto", "go_to", Cmd::GoTo, "Ctrl+G"),
    ("terminal", "terminal", Cmd::Terminal, ""),
    ("prefs", "preferences", Cmd::Prefs, "F9"),
    ("about", "pref_about", Cmd::About, ""),
    ("check_updates", "about_check", Cmd::CheckUpdates, ""),
];
/// Shortcut categories (Preferences → Shortcuts): title key and `ACTIONS` ids, in order.
/// Every action is in exactly one (see the test).
/// Index of the About page in the Preferences tabs.
const ABOUT_TAB: usize = 8;

const KEY_CATEGORIES: [(&str, &[&str]); 9] = [
    ("kc_files", &["open", "run_stay", "view", "edit", "copy", "copy_same", "move", "rename", "multi_rename", "new_file", "mkdir", "mkdir_target", "delete", "delete_alt", "properties", "attributes", "shortcut", "comment"]),
    ("kc_archive", &["pack", "pack_move", "unpack", "test"]),
    ("kc_clipboard", &["clip_copy", "clip_cut", "clip_paste", "copy_names", "copy_paths", "copy_details", "copy_source_path"]),
    ("kc_mark", &["mark_all", "unmark_all", "invert_marks", "compare_panels", "compare_hide", "save_selection", "load_selection", "calc_space", "dir_sizes"]),
    ("kc_nav", &["refresh", "parent", "open_dir", "back", "forward", "dir_history", "hotlist", "goto", "drive_left", "drive_right", "open_left", "open_right", "target", "swap", "find", "tree", "branch", "branch_selected"]),
    ("kc_view", &["quick_view", "quick_window", "brief", "full", "comments", "thumbs", "columns", "save_view", "tree_panel", "trees", "side_bar", "stacked", "sort_name", "sort_ext", "sort_date", "sort_size", "unsorted", "filter_all", "filter_programs", "filter_custom", "only_marked", "quick_filter", "quick_filter_last", "toggle_hidden"]),
    ("kc_tabs", &["new_tab", "new_tab_bg", "close_tab", "close_other_tabs", "next_tab", "prev_tab", "tab_under", "tab_under_other", "tab_list", "swap_tabs"]),
    ("kc_cmdline", &["cmd_history", "prev_cmd", "path_to_cmd", "name_to_cmd", "path_name_to_cmd", "terminal"]),
    ("kc_app", &["context_menu", "prefs", "about", "check_updates", "quit"]),
];

/// The menu bar, then the lists its entries open. An entry is an `ACTIONS` id, "" a line,
/// `>` a list further down, `*` what is there only at run time (`App::menu_list`).
const MENUS: [(&str, &[&str]); 11] = [
    ("m_files", &["new_file", "mkdir", "", "open", "run_stay", "view", "edit", "", "copy", "copy_same", "move", "rename", "multi_rename", "shortcut", "", "delete", "delete_alt", "", ">kc_archive", "", "properties", "attributes", "comment", "", "quit"]),
    ("m_edit", &["clip_cut", "clip_copy", "clip_paste", "", "copy_names", "copy_paths", "copy_details", "copy_source_path"]),
    ("m_mark", &["mark_all", "unmark_all", "invert_marks", "", "compare_panels", "compare_hide", "", "save_selection", "load_selection", "", "calc_space", "dir_sizes"]),
    ("m_go", &["back", "forward", "parent", "", "goto", "hotlist", "dir_history", "tree", "", "drive_left", "drive_right", "", "target", "swap", "", ">m_tabs"]),
    ("m_show", &["full", "brief", "thumbs", "comments", "*columns", "columns", "", ">m_sort", ">m_filter", "", "quick_view", "quick_window", "tree_panel", "trees", "stacked", "side_bar", "", "toggle_hidden", "branch", "branch_selected", "refresh", "", "*views", "save_view", "*drop"]),
    ("m_tools", &["find", "cmd_history", "terminal", "", "*extensions", "", "prefs"]),
    ("m_help", &["check_updates", "about"]),
    ("kc_archive", &["pack", "pack_move", "unpack", "test"]),
    ("m_tabs", &["new_tab", "new_tab_bg", "close_tab", "close_other_tabs", "", "next_tab", "prev_tab", "tab_list", "swap_tabs"]),
    ("m_sort", &["sort_name", "sort_ext", "sort_date", "sort_size", "unsorted"]),
    ("m_filter", &["filter_all", "filter_programs", "filter_custom", "only_marked", "", "quick_filter"]),
];
/// How many of them are on the bar.
const MENU_BAR: usize = 7;
/// Those whose entries show whether they are on.
const MENUS_CHECKED: [&str; 3] = ["m_show", "m_sort", "m_filter"];
/// Groups of extension commands (`group` of `extension.ini`) with a name in every language.
const GROUPS: [(&str, &str); 3] = [("files", "kc_files"), ("network", "group_network"), ("disk", "group_disk")];
/// An extension with more commands than this has them in a list of its own.
const GROUP_INLINE: usize = 2;

/// Effective bindings per ACTIONS index: the user's override or the default.
fn build_keymap(s: &Settings) -> Vec<Vec<keys::Combo>> {
    ACTIONS.iter().map(|(id, _, _, def)| keys::parse_list(s.key(id).unwrap_or(def))).collect()
}

enum Modal {
    None,
    /// `opts`: the dialog's "Only these", verification and link choices (rename is
    /// taken from the target field on OK).
    Transfer { kind: JobKind, sources: Vec<PathBuf>, dest: String, opts: copy::Opts },
    /// `trash`: to the recycle bin, else deleted directly.
    Delete { sources: Vec<PathBuf>, trash: bool },
    /// New folder in panel `side` (Shift+F7: the target panel).
    Mkdir { name: String, side: usize },
    CopySame { from: PathBuf, name: String },
    NewFile { name: String },
    /// Ctrl+F12: user-defined file filter.
    Filter { mask: String },
    /// Save / load the selection to / from a text file.
    SelFile { save: bool, path: String },
    /// A list to choose from (drives, history, hotlist, context menu...).
    Pick { title: String, items: Vec<(String, PickAct)>, sel: usize, letters: bool },
    Rename { from: PathBuf, name: String },
    GoTo { path: String },
    /// Num+ / Num-: (un)mark by wildcard mask.
    SelectGroup { on: bool, dirs: bool, mask: String },
    Pack { sources: Vec<PathBuf>, dir: String, name: String, format: String, level: u32, password: String, move_files: bool, vol: VolInput },
    Unpack { archives: Vec<PathBuf>, dest: String, password: String, subfolder: bool },
    Password { side: usize, pw: String },
    /// Button properties; `at` = index to replace, or insert position when `new`.
    /// `side`: of the side bar.
    BarButton { side: bool, at: usize, new: bool, b: toolbar::Button },
    BarImport { side: bool, path: String },
    Hotlist { list: Vec<hotlist::Hot>, sel: usize },
    /// Exit asked while `n` background jobs run.
    Quit { n: usize },
    /// Name for the metadata columns of panel `side`.
    SaveView { name: String },
    TabName { side: usize, tab: usize, name: String },
    Attributes(attrs::Form),
    Comment { path: PathBuf, text: String },
    /// Every column to choose from for panel `side`; `made`: the search and the list of
    /// columns `rows` were made of.
    Columns { side: usize, query: String, sel: usize, rows: Vec<ColRow>, made: Option<(String, u64)> },
    /// The vault's master password, asked when an extension needs its secrets.
    Vault { pw: String, err: String },
}

#[derive(Clone, Debug, PartialEq)]
enum ColRow {
    Group(String),
    /// Ext, Size, Modified, Attr.
    Standard(usize),
    /// An extension's: key, label, group.
    Field(sc_api::Field),
}

const STANDARD_COLS: [&str; 4] = ["ext", "size", "modified", "attr"];

/// The rows of the columns window: what the search finds, best first; without one the
/// standard columns, the `chosen` ones and the rest by group.
fn column_rows(query: &str, list: Option<&columns::Catalogue>, chosen: &[String]) -> Vec<ColRow> {
    let fields = list.map_or(&[][..], |c| &c.fields);
    if !query.trim().is_empty() {
        let mut std: Vec<_> = (0..4).filter_map(|k| Some((columns::matches(query, tr(STANDARD_COLS[k]))?, k))).collect();
        std.sort_unstable();
        let found = list.map(|c| c.search(query)).unwrap_or_default();
        return std.into_iter().map(|s| ColRow::Standard(s.1)).chain(found.into_iter().map(|i| ColRow::Field(fields[i].clone()))).collect();
    }
    let mut rows: Vec<ColRow> = (0..4).map(ColRow::Standard).collect();
    // A chosen one nobody knows now (its extension is off) can still be taken off.
    let of = |k: &String| fields.iter().find(|f| f.key == *k).cloned().unwrap_or_else(|| sc_api::Field { key: k.clone(), label: columns::label(k), group: String::new() });
    rows.extend(chosen.iter().map(|k| ColRow::Field(of(k))));
    let mut groups: Vec<&str> = Vec::new();
    for f in fields {
        if !groups.contains(&f.group.as_str()) {
            groups.push(&f.group);
        }
    }
    for g in groups {
        let mut of: Vec<_> = fields.iter().filter(|f| f.group == g && !chosen.contains(&f.key)).collect();
        of.sort_by_key(|f| f.label.to_lowercase());
        if !of.is_empty() {
            rows.push(ColRow::Group(g.to_string()));
            rows.extend(of.into_iter().map(|f| ColRow::Field(f.clone())));
        }
    }
    rows
}

/// Preferences: how the extensions' secrets are encrypted (DPAPI or a master password).
fn vault_section(ui: &mut Ui, lw: f32, pw: &mut [String; 2], msg: &mut String) {
    let (locked, master) = vault::state();
    look::section(ui, tr("sec_vault"), |ui| {
        ui.form_row(tr("vault_mode"), lw, |ui| {
            look::value(ui, if locked { tr("vault_locked") } else if master { tr("vault_mode_master") } else if sc_vault::DPAPI { tr("vault_mode_dpapi") } else { tr("vault_need_master") });
        });
        if locked {
            ui.form_row("", lw, |ui| {
                if ui.button(tr("vault_unlock")).clicked {
                    vault::ask();
                }
            });
        } else {
            for (i, key) in ["vault_new_master", "vault_new_master2"].into_iter().enumerate() {
                ui.form_row(tr(key), lw, |ui| {
                    let w = ui.available_width();
                    TextEdit::new(&mut pw[i]).id(ui.make_id(("vault_new", i))).password(true).width(w).show(ui);
                });
            }
            ui.form_row("", lw, |ui| {
                ui.horizontal(|ui| {
                    let r = if ui.button(tr("vault_set_master")).clicked {
                        if pw[0].is_empty() || pw[0] != pw[1] {
                            Some(Err(tr("vault_mismatch").to_string()))
                        } else {
                            Some(vault::set_master(Some(std::mem::take(&mut pw[0]))))
                        }
                    } else if master && sc_vault::DPAPI && ui.button(tr("vault_use_dpapi")).clicked {
                        Some(vault::set_master(None))
                    } else {
                        None
                    };
                    if let Some(r) = r {
                        pw[1].clear();
                        *msg = r.err().unwrap_or_else(|| tr("vault_saved").into());
                    }
                });
            });
        }
        if !msg.is_empty() {
            ui.form_row("", lw, |ui| ui.label_wrapped(msg));
        }
    });
}

/// What was clicked in the menu bar: to run, or to pin to a button bar.
#[derive(Default)]
struct MenuOut {
    run: Option<Cmd>,
    pin: Option<Cmd>,
}

/// What choosing a `Modal::Pick` item does.
#[derive(Clone)]
enum PickAct {
    Go(usize, PathBuf),
    Run(Cmd),
    SetCmd(String),
    Tab(usize, usize),
    /// An edit of tab `.1` of panel `.0`.
    TabDo(usize, usize, TabOp),
    HotAdd(PathBuf),
    HotRemove(PathBuf),
    HotMenu(String),
    HotEdit,
    /// Button bar edit on button `usize` (usize::MAX: the empty part of the bar).
    /// The bool: of the side bar.
    Bar(bool, usize, BarOp),
    /// Puts the command on the button bar (true: the side bar), or takes it off.
    Pin(bool, String),
}

#[derive(Clone, Copy)]
enum TabOp {
    Copy,
    /// The same folder in the other panel.
    Other,
    Rename,
    Lock(tabs::Lock),
    Close,
    CloseOthers,
    CloseSame,
    /// One of those closed lately.
    Reopen(usize),
}

#[derive(Clone, Copy)]
enum BarOp {
    Properties,
    New,
    Remove,
    Left,
    Right,
    Separator,
    Import,
    Reset,
}

/// Own icons extracted on threads, keyed by source path.
type IconOut = std::sync::Arc<std::sync::Mutex<Vec<(String, Option<guirust::image::Image>)>>>;

/// What a click on the button bar asks for.
enum BarHit {
    Click(usize),
    Menu(usize),
}

/// What goes to the clipboard as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyText {
    Names,
    Paths,
    Details,
    /// The panel's folder.
    Folder,
}

/// Clipboard work waiting for a `Frame`.
enum ClipReq {
    Set(Vec<PathBuf>, bool),
    Paste,
}

struct App {
    panels: [Panel; 2],
    active: usize,
    roots: Vec<(String, PathBuf)>,
    modal: Modal,
    modal_focus: bool,
    message: Option<String>,
    /// What an extension asked for, done when nothing runs any more.
    power: Option<plugin::Power>,
    // Reused every frame to avoid per-frame allocation.
    actions: Vec<(usize, PanelAction)>,
    scratch: Vec<PanelAction>,
    langs: Vec<String>,
    styles: Vec<String>,
    settings: Settings,
    prefs_open: bool,
    prefs_tab: usize,
    /// Preferences → vault: new master password twice, the last result.
    vault_pw: [String; 2],
    vault_msg: String,
    key_filter: String,
    /// Programs found by Preferences → Programs → Discover; None = not run yet.
    apps: Option<Vec<discover::App>>,
    apps_job: Option<AppsJob>,
    apps_err: String,
    /// F6 under way: (target folder, first moved name) for the cursor when it ends.
    move_focus: Vec<(PathBuf, String)>,
    /// Installed fonts for Preferences → Fonts (scanned on first view).
    fonts: Option<Vec<String>>,
    /// Automatic preview tab: its text slot (the pane holds the other end), the file
    /// it shows, and a counter so only the newest job's result lands.
    preview: Option<Arc<Mutex<Option<String>>>>,
    preview_for: Option<PathBuf>,
    preview_seq: Arc<std::sync::atomic::AtomicU64>,
    /// The user closed the preview tab: it stays closed until the folder changes.
    preview_off: Option<PathBuf>,
    /// F5/F6 path info line for the target text it was computed for (IOCTLs: not per frame).
    /// UI font applied to the Proportional family.
    ui_font: Option<String>,
    icons: icons::Icons,
    /// Button bar (config/toolbar.ini) and where it was drawn (drop target).
    tbar: Vec<toolbar::Button>,
    /// The bar down the left side, and where it and its buttons are.
    side_bar: Vec<toolbar::Button>,
    side_bar_rect: Rect,
    side_bar_hits: Vec<(usize, Rect)>,
    tbar_rect: Rect,
    /// Bar buttons as drawn last frame (index, rect): where a dropped file lands.
    tbar_hits: Vec<(usize, Rect)>,
    /// Own icons of program buttons, filled by a thread.
    tbar_icons: std::collections::HashMap<String, Option<std::sync::Arc<guirust::image::Image>>>,
    tbar_icon_out: IconOut,
    cmdline: String,
    /// Caret of the command line while typing is redirected to it (None: end).
    cmd_caret: Option<usize>,
    /// Ctrl+Q: (panel side the preview covers, the extension that shows it and its view).
    qv: Option<(usize, Option<ViewOf>)>,
    /// Ctrl+Shift+Q: the same in a window of its own.
    quick: Option<QuickWindow>,
    /// The folder tree both panels share.
    shared_tree: Option<tree::Tree>,
    /// What the quick view shows from inside an archive.
    peek: peek::Peek,
    keymap: Vec<Vec<keys::Combo>>,
    /// Preferences shortcut capture: ACTIONS index waiting for a key press.
    capture: Option<usize>,
    jobs: jobs::Jobs,
    summary: Option<Summary>,
    /// Saved copy rule sets (copyrules.ini).
    rules: copy::RuleBook,
    /// Rows being dragged: (source side, paths).
    drag: Option<(usize, Vec<PathBuf>)>,
    /// The style changed: push it into the toolkit at the next frame.
    restyle: bool,
    /// The terminal font now loaded (settings value), so a change reloads it once.
    term_font: Option<String>,
    quit: bool,
    /// Shell in a third column (toolbar Terminal button).
    /// Third column: terminal and extension views as tabs; `side_tab` is shown.
    side: Vec<plugin::Tab>,
    side_tab: usize,
    plugin_gen: u64,
    find: Option<find::Find>,
    tree: Option<tree::Tree>,
    mrename: Option<multirename::MultiRename>,
    clip_req: Option<ClipReq>,
    /// Text for the clipboard, set with the next frame.
    clip_text: Option<String>,
    /// Explorer context menu waiting for the frame (it needs the window handle).
    /// Items asked a context menu for; built in the next frame (needs the window).
    shell_menu: Option<Vec<PathBuf>>,
    ctx: Option<CtxMenu>,
    /// The app's own right-click menu (button bar, items inside an archive).
    pop: Option<PopMenu>,
    pointer: Option<Pos>,
    /// Extension views in windows of their own: (viewport id, view).
    ext_windows: Vec<(String, Box<dyn plugin::Pane>)>,
    ext_window_n: usize,
    /// Messages from background threads (Ctrl+L), shown at the next frame.
    bg_msg: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// Lets background threads (shell output) wake the UI; set every frame.
    repaint: Option<guirust::RepaintHandle>,
}

/// Where the panels of a test start: an empty folder, never the sources or the user's own
/// files, so that a test that goes wrong has nothing to rename or delete.
#[cfg(test)]
fn test_dir() -> PathBuf {
    let d = std::env::temp_dir().join("sc_start");
    let _ = std::fs::create_dir_all(&d);
    d
}

impl App {
    fn new() -> Self {
        let settings = Settings::load();
        plugin::set_disabled(&settings.ext_disabled);
        i18n::load(&settings.lang);
        theme::load(&settings.style);
        #[cfg(test)]
        let (left, right) = (test_dir(), test_dir());
        #[cfg(not(test))]
        let (left, right) = {
            let saved = |i: usize| settings.paths.get(i).map(PathBuf::from).filter(|p| p.is_dir());
            (saved(0).unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| util::home())), saved(1).unwrap_or_else(util::home))
        };
        let mut app = App {
            panels: [Panel::new(left, &settings), Panel::new(right, &settings)],
            active: 0,
            roots: all_roots(),
            modal: Modal::None,
            modal_focus: false,
            message: None,
            power: None,
            actions: Vec::new(),
            scratch: Vec::new(),
            langs: i18n::available(),
            styles: theme::available(),
            icons: icons::Icons::new(&settings.style),
            tbar: toolbar::load(false),
            side_bar: toolbar::load(true),
            side_bar_rect: Rect::NOTHING,
            side_bar_hits: Vec::new(),
            tbar_rect: Rect::NOTHING,
            tbar_hits: Vec::new(),
            tbar_icons: Default::default(),
            tbar_icon_out: Default::default(),
            keymap: build_keymap(&settings),
            capture: None,
            settings,
            prefs_open: false,
            prefs_tab: 0,
            vault_pw: Default::default(),
            vault_msg: String::new(),
            key_filter: String::new(),
            apps: None,
            apps_job: None,
            apps_err: String::new(),
            move_focus: Vec::new(),
            fonts: None,
            preview: None,
            preview_for: None,
            preview_seq: Default::default(),
            preview_off: None,
            ui_font: None,
            cmdline: String::new(),
            cmd_caret: None,
            qv: None,
            quick: None,
            shared_tree: None,
            peek: Default::default(),
            jobs: jobs::Jobs::default(),
            summary: None,
            rules: copy::RuleBook::load(),
            drag: None,
            restyle: true,
            term_font: None,
            quit: false,
            side: Vec::new(),
            side_tab: 0,
            plugin_gen: 0,
            find: None,
            tree: None,
            mrename: None,
            clip_req: None,
            clip_text: None,
            shell_menu: None,
            ctx: None,
            pop: None,
            pointer: None,
            ext_windows: Vec::new(),
            ext_window_n: 0,
            bg_msg: Default::default(),
            repaint: None,
        };
        for i in 0..2 {
            let f = app.settings.fields[i].clone();
            app.panels[i].set_fields(f);
            app.panels[i].restore(&app.settings.tabs[i], &app.settings.dir_history[i]);
        }
        app.show_trees();
        for p in &mut app.panels {
            p.set_colors(&app.settings);
        }
        app
    }

    /// The marked items, or the one under the cursor, unless they are on a server.
    fn local_targets(&self) -> Vec<PathBuf> {
        self.panels[self.active].targets().into_iter().filter(|p| !remote::is_remote(p)).collect()
    }

    fn act(&mut self) -> &mut Panel {
        &mut self.panels[self.active]
    }

    /// Opens the trees the settings ask for.
    fn show_trees(&mut self) {
        let made = |p: &Panel| tree::Tree::new(&p.path, &self.roots, p.show_hidden);
        self.shared_tree = (self.settings.trees == 1).then(|| made(&self.panels[self.active]));
        let own = self.panels.each_ref().map(|p| (self.settings.trees == 2).then(|| made(p)));
        for (p, t) in self.panels.iter_mut().zip(own) {
            p.tree = t;
        }
    }

    fn close_side(&mut self, i: usize) {
        if i < self.side.len() {
            self.side.remove(i);
        }
        self.side_tab = self.side_tab.min(self.side.len().saturating_sub(1));
    }

    /// Runs a native extension command with the panels as context.
    fn run_plugin(&mut self, pi: usize, ci: usize) {
        let selected = self.panels[self.active].targets();
        self.run_plugin_on(pi, ci, &selected);
    }

    /// An extension command on given items (a context menu's files or drive).
    fn run_plugin_on(&mut self, pi: usize, ci: usize, selected: &[PathBuf]) {
        let Some(pl) = plugin::all().get(pi).copied() else { return };
        let Some(cmd) = pl.commands().into_iter().nth(ci) else { return };
        let Some(rp) = self.repaint.clone() else { return };
        let p = &self.panels[self.active];
        let file = p.current().filter(|e| !e.is_dir).map(|e| e.path.clone());
        let ctx = plugin::Ctx { file: file.as_deref(), dir: &p.path, other: &self.panels[self.active ^ 1].path, selected, repaint: &rp };
        let o = pl.run(cmd.id, &ctx);
        self.apply_outcome(o);
    }

    /// Carries out what an extension command or view asked for.
    fn apply_outcome(&mut self, o: plugin::Outcome) {
        match o {
            plugin::Outcome::None => {}
            plugin::Outcome::Pane(v) => {
                self.side.push(plugin::Tab::Pane(v));
                self.side_tab = self.side.len() - 1;
            }
            plugin::Outcome::Window(v) => {
                self.ext_window_n += 1;
                self.ext_windows.push((format!("ext:{}", self.ext_window_n), v));
            }
            plugin::Outcome::Message(m) => self.message = Some(m),
            plugin::Outcome::Navigate(d) => {
                let _ = self.act().load(&d, None);
            }
            plugin::Outcome::View(file) => self.view_file(&file),
            plugin::Outcome::List(files) => self.act().feed(files),
            plugin::Outcome::Job { label, open, work } => self.jobs.add(JobKind::Copy, label, open, move |p| work(p)),
            plugin::Outcome::Sync { label, copies, trash, prune, then } => self.jobs.add(JobKind::Copy, label, None, ops::sync(copies, trash, prune, then)),
            plugin::Outcome::Command { id, selected } => {
                if let Some((_, Cmd::Plugin(pi, ci))) = Self::command(id) {
                    self.run_plugin_on(pi, ci, &selected);
                }
            }
            plugin::Outcome::Power(p) => self.power = Some(p),
        }
    }

    /// Views may ask for something (a connection opened...). True: one did, or closed itself.
    fn poll_panes(&mut self) -> bool {
        let mut asks: Vec<plugin::Outcome> = self.side.iter_mut().filter_map(|t| if let plugin::Tab::Pane(p) = t { p.take_outcome() } else { None }).collect();
        asks.extend(self.ext_windows.iter_mut().filter_map(|w| w.1.take_outcome()));
        asks.extend(plugin::enabled().filter_map(|p| p.take_outcome()));
        let changed = !asks.is_empty() || self.ext_windows.iter().any(|w| w.1.closed()) || self.side.iter().any(|t| matches!(t, plugin::Tab::Pane(p) if p.closed()));
        for o in asks {
            self.apply_outcome(o);
        }
        if let Some(p) = self.power.filter(|_| self.running_work().is_empty()) {
            self.power = None;
            if let Err(e) = util::power(p) {
                self.message = Some(e.to_string());
            }
        }
        changed
    }

    /// Exits, or with background jobs running asks first (they would be lost).
    /// Keeps panel `i`'s folder as its drive's last one (one entry per drive).
    fn remember_drive_path(&mut self, i: usize) {
        let p = self.panels[i].path.clone();
        let Some(root) = p.ancestors().last().map(Path::to_path_buf) else { return };
        self.settings.drive_paths.retain(|d| !Path::new(d).starts_with(&root));
        self.settings.drive_paths.insert(0, p.to_string_lossy().into_owned());
        self.settings.drive_paths.truncate(32);
    }

    fn drive_click(&mut self, i: usize, root: PathBuf) {
        self.active = i;
        self.remember_drive_path(i);
        // The other panel's folder on that drive, else the drive's last folder.
        let other = &self.panels[1 - i].path;
        let to = if other.starts_with(&root) {
            other.clone()
        } else {
            self.settings.drive_paths.iter().map(PathBuf::from).find(|p| p.starts_with(&root) && p.is_dir()).unwrap_or(root)
        };
        let _ = self.panels[i].load(&to, None);
    }

    /// Keeps the open dialogs' own windows alive (they draw in their own frames).
    fn keep_windows(&mut self, f: &mut Frame) {
        for id in self.window_ids() {
            let opts = guirust::ViewportOptions { title: util::APP_NAME.into(), size: (460.0, 300.0), min_size: None, resizable: false, placement: if theme::l().popup_center { guirust::Placement::OverMain } else { guirust::Placement::Os }, decorations: false, modal: true, ..Default::default() };
            f.show_viewport(&format!("win:{id}"), opts);
        }
    }

    /// The dialog windows get no key presses from the harness.
    #[cfg(test)]
    fn close_windows(&mut self) {
        self.modal = Modal::None;
        self.find = None;
        self.tree = None;
        self.mrename = None;
        self.summary = None;
    }

    /// The title bar's close button of a dialog's own window.
    fn close_window(&mut self, id: &str) {
        match id {
            "modal" | "pick_window" | "columns_window" => self.modal = Modal::None,
            "summary_window" => self.summary = None,
            "find_window" => self.find = None,
            "tree_window" => self.tree = None,
            _ => self.mrename = None,
        }
    }

    fn window_ids(&self) -> Vec<&'static str> {
        let mut ids = Vec::new();
        match self.modal {
            Modal::None => {}
            Modal::Pick { .. } => ids.push("pick_window"),
            Modal::Columns { .. } => ids.push("columns_window"),
            _ => ids.push("modal"),
        }
        if self.summary.is_some() {
            ids.push("summary_window");
        }
        for (on, id) in [(self.find.is_some(), "find_window"), (self.tree.is_some(), "tree_window"), (self.mrename.is_some(), "mr_window")] {
            if on {
                ids.push(id);
            }
        }
        ids
    }

    /// Work that closing would lose: background jobs and extension views still working.
    fn running_work(&self) -> Vec<String> {
        let mut v = self.jobs.labels();
        let panes = self.side.iter().filter_map(|t| if let plugin::Tab::Pane(p) = t { Some(&**p) } else { None });
        v.extend(panes.chain(self.ext_windows.iter().map(|w| &*w.1)).filter(|p| p.busy()).map(|p| p.title()));
        v
    }

    fn request_quit(&mut self) {
        match self.running_work().len() {
            0 => self.quit = true,
            n => self.open_modal(Modal::Quit { n }),
        }
    }

    fn open_modal(&mut self, m: Modal) {
        // Every file operation saves the selection for Num /.
        if matches!(m, Modal::Transfer { .. } | Modal::Delete { .. } | Modal::Pack { .. }) {
            self.panels[self.active].save_selection();
        }
        self.modal = m;
        self.modal_focus = true;
    }

    /// The font the settings name; the default one if there is none or it is refused.
    fn set_font(&mut self, f: &mut Frame, fam: guirust::text::Family, name: &str) {
        let file = util::find_font(name);
        if let Err(e) = f.set_font(fam, file.as_deref()) {
            self.report(f.set_font(fam, None).and(Err(e)).map_err(|e| std::io::Error::other(format!("{name}: {e}"))));
        }
    }

    fn report(&mut self, r: std::io::Result<()>) {
        if let Err(e) = r {
            self.message = Some(trf("err_open", &[&e.to_string()]));
        }
    }

    fn open_current(&mut self) {
        let arc = self.arc_of(self.active);
        let p = self.act();
        let Some(e) = p.current() else { return };
        let (path, name) = (e.path.clone(), e.name.clone());
        if e.is_parent {
            p.go_parent();
        } else if let Some(id) = path.to_str().and_then(|s| s.strip_prefix("command:")) {
            // A virtual entry that names a command ("New connection..." in a list).
            if let Some((_, c)) = Self::command(id) {
                self.run_cmd(c);
            }
        } else if !e.is_dir && remote::is_remote(&path) {
            // A remote file: fetched to a temp folder in the background, then opened.
            self.jobs.add(JobKind::Copy, name, Some(remote::temp_path(&path)), remote::fetch(path));
        } else if e.is_dir || (arc.is_none() && archive::is_archive(&path)) {
            // Enter on an archive opens it like a folder.
            let _ = p.load(&path, None);
        } else if let Some((file, _, pw)) = arc {
            // Inside an archive: extract to a temp folder in the background, then open.
            let tmp = util::temp_root().join(archive::stem(&file));
            let open = Some(tmp.join(name));
            self.jobs.add(JobKind::Extract, archive::stem(&file), open, move |p| archive::extract_one(&file, &path, &tmp, pw.as_deref(), p));
        } else {
            let r = util::open_system(&path);
            self.report(r);
        }
    }

    /// (archive file, folder inside it, password) when `side` shows an archive.
    fn arc_of(&self, side: usize) -> Option<(PathBuf, String, Option<String>)> {
        self.panels[side].arc.as_ref().map(|a| (a.file.clone(), a.inner.clone(), a.password.clone()))
    }

    /// Archive files among the active panel's targets.
    fn target_archives(&self) -> Vec<PathBuf> {
        self.panels[self.active].targets().into_iter().filter(|p| p.is_file() && archive::is_archive(p)).collect()
    }

    fn keys_of(&self, id: &str) -> &[keys::Combo] {
        ACTIONS.iter().position(|a| a.0 == id).map_or(&[], |i| &self.keymap[i])
    }

    fn handle_keys(&mut self, inp: &Input) -> Option<Cmd> {
        let mut cmd = None;
        if !inp.mods.shift {
            for p in &mut self.panels {
                p.end_shift();
            }
        }
        for k in &inp.keys {
            self.message = None;
            let m = k.mods;
            // Tab switches panels; with quick view on, the other side is the preview.
            if k.key == Key::Named(NamedKey::Tab) && !m.ctrl && !m.alt {
                if self.qv.is_none() {
                    self.active ^= 1;
                }
                continue;
            }
            // Typing went to the command line: its editing keys come first.
            if !self.cmdline.is_empty() && self.cmdline_key(k) {
                continue;
            }
            // Numeric keypad selection keys.
            if let guirust::keyboard::PhysicalKey::Code(code) = k.code {
                use guirust::keyboard::KeyCode as K;
                let p = &mut self.panels[self.active];
                let done = match code {
                    K::NumpadAdd if m.alt => {p.mark_same_ext(true); true}
                    K::NumpadSubtract if m.alt => {p.mark_same_ext(false); true}
                    K::NumpadAdd if m.ctrl => {p.mark_where(true, !m.shift); true}
                    K::NumpadSubtract if m.ctrl => {p.mark_where(false, !m.shift); true}
                    K::NumpadMultiply => {p.invert_where(!m.shift); true}
                    K::NumpadDivide => {p.restore_selection(); true}
                    // Ctrl+\ (US) and Ctrl+< (European keyboards): root folder.
                    K::Backslash | K::IntlBackslash if m.ctrl && !m.alt => {p.go_root(); true}
                    K::NumpadAdd => {
                        let mask = self.settings.mask_history.first().cloned().unwrap_or_else(|| "*.*".into());
                        self.open_modal(Modal::SelectGroup { on: true, dirs: !m.shift, mask });
                        true
                    }
                    K::NumpadSubtract => {
                        let mask = self.settings.mask_history.first().cloned().unwrap_or_else(|| "*.*".into());
                        self.open_modal(Modal::SelectGroup { on: false, dirs: !m.shift, mask });
                        true
                    }
                    _ => false,
                };
                if done {
                    continue;
                }
            }
            if let Some(combo) = keys::Combo::from_press(k) {
                if let Some(i) = self.keymap.iter().position(|v| v.contains(&combo)) {
                    cmd = Some(ACTIONS[i].2);
                    continue;
                }
                if let Some(c) = plugin_cmd_for(&self.settings, &combo) {
                    cmd = Some(c);
                    continue;
                }
            }
            // Ctrl+Alt+letter: quick search (AltGr letters arrive as text, see below).
            if let Key::Character(s) = &k.key {
                if m.ctrl && m.alt && inp.text.is_empty() {
                    self.panels[self.active].quick_search(s);
                }
                continue;
            }
            let Key::Named(named) = &k.key else { continue };
            let quick = self.panels[self.active].quick.is_some();
            let p = &mut self.panels[self.active];
            match named {
                NamedKey::ArrowUp if m.shift => p.shift_move(-1, false),
                NamedKey::ArrowDown if m.shift => p.shift_move(1, false),
                NamedKey::PageUp if m.shift => p.shift_move(-p.page_rows(), false),
                NamedKey::PageDown if m.shift => p.shift_move(p.page_rows(), false),
                NamedKey::Home if m.shift => p.shift_move(isize::MIN / 2, true),
                NamedKey::End if m.shift => p.shift_move(isize::MAX / 2, true),
                NamedKey::ArrowUp => p.move_cursor(-p.vstep(), false),
                NamedKey::ArrowDown => p.move_cursor(p.vstep(), false),
                // Brief view: left/right move by a column; thumbnails by a cell.
                NamedKey::ArrowLeft if !m.ctrl && !m.alt && p.hstep().is_some() => p.move_cursor(-p.hstep().unwrap_or(1), false),
                NamedKey::ArrowRight if !m.ctrl && !m.alt && p.hstep().is_some() => p.move_cursor(p.hstep().unwrap_or(1), false),
                NamedKey::PageUp => p.move_cursor(-p.page_rows(), false),
                NamedKey::PageDown => p.move_cursor(p.page_rows(), false),
                NamedKey::Home => p.move_cursor(isize::MIN / 2, false),
                NamedKey::End => p.move_cursor(isize::MAX / 2, false),
                NamedKey::Insert => p.move_cursor(1, true),
                // In the quick filter Space is text (it arrives as typed text).
                NamedKey::Space if !quick => p.space(),
                NamedKey::Enter => self.open_current(),
                NamedKey::Backspace if p.quick.as_ref().is_some_and(|q| !q.is_empty()) => p.quick_back(),
                NamedKey::Backspace => p.go_parent(),
                NamedKey::Escape if p.cancel_load() => {}
                NamedKey::Escape if quick => p.quick_end(),
                NamedKey::Escape if self.qv.is_some() => self.qv = None,
                _ => {}
            }
        }
        // Typing goes to the command line; with the quick filter on, to the filter.
        let text: String = inp.text.chars().filter(|c| !c.is_control()).collect();
        let (ctrl, alt) = (inp.mods.ctrl, inp.mods.alt);
        if !text.is_empty() && (!ctrl || alt) {
            let p = &mut self.panels[self.active];
            if ctrl && alt && text.chars().all(char::is_alphanumeric) {
                // AltGr+letter: quick search.
                p.quick_search(&text);
            } else if p.quick.is_some() {
                p.quick_type(&text);
            } else if self.cmdline.is_empty() {
                // A leading space is Space (mark), not text.
                self.cmd_insert(text.trim_start());
            } else {
                self.cmd_insert(&text);
            }
        }
        cmd
    }

    /// Caret of the command line as a byte index (None: at the end).
    fn caret(&self) -> usize {
        // The focused field may have edited the text since: snap to a char boundary.
        let mut c = self.cmd_caret.unwrap_or(self.cmdline.len()).min(self.cmdline.len());
        while !self.cmdline.is_char_boundary(c) {
            c -= 1;
        }
        c
    }

    /// Inserts at the caret (typing redirected from the panel).
    fn cmd_insert(&mut self, s: &str) {
        let c = self.caret();
        self.cmdline.insert_str(c, s);
        self.cmd_caret = Some(c + s.len()).filter(|&n| n < self.cmdline.len());
    }

    fn cmd_set(&mut self, s: String) {
        self.cmdline = s;
        self.cmd_caret = None;
    }

    /// Keys of the command line while it holds typed text. True: the key was used.
    fn cmdline_key(&mut self, k: &guirust::input::KeyPress) -> bool {
        let m = k.mods;
        let c = self.caret();
        let prev = self.cmdline[..c].chars().next_back().map_or(c, |ch| c - ch.len_utf8());
        let next = self.cmdline[c..].chars().next().map_or(c, |ch| c + ch.len_utf8());
        // Word edges for Ctrl+W / Ctrl+T.
        let word_l = self.cmdline[..c].trim_end().rfind([' ', '\\', '/']).map_or(0, |i| i + 1);
        let rest = &self.cmdline[c..];
        let word_r = c + rest.len() - rest.trim_start().len() + rest.trim_start().find([' ', '\\', '/']).unwrap_or(rest.trim_start().len());
        // Left/Right edit the line, except in brief/thumbnail view (there with Shift).
        let arrows = m.shift || self.panels[self.active].hstep().is_none();
        let set = |me: &mut Self, at: usize| me.cmd_caret = Some(at).filter(|&n| n < me.cmdline.len());
        match &k.key {
            Key::Named(NamedKey::Enter) if !m.ctrl && !m.alt => self.run_cmdline(m.shift),
            Key::Named(NamedKey::Escape) => self.cmd_set(String::new()),
            Key::Named(NamedKey::Backspace) if !m.ctrl => {
                self.cmdline.replace_range(prev..c, "");
                set(self, prev);
            }
            // Delete and Space act on the line, never on files.
            Key::Named(NamedKey::Delete) => {
                self.cmdline.replace_range(c..next, "");
                set(self, c);
            }
            Key::Named(NamedKey::Space) => {}
            Key::Named(NamedKey::ArrowLeft) if arrows && !m.ctrl && !m.alt => set(self, prev),
            Key::Named(NamedKey::ArrowRight) if arrows && !m.ctrl && !m.alt => set(self, next),
            Key::Character(ch) if m.ctrl && !m.alt => match ch.to_lowercase().as_str() {
                "y" => self.cmd_set(String::new()),
                "w" => {
                    self.cmdline.replace_range(word_l..c, "");
                    set(self, word_l);
                }
                "t" => {
                    self.cmdline.replace_range(c..word_r, "");
                    set(self, c);
                }
                "k" => {
                    self.cmdline.truncate(c);
                    self.cmd_caret = None;
                }
                _ => return false,
            },
            _ => return false,
        }
        true
    }
    fn run_cmd(&mut self, cmd: Cmd) {
        if !cmd_available(cmd) {
            return;
        }
        let other = self.panels[self.active ^ 1].path.to_string_lossy().into_owned();
        let in_arc = self.panels[self.active].arc.is_some();
        match cmd {
            // Archive entries have no file on disk: extract to temp and open.
            Cmd::Edit if in_arc => self.open_current(),
            Cmd::View if in_arc => self.view_in_archive(),
            // Remote: view opens a fetched copy; edit also uploads it again whenever it is saved.
            Cmd::View | Cmd::Edit if remote::is_remote(&self.panels[self.active].path) => {
                let Some(e) = self.panels[self.active].current().filter(|e| !e.is_dir && !e.is_parent) else { return };
                let (path, name) = (e.path.clone(), e.name.clone());
                if cmd == Cmd::Edit {
                    remote::watch_upload(path.clone(), self.bg_msg.clone());
                }
                self.jobs.add(JobKind::Copy, name, Some(remote::temp_path(&path)), remote::fetch(path));
            }
            Cmd::Mkdir | Cmd::Rename | Cmd::Attributes | Cmd::Shortcut | Cmd::Comment if in_arc => self.message = Some(tr("err_in_archive").into()),
            Cmd::View => self.view_current(),
            Cmd::QuickView => {
                self.qv = match self.qv.take() {
                    Some(_) => None,
                    None => Some((self.active ^ 1, None)),
                };
            }
            Cmd::Edit => {
                let p = &self.panels[self.active];
                let Some(f) = p.current().filter(|e| !e.is_dir).map(|e| e.path.clone()) else { return };
                let s = &self.settings;
                if s.editor_term && !s.editor_path.trim().is_empty() {
                    // Console editor: a terminal tab in the third column; it closes when the editor exits.
                    let args = extensions::expand(&s.editor_args, &f, &p.path, &self.panels[self.active ^ 1].path, &p.targets());
                    let line = std::iter::once(s.editor_path.trim().trim_matches('"').to_string()).chain(args).map(|a| format!("\"{a}\"")).collect::<Vec<_>>().join(" ");
                    let dir = p.path.clone();
                    let Some(rp) = self.repaint.clone() else { return };
                    match guirust::term::Terminal::spawn(Some(&line), Some(&dir), rp) {
                        Ok(mut t) => {
                            t.request_focus();
                            self.side.push(plugin::Tab::Term(t));
                            self.side_tab = self.side.len() - 1;
                        }
                        Err(e) => self.message = Some(trf("err_open", &[&e.to_string()])),
                    }
                    return;
                }
                if s.editor_embed && !s.editor_path.trim().is_empty() {
                    // Classic Win32 editors live in the third column; Store apps say why they cannot.
                    let args = extensions::expand(&s.editor_args, &f, &p.path, &self.panels[self.active ^ 1].path, &p.targets());
                    let name = Path::new(s.editor_path.trim().trim_matches('"')).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let Some(rp) = self.repaint.clone() else { return };
                    match plugin::EmbedPane::spawn(name, s.editor_path.trim().trim_matches('"'), &args, &rp) {
                        Ok(v) => {
                            self.side.push(plugin::Tab::Pane(Box::new(v)));
                            self.side_tab = self.side.len() - 1;
                        }
                        Err(e) => self.report(Err(e)),
                    }
                    return;
                }
                let r = if s.editor_path.trim().is_empty() {
                    util::open_editor(&f)
                } else {
                    extensions::run_program(&s.editor_path, &s.editor_args, &f, &p.path, &self.panels[self.active ^ 1].path, &p.targets())
                };
                self.report(r);
            }
            Cmd::Copy | Cmd::Move => {
                let sources = self.act().targets();
                if !sources.is_empty() {
                    let kind = if matches!(cmd, Cmd::Copy) { JobKind::Copy } else { JobKind::Move };
                    // One item: the target includes its name, so it can be renamed on the way.
                    let dest = match (sources.as_slice(), self.arc_of(self.active ^ 1)) {
                        ([one], None) => Path::new(&other).join(one.file_name().unwrap_or_default()).to_string_lossy().into_owned(),
                        _ => other,
                    };
                    self.open_modal(Modal::Transfer { kind, sources, dest, opts: copy::Opts::default() });
                }
            }
            Cmd::Delete | Cmd::DeleteAlt => {
                let sources = self.act().targets();
                // Archives and virtual folders have no recycle bin.
                let trash = (cmd == Cmd::Delete) == self.settings.delete_to_trash && !in_arc;
                if sources.is_empty() {
                } else if self.settings.confirm_delete {
                    self.open_modal(Modal::Delete { sources, trash });
                } else {
                    self.start_delete(sources, trash);
                }
            }
            Cmd::Pack | Cmd::PackMove => {
                let sources = self.act().targets();
                if sources.is_empty() || in_arc {
                    return;
                }
                // One item: its name; several: the folder's name.
                let base = match sources.as_slice() {
                    [one] if one.is_dir() => one.file_name().map(|n| n.to_string_lossy().into_owned()),
                    [one] => one.file_stem().map(|n| n.to_string_lossy().into_owned()),
                    _ => self.panels[self.active].path.file_name().map(|n| n.to_string_lossy().into_owned()),
                }
                .unwrap_or_else(|| "archive".into());
                // No archiver extension, no packing.
                let Some(format) = archive::pack_formats().first().map(|f| f.ext) else { return };
                let vol = VolInput { mode: 0, size: "100".into(), unit: 1 };
                let name = format!("{base}.{format}");
                let m = Modal::Pack { sources, dir: other, name, format: format.to_string(), level: 6, password: String::new(), move_files: cmd == Cmd::PackMove, vol };
                self.open_modal(m);
            }
            Cmd::Unpack if in_arc => self.run_cmd(Cmd::Copy),
            Cmd::Unpack => {
                let archives = self.target_archives();
                if !archives.is_empty() {
                    self.open_modal(Modal::Unpack { archives, dest: other, password: String::new(), subfolder: false });
                }
            }
            Cmd::Test => {
                let (archives, pw) = match self.arc_of(self.active) {
                    Some((file, _, pw)) => (vec![file], pw),
                    None => (self.target_archives(), None),
                };
                if archives.is_empty() {
                    return;
                }
                self.jobs.add(JobKind::Test, job_label(&archives), None, move |p| {
                    archives.iter().try_for_each(|a| archive::extract(a, "", &[], None, pw.as_deref(), p))
                });
            }
            Cmd::Prefs => self.prefs_open = !self.prefs_open,
            Cmd::About | Cmd::CheckUpdates => {
                self.prefs_open = true;
                self.prefs_tab = ABOUT_TAB;
                if cmd == Cmd::CheckUpdates {
                    update::check();
                }
            }
            Cmd::Mkdir => self.open_modal(Modal::Mkdir { name: String::new(), side: self.active }),
            Cmd::Rename => {
                if let Some(e) = self.act().current().filter(|e| !e.is_parent) {
                    let m = Modal::Rename { from: e.path.clone(), name: e.name.clone() };
                    self.open_modal(m);
                }
            }
            Cmd::Refresh => self.panels.iter_mut().for_each(Panel::refresh),
            Cmd::ToggleHidden => {
                self.settings.show_hidden = !self.settings.show_hidden;
                self.apply_settings();
            }
            Cmd::GoTo => {
                let path = self.act().path.to_string_lossy().into_owned();
                self.open_modal(Modal::GoTo { path });
            }
            Cmd::Swap => {
                // Ctrl+U swaps the folders; Ctrl+Shift+U whole panels with their tabs.
                let (a, b) = (self.panels[0].path.clone(), self.panels[1].path.clone());
                let _ = self.panels[0].load(&b, None);
                let _ = self.panels[1].load(&a, None);
            }
            Cmd::SwapTabs => {
                self.panels.swap(0, 1);
                self.active ^= 1;
            }
            Cmd::Terminal => {
                // Toggles the terminal tab; other tabs of the third column stay.
                if let Some(i) = self.side.iter().position(|t| matches!(t, plugin::Tab::Term(_))) {
                    self.close_side(i);
                } else {
                    // Opens in the active panel's folder; inside an archive, next to it.
                    let dir = self.arc_of(self.active).and_then(|a| a.0.parent().map(PathBuf::from)).unwrap_or_else(|| self.act().path.clone());
                    let Some(rp) = self.repaint.clone() else { return };
                    match guirust::term::Terminal::spawn(None, Some(&dir), rp) {
                        Ok(mut t) => {
                            t.request_focus();
                            self.side.push(plugin::Tab::Term(t));
                            self.side_tab = self.side.len() - 1;
                        }
                        Err(e) => self.message = Some(trf("err_open", &[&e.to_string()])),
                    }
                }
            }
            Cmd::Plugin(pi, ci) => self.run_plugin(pi, ci),
            Cmd::NewTab => self.act().new_tab(),
            Cmd::CloseTab => {
                let p = self.act();
                p.close_tab(p.tabs.at());
            }
            Cmd::MarkAll => self.act().mark_all(true),
            Cmd::UnmarkAll => self.act().mark_all(false),
            Cmd::InvertMarks => self.act().invert_marks(),
            Cmd::Compare(hide) => {
                let [a, b] = &mut self.panels;
                panel::compare(a, b, hide);
            }
            Cmd::Sort(k) => self.act().set_sort(k),
            Cmd::Quit => self.request_quit(),
            Cmd::Open => self.open_current(),
            Cmd::DriveMenu(side) => {
                let items = self.roots.iter().map(|(l, p)| (l.clone(), PickAct::Go(side, p.clone()))).collect();
                let title = tr(if side == 0 { "drive_left" } else { "drive_right" }).to_string();
                self.open_modal(Modal::Pick { title, items, sel: 0, letters: true });
            }
            Cmd::Find => self.find = Some(find::Find::new(&self.panels[self.active].path)),
            Cmd::Tree => {
                let p = &self.panels[self.active];
                self.tree = Some(tree::Tree::new(&p.path, &self.roots, self.settings.show_hidden));
            }
            Cmd::LineHistory => {
                let items: Vec<(String, PickAct)> = self.settings.cmd_history.iter().map(|c| (c.clone(), PickAct::SetCmd(c.clone()))).collect();
                if !items.is_empty() {
                    self.open_modal(Modal::Pick { title: tr("cmd_history").into(), items, sel: 0, letters: false });
                }
            }
            Cmd::Back => self.act().history_step(-1),
            Cmd::Forward => self.act().history_step(1),
            Cmd::DirHistory => {
                let side = self.active;
                let items: Vec<(String, PickAct)> = self.act().history().into_iter().map(|p| (p.to_string_lossy().into_owned(), PickAct::Go(side, p))).collect();
                self.open_modal(Modal::Pick { title: tr("dir_history").into(), items, sel: 0, letters: false });
            }
            Cmd::NewFile => {
                let name = self.act().current().filter(|e| !e.is_dir).map(|e| e.name.clone()).unwrap_or_default();
                self.open_modal(Modal::NewFile { name });
            }
            Cmd::CopySame => {
                if let Some(e) = self.act().current().filter(|e| !e.is_parent) {
                    let m = Modal::CopySame { from: e.path.clone(), name: e.name.clone() };
                    self.open_modal(m);
                }
            }
            Cmd::MkdirTarget => {
                let name = self.act().current().filter(|e| !e.is_parent).map(|e| e.name.clone()).unwrap_or_default();
                self.open_modal(Modal::Mkdir { name, side: self.active ^ 1 });
            }
            Cmd::ContextMenu => {
                let i = self.panels[self.active].cursor;
                self.context_menu(i);
            }
            Cmd::Brief => self.act().set_view(View::Brief),
            Cmd::Full => self.act().set_view(View::Full),
            Cmd::Thumbs => self.act().set_view(View::Thumbs),
            Cmd::CustomColumn(pi) => self.act().set_view(View::Custom(pi)),
            Cmd::Columns => self.open_modal(Modal::Columns { side: self.active, query: String::new(), sel: 0, rows: Vec::new(), made: None }),
            Cmd::SavedView(i) => {
                if let Some(v) = self.settings.views.get(i).cloned() {
                    self.show_saved(&v);
                }
            }
            Cmd::SaveView => self.open_modal(Modal::SaveView { name: String::new() }),
            Cmd::DropView(i) => {
                if i < self.settings.views.len() {
                    self.settings.views.remove(i);
                    self.settings.save();
                }
            }
            Cmd::TreePanel => {
                let roots = self.roots.clone();
                self.act().toggle_tree(&roots);
            }
            Cmd::Trees => {
                self.settings.trees = (self.settings.trees + 1) % 3;
                self.settings.save();
                self.show_trees();
            }
            Cmd::SideBar => {
                self.settings.side_bar ^= true;
                self.settings.save();
            }
            Cmd::Stacked => {
                self.settings.stacked ^= true;
                self.settings.save();
            }
            Cmd::QuickWindow => {
                self.quick = match self.quick.take() {
                    Some(_) => None,
                    None => Some(QuickWindow::default()),
                };
            }
            Cmd::OnlyMarked => self.act().only_marked(),
            Cmd::Attributes => {
                let sources = self.local_targets();
                if !sources.is_empty() {
                    self.open_modal(Modal::Attributes(attrs::Form::new(sources)));
                }
            }
            Cmd::Shortcut => {
                let dir = self.panels[self.active ^ 1].path.clone();
                for s in self.local_targets() {
                    if let Err(e) = shortcut::create(&s, &dir) {
                        self.message = Some(trf("err_create", &[&e.to_string()]));
                        break;
                    }
                }
                self.panels[self.active ^ 1].refresh();
            }
            Cmd::Comment => {
                let path = self.act().current().filter(|e| !e.is_parent && !remote::is_remote(&e.path)).map(|e| e.path.clone());
                if let Some(path) = path {
                    self.open_modal(Modal::Comment { text: comments::get(&path), path });
                }
            }
            Cmd::Comments => {
                let p = self.act();
                let mut f = p.fields.clone();
                f.retain(|k| k != comments::FIELD);
                if f.len() == p.fields.len() {
                    f.insert(0, comments::FIELD.into());
                }
                p.set_fields(f);
            }
            Cmd::Properties => {
                let p = &self.panels[self.active];
                let target = p.current().map(|e| if e.is_parent { p.path.clone() } else { e.path.clone() });
                if let Some(t) = target {
                    if let Err(e) = util::show_properties(&t) {
                        self.message = Some(e);
                    }
                }
            }
            Cmd::FilterAll => self.act().set_filter(Filter::All),
            Cmd::FilterPrograms => self.act().set_filter(Filter::Programs),
            Cmd::FilterCustom => {
                let mask = match &self.panels[self.active].filter {
                    Filter::Mask(m) => m.clone(),
                    _ => self.settings.mask_history.first().cloned().unwrap_or_else(|| "*.*".into()),
                };
                self.open_modal(Modal::Filter { mask });
            }
            Cmd::Parent => self.act().go_parent(),
            Cmd::OpenDir => {
                if self.act().current().is_some_and(|e| e.is_dir || archive::is_archive(&e.path)) {
                    self.open_current();
                }
            }
            Cmd::OpenIn(side) => {
                // The folder under the cursor (or the current one) into that panel;
                // from that panel itself, the other panel's folder.
                let p = &self.panels[self.active];
                let dir = if side == self.active {
                    self.panels[side ^ 1].path.clone()
                } else {
                    p.current().filter(|e| e.is_dir && !e.is_parent).map(|e| e.path.clone()).unwrap_or_else(|| p.path.clone())
                };
                let _ = self.panels[side].load(&dir, None);
            }
            Cmd::Branch(selected) => {
                let p = &self.panels[self.active];
                let roots = if selected {
                    let d: Vec<PathBuf> = p.targets().into_iter().filter(|t| t.is_dir()).collect();
                    if d.is_empty() { vec![p.path.clone()] } else { d }
                } else {
                    vec![p.path.clone()]
                };
                if p.arc.is_none() {
                    self.act().branch(roots);
                }
            }
            Cmd::Hotlist => {
                let side = self.active;
                let cur = self.panels[side].path.clone();
                let mut items = hotlist::items(&self.settings.hotlist, "", side);
                let here = cur.to_string_lossy().into_owned();
                if self.settings.hotlist.iter().any(|h| h.path == here) {
                    items.push((trf("hot_remove", &[&here]), PickAct::HotRemove(cur)));
                } else {
                    items.push((trf("hot_add", &[&here]), PickAct::HotAdd(cur)));
                }
                items.push((tr("hot_edit").into(), PickAct::HotEdit));
                self.open_modal(Modal::Pick { title: tr("hotlist").into(), items, sel: 0, letters: false });
            }
            Cmd::Target => {
                if self.qv.is_none() {
                    self.active ^= 1;
                }
            }
            Cmd::CalcSpace => self.calc_space(),
            Cmd::MultiRename => {
                let files = self.act().targets();
                if !files.is_empty() && !in_arc {
                    self.mrename = Some(multirename::MultiRename::new(files));
                }
            }
            Cmd::PathToLine => {
                let mut s = self.panels[self.active].path.to_string_lossy().into_owned();
                if !s.ends_with(std::path::MAIN_SEPARATOR) {
                    s.push(std::path::MAIN_SEPARATOR);
                }
                self.cmd_insert(&s);
            }
            Cmd::NameToLine(full) => {
                if let Some(e) = self.panels[self.active].current().filter(|e| !e.is_parent) {
                    let s = if full { e.path.to_string_lossy().into_owned() } else { e.name.clone() };
                    let s = if s.contains(' ') { format!("\"{s}\"") } else { s };
                    let c = self.caret();
                    let gap = if c > 0 && !self.cmdline[..c].ends_with(' ') { " " } else { "" };
                    self.cmd_insert(&format!("{gap}{s} "));
                }
            }
            Cmd::PrevLine => {
                // Repeated Ctrl+E walks back through the history.
                let h = &self.settings.cmd_history;
                let next = h.iter().position(|c| *c == self.cmdline).map_or(0, |i| i + 1);
                if let Some(c) = h.get(next).or(h.first()) {
                    let c = c.clone();
                    self.cmd_set(c);
                }
            }
            Cmd::QuickFilter(last) => self.act().quick_start(last),
            Cmd::NewTabBg => {
                let p = self.act().path.clone();
                self.act().open_tab(p, false);
            }
            Cmd::CloseOtherTabs => self.act().tabs.close_others(),
            Cmd::CycleTab(d) => self.act().cycle_tab(d),
            Cmd::TabUnder(other) => {
                let p = &self.panels[self.active];
                let dir = p.current().filter(|e| e.is_dir && !e.is_parent).map(|e| e.path.clone()).unwrap_or_else(|| p.path.clone());
                let side = if other { self.active ^ 1 } else { self.active };
                self.panels[side].open_tab(dir, true);
            }
            Cmd::TabList => {
                let side = self.active;
                let items = self.panels[side].tabs.list().iter().enumerate().map(|(i, t)| (t.path.to_string_lossy().into_owned(), PickAct::Tab(side, i))).collect();
                self.open_modal(Modal::Pick { title: tr("tab_list").into(), items, sel: self.panels[side].tabs.at(), letters: false });
            }
            Cmd::ClipCopy | Cmd::ClipCut => {
                let t = self.act().targets();
                if !t.is_empty() && !in_arc {
                    self.clip_req = Some(ClipReq::Set(t, cmd == Cmd::ClipCut));
                }
            }
            Cmd::CopyText(what) => {
                let t = self.panels[self.active].text_of(what);
                if !t.is_empty() {
                    self.clip_text = Some(t);
                    if let Some(rp) = &self.repaint {
                        rp.request();
                    }
                }
            }
            Cmd::RunStay => {
                let p = &self.panels[self.active];
                match p.current().filter(|e| !e.is_dir && !remote::is_remote(&e.path) && p.arc.is_none()) {
                    Some(e) => {
                        let (line, dir) = (format!("\"{}\"", e.path.display()), p.path.clone());
                        self.report(util::run_shell(&line, &dir, true));
                    }
                    None => self.open_current(),
                }
            }
            Cmd::ClipPaste => self.clip_req = Some(ClipReq::Paste),
            Cmd::DirSizes => self.act().count_all_dirs(),
            Cmd::SaveSel | Cmd::LoadSel => {
                let path = self.act().path.join("selection.txt").to_string_lossy().into_owned();
                self.open_modal(Modal::SelFile { save: cmd == Cmd::SaveSel, path });
            }
        }
    }

    /// Context menu for row `i` of the active panel (Shift+F10, right button held).
    fn context_menu(&mut self, i: usize) {
        let p = &mut self.panels[self.active];
        if i < p.entries.len() {
            p.cursor = i;
        }
        // Windows, real folder: Explorer's own menu; archives get ours.
        if cfg!(windows) && p.arc.is_none() {
            let t = p.targets();
            if !t.is_empty() {
                self.shell_menu = Some(t);
                return;
            }
        }
        let at = self.pointer;
        let km = &self.keymap;
        let label = |c: Cmd| {
            let i = ACTIONS.iter().position(|a| a.2 == c);
            let name = i.map_or_else(|| tr("open").to_string(), |i| tr(ACTIONS[i].1).to_string());
            match i.map(|i| keys::list_label(&km[i])).filter(|k| !k.is_empty()) {
                Some(k) => format!("{name}   ({})", k.split(';').next().unwrap_or("").trim()),
                None => name,
            }
        };
        // Entries by command name, like the menu and the button bar.
        let ids = ["open", "view", "edit", "clip_cut", "clip_copy", "clip_paste", "copy", "move", "copy_same", "rename", "delete", "pack", "calc_space", "properties"];
        let ids = if p.arc.is_none() { &ids[..] } else { &ids[..ids.len() - 1] };
        let mut items: Vec<_> = ids.iter().filter_map(|id| App::command(id)).map(|(_, c)| Some((label(c), PickAct::Run(c)))).collect();
        if p.arc.is_none() {
            let t = p.targets();
            for (pi, x) in plugin::all().iter().enumerate().filter(|(_, x)| plugin::enabled().any(|e| e.id() == x.id())) {
                let cmds = x.commands();
                items.extend(x.context_items(&t).into_iter().filter_map(|ci| cmds.get(ci).map(|c| Some((tr(c.label).to_string(), PickAct::Run(Cmd::Plugin(pi, ci)))))));
            }
        }
        self.pop = Some(PopMenu { items, open_at: at });
    }

    /// Ctrl+L: size of the targets (folders counted on a thread).
    fn calc_space(&mut self) {
        let targets = self.panels[self.active].targets();
        if targets.is_empty() {
            return;
        }
        let (out, rp) = (self.bg_msg.clone(), self.repaint.clone());
        std::thread::spawn(move || {
            let (mut files, mut dirs, mut bytes) = (0u64, 0u64, 0u64);
            let mut stack = targets;
            while let Some(p) = stack.pop() {
                let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
                if md.is_dir() {
                    dirs += 1;
                    if let Ok(rd) = std::fs::read_dir(&p) {
                        stack.extend(rd.flatten().map(|e| e.path()));
                    }
                } else {
                    files += 1;
                    bytes += md.len();
                }
            }
            let msg = trf("space_result", &[&util::fmt_size(bytes), &util::fmt_grouped(bytes), &files.to_string(), &dirs.to_string()]);
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
            if let Some(rp) = rp {
                rp.request();
            }
        });
    }

    /// Runs a chosen `Modal::Pick` item.
    fn pick_act(&mut self, a: PickAct) {
        match a {
            PickAct::Go(side, p) => {
                self.active = side;
                let _ = self.panels[side].load(&p, None);
            }
            PickAct::Run(c) => self.run_cmd(c),
            PickAct::SetCmd(s) => self.cmd_set(s),
            PickAct::Tab(side, i) => self.panels[side].select_tab(i),
            PickAct::TabDo(side, i, op) => self.tab_op(side, i, op),
            PickAct::HotAdd(p) => {
                self.settings.hotlist.push(hotlist::Hot { path: p.to_string_lossy().into_owned(), ..Default::default() });
                self.settings.save();
            }
            PickAct::HotRemove(p) => {
                let s = p.to_string_lossy().into_owned();
                self.settings.hotlist.retain(|h| h.path != s);
                self.settings.save();
            }
            PickAct::HotMenu(menu) => {
                let items = hotlist::items(&self.settings.hotlist, &menu, self.active);
                self.open_modal(Modal::Pick { title: menu, items, sel: 0, letters: false });
            }
            PickAct::HotEdit => {
                let list = self.settings.hotlist.clone();
                self.open_modal(Modal::Hotlist { list, sel: 0 });
            }
            PickAct::Bar(side, i, op) => self.bar_op(side, i, op),
            PickAct::Pin(side, id) => self.pin(side, &id),
        }
    }

    /// Right click on a tab.
    fn tab_menu(&mut self, side: usize, i: usize) {
        use tabs::Lock;
        let t = &self.panels[side].tabs;
        let Some(tab) = t.list().get(i) else { return };
        let item = |label: String, op: TabOp| Some((label, PickAct::TabDo(side, i, op)));
        let lock = |l: Lock, key: &'static str| if tab.lock == l { item(tr("tab_unlock").into(), TabOp::Lock(Lock::Free)) } else { item(tr(key).into(), TabOp::Lock(l)) };
        let mut items = vec![
            item(tr("tab_copy").into(), TabOp::Copy),
            item(tr("tab_other").into(), TabOp::Other),
            item(tr("tab_rename").into(), TabOp::Rename),
            None,
            lock(Lock::Fixed, "tab_lock"),
            lock(Lock::Home, "tab_lock_home"),
        ];
        if t.list().len() > 1 {
            items.push(None);
            if tab.lock == Lock::Free {
                items.push(item(tr("close_tab").into(), TabOp::Close));
            }
            items.push(item(tr("close_other_tabs").into(), TabOp::CloseOthers));
            items.push(item(tr("tab_close_same").into(), TabOp::CloseSame));
        }
        if !t.closed().is_empty() {
            items.push(None);
            items.extend(t.closed().iter().enumerate().map(|(k, c)| item(trf("tab_reopen", &[&c.path.to_string_lossy()]), TabOp::Reopen(k))));
        }
        self.pop = Some(PopMenu { items, open_at: self.pointer });
    }

    fn tab_op(&mut self, side: usize, i: usize, op: TabOp) {
        let p = &mut self.panels[side];
        let Some(path) = p.tabs.list().get(i).map(|t| t.path.clone()) else { return };
        match op {
            TabOp::Copy => p.open_tab(path, true),
            TabOp::Other => self.panels[side ^ 1].open_tab(path, true),
            TabOp::Rename => {
                let name = p.tabs.list()[i].name.clone();
                self.open_modal(Modal::TabName { side, tab: i, name });
            }
            TabOp::Lock(l) => p.tabs.lock(i, l),
            TabOp::Close => p.close_tab(i),
            TabOp::CloseOthers => {
                p.select_tab(i);
                p.tabs.close_others();
            }
            TabOp::CloseSame => p.tabs.close_same(),
            TabOp::Reopen(k) => p.reopen_tab(k),
        }
    }

    /// The program F3 starts for a file, with its parameters; None: the quick view shows it.
    /// An empty one: the OS default application.
    fn view_program(&self, kind: Option<ViewKind>, ext: &str) -> Option<(&str, &str)> {
        let s = &self.settings;
        let (prog, args) = match kind {
            Some(ViewKind::Picture) if s.viewer_use_external && plugin::image(ext) => (&s.viewer_path, &s.viewer_args),
            Some(ViewKind::Picture) => return None,
            Some(ViewKind::Text) => (&s.text_path, &s.text_args),
            _ if VIDEOS.contains(&ext.to_lowercase().as_str()) => (&s.video_path, &s.video_args),
            _ => (&s.text_path, &s.text_args),
        };
        let inside = matches!(kind, Some(ViewKind::Picture | ViewKind::Text));
        (!inside || !prog.trim().is_empty()).then_some((prog.trim(), args))
    }

    /// F3 in an archive: the quick view for what it can show there, else the same as Enter.
    fn view_in_archive(&mut self) {
        let p = &self.panels[self.active];
        let shows = p.current().is_some_and(|e| !e.is_dir && peek::fits(e.size) && self.view_program(plugin::view_kind(&e.name, None), e.ext()).is_none());
        if !shows {
            self.open_current();
        } else if self.qv.is_none() {
            self.qv = Some((self.active ^ 1, None));
        }
    }

    /// F3: a program from Preferences, if there is one for such files, else the built-in quick
    /// view; what that does not show opens in the OS default application.
    fn view_current(&mut self) {
        let p = &self.panels[self.active];
        let Some(e) = p.current().filter(|e| !e.is_dir) else { return };
        let (file, name, ext) = (e.path.clone(), e.name.clone(), e.ext().to_string());
        self.view(&file, &name, &ext);
    }

    /// F3 on `file`: the quick view follows the cursor, so the panel goes there.
    fn view_file(&mut self, file: &Path) {
        let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else { return };
        let (name, ext) = (name.to_string_lossy(), file.extension().unwrap_or_default().to_string_lossy());
        if self.act().load(dir, Some(&name)).is_ok() {
            self.view(file, &name, &ext);
        }
    }

    fn view(&mut self, file: &Path, name: &str, ext: &str) {
        let (dir, other) = (&self.panels[self.active].path, &self.panels[self.active ^ 1].path);
        match self.view_program(plugin::view_kind(name, Some(file)), ext) {
            Some((prog, args)) => {
                let r = if prog.is_empty() { util::open_system(file) } else { extensions::run_program(prog, args, file, dir, other, &[]) };
                self.report(r);
            }
            None if self.qv.is_none() => self.qv = Some((self.active ^ 1, None)),
            None => {}
        }
    }

    /// Deletes from the file system, or from the archive the active panel shows.
    fn start_delete(&mut self, sources: Vec<PathBuf>, trash: bool) {
        if let Some(r) = plugin::delete(&sources) {
            self.report(r);
            self.panels.iter_mut().for_each(Panel::refresh);
            return;
        }
        if sources.first().is_some_and(|s| remote::is_remote(s)) {
            self.jobs.add(JobKind::Delete, job_label(&sources), None, remote::delete(sources));
            return;
        }
        match self.arc_of(self.active) {
            Some((file, _, pw)) => {
                let items: Vec<String> = sources.iter().filter_map(|s| archive::inner_name(&file, s)).collect();
                self.jobs.add(JobKind::Update, job_label(&sources), None, move |p| archive::modify(&file, &items, &[], "", pw.as_deref(), p));
            }
            None => self.jobs.add_delete(job_label(&sources), sources, trash),
        }
    }

    /// Drop target under `at` in a visible panel (not one covered by quick view).
    fn drop_at(&self, at: Option<Pos>) -> Option<(usize, PathBuf, Rect)> {
        let at = at?;
        let covered = self.qv.as_ref().map(|q| q.0);
        (0..2).filter(|s| Some(*s) != covered).find_map(|s| self.panels[s].drop_target(at).map(|(p, r)| (s, p, r)))
    }

    /// Drag between the panels (drop = copy, Shift = move, onto a folder
    /// row = into it); over another program the OS drag & drop takes the files.
    fn drag_ui(&mut self, f: &mut Frame) {
        if f.input().dragged.is_some_and(|d| d != guirust::Dragged::Cancelled) {
            self.panels.iter_mut().for_each(Panel::refresh);
        }
        let Some((from, paths)) = &self.drag else { return };
        let (from, n) = (*from, paths.len());
        let inp = f.input();
        let (at, down, shift) = (inp.pointer, inp.down[0], inp.mods.shift);
        // Another program's window may also lie over this one.
        let outside = at.is_none_or(|p| !f.screen().contains(p)) || (f.window.is_some() && util::pointer_on_other_app());
        // Other programs know only files of the file system. They copy, as a drop here does.
        if down && outside && self.panels[from].arc.is_none() && paths.iter().all(|p| p.is_absolute()) {
            f.drag_files(paths, false);
            self.drag = None;
            return;
        }
        // Within a result list the files come from elsewhere, but it is still the same panel.
        let target = self.drop_at(at).filter(|(side, dest, _)| (*side != from || *dest != self.panels[from].path) && !not_there(paths, dest).is_empty());
        // Real files onto the button bar: buttons (or a button's program / folder).
        let on_bar = at.filter(|p| self.bar_under(*p).is_some() && self.panels[from].arc.is_none() && !remote::is_remote(&self.panels[from].path));
        if down {
            let what = if n == 1 { paths[0].file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() } else { trf("n_items", &[&n.to_string()]) };
            let (label, rect) = match on_bar {
                Some(p) => (self.bar_drop_label(p), self.bar_under(p)),
                None if target.is_none() => (what, None),
                None => (format!("{} {what}", if shift { tr("move") } else { tr("copy") }), target.as_ref().map(|t| t.2)),
            };
            f.ui(|ui| paint_drag(ui, at, rect, &label));
            return;
        }
        let paths = self.drag.take().map(|d| d.1).unwrap_or_default();
        if let Some(p) = on_bar {
            self.bar_drop(p, paths);
            return;
        }
        let Some((_, dest, _)) = target else { return };
        self.active = from;
        let kind = if shift { JobKind::Move } else { JobKind::Copy };
        self.open_modal(Modal::Transfer { kind, sources: not_there(&paths, &dest), dest: dest.to_string_lossy().into_owned(), opts: copy::Opts::default() });
    }

    /// Re-runs the automatic preview when the active panel's file changes.
    fn preview_update(&mut self) {
        use std::sync::atomic::Ordering;
        let p = &self.panels[self.active];
        let file = p.current().filter(|e| !e.is_dir && p.arc.is_none()).map(|e| e.path.clone());
        if file == self.preview_for {
            return;
        }
        self.preview_for = file.clone();
        // The tab was closed by the user (only our Arc is left).
        if self.preview.as_ref().is_some_and(|s| Arc::strong_count(s) == 1) {
            self.preview = None;
            self.preview_off = Some(p.path.clone());
        }
        if self.preview_off.as_ref().is_some_and(|d| *d != p.path) {
            self.preview_off = None;
        }
        let Some(file) = file else { return };
        let Some((name, job)) = plugin::preview(&file, &p.path) else { return };
        if self.preview_off.is_some() {
            return;
        }
        let slot = match &self.preview {
            Some(s) => s.clone(),
            None => {
                let s: Arc<Mutex<Option<String>>> = Default::default();
                self.side.push(plugin::Tab::Pane(Box::new(plugins::ini::TextPane::new(name, s.clone()))));
                self.side_tab = self.side.len() - 1;
                self.preview = Some(s.clone());
                s
            }
        };
        let seq = self.preview_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let (counter, rp) = (self.preview_seq.clone(), self.repaint.clone());
        std::thread::spawn(move || {
            let text = job();
            // A newer cursor position started another job: drop this result.
            if counter.load(Ordering::Relaxed) == seq {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
                if let Some(rp) = rp {
                    rp.request();
                }
            }
        });
    }

    fn pop_menu_ui(&mut self, f: &mut Frame) {
        let Some(m) = &mut self.pop else { return };
        let at = m.open_at.take();
        let items = &m.items;
        let shown = f.ui(|ui| {
            ui.context_menu("pop", at, |ui| {
                let mut pick = None;
                for it in items {
                    match it {
                        Some((label, act)) => {
                            if ui.menu_item(label, "").clicked {
                                pick = Some(act.clone());
                            }
                        }
                        None => gfx::menu_line(ui),
                    }
                }
                pick
            })
        });
        match shown {
            None => self.pop = None,
            Some(None) => {}
            Some(Some(act)) => {
                self.pop = None;
                self.pick_act(act);
            }
        }
    }

    fn shell_menu_ui(&mut self, f: &mut Frame) {
        if let Some(paths) = self.shell_menu.take() {
            let hwnd = f.window.and_then(|w| w.native_handle());
            // No window (headless shots): the shell's dialogs simply get no owner.
            // The shell takes `remote:name` for a link and offers what cannot work on it.
            let shell = if paths.iter().any(|p| remote::is_remote(p)) {
                None
            } else {
                match shellmenu::ShellMenu::new(hwnd.unwrap_or(0), &paths, f.input().mods.shift) {
                    Ok(m) => Some(m),
                    Err(e) => {
                        self.message = Some(trf("err_shell_menu", &[&e]));
                        None
                    }
                }
            };
            let ext: Vec<(String, usize, usize)> = plugin::all()
                .iter()
                .enumerate()
                .filter(|(_, p)| plugin::enabled().any(|e| e.id() == p.id()))
                .flat_map(|(pi, p)| {
                    let cmds = p.commands();
                    p.context_items(&paths).into_iter().filter_map(move |ci| cmds.get(ci).map(|c| (tr(c.label).to_string(), pi, ci)))
                })
                .collect();
            if shell.is_some() || !ext.is_empty() {
                self.ctx = Some(CtxMenu { shell, ext, targets: paths, open_at: f.input().pointer });
            }
        }
        let Some(m) = &mut self.ctx else { return };
        let at = m.open_at.take();
        let (shell, ext) = (m.shell.as_ref(), &m.ext);
        let shown = f.ui(|ui| {
            ui.context_menu("ctx", at, |ui| {
                let mut pick = None;
                if ui.menu_item(tr("bar_add"), "").clicked {
                    pick = Some(CtxPick::AddToBar);
                }
                gfx::menu_line(ui);
                for (label, pi, ci) in ext {
                    if ui.menu_item(label, "").clicked {
                        pick = Some(CtxPick::Ext(*pi, *ci));
                    }
                }
                if let Some(s) = shell {
                    if !ext.is_empty() && !s.items.is_empty() {
                        gfx::menu_line(ui);
                    }
                    shell_items(ui, &s.items, &mut pick, true);
                }
                pick
            })
        });
        match shown {
            None => self.ctx = None,
            Some(None) => {}
            Some(Some(pick)) => {
                let m = self.ctx.take().unwrap();
                match pick {
                    CtxPick::Ext(pi, ci) => self.run_plugin_on(pi, ci, &m.targets),
                    CtxPick::AddToBar => self.bar_add(false, &m.targets),
                    CtxPick::Shell(id) => match m.shell.as_ref().map(|s| s.invoke(id)) {
                        Some(Ok(true)) => self.panels.iter_mut().for_each(Panel::refresh),
                        Some(Err(e)) => self.message = Some(trf("err_shell_menu", &[&e])),
                        _ => {}
                    },
                }
            }
        }
    }

    /// Files dropped by the OS drag & drop: from outside, or our own that left the window and came back.
    fn file_drop(&mut self, f: &mut Frame) {
        let inp = f.input();
        let (hovering, dropped, at) = (!inp.hovered_files.is_empty(), inp.dropped_files.clone(), inp.pointer);
        let target = self.drop_at(at);
        if hovering {
            f.ui(|ui| paint_drag(ui, None, target.as_ref().map(|t| t.2), ""));
        }
        if !dropped.is_empty() {
            self.dropped(at, dropped);
        }
    }

    fn dropped(&mut self, at: Option<Pos>, dropped: Vec<PathBuf>) {
        if let Some(p) = at.filter(|p| self.bar_under(*p).is_some()) {
            self.bar_drop(p, dropped);
            return;
        }
        let (side, dest) = self.drop_at(at).map(|t| (t.0, t.1)).unwrap_or((self.active, self.panels[self.active].path.clone()));
        let sources = not_there(&dropped, &dest);
        if sources.is_empty() {
            return;
        }
        self.active = side;
        self.open_modal(Modal::Transfer { kind: JobKind::Copy, sources, dest: dest.to_string_lossy().into_owned(), opts: copy::Opts::default() });
    }

    /// Resolves a user-typed path relative to the active panel.
    fn resolve(&self, s: &str) -> PathBuf {
        let p = PathBuf::from(s.trim());
        // "remote:srv/x" and other extension roots are absolute too (a drive letter is "C:").
        let virtual_root = s.trim().find([':', '/', '\\']).is_some_and(|i| i > 1 && s.trim()[i..].starts_with(':'));
        if p.is_absolute() || virtual_root { p } else { self.panels[self.active].path.join(p) }
    }

    /// The active panel to a typed path: a folder, an archive or a file (its folder, the cursor on it).
    fn go_to(&mut self, s: &str) {
        let s = s.trim().trim_matches('"');
        if s.is_empty() {
            return;
        }
        // "C:" alone would be the drive's current folder.
        let mut p = if s.len() == 2 && s.ends_with(':') { PathBuf::from(format!("{s}\\")) } else { self.resolve(s) };
        // ".." and "/" out of the way; an extension's path ("remote:...") stays as typed.
        if p.is_absolute() {
            p = util::absolute(&p);
        }
        if self.act().load(&p, None).is_err() && p.is_file() {
            if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
                let _ = self.act().load(dir, Some(&name.to_string_lossy()));
            }
        }
    }

    /// Command line: `cd <dir>` navigates the active panel, anything else runs in the shell.
    /// `stay`: the command's window remains open.
    fn run_cmdline(&mut self, stay: bool) {
        let line = std::mem::take(&mut self.cmdline);
        self.cmd_caret = None;
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if let Some(dir) = line.strip_prefix("cd ").or_else(|| (line == "cd..").then_some("..")) {
            self.go_to(dir);
            return;
        }
        settings::remember(&mut self.settings.cmd_history, line, 50);
        self.settings.save();
        let dir = self.act().path.clone();
        let r = util::run_shell(line, &dir, stay);
        self.report(r);
    }

    fn confirm_modal(&mut self) {
        let modal = std::mem::replace(&mut self.modal, Modal::None);
        match modal {
            Modal::None => {}
            Modal::Transfer { kind, sources, dest, opts } => {
                let mut dest = self.resolve(&dest);
                // To, from or between remote file systems (FTP, SFTP, S3...).
                if remote::is_remote(&dest) || sources.first().is_some_and(|s| remote::is_remote(s)) {
                    settings::remember(&mut self.settings.dest_history, &dest.to_string_lossy(), 20);
                    self.settings.save();
                    let mut rename = None;
                    // A single item with a new name as the last part (the folder must exist locally).
                    if let [one] = sources.as_slice() {
                        let n = dest.to_string_lossy().trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string();
                        let own = one.to_string_lossy().trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string();
                        if !remote::is_remote(&dest) && !dest.is_dir() && !n.is_empty() && n != own {
                            rename = Some(n);
                            dest = dest.parent().map(Path::to_path_buf).unwrap_or(dest);
                        }
                    }
                    let mv = kind == JobKind::Move;
                    self.jobs.add(kind, job_label(&sources), None, remote::transfer(sources, dest, mv, rename));
                    self.jobs.placed();
                    return;
                }
                // One item with its own name as the target's last part: the folder is the target.
                if let [one] = sources.as_slice() {
                    if dest.file_name() == one.file_name() && dest.parent().is_some_and(Path::is_dir) {
                        dest = dest.parent().map(Path::to_path_buf).unwrap_or(dest);
                    }
                }
                // `D:\\Backup\\*.bak` or a new name for one item: the folder is the target,
                // the last part renames on the way (copy.rs applies it as a mask).
                let mut opts = copy::Opts { rename: None, only: opts.only.trim().to_string(), ..opts };
                if !dest.is_dir() {
                    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let parent = dest.parent().map(Path::to_path_buf).unwrap_or_default();
                    let mask = name.contains(['*', '?']);
                    if parent.is_dir() && (mask || sources.len() == 1) && !name.is_empty() {
                        opts.rename = Some(name);
                        dest = parent;
                    }
                }
                let folder = dest.clone();
                settings::remember(&mut self.settings.dest_history, &folder.to_string_lossy(), 20);
                self.settings.save();
                let mv = kind == JobKind::Move;
                if let Some((file, inner, pw)) = self.arc_of(self.active) {
                    // Out of an archive: extract (and delete from it on move).
                    let items: Vec<String> = sources.iter().filter_map(|s| archive::inner_name(&file, s)).collect();
                    if !dest.is_dir() {
                        self.message = Some(trf("err_target_missing", &[&dest.to_string_lossy()]));
                        return;
                    }
                    self.jobs.add(JobKind::Extract, job_label(&sources), None, move |p| {
                        archive::extract(&file, &inner, &items, Some(&dest), pw.as_deref(), p)?;
                        if mv { archive::modify(&file, &items, &[], "", pw.as_deref(), p) } else { Ok(()) }
                    });
                    self.jobs.placed();
                } else if let Some((file, inner)) = (!dest.is_dir()).then(|| archive::split(&dest)).flatten() {
                    // Into an archive: rewrite it with the new files added.
                    let pw = self.arc_of(self.active ^ 1).filter(|a| a.0 == file).and_then(|a| a.2);
                    self.jobs.add(JobKind::Update, job_label(&sources), None, move |p| {
                        archive::modify(&file, &[], &sources, &inner, pw.as_deref(), p)?;
                        if mv { ops::remove_all(&sources) } else { Ok(()) }
                    });
                    self.jobs.placed();
                } else if dest.is_dir() {
                    if kind == JobKind::Move {
                        if let Some(n) = sources.first().and_then(|s| s.file_name()) {
                            let n = n.to_string_lossy();
                            let n = opts.rename.as_deref().map_or_else(|| n.to_string(), |m| copy::apply_mask(m, &n));
                            self.move_focus.push((dest.clone(), n));
                        }
                    }
                    self.jobs.add_transfer_opts(kind, job_label(&sources), sources, dest, self.rules.current().clone(), opts);
                    self.jobs.placed();
                } else {
                    self.message = Some(trf("err_target_missing", &[&dest.to_string_lossy()]));
                }
            }
            Modal::Delete { sources, trash } => self.start_delete(sources, trash),
            Modal::Pick { .. } | Modal::Columns { .. } => {}
            Modal::CopySame { from, name } => {
                let name = name.trim();
                let Some(parent) = from.parent() else { return };
                let to = parent.join(name);
                if name.is_empty() || to == from {
                    return;
                }
                self.jobs.add(JobKind::Copy, job_label(std::slice::from_ref(&from)), None, ops::copy_as(from, to));
            }
            Modal::NewFile { name } => {
                let name = name.trim().to_string();
                if name.is_empty() {
                    return;
                }
                let path = self.resolve(&name);
                // Shift+F4: an existing file is just opened.
                if !path.exists() {
                    if let Err(e) = std::fs::File::create(&path) {
                        self.message = Some(trf("err_create", &[&e.to_string()]));
                        return;
                    }
                }
                let dir = self.act().path.clone();
                let focus = path.file_name().map(|n| n.to_string_lossy().into_owned());
                let _ = self.act().load(&dir, focus.as_deref());
                self.run_cmd(Cmd::Edit);
            }
            Modal::Filter { mask } => {
                settings::remember(&mut self.settings.mask_history, &mask, 20);
                self.settings.save();
                self.act().set_filter(Filter::Mask(mask));
            }
            Modal::BarImport { side, path } => {
                let path = self.resolve(&path);
                self.bar_import(side, &path);
            }
            Modal::SelFile { save, path } => {
                let path = self.resolve(&path);
                if save {
                    let lines: Vec<String> = self.act().marked_paths().iter().map(|p| p.to_string_lossy().into_owned()).collect();
                    if let Err(e) = std::fs::write(&path, lines.join("\r\n")) {
                        self.message = Some(trf("err_create", &[&e.to_string()]));
                    }
                } else {
                    match std::fs::read_to_string(&path) {
                        Ok(t) => {
                            let items: Vec<String> = t.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
                            self.act().mark_listed(&items);
                        }
                        Err(e) => self.message = Some(trf("err_open", &[&e.to_string()])),
                    }
                }
            }
            Modal::Pack { sources, dir, name, format, level, password, move_files, vol } => {
                let name = name.trim();
                if name.is_empty() || name.contains(['/', '\\']) {
                    return;
                }
                let Some(volumes) = vol.volumes() else {
                    self.message = Some(tr("err_vol_size").into());
                    return;
                };
                let folder = self.resolve(&dir);
                settings::remember(&mut self.settings.dest_history, &folder.to_string_lossy(), 20);
                self.settings.save();
                let dest = folder.join(name);
                let opts = archive::PackOpts { format, level, password, volumes };
                self.jobs.add(JobKind::Pack, job_label(&sources), None, move |p| {
                    if move_files { archive::pack_move(&sources, &dest, &opts, p) } else { archive::pack(&sources, &dest, &opts, p).map(drop) }
                });
            }
            Modal::Unpack { archives, dest, password, subfolder } => {
                let dest = self.resolve(&dest);
                let pw = (!password.is_empty()).then_some(password);
                self.jobs.add(JobKind::Extract, job_label(&archives), None, move |p| {
                    archives.iter().try_for_each(|a| {
                        let d = if subfolder { dest.join(archive::stem(a)) } else { dest.clone() };
                        archive::extract(a, "", &[], Some(&d), pw.as_deref(), p)
                    })
                });
            }
            Modal::Password { side, pw } => self.panels[side].set_password(pw),
            Modal::Mkdir { name, side } => {
                let name = name.trim().to_string();
                if name.is_empty() {
                    return;
                }
                let base = self.panels[side].path.clone();
                if remote::is_remote(&base) {
                    let path = remote::child(&base, &name, true);
                    self.jobs.add(JobKind::Copy, name, None, remote::make_dir(path));
                    return;
                }
                let path = if PathBuf::from(&name).is_absolute() { PathBuf::from(&name) } else { base.join(&name) };
                match std::fs::create_dir_all(&path) {
                    Ok(()) => {
                        let first = PathBuf::from(&name).components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
                        let _ = self.panels[side].load(&base, first.as_deref());
                    }
                    Err(e) => self.message = Some(trf("err_create", &[&e.to_string()])),
                }
            }
            Modal::Rename { from, name } => {
                let name = name.trim();
                if remote::is_remote(&from) {
                    if name.is_empty() || name.contains(['/', '\\']) {
                        return;
                    }
                    let dir = from.to_string_lossy().trim_end_matches(['/', '\\']).rsplit_once(['/', '\\']).map(|x| PathBuf::from(x.0)).unwrap_or_default();
                    let to = remote::child(&dir, name, true);
                    if to != from {
                        self.jobs.add(JobKind::Move, name.to_string(), None, remote::rename_job(from, to));
                    }
                    return;
                }
                let Some(parent) = from.parent() else { return };
                let to = parent.join(name);
                if name.is_empty() || to == from {
                    return;
                }
                // Case-only renames are allowed: on Windows the target "exists" as the source.
                if to.exists() && !name.eq_ignore_ascii_case(&from.file_name().unwrap_or_default().to_string_lossy()) {
                    self.message = Some(trf("err_exists", &[name]));
                    return;
                }
                match std::fs::rename(&from, &to) {
                    Ok(()) => {
                        comments::renamed(&[(from, to)]);
                        let dir = self.act().path.clone();
                        let _ = self.act().load(&dir, Some(name));
                        let other = &mut self.panels[self.active ^ 1];
                        if other.path == dir {
                            other.refresh()
                        }
                    }
                    Err(e) => self.message = Some(trf("err_rename", &[&e.to_string()])),
                }
            }
            Modal::GoTo { path } => {
                let p = self.resolve(&path);
                let _ = self.act().load(&p, None);
            }
            Modal::Quit { .. } => self.quit = true,
            Modal::TabName { side, tab, name } => self.panels[side].tabs.rename(tab, &name),
            Modal::Attributes(form) => self.jobs.add(JobKind::Attributes, job_label(&form.sources), None, form.job()),
            Modal::Comment { path, text } => {
                if let Err(e) = comments::set(&path, &text) {
                    self.message = Some(trf("err_create", &[&e.to_string()]));
                }
                self.panels.iter_mut().for_each(Panel::reread_fields);
            }
            Modal::SaveView { name } => {
                let name = name.trim().replace('|', "/");
                if !name.is_empty() {
                    let v = self.view_now(name);
                    match self.settings.views.iter_mut().find(|o| o.name == v.name) {
                        Some(old) => *old = v,
                        None => self.settings.views.push(v),
                    }
                    self.settings.save();
                }
            }
            Modal::Vault { pw, .. } => {
                if let Err(err) = vault::unlock(&pw) {
                    self.open_modal(Modal::Vault { pw: String::new(), err });
                }
            }
            Modal::BarButton { side, at, new, b } => {
                let bar = self.bar(side);
                if new {
                    bar.insert(at.min(bar.len()), b);
                } else if let Some(slot) = bar.get_mut(at) {
                    *slot = b;
                }
                toolbar::save(side, bar);
            }
            Modal::Hotlist { mut list, .. } => {
                list.retain(|h| !h.path.trim().is_empty());
                self.settings.hotlist = list;
                self.settings.save();
            }
            Modal::SelectGroup { on, dirs, mask } => {
                settings::remember(&mut self.settings.mask_history, &mask, 20);
                self.settings.save();
                self.act().mark_mask(&mask, on, dirs);
            }
        }
    }

    /// The dialog's title, and what it is about if that does not fit in the title bar.
    fn modal_title(&self, p: &guirust::paint::Painter) -> (String, Option<String>) {
        let about = match &self.modal {
            Modal::Transfer { sources, .. } => transfer_title(sources, &self.panels),
            Modal::Pack { sources, .. } => summary(sources),
            Modal::Unpack { archives, .. } => summary(archives),
            Modal::Rename { from, .. } | Modal::CopySame { from, .. } | Modal::Comment { path: from, .. } => summary(std::slice::from_ref(from)),
            Modal::Attributes(f) => summary(&f.sources),
            _ => return (self.modal_name().to_string(), None),
        };
        let full = format!("{}: {about}", self.modal_name());
        // The icon at the left, the cross at the right.
        if gfx::width(p, &full) <= self.modal_width() - 90.0 { (full, None) } else { (self.modal_name().to_string(), Some(about)) }
    }

    fn modal_width(&self) -> f32 {
        match self.modal {
            Modal::Pack { .. } | Modal::Unpack { .. } | Modal::BarButton { .. } | Modal::Hotlist { .. } => 640.0,
            Modal::Columns { .. } => 520.0,
            _ => 460.0,
        }
    }

    fn modal_name(&self) -> &str {
        match &self.modal {
            Modal::None => "",
            Modal::Transfer { kind: JobKind::Copy, .. } => tr("copy"),
            Modal::Transfer { .. } => tr("move"),
            Modal::Delete { .. } => tr("delete"),
            Modal::Mkdir { side, .. } if *side != self.active => tr("mkdir_target"),
            Modal::Mkdir { .. } => tr("new_folder"),
            Modal::CopySame { .. } => tr("copy_same"),
            Modal::NewFile { .. } => tr("new_file"),
            Modal::Filter { .. } => tr("filter_custom"),
            Modal::SelFile { save: true, .. } => tr("save_selection"),
            Modal::SelFile { .. } => tr("load_selection"),
            Modal::BarImport { .. } => tr("bar_import"),
            Modal::Pick { title, .. } => title,
            Modal::Rename { .. } => tr("rename"),
            Modal::GoTo { .. } => tr("go_to"),
            Modal::SelectGroup { on: true, .. } => tr("select_group"),
            Modal::SelectGroup { .. } => tr("unselect_group"),
            Modal::Pack { .. } => tr("pack"),
            Modal::Unpack { .. } => tr("unpack"),
            Modal::Password { .. } => tr("password"),
            Modal::BarButton { .. } => tr("bar_properties"),
            Modal::Hotlist { .. } => tr("hotlist"),
            Modal::Quit { .. } => tr("quit"),
            Modal::Vault { .. } => tr("vault_unlock_title"),
            Modal::SaveView { .. } => tr("col_save_view"),
            Modal::TabName { .. } => tr("tab_rename"),
            Modal::Attributes(_) => tr("attributes"),
            Modal::Comment { .. } => tr("comment"),
            Modal::Columns { .. } => tr("col_settings"),
        }
    }

    fn modal_ui(&mut self, ui: &mut Ui) {
        if matches!(self.modal, Modal::Pick { .. }) {
            return self.pick_ui(ui);
        }
        if matches!(self.modal, Modal::Columns { .. }) {
            return self.columns_ui(ui);
        }
        if matches!(self.modal, Modal::None) {
            return;
        }
        let (title, about) = self.modal_title(ui.painter());
        let width = self.modal_width();
        let focus = std::mem::take(&mut self.modal_focus);
        // The key that opened the dialog must not also confirm or cancel it.
        let enter = ui.input().key_pressed(&Key::Named(NamedKey::Enter)) && !focus;
        let esc = ui.input().key_pressed(&Key::Named(NamedKey::Escape)) && !focus;
        let (mut ok, mut cancel) = (enter, esc);
        let work = if matches!(self.modal, Modal::Quit { .. }) { self.running_work() } else { Vec::new() };
        let panels = &self.panels;
        let rules = &mut self.rules;
        let masks = &self.settings.mask_history;
        let dests = &self.settings.dest_history;
        look::dialog(ui, Window::new(title).id("modal").detached(crate::detached()).width(width), |ui| {
            let field_h = |ui: &mut Ui, s: &mut String, salt: &str, password: bool, hist: &[String]| {
                // One for every frame: a focus asked for in the first one stays.
                let id = guirust::ui::Id::new(("modal_field", salt));
                let w = ui.available_width();
                // Before the field: what is typed in the dialog's first frame goes into it.
                if focus {
                    ui.memory().request_focus(id);
                    ui.request_repaint();
                }
                TextEdit::new(s).id(id).width(w).password(password).history(hist).show(ui);
            };
            let field = |ui: &mut Ui, s: &mut String, salt: &str, password: bool| field_h(ui, s, salt, password, &[]);
            // Two halves with the usual gap of a form between them.
            let pair = |ui: &mut Ui, f: &mut dyn FnMut(&mut Ui, usize)| ui.columns(2, |cols| cols.iter_mut().enumerate().for_each(|(i, ui)| f(ui, i)));
            look::body(ui, |ui| {
            if let Some(about) = &about {
                ui.label_wrapped(about);
            }
            match &mut self.modal {
                Modal::None => {}
                Modal::Transfer { sources, dest, opts, .. } => {
                    look::field(ui, tr("job_to"), |ui| field_h(ui, dest, "dest", false, dests));
                    // Filters, links and rule sets only pay off for folders or several items.
                    let dirs = sources.iter().any(|p| p.is_dir());
                    let many = dirs || sources.len() > 1;
                    if dirs {
                        look::field(ui, tr("only_these"), |ui| {
                            let w = ui.available_width();
                            TextEdit::new(&mut opts.only).id(ui.make_id("modal_only")).width(w).show(ui);
                        });
                    }
                    let mut verify = |ui: &mut Ui| {
                        look::field(ui, tr("verify"), |ui| {
                            let name = |v: Option<copy::Verify>| match v {
                                None => tr("default"),
                                Some(copy::Verify::Off) => tr("verify_off"),
                                Some(copy::Verify::Normal) => tr("verify_normal"),
                                Some(copy::Verify::Strict) => tr("verify_strict"),
                            };
                            let w = ui.available_width();
                            ui.combo_box("modal_verify", name(opts.verify), w, |ui| {
                                for v in [None, Some(copy::Verify::Off), Some(copy::Verify::Normal), Some(copy::Verify::Strict)] {
                                    ui.selectable_value(&mut opts.verify, v, name(v));
                                }
                            });
                        })
                    };
                    if many {
                        pair(ui, &mut |ui, i| {
                            if i == 1 {
                                return verify(ui);
                            }
                            look::field(ui, tr("rule_set"), |ui| {
                                let w = ui.available_width();
                                if rules_ui::set_combo(ui, rules, w) {
                                    rules.save();
                                }
                            });
                        });
                    } else {
                        verify(ui);
                    }
                    if dirs {
                        ui.checkbox(&mut opts.follow_links, tr("follow_links"));
                    }
                    ui.checkbox(&mut opts.permissions, tr("copy_permissions"));
                }
                Modal::Delete { sources, trash } => {
                    let key = if *trash { "trash_confirm" } else { "delete_confirm" };
                    ui.label(trf(key, &[&summary(sources)]));
                }
                Modal::Mkdir { name, side } => {
                    let dir = panels[*side].path.to_string_lossy().into_owned();
                    look::field(ui, &dir, |ui| field(ui, name, "name", false));
                }
                Modal::CopySame { name, .. } | Modal::Rename { name, .. } => look::field(ui, tr("new_name"), |ui| field(ui, name, "name", false)),
                Modal::NewFile { name } => look::field(ui, tr("file_name"), |ui| field(ui, name, "name", false)),
                Modal::Filter { mask } | Modal::SelectGroup { mask, .. } => look::field(ui, tr("mask"), |ui| field_h(ui, mask, "mask", false, masks)),
                Modal::SelFile { path, .. } | Modal::BarImport { path, .. } => look::field(ui, tr("file_name"), |ui| field(ui, path, "path", false)),
                Modal::Pick { .. } | Modal::Columns { .. } => {}
                Modal::GoTo { path } => look::field(ui, tr("folder"), |ui| field(ui, path, "path", false)),
                Modal::Pack { sources, dir, name, format, level, password, move_files, vol } => {
                    let formats = archive::pack_formats();
                    let cur = formats.iter().find(|f| f.ext == format.as_str()).copied();
                    pair(ui, &mut |ui, i| {
                        let w = ui.available_width();
                        if i == 0 {
                            look::field(ui, tr("file_name"), |ui| field(ui, name, "name", false));
                            look::field(ui, tr("folder"), |ui| TextEdit::new(dir).id(ui.make_id("pack_dir")).width(w).history(dests).show(ui));
                            if cur.is_some_and(|f| f.password) {
                                look::field(ui, tr("password"), |ui| TextEdit::new(password).id(ui.make_id("pack_pw")).password(true).width(w).show(ui));
                            }
                            return;
                        }
                        look::field(ui, tr("archive_format"), |ui| {
                            let before = format.clone();
                            ui.combo_box("pack_fmt", &before, w, |ui| {
                                for f in &formats {
                                    ui.selectable_value(format, f.ext.to_string(), f.ext);
                                }
                            });
                            // Keep the file name, swap the suffix.
                            if *format != before {
                                *name = format!("{}.{format}", archive::stem(Path::new(name.as_str())));
                                if vol.mode == 2 && !formats.iter().any(|f| f.ext == format.as_str() && f.separate) {
                                    vol.mode = 1;
                                }
                            }
                        });
                        look::field(ui, tr("level"), |ui| {
                            let mut lv = *level as f32;
                            if ui.slider_sized("", &mut lv, 0.0..=9.0, 1.0, w).changed {
                                *level = lv as u32;
                            }
                        });
                        look::field(ui, tr("volumes"), |ui| {
                            let modes = [tr("vol_one"), tr("vol_split"), tr("vol_separate")];
                            let n = if cur.is_some_and(|f| f.separate) { 3 } else { 2 };
                            const SIZE: (f32, f32) = (60.0, 60.0);
                            let sized = vol.mode > 0;
                            let gap = look::control_gap(ui);
                            ui.horizontal(|ui| {
                                ui.combo_box("pack_vol", modes[vol.mode], if sized { w - SIZE.0 - SIZE.1 - gap * 2.0 } else { w }, |ui| {
                                    for (i, m) in modes.iter().enumerate().take(n) {
                                        ui.selectable_value(&mut vol.mode, i, *m);
                                    }
                                });
                                if sized {
                                    TextEdit::new(&mut vol.size).id(ui.make_id("pack_vol_size")).width(SIZE.0).show(ui);
                                    ui.combo_box("pack_vol_unit", VOL_UNITS[vol.unit], SIZE.1, |ui| {
                                        for (i, u) in VOL_UNITS.iter().enumerate() {
                                            ui.selectable_value(&mut vol.unit, i, *u);
                                        }
                                    });
                                }
                            });
                            if sized && vol.bytes().is_none() {
                                ui.label(tr("err_vol_size"));
                            }
                            // A file over the limit fits a standalone archive only if it compresses below it.
                            if vol.mode == 2 {
                                if let Some(limit) = vol.bytes() {
                                    if let Some(big) = sources.iter().find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > limit)) {
                                        let n = big.file_name().unwrap_or_default().to_string_lossy();
                                        ui.label_wrapped(&trf("vol_too_big", &[&n]));
                                    }
                                }
                            }
                        });
                    });
                    ui.checkbox(move_files, tr("move_files"));
                }
                Modal::Unpack { dest, password, subfolder, .. } => {
                    pair(ui, &mut |ui, i| {
                        let w = ui.available_width();
                        if i == 0 {
                            look::field(ui, tr("folder"), |ui| field_h(ui, dest, "dest", false, dests));
                        } else {
                            look::field(ui, tr("password"), |ui| TextEdit::new(password).id(ui.make_id("unpack_pw")).password(true).width(w).show(ui));
                        }
                    });
                    ui.checkbox(subfolder, tr("subfolder"));
                }
                Modal::Password { pw, side } => {
                    let name = panels[*side].path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    look::field(ui, &trf("password_for", &[&name]), |ui| field(ui, pw, "pw", true));
                }
                Modal::Attributes(f) => {
                    for row in 0..f.bits.len().div_ceil(2) {
                        pair(ui, &mut |ui, i| {
                            let k = row * 2 + i;
                            let Some(v) = f.bits.get_mut(k) else { return };
                            let name = |v: Option<bool>| tr(match v {
                                None => "mr_case_keep",
                                Some(true) => "attr_on",
                                Some(false) => "verify_off",
                            });
                            look::field(ui, &attrs::label(k), |ui| {
                                let w = ui.available_width();
                                ui.combo_box(&format!("modal_attr{k}"), name(*v), w, |ui| {
                                    for o in [None, Some(true), Some(false)] {
                                        ui.selectable_value(v, o, name(o));
                                    }
                                });
                            });
                        });
                    }
                    look::field(ui, tr("modified"), |ui| {
                        ui.right_to_left(|ui| {
                            if ui.button(tr("attr_now")).clicked {
                                f.date = attrs::now();
                            }
                            let w = ui.available_width();
                            TextEdit::new(&mut f.date).id(ui.make_id("modal_date")).hint("2026-12-31 23:59:59").width(w).show(ui);
                        });
                    });
                    if f.sources.iter().any(|s| s.is_dir()) {
                        ui.checkbox(&mut f.deep, tr("attr_deep"));
                    }
                }
                Modal::Comment { text, .. } => look::field(ui, tr("comment"), |ui| field(ui, text, "comment", false)),
                Modal::TabName { name, .. } => look::field(ui, tr("name"), |ui| field(ui, name, "tab_name", false)),
                Modal::SaveView { name, .. } => look::field(ui, tr("name"), |ui| field(ui, name, "view_name", false)),
                Modal::Vault { pw, err } => {
                    look::field(ui, tr("vault_unlock_text"), |ui| field(ui, pw, "vault_pw", true));
                    if !err.is_empty() {
                        ui.label(err.as_str());
                    }
                }
                Modal::Quit { n } => {
                    ui.label(trf("quit_running", &[&n.to_string()]));
                    for w in &work {
                        ui.label_wrapped(w);
                    }
                }
                Modal::Hotlist { list, sel } => hotlist::ui(ui, list, sel),
                Modal::BarButton { b, .. } => {
                    let line = |ui: &mut Ui, label: &str, s: &mut String, salt: &str, hint: &str| {
                        look::field(ui, label, |ui| {
                            let w = ui.available_width();
                            TextEdit::new(s).id(ui.make_id(("bar_field", salt))).hint(hint).width(w).show(ui);
                        })
                    };
                    let program = b.command.is_empty();
                    pair(ui, &mut |ui, i| {
                        let w = ui.available_width();
                        if i == 0 {
                            look::field(ui, tr("bar_command"), |ui| {
                                let cur = b.command_id().and_then(App::command).map_or_else(|| tr("bar_program").to_string(), |(l, _)| l);
                                ui.combo_box("bar_cmd", &cur, w, |ui| {
                                    if ui.selectable(b.command.is_empty(), tr("bar_program")).clicked {
                                        b.command.clear();
                                    }
                                    let all = ACTIONS.iter().map(|a| (a.0.to_string(), tr(a.1).to_string())).chain(plugin_cmds());
                                    for (id, label) in all {
                                        if ui.selectable(b.command_id() == Some(id.as_str()), &label).clicked {
                                            b.command = format!("command.{id}");
                                        }
                                    }
                                });
                            });
                            if program {
                                line(ui, tr("bar_path"), &mut b.path, "path", if cfg!(windows) { "C:\\Program Files\\app.exe" } else { "/usr/bin/app" });
                                line(ui, tr("bar_args"), &mut b.args, "args", "%P %N %T %S");
                                line(ui, tr("bar_dir"), &mut b.dir, "dir", "%P");
                            } else {
                                line(ui, tr("bar_label"), &mut b.label, "label", "");
                            }
                            return;
                        }
                        if program {
                            line(ui, tr("bar_label"), &mut b.label, "label", "");
                        }
                        line(ui, tr("bar_icon"), &mut b.icon, "icon", "tb_view / C:\\x.ico");
                        if program {
                            look::field(ui, tr("bar_show"), |ui| {
                                ui.combo_box("bar_show", tr(b.show.label()), w, |ui| {
                                    for v in toolbar::Show::ALL {
                                        ui.selectable_value(&mut b.show, v, tr(v.label()));
                                    }
                                });
                            });
                            look::field(ui, "", |ui| ui.checkbox(&mut b.admin, tr("bar_admin")));
                        }
                    });
                    if program {
                        ui.label_wrapped(tr("bar_vars"));
                    }
                }
            }
            });
            look::footer(ui, |ui| {
                let ok_label = match self.modal {
                    Modal::Quit { .. } => tr("quit_anyway"),
                    Modal::Transfer { kind: JobKind::Move, .. } => tr("move"),
                    Modal::Transfer { .. } => tr("copy"),
                    Modal::Delete { .. } => tr("delete"),
                    Modal::Pack { .. } => tr("pack"),
                    Modal::Unpack { .. } => tr("unpack"),
                    _ => tr("ok"),
                };
                let ready = if let Modal::Attributes(f) = &self.modal { f.ready() } else { true };
                ok |= look::main_button(ui, ok_label, ready).clicked;
                ok &= ready;
                cancel |= ui.button(tr("cancel")).clicked;
            });
        });
        if cancel {
            if matches!(self.modal, Modal::Vault { .. }) {
                vault::dismiss();
            }
            self.modal = Modal::None;
        } else if ok {
            self.confirm_modal();
        }
    }

    /// Find, tree and Multi-Rename windows, and clipboard requests.
    fn clip_ui(&mut self, f: &Frame) {
        if let Some(req) = self.clip_req.take() {
            match req {
                ClipReq::Set(paths, cut) => {
                    if !f.copy_files(&paths, cut) {
                        self.message = Some(tr("err_clipboard").into());
                    }
                }
                ClipReq::Paste => {
                    if let Some((paths, cut)) = f.files_on_clipboard() {
                        let dest = self.panels[self.active].path.clone();
                        let kind = if cut { JobKind::Move } else { JobKind::Copy };
                        if cut {
                            // Pasted cut files are gone from their place: clear like Explorer.
                            f.copy_files(&[], false);
                        }
                        self.jobs.add_transfer(kind, job_label(&paths), paths, dest, self.rules.current().clone());
                    }
                }
            }
        }
    }

    /// Find, tree and multi-rename: each in its own window (viewport "win:<id>").
    fn tool_window(&mut self, ui: &mut Ui, id: &str, rp: &guirust::RepaintHandle) {
        if let (Some(fd), "find_window") = (&mut self.find, id) {
            match fd.ui(ui, rp) {
                find::Out::None => {}
                find::Out::Close => self.find = None,
                find::Out::Goto(p) => {
                    self.find = None;
                    if let Some(dir) = p.parent() {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                        let _ = self.act().load(dir, name.as_deref());
                    }
                }
                find::Out::Feed(v) => {
                    self.find = None;
                    self.act().feed(v);
                }
            }
        }
        if let (Some(t), "tree_window") = (&mut self.tree, id) {
            match t.ui(ui, self.settings.show_hidden) {
                tree::Out::None | tree::Out::Moved(_) => {}
                tree::Out::Close => self.tree = None,
                tree::Out::Go(p) => {
                    self.tree = None;
                    let _ = self.act().load(&p, None);
                }
            }
        }
        if let (Some(m), "mr_window") = (&mut self.mrename, id) {
            match m.ui(ui) {
                multirename::Out::None => {}
                multirename::Out::Close => self.mrename = None,
                multirename::Out::Renamed => self.panels.iter_mut().for_each(Panel::refresh),
            }
        }
    }

    /// A `Modal::Pick` list: arrows + Enter, a click, or (drives) the first letter.
    fn pick_ui(&mut self, ui: &mut Ui) {
        let focus = std::mem::take(&mut self.modal_focus);
        let Modal::Pick { title, items, sel, letters } = &mut self.modal else { return };
        let n = items.len();
        if n == 0 {
            self.modal = Modal::None;
            return;
        }
        let row = ui.style().row_height;
        let (mut choose, mut cancel, mut moved) = (false, false, focus);
        for k in &ui.input().keys {
            match &k.key {
                Key::Named(NamedKey::ArrowDown) => *sel = (*sel + 1) % n,
                Key::Named(NamedKey::ArrowUp) => *sel = (*sel + n - 1) % n,
                Key::Named(NamedKey::Home) => *sel = 0,
                Key::Named(NamedKey::End) => *sel = n - 1,
                Key::Named(NamedKey::PageDown) => *sel = (*sel + 10).min(n - 1),
                Key::Named(NamedKey::PageUp) => *sel = sel.saturating_sub(10),
                Key::Named(NamedKey::Enter) if !focus => choose = true,
                Key::Named(NamedKey::Escape) if !focus => cancel = true,
                _ => continue,
            }
            moved = true;
        }
        if *letters && !focus {
            let t = ui.input().text.to_lowercase();
            if let Some(i) = t.chars().next().and_then(|ch| items.iter().position(|(l, _)| l.to_lowercase().starts_with(ch))) {
                *sel = i;
                choose = true;
            }
        }
        let mut open = true;
        look::dialog(ui, Window::new(title.as_str()).id("pick_window").detached(crate::detached()).open(&mut open).width(460.0), |ui| {
            let st = ui.style().clone();
            let th = ui.painter().line_height(st.font_size, guirust::text::Family::Proportional);
            let w = ui.available_width() - st.input_padding.x * 2.0;
            // A long path wraps; each row starts where the one before it ends.
            let lines: Vec<Vec<String>> = items.iter().map(|(l, _)| ui.wrap(l, st.font_size, w)).collect();
            let mut tops = vec![0.0];
            for l in &lines {
                tops.push(tops[tops.len() - 1] + row + (l.len() - 1) as f32 * th);
            }
            let mut sa = ScrollArea::vertical().id("pick_list").max_height(tops[n].min(380.0));
            if moved {
                sa = sa.keep_visible(tops[*sel], tops[*sel + 1]);
            }
            look::card_m(ui, 0.0, |ui| sa.show(ui, |ui| {
                let all = ui.allocate(vec2(ui.available_width(), tops[n]));
                for (i, l) in lines.iter().enumerate() {
                    let r = Rect::from_min_max(pos(all.left(), all.top() + tops[i]), pos(all.right(), all.top() + tops[i + 1]));
                    let id = ui.make_id(("pick", i));
                    let hit = ui.interact(r, id, guirust::ui::Sense::CLICK);
                    if i == *sel {
                        ui.painter().rect(r, st.radius.min(6.0), st.active_bg);
                    } else if hit.hovered {
                        ui.painter().rect(r, st.radius.min(6.0), st.hover);
                    }
                    let c = if i == *sel || hit.hovered { st.text_bright } else { st.text };
                    for (k, t) in l.iter().enumerate() {
                        ui.painter().text(pos(r.left() + st.input_padding.x, r.top() + (row - th) * 0.5 + k as f32 * th), t, st.font_size, guirust::text::Family::Proportional, c);
                    }
                    if hit.clicked {
                        *sel = i;
                        choose = true;
                    }
                }
            }));
        });
        if choose {
            let act = items[*sel].1.clone();
            self.modal = Modal::None;
            self.pick_act(act);
        } else if cancel || !open {
            self.modal = Modal::None;
        }
    }

    /// `Modal::Columns`: a search and a check list; each check applies at once.
    fn columns_ui(&mut self, ui: &mut Ui) {
        let focus = std::mem::take(&mut self.modal_focus);
        let Modal::Columns { side, query, sel, rows, made } = &mut self.modal else { return };
        let side = *side;
        let (version, list) = columns::get();
        if made.as_ref().is_none_or(|m| m.0 != *query || m.1 != version) {
            *rows = column_rows(query, list.as_deref(), &self.panels[side].fields);
            *made = Some((query.clone(), version));
            *sel = 0;
        }
        let last = rows.len().saturating_sub(1);
        let (mut toggle, mut cancel, mut moved) = (None, false, false);
        for k in &ui.input().keys {
            let to = match &k.key {
                Key::Named(NamedKey::ArrowDown) => *sel + 1,
                Key::Named(NamedKey::ArrowUp) => sel.saturating_sub(1),
                Key::Named(NamedKey::PageDown) => *sel + 10,
                Key::Named(NamedKey::PageUp) => sel.saturating_sub(10),
                Key::Named(NamedKey::Enter) if !focus => {
                    toggle = Some(*sel);
                    continue;
                }
                Key::Named(NamedKey::Escape) if !focus => {
                    cancel = true;
                    continue;
                }
                _ => continue,
            };
            let up = to < *sel;
            *sel = to.min(last);
            // A group's name is no choice; the first row never is one.
            if matches!(rows.get(*sel), Some(ColRow::Group(_))) {
                *sel = if up { *sel - 1 } else { *sel + 1 };
            }
            moved = true;
        }
        let (cols, fields) = (self.settings.cols, &self.panels[side].fields);
        let mut open = true;
        look::dialog(ui, Window::new(tr("col_settings")).id("columns_window").detached(crate::detached()).open(&mut open).width(520.0), |ui| {
            let id = guirust::ui::Id::new("columns_search");
            if focus {
                ui.memory().request_focus(id);
            }
            look::strip(ui, |ui| {
                let w = ui.available_width();
                TextEdit::new(query).id(id).hint(tr("search")).width(w).show(ui);
            });
            let row = ui.style().row_height;
            // Another search starts at its best match.
            let salt = made.as_ref().map(|m| m.0.as_str()).unwrap_or_default();
            let mut sa = ScrollArea::vertical().id(&format!("columns{salt}")).max_height(480.0);
            if moved {
                sa = sa.keep_visible(*sel as f32 * row, (*sel + 1) as f32 * row);
            }
            sa.show_rows(ui, row, rows.len(), |ui, range| {
                for i in range {
                    let r = Rect::from_min_size(ui.cursor(), vec2(ui.available_width(), row));
                    let (mut on, label, group) = match &rows[i] {
                        ColRow::Group(g) => {
                            let r = ui.allocate(vec2(r.width(), row));
                            let size = (theme::l().font_size * 1.1).round();
                            let th = ui.painter().line_height(size, guirust::text::Family::Strong);
                            ui.painter().text(pos(r.left() + look::INSET, r.center().y - th * 0.5), g, size, guirust::text::Family::Strong, theme::p().text);
                            continue;
                        }
                        ColRow::Standard(k) => (cols[*k], tr(STANDARD_COLS[*k]), ""),
                        ColRow::Field(f) => (fields.contains(&f.key), f.label.as_str(), f.group.as_str()),
                    };
                    // The choices stand on a card, the groups' names on the page.
                    let fill = if i == *sel { theme::p().cursor_inactive } else { ui.style().surface[1] };
                    ui.painter().rect(r, 0.0, fill);
                    ui.allocate(r.size());
                    let inner = Rect::from_min_max(pos(r.left() + look::INSET, r.top()), pos(r.right() - look::INSET, r.bottom()));
                    if ui.scope_at(inner, ("column", i), |ui| ui.checkbox(&mut on, label)).changed {
                        *sel = i;
                        toggle = Some(i);
                    }
                    if !salt.trim().is_empty() || i < 4 + fields.len() {
                        gfx::text_right(ui.painter(), inner.right(), r.center().y, group, theme::p().text_dim);
                    }
                }
            });
        });
        match toggle.and_then(|i| rows.get(i)) {
            Some(ColRow::Standard(k)) => {
                self.settings.cols[*k] ^= true;
                let cols = self.settings.cols;
                self.panels.iter_mut().for_each(|p| p.show_cols(cols));
                self.settings.save();
            }
            Some(ColRow::Field(f)) => {
                let mut keys = self.panels[side].fields.clone();
                match keys.iter().position(|k| *k == f.key) {
                    Some(at) => drop(keys.remove(at)),
                    None => keys.push(f.key.clone()),
                }
                self.panels[side].set_fields(keys.clone());
                self.settings.fields[side] = keys;
                self.settings.save();
            }
            _ => {}
        }
        if cancel || !open {
            self.modal = Modal::None;
        }
    }

    fn poll_job(&mut self, f: &Frame) {
        let done = self.jobs.poll(&f.repaint_handle());
        if done.is_empty() {
            return;
        }
        let mut marks: Vec<Vec<PathBuf>> = Vec::new();
        let mut focus: Vec<(PathBuf, String)> = Vec::new();
        for d in done {
            if let (JobKind::Move, Some(jobs::Redo::Transfer(r))) = (d.kind, &d.redo) {
                if let Some(i) = self.move_focus.iter().position(|m| m.0 == r.dest) {
                    focus.push(self.move_focus.remove(i));
                }
            }
            if let Some(redo) = d.redo {
                // Done items lose their mark, the failed ones keep it for another F5.
                marks.push(d.failed.clone());
                if !d.report.is_empty() {
                    self.summary = Some(Summary { report: d.report, holders: d.holders, closing: None, failed: d.failed, redo });
                }
            }
            match d.result {
                // The user stopped it: nothing to report.
                Err(_) if d.cancelled => {}
                Err(e) => self.message = Some(e),
                Ok(()) if d.kind == JobKind::Test => self.message = Some(tr("test_ok").into()),
                Ok(()) => {
                    if let Some(f) = d.open {
                        let r = util::open_system(&f);
                        self.report(r);
                    }
                }
            }
        }
        for p in &mut self.panels {
            p.refresh();
            for failed in &marks {
                for e in p.entries.iter_mut() {
                    if e.marked && !failed.contains(&e.path) {
                        e.marked = false;
                    }
                }
            }
            // After F6 the target panel's cursor is on the moved item.
            if let Some((_, name)) = focus.iter().find(|(d, _)| *d == p.path) {
                if let Some(i) = p.entries.iter().position(|e| e.name == *name) {
                    p.cursor = i;
                }
            }
        }
    }

    /// After a copy, move or delete with skipped or failed items: the list, the programs
    /// that hold them, and "Retry failed".
    fn summary_ui(&mut self, ui: &mut Ui) {
        let Some(Summary { report, holders, closing, failed, .. }) = &mut self.summary else { return };
        if let Some(r) = closing.as_ref().and_then(|(_, rx)| rx.try_recv().ok()) {
            let name = closing.take().map(|c| c.0).unwrap_or_default();
            match r {
                Ok(()) => holders.retain(|p| p.name != name),
                Err(e) => self.message = Some(trf("err_close_program", &[&name, &e.to_string()])),
            }
        }
        let mut open = true;
        let (mut again, mut close) = (false, false);
        look::dialog(ui, Window::new(tr("summary_title")).id("summary_window").detached(crate::detached()).open(&mut open).width(620.0), |ui| {
            look::body(ui, |ui| {
            ui.label(trf("summary_count", &[&report.len().to_string()]));
            ScrollArea::vertical().id("summary_list").max_height(300.0).show(ui, |ui| {
                for (path, why) in report.iter() {
                    ui.label_wrapped_color(path.to_string_lossy().as_ref(), theme::p().text);
                    ui.label_wrapped(why);
                }
            });
            for p in holders.iter().filter(|p| p.closable) {
                ui.horizontal(|ui| {
                    ui.label(p.name.as_str());
                    let text = if closing.as_ref().is_some_and(|c| c.0 == p.name) { "closing_program" } else { "close_program" };
                    if guirust::ui::Button::new(tr(text)).enabled(closing.is_none()).show(ui).clicked {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let (p, rp) = (p.clone(), ui.repaint_handle());
                        *closing = Some((p.name.clone(), rx));
                        // It waits until the program is gone.
                        std::thread::spawn(move || {
                            let _ = tx.send(locks::close(&p));
                            rp.request();
                        });
                    }
                });
            }
            });
            look::footer(ui, |ui| {
                again = !failed.is_empty() && look::main_button(ui, tr("retry_failed"), true).clicked;
                close = ui.button(tr("close")).clicked;
            });
        });
        if again {
            if let Some(Summary { failed, redo, .. }) = self.summary.take() {
                match redo {
                    jobs::Redo::Transfer(r) => self.jobs.add_transfer_opts(r.kind, job_label(&failed), failed, r.dest, r.rules, r.opts),
                    jobs::Redo::Delete { trash } => self.jobs.add_delete(job_label(&failed), failed, trash),
                }
            }
        } else if !open || close {
            self.summary = None;
        }
    }

    /// Pushes settings into language, palette and panels, then saves the ini.
    fn apply_settings(&mut self) {
        let s = &self.settings;
        plugin::set_disabled(&s.ext_disabled);
        copy::set_tuning(s.copy.clone());
        self.roots = all_roots();
        i18n::load(&s.lang);
        theme::load(&s.style);
        self.restyle = true;
        // New Icons drops the old images; icon files are re-read lazily.
        self.icons = icons::Icons::new(&s.style);
        for p in &mut self.panels {
            p.show_hidden = s.show_hidden;
            p.left_mode = s.left_button;
            p.space_moves = s.space_moves;
            p.dirs_first = s.dirs_first;
            p.set_colors(s);
            // Reload: hidden filter, sort order and display strings are baked in at load.
            p.refresh();
        }
        s.save();
    }

    /// Preferences, drawn in their own window (viewport "prefs").
    fn prefs_ui(&mut self, ui: &mut Ui) {
        if !self.prefs_open {
            self.capture = None;
            return;
        }
        const TABS: [&str; 9] = ["pref_general", "pref_display", "pref_fonts", "pref_programs", "pref_io", "pref_shortcuts", "pref_extensions", "pref_rules", "pref_about"];
        let (c, lay) = (theme::p(), theme::l());
        let mut open = true;
        let mut changed = false;
        let mut link: Option<PathBuf> = None;
        let mut keys_changed = false;
        // Shortcut capture takes the next key press (Esc alone cancels it).
        let capture_on = self.capture.is_some();
        if let Some(i) = self.capture {
            if let Some(combo) = ui.input().keys.iter().find_map(keys::Combo::from_press) {
                self.capture = None;
                if combo.key != "Escape" || combo.ctrl || combo.shift || combo.alt {
                    // A combo belongs to one action only; extension commands come after ACTIONS.
                    let pcmds = plugin_cmds();
                    for (j, v) in self.keymap.iter_mut().enumerate() {
                        if j != i && v.contains(&combo) {
                            v.retain(|x| *x != combo);
                            set_key(&mut self.settings, j, v);
                        }
                    }
                    for (j, (id, _)) in pcmds.iter().enumerate() {
                        let mut v = plugin_keys(&self.settings, id);
                        if ACTIONS.len() + j != i && v.contains(&combo) {
                            v.retain(|x| *x != combo);
                            set_plugin_key(&mut self.settings, id, &v);
                        }
                    }
                    if i < ACTIONS.len() {
                        self.keymap[i] = vec![combo];
                        set_key(&mut self.settings, i, &self.keymap[i]);
                    } else if let Some((id, _)) = pcmds.get(i - ACTIONS.len()) {
                        set_plugin_key(&mut self.settings, id, &[combo]);
                    }
                    keys_changed = true;
                }
            }
        }
        let tab = &mut self.prefs_tab;
        let s = &mut self.settings;
        let (langs, styles) = (&self.langs, &self.styles);
        let keymap = &mut self.keymap;
        // A finished discovery is picked up here (the thread asked for a repaint).
        if let Some(done) = self.apps_job.as_ref().and_then(|j| j.lock().unwrap().take()) {
            self.apps_job = None;
            match done {
                Ok(a) => self.apps = Some(a),
                Err(e) => self.apps_err = e,
            }
        }
        let (apps, apps_job, apps_err, repaint) = (&self.apps, &mut self.apps_job, &mut self.apps_err, &self.repaint);
        let capture = &mut self.capture;
        let key_filter = &mut self.key_filter;
        let rules = &mut self.rules;
        let fonts = &mut self.fonts;
        let (vault_pw, vault_msg) = (&mut self.vault_pw, &mut self.vault_msg);
        let mut rules_changed = false;
        // Extension pages follow the app's own.
        let ext_pages: Vec<&'static dyn plugin::Plugin> = plugin::enabled().filter(|p| p.has_settings()).collect();
        let ext_names: Vec<String> = ext_pages.iter().map(|p| p.name()).collect();
        let titles: Vec<&str> = TABS.iter().map(|k| tr(k)).chain(ext_names.iter().map(|n| n.as_str())).collect();
        if *tab >= titles.len() {
            *tab = 0;
        }
        {
            // Tabs as a vertical list on the left, the page on the right.
            let full = ui.available_rect();
            let nav_w = 180.0;
            ui.scope_at(Rect::from_min_size(full.min, vec2(nav_w, full.height())), "prefs_nav", |ui| {
                // The room between the rows belongs to them; only the hairline gap stays.
                let (h, gap) = (ui.style().row_height, ui.style().spacing.y);
                {
                    let mut st = ui.style_mut();
                    (st.row_height, st.spacing.y) = (h + gap - lay.gap, lay.gap);
                }
                ui.vtabs("prefs_tabs", tab, &titles, nav_w);
                let mut st = ui.style_mut();
                (st.row_height, st.spacing.y) = (h, gap);
            });
            let body = Rect::from_min_max(pos(full.left() + nav_w + lay.gap, full.top()), full.max);
            ui.scope_at(body, "prefs_body", |ui| {
            let h = ui.available_height().max(100.0);
            ScrollArea::vertical().id("prefs_scroll").max_height(h).show(ui, |ui| {
                if let Some(p) = tab.checked_sub(TABS.len()).and_then(|i| ext_pages.get(i)) {
                    look::card(ui, |ui| p.settings_ui(ui));
                    return;
                }
                if TABS[*tab] == "pref_rules" {
                    rules_changed = rules_ui::rules_ui(ui, rules);
                    return;
                }
                // Settings table: description on the left, controls on the right.
                const LW: f32 = 230.0;
                match TABS[*tab] {
                    "pref_general" => {
                        look::section(ui, tr("sec_interface"), |ui| {
                            ui.form_row(tr("language"), LW, |ui| {
                                ui.combo_box("pref_lang", &i18n::display_name(&s.lang), ui.available_width(), |ui| {
                                    for code in langs {
                                        changed |= ui.selectable_value(&mut s.lang, code.clone(), i18n::display_name(code)).changed;
                                    }
                                });
                            });
                        });
                        look::section(ui, tr("sec_delete"), |ui| {
                            ui.form_row(tr("confirm_delete"), LW, |ui| changed |= ui.checkbox(&mut s.confirm_delete, "").changed);
                            ui.form_row(tr("delete_to_trash"), LW, |ui| changed |= ui.checkbox(&mut s.delete_to_trash, "").changed);
                        });
                        look::section(ui, tr("sec_selection"), |ui| {
                            ui.form_row(tr("left_button"), LW, |ui| {
                                changed |= ui.checkbox(&mut s.left_button, "").changed;
                            });
                            ui.form_row(tr("space_moves"), LW, |ui| changed |= ui.checkbox(&mut s.space_moves, "").changed);
                        });
                        vault_section(ui, LW, vault_pw, vault_msg);
                    }
                    "pref_display" => {
                        look::section(ui, tr("toolbar"), |ui| {
                            ui.form_row(tr("toolbar_icon"), LW, |ui| {
                                ui.combo_box("pref_tb_icon", &format!("{} px", s.toolbar_icon), ui.available_width(), |ui| {
                                    for n in [16, 24, 32] {
                                        changed |= ui.selectable_value(&mut s.toolbar_icon, n, format!("{n} px")).changed;
                                    }
                                });
                            });
                            ui.form_row(tr("toolbar_rows"), LW, |ui| {
                                let name = |n: u32| if n == 2 { tr("toolbar_two_rows") } else { tr("toolbar_scroll") };
                                ui.combo_box("pref_tb_rows", name(s.toolbar_rows), ui.available_width(), |ui| {
                                    for n in [1, 2] {
                                        changed |= ui.selectable_value(&mut s.toolbar_rows, n, name(n)).changed;
                                    }
                                });
                            });
                            ui.form_row("", LW, |ui| changed |= ui.checkbox(&mut s.toolbar_labels, tr("toolbar_labels")).changed);
                        });
                        look::section(ui, tr("sec_appearance"), |ui| {
                            ui.form_row(tr("style"), LW, |ui| {
                                let pretty = |n: &str| {
                                    let mut c = n.chars();
                                    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
                                };
                                ui.combo_box("pref_style", &pretty(&s.style), ui.available_width(), |ui| {
                                    for name in styles {
                                        changed |= ui.selectable_value(&mut s.style, name.clone(), pretty(name)).changed;
                                    }
                                });
                            });
                        });
                        look::section(ui, tr("sec_file_list"), |ui| {
                            ui.form_row(tr("show_hidden"), LW, |ui| changed |= ui.checkbox(&mut s.show_hidden, "").changed);
                            ui.form_row(tr("dirs_first"), LW, |ui| changed |= ui.checkbox(&mut s.dirs_first, "").changed);
                        });
                        changed |= filecolor::ui(ui, s);
                    }
                    "pref_fonts" => {
                        // Scanned once, when the tab is first shown.
                        let list = fonts.get_or_insert_with(util::list_fonts);
                        look::section(ui, tr("sec_interface"), |ui| {
                            ui.form_row(tr("ui_font"), LW, |ui| changed |= font_pick(ui, "ui_font", &mut s.ui_font, list));
                        });
                        look::section(ui, tr("terminal"), |ui| {
                            ui.form_row(tr("term_font"), LW, |ui| changed |= font_pick(ui, "term_font", &mut s.term_font, list));
                            ui.form_row(tr("term_font_size"), LW, |ui| {
                                let mut size = s.term_font_size as f64;
                                let at = Rect::from_min_size(ui.cursor(), vec2(80.0, lay.button_height));
                                if ui.scope_at(at, "term_size", |ui| ui.number_input("", &mut size, 8.0..=32.0, 1.0)).changed {
                                    s.term_font_size = size as f32;
                                    changed = true;
                                }
                            });
                        });
                    }
                    "pref_io" => changed |= rules_ui::tuning_ui(ui, &mut s.copy),
                    "pref_programs" => {
                        // Looks up installed viewers and editors; they fill the preset rows below.
                        look::section(ui, tr("installed_programs"), |ui| {
                            ui.form_row(tr("discover"), LW, |ui| {
                                // The action sits at the row's right edge, its result left of it.
                                ui.right_to_left(|ui| {
                                    if ui.button(tr("search")).clicked && apps_job.is_none() {
                                        *apps_err = String::new();
                                        let slot: AppsJob = Default::default();
                                        let (out, rp) = (slot.clone(), repaint.clone());
                                        std::thread::spawn(move || {
                                            *out.lock().unwrap() = Some(discover::run());
                                            if let Some(rp) = rp {
                                                rp.request();
                                            }
                                        });
                                        *apps_job = Some(slot);
                                    }
                                    if apps_job.is_some() {
                                        ui.label_dim(tr("discovering"));
                                    } else if !apps_err.is_empty() {
                                        ui.label(apps_err.as_str());
                                    } else if let Some(a) = apps.as_ref() {
                                        ui.label_dim(trf("discovered_n", &[&a.len().to_string()]));
                                    }
                                });
                            });
                        });
                        // Discovered programs replace the built-in preset lists.
                        let pick = |k: discover::Kind, edit: bool, fallback: Vec<extensions::Preset>| -> Vec<(String, String, String)> {
                            match apps {
                                Some(a) => a.iter().filter(|x| if edit { x.edit } else { x.is(k) }).map(|x| (x.name.clone(), x.path.clone(), x.args.clone())).collect(),
                                None => fallback.iter().map(|p| (p.0.to_string(), p.1.to_string(), p.2.to_string())).collect(),
                            }
                        };
                        // Image viewer: built-in quick view or an external program.
                        look::section(ui, tr("image_viewer"), |ui| {
                            // The choice exists only while an enabled extension shows images.
                            if plugin::picture("png") {
                                ui.form_row(tr("viewer_mode"), LW, |ui| {
                                    ui.horizontal(|ui| {
                                        changed |= ui.radio_value(&mut s.viewer_use_external, false, tr("viewer_builtin")).changed;
                                        changed |= ui.radio_value(&mut s.viewer_use_external, true, tr("viewer_external")).changed;
                                    });
                                });
                            }
                            changed |= program_rows(ui, &mut s.viewer_path, &mut s.viewer_args, &pick(discover::Kind::Image, false, extensions::viewer_presets()), "");
                        });
                        look::section(ui, tr("video_player"), |ui| {
                            changed |= program_rows(ui, &mut s.video_path, &mut s.video_args, &pick(discover::Kind::Video, false, Vec::new()), tr("system_default"));
                        });
                        look::section(ui, tr("text_viewer"), |ui| {
                            changed |= program_rows(ui, &mut s.text_path, &mut s.text_args, &pick(discover::Kind::Text, false, Vec::new()), tr("system_default"));
                        });
                        look::section(ui, tr("editor"), |ui| {
                            changed |= program_rows(ui, &mut s.editor_path, &mut s.editor_args, &pick(discover::Kind::Text, true, extensions::editor_presets()), tr("system_default"));
                            ui.form_row(tr("editor_term"), LW, |ui| changed |= ui.checkbox(&mut s.editor_term, "").changed);
                            ui.form_row(tr("editor_embed"), LW, |ui| changed |= ui.checkbox(&mut s.editor_embed, "").changed);
                            // Picking a discovered console editor turns the terminal on (and off for others).
                            if let Some(a) = apps.as_ref().and_then(|a| a.iter().find(|x| x.path == s.editor_path)) {
                                if s.editor_term != a.terminal {
                                    s.editor_term = a.terminal;
                                    changed = true;
                                }
                            }
                        });
                    }
                    "pref_shortcuts" => {
                        let field = ui.style().surface[2];
                        look::card(ui, |ui| {
                            look::full(ui, |ui| {
                                let w = ui.available_width().min(LW + 200.0);
                                TextEdit::new(key_filter).id(ui.make_id("key_filter")).hint(tr("search")).width(w).show(ui);
                            });
                        });
                        let q = key_filter.trim().to_lowercase();
                        for (cat, ids) in KEY_CATEGORIES {
                            let hit = |i: usize| q.is_empty() || tr(ACTIONS[i].1).to_lowercase().contains(&q) || keys::list_label(&keymap[i]).to_lowercase().contains(&q);
                            let found: Vec<usize> = ids.iter().filter_map(|id| ACTIONS.iter().position(|a| a.0 == *id)).filter(|&i| hit(i)).collect();
                            if found.is_empty() {
                                continue;
                            }
                            look::section(ui, tr(cat), |ui| {
                                for i in found {
                                    let label = ACTIONS[i].1;
                                    ui.form_row(tr(label), LW, |ui| {
                                        ui.horizontal(|ui| {
                                            let waiting = *capture == Some(i);
                                            let text = if waiting { tr("press_key").to_string() } else { keys::list_label(&keymap[i]) };
                                            let r = ui.allocate(vec2(170.0, lay.button_height));
                                            let chip = gfx::Chip {
                                                text: &text,
                                                icon: None,
                                                fill: Some(if waiting { c.accent } else { field }),
                                                hover: Some(if waiting { c.accent } else { c.cursor_inactive }),
                                                color: if waiting { c.cursor_text } else { c.text },
                                                center: false,
                                            };
                                            if gfx::chip(ui, r, ("key", i), chip).clicked {
                                                *capture = Some(i);
                                            }
                                            if !keymap[i].is_empty() {
                                                let nearer = look::control_gap(ui) - ui.style().spacing.x;
                                                ui.add_space(nearer);
                                                let x = ui.small_button("×");
                                                ui.tooltip(&x, tr("clear"));
                                                if x.clicked {
                                                    keymap[i].clear();
                                                    set_key(s, i, &keymap[i]);
                                                    keys_changed = true;
                                                }
                                            }
                                        });
                                    });
                                }
                            });
                        }
                        let pcmds = plugin_cmds();
                        let found: Vec<_> = pcmds
                            .iter()
                            .enumerate()
                            .map(|(j, (id, label))| (j, id, label, plugin_keys(s, id)))
                            .filter(|(_, _, label, cur)| q.is_empty() || label.to_lowercase().contains(&q) || keys::list_label(cur).to_lowercase().contains(&q))
                            .collect();
                        if !found.is_empty() {
                            look::section(ui, tr("pref_extensions"), |ui| {
                                for (j, id, label, cur) in found {
                                    let i = ACTIONS.len() + j;
                                    ui.form_row(label, LW, |ui| {
                                        ui.horizontal(|ui| {
                                            let waiting = *capture == Some(i);
                                            let text = if waiting { tr("press_key").to_string() } else { keys::list_label(&cur) };
                                            let r = ui.allocate(vec2(170.0, lay.button_height));
                                            let chip = gfx::Chip {
                                                text: &text,
                                                icon: None,
                                                fill: Some(if waiting { c.accent } else { field }),
                                                hover: Some(if waiting { c.accent } else { c.cursor_inactive }),
                                                color: if waiting { c.cursor_text } else { c.text },
                                                center: false,
                                            };
                                            if gfx::chip(ui, r, ("pkey", i), chip).clicked {
                                                *capture = Some(i);
                                            }
                                            if !cur.is_empty() {
                                                let nearer = look::control_gap(ui) - ui.style().spacing.x;
                                                ui.add_space(nearer);
                                                let x = ui.small_button("×");
                                                ui.tooltip(&x, tr("clear"));
                                                if x.clicked {
                                                    set_plugin_key(s, id, &[]);
                                                    keys_changed = true;
                                                }
                                            }
                                        });
                                    });
                                }
                            });
                        }
                        if look::bar(ui, |ui| ui.button(tr("reset_keys"))).clicked {
                            s.keys.clear();
                            *keymap = build_keymap(s);
                            *capture = None;
                            keys_changed = true;
                        }
                    }
                    "pref_extensions" => {
                        // Native libraries that failed to load (missing DLL, ABI mismatch).
                        for e in plugin::load_errors().iter().filter(|e| !e.ends_with(": ok")) {
                            look::card(ui, |ui| look::full(ui, |ui| look::value(ui, e)));
                        }
                        look::heading(ui, tr("pref_extensions"), |ui| {
                            if !util::packaged() && ui.button(tr("ext_check")).clicked {
                                update::check();
                            }
                            if let update::Check::Running = update::state() {
                                ui.label_dim(tr("ext_checking"));
                            }
                        });
                        if let update::Check::Failed(e) = update::state() {
                            look::card(ui, |ui| look::full(ui, |ui| look::value(ui, &e)));
                        }
                        // Installed ones, then the ones the release offers that are not here yet.
                        let installed = plugin::all();
                        let mut rows: Vec<(String, String, String, Option<update::Package>)> =
                            installed.iter().map(|x| (x.id().to_string(), x.name(), x.description(), None)).collect();
                        if let update::Check::Done(m) = update::state() {
                            for e in m.exts {
                                if !rows.iter().any(|r| r.0 == e.id) {
                                    rows.push((e.id.clone(), e.name.clone(), e.description.clone(), Some(e)));
                                }
                            }
                        }
                        rows.sort_by_key(|r| r.1.to_lowercase());
                        look::tiles(ui, &rows, |ui, (id, name, desc, remote)| {
                            let busy = update::downloading(id);
                            look::tile_title(ui, name, "", |ui| {
                                let mut on = busy || (remote.is_none() && !s.ext_disabled.contains(id));
                                if ui.checkbox(&mut on, "").changed && !busy {
                                    if on {
                                        s.ext_disabled.retain(|d| d != id);
                                        if let Some(r) = remote.clone() {
                                            update::install(r);
                                        }
                                    } else {
                                        s.ext_disabled.push(id.clone());
                                    }
                                    changed = true;
                                }
                            });
                            ui.label_wrapped_color(desc, c.text_dim);
                            if busy {
                                ui.label_wrapped_color(tr("ext_downloading"), c.accent_text());
                            } else if let Some(e) = update::failure(id) {
                                ui.label_wrapped(&e);
                            }
                        });
                    }
                    "pref_about" => {
                        look::section(ui, util::APP_NAME, |ui| {
                            ui.form_row(tr("about_version"), LW, |ui| look::value(ui, util::VERSION));
                            ui.form_row(tr("about_author"), LW, |ui| look::value(ui, util::AUTHOR));
                            ui.form_row(tr("about_donate"), LW, |ui| {
                                if ui.image_button(kofi(), 24.0, "Ko-fi").clicked {
                                    link = Some(util::DONATE_URL.into());
                                }
                                ui.label_wrapped(tr("about_donate_text"));
                            });
                            // A packaged installation is updated by the system.
                            if !util::packaged() {
                                ui.form_row(tr("about_auto"), LW, |ui| {
                                    let names = update::PERIODS.map(|(_, k)| tr(k));
                                    let at = update::PERIODS.iter().position(|p| p.0 == s.update_days).unwrap_or(0);
                                    ui.combo_box("update_days", names[at], look::combo_width(ui, &names, 0.0), |ui| {
                                        for (i, (days, _)) in update::PERIODS.iter().enumerate() {
                                            if ui.selectable_value(&mut s.update_days, *days, names[i]).clicked {
                                                update::set_period(*days);
                                                s.save();
                                            }
                                        }
                                    });
                                });
                            }
                            ui.form_row("", LW, |ui| {
                                ui.horizontal(|ui| {
                                    if ui.button(tr("about_check")).clicked {
                                        update::check();
                                    }
                                    match update::state() {
                                        update::Check::Running => {
                                            ui.label_dim(tr("ext_checking"));
                                        }
                                        update::Check::Done(m) if if util::packaged() { m.version == util::VERSION } else { update::pending(&m).is_empty() } => {
                                            ui.label_dim(tr("about_latest"));
                                        }
                                        update::Check::Done(m) => {
                                            if m.version != util::VERSION {
                                                ui.label_wrapped_color(&trf("about_new", &[&m.version]), c.accent_text());
                                            }
                                            match update::applying() {
                                                _ if util::packaged() => {}
                                                update::Apply::Running => {
                                                    ui.label_dim(tr("about_updating"));
                                                }
                                                update::Apply::Restart => {
                                                    if ui.button(tr("about_restart")).clicked {
                                                        s.save();
                                                        update::restart();
                                                    }
                                                }
                                                a => {
                                                    if ui.button(tr("about_update")).clicked {
                                                        update::update((*m).clone());
                                                    }
                                                    if let update::Apply::Failed(e) = a {
                                                        ui.label_wrapped(&e);
                                                    }
                                                }
                                            }
                                        }
                                        update::Check::Failed(e) => {
                                            ui.label_wrapped(&e);
                                        }
                                        update::Check::None => {}
                                    }
                                });
                            });
                            ui.form_row("", LW, |ui| {
                                if ui.button(tr("about_licenses")).clicked {
                                    link = Some(util::licenses_file());
                                }
                            });
                        });
                    }
                    _ => {}
                }
            });
            });
        }
        if !capture_on && ui.input().key_pressed(&Key::Named(NamedKey::Escape)) {
            open = false;
        }
        self.prefs_open = open;
        if changed {
            self.apply_settings();
        } else if keys_changed {
            self.settings.save();
        }
        if rules_changed {
            self.rules.save();
        }
        if let Some(p) = link {
            let r = util::open_link(&p);
            self.report(r);
        }
    }

    fn menu_bar(&mut self, ui: &mut Ui) -> Option<Cmd> {
        let mut out = MenuOut::default();
        ui.menu_bar(|ui| {
            for (title, list) in &MENUS[..MENU_BAR] {
                ui.menu_button(tr(title), |ui| self.menu_list(ui, title, list, &mut out));
            }
        });
        if let Some(c) = out.pin {
            self.pin_menu(c);
        }
        out.run
    }

    /// The entries of one of `MENUS`.
    fn menu_list(&self, ui: &mut Ui, title: &str, list: &[&str], out: &mut MenuOut) {
        let checked = MENUS_CHECKED.contains(&title);
        let room = if checked { gfx::TICK_ROOM } else { "" };
        let enabled = |id: &str| plugin::enabled().any(|e| e.id() == id);
        // A line is drawn once something follows it: entries can be missing.
        let (line, any) = (Cell::new(false), Cell::new(false));
        let next = |ui: &mut Ui| {
            if line.replace(false) && any.get() {
                gfx::menu_line(ui);
            }
            any.set(true);
        };
        for id in list {
            match id.split_at(id.len().min(1)) {
                ("", _) => line.set(true),
                (">", sub) => {
                    let Some((name, list)) = MENUS.iter().find(|m| m.0 == sub) else { continue };
                    if list.iter().any(|id| App::command(id).is_some()) {
                        next(ui);
                        ui.submenu(&format!("{room}{}", tr(name)), |ui| self.menu_list(ui, name, list, out));
                    }
                }
                ("*", "columns") => {
                    for (pi, p) in plugin::all().iter().enumerate().filter(|(_, p)| enabled(p.id())) {
                        if let Some(label) = p.column() {
                            next(ui);
                            self.menu_entry(ui, &trf("custom_column", &[label]), Cmd::CustomColumn(pi), checked, out);
                        }
                    }
                }
                ("*", "views") => {
                    for (i, v) in self.settings.views.iter().enumerate() {
                        next(ui);
                        self.menu_entry(ui, &v.name, Cmd::SavedView(i), checked, out);
                    }
                }
                ("*", "drop") => {
                    if !self.settings.views.is_empty() {
                        ui.submenu(&format!("{room}{}", tr("col_delete_view")), |ui| {
                            for (i, v) in self.settings.views.iter().enumerate() {
                                self.menu_entry(ui, &v.name, Cmd::DropView(i), false, out);
                            }
                        });
                    }
                }
                ("*", _) => {
                    let all = plugin::all();
                    let of = |g: &str| all.iter().filter(|p| enabled(p.id()) && !p.commands().is_empty() && plugin::group(p.id()) == g).collect::<Vec<_>>();
                    let mut groups: Vec<(String, String)> = GROUPS.iter().map(|(g, name)| (g.to_string(), tr(name).to_string())).collect();
                    for g in all.iter().map(|p| plugin::group(p.id())).filter(|g| !g.is_empty()) {
                        if !groups.iter().any(|o| o.0 == g) {
                            groups.push((g.clone(), g));
                        }
                    }
                    for (g, name) in groups {
                        let of = of(&g);
                        if !of.is_empty() {
                            next(ui);
                            ui.submenu(&name, |ui| of.iter().for_each(|p| self.menu_extension(ui, **p, out)));
                        }
                    }
                    for p in of("") {
                        next(ui);
                        self.menu_extension(ui, *p, out);
                    }
                }
                _ => {
                    if let Some((label, c)) = App::command(id) {
                        next(ui);
                        self.menu_entry(ui, &label, c, checked, out);
                    }
                }
            }
        }
    }

    fn menu_extension(&self, ui: &mut Ui, p: &dyn sc_api::Plugin, out: &mut MenuOut) {
        let cmds: Vec<_> = p.commands().iter().filter_map(|c| App::command(&format!("{}.{}", p.id(), c.id))).collect();
        let mut entries = |ui: &mut Ui| cmds.iter().for_each(|(label, c)| self.menu_entry(ui, label, *c, false, out));
        if cmds.len() > GROUP_INLINE {
            ui.submenu(&p.name(), entries);
        } else {
            entries(ui);
        }
    }

    fn menu_entry(&self, ui: &mut Ui, label: &str, c: Cmd, checked: bool, out: &mut MenuOut) {
        let key = ACTIONS.iter().position(|a| a.2 == c).map(|i| keys::list_label(&self.keymap[i])).unwrap_or_else(|| plugin_key(c));
        let r = if checked { gfx::menu_ticked(ui, label, &key, self.is_on(c)) } else { ui.menu_item(label, &key) };
        if r.clicked {
            out.run = Some(c);
        } else if r.secondary_clicked {
            out.pin = Some(c);
        }
    }

    /// Whether what a command switches is on now.
    fn is_on(&self, c: Cmd) -> bool {
        let p = &self.panels[self.active];
        match c {
            Cmd::Full => p.view == View::Full,
            Cmd::Brief => p.view == View::Brief,
            Cmd::Thumbs => p.view == View::Thumbs,
            Cmd::CustomColumn(pi) => p.view == View::Custom(pi),
            Cmd::Comments => p.fields.iter().any(|f| f == comments::FIELD),
            Cmd::Sort(k) => p.sort == k,
            Cmd::FilterAll => p.filter == Filter::All,
            Cmd::FilterPrograms => p.filter == Filter::Programs,
            Cmd::FilterCustom => matches!(p.filter, Filter::Mask(_)),
            Cmd::OnlyMarked => matches!(p.filter, Filter::Only(..)),
            Cmd::QuickView => self.qv.is_some(),
            Cmd::QuickWindow => self.quick.is_some(),
            Cmd::TreePanel => p.tree.is_some(),
            Cmd::Trees => self.settings.trees > 0,
            Cmd::Stacked => self.settings.stacked,
            Cmd::SideBar => self.settings.side_bar,
            Cmd::ToggleHidden => self.settings.show_hidden,
            Cmd::SavedView(i) => self.settings.views.get(i).is_some_and(|v| *v == self.view_now(v.name.clone())),
            _ => false,
        }
    }

    /// The command registry: label and command of an id (`command.` prefix optional):
    /// an `ACTIONS` id, or `<extension>.<command>` of an enabled extension.
    fn command(id: &str) -> Option<(String, Cmd)> {
        let id = id.strip_prefix("command.").unwrap_or(id);
        if let Some(a) = ACTIONS.iter().find(|a| a.0 == id) {
            return cmd_available(a.2).then(|| (tr(a.1).to_string(), a.2));
        }
        let (ext, name) = id.split_once('.')?;
        let (pi, p) = plugin::all().into_iter().enumerate().find(|(_, p)| p.id() == ext && plugin::enabled().any(|e| e.id() == ext))?;
        let cmds = p.commands();
        let (ci, c) = cmds.iter().enumerate().find(|(_, c)| c.id == name)?;
        Some((tr(c.label).to_string(), Cmd::Plugin(pi, ci)))
    }

    /// Icon of a command button: the style's `tb_<id>` image.
    fn command_icon(id: &str) -> String {
        match id {
            "mkdir" => "tb_new_folder".into(),
            "prefs" => "tb_settings".into(),
            "find" => "tb_search".into(),
            _ => format!("tb_{id}"),
        }
    }

    fn bar_label(b: &toolbar::Button) -> String {
        if !b.label.is_empty() {
            return b.label.clone();
        }
        match b.command_id() {
            // The bar has room for a short word only.
            Some("prefs") => tr("settings").into(),
            Some(id) => Self::command(id).map_or_else(|| id.to_string(), |(l, _)| l),
            None => b.file_label(),
        }
    }

    fn fkey_bar(&mut self, ui: &mut Ui) -> Option<Cmd> {
        // Commands by name; the key shown is the current binding.
        const IDS: [&str; 7] = ["view", "edit", "copy", "move", "mkdir", "delete", "quit"];
        let keys: Vec<(String, String, Cmd)> = IDS
            .iter()
            .filter_map(|id| {
                let i = ACTIONS.iter().position(|a| a.0 == *id)?;
                let key = keys::list_label(&self.keymap[i]).split(';').next().unwrap_or("").trim().to_string();
                Some((key, tr(ACTIONS[i].1).to_string(), ACTIONS[i].2))
            })
            .collect();
        let (c, lay) = (theme::p(), theme::l());
        let mut cmd = None;
        let (sp, gutter) = (ui.style().spacing, ui.style().gutter);
        ui.style_mut().spacing = vec2(lay.gap, lay.gap);
        ui.style_mut().gutter = lay.gap;
        // As many buttons per row as fit with the widest text whole; the rest wrap.
        let texts: Vec<String> = keys.iter().map(|(k, l, _)| format!("{k} {l}")).collect();
        let need = texts.iter().map(|t| gfx::width(ui.painter(), t) + 16.0).fold(0.0, f32::max);
        let avail = ui.available_width();
        let per_row = (1..=keys.len()).rev().find(|&k| (avail - lay.gap * (k - 1) as f32) / k as f32 >= need).unwrap_or(1);
        let items: Vec<(usize, &String, Cmd)> = keys.iter().zip(&texts).enumerate().map(|(i, ((_, _, c_), t))| (i, t, *c_)).collect();
        for (n, row) in items.chunks(per_row).enumerate() {
            if n > 0 {
                ui.add_space(lay.gap);
            }
            ui.columns(per_row, |cols| {
                for (ui, &(i, text, c_)) in cols.iter_mut().zip(row) {
                    let w = ui.available_width();
                    let r = ui.allocate(vec2(w, lay.button_height));
                    let chip = gfx::Chip { text, icon: None, fill: Some(c.button), hover: Some(c.cursor_inactive), color: c.text, center: true };
                    if gfx::chip(ui, r, ("fkey", i), chip).clicked {
                        cmd = Some(c_);
                    }
                }
            });
        }
        ui.style_mut().spacing = sp;
        ui.style_mut().gutter = gutter;
        cmd
    }

    fn cmdline_ui(&mut self, ui: &mut Ui) {
        if let Some(t) = self.clip_text.take() {
            ui.memory().clipboard_set(&t);
        }
        let mut run = false;
        ui.horizontal(|ui| {
            let prompt = format!("{}>", self.panels[self.active].path.display());
            ui.label_dim(prompt);
            let w = ui.available_width();
            let id = ui.make_id("cmdline");
            let r = TextEdit::new(&mut self.cmdline).id(id).width(w).show(ui);
            run = r.lost_focus && ui.input().key_pressed(&Key::Named(NamedKey::Enter));
            // Typing from the panel has no focused field: draw its caret here.
            if !self.cmdline.is_empty() && !ui.memory().has_focus(id) {
                let c = self.caret();
                let x = r.rect.left() + ui.style().input_padding.x + gfx::width(ui.painter(), &self.cmdline[..c]);
                let col = theme::p().text;
                ui.painter().vline(x.round(), r.rect.top() + 4.0, r.rect.bottom() - 4.0, 1.0, col);
            }
        });
        if run {
            self.run_cmdline(ui.input().mods.shift);
        }
    }
}

/// Stores ACTIONS[i]'s binding as an override, or drops it when it equals the default.
fn set_key(s: &mut Settings, i: usize, v: &[keys::Combo]) {
    let (id, def) = (ACTIONS[i].0, ACTIONS[i].3);
    s.keys.retain(|(k, _)| k != id);
    if keys::parse_list(def) != v {
        s.keys.push((id.into(), keys::list_label(v)));
    }
}

/// Path + arguments rows of an external program, with preset buttons.
fn program_rows(ui: &mut Ui, path: &mut String, args: &mut String, presets: &[(String, String, String)], hint: &str) -> bool {
    const LW: f32 = 230.0;
    let mut changed = false;
    ui.form_row(tr("program_path"), LW, |ui| {
        changed |= TextEdit::new(path).id(ui.make_id(("prog_path", hint))).hint(hint).width(ui.available_width()).show(ui).lost_focus;
    });
    ui.form_row(tr("program_args"), LW, |ui| {
        changed |= TextEdit::new(args).id(ui.make_id(("prog_args", hint))).width(ui.available_width()).show(ui).lost_focus;
    });
    if !presets.is_empty() {
        ui.form_row(tr("presets"), LW, |ui| {
            ui.horizontal(|ui| {
                for (label, p, a) in presets {
                    if ui.button(label).clicked {
                        *path = p.clone();
                        *args = a.clone();
                        changed = true;
                    }
                }
            });
        });
    }
    changed
}

/// Font combo: the default font first, then the program's own and the installed ones (scrolls).
fn font_pick(ui: &mut Ui, salt: &str, value: &mut String, list: &[String]) -> bool {
    let mut changed = false;
    let shown = if value.is_empty() { tr("default").to_string() } else { value.clone() };
    ui.combo_box(salt, &shown, ui.available_width(), |ui| {
        ScrollArea::vertical().id(salt).max_height(320.0).show(ui, |ui| {
            if ui.selectable(value.is_empty(), tr("default")).clicked {
                value.clear();
                changed = true;
            }
            for f in list {
                if ui.selectable(value == f, f.as_str()).clicked {
                    *value = f.clone();
                    changed = true;
                }
            }
        });
    });
    changed
}

/// Result slot of a discovery thread.
/// An extension's id and its quick view.
type ViewOf = (&'static str, Box<dyn plugin::Viewer>);
type AppsJob = std::sync::Arc<std::sync::Mutex<Option<Result<Vec<discover::App>, String>>>>;

/// F3 sends these to the video player from Preferences.
const VIDEOS: &[&str] = &["mp4", "mkv", "avi", "mov", "wmv", "webm", "flv", "m4v", "mpg", "mpeg", "ts", "m2ts", "3gp", "ogv", "vob"];

/// Of the dragged `paths` those not in `dest` yet; none if `dest` is one of them.
fn not_there(paths: &[PathBuf], dest: &Path) -> Vec<PathBuf> {
    let low = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let dest = low(dest);
    if paths.iter().any(|p| low(p) == dest) {
        return Vec::new();
    }
    paths.iter().filter(|p| p.parent().is_none_or(|d| low(d) != dest)).cloned().collect()
}

/// Drag feedback on top of everything: target outline and a label at the pointer.
fn paint_drag(ui: &mut Ui, at: Option<Pos>, target: Option<Rect>, label: &str) {
    let c = theme::p();
    let layer = Layer { order: Order::Tooltip, z: 0 };
    if let Some(r) = target {
        ui.layer_at(layer, r, "dnd_target", |ui| ui.painter().rect(r, 3.0, c.accent.with_alpha(40)));
    }
    if let (Some(at), false) = (at, label.is_empty()) {
        let (tw, lh) = (gfx::width(ui.painter(), label), gfx::line_height(ui.painter()));
        let r = Rect::from_min_size(pos(at.x + 14.0, at.y + 12.0), vec2(tw + 12.0, lh + 6.0));
        ui.layer_at(layer, r, "dnd_label", |ui| {
            ui.painter().rect(r, 3.0, c.button);
            gfx::text_top(ui.painter(), pos(r.left() + 6.0, r.top() + 3.0), label, c.text);
        });
    }
}

/// The pack dialog's size cut: mode 0 one archive, 1 split volumes, 2 separate
/// archives; `size` in units of KB, MB or GB (`unit` 0..2).
struct VolInput {
    mode: usize,
    size: String,
    unit: usize,
}

const VOL_UNITS: [&str; 3] = ["KB", "MB", "GB"];

impl VolInput {
    fn bytes(&self) -> Option<u64> {
        let n: f64 = self.size.trim().replace(',', ".").parse().ok()?;
        let b = n * 1024f64.powi(self.unit as i32 + 1);
        (b >= 1.0 && b < u64::MAX as f64).then_some(b as u64)
    }

    fn volumes(&self) -> Option<archive::Volumes> {
        match self.mode {
            0 => Some(archive::Volumes::One),
            1 => self.bytes().map(archive::Volumes::Split),
            _ => self.bytes().map(archive::Volumes::Separate),
        }
    }
}

/// Tile label: the first item's name, "+N" for the rest.
fn job_label(paths: &[PathBuf]) -> String {
    let first = paths.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match paths.len() {
        0 | 1 => first,
        n => format!("{first} +{}", n - 1),
    }
}

/// F5/F6 headline: the name of one item, else the count; plus the known size
/// (folders count once their size was calculated, e.g. with Space).
fn transfer_title(sources: &[PathBuf], panels: &[Panel]) -> String {
    let size: u64 = panels.iter().flat_map(|p| p.entries.iter()).filter(|e| !e.is_parent && sources.contains(&e.path)).map(|e| e.size).sum();
    if size == 0 { summary(sources) } else { format!("{} ({})", summary(sources), util::fmt_size(size)) }
}

fn summary(sources: &[PathBuf]) -> String {
    match sources {
        [one] => format!("\"{}\"", one.file_name().unwrap_or_default().to_string_lossy()),
        many => trf("n_items", &[&many.len().to_string()]),
    }
}

const QUICK_WINDOW: &str = "quick_window";

/// Ctrl+Shift+Q.
#[derive(Default)]
struct QuickWindow {
    viewer: Option<ViewOf>,
    /// The item it is about, and whether there is something to show of it.
    title: String,
    shows: bool,
}

/// Turns a quick view to the item under the cursor of `panel`; false: nothing to show.
fn aim(viewer: &mut Option<ViewOf>, panel: &Panel, peek: &mut peek::Peek, repaint: &guirust::RepaintHandle) -> bool {
    let now = viewer.as_ref().map(|v| v.0);
    let item = panel.current().filter(|e| !e.is_parent);
    let any = item.is_some_and(|e| panel.arc.is_none() || peek::worth(e.size));
    // Where the item can be read; the inner None: not extracted yet.
    let file = match (item, &panel.arc) {
        (Some(e), Some(arc)) if !e.is_dir && plugin::viewer_for(&e.name, None, any, now).is_some() => match peek.at(arc, e, repaint) {
            peek::Found::File(file) => Some(Some(file)),
            peek::Found::Working => Some(None),
            peek::Found::Nothing => None,
        },
        (e, arc) => {
            peek.leave();
            e.filter(|_| arc.is_none()).map(|e| Some(e.path.as_path()))
        }
    };
    let found = item.zip(file).and_then(|(e, file)| match e.is_dir {
        false => plugin::viewer_for(&e.name, file, any, now),
        // Not in what extensions list: those are no folders of the file system.
        true if e.path.is_absolute() && !remote::is_remote(&e.path) => plugin::folder_viewer(now),
        true => None,
    });
    let shows = found.is_some();
    if let Some((id, Some(v))) = found {
        *viewer = Some((id, v));
    }
    viewer.as_mut().is_some_and(|(_, v)| {
        v.set(file.flatten().filter(|_| shows), repaint);
        shows && v.shows()
    })
}

impl guirust::App for App {
    fn on_exit(&mut self) {
        self.qv = None;
        self.quick = None;
        self.peek.close();
        // Extensions clean up (temp caches) before the window goes.
        for p in plugin::all() {
            p.exit();
        }
    }

    fn clear_color(&self) -> Color {
        theme::p().bg
    }

    fn update(&mut self, f: &mut Frame) {
        // Where a right-click menu opens.
        if let Some(p) = f.input().pointer {
            self.pointer = Some(p);
        }
        if std::mem::take(&mut self.restyle) {
            theme::apply(&mut f.style());
            f.request_repaint();
        }
        // Dialogs and tools: each draws only in its own window.
        if let Some(id) = f.viewport().strip_prefix("win:").map(str::to_string) {
            theme::apply(&mut f.style());
            let rp = f.repaint_handle();
            // The same title bar and frame as the main window.
            let title = match id.as_str() {
                "modal" | "pick_window" | "columns_window" => self.modal_title(f.painter()).0,
                "summary_window" => tr("summary_title").into(),
                "find_window" => tr("find_title").into(),
                "tree_window" => tr("tree_title").into(),
                _ => tr("mr_title").into(),
            };
            let tool = matches!(id.as_str(), "find_window" | "mr_window");
            let close = if tool { chrome::tool_bar(f, &title) } else { chrome::dialog_bar(f, &title) };
            if close {
                self.close_window(&id);
                if let Some(h) = &self.repaint {
                    h.request();
                }
            }
            f.central_panel_m(guirust::Margins { left: 0.0, top: 0.0, right: 0.0, bottom: 0.0 }, |ui| match id.as_str() {
                "modal" | "pick_window" | "columns_window" => self.modal_ui(ui),
                "summary_window" => self.summary_ui(ui),
                _ => self.tool_window(ui, &id, &rp),
            });
            chrome::outline(f);
            return;
        }
        // An extension's view in its own window.
        if let Some(i) = self.ext_windows.iter().position(|w| w.0 == f.viewport()) {
            theme::apply(&mut f.style());
            let title = self.ext_windows[i].1.title();
            let close = chrome::tool_bar(f, &title);
            f.central_panel_m(guirust::Margins { left: 1.0, top: 1.0, right: 1.0, bottom: 1.0 }, |ui| self.ext_windows[i].1.ui(ui));
            chrome::outline(f);
            if close && self.ext_windows[i].1.closing() {
                self.ext_windows.remove(i);
            }
            if self.poll_panes() || close {
                f.request_repaint();
            }
            return;
        }
        if f.viewport() == QUICK_WINDOW {
            theme::apply(&mut f.style());
            let (title, keys) = (self.quick.as_ref().map_or(String::new(), |q| q.title.clone()), self.keys_of("quick_window"));
            let pressed = f.input().keys.iter().any(|k| k.key == Key::Named(NamedKey::Escape) || keys::Combo::from_press(k).is_some_and(|c| keys.contains(&c)));
            if chrome::tool_bar(f, &title) || pressed {
                self.quick = None;
                if let Some(h) = &self.repaint {
                    h.request();
                }
            }
            let quick = &mut self.quick;
            f.central_panel_m(guirust::Margins { left: 1.0, top: 1.0, right: 1.0, bottom: 1.0 }, |ui| match quick {
                Some(QuickWindow { viewer: Some((_, v)), shows: true, .. }) => v.ui(ui),
                _ => nothing_to_show(ui),
            });
            chrome::outline(f);
            return;
        }
        // Preferences: own window, own title bar and frame (no OS decoration).
        if f.viewport() == "prefs" {
            theme::apply(&mut f.style());
            if chrome::dialog_bar(f, tr("preferences")) {
                self.prefs_open = false;
                self.capture = None;
            }
            f.central_panel_m(guirust::Margins { left: 1.0, top: 1.0, right: 1.0, bottom: 1.0 }, |ui| self.prefs_ui(ui));
            chrome::outline(f);
            if !self.prefs_open {
                if let Some(h) = &self.repaint {
                    h.request();
                }
            }
            return;
        }
        if self.jobs.viewport(f) {
            return;
        }
        if f.viewport_closed("prefs") {
            self.prefs_open = false;
            self.capture = None;
        }
        self.ext_windows.retain_mut(|w| !w.1.closed() && !(f.viewport_closed(&w.0) && w.1.closing()));
        for (id, v) in &self.ext_windows {
            f.show_viewport(id, guirust::ViewportOptions { title: v.title(), size: v.size(), min_size: Some((420.0, 320.0)), resizable: true, placement: if theme::l().popup_center { guirust::Placement::OverMain } else { guirust::Placement::Os }, decorations: false, modal: false, ..Default::default() });
        }
        if f.viewport_closed(QUICK_WINDOW) {
            self.quick = None;
        }
        if self.quick.is_some() {
            f.show_viewport(QUICK_WINDOW, guirust::ViewportOptions { title: tr("quick_view").into(), size: (760.0, 600.0), min_size: Some((320.0, 240.0)), resizable: true, decorations: false, modal: false, ..Default::default() });
        }
        if self.prefs_open {
            f.show_viewport("prefs", guirust::ViewportOptions { title: tr("preferences").into(), size: (760.0, 600.0), min_size: None, resizable: false, placement: if theme::l().popup_center { guirust::Placement::OverMain } else { guirust::Placement::Os }, decorations: false, modal: true, ..Default::default() });
        }
        self.repaint = Some(f.repaint_handle());
        if let Some(h) = &self.repaint {
            plugin::set_repaint(h);
        }
        #[cfg(not(test))]
        watch::set_active(f.input().focused);
        // An extension finished a background scan or a device came or went:
        // re-list (marks and cursor stay).
        let g = plugin::generation();
        if g != self.plugin_gen {
            self.plugin_gen = g;
            self.roots = all_roots();
            for p in &mut self.panels {
                p.refresh();
            }
        }
        if self.ui_font.as_deref() != Some(self.settings.ui_font.as_str()) {
            let name = self.settings.ui_font.clone();
            self.set_font(f, guirust::text::Family::Proportional, &name);
            self.ui_font = Some(name);
        }
        if self.term_font.as_deref() != Some(self.settings.term_font.as_str()) {
            let name = self.settings.term_font.clone();
            self.set_font(f, guirust::text::Family::Monospace, &name);
            self.term_font = Some(name);
        }
        let size = self.settings.term_font_size;
        for t in &mut self.side {
            if let plugin::Tab::Term(t) = t {
                t.font_size = Some(size);
            }
        }
        if let Some(i) = self.side.iter().position(|t| matches!(t, plugin::Tab::Term(t) if t.exited()) || matches!(t, plugin::Tab::Pane(p) if p.closed())) {
            self.close_side(i);
        }
        self.poll_job(f);
        self.poll_panes();
        self.preview_update();
        let mut cmd = None;
        // Panel keys only when no dialog is open and no text field (command line) has focus.
        if let Some(m) = self.bg_msg.lock().unwrap_or_else(|e| e.into_inner()).take() {
            self.message = Some(m);
        }
        let idle = !f.memory().wants_keyboard() && (detached() || (matches!(self.modal, Modal::None) && self.find.is_none() && self.tree.is_none() && self.mrename.is_none()));
        if idle {
            cmd = self.handle_keys(f.input());
        } else if self.qv.is_some() && f.input().keys.iter().filter_map(keys::Combo::from_press).any(|k| self.keys_of("quick_view").contains(&k)) {
            // Also with the caret in the view.
            cmd = Some(Cmd::QuickView);
        }

        // Every way out goes through request_quit: our close button, the OS close
        // request (Alt+F4, taskbar), and Cmd::Quit (menu, key).
        if chrome::title_bar(f, &format!("{} {}", util::APP_NAME, util::VERSION)) || f.input().close_requested {
            self.request_quit();
        }

        let lay = theme::l();
        let pad = lay.padding;
        let side = |top: f32, bottom: f32| guirust::Margins { left: pad, right: pad, top, bottom };
        f.top_panel_m("menu", side(0.0, 0.0), |ui| {
            if let Some(x) = self.menu_bar(ui) {
                cmd = Some(x);
            }
        });
        f.top_panel_m("toolbar", side(0.0, 0.0), |ui| {
            if let Some(x) = self.toolbar(ui) {
                cmd = Some(x);
            }
        });
        // Bottom, from the panels down: cmdline_gap, command line, fkey_gap, F-keys, bottom_margin.
        f.bottom_panel_m("fkeys", side(lay.cmdline_gap, lay.bottom_margin), |ui| {
            let sp = ui.style().spacing;
            ui.style_mut().spacing.y = 0.0;
            if let Some(msg) = &self.message {
                ui.label(msg);
                ui.add_space(lay.fkey_gap);
            }
            self.cmdline_ui(ui);
            ui.add_space(lay.fkey_gap);
            if let Some(x) = self.fkey_bar(ui) {
                cmd = Some(x);
            }
            ui.style_mut().spacing = sp;
        });

        // Quick view follows the active panel's cursor and covers the other side.
        let mut qv_shows = false;
        if let Some((side, viewer)) = &mut self.qv {
            *side = self.active ^ 1;
            qv_shows = aim(viewer, &self.panels[self.active], &mut self.peek, &f.repaint_handle());
        }
        if let Some(q) = &mut self.quick {
            let panel = &self.panels[self.active];
            let shows = aim(&mut q.viewer, panel, &mut self.peek, &f.repaint_handle());
            let title = panel.current().filter(|e| !e.is_parent).map_or(String::new(), |e| e.name.clone());
            // Its window draws on its own.
            if shows != q.shows || title != q.title {
                (q.shows, q.title) = (shows, title);
                f.request_repaint();
                f.repaint_handle().request();
            }
        }
        if self.qv.is_none() && self.quick.is_none() {
            self.peek.leave();
        }
        // No bottom margin: the gap above the command line is cmdline_gap alone.
        f.central_panel_m(guirust::Margins { left: pad, top: pad, right: pad, bottom: 0.0 }, |ui| {
            if self.settings.side_bar {
                if let Some(x) = self.side_bar_ui(ui, lay.gap) {
                    cmd = Some(x);
                }
            }
            let mut close_tab = None;
            let (panels, roots, actions, scratch, icons, active, qv, side, side_tab, settings) = (
                &mut self.panels,
                &self.roots,
                &mut self.actions,
                &mut self.scratch,
                &mut self.icons,
                self.active,
                &mut self.qv,
                &mut self.side,
                &mut self.side_tab,
                &mut self.settings,
            );
            let (shared, bar_right) = (&mut self.shared_tree, self.side_bar_rect.right());
            let gap = lay.gap;
            ui.style_mut().spacing = vec2(gap, gap);
            let mut area = ui.available_rect();
            if settings.side_bar {
                area.min.x = bar_right + gap;
            }
            if let Some(t) = shared {
                let w = (area.width() * 0.2).clamp(140.0, 320.0).round();
                let r = guirust::geom::Rect::from_min_size(area.min, vec2(w, area.height()));
                area.min.x = r.right() + gap;
                ui.painter().rect(r, lay.radius, theme::p().panel);
                let p = &panels[active];
                let to = t.column(ui, (r.shrink(lay.padding), 2), &p.path, roots, p.show_hidden, true);
                actions.extend(to.map(|p| (active, PanelAction::Navigate(p))));
            }
            let (mut rects, mut done) = match (side.is_empty(), settings.stacked) {
                (true, false) => split(ui, area, &mut settings.split2, gap, false),
                (false, false) => split(ui, area, &mut settings.split3, gap, false),
                (true, true) => (vec![area], false),
                (false, true) => split(ui, area, &mut settings.split3[1..], gap, false),
            };
            if settings.stacked {
                let (two, moved) = split(ui, rects[0], &mut settings.split_rows, gap, true);
                rects.splice(..1, two);
                done |= moved;
            }
            if done {
                settings.save();
            }
            // The gap only separates the columns; what is inside lays out with the
            // widgets' own spacing (an extension's rows must not stick together).
            ui.style_mut().spacing = vec2(6.0, 6.0);
            for (i, r) in rects.into_iter().enumerate() {
                ui.scope_at(r, ("col", i), |ui| {
                    if i == 2 {
                        close_tab = side_ui(ui, side, side_tab);
                        return;
                    }
                    if let Some((_, v)) = qv.as_mut().filter(|(s, _)| *s == i) {
                        match v.as_mut().filter(|_| qv_shows) {
                            Some((_, v)) => v.ui(ui),
                            None => nothing_to_show(ui),
                        }
                        return;
                    }
                    panels[i].ui(ui, i, active == i, roots, icons, scratch);
                    actions.extend(scratch.drain(..).map(|a| (i, a)));
                });
            }
            ui.style_mut().spacing = vec2(6.0, 6.0);
            if let Some(i) = close_tab {
                side.remove(i);
                *side_tab = (*side_tab).min(side.len().saturating_sub(1));
            }
        });
        // What a click in a view asked for is not left until the next input.
        if self.poll_panes() {
            f.request_repaint();
        }

        let mut actions = std::mem::take(&mut self.actions);
        for (i, a) in actions.drain(..) {
            match a {
                PanelAction::Activate => self.active = i,
                PanelAction::DriveMenu(root) => {
                    if matches!(self.modal, Modal::None) {
                        self.shell_menu = Some(vec![root]);
                    }
                }
                PanelAction::ContextMenu(row) => {
                    self.active = i;
                    if matches!(self.modal, Modal::None) {
                        self.context_menu(row);
                    }
                }
                PanelAction::Fields(f) => {
                    self.settings.fields[i] = f;
                    self.settings.save();
                }
                PanelAction::TabMenu(t) => self.tab_menu(i, t),
                PanelAction::Columns => {
                    self.active = i;
                    self.run_cmd(Cmd::Columns);
                }
                PanelAction::ColWidths(w) => {
                    // One set of widths for both panels.
                    for p in &mut self.panels {
                        p.col_w = w;
                    }
                    self.settings.col_w = w;
                    self.settings.save();
                }
                PanelAction::Open => {
                    self.active = i;
                    self.open_current();
                }
                PanelAction::DragStart(row) => {
                    self.active = i;
                    let paths = self.panels[i].drag_paths(row);
                    if !paths.is_empty() {
                        self.drag = Some((i, paths));
                    }
                }
                PanelAction::Navigate(p) => {
                    self.active = i;
                    let _ = self.panels[i].load(&p, None);
                }
                PanelAction::GoTo(s) => {
                    self.active = i;
                    self.go_to(&s);
                }
                PanelAction::Drive(root) => self.drive_click(i, root),
            }
        }
        self.actions = actions;

        // An archive asked for a password while loading.
        if matches!(self.modal, Modal::None) {
            if let Some(side) = (0..2).find(|&i| self.panels[i].need_password) {
                self.panels[side].need_password = false;
                self.open_modal(Modal::Password { side, pw: String::new() });
            } else if vault::take_ask() {
                self.open_modal(Modal::Vault { pw: String::new(), err: String::new() });
            }
        }
        if let Some(x) = cmd {
            if matches!(self.modal, Modal::None) {
                self.run_cmd(x);
            }
        }
        let rp = f.repaint_handle();
        self.clip_ui(f);
        if detached() {
            self.keep_windows(f);
        } else {
            f.ui(|ui| {
                for id in ["find_window", "tree_window", "mr_window"] {
                    self.tool_window(ui, id, &rp);
                }
                self.modal_ui(ui);
                self.summary_ui(ui);
            });
        }
        self.drag_ui(f);
        self.shell_menu_ui(f);
        self.pop_menu_ui(f);
        self.file_drop(f);
        chrome::frame(f);
        if self.quit {
            self.remember_drive_path(0);
            self.remember_drive_path(1);
            self.settings.paths = self.panels.iter().map(|p| p.path.to_string_lossy().into_owned()).collect();
            self.settings.tabs = self.panels.each_ref().map(|p| p.tabs.lines());
            self.settings.dir_history = self.panels.each_ref().map(|p| p.history().iter().rev().map(|d| d.to_string_lossy().into_owned()).collect());
            self.settings.save();
            f.close();
        }
    }
}

/// The quick view's area when no extension shows the item under the cursor.
fn nothing_to_show(ui: &mut guirust::ui::Ui) {
    let (c, r) = (theme::p(), ui.available_rect());
    ui.allocate(r.size());
    let p = ui.painter().with_clip(r);
    p.rect(r, theme::l().radius, c.panel);
    let s = tr("nothing_to_show");
    gfx::text_left(&p, r.center().x - gfx::width(&p, s) * 0.5, r.center().y, s, c.text_dim);
}

/// The parts of `a` between the boundaries `fracs`, side by side or as `rows`, with a
/// draggable splitter in each gap. Double-click on a splitter resets to equal parts.
/// Returns true when a change is finished.
fn split(ui: &mut guirust::ui::Ui, a: guirust::geom::Rect, fracs: &mut [f32], gap: f32, rows: bool) -> (Vec<guirust::geom::Rect>, bool) {
    use guirust::geom::{pos, Rect};
    use guirust::window::CursorIcon;
    let (start, size) = if rows { (a.top(), a.height()) } else { (a.left(), a.width()) };
    let size = size.max(1.0);
    let part = |from: f32, to: f32| if rows { Rect::from_min_max(pos(a.left(), from), pos(a.right(), to)) } else { Rect::from_min_max(pos(from, a.top()), pos(to, a.bottom())) };
    let n = fracs.len() + 1;
    let mut done = false;
    for k in 0..fracs.len() {
        let x = start + fracs[k] * size;
        let half = gap.max(6.0) / 2.0;
        let r = ui.interact(part(x - half, x + half), ui.make_id(("split", rows, k)), guirust::ui::Sense::CLICK_AND_DRAG);
        if r.hovered || r.dragged {
            ui.set_cursor_icon(if rows { CursorIcon::RowResize } else { CursorIcon::ColResize });
        }
        if r.double_clicked {
            for (j, f) in fracs.iter_mut().enumerate() {
                *f = (j + 1) as f32 / n as f32;
            }
            done = true;
        } else if r.dragged {
            if let Some(p) = ui.input().pointer {
                // Every part keeps at least 10%.
                let lo = if k == 0 { 0.1 } else { fracs[k - 1] + 0.1 };
                let hi = if k + 1 < fracs.len() { fracs[k + 1] - 0.1 } else { 0.9 };
                fracs[k] = ((if rows { p.y } else { p.x } - start) / size).clamp(lo, hi.max(lo));
            }
        }
        done |= r.drag_stopped;
    }
    let edge = |i: usize| match i {
        0 => start,
        i if i == n => start + size,
        i => start + fracs[i - 1] * size,
    };
    let rects = (0..n)
        .map(|i| {
            let l = (edge(i) + if i > 0 { gap / 2.0 } else { 0.0 }).round();
            let r = (edge(i + 1) - if i + 1 < n { gap / 2.0 } else { 0.0 }).round();
            part(l, r.max(l))
        })
        .collect();
    (rects, done)
}

/// Enabled native extension commands for the menu.
/// Commands of the enabled extensions: (`<extension>.<command>` id, label).
fn plugin_cmds() -> Vec<(String, String)> {
    let mut v = Vec::new();
    for p in plugin::all().iter() {
        if !plugin::enabled().any(|e| e.id() == p.id()) {
            continue;
        }
        for c in p.commands().iter() {
            v.push((format!("{}.{}", p.id(), c.id), tr(c.label).to_string()));
        }
    }
    v
}

fn plugin_key(c: Cmd) -> String {
    match c {
        Cmd::Plugin(pi, ci) => plugin::all().get(pi).and_then(|p| p.commands().into_iter().nth(ci)).map(|c| c.keys.to_string()).unwrap_or_default(),
        _ => String::new(),
    }
}

/// The enabled extension command bound to `combo` by default.
/// Commands that need an extension: without one they are neither shown nor run.
fn cmd_available(c: Cmd) -> bool {
    match c {
        Cmd::Pack | Cmd::PackMove => !archive::pack_formats().is_empty(),
        Cmd::Unpack | Cmd::Test => plugin::enabled().any(|p| p.archiver().is_some()),
        _ => true,
    }
}

fn plugin_cmd_for(s: &Settings, combo: &keys::Combo) -> Option<Cmd> {
    plugin_cmds().into_iter().find(|(id, _)| plugin_keys(s, id).contains(combo)).and_then(|(id, _)| App::command(&id).map(|c| c.1))
}

/// Keys of an extension command: the user's choice, else the extension's default.
fn plugin_keys(s: &Settings, id: &str) -> Vec<keys::Combo> {
    let def = App::command(id).map(|c| plugin_key(c.1)).unwrap_or_default();
    keys::parse_list(s.key(id).unwrap_or(&def))
}

fn set_plugin_key(s: &mut Settings, id: &str, v: &[keys::Combo]) {
    let def = App::command(id).map(|c| plugin_key(c.1)).unwrap_or_default();
    s.keys.retain(|(k, _)| k != id);
    if keys::parse_list(&def) != v {
        s.keys.push((id.into(), keys::list_label(v)));
    }
}

#[cfg(test)]
thread_local! {
    /// The tab strip as drawn last frame (tab, its ×), for interaction tests.
    static SIDE_TABS: std::cell::RefCell<Vec<(Rect, Rect)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The third column's tab strip, always shown (one tab too): each tab holds its
/// title and its own ×; the open one is filled, a hairline runs under the strip.
/// Tabs keep their natural width and wrap to more rows; a title longer than the
/// column is cut inside its tab.
fn side_tabs(ui: &mut Ui, side: &[plugin::Tab], cur: &mut usize) -> Option<usize> {
    let c = theme::p();
    let mut close = None;
    const H: f32 = 28.0;
    const X: f32 = 22.0;
    const PAD: f32 = 10.0;
    let avail = ui.available_width();
    // A title wider than the column takes more lines, and its row the height of them.
    let size = ui.style().font_size;
    let lines: Vec<Vec<String>> = side.iter().map(|t| ui.wrap(&t.title(), size, avail - PAD - X)).collect();
    let widths: Vec<f32> = side.iter().map(|t| (gfx::width(ui.painter(), &t.title()) + PAD * 2.0 + X).min(avail)).collect();
    let slots = panel::flow(&widths, avail, 0.0);
    let line = gfx::line_height(ui.painter());
    let mut tops = vec![0.0; panel::rows_of(&slots) + 1];
    for (l, s) in lines.iter().zip(&slots) {
        tops[s.1 + 1] = f32::max(tops[s.1 + 1], H + (l.len() as f32 - 1.0) * line);
    }
    for i in 1..tops.len() {
        tops[i] += tops[i - 1];
    }
    let strip = ui.allocate(vec2(avail, tops[tops.len() - 1]));
    #[cfg(test)]
    SIDE_TABS.with(|v| v.borrow_mut().clear());
    let p = ui.painter().with_clip(strip);
    for (i, (l, &(sx, row, w))) in lines.iter().zip(&slots).enumerate() {
        let r = Rect::from_min_size(pos(strip.left() + sx, strip.top() + tops[row]), vec2(w, tops[row + 1] - tops[row]));
        let xr = Rect::from_min_max(pos(r.right() - X, r.top()), r.max);
        let xb = ui.interact(xr, ui.make_id(("side_tab_x", i)), guirust::ui::Sense::CLICK);
        let tb = ui.interact(r, ui.make_id(("side_tab", i)), guirust::ui::Sense::CLICK);
        let on = i == *cur;
        if on {
            p.rect(r, 0.0, c.button);
        } else if tb.hovered {
            p.rect(r, 0.0, theme::over(c.bg, c.hover));
        }
        let first = r.center().y - (l.len() as f32 - 1.0) * line * 0.5;
        for (k, s) in l.iter().enumerate() {
            gfx::text_left(&p, r.left() + PAD, first + k as f32 * line, s, if on { c.text } else { c.text_dim });
        }
        if xb.hovered {
            p.rect(xr.shrink(4.0), 0.0, c.cursor_inactive);
        }
        let (m, d) = (xr.center(), 3.5);
        let xc = if xb.hovered || on { c.text } else { c.text_dim };
        p.polyline(vec![pos(m.x - d, m.y - d), pos(m.x + d, m.y + d)], 1.2, xc);
        p.polyline(vec![pos(m.x - d, m.y + d), pos(m.x + d, m.y - d)], 1.2, xc);
        #[cfg(test)]
        SIDE_TABS.with(|v| v.borrow_mut().push((r, xr)));
        if xb.clicked {
            close = Some(i);
        } else if tb.clicked {
            *cur = i;
        }
    }
    p.hline(strip.left(), strip.right(), strip.bottom() - 0.5, 1.0, c.cursor_inactive);
    close
}

/// Third column: the tab strip, then the shown view. Returns a tab to close.
fn side_ui(ui: &mut Ui, side: &mut [plugin::Tab], cur: &mut usize) -> Option<usize> {
    let close = side_tabs(ui, side, cur);
    let up = theme::l().gap - ui.style().spacing.y;
    ui.add_space(up);
    *cur = (*cur).min(side.len().saturating_sub(1));
    match side.get_mut(*cur) {
        Some(plugin::Tab::Term(t)) => {
            let size = vec2(ui.available_width(), ui.available_height());
            ui.terminal(t, size);
        }
        Some(plugin::Tab::Pane(p)) => {
            let r = ui.available_rect();
            ui.scope_at(r, "pane_body", |ui| p.ui(ui));
        }
        None => {}
    }
    close
}
/// The context menu on screen: extension entries above the shell's.
/// A right-click menu of the app's own commands, opened at the pointer.
struct PopMenu {
    /// None: a separator.
    items: Vec<Option<(String, PickAct)>>,
    open_at: Option<Pos>,
}

struct CtxMenu {
    shell: Option<shellmenu::ShellMenu>,
    ext: Vec<(String, usize, usize)>,
    targets: Vec<PathBuf>,
    /// Where it opens, taken by the first frame that draws it.
    open_at: Option<guirust::geom::Pos>,
}

enum CtxPick {
    Ext(usize, usize),
    Shell(u32),
    AddToBar,
}

/// The shell's entries; one level of submenus, deeper levels inline.
fn shell_items(ui: &mut Ui, items: &[shellmenu::Item], pick: &mut Option<CtxPick>, top: bool) {
    for it in items {
        if it.label.is_empty() {
            gfx::menu_line(ui);
        } else if !it.sub.is_empty() {
            if top {
                ui.submenu(&it.label, |ui| shell_items(ui, &it.sub, pick, false));
            } else {
                shell_items(ui, &it.sub, pick, false);
            }
        } else {
            ui.set_enabled(!it.disabled);
            if ui.menu_item(&it.label, "").clicked && !it.disabled {
                *pick = Some(CtxPick::Shell(it.id));
            }
            ui.set_enabled(true);
        }
    }
}

/// User interactions, scripted: what the pointer does must be what the list shows.
#[cfg(test)]
mod interaction_tests {
    use super::*;

    /// A font file from a foreign folder is refused with an error; the default font stays.
    #[test]
    fn a_font_from_a_foreign_folder_is_refused() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let file = std::env::temp_dir().join(format!("sd_foreign_{}.ttf", std::process::id()));
        std::fs::copy(util::find_font(&util::list_fonts()[0]).unwrap(), &file).unwrap();
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.settings.term_font = file.to_string_lossy().into_owned();
        h.step();
        std::fs::remove_file(&file).unwrap();
        let said = h.app.message.clone().expect("an error");
        assert!(said.contains("sd_foreign_"), "{said}");
        assert_eq!(h.app.term_font.as_deref(), Some(h.app.settings.term_font.as_str()), "tried once");
    }

    /// The F-key buttons stand the style's `gap` apart, over the whole width.
    #[test]
    fn the_fkey_bar_has_no_holes() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.step();
        let label = h.texts().into_iter().find(|t| *t == format!("F3 {}", tr("view"))).expect("the F3 button");
        let r = h.text_rects(&label)[0];
        // A line through the buttons, above their text.
        let (x, y) = (r.left() as usize - 3, r.center().y as usize);
        let button = h.pixel(x, y);
        let top = (0..y).rev().find(|&y| h.pixel(x, y) != button).unwrap() + 2;
        let holes = (0..1280).filter(|&x| h.pixel(x, top) != button).count();
        assert!(holes <= 6 * theme::l().gap as usize + 4, "{holes} px between the buttons");
    }

    /// A job the user aborted ends without a message, a failed one shows its error.
    #[test]
    fn an_aborted_job_is_not_an_error() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        for abort in [true, false] {
            let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
            h.app.jobs.add(JobKind::Copy, "x".into(), None, move |p| {
                p.cancel.store(abort, std::sync::atomic::Ordering::Relaxed);
                Err(std::io::Error::other("stopped"))
            });
            for _ in 0..200 {
                h.step();
                if h.app.jobs.is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(h.app.jobs.is_empty());
            assert_eq!(h.app.message.as_deref(), (!abort).then_some("stopped"));
            assert!(h.app.summary.is_none());
        }
    }

    /// A metadata column: the metadata extension's value appears under the field's name, and a
    /// discovery finds the field.
    #[test]
    fn metadata_column_shows_the_files_field() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        if !plugin::all().iter().any(|p| p.id() == "metadata") {
            return;
        }
        let dir = std::env::temp_dir().join("sc_meta_col");
        let _ = std::fs::create_dir_all(&dir);
        let chunk = |ty: &[u8], d: &[u8]| [&(d.len() as u32).to_be_bytes()[..], ty, d, &[0; 4]].concat();
        let png = [&b"\x89PNG\r\n\x1a\n"[..], &chunk(b"IHDR", &[0, 0, 0, 7, 0, 0, 0, 9, 8, 6, 0, 0, 0]), &chunk(b"tEXt", b"Author\0Me"), &chunk(b"IEND", &[])].concat();
        std::fs::write(dir.join("b.png"), png).unwrap();
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        let _ = h.app.panels[0].load(&dir, None);
        let author = "md_author".to_string();
        h.app.panels[0].set_fields(vec![author.clone()]);
        let mut cell = Default::default();
        for _ in 0..40 {
            h.step();
            cell = h.app.panels[0].meta_cell("b.png", &author);
            if !cell.0.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(cell.0, "Me");
        for _ in 0..80 {
            if !h.text_rects(tr("md_author")).is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
            h.step();
        }
        assert_eq!(h.text_rects(tr("md_author")).len(), 1, "the header has its name");
        h.app.panels[0].discover();
        for _ in 0..80 {
            h.step();
            cell = h.app.panels[0].meta_cell("b.png", &author);
            if !cell.1.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(cell.0 == "Me" && cell.1.contains(&author), "{cell:?}");
        h.app.panels[0].set_fields(Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A click on a metadata column's header sorts by the value, the next one the other way
    /// round; files without a value stay last, the cursor on its file.
    #[test]
    fn a_metadata_column_sorts_the_list() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        if !plugin::all().iter().any(|p| p.id() == "metadata") {
            return;
        }
        let dir = std::env::temp_dir().join("sc_meta_sort");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let chunk = |ty: &[u8], d: &[u8]| [&(d.len() as u32).to_be_bytes()[..], ty, d, &[0; 4]].concat();
        for (name, w, h) in [("a.png", 200u8, 100u8), ("b.png", 90, 2), ("c.png", 100, 100)] {
            let png = [&b"\x89PNG\r\n\x1a\n"[..], &chunk(b"IHDR", &[0, 0, 0, w, 0, 0, 0, h, 8, 6, 0, 0, 0]), &chunk(b"IEND", &[])].concat();
            std::fs::write(dir.join(name), png).unwrap();
        }
        std::fs::write(dir.join("0.txt"), "x").unwrap();
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.panels[0].load(&dir, Some("a.png")).unwrap();
        h.app.panels[0].set_fields(vec!["md_dimensions".into()]);
        let settle = |h: &mut guirust::testing::Harness<App>| {
            for _ in 0..200 {
                h.step();
                if h.app.panels[0].meta_settled() && h.text_rects(tr("md_dimensions")).len() == 1 {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            panic!("the values did not arrive");
        };
        settle(&mut h);
        let names = |h: &guirust::testing::Harness<App>| h.app.panels[0].entries.iter().skip(1).map(|e| e.name.clone()).collect::<Vec<_>>().join(" ");
        let click = |h: &mut guirust::testing::Harness<App>| {
            let at = h.text_rects(tr("md_dimensions"))[0].center();
            h.click(at);
            h.step();
        };
        assert_eq!(names(&h), "folder 0.txt a.png b.png c.png");
        click(&mut h);
        assert_eq!(names(&h), "folder b.png c.png a.png 0.txt");
        assert_eq!(h.app.panels[0].current().unwrap().name, "a.png");
        click(&mut h);
        assert_eq!(names(&h), "folder a.png c.png b.png 0.txt");
        // Another reading of the folder keeps the order.
        h.app.panels[0].refresh();
        settle(&mut h);
        assert_eq!(names(&h), "folder a.png c.png b.png 0.txt");
        h.app.panels[0].set_fields(Vec::new());
        h.step();
        assert_eq!(names(&h), "folder 0.txt a.png b.png c.png", "without the column, by name");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What is typed right after F7 is in the new folder's name.
    #[test]
    fn a_dialog_takes_typing_from_its_first_frame() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.named(NamedKey::F7);
        h.type_text("new");
        h.type_text("_dir");
        h.step();
        let Modal::Mkdir { name, .. } = &h.app.modal else { panic!("no dialog") };
        assert_eq!(name, "new_dir");
    }

    /// Old per-extension vaults move into the one file; a master password locks it,
    /// the prompt opens when an extension reads, and each handle sees its own share.
    #[test]
    fn one_vault_scoped_and_unlocked_by_the_prompt() {
        use sc_api::Vault;
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let files = ["secrets.vault", "remote.vault", "apitest.vault"].map(util::config_file);
        files.iter().for_each(|f| drop(std::fs::remove_file(f)));
        sc_vault::write(&files[1], "R", if sc_vault::DPAPI { None } else { Some("pw") }).unwrap();
        sc_vault::write(&files[2], "A", Some("pw")).unwrap();
        vault::reset();
        vault::PROMPTS.with(|p| p.set(true));
        let (remote, apitest, other) = (vault::Scoped("remote".into()), vault::Scoped("apitest".into()), vault::Scoped("other".into()));
        assert!(vault::state().0, "an old vault behind a master password locks the new one");
        assert!(remote.read().is_err());

        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        assert!(matches!(h.app.modal, Modal::Vault { .. }), "a locked read opens the prompt");
        h.step();
        h.type_text("bad");
        h.named(NamedKey::Enter);
        h.step();
        assert!(matches!(&h.app.modal, Modal::Vault { err, .. } if !err.is_empty()), "a wrong password keeps the prompt");
        h.step();
        h.type_text("pw");
        h.named(NamedKey::Enter);
        h.step();
        assert!(matches!(h.app.modal, Modal::None));
        assert_eq!(remote.read().unwrap().as_deref(), Some("R"));
        assert_eq!(apitest.read().unwrap().as_deref(), Some("A"));
        assert_eq!(other.read().unwrap(), None, "no share of another extension");
        assert!(files[0].exists() && !files[1].exists() && !files[2].exists(), "old files moved in");

        other.write("X").unwrap();
        vault::reset();
        assert_eq!(vault::state(), (true, false), "locked, the password not known yet");
        vault::unlock("pw").unwrap();
        assert_eq!(other.read().unwrap().as_deref(), Some("X"));
        // Without a password only where the system keeps one.
        assert_eq!(vault::set_master(None).is_ok(), sc_vault::DPAPI);
        vault::reset();
        assert_eq!(vault::state().0, !sc_vault::DPAPI);
        if !sc_vault::DPAPI {
            vault::unlock("pw").unwrap();
        }
        assert_eq!(remote.read().unwrap().as_deref(), Some("R"));
        files.iter().for_each(|f| drop(std::fs::remove_file(f)));
        vault::reset();
    }

    #[test]
    fn side_tabs_select_and_close() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        let by_id = |id: &str| plugin::all().iter().position(|p| p.id() == id);
        let (Some(a), Some(b)) = (by_id("websocket"), by_id("sockets")) else { return };
        h.app.side.clear();
        // Wider than the column: whole, on more lines.
        let file = std::env::temp_dir().join(format!("sc_{}.txt", "long name ".repeat(12).trim_end()));
        std::fs::write(&file, "x").unwrap();
        if let Some(hex) = by_id("hex") {
            h.app.panels[0].load(&std::env::temp_dir(), file.file_name().and_then(|n| n.to_str())).unwrap();
            h.app.active = 0;
            h.app.run_cmd(Cmd::Plugin(hex, 0));
            h.step();
            h.step();
            let tab = SIDE_TABS.with(|v| v.borrow()[0].0);
            assert!(tab.height() > 40.0, "{tab:?}");
            let line = |s: &str| h.text_rects(s).iter().any(|r| tab.contains(r.center()));
            assert!(h.texts().iter().any(|t| t.ends_with("name.txt") && line(t)), "the end of the title shows");
            h.app.side.clear();
        }
        let _ = std::fs::remove_file(&file);
        h.app.run_cmd(Cmd::Plugin(a, 0));
        h.step();
        h.app.run_cmd(Cmd::Plugin(b, 0));
        h.step();
        h.step();
        let tabs = SIDE_TABS.with(|v| v.borrow().clone());
        assert_eq!(tabs.len(), 2, "one tab per open view");
        // Tab 1 by its title, then × of tab 0.
        h.click(tabs[0].0.center());
        h.step();
        assert_eq!(h.app.side_tab, 0, "a click on a tab opens it");
        h.click(tabs[1].0.min + vec2(12.0, 14.0));
        h.step();
        assert_eq!(h.app.side_tab, 1, "a click on a tab opens it");
        let tabs = SIDE_TABS.with(|v| v.borrow().clone());
        h.click(tabs[0].1.center());
        h.step();
        h.step();
        assert_eq!(h.app.side.len(), 1, "the tab's × closes that view");
        // A lone view keeps its tab, with its ×.
        assert_eq!(SIDE_TABS.with(|v| v.borrow().len()), 1);
        let x = SIDE_TABS.with(|v| v.borrow()[0].1);
        h.click(x.center());
        h.step();
        assert!(h.app.side.is_empty(), "the last view closes too");
    }

    /// The build script's resources, found by Windows in this test exe.
    #[cfg(windows)]
    #[test]
    fn exe_has_icon_and_version() {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        extern "system" {
            fn FindResourceW(module: *const c_void, name: usize, kind: usize) -> *const c_void;
            fn LoadResource(module: *const c_void, res: *const c_void) -> *const c_void;
            fn SizeofResource(module: *const c_void, res: *const c_void) -> u32;
        }
        // Numbers in place of names: resource 1 of RT_GROUP_ICON and of RT_VERSION.
        let find = |kind: usize| unsafe { FindResourceW(std::ptr::null(), 1, kind) };
        assert!(!find(14).is_null());
        let version = find(16);
        assert!(!version.is_null());
        let data = unsafe {
            let at = LoadResource(std::ptr::null(), version) as *const u8;
            std::slice::from_raw_parts(at, SizeofResource(std::ptr::null(), version) as usize)
        };
        for text in ["Sloppy Disk", util::VERSION] {
            let text: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            assert!(data.windows(text.len()).any(|w| w == text));
        }
    }

    /// A delete leaves the file in use and shows it with the program's name; once free,
    /// "Retry failed" deletes the rest.
    #[cfg(windows)]
    #[test]
    fn a_file_in_use_is_shown_and_retried() {
        let dir = std::env::temp_dir().join(format!("sc_usedel_{}", std::process::id()));
        let top = dir.join("p");
        std::fs::create_dir_all(&top).unwrap();
        for f in ["free.txt", "locked.txt"] {
            std::fs::write(top.join(f), b"x").unwrap();
        }
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        let mut holder = locks::tests::hold(&top.join("locked.txt"));
        h.app.open_modal(Modal::Delete { sources: vec![top.clone()], trash: false });
        h.step();
        h.step();
        h.named(NamedKey::Enter);
        let wait = |h: &mut guirust::testing::Harness<App>| {
            for _ in 0..200 {
                h.step();
                assert!(!h.app.jobs.window_open(), "a delete shows on the toolbar only");
                if h.app.jobs.is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            h.step();
        };
        wait(&mut h);
        let name = h.app.summary.as_ref().and_then(|s| s.holders.first()).map(|p| p.name.clone());
        let texts = h.texts();
        holder.kill().unwrap();
        holder.wait().unwrap();
        let name = name.expect("the program is named");
        assert!(!top.join("free.txt").exists() && top.join("locked.txt").exists());
        assert!(texts.contains(&trf("in_use_by", &[&name])), "{texts:?}");
        assert!(texts.iter().any(|t| t == tr("close_program")), "{texts:?}");
        let at = h.text_rects(tr("retry_failed"))[0].center();
        h.click(at);
        wait(&mut h);
        assert!(h.app.jobs.is_empty() && h.app.summary.is_none() && !top.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// However the borders are dragged, a header keeps room for its label and the arrow.
    #[test]
    fn column_headers_stay_whole() {
        let dir = std::env::temp_dir().join(format!("sc_head_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.c"), b"x").unwrap();
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.panels[0].load(&dir, None).unwrap();
        h.step();
        h.step();
        for b in [3, 2, 1, 0] {
            for dx in [300.0, -300.0] {
                let (xs, y, _, _) = h.app.panels[0].header_borders();
                h.drag(pos(xs[b], y), pos(xs[b] + dx, y));
                h.step();
                for (i, (room, need)) in h.app.panels[0].header_room().into_iter().enumerate() {
                    assert!(room >= need, "border {b} dragged {dx}: header {i} has {room} of {need}");
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// "Column settings" in the header's menu opens the list of columns, which shows and
    /// hides them in both panels; without its column the extension is part of the name.
    #[test]
    fn columns_are_hidden_from_the_header_menu() {
        let dir = std::env::temp_dir().join(format!("sc_cols_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("colname.xyz"), b"x").unwrap();
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.panels.iter_mut().for_each(|p| p.show_cols([true; 4]));
        h.app.panels[0].load(&dir, None).unwrap();
        for _ in 0..3 {
            h.step();
        }
        let heads = |h: &guirust::testing::Harness<App>, key| h.text_rects(tr(key)).len();
        assert_eq!((heads(&h, "attr"), heads(&h, "ext")), (2, 2));
        let (_, y, left, _) = h.app.panels[0].header_borders();
        h.right_click(pos(left + 60.0, y));
        h.step();
        let at = h.text_rects(tr("col_settings"))[0].center();
        h.click(at);
        for _ in 0..3 {
            h.step();
        }
        // The window's rows are painted last.
        for key in ["attr", "ext"] {
            let at = h.text_rects(tr(key)).last().unwrap().center();
            h.click(at);
            h.step();
            h.step();
        }
        assert_eq!(h.app.settings.cols, [false, true, true, false]);
        h.named(NamedKey::Escape);
        h.step();
        h.step();
        assert_eq!((heads(&h, "attr"), heads(&h, "ext"), heads(&h, "size")), (0, 0, 2));
        assert_eq!(h.text_rects("colname.xyz").len(), 1);
        // The border of the first column left works on the name's.
        let (xs, y, _, _) = h.app.panels[0].header_borders();
        h.drag(pos(xs[1], y), pos(xs[1] - 80.0, y));
        h.step();
        let moved = h.app.panels[0].header_borders().0[1];
        assert!((moved - (xs[1] - 80.0)).abs() < 1.5, "{} -> {moved}", xs[1]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The columns window: a mistyped search has the field first, Enter turns it on and off.
    #[test]
    fn a_column_is_found_by_a_mistyped_name() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        if !plugin::all().iter().any(|p| p.id() == "metadata") {
            return;
        }
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.panels[0].set_fields(Vec::new());
        for _ in 0..200 {
            if columns::get().1.is_some_and(|c| c.fields.iter().any(|f| f.key == "md_camera")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        h.app.actions.push((0, PanelAction::Columns));
        for _ in 0..3 {
            h.step();
        }
        let shot = |h: &guirust::testing::Harness<App>, name: &str| {
            if let Some(d) = std::env::var_os("SC_SHOTS") {
                h.save_png(&PathBuf::from(d).join(name));
            }
        };
        shot(&h, "columns_all.png");
        let label = tr("md_camera");
        let mut typed: Vec<char> = label.chars().collect();
        typed.remove(2);
        h.type_text(&typed.into_iter().collect::<String>());
        h.step();
        h.step();
        let Modal::Columns { rows, .. } = &h.app.modal else { panic!("closed") };
        assert!(matches!(&rows[0], ColRow::Field(f) if f.key == "md_camera"), "{:?}", &rows[..rows.len().min(3)]);
        h.named(NamedKey::Enter);
        h.step();
        assert_eq!(h.app.panels[0].fields, ["md_camera"]);
        h.step();
        shot(&h, "columns_found.png");
        h.named(NamedKey::Enter);
        h.step();
        assert!(h.app.panels[0].fields.is_empty() && h.app.settings.fields[0].is_empty());
        h.named(NamedKey::Escape);
        h.step();
        assert!(matches!(h.app.modal, Modal::None));
    }

    /// A double click on the path row makes it a text field: Enter goes to the typed
    /// place, a click elsewhere or Esc brings the crumbs back. A single click on a crumb goes there.
    #[test]
    fn the_path_row_is_a_field_on_double_click() {
        let dir = std::env::temp_dir().join(format!("sc_pathrow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        std::fs::write(dir.join("note.txt"), b"x").unwrap();
        let dir = util::to_drive_path(&dir);
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.panels[0].load(&dir.join("inner"), None).unwrap();
        h.step();
        h.step();
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        // The lowest one in the upper half: the tab and the command line may have the name too.
        let crumb = |h: &guirust::testing::Harness<App>| h.text_rects(&name).into_iter().filter(|r| r.top() < 400.0).max_by(|a, b| a.top().total_cmp(&b.top())).unwrap().center();
        let open = |h: &mut guirust::testing::Harness<App>| {
            let at = crumb(h);
            h.double_click(at);
            h.step();
        };
        let whole = dir.join("inner").display().to_string();
        open(&mut h);
        assert_eq!(h.app.panels[0].path_text(), Some(whole.as_str()));
        std::thread::sleep(std::time::Duration::from_millis(450));
        h.step();
        assert_eq!(h.app.panels[0].path, dir.join("inner"), "the first click must not go");
        // Typed over (all of it is selected), then a click elsewhere: dropped.
        h.type_text("xyz");
        assert_eq!(h.app.panels[0].path_text(), Some("xyz"));
        let away = h.app.panels[0].row_pos(3);
        h.click(away);
        h.step();
        assert_eq!((h.app.panels[0].path_text(), h.app.panels[0].path.as_path()), (None, dir.join("inner").as_path()));
        open(&mut h);
        h.type_text("xyz");
        h.named(NamedKey::Escape);
        h.step();
        assert_eq!((h.app.panels[0].path_text(), h.app.panels[0].path.as_path()), (None, dir.join("inner").as_path()));
        // A file: its folder, the cursor on it. Quotes as Explorer copies them.
        open(&mut h);
        h.type_text(&format!("\"{}\"", dir.join("note.txt").display()));
        h.named(NamedKey::Enter);
        h.step();
        assert_eq!((h.app.panels[0].path_text(), h.app.panels[0].path.as_path()), (None, dir.as_path()));
        assert_eq!(h.app.panels[0].entries[h.app.panels[0].cursor].name, "note.txt");
        // Relative; then up from the field's folder by one click on the crumb.
        open(&mut h);
        h.type_text("inner");
        h.named(NamedKey::Enter);
        h.step();
        assert_eq!(h.app.panels[0].path, dir.join("inner"));
        h.app.go_to("..");
        assert_eq!(h.app.panels[0].path, dir);
        h.app.go_to("inner");
        h.step();
        let at = crumb(&h);
        h.click(at);
        std::thread::sleep(std::time::Duration::from_millis(450));
        h.step();
        assert_eq!(h.app.panels[0].path, dir);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The columns stay in place when the list grows past the panel and gets a scroll bar.
    #[test]
    fn a_scroll_bar_moves_no_column() {
        let dir = std::env::temp_dir().join(format!("sc_barroom_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f000.txt"), b"x").unwrap();
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        // The header's edges, then the right edge of a row's date text.
        let mut look = |n: usize| {
            for i in 1..n {
                std::fs::write(dir.join(format!("f{i:03}.txt")), b"x").unwrap();
            }
            h.step();
            h.app.panels[0].load(&dir, None).unwrap();
            h.step();
            h.step();
            let (xs, y, left, right) = h.app.panels[0].header_borders();
            let row = h.text_rects("txt").into_iter().filter(|r| r.left() > left && r.right() < right && r.top() > y).map(|r| r.left()).next().expect("no row drawn");
            (xs, right, row)
        };
        let few = look(1);
        assert_eq!(few, look(200));
        // The bar shows while the pointer is near the right edge, over the rows; it scrolls them.
        let (_, y, left, right) = h.app.panels[0].header_borders();
        let first = |h: &guirust::testing::Harness<App>| h.text_rects("f000").iter().any(|r| r.left() < right);
        let (x, top) = (right - theme::l().scrollbar_size * 0.5, y + theme::l().row_height);
        let mut strip = |x: f32| {
            h.move_to(pos(x, top + 300.0));
            h.step();
            (0..200).map(|dy| h.pixel((right - 3.0) as usize, top as usize + dy)).collect::<Vec<_>>()
        };
        let away = strip((left + right) * 0.5);
        assert_eq!(away, strip(right - theme::l().scrollbar_zone - 4.0));
        assert_ne!(away, strip(right - theme::l().scrollbar_zone + 4.0));
        if let Some(d) = std::env::var_os("SC_PICS") {
            h.save_png(&PathBuf::from(d).join("bar.png"));
        }
        assert!(first(&h));
        h.drag(pos(x, top + 8.0), pos(x, top + 300.0));
        h.step();
        assert!(!first(&h), "dragging the bar scrolls the list");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn column_border_follows_the_pointer() {
        let dir = std::env::temp_dir().join(format!("sc_coltest_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A name far longer than the panel: it must not push any column out.
        std::fs::write(dir.join(format!("{}.longext", "long name ".repeat(18))), b"x").unwrap();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.panels[0].load(&dir, None).unwrap();
        h.step();
        h.step();
        for b in 0..4 {
            for dx in [-30.0f32, 24.0, -200.0, 200.0] {
                let (xs, y, left, right) = h.app.panels[0].header_borders();
                h.drag(pos(xs[b], y), pos(xs[b] + dx, y));
                h.step();
                let (after, _, _, _) = h.app.panels[0].header_borders();
                let moved = after[b] - xs[b];
                // With the pointer, or stopped at a limit: never the other way, never further.
                assert!(moved * dx >= 0.0 && moved.abs() <= dx.abs() + 1.0, "border {b} dragged {dx}: moved {moved}");
                for k in (0..4).filter(|&k| k != b) {
                    assert!((after[k] - xs[k]).abs() < 1.0, "border {b} dragged {dx}: border {k} moved {}", after[k] - xs[k]);
                }
                assert!(after[0] > left && after[3] < right && after.windows(2).all(|w| w[0] < w[1]), "border {b} dragged {dx}: columns out of view {after:?} in {left}..{right}");
            }
        }
        // A small drag really moves the border (not just "stopped").
        let (xs, y, _, _) = h.app.panels[0].header_borders();
        h.drag(pos(xs[0], y), pos(xs[0] - 20.0, y));
        h.step();
        let (after, _, _, _) = h.app.panels[0].header_borders();
        assert!((after[0] - (xs[0] - 20.0)).abs() <= 1.5, "name/ext border did not follow: {} -> {}", xs[0], after[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Alt+F7 and the button bar, driven by keys and the pointer.
#[cfg(test)]
mod find_and_bar_tests {
    use super::*;
    use guirust::input::Mods;

    fn tree(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sc_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "needle here").unwrap();
        std::fs::write(dir.join("b.log"), "needle").unwrap();
        std::fs::write(dir.join("sub/c.txt"), "nothing").unwrap();
        dir
    }

    /// The tab menu, its dialog, a drag, and what locking changes, by mouse and keys.
    #[test]
    fn panels_are_compared() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = tree("compare");
        let day = |n: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + n * 86400);
        let put = |f: &str, text: &str, n: u64| {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(day(n)).unwrap();
        };
        for (f, text, n) in [("l/same", "x", 1), ("r/same", "x", 1), ("l/newer", "x", 2), ("r/newer", "x", 1), ("l/older", "x", 1), ("r/older", "x", 2), ("l/left", "x", 1), ("r/right", "x", 1), ("l/size", "xx", 1), ("r/size", "x", 1)] {
            put(f, text, n);
        }
        std::fs::create_dir_all(dir.join("l/sub")).unwrap();
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.panels[0].load(&dir.join("l"), None).unwrap();
        h.app.panels[1].load(&dir.join("r"), None).unwrap();
        h.step();
        h.key(Key::Named(NamedKey::F2), guirust::input::Mods { shift: true, ..Default::default() });
        type H = guirust::testing::Harness<App>;
        let marked = |h: &H, k: usize| {
            let mut v: Vec<String> = h.app.panels[k].entries.iter().filter(|e| e.marked).map(|e| e.name.clone()).collect();
            v.sort();
            v
        };
        assert_eq!((marked(&h, 0), marked(&h, 1)), (vec!["left".into(), "newer".into(), "size".into()], vec!["older".into(), "right".into(), "size".into()]));
        h.app.run_cmd(Cmd::Compare(true));
        h.step();
        let listed = |h: &H, k: usize, n: &str| h.app.panels[k].entries.iter().any(|e| e.name == n);
        assert!(!listed(&h, 0, "same") && !listed(&h, 1, "same") && listed(&h, 0, "older") && listed(&h, 0, "sub"));
        assert_eq!(marked(&h, 0), ["left", "newer", "size"]);
        // Once it is no longer the same, it is there again.
        put("l/same", "xyz", 3);
        h.app.panels[0].refresh();
        assert!(listed(&h, 0, "same"));
        h.app.run_cmd(Cmd::FilterAll);
        h.app.active ^= 1;
        h.app.run_cmd(Cmd::FilterAll);
        h.step();
        assert!(listed(&h, 1, "same") && listed(&h, 0, "same"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Through the real library: both marked files, and a window that does not close over
    /// unsaved work.
    #[test]
    fn two_files_side_by_side() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = tree("side_by_side");
        std::fs::write(dir.join("first.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("second.txt"), "one\nthree\n").unwrap();
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.panels[0].load(&dir, None).unwrap();
        h.step();
        h.app.panels[0].mark_mask("first.txt second.txt", true, false);
        let open = "file_compare.open";
        h.app.run_cmd(App::command(open).expect("built and on").1);
        let (win, size) = (h.app.ext_windows[0].0.clone(), (1200.0, 760.0));
        for _ in 0..100 {
            if h.viewport_texts(&win, size).iter().any(|t| t == "three") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if let Some(d) = std::env::var_os("SC_PICTURES") {
            h.save_viewport_png(&win, size, &PathBuf::from(d).join("compare.png"));
        }
        let to_right = h.viewport_texts(&win, size).into_iter().find(|t| t.ends_with(" →")).unwrap();
        let at = h.viewport_text_rects(&win, size, &to_right)[0].center();
        h.viewport_click(&win, size, at);
        assert!(!h.viewport_texts(&win, size).iter().any(|t| t == "three"));
        assert!(h.app.ext_windows[0].1.busy() && !h.app.ext_windows[0].1.closing() && !h.app.running_work().is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("second.txt")).unwrap(), "one\nthree\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Comments by hand, as a column, and after a copy; a shortcut; attributes and a date.
    #[test]
    fn what_files_carry() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = tree("carry");
        std::fs::create_dir_all(dir.join("to")).unwrap();
        std::fs::write(dir.join("noted.txt"), "x").unwrap();
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.panels[0].load(&dir, Some("noted.txt")).unwrap();
        h.app.panels[1].load(&dir.join("to"), None).unwrap();
        h.step();
        type H = guirust::testing::Harness<App>;
        let until = |h: &mut H, what: &dyn Fn(&H) -> bool| {
            for _ in 0..200 {
                h.step();
                if what(h) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("never came: {:?}", h.texts());
        };
        let ctrl = |shift| guirust::input::Mods { ctrl: true, shift, ..Default::default() };
        h.key(Key::Character("z".into()), ctrl(false));
        h.step();
        h.type_text("Mine to keep");
        h.named(NamedKey::Enter);
        h.key(Key::Named(NamedKey::F2), ctrl(true));
        until(&mut h, &|h| h.texts().iter().any(|t| t == "Mine to keep"));
        h.key(Key::Named(NamedKey::F2), ctrl(true));
        h.step();
        assert!(!h.texts().iter().any(|t| t == "Mine to keep"));
        h.app.jobs.add_transfer(JobKind::Copy, "copy".into(), vec![dir.join("noted.txt")], dir.join("to"), Default::default());
        until(&mut h, &|h| h.app.jobs.is_empty());
        assert_eq!(comments::get(&dir.join("to/noted.txt")), "Mine to keep");
        h.key(Key::Named(NamedKey::F5), ctrl(true));
        h.step();
        assert!(h.app.panels[1].entries.iter().any(|e| e.name.starts_with("noted.txt") && e.name != "noted.txt"), "the shortcut");
        h.app.run_cmd(Cmd::Attributes);
        h.step();
        h.step();
        if let Some(d) = std::env::var_os("SC_PICTURES") {
            h.save_png(&PathBuf::from(d).join("attributes.png"));
        }
        if let Modal::Attributes(f) = &mut h.app.modal {
            f.date = "2001-02-03".into();
        }
        h.named(NamedKey::Enter);
        until(&mut h, &|h| h.app.jobs.is_empty());
        assert_eq!(std::fs::metadata(dir.join("noted.txt")).unwrap().modified().ok(), attrs::parse_time("2001-02-03"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tabs_by_hand() {
        use tabs::Lock;
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = tree("tabs_hand");
        for d in ["one", "two", "three"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.active = 0;
        h.app.panels[0].tabs = Default::default();
        h.app.panels[0].load(&dir.join("one"), None).unwrap();
        h.app.panels[0].open_tab(dir.join("two"), true);
        h.app.panels[0].open_tab(dir.join("three"), true);
        h.step();
        type H = guirust::testing::Harness<App>;
        let names = |h: &H| h.app.panels[0].tabs.list().iter().map(|t| t.label()).collect::<Vec<_>>();
        // The tabs are the topmost texts of their names.
        let at = |h: &H, name: &str| h.text_rects(name).into_iter().filter(|r| r.left() < 640.0).min_by(|a, b| a.top().total_cmp(&b.top())).unwrap().center();
        let choose = |h: &mut H, tab: &str, key: &'static str| {
            h.right_click(at(h, tab));
            h.step();
            h.step();
            let r = h.text_rects(tr(key)).into_iter().next_back().unwrap_or_else(|| panic!("{key}"));
            h.click(r.center());
            h.step();
            h.step();
        };
        assert_eq!(names(&h), ["one", "two", "three"]);
        let (a, b) = (at(&h, "one"), at(&h, "three"));
        h.drag(a, b + guirust::geom::vec2(12.0, 0.0));
        h.step();
        assert_eq!(names(&h), ["two", "three", "one"]);
        choose(&mut h, "three", "tab_rename");
        h.type_text("Mine");
        h.named(NamedKey::Enter);
        h.step();
        assert_eq!(names(&h), ["two", "Mine", "one"]);
        choose(&mut h, "two", "tab_lock");
        assert_eq!(h.app.panels[0].tabs.list()[0].lock, Lock::Fixed);
        let shown = h.app.panels[0].tabs.at();
        h.click(at(&h, "*two"));
        h.step();
        assert!(shown != 0 && h.app.panels[0].path == dir.join("two"));
        h.app.panels[0].go_parent();
        h.step();
        assert_eq!(names(&h).len(), 4, "the locked one keeps its folder");
        assert_eq!((h.app.panels[0].tabs.at(), h.app.panels[0].path.clone()), (1, dir.clone()));
        choose(&mut h, "one", "close_other_tabs");
        assert_eq!(names(&h), ["*two", "one"]);
        assert_eq!(h.app.panels[0].path, dir.join("one"));
        // The panel's folders and tabs are there again after a restart.
        let (lines, seen) = (h.app.panels[0].tabs.lines(), h.app.panels[0].history());
        let mut p = Panel::new(dir.join("one"), &h.app.settings);
        p.restore(&lines, &seen.iter().rev().map(|d| d.to_string_lossy().into_owned()).collect::<Vec<_>>());
        assert_eq!(p.tabs.lines(), lines);
        assert_eq!(p.history(), seen);
        p.history_step(-1);
        assert_eq!(p.path, seen[1]);
        choose(&mut h, "one", "tab_other");
        assert_eq!(h.app.panels[1].path, dir.join("one"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_as_text() {
        let dir = tree("as_text");
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.panels[0].load(&dir, Some("b.log")).unwrap();
        let got = |h: &mut guirust::testing::Harness<App>, what| {
            h.app.run_cmd(Cmd::CopyText(what));
            h.app.clip_text.take().unwrap()
        };
        assert_eq!(got(&mut h, CopyText::Names), "b.log");
        assert_eq!(got(&mut h, CopyText::Folder), dir.to_string_lossy());
        h.app.panels[0].mark_all(true);
        let lines = |s: String| s.lines().map(String::from).collect::<Vec<_>>();
        assert!(lines(got(&mut h, CopyText::Names)).ends_with(&["a.txt".into(), "b.log".into()]));
        assert!(lines(got(&mut h, CopyText::Paths)).contains(&dir.join("a.txt").to_string_lossy().into_owned()));
        assert!(lines(got(&mut h, CopyText::Details)).iter().any(|l| l.starts_with("a.txt\t11") && l.split('\t').count() == 4));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A program with spaces in its path and an argument with quotes.
    #[cfg(windows)]
    #[test]
    fn a_typed_line_reaches_the_shell_unchanged() {
        let dir = tree("as typed");
        std::fs::write(dir.join("say it.cmd"), "@echo %~1> \"%~2\"\r\n").unwrap();
        let out = dir.join("o u t.txt");
        util::run_shell(&format!("\"{}\" \"x  y\" \"{}\"", dir.join("say it.cmd").display(), out.display()), &dir, false).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::fs::read_to_string(&out).unwrap_or_default().is_empty() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(std::fs::read_to_string(&out).unwrap_or_default().trim_end(), "x  y");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bar_separator_shows_and_labels_can_go() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.tbar = vec![toolbar::Button::command("refresh")];
        h.step();
        let strip = h.app.tbar_rect;
        // Right click on the empty part of the bar: the menu offers the separator.
        h.right_click(guirust::geom::pos(strip.right() - 40.0, strip.center().y));
        h.step();
        let offered = h.app.pop.as_ref().is_some_and(|m| m.items.iter().flatten().any(|(t, a)| t == tr("bar_separator") && matches!(a, PickAct::Bar(_, _, BarOp::Separator))));
        assert!(offered, "the bar menu offers a separator");
        h.app.pop = None;
        h.app.bar_op(false, usize::MAX, BarOp::Separator);
        h.step();
        assert!(h.app.tbar.last().is_some_and(|b| b.separator));
        // The separator is drawn: a line right of the only button, where the bar is otherwise empty.
        let y = strip.center().y as usize;
        let bg = h.pixel(strip.right() as usize - 20, y);
        let line = (strip.left() as usize..strip.right() as usize - 20).rev().take_while(|&x| x > strip.left() as usize + 40).any(|x| h.pixel(x, y) != bg);
        assert!(line, "a separator is visible");
        let tall = h.app.tbar_rect.height();
        h.app.settings.toolbar_labels = false;
        h.step();
        h.step();
        assert!(h.app.tbar_rect.height() < tall, "without labels the bar is lower");
    }

    /// The bar is kept in one file for all tests.
    static BAR: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Right click on a menu entry, also in a submenu: on the bar, and off it again.
    #[test]
    fn menu_entries_are_pinned_to_the_bar() {
        let _bar = BAR.lock().unwrap_or_else(|e| e.into_inner());
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(toolbar::defaults().iter().any(|b| b.command_id() == Some("find")));
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        let keep = h.app.tbar.clone();
        h.app.tbar = vec![toolbar::Button::command("refresh")];
        h.step();
        let on = |h: &guirust::testing::Harness<App>, t: &str| h.text_rects(t).first().unwrap_or_else(|| panic!("{t}: {:?}", h.texts())).center();
        for (path, label, id) in [(vec![tr("m_tools")], tr("find"), "find"), (vec![tr("m_go"), tr("m_tabs")], tr("new_tab"), "new_tab")] {
            for (pinned, offer) in [(true, tr("bar_pin")), (false, tr("bar_unpin"))] {
                for p in &path {
                    let at = on(&h, p);
                    h.click(at);
                    h.step();
                    h.step();
                }
                // A command on the bar has the same text there.
                let at = *h.text_rects(label).last().unwrap();
                h.right_click(at.center());
                h.step();
                assert!(h.text_rects(tr("tree")).is_empty() && h.text_rects(tr("cmd_history")).is_empty(), "the menu gives way");
                let at = on(&h, offer);
                h.click(at);
                h.step();
                assert!(h.app.pop.is_none());
                let ids: Vec<_> = h.app.tbar.iter().filter_map(|b| b.command_id()).collect();
                assert_eq!(ids, if pinned { vec!["refresh", id] } else { vec!["refresh"] });
                assert_eq!(toolbar::load(false).len(), ids.len(), "kept");
            }
        }
        toolbar::save(false, &keep);
        // Whatever can be pinned has an icon; other tests install tools of their own.
        let ours = |id: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join("../extensions").join(id).is_dir();
        let mut ids: Vec<String> = ACTIONS.iter().map(|a| a.0.to_string()).collect();
        ids.extend(plugin::all().iter().filter(|p| ours(p.id())).flat_map(|p| p.commands().iter().map(|c| format!("{}.{}", p.id(), c.id)).collect::<Vec<_>>()));
        let bare: Vec<_> = ids.iter().filter(|id| h.app.icons.named(&App::command_icon(id)).is_none()).collect();
        assert!(bare.is_empty(), "no icon: {bare:?}");
    }

    #[test]
    fn menus_hold_known_commands_once() {
        let mut seen = std::collections::HashSet::new();
        for id in MENUS.iter().flat_map(|m| m.1).filter(|id| !id.is_empty()) {
            assert!(seen.insert(*id), "{id} is there twice");
            match id.split_at(1) {
                (">", sub) => assert!(MENUS[MENU_BAR..].iter().any(|m| m.0 == sub), "{id}"),
                ("*", kind) => assert!(["columns", "views", "drop", "extensions"].contains(&kind), "{id}"),
                _ => assert!(ACTIONS.iter().any(|a| a.0 == *id), "{id}"),
            }
        }
        for (name, _) in &MENUS[MENU_BAR..] {
            assert!(seen.contains(format!(">{name}").as_str()), "{name} cannot be reached");
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../extensions");
        for p in plugin::all().iter().filter(|p| dir.join(p.id()).is_dir() && !p.commands().is_empty()) {
            assert!(GROUPS.iter().any(|g| g.0 == plugin::group(p.id())), "{} has no group", p.id());
        }
    }

    /// View menu: a view is saved under a name, called back, shown as the present one, deleted.
    #[test]
    fn a_saved_view_comes_back() {
        let dir = tree("savedview");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        (h.app.settings.trees, h.app.settings.stacked, h.app.settings.side_bar) = (0, false, false);
        h.app.settings.views.clear();
        h.app.active = 0;
        h.app.panels[0].load(&dir, None).unwrap();
        h.step();
        let choose = |h: &mut guirust::testing::Harness<App>, path: &[&str]| {
            for p in path {
                let mut at = h.text_rects(&format!("{}{p}", gfx::TICK_ROOM));
                at.extend(h.text_rects(p));
                let at = at.last().unwrap_or_else(|| panic!("{p}: {:?}", h.texts())).center();
                h.click(at);
                h.step();
                h.step();
            }
        };
        let view = tr("m_show");
        choose(&mut h, &[view, tr("thumbs")]);
        choose(&mut h, &[view, tr("m_sort"), tr("sort_size")]);
        choose(&mut h, &[view, tr("stacked")]);
        choose(&mut h, &[view, tr("tree_panel")]);
        assert!([Cmd::Thumbs, Cmd::Sort(SortKey::Size), Cmd::Stacked, Cmd::TreePanel].iter().all(|c| h.app.is_on(*c)));
        choose(&mut h, &[view, tr("col_save_view")]);
        let Modal::SaveView { name } = &mut h.app.modal else { panic!("it asks for a name") };
        *name = "Fox".into();
        h.step();
        let ok = h.text_rects(tr("ok")).last().unwrap().center();
        h.click(ok);
        h.step();
        assert_eq!(h.app.settings.views.len(), 1);
        assert!(h.app.is_on(Cmd::SavedView(0)));
        choose(&mut h, &[view, tr("brief")]);
        choose(&mut h, &[view, tr("m_sort"), tr("sort_name")]);
        choose(&mut h, &[view, tr("stacked")]);
        choose(&mut h, &[view, tr("tree_panel")]);
        assert!(!h.app.is_on(Cmd::SavedView(0)));
        choose(&mut h, &[view]);
        if let Some(d) = std::env::var_os("SC_PICTURES") {
            h.save_png(&Path::new(&d).join("menu-view.png"));
        }
        assert_eq!(h.text_rects("✓").len(), 1, "the list mode");
        choose(&mut h, &["Fox"]);
        assert!(h.app.is_on(Cmd::SavedView(0)));
        assert!(h.app.settings.stacked && h.app.panels[0].view == View::Thumbs && h.app.panels[0].tree.is_some());
        assert!(h.app.panels[0].order() == (SortKey::Size, "", true));
        choose(&mut h, &[view, tr("col_delete_view"), "Fox"]);
        assert!(h.app.settings.views.is_empty());
        if let Some(d) = std::env::var_os("SC_PICTURES") {
            for (menu, file) in [("m_files", "menu-file.png"), ("m_go", "menu-go.png"), ("m_tools", "menu-tools.png")] {
                choose(&mut h, &[tr(menu)]);
                if menu == "m_tools" {
                    choose(&mut h, &[tr("group_network")]);
                }
                h.save_png(&Path::new(&d).join(file));
                h.key(Key::Named(NamedKey::Escape), Default::default());
                h.step();
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_pick_wraps_and_its_last_line_chooses() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        let long = format!("{}tail", "a_rather_long_folder\\".repeat(8));
        let items = vec![(long.clone(), PickAct::SetCmd("long".into())), ("short".into(), PickAct::SetCmd("short".into()))];
        h.app.open_modal(Modal::Pick { title: "Pick".into(), items, sel: 1, letters: false });
        h.step();
        h.step();
        let parts: Vec<String> = h.texts().into_iter().filter(|t| long.contains(t.as_str()) && (t.contains("a_rather_long_folder") || t.ends_with("tail"))).collect();
        assert!(parts.len() > 1 && parts.concat() == long, "{parts:?}");
        let last = h.text_rects(parts.last().unwrap())[0];
        assert!(h.text_rects("short").iter().any(|r| r.top() >= last.bottom() - 1.0), "the next row starts below");
        h.click(last.center());
        h.step();
        assert!(matches!(h.app.modal, Modal::None));
        assert_eq!(h.app.cmdline, "long");
    }

    #[test]
    fn tree_column_navigates_its_own_panel() {
        let dir = tree("treecol");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.active = 0;
        h.app.panels[0].load(&dir, None).unwrap();
        let other = h.app.panels[1].path.clone();
        h.app.run_cmd(Cmd::TreePanel);
        h.step();
        h.step();
        assert_eq!(h.app.panels[0].tree_selected().as_deref(), Some(dir.as_path()), "the tree opens at the panel's folder");
        // The + before the folder opens it, then a click lists the sub-folder here.
        let (_, mark) = h.app.panels[0].tree_row_pos(&dir).expect("folder row");
        h.click(mark);
        h.step();
        h.step();
        let (row, _) = h.app.panels[0].tree_row_pos(&dir.join("sub")).expect("opened by its +");
        h.click(row);
        h.step();
        h.step();
        assert_eq!(h.app.panels[0].path, dir.join("sub"), "a click in the tree lists that folder in the same panel");
        assert_eq!(h.app.panels[1].path, other, "the other panel stays");
        h.app.panels[0].load(&dir, None).unwrap();
        h.step();
        assert_eq!(h.app.panels[0].tree_selected().as_deref(), Some(dir.as_path()), "the tree follows the panel");
        h.app.run_cmd(Cmd::TreePanel);
        h.step();
        assert!(h.app.panels[0].tree_selected().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl+Shift+F8: a tree both panels share, then one for each, then none.
    #[test]
    fn a_common_tree_serves_the_active_panel() {
        let dir = tree("sharedtree");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.settings.trees = 0;
        h.app.show_trees();
        h.app.active = 1;
        for p in &mut h.app.panels {
            p.load(&dir, None).unwrap();
        }
        let press = |h: &mut guirust::testing::Harness<App>| h.key(Key::Named(NamedKey::F8), Mods { ctrl: true, shift: true, ..Default::default() });
        press(&mut h);
        h.step();
        let left = |h: &guirust::testing::Harness<App>| h.app.panels[0].full_rect.left();
        assert!(h.app.shared_tree.as_ref().is_some_and(|t| t.selected() == Some(dir.as_path())) && left(&h) > 140.0);
        // The + of the folder's row opens it; the row of the sub-folder goes there.
        let row = *h.text_rects(&dir.file_name().unwrap().to_string_lossy()).iter().min_by(|a, b| a.left().total_cmp(&b.left())).unwrap();
        h.click(pos(row.left() - 12.0, row.center().y));
        h.step();
        let sub = *h.text_rects("sub").iter().find(|r| r.right() < left(&h)).expect("the sub-folder in the tree");
        h.click(sub.center());
        h.step();
        assert_eq!((&h.app.panels[0].path, &h.app.panels[1].path), (&dir, &dir.join("sub")));
        h.app.active = 0;
        h.step();
        assert_eq!(h.app.shared_tree.as_ref().unwrap().selected(), Some(dir.as_path()), "the other panel's folder");
        press(&mut h);
        h.step();
        assert!(h.app.shared_tree.is_none() && h.app.panels.iter().all(|p| p.tree.is_some()));
        press(&mut h);
        h.step();
        assert!(h.app.panels.iter().all(|p| p.tree.is_none()) && left(&h) < 20.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panels_above_each_other() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.settings.stacked = false;
        h.app.settings.split_rows = [0.5];
        h.app.run_cmd(Cmd::Stacked);
        h.step();
        let at = |h: &guirust::testing::Harness<App>| [0, 1].map(|i| h.app.panels[i].full_rect);
        let [a, b] = at(&h);
        assert!(a.bottom() <= b.top() && a.left() == b.left() && a.width() > 1200.0, "{a:?} {b:?}");
        let gap = pos(600.0, (a.bottom() + b.top()) / 2.0);
        h.drag(gap, pos(600.0, gap.y + 100.0));
        h.step();
        assert!((at(&h)[0].bottom() - a.bottom() - 100.0).abs() < 3.0, "the boundary moves");
        h.app.run_cmd(Cmd::Terminal);
        h.step();
        let [a, b] = at(&h);
        assert!(a.bottom() <= b.top() && a.width() == b.width() && a.width() < 1000.0, "the third column stays beside them");
        h.app.side.clear();
        h.app.run_cmd(Cmd::Stacked);
        h.step();
        let [a, b] = at(&h);
        assert!(a.right() <= b.left() && a.top() == b.top());
    }

    /// The second bar: shown, a button pressed, dragged elsewhere, a command pinned to it.
    #[test]
    fn side_bar_beside_the_panels() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.settings.side_bar = false;
        let keep = h.app.side_bar.clone();
        h.app.side_bar = ["refresh", "stacked", "side_bar"].map(toolbar::Button::command).to_vec();
        h.app.settings.stacked = false;
        h.app.run_cmd(Cmd::SideBar);
        h.step();
        let at = |h: &guirust::testing::Harness<App>, i: usize| h.app.side_bar_hits[i].1.center();
        let (bar, left) = (h.app.side_bar_rect, h.app.panels[0].full_rect);
        assert!(bar.left() < 3.0 && bar.right() <= left.left() && left.left() < 60.0 && bar.top() == left.top(), "{bar:?} {left:?}");
        let p = at(&h, 1);
        h.click(p);
        h.step();
        assert!(h.app.settings.stacked, "its command ran");
        h.app.settings.stacked = false;
        let (a, b) = (at(&h, 0), at(&h, 2));
        h.drag(a, b);
        h.step();
        let ids = |h: &guirust::testing::Harness<App>| h.app.side_bar.iter().filter_map(|b| b.command_id().map(String::from)).collect::<Vec<_>>();
        assert_eq!(ids(&h), ["stacked", "side_bar", "refresh"]);
        let main = h.app.tbar.len();
        h.app.pin_menu(Cmd::Edit);
        assert_eq!(h.app.pop.as_ref().unwrap().items.len(), 2);
        h.app.pop = None;
        h.app.pick_act(PickAct::Pin(true, "edit".into()));
        assert_eq!((ids(&h).last().map(String::as_str), h.app.tbar.len()), (Some("edit"), main));
        h.right_click(b);
        h.step();
        assert!(matches!(h.app.pop.as_ref().unwrap().items[0], Some((_, PickAct::Bar(true, 2, BarOp::Properties)))));
        h.app.pop = None;
        h.app.dropped(Some(pos(b.x, bar.bottom() - 4.0)), vec![test_dir()]);
        assert!(h.app.side_bar.last().is_some_and(|b| b.command_id().is_none()) && h.app.tbar.len() == main, "dropped on it");
        h.app.run_cmd(Cmd::SideBar);
        h.step();
        assert!(h.app.panels[0].full_rect.left() < 3.0);
        toolbar::save(true, &keep);
    }

    /// Ctrl+D: a submenu, and the editor with its buttons.
    #[test]
    fn hotlist_with_names_and_submenus() {
        let dir = tree("hotlist");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.settings.hotlist = vec![hotlist::Hot { menu: "Work".into(), name: "Fox".into(), path: dir.to_string_lossy().into_owned() }, hotlist::Hot::parse("C:\\x")];
        h.key(Key::Character("d".into()), Mods { ctrl: true, ..Default::default() });
        h.step();
        h.step();
        h.named(NamedKey::Enter);
        h.step();
        h.step();
        assert!(h.texts().iter().any(|t| t == "Fox"), "the submenu: {:?}", h.texts());
        h.named(NamedKey::Enter);
        h.step();
        assert_eq!(h.app.panels[0].path, dir);
        h.app.pick_act(PickAct::HotEdit);
        h.step();
        h.step();
        let press = |h: &mut guirust::testing::Harness<App>, t: &str| {
            let r = *h.text_rects(t).last().unwrap_or_else(|| panic!("{t}: {:?}", h.texts()));
            h.click(r.center());
            h.step();
        };
        press(&mut h, tr("hot_down"));
        press(&mut h, tr("hot_new"));
        let Modal::Hotlist { list, sel } = &mut h.app.modal else { panic!("the editor") };
        assert_eq!((list.len(), *sel, list[1].name.as_str(), list[2].menu.as_str()), (3, 2, "Fox", "Work"), "the new one is in the same submenu");
        list[2].name = "nowhere".into();
        h.step();
        if let Some(d) = std::env::var_os("SC_PICTURES") {
            h.save_png(&Path::new(&d).join("hotlist.png"));
        }
        press(&mut h, tr("ok"));
        let names: Vec<_> = h.app.settings.hotlist.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["", "Fox"], "one without a folder is not kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Preferences → Display: a mask and its colour, seen on the names in the list.
    #[test]
    fn names_take_the_colour_of_their_mask() {
        const TALL: (f32, f32) = (760.0, 1000.0);
        let dir = tree("filecolors");
        // No drive has this name.
        std::fs::write(dir.join("fox.txt"), "").unwrap();
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        (h.app.settings.file_colors_on, h.app.settings.file_colors) = (false, None);
        h.app.active = 1;
        h.app.panels[0].load(&dir, None).unwrap();
        (h.app.prefs_open, h.app.prefs_tab) = (true, 1);
        let find = |h: &mut guirust::testing::Harness<App>, t: &str| h.viewport_text_rects("prefs", TALL, t);
        assert!(find(&mut h, tr("rule_add_pattern")).is_empty(), "nothing to set while it is off");
        let title = find(&mut h, tr("sec_file_colors"))[0];
        h.viewport_click("prefs", TALL, pos(TALL.0 - 21.0, title.center().y));
        assert!(h.app.settings.file_colors_on && h.app.settings.file_colors.is_none());
        let n = filecolor::defaults().len();
        if let Some(d) = std::env::var_os("SC_PICTURES") {
            h.save_viewport_png("prefs", TALL, &Path::new(&d).join("filecolors.png"));
        }
        let add = find(&mut h, tr("rule_add_pattern"))[0];
        h.viewport_click("prefs", TALL, add.center());
        let list = h.app.settings.file_colors.as_mut().expect("a list of one's own");
        assert_eq!(list.len(), n + 1);
        list[n] = filecolor::FileColor { name: "Mine".into(), masks: "fox.* sub\\".into(), color: guirust::geom::Color::rgb(1, 2, 3) };
        // The first that matches decides: the new one goes above the documents.
        for at in (1..=n).rev() {
            let up = find(&mut h, "↑")[at];
            h.viewport_click("prefs", TALL, up.center());
        }
        assert_eq!(h.app.settings.file_colors.as_ref().unwrap()[0].name, "Mine");
        // Its swatch opens the picker; a drag there reaches the list at the release.
        let up = find(&mut h, "↑")[0];
        h.viewport_click("prefs", TALL, pos(up.left() - 32.0, up.center().y));
        assert!(!find(&mut h, "HEX").is_empty(), "the picker is open");
        h.viewport_click("prefs", TALL, pos(up.left() - 32.0, up.bottom() + 100.0));
        let own = h.app.settings.file_colors.as_ref().unwrap()[0].color;
        assert!(own != guirust::geom::Color::rgb(1, 2, 3) && own.a == 255, "{own:?}");
        h.step();
        assert_eq!(h.entries_text_color("fox"), Some(own));
        assert_eq!(h.entries_text_color("[sub]"), Some(own));
        h.app.prefs_open = false;
        h.app.panels[0].entries.iter_mut().filter(|e| e.name == "fox.txt").for_each(|e| e.marked = true);
        h.step();
        assert!(h.entries_text_color("fox") != Some(own), "a marked one is red");
        h.app.settings.file_colors_on = false;
        h.app.apply_settings();
        h.step();
        assert!(h.entries_text_color("[sub]") != Some(own));
        h.app.settings.file_colors = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_marked_ones_stay() {
        let dir = tree("onlymarked");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.panels[0].load(&dir, None).unwrap();
        let names = |h: &guirust::testing::Harness<App>| h.app.panels[0].entries.iter().filter(|e| !e.is_parent).map(|e| e.name.clone()).collect::<Vec<_>>();
        let all = names(&h);
        h.app.run_cmd(Cmd::OnlyMarked);
        assert_eq!(names(&h), all, "nothing marked: nothing happens");
        h.app.panels[0].entries.iter_mut().filter(|e| e.name == "a.txt").for_each(|e| e.marked = true);
        h.app.run_cmd(Cmd::OnlyMarked);
        h.step();
        assert_eq!(names(&h), ["a.txt"]);
        assert!(h.app.panels[0].entries.iter().any(|e| e.marked), "and it stays marked");
        h.app.panels[0].load(&dir.join("sub"), None).unwrap();
        assert!(!names(&h).is_empty(), "another folder is not filtered");
        h.app.panels[0].load(&dir, None).unwrap();
        h.app.run_cmd(Cmd::FilterAll);
        assert_eq!(names(&h), all);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl+Shift+Q: a window that follows the cursor; both panels stay.
    #[test]
    fn quick_view_in_its_own_window() {
        const SIZE: (f32, f32) = (760.0, 600.0);
        let dir = tree("quickwindow");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.panels[0].load(&dir, Some("a.txt")).unwrap();
        let press = |h: &mut guirust::testing::Harness<App>| h.key(Key::Character("q".into()), Mods { ctrl: true, shift: true, ..Default::default() });
        press(&mut h);
        let seen = |h: &mut guirust::testing::Harness<App>, t: &str| {
            (0..500).any(|_| {
                h.step();
                std::thread::sleep(std::time::Duration::from_millis(5));
                h.viewport_texts(QUICK_WINDOW, SIZE).iter().any(|x| x == t)
            })
        };
        assert!(seen(&mut h, "needle here") && seen(&mut h, "a.txt"));
        assert!(h.app.qv.is_none());
        h.app.panels[0].cursor = 0;
        assert!(seen(&mut h, tr("nothing_to_show")), "on ..");
        h.viewport_named(QUICK_WINDOW, SIZE, NamedKey::Escape);
        assert!(h.app.quick.is_none());
        press(&mut h);
        press(&mut h);
        assert!(h.app.quick.is_none(), "the key puts it away too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ctrl_h_shows_hidden_entries_dimmed() {
        let dir = tree("hidden");
        std::fs::write(dir.join(".secret"), "x").unwrap();
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.settings.show_hidden = false;
        h.app.apply_settings();
        h.app.active = 0;
        h.app.panels[0].load(&dir, None).unwrap();
        h.step();
        assert!(!h.app.panels[0].entries.iter().any(|e| e.name == ".secret"));
        h.key(Key::Character("h".into()), Mods { ctrl: true, ..Default::default() });
        h.step();
        let e = &h.app.panels[0].entries;
        assert!(e.iter().any(|e| e.name == ".secret" && e.hidden), "listed and flagged");
        assert!(e.iter().any(|e| e.name == "a.txt" && !e.hidden));
        h.key(Key::Character("h".into()), Mods { ctrl: true, ..Default::default() });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Preferences → IO operations lists the system drive with its test button.
    #[test]
    fn io_page_lists_the_drives() {
        const SIZE: (f32, f32) = (760.0, 600.0);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.prefs_open = true;
        h.app.prefs_tab = 4;
        let drive = std::env::var("SystemDrive").unwrap_or("C:".into());
        let seen = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let t = h.viewport_texts("prefs", SIZE);
            t.iter().any(|t| t.contains(&drive)) && t.iter().any(|t| t == tr("speed_test")) && t.iter().any(|t| t == tr("speed_read"))
        });
        assert!(seen, "{:?}", h.viewport_texts("prefs", SIZE));
        if let Some(png) = std::env::var_os("SLOPPYDISK_TEST_PNG") {
            h.save_viewport_png("prefs", SIZE, std::path::Path::new(&png));
        }
    }

    /// Preferences → Extensions: a tile with the name and the description of each.
    #[test]
    fn extensions_page_lists_every_extension() {
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.prefs_open = true;
        h.app.prefs_tab = 6;
        let t = h.viewport_texts("prefs", (760.0, 4000.0));
        assert!(t.iter().any(|t| t == tr("ext_check")), "{t:?}");
        for x in plugin::all() {
            assert!(t.contains(&x.name()), "{} missing: {t:?}", x.name());
        }
    }

    #[test]
    fn a_window_edge_keeps_the_press_from_the_button_beneath() {
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.click(guirust::geom::pos(1278.0, 818.0));
        assert!(!h.app.quit, "the corner resizes");
        h.click(guirust::geom::pos(1260.0, 808.0));
        assert!(h.app.quit, "the button beside it quits");
    }

    #[test]
    fn help_menu_opens_the_about_page() {
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        // The menu whose list holds "About", then that entry in it.
        let about = tr("pref_about");
        let listed = |h: &guirust::testing::Harness<App>| h.texts().iter().any(|t| t.starts_with(&*about));
        assert!(!listed(&h));
        let x = (10..600).step_by(10).find(|&x| {
            h.click(guirust::geom::pos(x as f32, 42.0));
            listed(&h)
        });
        let x = x.expect("a menu with About") as f32;
        // From below: About is the last entry, the update check above it must not run.
        for y in (60..300).rev().step_by(10) {
            if !listed(&h) {
                h.click(guirust::geom::pos(x, 42.0));
            }
            h.click(guirust::geom::pos(x + 20.0, y as f32));
            if h.app.prefs_open {
                break;
            }
        }
        assert!(h.app.prefs_open, "About opens the preferences window");
        assert_eq!(h.app.prefs_tab, ABOUT_TAB);
    }

    #[test]
    fn the_about_page_opens_the_licences() {
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.prefs_open = true;
        h.app.prefs_tab = ABOUT_TAB;
        let size = (760.0, 600.0);
        let at = h.viewport_text_rects("prefs", size, tr("about_licenses"))[0].center();
        h.viewport_click("prefs", size, at);
        let file = util::OPENED.take().expect("the button opens a file");
        let text = std::fs::read_to_string(file).unwrap();
        for part in ["OpenSSL", "Inter (font)", "Material Symbols (icons)", "Rust standard library"] {
            assert!(text.contains(part), "{part}");
        }
    }

    #[test]
    fn the_about_page_opens_ko_fi() {
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.prefs_open = true;
        h.app.prefs_tab = ABOUT_TAB;
        let size = (760.0, 600.0);
        let at = h.viewport_text_rects("prefs", size, "Ko-fi")[0];
        // On the cup, left of the text.
        h.viewport_click("prefs", size, guirust::geom::pos(at.left() - 18.0, at.center().y));
        assert_eq!(util::OPENED.take(), Some(PathBuf::from(util::DONATE_URL)));
    }

    #[test]
    fn enter_opens_an_archive_listed_on_a_thread() {
        let dir = tree("arcopen");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        let arc = dir.join("x.zip");
        let o = archive::PackOpts { format: "zip".into(), level: 1, password: String::new(), volumes: archive::Volumes::One };
        archive::pack(&[dir.join("sub")], &arc, &o, &ops::Progress::default()).unwrap();
        h.app.active = 0;
        h.app.panels[0].load(&dir, None).unwrap();
        h.app.panels[0].cursor = h.app.panels[0].entries.iter().position(|e| e.name == "x.zip").unwrap();
        h.named(NamedKey::Enter);
        for _ in 0..200 {
            h.step();
            if h.app.panels[0].path == arc {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(h.app.panels[0].path, arc, "Enter opens the zip");
        assert!(h.app.panels[0].entries.iter().any(|e| e.name == "sub" && e.is_dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The quick view opens for any file; only an extension's formats fill it.
    #[test]
    fn quick_view_and_thumbnails_come_from_extensions() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = tree("quickview");
        let png = dir.join("p.png");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/src/icon.png"), &png).unwrap();
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        let empty = |h: &guirust::testing::Harness<App>| h.texts().iter().any(|t| t == tr("nothing_to_show"));
        h.app.panels[0].load(&dir, Some("a.txt")).unwrap();
        h.step();
        assert!(!empty(&h));
        h.key(Key::Character("q".into()), Mods { ctrl: true, ..Default::default() });
        let wait = |h: &mut guirust::testing::Harness<App>, what: &str, f: &dyn Fn(&guirust::testing::Harness<App>) -> bool| {
            for _ in 0..500 {
                h.step();
                if f(h) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("{what}: {:?}", h.texts());
        };
        let says = |h: &guirust::testing::Harness<App>, s: &str| h.texts().iter().any(|t| t == s);
        wait(&mut h, "a text", &|h| says(h, "needle here") && !empty(h));
        // A click into the text takes the keys; the one that opened the view still closes it.
        let at = h.text_rects("needle here")[0].center();
        h.click(at);
        h.key(Key::Character("q".into()), Mods { ctrl: true, ..Default::default() });
        h.step();
        assert!(h.app.qv.is_none());
        h.app.panels[0].cursor = 0;
        h.named(NamedKey::ArrowDown);
        assert_eq!(h.app.panels[0].cursor, 1, "the panel has the keys again");
        h.app.panels[0].load(&dir, Some("a.txt")).unwrap();
        h.key(Key::Character("q".into()), Mods { ctrl: true, ..Default::default() });
        // Whatever it is called, the content decides.
        std::fs::write(dir.join("words.xyz"), "some words").unwrap();
        std::fs::write(dir.join("noise.xyz"), [0, 1, 2, 255, 0, 156, 7]).unwrap();
        h.app.panels[0].load(&dir, Some("words.xyz")).unwrap();
        wait(&mut h, "an unknown text", &|h| says(h, "some words") && !empty(h));
        h.app.panels[0].load(&dir, Some("noise.xyz")).unwrap();
        wait(&mut h, "no text", &empty);
        h.app.panels[0].load(&dir, Some("p.png")).unwrap();
        h.step();
        h.step();
        assert_eq!(empty(&h), !plugin::view_kind("P.PNG", None).is_some(), "a picture is shown when an extension can");
        assert_eq!(plugin::thumbnail(&png, 96).map(|t| (t.0.len(), t.1, t.2)), plugin::view_kind("p.png", None).is_some().then_some((96 * 96 * 4, 96, 96)));
        assert!(plugin::thumbnail(&dir.join("a.txt"), 96).is_none());
        h.key(Key::Character("q".into()), Mods { ctrl: true, ..Default::default() });
        h.step();
        assert!(!empty(&h) && h.app.qv.is_none(), "Ctrl+Q closes it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Quick view and F3 in an archive show the file under the cursor, extracted for as long as
    /// it is looked at.
    #[test]
    fn quick_view_inside_an_archive() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(plugin::picture("png") && !archive::pack_formats().is_empty(), "build the workspace first");
        let dir = tree("peek");
        let pics = dir.join("pics");
        std::fs::create_dir_all(&pics).unwrap();
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/src/icon.png"), pics.join("a.png")).unwrap();
        std::fs::copy(pics.join("a.png"), pics.join("b.png")).unwrap();
        std::fs::write(pics.join("c.txt"), b"text").unwrap();
        std::fs::write(pics.join("d.bin"), [0, 1, 2, 255, 0, 156, 7]).unwrap();
        for (ext, password) in [("zip", ""), ("zip", "secret"), ("7z", ""), ("tar.gz", "")] {
            let arc = dir.join(format!("x{password}.{ext}"));
            let o = archive::PackOpts { format: ext.into(), level: 1, password: password.into(), volumes: archive::Volumes::One };
            archive::pack(std::slice::from_ref(&pics), &arc, &o, &ops::Progress::default()).unwrap();
            let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
            h.app.settings.viewer_use_external = false;
            h.app.active = 0;
            h.app.panels[0].load(&arc.join("pics"), Some("a.png")).unwrap();
            h.step();
            assert!(h.app.panels[0].arc.is_some(), "{ext}");
            let empty = |h: &guirust::testing::Harness<App>| h.texts().iter().any(|t| t == tr("nothing_to_show"));
            // The picture's own size, told by the view under it.
            let shown = |h: &guirust::testing::Harness<App>| h.texts().iter().any(|t| t.contains('\u{d7}') && t.contains('%'));
            let wait = |h: &mut guirust::testing::Harness<App>, what: &str, f: &dyn Fn(&guirust::testing::Harness<App>) -> bool| {
                for _ in 0..500 {
                    h.step();
                    if f(h) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                panic!("{ext} {password}: {what}: {:?}", h.texts());
            };
            let file = |h: &guirust::testing::Harness<App>| h.app.peek.file().map(Path::to_path_buf);
            if !password.is_empty() {
                h.step();
                assert!(!matches!(h.app.modal, Modal::None), "the panel asks on the way in");
                h.named(NamedKey::Escape);
                h.step();
            }
            h.named(NamedKey::F3);
            if !password.is_empty() {
                wait(&mut h, "locked: nothing, and no question", &|h| empty(h));
                assert!(matches!(h.app.modal, Modal::None));
                h.app.panels[0].arc.as_mut().unwrap().password = Some(password.into());
            }
            wait(&mut h, "F3 shows it", &|h| shown(h) && !empty(h));
            assert!(h.app.jobs.is_empty(), "{ext}: no job, no program");
            let a = file(&h).unwrap();
            assert!(a.is_file() && a.ends_with("a.png"));
            let go = |h: &mut guirust::testing::Harness<App>, name: &str| {
                h.app.panels[0].cursor = h.app.panels[0].entries.iter().position(|e| e.name == name).unwrap();
                h.step();
            };
            go(&mut h, "b.png");
            assert!(!shown(&h), "the last picture is not the one under the cursor");
            wait(&mut h, "the next one", &|h| shown(h));
            let b = file(&h).unwrap();
            assert!(b != a && b.is_file());
            wait(&mut h, "the first file goes", &|_| !a.parent().unwrap().exists());
            go(&mut h, "c.txt");
            wait(&mut h, "a text", &|h| h.texts().iter().any(|t| t == "text") && !empty(h));
            go(&mut h, "d.bin");
            wait(&mut h, "nothing that can be shown", &|h| empty(h) && file(h).is_some());
            // Left before it came: nothing is extracted, or what was goes.
            go(&mut h, "a.png");
            let hasty = h.app.peek.file_to_be().unwrap();
            h.key(Key::Character("q".into()), Mods { ctrl: true, ..Default::default() });
            h.step();
            assert!(h.app.qv.is_none());
            h.app.peek.close();
            assert!(!hasty.parent().unwrap().exists() && !b.parent().unwrap().exists(), "{ext}: nothing stays");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl+Q on a folder shows what an extension tells of it, but not on `..`.
    #[test]
    fn quick_view_of_a_folder() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(plugin::folder_viewer(None).is_some(), "build the workspace first");
        let dir = tree("quickfolder");
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.panels[0].load(&dir, Some("sub")).unwrap();
        h.key(Key::Character("q".into()), Mods { ctrl: true, ..Default::default() });
        let empty = |h: &guirust::testing::Harness<App>| h.texts().iter().any(|t| t == tr("nothing_to_show"));
        let shows = |h: &guirust::testing::Harness<App>| h.texts().iter().any(|t| t == "100%");
        for _ in 0..200 {
            h.step();
            if shows(&h) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(shows(&h) && !empty(&h), "{:?}", h.texts());
        h.app.panels[0].cursor = 0;
        assert!(h.app.panels[0].current().unwrap().is_parent);
        h.step();
        assert!(empty(&h) && !shows(&h));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// F3 with an external image viewer set: it gets the images, not the 3D models.
    #[test]
    fn external_viewer_gets_images_only() {
        let dir = tree("f3_external");
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.settings.viewer_use_external = true;
        // Not there: the failed start is what tells that it was meant to run.
        h.app.settings.viewer_path = dir.join("no_such_viewer.exe").to_string_lossy().into_owned();
        for (name, external) in [("p.png", true), ("m.stl", false), ("m.GLB", false)] {
            assert!(plugin::view_kind(name, None).is_some(), "build the workspace first: {name}");
            std::fs::write(dir.join(name), b"x").unwrap();
            (h.app.message, h.app.qv) = (None, None);
            h.app.panels[0].load(&dir, Some(name)).unwrap();
            h.app.view_current();
            assert_eq!((h.app.message.is_some(), h.app.qv.is_none()), (external, external), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// F3 on texts: the quick view, or the program set for them. Of `.ts` the content tells
    /// whether it is a source file or a video.
    #[test]
    fn f3_shows_texts() {
        let dir = tree("f3_text");
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        let (text, video) = (dir.join("no_text.exe"), dir.join("no_video.exe"));
        h.app.settings.video_path = video.to_string_lossy().into_owned();
        std::fs::write(dir.join("code.ts"), "let a = 1;").unwrap();
        let mut packets = vec![0xffu8; 188 * 3];
        (0..3).for_each(|i| packets[i * 188] = 0x47);
        std::fs::write(dir.join("film.ts"), packets).unwrap();
        for program in [false, true] {
            h.app.settings.text_path = if program { text.to_string_lossy().into_owned() } else { String::new() };
            for (name, starts) in [("a.txt", program), ("code.ts", program), ("film.ts", true)] {
                (h.app.message, h.app.qv) = (None, None);
                h.app.panels[0].load(&dir, Some(name)).unwrap();
                h.app.view_current();
                assert_eq!((h.app.message.is_some(), h.app.qv.is_none()), (starts, starts), "{name}");
                let of = h.app.view_program(plugin::view_kind(name, Some(&dir.join(name))), "ts").map(|p| PathBuf::from(p.0));
                assert_eq!(of, if name == "film.ts" { Some(video.clone()) } else { program.then(|| text.clone()) }, "{name}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a view asks for: a file shown as F3 does, and a list of files in the panel.
    #[test]
    fn a_view_shows_a_file_and_lists_files() {
        let dir = tree("view_asks");
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.active = 0;
        h.app.settings.viewer_use_external = false;
        let png = dir.join("sub/p.png");
        std::fs::write(&png, b"x").unwrap();
        h.app.panels[0].load(&dir, None).unwrap();
        h.app.apply_outcome(plugin::Outcome::View(png.clone()));
        assert_eq!(h.app.panels[0].path, dir.join("sub"));
        assert_eq!(h.app.panels[0].current().unwrap().path, png);
        assert_eq!(h.app.qv.as_ref().map(|q| q.0), Some(1), "in the other panel");
        h.app.qv = None;
        let files = vec![dir.join("a.txt"), png];
        h.app.apply_outcome(plugin::Outcome::List(files.clone()));
        let listed: Vec<PathBuf> = h.app.panels[0].entries.iter().filter(|e| !e.is_parent).map(|e| e.path.clone()).collect();
        assert!(listed.len() == 2 && files.iter().all(|f| listed.contains(f)), "{listed:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a view asks for, and its closing, bring the frame that shows it: no other input follows.
    #[test]
    fn a_view_that_asks_is_answered_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        /// 1: asks or closes in the next frame; 2: did; 3: a frame came after that.
        struct Asks(Arc<AtomicUsize>, bool, Option<plugin::Outcome>);
        impl plugin::Pane for Asks {
            fn title(&self) -> String {
                "asks".into()
            }
            fn ui(&mut self, _: &mut Ui) {
                let n = self.0.load(Relaxed);
                self.0.store(if n == 0 { 0 } else { 3.min(n + 1) }, Relaxed);
                if n == 1 && self.1 {
                    self.2 = Some(plugin::Outcome::Message("asked".into()));
                }
            }
            fn closed(&self) -> bool {
                !self.1 && self.0.load(Relaxed) > 1
            }
            fn take_outcome(&mut self) -> Option<plugin::Outcome> {
                self.2.take()
            }
        }
        for asks in [true, false] {
            let n = Arc::new(AtomicUsize::new(0));
            let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
            h.step();
            h.app.ext_windows.push(("ext:t".into(), Box::new(Asks(n.clone(), asks, None))));
            h.viewport_focus("ext:t", (400.0, 300.0), true);
            n.store(1, Relaxed);
            h.viewport_focus("ext:t", (400.0, 300.0), true);
            assert_eq!(n.load(Relaxed), 3, "no frame was asked for: {asks}");
            assert_eq!(h.app.message.as_deref(), asks.then_some("asked"));
            assert_eq!(h.app.ext_windows.is_empty(), !asks);

            let n = Arc::new(AtomicUsize::new(0));
            let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
            h.step();
            h.app.side.push(plugin::Tab::Pane(Box::new(Asks(n.clone(), asks, None))));
            h.step();
            n.store(1, Relaxed);
            h.step();
            assert_eq!(h.app.message.as_deref(), asks.then_some("asked"));
            assert_eq!(h.app.side.is_empty(), !asks);
        }
    }

    #[test]
    fn tabs_open_and_close_by_clicks() {
        let dir = tree("tabs");
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.app.panels[0].load(&dir, None).unwrap();
        h.step();
        let plus = |h: &guirust::testing::Harness<App>| *h.app.panels[0].tab_rects.last().unwrap();
        assert_eq!(h.app.panels[0].tabs.list().len(), 1);
        h.click(plus(&h).center());
        h.step();
        assert!(h.app.panels[0].tabs.list().len() == 2 && h.app.panels[0].tabs.list().iter().all(|t| t.path == dir), "+ opens a tab of the folder");
        assert_eq!(h.app.panels[0].tabs.at(), 1);
        h.click(plus(&h).center());
        h.step();
        assert_eq!(h.app.panels[0].tabs.list().len(), 3);
        // The cross sits at the right end of a tab.
        let first = h.app.panels[0].tab_rects[0];
        h.click(guirust::geom::pos(first.right() - 12.0, first.center().y));
        h.step();
        assert_eq!(h.app.panels[0].tabs.list().len(), 2, "the cross closes the tab");
        h.click(h.app.panels[0].tab_rects[0].center());
        h.step();
        assert_eq!(h.app.panels[0].tabs.at(), 0, "a click selects the tab");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_by_keys() {
        let dir = tree("findui");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.active = 0;
        h.app.panels[0].load(&dir, None).unwrap();
        h.key(Key::Named(NamedKey::F7), Mods { alt: true, ..Default::default() });
        h.step();
        h.step();
        assert!(h.app.find.is_some(), "Alt+F7 opens the search");
        // The mask field has the focus: type over it, Enter starts.
        h.key(Key::Character("a".into()), Mods { ctrl: true, ..Default::default() });
        h.type_text("*.txt");
        h.named(NamedKey::Enter);
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            h.step();
            if h.app.find.as_ref().is_some_and(|f| f.found().len() == 2) {
                break;
            }
        }
        let mut got = h.app.find.as_ref().unwrap().found();
        got.sort();
        assert_eq!(got, [dir.join("a.txt"), dir.join("sub").join("c.txt")], "Enter in the mask starts the search");
        h.named(NamedKey::Escape);
        h.step();
        assert!(h.app.find.is_none(), "Esc closes when nothing runs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Files that leave the window go to the system's drag, only to be copied; what other
    /// programs cannot read stays.
    #[test]
    fn files_are_dragged_out_of_the_window() {
        let dir = tree("dragout");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.panels[0].load(&dir, Some("a.txt")).unwrap();
        h.step();
        h.step();
        h.app.drag = Some((0, vec!["remote:srv/a.txt".into()]));
        h.drag(pos(5.0, 5.0), pos(-50.0, 300.0));
        assert!(h.drags.is_empty());
        let i = h.app.panels[0].entries.iter().position(|e| e.name == "a.txt").unwrap();
        let from = h.app.panels[0].row_pos(i);
        h.drag(from, pos(-50.0, 300.0));
        assert_eq!(h.drags, [(vec![dir.join("a.txt")], false)]);
        assert!(h.app.drag.is_none() && matches!(h.app.modal, Modal::None));
        // The end of the drag rereads the folder.
        std::fs::write(dir.join("new.txt"), b"").unwrap();
        h.dragged(guirust::Dragged::Copied);
        assert!(h.app.panels[0].entries.iter().any(|e| e.name == "new.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drag_from_panel_onto_the_bar_adds_a_button() {
        let _bar = BAR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tree("barui");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        let keep = h.app.tbar.clone();
        h.app.active = 0;
        h.app.panels[0].load(&dir, Some("a.txt")).unwrap();
        h.step();
        h.step();
        let i = h.app.panels[0].entries.iter().position(|e| e.name == "a.txt").unwrap();
        let from = h.app.panels[0].row_pos(i);
        // Past the last button: an empty part of the bar.
        let bar = h.app.tbar_rect;
        let to = pos(bar.right() - 20.0, bar.center().y);
        let n = h.app.tbar.len();
        h.drag(from, to);
        h.step();
        assert_eq!(h.app.tbar.len(), n + 1, "dropping a file on the bar adds a button");
        assert_eq!(h.app.tbar.last().map(|b| PathBuf::from(&b.path)), Some(dir.join("a.txt")));
        // The context menu's "Add to button bar" does the same.
        h.app.bar_add(false, &[dir.join("sub")]);
        assert_eq!(h.app.tbar.last().map(|b| PathBuf::from(&b.path)), Some(dir.join("sub")));
        h.app.tbar = keep;
        toolbar::save(false, &h.app.tbar);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Files let go where they already are stay alone, also when the drag left the
    /// window and came back; onto a folder or the other panel they are copied.
    #[test]
    fn a_drop_at_home_copies_nothing() {
        let dir = tree("drophome");
        let other = tree("dropother");
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.app.active = 0;
        let row = |h: &guirust::testing::Harness<App>, side: usize, name: &str| {
            let p = &h.app.panels[side];
            p.row_pos(p.entries.iter().position(|e| e.name == name).unwrap())
        };
        let asked = |h: &mut guirust::testing::Harness<App>| {
            let r = match &h.app.modal {
                Modal::Transfer { sources, dest, .. } => Some((sources.clone(), PathBuf::from(dest))),
                _ => None,
            };
            h.app.modal = Modal::None;
            h.app.close_windows();
            h.step();
            r
        };
        let file = dir.join("a.txt");
        for right in [&dir, &other] {
            h.app.panels[0].load(&dir, Some("a.txt")).unwrap();
            h.app.panels[1].load(right, None).unwrap();
            h.step();
            h.step();
            let (from, sub, there) = (row(&h, 0, "a.txt"), row(&h, 0, "sub"), row(&h, 1, "a.txt"));
            let empty = pos(from.x, from.y + 10.0 * theme::l().row_height);
            h.drag(from, empty);
            assert_eq!(asked(&mut h), None);
            h.app.dropped(Some(empty), vec![file.clone()]);
            assert_eq!(asked(&mut h), None, "it came back from outside");
            // The OS may spell the path in another case.
            h.app.dropped(Some(empty), vec![PathBuf::from(file.to_string_lossy().to_uppercase())]);
            assert_eq!(asked(&mut h), None);
            h.app.dropped(Some(sub), vec![dir.join("sub")]);
            assert_eq!(asked(&mut h), None, "a folder onto itself");
            h.drag(from, sub);
            assert_eq!(asked(&mut h), Some((vec![file.clone()], dir.join("sub"))));
            let copied = (right == &other).then(|| (vec![file.clone()], other.clone()));
            h.drag(from, there);
            assert_eq!(asked(&mut h), copied);
            h.app.dropped(Some(there), vec![file.clone()]);
            assert_eq!(asked(&mut h), copied);
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn bar_right_click_opens_a_menu_at_the_pointer() {
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(App::new(), (1280.0, 820.0));
        h.step();
        h.step();
        let (i, r) = h.app.tbar_hits[0];
        assert!(!h.app.tbar[i].separator);
        let at = r.center();
        h.right_click(at);
        h.step();
        assert!(h.app.pop.is_some() && matches!(h.app.modal, Modal::None), "a pop-up menu, not a dialog");
        // Its first entry, right under the pointer: Properties.
        h.click(pos(at.x + 30.0, at.y + 14.0));
        h.step();
        assert!(matches!(h.app.modal, Modal::BarButton { at: j, new: false, .. } if j == i), "Properties of the clicked button");
        assert!(h.app.pop.is_none(), "the menu closes after a pick");
        h.app.modal = Modal::None;
        // Esc closes it without a pick.
        h.right_click(at);
        h.step();
        h.named(NamedKey::Escape);
        h.step();
        assert!(h.app.pop.is_none() && matches!(h.app.modal, Modal::None));
    }
}

#[cfg(test)]
mod key_category_tests {
    use super::*;

    #[test]
    fn no_default_key_is_taken_twice() {
        let mut taken: Vec<(String, keys::Combo)> = ACTIONS.iter().flat_map(|a| keys::parse_list(a.3).into_iter().map(|k| (a.0.to_string(), k))).collect();
        taken.extend(plugin::all().iter().flat_map(|p| p.commands().into_iter().map(|c| (format!("{}.{}", p.id(), c.id), c.keys))).flat_map(|(id, k)| keys::parse_list(k).into_iter().map(move |k| (id.clone(), k))));
        for (i, (id, key)) in taken.iter().enumerate() {
            let other = taken[..i].iter().find(|t| t.1 == *key);
            assert!(other.is_none(), "{} is the key of {id} and {}", key.label(), other.unwrap().0);
        }
    }

    #[test]
    fn every_action_in_one_category() {
        for (id, ..) in ACTIONS {
            let n = KEY_CATEGORIES.iter().filter(|(_, ids)| ids.contains(&id)).count();
            assert_eq!(n, 1, "{id} is in {n} categories");
        }
        for (cat, ids) in KEY_CATEGORIES {
            for id in ids {
                assert!(ACTIONS.iter().any(|a| a.0 == *id), "{cat}: unknown id {id}");
            }
        }
    }
}

