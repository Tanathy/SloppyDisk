//! Native extension (sc_api): Ctrl+Q on a folder shows what it holds, subfolders too, as a
//! ring chart of its files by kind. A click on the ring changes between number and size.

mod kinds;
mod scan;

use guirust::geom::{pos, vec2, Color, Pos, Rect};
use guirust::image::Image;
use guirust::text::Family;
use guirust::ui::{ScrollArea, Sense, Ui};
use guirust::RepaintHandle;
use sc_api::{fmt_size, grouped, tr, Plugin, Viewer};
use scan::{Scan, Totals};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Overview;

sc_api::export!(Overview);

impl Plugin for Overview {
    fn id(&self) -> &'static str {
        "folder_overview"
    }
    fn name(&self) -> String {
        tr("folder_overview").into()
    }
    fn description(&self) -> String {
        tr("folder_overview_desc").into()
    }
    fn views_folders(&self) -> bool {
        true
    }
    fn viewer(&self) -> Option<Box<dyn Viewer>> {
        Some(Box::new(View::new()))
    }
}

/// Holds "size" when the slices go by size, else by number.
fn ini() -> PathBuf {
    (sc_api::host().config_file)("folder_overview.ini")
}

/// Diameter of the ring, and of its hole as a part of that.
const RING: (f32, f32) = (150.0, 210.0);
const HOLE: f32 = 0.75;
const PAD: f32 = 16.0;
/// Between the ring and the table.
const GAP: f32 = 20.0;

struct View {
    path: Option<PathBuf>,
    scan: Option<Scan>,
    by_size: bool,
    /// The ring as last drawn, and what it was drawn from.
    ring: Option<(Drawn, Arc<Image>)>,
}

#[derive(PartialEq)]
struct Drawn {
    px: usize,
    parts: [u64; kinds::COUNT],
    dark: bool,
    gap: Color,
    empty: Color,
}

impl View {
    fn new() -> Self {
        View { path: None, scan: None, by_size: std::fs::read_to_string(ini()).is_ok_and(|t| t.trim() == "slices=size"), ring: None }
    }
}

impl Viewer for View {
    fn set(&mut self, path: Option<&Path>, repaint: &RepaintHandle) {
        if self.path.as_deref() != path {
            self.path = path.map(Path::to_path_buf);
            self.scan = path.map(|p| Scan::start(p, repaint));
        }
    }

    fn ui(&mut self, ui: &mut Ui) {
        let (c, lay) = (sc_api::palette(), sc_api::layout());
        let full = ui.available_rect();
        ui.painter().with_clip(full).rect(full, lay.radius, c.panel);
        let Some((t, done)) = self.scan.as_ref().map(Scan::totals) else {
            ui.allocate(full.size());
            return;
        };
        if !done && t == Totals::default() {
            ui.allocate(full.size());
            return;
        }
        let bottom = status(ui, full, &t, done);
        let body = Rect::from_min_max(full.min, pos(full.max.x, bottom));
        ui.scope_at(body, "overview", |ui| {
            ScrollArea::vertical().id("overview").show(ui, |ui| self.chart(ui, body.height(), &t));
        });
        ui.allocate(full.size());
    }
}

/// The line at the bottom, broken between its parts where it is too long; gives its top.
fn status(ui: &Ui, full: Rect, t: &Totals, done: bool) -> f32 {
    let (c, lay) = (sc_api::palette(), sc_api::layout());
    let (p, fs, fam) = (ui.painter().with_clip(full), lay.font_size, Family::Proportional);
    let mut parts = vec![tr("fo_folders").replace("{}", &grouped(t.folders))];
    if t.unreadable > 0 {
        parts.push(tr("fo_unreadable").replace("{}", &grouped(t.unreadable)));
    }
    if !done {
        parts.last_mut().unwrap().push('…');
    }
    let mut lines: Vec<String> = Vec::new();
    for part in parts {
        match lines.last_mut() {
            Some(l) if p.text_width(&format!("{l}, {part}"), fs, fam) <= full.width() - 16.0 => *l += &format!(", {part}"),
            _ => lines.push(part),
        }
    }
    let top = full.max.y - lay.row_height * lines.len() as f32;
    p.hline(full.left(), full.right(), top, 1.0, c.cursor_inactive);
    for (i, l) in lines.iter().enumerate() {
        let y = top + lay.row_height * (i as f32 + 0.5) - p.line_height(fs, fam) * 0.5;
        p.text(pos(full.left() + 8.0, y), l, fs, fam, c.text_dim);
    }
    top
}

