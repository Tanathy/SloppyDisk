//! The view: a text with colours and line numbers, or a page, over a status line.

use crate::document::epub;
use crate::document::Fault;
use crate::encoding::Encoding;
use crate::lists;
use crate::load::{self, Inbox, News, Text};
use crate::{page, search, syntax};
use guirust::geom::{pos, Color, Rect};
use guirust::html::{Document, NodeId};
use guirust::keyboard::{Key, NamedKey};
use guirust::text::Family;
use guirust::ui::{ScrollArea, TextArea, TextEdit, Ui};
use guirust::RepaintHandle;
use sc_api::{tr, trf, Viewer};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Longer lines stay in one colour.
const MAX_LINE: usize = 20_000;

struct Shown {
    doc: Box<Document>,
    /// Its pictures, in order.
    images: Vec<NodeId>,
    /// The style it was given.
    css: String,
}

/// Where the page goes in the next frame.
enum Jump {
    Node(NodeId),
    Selection,
}

#[derive(Default)]
pub struct View {
    file: Option<PathBuf>,
    inbox: Inbox,
    repaint: Option<RepaintHandle>,
    /// Number of the file: each starts at its top.
    opened: u64,
    text: Option<Text>,
    /// Another one with every text that arrives.
    revision: u64,
    page: Option<Shown>,
    fault: Option<Fault>,
    /// The file turned out to be nothing for us.
    other: bool,
    /// Markdown as it is written; kept from file to file.
    source: bool,
    find: String,
    missing: bool,
    /// The selection in the text or the page.
    marked: Range<usize>,
    /// What it is to be in the next frame.
    select: Option<Range<usize>>,
    jump: Option<Jump>,
}

impl View {
    fn ask(&mut self, encoding: Option<Encoding>) {
        let (Some(file), Some(repaint)) = (&self.file, &self.repaint) else { return };
        self.inbox.ask(file, encoding, repaint);
    }

    fn news(&mut self) {
        while let Some(n) = self.inbox.next() {
            match n {
                News::Loaded(text, doc) => {
                    self.text = text;
                    self.revision += 1;
                    self.page = doc.map(|doc| Shown { images: doc.query_all("img"), doc, css: String::new() });
                }
                News::Picture(i, img, (w, h)) => {
                    let Some(p) = &mut self.page else { continue };
                    let Some(&n) = p.images.get(i) else { continue };
                    // Kept smaller or larger than it is in the page.
                    if (img.w as f32, img.h as f32) != (w, h) && p.doc.attr(n, "style").is_none_or(|s| !s.contains("width")) {
                        p.doc.set_style(n, "width", Some(&format!("{w}px")));
                    }
                    p.doc.set_image(n, Arc::new(img));
                }
                News::Fault(f) => self.fault = Some(f),
                News::Other => self.other = true,
            }
        }
    }

    fn as_text(&self) -> bool {
        self.source || self.page.is_none()
    }

    fn text_id(&self, ui: &Ui) -> guirust::ui::Id {
        ui.make_id(("text", self.opened))
    }

    /// `again`: the match after (`back`: before) the one shown; else what is typed may still be it.
    fn search(&mut self, again: bool, back: bool) {
        let from = if again && !back { self.marked.end.max(self.marked.start + 1) } else { self.marked.start };
        let hay = match (&self.text, &self.page) {
            (Some(t), _) if self.as_text() => &t.text[..],
            (_, Some(p)) => p.doc.plain_text(),
            _ => return,
        };
        let hit = search::find(hay, &self.find, from, back);
        self.missing = hit.is_none() && !self.find.is_empty();
        let Some(hit) = hit else { return };
        if self.as_text() {
            self.select = Some(hit);
        } else if let Some(p) = &mut self.page {
            p.doc.set_selection(Some(hit));
            self.jump = Some(Jump::Selection);
        }
    }

