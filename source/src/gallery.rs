//! The pictures of the README, drawn from made-up files so that nothing of the machine
//! gets into them: `SC_GALLERY=<folder> cargo test gallery::readme -- --ignored`.
//! `gallery::review` draws every window, dialog and extension view the same way, for
//! looking through the design; its network and recovery pages do show the machine.

use crate::*;
use std::f32::consts::{PI, TAU};
use std::fs;
use std::time::Duration;

type Harness = guirust::testing::Harness<App>;

/// Where the made-up files go. Short and neutral by default: the paths are in the
/// pictures. `SC_DEMO` names another folder, for pictures nobody publishes.
fn demo() -> &'static str {
    static DIR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var("SC_DEMO").unwrap_or_else(|_| r"C:\Demo".into()))
}
const PREFS: (f32, f32) = (760.0, 600.0);

/// Writes a PNG of RGB pixels.
fn write_png(file: &Path, w: usize, rgb: &[[u8; 3]]) {
    let mut rows = Vec::new();
    for row in rgb.chunks(w) {
        // No filter.
        rows.push(0);
        rows.extend_from_slice(row.as_flattened());
    }
    let mut head = [w as u32, (rgb.len() / w) as u32].map(u32::to_be_bytes).concat();
    head.extend([8, 2, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", head), (b"IDAT", sc_base::deflate::deflate_zlib(&rows, 6)), (b"IEND", Vec::new())] {
        let chunk = [&kind[..], &data].concat();
        png.extend((data.len() as u32).to_be_bytes());
        png.extend(&chunk);
        png.extend(sc_base::crc::hash(&chunk).to_be_bytes());
    }
    fs::write(file, png).unwrap();
}

/// A landscape of layered hills under an evening sky.
fn landscape(file: &Path, seed: u32, sky: [[f32; 3]; 2], land: [f32; 3]) {
    let (w, h) = (1200, 800);
    let s = seed as f32;
    let pixel = |x: usize, y: usize| {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        let mut c: [f32; 3] = std::array::from_fn(|i| sky[0][i] + (sky[1][i] - sky[0][i]) * (v / 0.65).min(1.0));
        let (dx, dy) = ((u - 0.2 - 0.13 * (s % 5.0)) * 1.5, v - 0.42);
        if dx * dx + dy * dy < 0.004 {
            c = [255.0, 246.0, 220.0];
        }
        for layer in 0..5 {
            let l = layer as f32;
            let ridge = 0.5 + l * 0.095 + 0.05 * ((u * (3.0 + l * 1.7) + s * 1.3 + l) * TAU * 0.5).sin() + 0.018 * ((u * (13.0 + l * 5.0) + s * 2.1) * TAU * 0.5).sin();
            if v > ridge {
                let near = (l + 1.0) / 5.0;
                c = std::array::from_fn(|i| sky[1][i] * (1.0 - near) + land[i] * near);
            }
        }
        c.map(|v| v.clamp(0.0, 255.0) as u8)
    };
    let px: Vec<[u8; 3]> = (0..w * h).map(|i| pixel(i % w, i / w)).collect();
    write_png(file, w, &px);
}

/// A torus knot as a binary STL.
fn knot(file: &Path) {
    let (n, m) = (320, 28);
    let at = |i: usize| {
        let t = i as f32 / n as f32 * TAU;
        let r = 2.0 + (3.0 * t).cos();
        [r * (2.0 * t).cos(), r * (2.0 * t).sin(), (3.0 * t).sin()]
    };
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let unit = |a: [f32; 3]| {
        let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
        a.map(|v| v / l)
    };
    let p = |i: usize, j: usize| {
        let c = at(i);
        let side = unit(cross(unit(sub(at(i + 1), at(i + n - 1))), [0.0, 0.0, 1.0]));
        let up = cross(side, unit(sub(at(i + 1), at(i + n - 1))));
        let (sn, cs) = (j as f32 / m as f32 * 2.0 * PI).sin_cos();
        std::array::from_fn::<f32, 3, _>(|k| c[k] + 0.42 * (side[k] * cs + up[k] * sn))
    };
    let mut out = vec![0u8; 80];
    out.extend((2 * n * m).to_le_bytes()[..4].iter());
    for i in 0..n {
        for j in 0..m {
            let q = [p(i, j), p(i + 1, j), p(i + 1, j + 1), p(i, j + 1)];
            for t in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
                for v in [[0.0; 3], t[0], t[1], t[2]] {
                    v.iter().for_each(|f| out.extend(f.to_le_bytes()));
                }
                out.extend([0, 0]);
            }
        }
    }
    fs::write(file, out).unwrap();
}

