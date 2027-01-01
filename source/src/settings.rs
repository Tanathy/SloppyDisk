//! User preferences in `data/config/sloppydisk.ini` (`key=value`).

use crate::filecolor::FileColor;
use crate::views::Saved;

pub struct Settings {
    pub lang: String,
    pub style: String,
    pub show_hidden: bool,
    pub dirs_first: bool,
    pub confirm_delete: bool,
    /// Extension ids switched off in Preferences.
    pub ext_disabled: Vec<String>,
    /// F3 on an image: external program (true) or the built-in quick view.
    pub viewer_use_external: bool,
    pub viewer_path: String,
    /// Argument template: %F file, %N name, %P dir, %T other panel, %S selection.
    pub viewer_args: String,
    /// F4 editor; empty path = Notepad.
    pub editor_path: String,
    pub editor_args: String,
    /// F4 runs the editor in the built-in terminal (Vim, Neovim, nano).
    pub editor_term: bool,
    /// F4 embeds the editor's window in the third column (Windows, classic programs).
    pub editor_embed: bool,
    /// F3 on a video / on other files; empty path = OS default application.
    pub video_path: String,
    pub video_args: String,
    pub text_path: String,
    pub text_args: String,
    /// Shortcut overrides: (action id, "Ctrl+X; F2"). Missing ids use the defaults.
    pub keys: Vec<(String, String)>,
    /// Column boundaries as fractions of the width: two panels, and with the terminal column.
    pub split2: [f32; 1],
    pub split3: [f32; 2],
    /// The second button bar, down the left side.
    pub side_bar: bool,
    /// The panels above each other, and the boundary between them.
    pub stacked: bool,
    pub split_rows: [f32; 1],
    /// Names in a colour by their masks; the list is None until it is edited.
    pub file_colors_on: bool,
    pub file_colors: Option<Vec<FileColor>>,
    /// Ctrl+Shift+F8: the trees beside the panels, none, a common one or two.
    pub trees: u8,
    /// List column widths (Ext, Size, Date, Attr); 0 = the style's default.
    pub col_w: [f32; 4],
    /// Which of Ext, Size, Date and Attr the panels show.
    pub cols: [bool; 4],
    /// Metadata columns of the left and right panel.
    pub fields: [Vec<String>; 2],
    /// Saved column sets: (name, fields).
    pub views: Vec<Saved>,
    /// Terminal font: a file path, or a font file name looked up in the system font folders. Empty: bundled.
    pub term_font: String,
    /// UI font (Proportional family): same lookup as `term_font`. Empty: bundled.
    pub ui_font: String,
    /// Copy engine tuning (speed limit, verification, buffer); keys owned by copy.rs.
    pub copy: crate::copy::Tuning,
    pub term_font_size: f32,
    /// The left button selects (rubber band), right opens the menu.
    pub left_button: bool,
    /// Space steps to the next row after marking (default).
    pub space_moves: bool,
    /// Button bar icon size: 16, 24 or 32 px.
    pub toolbar_icon: u32,
    /// Button bar: 1 = one row that scrolls, 2 = wraps to at most two rows.
    pub toolbar_rows: u32,
    /// Button bar: text under the icons.
    pub toolbar_labels: bool,
    /// F8/Delete to the recycle bin; Shift+F8/Shift+Delete then deletes directly (and vice versa).
    pub delete_to_trash: bool,
    /// Days between two automatic update checks (update::PERIODS); 0: never.
    pub update_days: u32,
    /// Command line history (newest first), Directory hotlist (Ctrl+D), Num+ masks (newest first).
    pub cmd_history: Vec<String>,
    pub hotlist: Vec<crate::hotlist::Hot>,
    pub mask_history: Vec<String>,
    /// F5/F6 target folders (newest first).
    pub dest_history: Vec<String>,
    /// Left and right panel folders at the last exit.
    pub paths: Vec<String>,
    /// Tabs (`tabs::Tabs::lines`) and visited folders of each panel, oldest first.
    pub tabs: [Vec<String>; 2],
    pub dir_history: [Vec<String>; 2],
    /// Last folder per drive, newest first.
    pub drive_paths: Vec<String>,
}

fn path() -> std::path::PathBuf {
    let path = crate::util::config_file("sloppydisk.ini");
    // The app was SillyCommander before 0.89b.
    let old = path.with_file_name("sillycommander.ini");
    if !path.exists() && old.is_file() {
        let _ = std::fs::rename(&old, &path);
    }
    path
}

fn default_viewer() -> String {
    if cfg!(windows) { r"C:\Program Files\IrfanView\i_view64.exe".into() } else { String::new() }
}

fn default_editor() -> String {
    if cfg!(windows) { "notepad.exe".into() } else { String::new() }
}

impl Settings {
    pub fn load() -> Self {
        Self::parse(&std::fs::read_to_string(path()).unwrap_or_default())
    }

