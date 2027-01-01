//! Pictures of extension panes without a window (tests only): a host with the real
//! translations (the app's and every extension's; `SC_LANG` picks the language, Hungarian by default) and a dark palette, and a renderer
//! that saves a PNG at a given width. Used to check that nothing sticks out.

use guirust::geom::Color;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

fn texts() -> &'static HashMap<&'static str, &'static str> {
    static T: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    T.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let lang = std::env::var("SC_LANG").unwrap_or_else(|_| "hu".into());
        let mut files = vec![root.join(format!("../data/langs/{lang}/core.lang"))];
        files.extend(std::fs::read_dir(root.join("../extensions")).into_iter().flatten().flatten().map(|e| e.path().join(format!("langs/{lang}.lang"))));
        let text: String = files.iter().filter_map(|f| std::fs::read_to_string(f).ok()).collect::<Vec<_>>().join("\n");
        text.lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (&*Box::leak(k.trim().to_string().into_boxed_str()), &*Box::leak(v.trim().to_string().into_boxed_str())))
            .collect()
    })
}

fn pal() -> sc_api::Palette {
    let c = |r, g, b| Color::rgb(r, g, b);
    sc_api::Palette {
        dark: true,
        bg: c(16, 16, 20),
        panel: c(24, 24, 30),
        panel_active: c(28, 28, 36),
        row_alt: c(30, 30, 38),
        hover: c(44, 44, 56),
        accent: c(124, 92, 255),
        cursor_text: Color::WHITE,
        cursor_inactive: c(60, 60, 76),
        text: c(220, 220, 228),
        text_dim: c(150, 150, 165),
        dir: c(230, 200, 120),
        marked: c(240, 90, 90),
        error: c(240, 90, 90),
        warn: c(230, 190, 80),
        block: c(65, 105, 156),
        block_done: c(121, 168, 224),
        button: c(40, 40, 50),
    }
}

fn lay() -> sc_api::Layout {
    sc_api::Layout {
        font_size: 13.0,
        row_height: 22.0,
        icon_size: 16.0,
        padding: 4.0,
        gap: 4.0,
        radius: 4.0,
        col_ext: 50.0,
        col_size: 80.0,
        col_date: 120.0,
        col_attr: 40.0,
        button_height: 26.0,
        dir_brackets: true,
        size_bytes: false,
        crumb_arrow: 0.0,
        radius_button: 4.0,
        radius_tab: 4.0,
        radius_cursor: 4.0,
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
    }
}

static HOST: sc_api::Host = sc_api::Host {
    tr: |k| texts().get(k).copied().unwrap_or(k),
    palette: pal,
    layout: lay,
    fmt_size: |n| format!("{n} B"),
    notify: || {},
    request_repaint: || {},
    mapped_drives: Vec::new,
    trash: |_| Ok(()),
    config_file: |n| std::env::temp_dir().join(format!("sc_picture_{n}")),
    players: |_| Vec::new(),
};

pub fn host() {
    sc_api::set_host(&HOST);
}

struct App<'a>(&'a mut dyn FnMut(&mut guirust::ui::Ui));

impl guirust::App for App<'_> {
    fn update(&mut self, fr: &mut guirust::Frame) {
        fr.central_panel(4.0, |ui| (self.0)(ui));
    }
}

/// Every language of the extension in folder `ext`: its code, and key → text.
pub fn langs(ext: &str) -> Vec<(String, std::collections::HashMap<String, String>)> {
    std::fs::read_dir(Path::new(ext).join("langs"))
        .unwrap()
        .flatten()
        .map(|e| {
            let text = std::fs::read_to_string(e.path()).unwrap();
            let pairs = text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string()));
            (e.path().file_stem().unwrap().to_string_lossy().into_owned(), pairs.collect())
        })
        .collect()
}

/// The extension in folder `ext` has every text in every language, and uses each of them.
/// Its keys start with `prefix`, other names in its sources with one of `not`.
pub fn texts_match(ext: &str, prefix: &str, not: &[&str]) {
    use std::collections::BTreeSet;
    let langs = langs(ext);
    let en = langs.iter().find(|l| l.0 == "en").unwrap().1.clone();
    assert_eq!(langs.len(), 24);
    for (code, t) in &langs {
        assert_eq!(t.keys().collect::<BTreeSet<_>>(), en.keys().collect(), "{code}");
        for (k, v) in t {
            let of = |s: &str| (0..4).filter(|i| s.contains(&format!("{{{i}}}"))).collect::<Vec<_>>();
            assert_eq!(of(v), of(&en[k]), "{code} {k}");
        }
    }
    let src: String = std::fs::read_dir(Path::new(ext).join("src")).unwrap().flatten().map(|e| std::fs::read_to_string(e.path()).unwrap()).collect();
    let used: BTreeSet<&str> = src.split('"').filter(|s| s.starts_with(prefix) && *s != prefix && !not.iter().any(|n| s.starts_with(n)) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')).collect();
    assert_eq!(used, en.keys().map(String::as_str).collect());
}

/// Runs `ui` for one frame at `w` × `h`.
pub fn draw(size: (f32, f32), ui: &mut dyn FnMut(&mut guirust::ui::Ui)) {
    guirust::testing::Harness::new(App(ui), size).step();
}

/// Renders `ui` at `w` × `h` into `dir/name.png`.
pub fn shoot(dir: &Path, name: &str, (w, h): (f32, f32), ui: &mut dyn FnMut(&mut guirust::ui::Ui)) {
    let _ = std::fs::create_dir_all(dir);
    let mut hs = guirust::testing::Harness::new(App(ui), (w, h));
    hs.step();
    hs.step();
    hs.save_png(&dir.join(format!("{name}.png")));
}

/// An HTTP server that answers each connection with the listed replies, one per
/// request, then hangs up. Its address, and the requests it got: the number of the
/// connection, then the request with its headers and body.
#[allow(clippy::type_complexity)]
pub fn server(conns: Vec<Vec<&'static str>>) -> (String, std::thread::JoinHandle<Vec<(usize, String)>>) {
    use crate::http::{find, read_lines};
    use std::io::{BufReader, Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    let t = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for (i, replies) in conns.into_iter().enumerate() {
            let mut c = BufReader::new(l.accept().unwrap().0);
            for r in replies {
                let (first, h) = read_lines(&mut c).unwrap();
                let mut body = vec![0; find(&h, "content-length").map_or(0, |n| n.parse().unwrap())];
                c.read_exact(&mut body).unwrap();
                let h: String = h.iter().map(|(k, v)| format!("{k}: {v}\n")).collect();
                seen.push((i, format!("{first}\n{h}\n{}", String::from_utf8_lossy(&body))));
                c.get_mut().write_all(r.as_bytes()).unwrap();
            }
        }
        seen
    });
    (at, t)
}