impl View {
    fn chart(&mut self, ui: &mut Ui, height: f32, t: &Totals) {
        let (c, lay) = (sc_api::palette(), sc_api::layout());
        let (width, legend) = (ui.available_width(), Legend::new(ui, t, self.by_size));
        let row_h = lay.row_height * legend.lines() as f32;
        let table = GAP + legend.rows.len() as f32 * row_h;
        let room = (width - 2.0 * PAD).min(height - 2.0 * PAD - table);
        // Below the least size it scrolls instead.
        let d = room.clamp(RING.0.min(width - 2.0 * PAD).max(1.0), RING.1);
        let area = ui.allocate(vec2(width, (2.0 * PAD + d + table).max(height)));

        // On whole pixels, so that the edge stays sharp.
        let scale = ui.scale();
        let whole = |v: f32| (v * scale).round() / scale;
        let d = whole(d);
        let ring = Rect::from_min_size(pos(whole(area.center().x - d * 0.5), whole(area.center().y - (d + table) * 0.5)), vec2(d, d));
        if ui.interact(ring, ui.make_id("overview_ring"), Sense::CLICK).clicked {
            self.by_size = !self.by_size;
            let _ = std::fs::write(ini(), if self.by_size { "slices=size\n" } else { "slices=count\n" });
        }
        let want = Drawn { px: (d * scale).round() as usize, parts: if self.by_size { t.bytes } else { t.files }, dark: c.dark, gap: c.panel, empty: c.button };
        if self.ring.as_ref().is_none_or(|r| r.0 != want) {
            let img = Arc::new(draw_ring(&want, scale));
            self.ring = Some((want, img));
        }
        let p = ui.painter();
        if let Some((_, img)) = &self.ring {
            p.image(ring, img, 255);
        }

        let (files, size) = (grouped(t.files.iter().sum()), fmt_size(t.bytes.iter().sum()));
        let (big, small) = if self.by_size { (size, tr("fo_files").replace("{}", &files)) } else { (files, size) };
        // In the hole, whatever the length.
        let hole = d * HOLE * 0.84;
        let fit = |s: &str, fs: f32| fs * (hole / p.text_width(s, fs, Family::Proportional)).min(1.0);
        let (big_fs, small_fs) = (fit(&big, 24.0), fit(&small, lay.font_size));
        let text = |s: &str, fs: f32, dy: f32, ink: Color| {
            let f = Family::Proportional;
            p.text(pos(ring.center().x - p.text_width(s, fs, f) * 0.5, ring.center().y + dy - p.line_height(fs, f) * 0.5), s, fs, f, ink);
        };
        text(&big, big_fs, -8.0, c.text);
        text(&small, small_fs, 15.0, c.text_dim);
        legend.show(ui, pos(area.center().x, ring.bottom() + GAP), row_h);
    }
}

/// The kinds with anything in `values`, the largest first; what fits no kind stays at the end.
fn ranked(values: &[u64; kinds::COUNT], has: impl Fn(usize) -> bool) -> Vec<usize> {
    let mut v: Vec<usize> = (0..kinds::COUNT).filter(|&k| has(k)).collect();
    v.sort_by_key(|&k| (k == kinds::COUNT - 1, std::cmp::Reverse(values[k])));
    v
}

fn draw_ring(r: &Drawn, scale: f32) -> Image {
    let (n, mid) = (r.px.max(1), r.px as f32 * 0.5);
    let at = |turn: f64, radius: f32| {
        let a = (turn - 0.25) * std::f64::consts::TAU;
        pos(mid + a.cos() as f32 * radius, mid + a.sin() as f32 * radius)
    };
    // Sides so short that the flats stay under a twentieth of a pixel.
    let arc = |from: f64, to: f64, radius: f32| -> Vec<Pos> {
        let n = ((to - from) * 360.0).ceil().max(1.0) as usize;
        (0..=n).map(|i| at(from + (to - from) * i as f64 / n as f64, radius)).collect()
    };
    let (outer, inner) = (mid, mid * HOLE);
    let sum: u64 = r.parts.iter().sum();
    let used = ranked(&r.parts, |k| r.parts[k] > 0);
    if used.len() <= 1 {
        let ink = used.first().map_or(r.empty, |&k| kinds::list()[k].ink(r.dark));
        return Image::from_polygons(n, n, &[(vec![arc(0.0, 1.0, outer), arc(0.0, 1.0, inner)], ink)]);
    }
    let (mut polys, mut from) = (Vec::new(), 0.0);
    let mut cuts = Vec::new();
    for k in used {
        let to = from + r.parts[k] as f64 / sum as f64;
        let mut ring = arc(from, to, outer);
        ring.extend(arc(from, to, inner).into_iter().rev());
        polys.push((vec![ring], kinds::list()[k].ink(r.dark)));
        // A slice thinner than the gap would vanish under it.
        if (to - from) * std::f64::consts::TAU * outer as f64 > 3.0 * scale as f64 {
            cuts.extend([from, to]);
        }
        from = to;
    }
    let half = 0.75 * scale;
    for turn in cuts {
        let (a, b) = (at(turn, inner - 1.0), at(turn, outer + 1.0));
        let len = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
        let (nx, ny) = (-(b.y - a.y) / len * half, (b.x - a.x) / len * half);
        polys.push((vec![vec![pos(a.x + nx, a.y + ny), pos(b.x + nx, b.y + ny), pos(b.x - nx, b.y - ny), pos(a.x - nx, a.y - ny)]], r.gap));
    }
    Image::from_polygons(n, n, &polys)
}

