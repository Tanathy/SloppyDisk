//! Styles: `data/styles/<name>/style.ini` (colors + layout) and `styles/<name>/icons/`.
//! `styles/.default/` is the base: its style.ini is read first, then the selected
//! style overrides what it sets. Icons fall back the same way (see icons.rs).
//! style.ini format: UTF-8, `key = value`; colors `#rrggbb[aa]`, `base = dark|light`,
//! layout values in pixels.

use crate::util::data_dir;
use guirust::geom::{vec2, Color};
use std::sync::RwLock;

pub const BASE_STYLE: &str = ".default";

// Shared with native extensions (they get them through `sc_api::host()`).
pub use sc_api::{Layout, Palette};

const DARK: Palette = Palette {
    dark: true,
    bg: Color::rgb(15, 17, 21),
    panel: Color::rgb(23, 26, 32),
    panel_active: Color::rgb(27, 31, 39),
    row_alt: Color::rgba(255, 255, 255, 4),
    hover: Color::rgba(255, 255, 255, 10),
    accent: Color::rgb(70, 128, 245),
    cursor_text: Color::WHITE,
    cursor_inactive: Color::rgb(44, 50, 63),
    text: Color::rgb(218, 222, 230),
    text_dim: Color::rgb(128, 136, 150),
    dir: Color::rgb(240, 196, 110),
    marked: Color::rgb(255, 120, 90),
    error: Color::rgb(218, 222, 230),
    warn: Color::rgb(230, 190, 80),
    block: Color::rgb(65, 105, 156),
    block_done: Color::rgb(121, 168, 224),
    button: Color::rgb(32, 36, 45),
};

const LAYOUT: Layout = Layout {
    font_size: 12.0,
    row_height: 20.0,
    icon_size: 16.0,
    padding: 1.0,
    gap: 1.0,
    radius: 2.0,
    col_ext: 56.0,
    col_size: 84.0,
    col_date: 118.0,
    col_attr: 44.0,
    button_height: 24.0,
    toolbar_height: 44.0,
    dir_brackets: true,
    size_bytes: true,
    crumb_arrow: 0.0,
    // Negative: unset, derived from `radius` after loading.
    radius_button: -1.0,
    radius_tab: -1.0,
    radius_cursor: -1.0,
    cursor_border: 0.0,
    bar_pad: 4.0,
    chip_pad_x: 8.0,
    chip_gap: 3.0,
    icon_gap: 6.0,
    cell_pad_x: 6.0,
    toolbar_pad_x: 7.0,
    toolbar_pad_y: 5.0,
    toolbar_gap: 2.0,
    toolbar_min_w: 52.0,
    cmdline_gap: 1.0,
    fkey_gap: 1.0,
    bottom_margin: 1.0,
    scrollbar_size: 10.0,
    scrollbar_zone: 24.0,
    popup_center: true,
};

static PAL: RwLock<Palette> = RwLock::new(DARK);
static LAY: RwLock<Layout> = RwLock::new(LAYOUT);
static DATE_FMT: RwLock<String> = RwLock::new(String::new());

/// strftime pattern for the Date column (style key `date_format`).
pub fn date_format() -> String {
    let f = DATE_FMT.read().map(|g| g.clone()).unwrap_or_default();
    if f.is_empty() { "%Y-%m-%d %H:%M".into() } else { f }
}

/// Current palette (Copy, cheap). Read once per draw function, not per row.
pub fn p() -> Palette {
    PAL.read().map(|g| *g).unwrap_or(DARK)
}

/// `top` (straight alpha) composited over opaque `base`: rows are painted opaque.
pub fn over(base: Color, top: Color) -> Color {
    let a = top.a as u32;
    let ch = |b: u8, t: u8| ((t as u32 * a + b as u32 * (255 - a)) / 255) as u8;
    Color::rgb(ch(base.r, top.r), ch(base.g, top.g), ch(base.b, top.b))
}

/// Current layout metrics.
pub fn l() -> Layout {
    LAY.read().map(|g| *g).unwrap_or(LAYOUT)
}

fn parse_color(s: &str) -> Option<Color> {
    let h = s.trim().strip_prefix('#')?;
    let b = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some(Color::rgb(b(0)?, b(2)?, b(4)?)),
        8 => Some(Color::rgba(b(0)?, b(2)?, b(4)?, b(6)?)),
        _ => None,
    }
}

