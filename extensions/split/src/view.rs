//! The window: how large the parts are, or what they make together, and where it goes.

use crate::parts::{self, Set};
use guirust::keyboard::{Key, NamedKey};
use guirust::ui::{TextEdit, Ui};
use sc_api::{fmt_size, grouped, look, tr, Outcome, Pane};
use sc_base::pick;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Offered sizes; others can be typed.
const SIZES: [&str; 8] = ["1.44 MB", "10 MB", "25 MB", "100 MB", "700 MB", "1 GB", "4095 MB", "4480 MB"];

enum What {
    Split { file: PathBuf, len: u64, size: String },
    Combine { set: Set, name: String },
}

pub struct View {
    what: What,
    dir: String,
    picking: Option<Arc<Mutex<Option<PathBuf>>>>,
    out: Option<Outcome>,
    closed: bool,
}

impl View {
    fn new(what: What, dir: &Path, beside: &Path) -> View {
        // The other panel may show something that is not a folder on a disk.
        let dir = if dir.is_dir() { dir } else { beside.parent().unwrap_or(dir) };
        View { what, dir: dir.to_string_lossy().into_owned(), picking: None, out: None, closed: false }
    }

    pub fn split(file: &Path, dir: &Path) -> View {
        let len = std::fs::metadata(file).map_or(0, |m| m.len());
        View::new(What::Split { file: file.into(), len, size: "100 MB".into() }, dir, file)
    }

    pub fn combine(set: Set, dir: &Path) -> View {
        let beside = set.parts[0].clone();
        View::new(What::Combine { name: set.name.clone(), set }, dir, &beside)
    }

    fn ready(&self) -> bool {
        Path::new(self.dir.trim()).is_dir()
            && match &self.what {
                What::Split { len, size, .. } => parts::size(size).is_some_and(|s| s < *len),
                What::Combine { name, .. } => !name.trim().is_empty() && !name.contains(['/', '\\']) && !Path::new(self.dir.trim()).join(name.trim()).exists(),
            }
    }

    fn go(&mut self) {
        let dir = PathBuf::from(self.dir.trim());
        self.out = Some(match &self.what {
            What::Split { file, size, .. } => {
                let (file, each) = (file.clone(), parts::size(size).unwrap_or(1));
                let label = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
                Outcome::Job { label, open: None, work: Box::new(move |p| parts::split(&file, &dir, each, p)) }
            }
            What::Combine { set, name } => {
                let (set, to) = (set.clone(), dir.join(name.trim()));
                Outcome::Job { label: name.trim().into(), open: None, work: Box::new(move |p| parts::combine(&set, &to, p)) }
            }
        });
    }
}