struct Legend {
    /// Kind, and the number, size and share of its files.
    rows: Vec<(usize, [String; 3])>,
    cols: [f32; 3],
    form: Form,
    width: f32,
    by_size: bool,
}

/// What the width has room for.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    Full,
    Share,
    /// The share below the name.
    Stacked,
}

const SWATCH: f32 = 8.0;
const NAME_AT: f32 = 18.0;
const COL_GAP: f32 = 24.0;
/// The same where room is short.
const NEAR_GAP: f32 = 12.0;
/// Width of the table where there is room, with all columns and with the share alone.
const WIDE: f32 = 400.0;
const NARROW: f32 = 200.0;

impl Legend {
    fn new(ui: &Ui, t: &Totals, by_size: bool) -> Self {
        let (p, fs) = (ui.painter(), sc_api::layout().font_size);
        let w = |s: &str| p.text_width(s, fs, Family::Proportional);
        let of = if by_size { &t.bytes } else { &t.files };
        let sum = of.iter().sum::<u64>().max(1) as f64;
        let share = |v: u64| match v as f64 * 100.0 / sum {
            s if v > 0 && s < 1.0 => "<1%".to_string(),
            s => format!("{s:.0}%"),
        };
        let rows: Vec<_> = ranked(of, |k| t.files[k] > 0).into_iter().map(|k| (k, [grouped(t.files[k]), fmt_size(t.bytes[k]), share(of[k])])).collect();
        let name = rows.iter().map(|r| w(tr(kinds::list()[r.0].name))).fold(0.0, f32::max);
        let mut cols = [0.0; 3];
        for r in &rows {
            for (c, s) in cols.iter_mut().zip(&r.1) {
                *c = w(s).max(*c);
            }
        }
        let (room, wide) = (ui.available_width() - PAD, ui.available_width() - 2.0 * PAD);
        let full = NAME_AT + name + cols.iter().sum::<f32>() + 3.0 * COL_GAP;
        let short = NAME_AT + name + NEAR_GAP + cols[2];
        let (form, width) = match room {
            r if r >= full => (Form::Full, full.max(WIDE.min(wide))),
            r if r >= short => (Form::Share, short.max(NARROW.min(wide))),
            _ => (Form::Stacked, NAME_AT + name.max(cols[2])),
        };
        Legend { rows, cols, form, width, by_size }
    }

    fn lines(&self) -> usize {
        if self.form == Form::Stacked { 2 } else { 1 }
    }