    fn status(&mut self, ui: &mut Ui) {
        let (mut chosen, mut go) = (None, None);
        ui.horizontal(|ui| {
            let id = ui.make_id("find");
            let r = TextEdit::new(&mut self.find).id(id).hint(tr("search")).width(160.0).show(ui);
            if r.changed {
                go = Some((false, false));
            }
            let (enter, back) = (ui.input().key_pressed(&Key::Named(NamedKey::Enter)), ui.input().mods.shift);
            if enter && (r.has_focus || r.lost_focus) {
                go = Some((true, back));
                ui.memory().request_focus(id);
            }
            if self.text.is_some() && self.page.is_some() && ui.toggle_button(self.source, tr("text_source")).clicked {
                self.source = !self.source;
                self.missing = false;
            }
            if let Some((now, t)) = self.text.as_ref().and_then(|t| Some((t.encoding?, t))) {
                ui.combo_box("encoding", now.name(), 130.0, |ui| {
                    for e in Encoding::all() {
                        let mut picked = now;
                        if ui.selectable_value(&mut picked, e, e.name()).clicked && e != now {
                            chosen = Some(e);
                        }
                    }
                });
                if t.cut {
                    ui.label_dim(trf("text_cut", &[&sc_api::fmt_size(load::MAX_TEXT)]));
                }
            }
            if self.missing {
                ui.label_dim(tr("err_not_found"));
            }
        });
        if chosen.is_some() {
            self.ask(chosen);
        }
        if let Some((again, back)) = go {
            self.search(again, back);
            ui.request_repaint();
        }
    }

    /// A link of the page: on the net, in the page, or a file on our lists. Anything else is
    /// not opened: F3 would run a program.
    fn follow(&mut self, link: &str) {
        if ["http://", "https://"].iter().any(|s| link.get(..s.len()).is_some_and(|l| l.eq_ignore_ascii_case(s))) {
            let _ = sc_net::open_url(link);
            return;
        }
        let (path, anchor) = link.split_once('#').unwrap_or((link, ""));
        let decoded = |s: &str| String::from_utf8_lossy(&page::percent(s)).into_owned();
        if let Some(p) = &self.page {
            let node = p.doc.by_id(anchor).or_else(|| p.doc.by_id(&decoded(anchor))).filter(|_| !anchor.is_empty());
            // A chapter of a book is a part of this page.
            let node = node.or_else(|| p.doc.by_id(&epub::chapter(&decoded(path))).filter(|_| !path.is_empty()));
            if let Some(n) = node {
                self.jump = Some(Jump::Node(n));
                return;
            }
        }
        let Some(file) = self.file.as_deref().and_then(Path::parent).and_then(|base| page::local(path, base)) else { return };
        if file.is_file() && lists::kind(&file.file_name().unwrap_or_default().to_string_lossy()).is_some() {
            *crate::FOLLOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
        }
    }

    fn text_ui(&mut self, ui: &mut Ui, body: Rect, dark: bool) {
        let id = self.text_id(ui);
        let Some(t) = &self.text else { return };
        let parts = std::cell::RefCell::new(Vec::new());
        let colors = |i: usize, line: &str| {
            let (Some(l), Some(&state)) = (t.language, t.states.get(i)) else { return Vec::new() };
            if line.len() > MAX_LINE {
                return Vec::new();
            }
            let mut parts = parts.borrow_mut();
            parts.clear();
            l.line(state, line, &mut parts);
            parts.iter().map(|(r, k)| (r.clone(), syntax::color(*k, dark))).collect::<Vec<(Range<usize>, Color)>>()
        };
        // Code is laid out by its lines; prose is read. Wrapping a huge text at each new width takes too long.
        let prose = (t.language.is_none() || self.page.is_some()) && t.text.len() <= load::MAX_COLORED;
        TextArea::view(&t.text)
            .id(id)
            .revision(self.revision)
            .colors(&colors)
            .select(self.select.take())
            .wrap(prose)
            .line_numbers(true)
            .width(body.width())
            .height(body.height())
            .show(ui);
    }