/// Selectable style names: folders in styles/, except dot-folders like .default.
pub fn available() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(data_dir("styles"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    v.sort();
    v
}

fn read_into(name: &str, pal: &mut Palette, lay: &mut Layout, date: &mut String) {
    let Ok(text) = std::fs::read_to_string(data_dir("styles").join(name).join("style.ini")) else { return };
    parse_into(&text, pal, lay, date);
}

/// Applies a style.ini; returns the keys it did not take (unknown, or a bad value).
fn parse_into(text: &str, pal: &mut Palette, lay: &mut Layout, date: &mut String) -> Vec<String> {
    let mut skipped = Vec::new();
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        // A comment may follow the value: `row_height = 24   # list row height`.
        // (Searched after trimming: a color value itself starts with '#'.)
        let v = v.trim();
        let v = v.find(" #").map_or(v, |i| &v[..i]);
        let (k, v) = (k.trim(), v.trim());
        match k {
            "base" => {
                pal.dark = v != "light";
                continue;
            }
            "dir_brackets" => {
                lay.dir_brackets = v == "1" || v == "true";
                continue;
            }
            "popup_center" => {
                lay.popup_center = v == "1" || v == "true";
                continue;
            }
            "size_bytes" => {
                lay.size_bytes = v == "1" || v == "true";
                continue;
            }
            "date_format" => {
                *date = v.to_string();
                continue;
            }
            _ => {}
        }
        if let Ok(n) = v.parse::<f32>() {
            let n = n.clamp(0.0, 1000.0);
            match k {
                "font_size" => lay.font_size = n.max(6.0),
                "row_height" => lay.row_height = n.max(8.0),
                "icon_size" => lay.icon_size = n,
                "padding" => lay.padding = n,
                "gap" => lay.gap = n,
                "radius" => lay.radius = n,
                "col_ext" => lay.col_ext = n,
                "col_size" => lay.col_size = n,
                "col_date" => lay.col_date = n,
                "col_attr" => lay.col_attr = n,
                "button_height" => lay.button_height = n,
                "crumb_arrow" => lay.crumb_arrow = n,
                "radius_button" => lay.radius_button = n,
                "radius_tab" => lay.radius_tab = n,
                "radius_cursor" => lay.radius_cursor = n,
                "cursor_border" => lay.cursor_border = n,
                "bar_pad" => lay.bar_pad = n,
                "chip_pad_x" => lay.chip_pad_x = n,
                "chip_gap" => lay.chip_gap = n,
                "icon_gap" => lay.icon_gap = n,
                "cell_pad_x" => lay.cell_pad_x = n,
                "toolbar_pad_x" => lay.toolbar_pad_x = n,
                "toolbar_pad_y" => lay.toolbar_pad_y = n,
                "toolbar_gap" => lay.toolbar_gap = n,
                "toolbar_min_w" => lay.toolbar_min_w = n,
                "cmdline_gap" => lay.cmdline_gap = n,
                "fkey_gap" => lay.fkey_gap = n,
                "bottom_margin" => lay.bottom_margin = n,
                "scrollbar_size" => lay.scrollbar_size = n.max(2.0),
                "scrollbar_zone" => lay.scrollbar_zone = n.max(2.0),
                _ => skipped.push(k.to_string()),
            }
            continue;
        }
        let Some(c) = parse_color(v) else {
            skipped.push(k.to_string());
            continue;
        };
        match k {
            "bg" => pal.bg = c,
            "panel" => pal.panel = c,
            "panel_active" => pal.panel_active = c,
            "row_alt" => pal.row_alt = c,
            "hover" => pal.hover = c,
            "accent" => pal.accent = c,
            "cursor_text" => pal.cursor_text = c,
            "cursor_inactive" => pal.cursor_inactive = c,
            "text" => pal.text = c,
            "text_dim" => pal.text_dim = c,
            "dir" => pal.dir = c,
            "marked" => pal.marked = c,
            "warn" => pal.warn = c,
            "block" => pal.block = c,
            "block_done" => pal.block_done = c,
            "button" => pal.button = c,
            _ => skipped.push(k.to_string()),
        }
    }
    skipped
}

pub fn load(name: &str) {
    let (mut pal, mut lay, mut date) = (DARK, LAYOUT, String::new());
    read_into(BASE_STYLE, &mut pal, &mut lay, &mut date);
    if name != BASE_STYLE {
        read_into(name, &mut pal, &mut lay, &mut date);
    }
    // Unset element radii keep the old look: a little rounder than `radius`.
    for r in [&mut lay.radius_button, &mut lay.radius_tab, &mut lay.radius_cursor] {
        if *r < 0.0 {
            *r = lay.radius + 2.0;
        }
    }
    // Only marked files are red: errors, in extensions too, look like other text.
    pal.error = pal.text;
    if let Ok(mut g) = DATE_FMT.write() {
        *g = date;
    }
    if let Ok(mut g) = PAL.write() {
        *g = pal;
    }
    if let Ok(mut g) = LAY.write() {
        *g = lay;
    }
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::rgb(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b))
}