    fn parse(text: &str) -> Self {
        let mut s = Settings {
            lang: String::new(),
            style: "dark".into(),
            show_hidden: false,
            dirs_first: true,
            confirm_delete: true,
            ext_disabled: Vec::new(),
            viewer_use_external: true,
            viewer_path: default_viewer(),
            viewer_args: "\"%F\"".into(),
            editor_path: default_editor(),
            editor_args: "\"%F\"".into(),
            editor_term: false,
            editor_embed: false,
            video_path: String::new(),
            video_args: "\"%F\"".into(),
            text_path: String::new(),
            text_args: "\"%F\"".into(),
            keys: Vec::new(),
            split2: [0.5],
            split3: [1.0 / 3.0, 2.0 / 3.0],
            side_bar: false,
            stacked: false,
            split_rows: [0.5],
            trees: 0,
            file_colors_on: false,
            file_colors: None,
            col_w: [0.0; 4],
            cols: [true; 4],
            fields: Default::default(),
            views: Vec::new(),
            term_font: String::new(),
            ui_font: String::new(),
            copy: Default::default(),
            term_font_size: 14.0,
            left_button: false,
            space_moves: true,
            toolbar_icon: 32,
            toolbar_rows: 1,
            toolbar_labels: true,
            delete_to_trash: true,
            update_days: 7,
            cmd_history: Vec::new(),
            hotlist: Vec::new(),
            mask_history: Vec::new(),
            dest_history: Vec::new(),
            paths: Vec::new(),
            tabs: Default::default(),
            dir_history: Default::default(),
            drive_paths: Vec::new(),
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let b = v == "1" || v == "true";
            match k {
                "lang" => s.lang = v.into(),
                "style" => s.style = v.into(),
                "show_hidden" => s.show_hidden = b,
                "dirs_first" => s.dirs_first = b,
                "confirm_delete" => s.confirm_delete = b,
                "ext_disabled" => s.ext_disabled = v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
                "viewer_use_external" => s.viewer_use_external = b,
                "viewer_path" => s.viewer_path = v.into(),
                "viewer_args" => s.viewer_args = v.into(),
                "editor_path" => s.editor_path = v.into(),
                "editor_args" => s.editor_args = v.into(),
                "editor_term" => s.editor_term = b,
                "editor_embed" => s.editor_embed = b,
                "video_path" => s.video_path = v.into(),
                "video_args" => s.video_args = v.into(),
                "text_path" => s.text_path = v.into(),
                "text_args" => s.text_args = v.into(),
                "split2" => read_fracs(v, &mut s.split2),
                "split3" => read_fracs(v, &mut s.split3),
                "side_bar" => s.side_bar = b,
                "stacked" => s.stacked = b,
                "file_colors" => s.file_colors_on = b,
                "file_colors_own" if b => drop(s.file_colors.get_or_insert_default()),
                "color" => s.file_colors.get_or_insert_default().extend(FileColor::parse(v)),
                "split_rows" => read_fracs(v, &mut s.split_rows),
                "trees" => s.trees = v.parse().unwrap_or(0).min(2),
                "col_w" => {
                    let w: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if w.len() == 4 && w.iter().all(|x| (0.0..=600.0).contains(x)) {
                        s.col_w.copy_from_slice(&w);
                    }
                }
                "cols" => s.cols = std::array::from_fn(|i| v.as_bytes().get(i) != Some(&b'0')),
                "fields0" | "fields1" => s.fields[usize::from(k == "fields1")] = split_bar(v),
                "view" | "layout" => s.views.extend(Saved::parse(k, v)),
                "term_font" => s.term_font = v.into(),
                "ui_font" => s.ui_font = v.into(),
                "left_button" => s.left_button = b,
                "space_moves" => s.space_moves = b,
                "toolbar_rows" => s.toolbar_rows = if v == "2" { 2 } else { 1 },
                "toolbar_labels" => s.toolbar_labels = b,
                "toolbar_icon" => s.toolbar_icon = v.parse().ok().filter(|n| [16, 24, 32].contains(n)).unwrap_or(32),
                "delete_to_trash" => s.delete_to_trash = b,
                "update_days" => s.update_days = v.parse().ok().filter(|n| crate::update::PERIODS.iter().any(|p| p.0 == *n)).unwrap_or(7),
                // Lists: one line per item, in order.
                "cmd" => s.cmd_history.push(v.into()),
                "hot" => s.hotlist.push(crate::hotlist::Hot::parse(v)),
                "mask" => s.mask_history.push(v.into()),
                "dst" => s.dest_history.push(v.into()),
                "path" => s.paths.push(v.into()),
                "tab0" | "tab1" => s.tabs[usize::from(k == "tab1")].push(v.into()),
                "dir0" | "dir1" => s.dir_history[usize::from(k == "dir1")].push(v.into()),
                "drv" => s.drive_paths.push(v.into()),
                "term_font_size" => s.term_font_size = v.parse::<f32>().unwrap_or(14.0).clamp(8.0, 32.0),
                _ if s.copy.load_kv(k, v) => {}
                _ => {
                    if let Some(id) = k.strip_prefix("key.") {
                        s.keys.push((id.into(), v.into()));
                    }
                }
            }
        }
        if s.lang.is_empty() {
            s.lang = crate::i18n::system_lang();
        }
        s
    }