    fn page_ui(&mut self, ui: &mut Ui, body: Rect, c: &sc_api::Palette) -> Option<String> {
        let p = self.page.as_mut()?;
        let css = css(c);
        if p.css != css {
            p.doc.clear_css();
            p.doc.add_css(&css);
            p.doc.set_defaults(sc_api::layout().font_size, c.text);
            p.css = css;
        }
        let mut area = ScrollArea::vertical().id(&format!("page{}", self.opened)).max_height(body.height());
        match self.jump.take() {
            Some(Jump::Node(n)) => {
                if let Some(r) = p.doc.node_rect(n) {
                    area = area.offset(r.min.y);
                }
            }
            Some(Jump::Selection) => {
                if let Some(r) = p.doc.selection_rect() {
                    area = area.keep_visible(r.min.y, r.max.y);
                }
            }
            None => {}
        }
        area.show(ui, |ui| ui.html(&mut p.doc).link).inner
    }
}

fn css(c: &sc_api::Palette) -> String {
    // A style's colours may be translucent: as they look on the page.
    let hex = |k: Color| {
        let on = |v: u8, under: u8| (u32::from(v) * u32::from(k.a) + u32::from(under) * (255 - u32::from(k.a)) + 127) / 255;
        format!("#{:02x}{:02x}{:02x}", on(k.r, c.panel.r), on(k.g, c.panel.g), on(k.b, c.panel.b))
    };
    include_str!("page.css")
        .replace("$text", &hex(c.text))
        .replace("$dim", &hex(c.text_dim))
        .replace("$link", &hex(c.accent_text()))
        .replace("$line", &hex(c.cursor_inactive))
        .replace("$fill", &hex(c.button))
        + &syntax::css(c.dark)
}

impl Viewer for View {
    fn set(&mut self, file: Option<&Path>, repaint: &RepaintHandle) {
        if self.file.as_deref() == file {
            self.news();
            return;
        }
        load::cancel();
        *self = View { source: self.source, find: std::mem::take(&mut self.find), opened: self.opened + 1, revision: self.revision, file: file.map(Path::to_path_buf), repaint: Some(repaint.clone()), ..View::default() };
        self.ask(None);
    }

    fn shows(&self) -> bool {
        !self.other
    }

    fn ui(&mut self, ui: &mut Ui) {
        let (c, lay) = (sc_api::palette(), sc_api::layout());
        let full = ui.available_rect();
        ui.allocate(full.size());
        let status = Rect::from_min_max(pos(full.min.x, full.max.y - lay.button_height), full.max);
        let body = Rect::from_min_max(full.min, pos(full.max.x, status.min.y));
        ui.painter().rect(full, lay.radius, c.panel);
        if let Some(f) = self.fault {
            let p = ui.painter();
            let (w, h) = (p.text_width(tr(f), lay.font_size, Family::Proportional), p.line_height(lay.font_size, Family::Proportional));
            p.text(pos(body.center().x - w * 0.5, body.center().y - h * 0.5), tr(f), lay.font_size, Family::Proportional, c.text);
            return;
        }
        let as_text = self.as_text();
        let (link, selected) = ui.scope_at(body, "body", |ui| {
            if as_text {
                self.text_ui(ui, body, c.dark);
                (None, TextArea::selection(ui, self.text_id(ui)))
            } else {
                let link = self.page_ui(ui, body, &c);
                (link, self.page.as_ref().and_then(|p| p.doc.selection()).unwrap_or_default())
            }
        });
        self.marked = selected;
        ui.scope_at(status, "status", |ui| self.status(ui));
        if let Some(l) = link {
            self.follow(&l);
        }
    }
}