/// Pushes the current palette and layout into the toolkit's style tokens, so its
/// widgets (dialogs, menus, preferences) follow the selected style.
pub fn apply(st: &mut guirust::ui::Style) {
    let (c, lay) = (p(), l());
    st.bg = c.bg;
    // A floating window or popup is a raised surface.
    st.panel = c.button;
    // Page, card, the controls on a card, those under the pointer.
    st.surface = [c.bg, c.button, mix(c.button, c.text, 0.055), mix(c.button, c.text, 0.11)];
    st.titlebar = c.panel;
    // Fields and dropdowns: a fill barely lighter than the surface, no border.
    st.input = c.text.with_alpha(14);
    st.hover = c.cursor_inactive;
    st.active_bg = c.cursor_inactive;
    // A hairline must stand off both the surface and the fields on it.
    st.border = mix(c.button, c.text, 0.16);
    st.text = c.text;
    st.text_dim = c.text_dim;
    // Table headers and rows as in the file list.
    st.text_faint = c.text_dim;
    st.table_title_plain = true;
    st.table_row_height = lay.row_height;
    st.text_bright = c.text;
    st.accent = c.accent;
    st.accent_text = Some(c.accent_text());
    st.accent_hover = c.accent;
    st.accent_fg = c.cursor_text;
    st.check_mark = Some(c.text);
    st.check_label = Some(c.text);
    st.focus_ring = c.accent.with_alpha(64);
    st.selection = c.accent.with_alpha(110);
    st.danger = c.text;
    st.font_size = lay.font_size;
    st.radius = lay.radius_button;
    st.row_height = lay.button_height;
    st.padding = vec2(8.0, 3.0);
    st.spacing = vec2(6.0, 6.0);
    // Nothing keeps more than a pixel from the edge of its window.
    (st.window_pad, st.menu_pad, st.submenu_pad, st.popup_pad) = (Some(1.0), Some(1.0), Some(1.0), Some(1.0));
    (st.terminal_pad, st.menu_window_pad) = (1.0, 1.0);
    // Between the columns of a form.
    st.gutter = 12.0;
    st.scrollbar_width = lay.scrollbar_size;
    st.scrollbar_hover = Some(lay.scrollbar_zone);
    st.control_gap = Some(1.0);
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Every shipped style.ini: values with a trailing comment are read, colors too.
    #[test]
    fn shipped_styles_parse() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/styles");
        let read = |n: &str| {
            let (mut pal, mut lay, mut date) = (DARK, LAYOUT, String::new());
            let skipped = parse_into(&std::fs::read_to_string(dir.join(n).join("style.ini")).unwrap(), &mut pal, &mut lay, &mut date);
            // Every key in a shipped style must take effect.
            assert!(skipped.is_empty(), "{n}: not applied: {skipped:?}");
            (pal, lay)
        };
        // Whatever styles ship (plus the base), all are checked.
        let mut styles: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        styles.sort();
        assert!(styles.iter().any(|n| n == BASE_STYLE) && styles.len() >= 2, "{styles:?}");
        let (_, lay) = read(BASE_STYLE);
        assert_eq!((lay.font_size, lay.chip_gap, lay.cell_pad_x, lay.toolbar_min_w, lay.col_date), (12.0, 3.0, 6.0, 52.0, 118.0));
        for n in &styles {
            let (pal, lay) = read(n);
            assert_eq!(pal.accent_text() == pal.accent, n != "dark", "{n}: a grey accent is no text colour, a blue one is");
            assert!(lay.row_height >= 8.0 && lay.chip_pad_x > 0.0 && lay.scrollbar_size >= 2.0 && lay.scrollbar_zone >= lay.scrollbar_size, "{n}");
        }
        // Every key the parser knows is written out in every shipped style.
        let src = include_str!("theme.rs");
        let known: Vec<&str> = src.lines().filter_map(|l| l.trim().strip_prefix('"')?.split_once("\" => ")).map(|(k, _)| k).collect();
        assert!(known.len() > 45, "key list not found: {}", known.len());
        for n in &styles {
            let text = std::fs::read_to_string(dir.join(n).join("style.ini")).unwrap();
            let has = |k: &str| text.lines().any(|l| l.split_once('=').is_some_and(|(a, _)| a.trim() == k));
            let missing: Vec<&&str> = known.iter().filter(|k| !has(k)).collect();
            assert!(missing.is_empty(), "{n}: missing {missing:?}");
        }
        // The bottom strip: 1 px everywhere.
        for n in &styles {
            let (_, lay) = read(n);
            assert_eq!([lay.cmdline_gap, lay.fkey_gap, lay.bottom_margin], [1.0; 3], "{n}");
        }
        // Square corners everywhere: every style sets its radii, all 0.
        for n in &styles {
            let (_, lay) = read(n);
            assert_eq!([lay.radius, lay.radius_button, lay.radius_tab, lay.radius_cursor], [0.0; 4], "{n}");
        }
    }
}