fn demo_files(base: &Path) {
    let dir = |n: &str| {
        let d = base.join(n);
        fs::create_dir_all(&d).unwrap();
        d
    };
    let photos = dir("Photos");
    let skies = [[[38.0, 44.0, 92.0], [244.0, 146.0, 96.0]], [[70.0, 130.0, 190.0], [214.0, 232.0, 240.0]], [[24.0, 24.0, 52.0], [150.0, 92.0, 140.0]], [[96.0, 60.0, 110.0], [250.0, 190.0, 130.0]]];
    let lands = [[28.0, 26.0, 44.0], [34.0, 78.0, 62.0], [16.0, 18.0, 36.0], [62.0, 32.0, 46.0]];
    for (i, n) in ["Autumn ridge", "Blue morning", "Dusk", "Evening valley", "First light", "Green hills", "Late summer", "Long shadows", "Night falls", "Quiet lake", "Red sky", "Silver mist"].iter().enumerate() {
        landscape(&photos.join(format!("{n}.png")), i as u32 + 1, skies[i % 4], lands[(i + i / 4) % 4]);
    }
    let models = dir("Models");
    knot(&models.join("Torus knot.stl"));
    let project = dir("Project");
    for d in ["assets", "docs", "src", "tests"] {
        fs::create_dir_all(project.join(d)).unwrap();
    }
    let text = |n: &str, lines: usize| fs::write(project.join(n), "The quick brown fox jumps over the lazy dog.\r\n".repeat(lines)).unwrap();
    for (n, lines) in [("build.cmd", 9), ("changes.md", 210), ("config.json", 24), ("licence.txt", 88), ("main.rs", 1450), ("notes.txt", 31), ("parser.rs", 820), ("readme.md", 64), ("schema.sql", 143), ("server.log", 9100), ("style.css", 390), ("window.rs", 1130)] {
        text(n, lines);
    }
    fs::write(project.join("docs").join("Field recorder.md"), GUIDE).unwrap();
    fs::write(project.join("src").join("meter.rs"), CODE).unwrap();
    let backup = dir("Backup");
    dir("Music");
    dir("Documents");
    for n in ["config.json", "main.rs", "notes.txt"] {
        fs::write(backup.join(n), "older\r\n").unwrap();
    }
    // Smaller copies for the duplicate search.
    for n in ["Dusk", "First light", "Quiet lake"] {
        let img = guirust::image::Image::from_png(&fs::read(photos.join(format!("{n}.png"))).unwrap()).unwrap().fit(480);
        let px: Vec<[u8; 3]> = img.px.iter().map(|p| [p[0], p[1], p[2]]).collect();
        write_png(&backup.join(format!("{n} small.png")), img.w, &px);
    }
}

const GUIDE: &str = "# Field recorder

Records *long* takes from a **USB microphone** and cuts them at the quiet parts.

![](../../Photos/Quiet%20lake.png)

| Format | Rate | One hour |
| --- | ---: | ---: |
| WAV | 96 kHz | 1.9 GB |
| FLAC | 48 kHz | 310 MB |
| Opus | 48 kHz | 58 MB |

## Before a trip

- [x] Empty the card
- [x] Charge both batteries
- [ ] Set the clock