    /// `top`: the middle of its upper edge.
    fn show(&self, ui: &Ui, top: Pos, row_h: f32) {
        let (c, lay, p) = (sc_api::palette(), sc_api::layout(), ui.painter());
        let (fs, fam, line) = (lay.font_size, Family::Proportional, lay.row_height);
        let (left, right) = (top.x - self.width * 0.5, top.x + self.width * 0.5);
        let text = |x: f32, y: f32, s: &str, ink: Color| {
            p.text(pos(x, y - p.line_height(fs, fam) * 0.5), s, fs, fam, ink);
        };
        for (i, (k, cells)) in self.rows.iter().enumerate() {
            let kind = &kinds::list()[*k];
            let y = top.y + row_h * i as f32 + line * 0.5;
            p.rect(Rect::from_min_size(pos(left, y - SWATCH * 0.5), vec2(SWATCH, SWATCH)), 0.0, kind.ink(c.dark));
            text(left + NAME_AT, y, tr(kind.name), c.text);
            if self.form == Form::Stacked {
                text(left + NAME_AT, y + line, &cells[2], c.text_dim);
                continue;
            }
            let mut x = right;
            for j in (if self.form == Form::Full { 0 } else { 2 }..3).rev() {
                // The column the slices go by stands out.
                let ink = if j == self.by_size as usize { c.text } else { c.text_dim };
                text(x - p.text_width(&cells[j], fs, fam), y, &cells[j], ink);
                x -= self.cols[j] + COL_GAP;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::testing::Harness;

    struct A(View);

    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(0.0, |ui| self.0.ui(ui));
        }
    }

    fn view(dir: &Path, size: (f32, f32)) -> Harness<A> {
        let mut v = View::new();
        v.set(Some(dir), &RepaintHandle::headless());
        scan::tests::finish(v.scan.as_ref().unwrap());
        let mut h = Harness::new(A(v), size);
        h.step();
        h.step();
        h
    }

    fn sample(name: &str) -> PathBuf {
        let d = scan::tests::dir(name);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        for (name, size) in [("a.rs", 100), ("b.rs", 100), ("sub/c.rs", 100), ("v.mp4", 9700)] {
            std::fs::write(d.join(name), vec![0; size]).unwrap();
        }
        d
    }

    /// Every text and the ring stay inside, however small the view; a click changes what the slices mean.
    #[test]
    fn ring_and_click() {
        sc_net::testing::host();
        let _ = std::fs::remove_file(ini());
        let d = sample("click");
        let mut h = view(&d, (420.0, 460.0));
        let has = |h: &Harness<A>, s: &str| h.texts().iter().any(|t| t == s);
        assert!(has(&h, "75%") && has(&h, "25%"), "{:?}", h.texts());
        assert!(has(&h, tr("fo_code")) && has(&h, tr("fo_video")) && !has(&h, tr("fo_audio")));
        let top = |h: &Harness<A>, key: &'static str| h.text_rects(tr(key))[0].top();
        assert!(top(&h, "fo_code") < top(&h, "fo_video"), "the largest first");
        // As much room above the ring as below the table.
        let ring = h.text_rects("4")[0].center();
        let end = h.text_rects(tr("fo_video"))[0].center().y + sc_api::layout().row_height * 0.5;
        let bottom = 460.0 - sc_api::layout().row_height;
        assert!((ring.x - 210.0).abs() < 1.5 && ((ring.y + 8.0 - RING.1 * 0.5) - (bottom - end)).abs() < 3.0, "{ring:?} {end} {bottom}");
        h.click(pos(210.0, 100.0));
        h.step();
        assert!(has(&h, "97%") && has(&h, "3%"), "{:?}", h.texts());
        assert!(top(&h, "fo_video") < top(&h, "fo_code"));
        assert!(View::new().by_size, "kept");
        // Below the ring nothing happens.
        h.click(pos(210.0, 400.0));
        h.step();
        assert!(has(&h, "97%"));
        h.click(pos(210.0, 100.0));
        h.step();
        assert!(has(&h, "75%") && !View::new().by_size);
        for w in [300.0, 220.0, 150.0] {
            let narrow = view(&d, (w, 460.0));
            for t in narrow.texts() {
                for r in narrow.text_rects(&t) {
                    assert!(r.left() >= 0.0 && r.right() <= w, "{w} {t}: {r:?}");
                }
            }
        }
        std::fs::remove_dir_all(&d).unwrap();
        let _ = std::fs::remove_file(ini());
    }

    #[test]
    fn an_empty_folder() {
        sc_net::testing::host();
        let d = scan::tests::dir("empty");
        let h = view(&d, (420.0, 460.0));
        assert!(h.texts().iter().any(|t| t == "0"), "{:?}", h.texts());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// SC_DIR=<folder> SC_PICS=<folder> cargo test pictures -- --ignored
    #[test]
    #[ignore]
    fn pictures() {
        sc_net::testing::host();
        let (from, to) = (PathBuf::from(std::env::var("SC_DIR").unwrap()), PathBuf::from(std::env::var("SC_PICS").unwrap()));
        for (name, size) in [("wide", (620.0, 560.0)), ("narrow", (200.0, 560.0)), ("least", (150.0, 560.0)), ("low", (420.0, 240.0))] {
            view(&from, size).save_png(&to.join(format!("fo_{name}.png")));
        }
    }
}