    pub fn key(&self, id: &str) -> Option<&str> {
        self.keys.iter().find(|(k, _)| k == id).map(|(_, v)| v.as_str())
    }

    pub fn save(&self) {
        // Tests run side by side on one file: what one sets must not reach the others.
        if !cfg!(test) {
            let _ = std::fs::write(path(), self.text());
        }
    }

    fn text(&self) -> String {
        let mut text = format!(
            "lang={}\nstyle={}\nshow_hidden={}\ndirs_first={}\nconfirm_delete={}\next_disabled={}\n\
             viewer_use_external={}\nviewer_path={}\nviewer_args={}\neditor_path={}\neditor_args={}\n",
            self.lang,
            self.style,
            self.show_hidden,
            self.dirs_first,
            self.confirm_delete,
            self.ext_disabled.join(","),
            self.viewer_use_external,
            self.viewer_path,
            self.viewer_args,
            self.editor_path,
            self.editor_args,
        );
        let fracs = |v: &[f32]| v.iter().map(|f| format!("{f:.4}")).collect::<Vec<_>>().join(",");
        text.push_str(&format!("split2={}\nsplit3={}\n", fracs(&self.split2), fracs(&self.split3)));
        text.push_str(&format!("side_bar={}\nstacked={}\nsplit_rows={}\ntrees={}\n", self.side_bar, self.stacked, fracs(&self.split_rows), self.trees));
        text.push_str(&format!("col_w={}\n", self.col_w.map(|w| w.to_string()).join(",")));
        text.push_str(&format!("cols={}\n", self.cols.map(|c| if c { "1" } else { "0" }).concat()));
        text.push_str(&format!("term_font={}\nterm_font_size={}\nui_font={}\n", self.term_font, self.term_font_size, self.ui_font));
        text.push_str(&self.copy.ini());
        text.push_str(&format!("editor_term={}\neditor_embed={}\n", self.editor_term, self.editor_embed));
        text.push_str(&format!("video_path={}\nvideo_args={}\ntext_path={}\ntext_args={}\n", self.video_path, self.video_args, self.text_path, self.text_args));
        text.push_str(&format!("left_button={}\nspace_moves={}\ntoolbar_icon={}\ntoolbar_rows={}\ntoolbar_labels={}\ndelete_to_trash={}\nupdate_days={}\n", self.left_button, self.space_moves, self.toolbar_icon, self.toolbar_rows, self.toolbar_labels, self.delete_to_trash, self.update_days));
        for (k, list) in [("cmd", &self.cmd_history), ("hot", &self.hotlist.iter().map(|h| h.line()).collect()), ("mask", &self.mask_history), ("dst", &self.dest_history), ("path", &self.paths), ("drv", &self.drive_paths), ("tab0", &self.tabs[0]), ("tab1", &self.tabs[1]), ("dir0", &self.dir_history[0]), ("dir1", &self.dir_history[1])] {
            for v in list {
                text.push_str(&format!("{k}={v}\n"));
            }
        }
        text.push_str(&format!("fields0={}\nfields1={}\n", self.fields[0].join("|"), self.fields[1].join("|")));
        text.push_str(&format!("file_colors={}\nfile_colors_own={}\n", self.file_colors_on, self.file_colors.is_some()));
        for c in self.file_colors.iter().flatten().filter(|c| !c.masks.trim().is_empty()) {
            text.push_str(&format!("color={}\n", c.line()));
        }
        for v in &self.views {
            text.push_str(&format!("{}\n", v.line()));
        }
        for (id, v) in &self.keys {
            text.push_str(&format!("key.{id}={v}\n"));
        }
        text
    }
}

fn split_bar(v: &str) -> Vec<String> {
    v.split('|').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect()
}

/// "0.3,0.7" into `out`, only if every value is valid and increasing.
fn read_fracs(v: &str, out: &mut [f32]) {
    let vals: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    let ok = vals.len() == out.len() && vals.iter().all(|f| (0.05..=0.95).contains(f)) && vals.windows(2).all(|w| w[0] < w[1]);
    if ok {
        out.copy_from_slice(&vals);
    }
}
/// Puts `v` first in a most-recent-first list, without duplicates, at most `max` long.
pub fn remember(list: &mut Vec<String>, v: &str, max: usize) {
    let v = v.trim();
    if v.is_empty() {
        return;
    }
    list.retain(|x| x != v);
    list.insert(0, v.to_string());
    list.truncate(max);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_read_back() {
        let mut s = Settings::parse("");
        assert_eq!((s.file_colors_on, &s.file_colors), (false, &None));
        let one = FileColor { name: "N".into(), masks: "*.a|b x/".into(), color: guirust::geom::Color::rgb(9, 8, 7) };
        for (on, list) in [(true, None), (true, Some(vec![])), (false, Some(vec![one]))] {
            (s.file_colors_on, s.file_colors) = (on, list.clone());
            let back = Settings::parse(&s.text());
            assert_eq!((back.file_colors_on, back.file_colors), (on, list));
        }
    }
}
