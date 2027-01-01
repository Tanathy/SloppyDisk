//! The window: the files with their sums, and whether they are right.

use crate::list::{self, Line};
use crate::sums::{self, Item, Kind, Run};
use guirust::ui::{Cell, Column, RichText, Selection, Table, TextEdit, Ui};
use sc_api::{fmt_size, grouped, look, tr, trf, Pane};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What is asked before sums are made.
struct Make {
    sources: Vec<PathBuf>,
    base: PathBuf,
    file: String,
    /// A list beside each file instead of one for all.
    each: bool,
}

#[derive(Default)]
pub struct View {
    make: Option<Make>,
    lists: Vec<PathBuf>,
    kind: Kind,
    /// Filled by the thread that walks the folders or reads the lists.
    found: Arc<Mutex<Option<Vec<Item>>>>,
    items: Vec<Item>,
    run: Option<Arc<Run>>,
    started: bool,
    /// A sum to compare with, when there is one file.
    expected: String,
    only_bad: bool,
    sel: Selection,
    told: Option<String>,
    saved: bool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl View {
    pub fn create(sources: Vec<PathBuf>, dir: &Path) -> View {
        // Marked in a branch or a list of finds: named from the folder they share.
        let base = if sources.iter().all(|s| s.starts_with(dir)) { dir.to_path_buf() } else { sources[0].parent().unwrap_or(dir).to_path_buf() };
        let name = match &sources[..] {
            [one] => one.file_name(),
            _ => base.file_name(),
        };
        let name = name.map_or_else(|| "checksums".into(), |n| n.to_string_lossy().into_owned());
        let mut v = View::default();
        v.make = Some(Make { file: base.join(format!("{name}.{}", v.kind.ext())).to_string_lossy().into_owned(), sources, base, each: false });
        v
    }

    pub fn verify(lists: Vec<PathBuf>) -> View {
        let mut v = View::default();
        v.lists = lists;
        v.start();
        v
    }

    fn start(&mut self) {
        self.stop();
        (self.items, self.told, self.saved, self.started, self.only_bad) = (Vec::new(), None, false, true, false);
        self.sel.clear();
        let run = Arc::new(Run::default());
        self.run = Some(run.clone());
        self.found = Arc::default();
        let (found, kind, lists) = (self.found.clone(), self.kind, self.lists.clone());
        let make = self.make.as_ref().map(|m| (m.sources.clone(), m.base.clone()));
        std::thread::spawn(move || {
            let items: Vec<Item> = match make {
                Some((sources, base)) => sums::files(&sources, &base).into_iter().map(|(path, name)| Item { path, name, kind, want: None }).collect(),
                None => {
                    let of = |f: &PathBuf| {
                        let dir = f.parent().unwrap_or(Path::new("")).to_path_buf();
                        list::read(&std::fs::read(f).unwrap_or_default()).into_iter().map(move |l| Item { path: list::place(&dir, &l.name), name: l.name, kind: l.kind, want: Some(l.sum) })
                    };
                    lists.iter().flat_map(of).collect()
                }
            };
            *lock(&found) = Some(items.clone());
            sums::run(&items, &run);
            (sc_api::host().request_repaint)();
        });
    }

    fn stop(&mut self) {
        if let Some(r) = self.run.take() {
            r.cancel.store(true, Relaxed);
        }
    }

    fn busy_now(&self) -> bool {
        self.run.as_ref().is_some_and(|r| !r.finished.load(Relaxed))
    }

    /// The sums of the items taken over so far; the thread may be ahead of them.
    fn results(&self) -> Vec<Result<String, String>> {
        self.run.as_ref().map(|r| lock(&r.done).iter().take(self.items.len()).cloned().collect()).unwrap_or_default()
    }

    /// Whether item `k` is right; None: there is nothing to compare it with.
    fn right(&self, k: usize, r: &Result<String, String>) -> Option<bool> {
        let typed = self.expected.trim().to_lowercase();
        let want = self.items[k].want.as_ref().or(Some(&typed).filter(|t| self.items.len() == 1 && !t.is_empty()));
        match r {
            Ok(s) => want.map(|w| w == s),
            Err(_) => Some(false),
        }
    }

    fn save(&mut self) {
        let Some(m) = &self.make else { return };
        let done = self.results();
        let lines: Vec<(&Item, Line)> = self.items.iter().zip(&done).filter_map(|(i, r)| Some((i, Line { name: i.name.clone(), sum: r.clone().ok()?, kind: i.kind }))).collect();
        let put = |p: &Path, lines: &[Line]| std::fs::write(p, list::write(lines)).map_err(|e| format!("{}: {e}", p.display()));
        let r = if m.each {
            lines.iter().try_for_each(|(i, l)| {
                let name = i.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                put(&PathBuf::from(format!("{}.{}", i.path.display(), i.kind.ext())), &[Line { name, ..l.clone() }])
            })
        } else {
            let file = m.base.join(m.file.trim());
            put(&file, &lines.into_iter().map(|l| l.1).collect::<Vec<_>>())
        };
        self.saved = r.is_ok();
        self.told = Some(r.err().unwrap_or_else(|| tr("cs_saved").into()));
        (sc_api::host().notify)();
    }

    fn form(&mut self, ui: &mut Ui) {
        let Some(m) = &mut self.make else { return };
        let (before, one) = (self.kind, self.items.len() == 1);
        let busy = self.run.as_ref().is_some_and(|r| !r.finished.load(Relaxed));
        look::card(ui, |ui| {
            look::row(ui, tr("cs_kind"), |ui| {
                let w = ui.available_width();
                let kind = &mut self.kind;
                ui.combo_box("cs_ui_kind", kind.name(), w, |ui| {
                    for k in Kind::ALL.into_iter().filter(|_| !busy) {
                        ui.selectable_value(kind, k, k.name());
                    }
                });
            });
            if !m.each {
                look::row(ui, tr("cs_file"), |ui| {
                    let w = ui.available_width();
                    TextEdit::new(&mut m.file).id(ui.make_id("cs_ui_file")).width(w).show(ui);
                });
            }
            look::line(ui, |ui| ui.checkbox(&mut m.each, tr("cs_each")));
            if one {
                look::row(ui, tr("cs_expected"), |ui| {
                    let w = ui.available_width();
                    TextEdit::new(&mut self.expected).id(ui.make_id("cs_ui_expected")).width(w).show(ui);
                });
            }
        });
        if self.kind != before {
            let ends = format!(".{}", before.ext());
            if let Some(f) = m.file.strip_suffix(&ends) {
                m.file = format!("{f}.{}", self.kind.ext());
            }
            if self.started {
                self.start();
            }
        }
    }

    fn table(&mut self, ui: &mut Ui) {
        let done = self.results();
        let judged: Vec<Option<bool>> = done.iter().enumerate().map(|(k, r)| self.right(k, r)).collect();
        let rows: Vec<usize> = (0..self.items.len()).filter(|k| !self.only_bad || judged.get(*k) == Some(&Some(false))).collect();
        let digits = self.items.iter().map(|i| i.kind.digits()).max().unwrap_or(self.kind.digits());
        let sum_w = look::column_width(ui, &["0".repeat(digits).as_str()], 90.0);
        let state_w = look::column_width(ui, &[tr("cs_ok"), tr("cs_wrong"), tr("cs_missing")], 90.0);
        let columns = [Column::new(tr("cs_name_col"), 240.0).stretch().min(160.0).fixed_order(), Column::new(tr("cs_sum"), sum_w).fixed_order(), Column::new("", state_w).fixed_order()];
        let (dim, warn) = (ui.style().text_dim, sc_api::palette().warn);
        let items = &self.items;
        let cells = |r: usize| -> Vec<Cell> {
            let k = rows[r];
            let i = &items[k];
            let (sum, state) = match done.get(k) {
                None => (i.want.clone().unwrap_or_default(), RichText::new("")),
                Some(Err(e)) if i.path.exists() => (e.clone(), RichText::new(tr("cs_wrong")).color(warn)),
                Some(Err(_)) => (String::new(), RichText::new(tr("cs_missing")).color(warn)),
                Some(Ok(s)) => (s.clone(), match judged[k] {
                    None => RichText::new(""),
                    Some(true) => RichText::new(tr("cs_ok")),
                    Some(false) => RichText::new(tr("cs_wrong")).color(warn),
                }),
            };
            let sum = RichText::new(sum);
            vec![i.name.as_str().into(), Cell::Text(if done.get(k).is_some() { sum } else { sum.color(dim) }), Cell::Text(state)]
        };
        let out = Table::new(format!("cs_ui_list{digits}").as_str(), &columns).inset(look::INSET).multi_select(&mut self.sel).show(ui, rows.len(), |_| false, cells);
        let mut at = None;
        if let Some(r) = out.secondary_clicked {
            if !self.sel.contains(r) {
                self.sel.click(r, false, false);
            }
            at = ui.input().pointer;
        }
        let mut copy = false;
        ui.context_menu("cs_ui_menu", at, |ui| copy = ui.menu_item(tr("cs_copy"), "Ctrl+C").clicked);
        copy |= !ui.memory().wants_keyboard() && ui.input().keys.iter().any(|k| k.mods.ctrl && matches!(&k.key, guirust::keyboard::Key::Character(c) if c.eq_ignore_ascii_case("c")));
        if copy {
            let t: Vec<&str> = self.sel.rows().into_iter().filter_map(|r| done.get(*rows.get(r)?)?.as_deref().ok()).collect();
            if !t.is_empty() {
                ui.memory().clipboard_set(&t.join("\n"));
            }
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Pane for View {
    fn title(&self) -> String {
        tr(if self.make.is_some() { "cs_create" } else { "cs_verify" }).into()
    }
    fn size(&self) -> (f32, f32) {
        (900.0, 560.0)
    }
    fn busy(&self) -> bool {
        self.busy_now()
    }
    fn ui(&mut self, ui: &mut Ui) {
        // Asked first: once it is over, the items are surely there to be taken.
        let busy = self.busy_now();
        if let Some(i) = lock(&self.found).take() {
            self.items = i;
        }
        self.form(ui);
        let done = self.results();
        if let Some(r) = self.run.as_ref().filter(|_| busy) {
            ui.repaint_handle().request_after(Duration::from_millis(150));
            let (read, total) = (r.read.load(Relaxed), r.total.load(Relaxed));
            look::strip(ui, |ui| ui.progress_bar(read as f32 / total.max(1) as f32, Some(&format!("{} / {}", fmt_size(read), fmt_size(total)))));
        } else if self.started {
            let bad = done.iter().enumerate().filter(|(k, r)| self.right(*k, r) == Some(false)).count();
            let text = match &self.told {
                Some(t) => t.clone(),
                None if self.items.is_empty() => tr("cs_none").into(),
                None if bad > 0 => trf("cs_bad", &[&grouped(bad as u64), &grouped(self.items.len() as u64)]),
                None if self.make.is_none() => trf("cs_all_right", &[&grouped(self.items.len() as u64)]),
                None => String::new(),
            };
            if !text.is_empty() {
                look::strip(ui, |ui| {
                    ui.label_wrapped(&text);
                    if bad > 0 && self.make.is_none() {
                        ui.checkbox(&mut self.only_bad, tr("cs_only_bad"));
                    }
                });
            }
        }
        let mut area = ui.available_rect();
        area.max.y = (area.max.y - look::footer_height(ui)).max(area.min.y + 80.0);
        ui.scope_at(area, "cs_ui_area", |ui| look::card_fill(ui, 0.0, 0.0, |ui| self.table(ui)));
        ui.allocate(area.size());
        look::follow(ui);
        if busy {
            if look::buttons(ui, &[(tr("cs_cancel"), true)]).is_some() {
                self.stop();
                self.started = false;
            }
        } else if self.make.is_some() {
            let some = done.iter().any(Result::is_ok);
            match look::buttons(ui, &[(tr("cs_save"), some && !self.saved), (tr("cs_start"), !self.started)]) {
                Some(0) => self.save(),
                Some(_) => self.start(),
                None => {}
            }
        } else if look::buttons(ui, &[(tr("cs_again"), true)]).is_some() {
            self.start();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guirust::geom::{vec2, Pos};
    use guirust::testing::Harness;

    struct A(View);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.style().spacing = vec2(6.0, 6.0);
            fr.style().control_gap = Some(1.0);
            fr.style().tile_gap = 1.0;
            fr.central_panel(1.0, |ui| self.0.ui(ui));
        }
    }

    fn on(h: &Harness<A>, text: &str) -> Pos {
        h.text_rects(text).last().unwrap_or_else(|| panic!("{text}: {:?}", h.texts())).center()
    }

    fn settle(h: &mut Harness<A>) {
        for _ in 0..300 {
            h.step();
            if h.app.0.run.as_ref().is_none_or(|r| r.finished.load(Relaxed)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        h.step();
    }

    fn has(h: &Harness<A>, t: &str) -> usize {
        h.texts().iter().filter(|x| *x == t).count()
    }

    #[test]
    fn made_saved_and_checked() {
        sc_net::testing::host();
        let dir = std::env::temp_dir().join(format!("sc_checksum_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for (f, t) in [("a.txt", "123456789"), ("sub/b.txt", "b"), ("sub/c.txt", "c")] {
            std::fs::write(dir.join(f), t).unwrap();
        }
        let mut h = Harness::new(A(View::create(vec![dir.join("a.txt"), dir.join("sub")], &dir)), (900.0, 560.0));
        h.app.0.kind = Kind::Crc32;
        h.app.0.make.as_mut().unwrap().file = "all.sfv".into();
        h.step();
        h.click(on(&h, tr("cs_start")));
        settle(&mut h);
        assert_eq!((has(&h, "cbf43926"), has(&h, "sub/b.txt")), (1, 1));
        h.click(on(&h, tr("cs_save")));
        h.step();
        let sfv = std::fs::read_to_string(dir.join("all.sfv")).unwrap();
        assert!(sfv.starts_with("a.txt CBF43926") && sfv.lines().count() == 3, "{sfv}");

        std::fs::write(dir.join("sub/b.txt"), "B").unwrap();
        std::fs::remove_file(dir.join("sub/c.txt")).unwrap();
        let mut h = Harness::new(A(View::verify(list::lists_for(&[dir.join("all.sfv")]))), (900.0, 560.0));
        settle(&mut h);
        assert_eq!([has(&h, tr("cs_ok")), has(&h, tr("cs_wrong")), has(&h, tr("cs_missing"))], [1, 1, 1], "{:?}", h.texts());
        h.click(on(&h, tr("cs_only_bad")));
        h.step();
        h.step();
        assert_eq!(has(&h, tr("cs_ok")), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_file_against_a_sum() {
        sc_net::testing::host();
        let f = std::env::temp_dir().join(format!("sc_checksum_one_{}.bin", std::process::id()));
        std::fs::write(&f, "123456789").unwrap();
        let mut h = Harness::new(A(View::create(vec![f.clone()], f.parent().unwrap())), (900.0, 560.0));
        h.app.0.start();
        settle(&mut h);
        h.app.0.expected = " 15E2B0D3C33891EBB0F1EF609EC419420C20E320CE94C65FBC8C3312448EB225 ".into();
        h.step();
        assert_eq!(has(&h, tr("cs_ok")), 1);
        if let Some(d) = std::env::var_os("SC_PICTURES") {
            h.save_png(&PathBuf::from(d).join("checksum.png"));
        }
        h.app.0.expected = "15".into();
        h.step();
        assert_eq!(has(&h, tr("cs_wrong")), 1);
        // Beside the file, and found from it.
        h.app.0.make.as_mut().unwrap().each = true;
        h.app.0.save();
        let list = list::lists_for(std::slice::from_ref(&f));
        assert_eq!(list, [PathBuf::from(format!("{}.sha256", f.display()))]);
        std::fs::remove_file(&list[0]).unwrap();
        std::fs::remove_file(&f).unwrap();
    }
}