```rust
let take = Take::open(\"lake.wav\")?;
for part in take.split(Level::db(-52.0)) {
    part.save(Format::Flac)?;
}
```

> Wind is louder than it seems.
";

const CODE: &str = r#"//! Level meter with a slow fall.

use std::time::Duration;

/// Decibels per second the needle drops.
const FALL: f32 = 11.8;

#[derive(Clone, Copy, Debug, Default)]
pub struct Meter {
    level: f32,
    peak: f32,
    clipped: bool,
}

impl Meter {
    /// Takes one block of samples in.
    pub fn feed(&mut self, block: &[f32], took: Duration) {
        let top = block.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        self.clipped |= top >= 1.0;
        let fall = 10f32.powf(-FALL * took.as_secs_f32() / 20.0);
        self.level = top.max(self.level * fall);
        self.peak = self.peak.max(top);
    }

    /// In decibels; silence is the bottom of the scale.
    pub fn db(&self) -> f32 {
        if self.level <= 1e-6 { -120.0 } else { 20.0 * self.level.log10() }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needle_falls() {
        let mut m = Meter::default();
        m.feed(&[0.5, -1.0], Duration::ZERO);
        assert!(m.clipped && m.db() == 0.0);
        m.feed(&[], Duration::from_secs(1));
        assert!((m.db() + FALL).abs() < 0.01, "{m:?}");
    }
}
"#;

struct Shots {
    h: Harness,
    out: PathBuf,
}

/// The made-up files go, also when a picture fails. Only made after `start` saw that
/// the folder was not there.
impl Drop for Shots {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(demo());
    }
}