/// The thread that reads is for the newest file of all views: tests take turns.
#[cfg(test)]
pub fn one() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::testing::Harness;

    struct A(View, PathBuf);

    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            let repaint = fr.repaint_handle();
            self.0.set(Some(&self.1), &repaint);
            fr.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }

    /// A view of `file`, read.
    fn view(file: &Path, size: (f32, f32)) -> Harness<A> {
        sc_net::testing::host();
        let mut hs = Harness::new(A(View::default(), file.to_path_buf()), size);
        let t = std::time::Instant::now();
        loop {
            hs.step();
            let v = &hs.app.0;
            if v.text.is_some() || v.page.is_some() || v.fault.is_some() || v.other {
                break;
            }
            assert!(t.elapsed().as_secs() < 30, "not read");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        hs.step();
        hs.step();
        hs
    }

    fn written(name: &str, content: &[u8]) -> PathBuf {
        let f = std::env::temp_dir().join(format!("sc_text_view_{}_{name}", std::process::id()));
        std::fs::write(&f, content).unwrap();
        f
    }

    fn type_into_search(h: &mut Harness<A>, s: &str) {
        let at = h.text_rects(tr("search")).first().copied().unwrap_or_else(|| panic!("{:?}", h.texts())).center();
        h.click(at);
        h.type_text(s);
        h.step();
        h.step();
    }

    fn selected(h: &mut Harness<A>) -> String {
        let v = &h.app.0;
        let t = &v.text.as_ref().unwrap().text;
        t[v.marked.clone()].to_string()
    }

    /// Styles have them for rows and buttons; white without its transparency hides the text.
    #[test]
    fn translucent_colours_lie_on_the_page() {
        let _one = one();
        let p = sc_api::Palette { panel: Color::rgba(0, 0, 0, 255), button: Color::rgba(255, 255, 255, 26), cursor_inactive: Color::rgba(255, 255, 255, 0), ..sc_api::palette() };
        let css = css(&p);
        assert!(css.contains("code, kbd, samp { background: #1a1a1a;") && css.contains("th, td { border: 1px solid #000000;"), "{css}");
        assert!(!css.contains('$'));
    }

    #[test]
    fn code_has_colours_and_is_searched() {
        let _one = one();
        let mut text = String::from("fn main() {} // one\n");
        text.push_str(&"let x = 1;\n".repeat(300));
        text.push_str("// Őz ONE\n");
        let f = written("a.rs", text.as_bytes());
        let mut h = view(&f, (640.0, 420.0));
        let r = h.text_rects("fn main() {} // one")[0];
        // Keywords are purple: more red than green, as nothing else in the line.
        let purple = |p: u32| (p >> 16 & 255) > (p >> 8 & 255) + 25;
        let in_color = |from: f32, to: f32| (from as usize..to as usize).any(|x| (r.top() as usize..r.bottom() as usize).any(|y| purple(h.pixel(x, y))));
        assert!(in_color(r.left(), r.left() + 16.0) && !in_color(r.left() + 20.0, r.right()), "the keyword alone has its colour");
        type_into_search(&mut h, "one");
        assert_eq!((selected(&mut h), h.app.0.marked.start), ("one".into(), text.find("one").unwrap()));
        h.named(NamedKey::Enter);
        h.step();
        h.step();
        assert_eq!(h.app.0.marked.start, text.find("ONE").unwrap(), "the next one");
        assert!(h.texts().iter().any(|t| t == "302"), "scrolled to it: {:?}", h.texts());
        h.key(Key::Named(NamedKey::Enter), guirust::input::Mods { shift: true, ..Default::default() });
        h.step();
        h.step();
        assert_eq!(h.app.0.marked.start, text.find("one").unwrap(), "and back");
        h.type_text("zzz");
        h.step();
        h.step();
        assert!(h.texts().iter().any(|t| t == tr("err_not_found")));
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn markdown_page_source_and_encoding() {
        let _one = one();
        let f = written("b.md", "# Hi\n\nŐz\n".as_bytes());
        let mut h = view(&f, (640.0, 420.0));
        let has = |h: &Harness<A>, s: &str| h.texts().iter().any(|t| t.contains(s));
        assert!(has(&h, "Hi") && !has(&h, "# Hi"));
        let at = h.text_rects(tr("text_source"))[0].center();
        h.click(at);
        h.step();
        h.step();
        assert!(h.app.0.as_text() && has(&h, "#"));
        // Another encoding, picked from the list.
        let at = h.text_rects("UTF-8")[0].center();
        h.click(at);
        h.step();
        h.step();
        let at = h.text_rects("windows-1250")[0].center();
        h.click(at);
        let t = std::time::Instant::now();
        while h.app.0.text.as_ref().unwrap().encoding.unwrap().name() != "windows-1250" {
            assert!(t.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(5));
            h.step();
        }
        h.step();
        assert!(h.app.0.text.as_ref().unwrap().text.contains("Ĺ"), "{}", h.app.0.text.as_ref().unwrap().text);
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn page_is_searched_selected_and_jumped_in() {
        let _one = one();
        let text = format!("[down](#the-end)\n\nfirst word\n\n{}## The end\n\nlast word\n{}", "filler\n\n".repeat(80), "\nmore\n".repeat(80));
        let f = written("e.md", text.as_bytes());
        let mut h = view(&f, (640.0, 420.0));
        // Of a text, where it is in the window.
        let shown = |h: &Harness<A>, s: &str| h.text_rects(s).iter().any(|r| r.min.y >= 0.0 && r.max.y < 420.0);
        let picked = |h: &mut Harness<A>| {
            let d = &mut h.app.0.page.as_mut().unwrap().doc;
            d.selection().map(|r| (r.start, d.plain_text()[r].to_string()))
        };
        assert!(!shown(&h, "The end"));
        let at = h.text_rects("down")[0].center();
        h.click(at);
        h.step();
        h.step();
        assert!(shown(&h, "The end") && !shown(&h, "first word"), "{:?}", h.texts());

        type_into_search(&mut h, "WORD");
        let first = picked(&mut h).expect("found");
        assert!(first.1 == "word" && shown(&h, "first word"), "{first:?}");
        h.named(NamedKey::Enter);
        h.step();
        h.step();
        assert!(picked(&mut h).unwrap().0 > first.0 && shown(&h, "last word"));
        h.named(NamedKey::Enter);
        h.step();
        h.step();
        assert_eq!(picked(&mut h), Some(first), "around the end");

        let r = h.text_rects("first word")[0];
        h.drag(pos(r.min.x - 2.0, r.center().y), pos(r.max.x + 2.0, r.center().y));
        h.step();
        assert_eq!(picked(&mut h).unwrap().1, "first word");
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn links_open_only_what_is_shown() {
        let _one = one();
        let target = written("c.txt", b"x");
        let program = written("c.exe", b"x");
        let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
        let f = written("c.md", format!("[text]({}) [prog]({})", name(&target), name(&program)).as_bytes());
        let mut h = view(&f, (640.0, 420.0));
        for (label, goes) in [("prog", None), ("text", Some(target.clone()))] {
            let at = h.text_rects(label)[0].center();
            h.click(at);
            h.step();
            assert_eq!(crate::FOLLOW.lock().unwrap().take(), goes, "{label}");
        }
        for f in [f, target, program] {
            let _ = std::fs::remove_file(f);
        }
    }

    /// `SC_DOCS=<list of files> SC_OUT=<folder>`: how each looks.
    #[test]
    #[ignore]
    fn pictures() {
        let out = PathBuf::from(std::env::var("SC_OUT").unwrap());
        for (i, l) in std::fs::read_to_string(std::env::var("SC_DOCS").unwrap()).unwrap().lines().enumerate() {
            view(Path::new(l), (760.0, 900.0)).save_png(&out.join(format!("{i}.png")));
        }
        sc_net::testing::shoot(&out, "settings", (760.0, 600.0), &mut |ui| {
            sc_api::Plugin::settings_ui(&crate::TextViewer, ui);
        });
    }
}