impl Pane for View {
    fn title(&self) -> String {
        tr(if matches!(self.what, What::Split { .. }) { "sp_split" } else { "sp_combine" }).into()
    }
    fn size(&self) -> (f32, f32) {
        (560.0, 256.0)
    }
    fn closed(&self) -> bool {
        self.closed && self.out.is_none()
    }
    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
    fn ui(&mut self, ui: &mut Ui) {
        if let Some(d) = self.picking.as_ref().and_then(|p| p.lock().unwrap_or_else(|e| e.into_inner()).take()) {
            (self.dir, self.picking) = (d.to_string_lossy().into_owned(), None);
        }
        look::card(ui, |ui| {
            match &mut self.what {
                What::Split { file, len, size } => {
                    look::row(ui, tr("sp_file"), |ui| look::value(ui, &file.file_name().unwrap_or_default().to_string_lossy()));
                    look::row(ui, tr("sp_size"), |ui| look::value(ui, &fmt_size(*len)));
                    look::row(ui, tr("sp_each"), |ui| {
                        let w = ui.available_width();
                        let sizes: Vec<String> = SIZES.iter().map(|s| s.to_string()).collect();
                        TextEdit::new(size).id(ui.make_id("sp_ui_each")).width(w).history(&sizes).show(ui);
                    });
                    let n = parts::size(size).map_or(String::new(), |s| grouped(len.div_ceil(s).max(1)));
                    look::row(ui, tr("sp_parts"), |ui| look::value(ui, &n));
                }
                What::Combine { set, name } => {
                    look::row(ui, tr("sp_parts"), |ui| look::value(ui, &grouped(set.parts.len() as u64)));
                    look::row(ui, tr("sp_size"), |ui| look::value(ui, &fmt_size(set.size)));
                    look::row(ui, tr("sp_check"), |ui| look::value(ui, set.told.crc.map_or(tr("sp_no_check").to_string(), |c| format!("CRC-32 {c:08X}")).as_str()));
                    look::row(ui, tr("sp_file"), |ui| {
                        let w = ui.available_width();
                        TextEdit::new(name).id(ui.make_id("sp_ui_name")).width(w).show(ui);
                    });
                }
            }
            look::row(ui, tr("sp_to"), |ui| {
                ui.right_to_left(|ui| {
                    if pick::available() && ui.button(tr("sp_browse")).clicked {
                        let answer = Arc::new(Mutex::new(None));
                        pick::folder(Path::new(self.dir.trim()), answer.clone(), sc_api::host().request_repaint);
                        self.picking = Some(answer);
                    }
                    let w = ui.available_width();
                    TextEdit::new(&mut self.dir).id(ui.make_id("sp_ui_dir")).width(w).show(ui);
                });
            });
        });
        let enter = ui.input().key_pressed(&Key::Named(NamedKey::Enter));
        let esc = ui.input().key_pressed(&Key::Named(NamedKey::Escape));
        let ready = self.ready();
        let b = look::buttons(ui, &[(tr(if matches!(self.what, What::Split { .. }) { "sp_do_split" } else { "sp_do_combine" }), ready), (tr("sp_cancel"), true)]);
        if ready && (enter || b == Some(0)) {
            self.go();
            self.closed = true;
        } else if esc || b == Some(1) {
            self.closed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parts::tests::{folder, go};
    use guirust::geom::vec2;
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

    fn press(h: &mut Harness<A>, text: &str) {
        let at = h.text_rects(text).last().unwrap_or_else(|| panic!("{text}: {:?}", h.texts())).center();
        h.click(at);
        h.step();
    }

    fn work(h: &mut Harness<A>) {
        assert!(!h.app.0.closed(), "the job goes out first");
        let Some(Outcome::Job { work, .. }) = h.app.0.take_outcome() else { panic!("no job") };
        assert!(h.app.0.closed());
        work(&go()).unwrap();
    }

    #[test]
    fn by_hand() {
        sc_net::testing::host();
        let d = folder("hand");
        std::fs::write(d.join("a.bin"), vec![1; 5000]).unwrap();
        let mut h = Harness::new(A(View::split(&d.join("a.bin"), &d.join("to"))), (560.0, 320.0));
        h.step();
        // Smaller than a part: nothing to cut.
        press(&mut h, tr("sp_do_split"));
        assert!(h.app.0.take_outcome().is_none());
        if let What::Split { size, .. } = &mut h.app.0.what {
            *size = "2 KB".into();
        }
        h.step();
        assert!(h.texts().iter().any(|t| t == "3"), "{:?}", h.texts());
        if let Some(p) = std::env::var_os("SC_PICTURES") {
            h.save_png(&PathBuf::from(p).join("split.png"));
        }
        press(&mut h, tr("sp_do_split"));
        work(&mut h);

        let set = parts::find(&d.join("to/a.bin.002")).unwrap();
        let mut h = Harness::new(A(View::combine(set, &d)), (560.0, 320.0));
        h.step();
        press(&mut h, tr("sp_do_combine"));
        assert!(h.app.0.take_outcome().is_none(), "the file is there");
        h.app.0.dir = d.join("to").to_string_lossy().into_owned();
        h.named(NamedKey::Enter);
        work(&mut h);
        assert_eq!(std::fs::read(d.join("to/a.bin")).unwrap(), vec![1; 5000]);
        std::fs::remove_dir_all(d).unwrap();
    }
}