impl Shots {
    /// Lets threads (thumbnails, previews, drives) finish.
    fn settle(&mut self, ms: u64) {
        for _ in 0..ms / 50 {
            std::thread::sleep(Duration::from_millis(50));
            self.h.step();
        }
        // The machine's own drives stay out of the picture.
        self.h.app.roots.retain(|r| r.1 == Path::new(r"C:\") || !r.0.starts_with(|c: char| c.is_ascii_uppercase()) || r.0.trim_end_matches(':').len() > 1);
        self.h.step();
    }
    fn go(&mut self, left: &str, right: &str) {
        self.h.app.panels[0].load(&Path::new(demo()).join(left), None).unwrap();
        self.h.app.panels[1].load(&Path::new(demo()).join(right), None).unwrap();
        self.h.app.active = 0;
        self.settle(200);
    }
    fn focus(&mut self, name: &str) {
        let p = &mut self.h.app.panels[0];
        p.cursor = p.entries.iter().position(|e| e.name == name).unwrap_or_else(|| panic!("{name}"));
    }
    fn main(&mut self, name: &str) {
        self.settle(100);
        self.h.save_png(&self.out.join(name));
    }
    /// A dialog's own window.
    fn window(&mut self, id: &str, name: &str) {
        INLINE.store(false, std::sync::atomic::Ordering::Relaxed);
        self.h.save_window_png(id, &self.out.join(name));
        INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    /// Clicks a tab or button of the main window by its text.
    fn press(&mut self, text: &str) {
        if let Some(r) = self.h.text_rects(text).last().copied() {
            self.h.click(r.center());
            self.settle(150);
        }
    }
    fn dialog(&mut self, m: Modal, name: &str) {
        let id = if matches!(m, Modal::Pick { .. }) { "pick_window" } else { "modal" };
        self.h.app.open_modal(m);
        self.settle(100);
        self.window(id, name);
        self.h.app.modal = Modal::None;
        self.h.app.close_windows();
        self.h.step();
    }
    /// Runs an extension's command and shows its view.
    fn ext(&mut self, id: &str, cmd: &str, file: Option<&Path>) {
        self.ext_on(id, cmd, file, &[]);
    }
    fn ext_on(&mut self, id: &str, cmd: &str, file: Option<&Path>, selected: &[PathBuf]) {
        let Some(p) = plugin::all().into_iter().find(|p| p.id() == id) else { panic!("{id}") };
        let [dir, other] = [0, 1].map(|k| self.h.app.panels[k].path.clone());
        let rp = self.h.repaint_handle();
        let out = p.run(cmd, &plugin::Ctx { file, dir: &dir, other: &other, selected, repaint: &rp });
        self.h.app.apply_outcome(out);
        self.settle(300);
    }
    /// An extension's own window, after the button `press` and once `ready` is in it.
    fn ext_window(&mut self, (id, cmd): (&str, &str), selected: &[PathBuf], size: (f32, f32), press: &str, ready: &str, name: &str) {
        self.ext_on(id, cmd, None, selected);
        let win = self.h.app.ext_windows.last().unwrap().0.clone();
        if !press.is_empty() {
            let b = self.h.viewport_text_rects(&win, size, press).last().copied().unwrap();
            self.h.viewport_click(&win, size, b.center());
        }
        for _ in 0..200 {
            if self.h.viewport_texts(&win, size).iter().any(|t| t == ready) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(self.h.viewport_texts(&win, size).iter().any(|t| t == ready), "{id}: no {ready}");
        self.h.save_viewport_png(&win, size, &self.out.join(name));
        self.h.app.ext_windows.clear();
        self.h.step();
    }
    /// The duplicate search over the left panel's folder, with its results.
    fn dupes(&mut self, name: &str) {
        const SIZE: (f32, f32) = (1100.0, 720.0);
        self.ext("image_dupes", "open", None);
        let win = self.h.app.ext_windows.last().unwrap().0.clone();
        let search = self.h.viewport_text_rects(&win, SIZE, tr("dup_start")).last().copied().unwrap();
        self.h.viewport_click(&win, SIZE, search.center());
        for _ in 0..1200 {
            std::thread::sleep(Duration::from_millis(50));
            if !self.h.viewport_texts(&win, SIZE).iter().any(|t| t == tr("dup_stop")) {
                break;
            }
        }
        self.h.save_viewport_png(&win, SIZE, &self.out.join(name));
        self.h.app.ext_windows.clear();
        self.h.step();
    }
    fn prefs(&mut self, tab: usize, name: &str) {
        self.h.app.prefs_tab = tab;
        self.h.save_viewport_png("prefs", PREFS, &self.out.join(name));
    }
}

/// The app on the demo files, in English and dark (`SC_STYLE` names another style); None: no `SC_GALLERY`.
fn start() -> Option<Shots> {
    let out = std::env::var_os("SC_GALLERY")?;
    let base = Path::new(demo());
    assert!(!base.exists(), "{} exists: it would be deleted", demo());
    fs::create_dir_all(&out).unwrap();
    demo_files(base);
    INLINE.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut app = App::new();
    // The defaults, whatever other tests left in the build folder.
    app.settings.lang = "en".into();
    let style = std::env::var("SC_STYLE").unwrap_or_else(|_| "dark".into());
    app.settings.style = style.clone();
    app.settings.fields = Default::default();
    app.settings.drive_paths.clear();
    app.settings.dest_history.clear();
    app.tbar = toolbar::defaults();
    i18n::load("en");
    theme::load(&style);
    Some(Shots { h: Harness::new(app, (1280.0, 820.0)), out: out.into() })
}

#[test]
#[ignore]
fn readme() {
    let Some(mut s) = start() else { return };

    s.go("Project", "Backup");
    for n in ["main.rs", "parser.rs", "window.rs"] {
        s.focus(n);
        s.h.named(NamedKey::Insert);
    }
    s.main("files.png");

    s.h.app.run_cmd(Cmd::MultiRename);
    s.settle(100);
    s.window("mr_window", "multi-rename.png");
    s.h.app.mrename = None;
    s.h.app.close_windows();

    s.go("Photos", "Project");
    s.h.app.run_cmd(Cmd::Thumbs);
    s.focus("Evening valley.png");
    s.h.app.run_cmd(Cmd::QuickView);
    s.settle(3000);
    s.main("pictures.png");
    s.h.app.run_cmd(Cmd::QuickView);
    s.h.app.run_cmd(Cmd::Full);

    s.go("Models", "Project");
    s.focus("Torus knot.stl");
    s.h.app.run_cmd(Cmd::QuickView);
    s.settle(1500);
    s.main("model.png");
    s.h.app.run_cmd(Cmd::QuickView);

    for (dir, file, name) in [(r"Project\docs", "Field recorder.md", "markdown.png"), (r"Project\src", "meter.rs", "code.png")] {
        s.go(dir, "Project");
        s.focus(file);
        s.h.app.run_cmd(Cmd::QuickView);
        s.settle(500);
        s.main(name);
        s.h.app.run_cmd(Cmd::QuickView);
    }

    s.go("Project", "Photos");
    s.focus("main.rs");
    s.h.app.run_cmd(Cmd::Terminal);
    s.settle(1500);
    s.main("terminal.png");
    s.h.app.side.clear();

    s.h.app.run_cmd(Cmd::Find);
    s.settle(100);
    s.window("find_window", "find.png");
    s.h.app.find = None;
    s.h.app.close_windows();

    for _ in 0..200 {
        if columns::get().1.is_some_and(|c| c.fields.len() > 100) {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    s.h.app.actions.push((0, PanelAction::Columns));
    s.settle(100);
    s.window("columns_window", "columns.png");
    s.h.app.close_windows();

    speedtest::demo();
    s.h.app.prefs_open = true;
    s.prefs(0, "preferences-general.png");
    s.prefs(4, "preferences-io.png");
    s.prefs(5, "preferences-shortcuts.png");
    s.prefs(6, "preferences-extensions.png");
    s.prefs(7, "preferences-rules.png");
    s.h.app.prefs_open = false;
    s.h.step();

    // Extensions in the third column; the network ones would show the machine.
    s.h.app.settings.split3 = [0.25, 0.5];
    let file = Path::new(demo()).join("Project").join("main.rs");
    for (id, cmd, name) in [("apitest", "open", "api-tester.png"), ("hex", "open", "hex.png"), ("remote", "new", "connections.png")] {
        s.ext(id, cmd, Some(&file));
        s.main(name);
        s.h.app.side.clear();
        s.h.step();
    }
    s.go("", "Project");
    s.dupes("duplicates.png");
    own_windows(&mut s);
    layout(&mut s);

}

/// The side bar, a common tree, the panels above each other, names in colours.
fn layout(s: &mut Shots) {
    let keep = (s.h.app.settings.side_bar, s.h.app.settings.stacked, s.h.app.settings.trees);
    s.go("Project", "Photos");
    (s.h.app.settings.side_bar, s.h.app.settings.stacked, s.h.app.settings.trees) = (true, true, 1);
    s.h.app.side_bar = toolbar::side_defaults();
    // The tree shows the made-up folders only.
    let roots = std::mem::replace(&mut s.h.app.roots, vec![("C".into(), demo().into())]);
    s.h.app.settings.file_colors_on = true;
    s.h.app.show_trees();
    for p in &mut s.h.app.panels {
        p.set_colors(&s.h.app.settings);
    }
    s.main("layout.png");
    s.h.app.roots = roots;
    s.h.app.settings.file_colors_on = false;
    (s.h.app.settings.side_bar, s.h.app.settings.stacked, s.h.app.settings.trees) = keep;
    s.h.app.show_trees();
    for p in &mut s.h.app.panels {
        p.set_colors(&s.h.app.settings);
    }
}

/// Extensions with a window of their own.
fn own_windows(s: &mut Shots) {
    const WIDE: (f32, f32) = (1100.0, 720.0);
    let demo = Path::new(demo());
    s.go("Project", "Backup");
    s.ext_window(("folder_sync", "open"), &[], WIDE, tr("fs_compare"), tr("fs_sync"), "folder-sync.png");
    // Two versions of a source file.
    let code = demo.join("Project").join("src").join("meter.rs");
    let old = demo.join("Backup").join("meter.rs");
    fs::write(&old, CODE.replace("11.8", "20.0").replace("    clipped: bool,\n", "").replace("        self.clipped |= top >= 1.0;\n", "").replace("    pub fn reset(&mut self) {\n        *self = Self::default();\n    }\n", "")).unwrap();
    s.ext_window(("file_compare", "open"), &[code, old], WIDE, "", "const FALL: f32 = 11.8;", "file-compare.png");
    let photos: Vec<PathBuf> = s.h.app.panels[0].path.parent().map(|d| d.join("Photos")).into_iter().collect();
    s.ext_window(("checksum", "create"), &photos, (900.0, 560.0), tr("cs_start"), "Photos/Silver mist.png", "checksums.png");
    let take = demo.join("Music").join("Lake at dawn.wav");
    fs::File::create(&take).unwrap().set_len(640 << 20).unwrap();
    s.ext_window(("split", "split"), &[take], (560.0, 226.0), "", tr("sp_do_split"), "split.png");
}

#[test]
#[ignore]
fn windows() {
    if let Some(mut s) = start() {
        own_windows(&mut s);
        layout(&mut s);
    }
}

#[test]
#[ignore]
fn review() {
    let Some(mut s) = start() else { return };
    let demo = Path::new(demo());
    let project = demo.join("Project");
    let file = project.join("main.rs");

    s.go("Project", "Photos");
    s.main("main-full.png");
    s.h.app.run_cmd(Cmd::Brief);
    s.main("main-brief.png");
    s.h.app.run_cmd(Cmd::Full);
    s.h.app.run_cmd(Cmd::TreePanel);
    s.main("main-tree.png");
    s.h.app.run_cmd(Cmd::TreePanel);
    s.h.click(pos(22.0, 41.0));
    s.main("main-menu.png");
    s.h.named(NamedKey::Escape);
    s.focus("notes.txt");
    s.h.app.run_cmd(Cmd::QuickView);
    s.settle(500);
    s.main("main-quickview-text.png");
    s.h.app.run_cmd(Cmd::QuickView);
    s.h.app.run_cmd(Cmd::QuickFilter(false));
    s.h.type_text("re");
    s.main("main-filter.png");
    s.h.named(NamedKey::Escape);
    s.h.app.panels[0].load(&project, None).unwrap();

    let sources = vec![file.clone(), project.join("parser.rs")];
    let dest = demo.join("Backup").to_string_lossy().into_owned();
    s.dialog(Modal::Transfer { kind: JobKind::Copy, sources: sources.clone(), dest: dest.clone(), opts: copy::Opts::default() }, "dlg-copy.png");
    s.dialog(Modal::Delete { sources: sources.clone(), trash: true }, "dlg-delete.png");
    s.dialog(Modal::Mkdir { name: "New folder".into(), side: 0 }, "dlg-mkdir.png");
    s.dialog(Modal::NewFile { name: "notes.txt".into() }, "dlg-newfile.png");
    s.dialog(Modal::Rename { from: file.clone(), name: "main.rs".into() }, "dlg-rename.png");
    s.dialog(Modal::GoTo { path: dest.clone() }, "dlg-goto.png");
    s.dialog(Modal::SelectGroup { on: true, dirs: false, mask: "*.rs".into() }, "dlg-select.png");
    s.dialog(Modal::Filter { mask: "*.rs *.md".into() }, "dlg-filter.png");
    s.dialog(Modal::SelFile { save: true, path: "selection.txt".into() }, "dlg-selfile.png");
    s.dialog(Modal::Unpack { archives: vec![demo.join("backup.zip")], dest: dest.clone(), password: String::new(), subfolder: true }, "dlg-unpack.png");
    s.dialog(Modal::Password { side: 0, pw: String::new() }, "dlg-password.png");
    s.dialog(Modal::Vault { pw: String::new(), err: String::new() }, "dlg-vault.png");
    s.dialog(Modal::SaveView { name: "Photos".into() }, "dlg-saveview.png");
    s.dialog(Modal::Quit { n: 2 }, "dlg-quit.png");
    let items = ["Project", "Photos", "Backup"].map(|n| (demo.join(n).to_string_lossy().into_owned(), PickAct::Go(0, demo.join(n)))).to_vec();
    s.dialog(Modal::Pick { title: tr("dir_history").into(), items, sel: 0, letters: false }, "dlg-pick.png");
    let b = s.h.app.tbar[1].clone();
    s.dialog(Modal::BarButton { side: false, at: 1, new: false, b }, "dlg-barbutton.png");
    s.h.app.panels[0].mark_all(true);
    s.h.key(Key::Named(NamedKey::F5), guirust::input::Mods { alt: true, ..Default::default() });
    s.settle(100);
    s.window("modal", "dlg-pack.png");
    s.h.app.close_windows();
    s.h.app.panels[0].mark_all(false);
    s.h.app.run_cmd(Cmd::Tree);
    s.settle(300);
    s.window("tree_window", "win-tree.png");
    s.h.app.close_windows();
    s.h.app.run_cmd(Cmd::Find);
    if let Some(f) = s.h.app.find.as_mut() {
        f.tab = 1;
    }
    s.settle(100);
    s.window("find_window", "win-find-advanced.png");
    s.h.app.find = None;
    s.h.app.close_windows();

    speedtest::demo();
    s.h.app.prefs_open = true;
    for (tab, name) in ["general", "display", "fonts", "programs", "io", "shortcuts", "extensions", "rules", "about", "archives", "media"].iter().enumerate() {
        s.prefs(tab, &format!("prefs-{name}.png"));
    }
    s.h.app.prefs_open = false;
    s.h.step();

    // Views in the third column, on their own tab each.
    s.h.app.settings.split3 = [0.25, 0.5];
    let tabs = |id: &str, tabs: &[&str]| tabs.iter().map(|t| (id.to_string(), t.to_string())).collect::<Vec<_>>();
    let views = [
        ("apitest", "open", tabs("api", &["at_tab_request", "at_tab_collections", "at_tab_envs", "at_tab_history", "at_tab_runner", "at_tab_cookies"])),
        ("websocket", "open", tabs("ws", &["ws_tab_client", "ws_tab_server", "ws_tab_sio"])),
        ("sockets", "open", tabs("sock", &["sk_tab_tcp", "sk_tab_server", "UDP", "DNS", "MQTT", "TLS"])),
        ("netscan", "open", tabs("scan", &["ns_tab_scan", "ns_tab_ping", "ns_tab_lookup"])),
        ("remote", "connect", tabs("remote-list", &[""])),
        ("remote", "new", tabs("remote-new", &[""])),
        ("remote", "download", tabs("remote-download", &[""])),
        ("hex", "open", tabs("hex", &[""])),
    ];
    for (id, cmd, pages) in views {
        s.ext(id, cmd, Some(&file));
        for (i, (name, key)) in pages.iter().enumerate() {
            let label = tr(Box::leak(key.clone().into_boxed_str()));
            if !key.is_empty() && s.h.text_rects(label).is_empty() {
                continue;
            }
            s.press(label);
            s.main(&format!("ext-{name}-{i}.png"));
        }
        s.h.app.side.clear();
        s.h.step();
    }
    // Views in windows of their own.
    s.go("", "Project");
    s.dupes("ext-dupes-run.png");
    for id in ["image_dupes", "recovery"] {
        s.ext(id, "open", None);
        let win = s.h.app.ext_windows.last().unwrap().0.clone();
        s.h.save_viewport_png(&win, (900.0, 680.0), &s.out.join(format!("ext-{id}.png")));
        s.h.app.ext_windows.clear();
        s.h.step();
    }
}
