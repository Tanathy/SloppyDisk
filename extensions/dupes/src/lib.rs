//! Native extension (sc_api): duplicate pictures. Finds copies whatever their size,
//! format or noise, tells them from look-alikes whose content differs (the changed
//! part framed), finds cut-outs, and keeps the best of each group (most pixels).

mod compare;
mod scan;

use compare::Verdict;
use guirust::geom::{pos, vec2, Rect};
use guirust::image::Image;
use guirust::ui::{RichText, ScrollArea, Sense, Ui};
use sc_api::{tr, trf, Command, Ctx, JobProgress, Outcome, Pane, Plugin};
use scan::{Phase, State};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Dupes;

sc_api::export!(Dupes);

impl Plugin for Dupes {
    fn id(&self) -> &'static str {
        "dupes"
    }
    fn name(&self) -> String {
        tr("dup_name").into()
    }
    fn description(&self) -> String {
        tr("dup_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "dup_open", keys: "" }]
    }
    fn context_items(&self, targets: &[PathBuf]) -> Vec<usize> {
        if !targets.is_empty() && targets.iter().all(|t| t.is_dir()) { vec![0] } else { Vec::new() }
    }
    fn run(&self, _cmd: &str, ctx: &Ctx) -> Outcome {
        // Marked folders, else the panel's folder.
        let dirs: Vec<PathBuf> = ctx.selected.iter().filter(|p| p.is_dir()).cloned().collect();
        let roots = if dirs.is_empty() { vec![ctx.dir.to_path_buf()] } else { dirs };
        Outcome::Window(Box::new(View::new(roots)))
    }
}

/// Grouping strictness: largest hash distance, label.
const LEVELS: [(u32, &str); 3] = [(3, "dup_level_exact"), (8, "dup_level_close"), (14, "dup_level_loose")];

struct Row {
    m: scan::Member,
    img: Option<Arc<Image>>,
    marked: bool,
}

struct View {
    roots: Vec<PathBuf>,
    recursive: bool,
    crops: bool,
    level: usize,
    st: Option<Arc<State>>,
    groups: Vec<Vec<Row>>,
    out: Option<Outcome>,
    failed: usize,
    rules: Rules,
    /// 0: recycle bin, 1: move to `target`.
    action: usize,
    target: String,
    /// The answer of the open question window: include the renamed copies?
    asked: Option<Arc<Mutex<Option<bool>>>>,
}

/// What is marked on its own.
#[derive(Clone, Copy, PartialEq)]
struct Rules {
    smaller: bool,
    same: bool,
    ask_renamed: bool,
}

impl View {
    fn new(roots: Vec<PathBuf>) -> Self {
        let target = roots.first().map(|r| r.join("Duplicates").to_string_lossy().into_owned()).unwrap_or_default();
        let rules = Rules { smaller: true, same: true, ask_renamed: true };
        View { roots, recursive: true, crops: false, level: 1, st: None, groups: Vec::new(), out: None, failed: 0, rules, action: 0, target, asked: None }
    }

    fn phase(&self) -> Option<Phase> {
        self.st.as_ref().and_then(|s| *s.phase.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn running(&self) -> bool {
        self.st.is_some() && self.phase() != Some(Phase::Done)
    }

    fn start(&mut self) {
        let st = Arc::new(State::default());
        let o = scan::Opts { roots: self.roots.clone(), recursive: self.recursive, max_dist: LEVELS[self.level].0, crops: self.crops };
        let s2 = st.clone();
        std::thread::spawn(move || scan::run(o, s2));
        self.st = Some(st);
        self.groups.clear();
    }

    /// Takes the finished groups: copies are marked, look-alikes and cut-outs are not.
    fn collect(&mut self) {
        let Some(st) = &self.st else { return };
        let groups = std::mem::take(&mut *st.groups.lock().unwrap_or_else(|e| e.into_inner()));
        self.failed = st.failed.load(Ordering::Relaxed);
        self.groups = groups
            .into_iter()
            .map(|g| {
                g.members
                    .into_iter()
                    .map(|m| {
                        let img = m.thumb.as_ref().map(|(w, h, px)| Arc::new(Image::from_rgba(*w as usize, *h as usize, px)));
                        Row { m, img, marked: false }
                    })
                    .collect()
            })
            .collect();
        self.st = None;
        self.remark();
    }

    fn remark(&mut self) {
        let r = self.rules;
        for g in &mut self.groups {
            for x in g.iter_mut() {
                x.marked = match x.m.verdict {
                    Some(Verdict::Worse) => r.smaller,
                    Some(Verdict::Same) => r.same,
                    _ => false,
                };
            }
        }
    }

    /// Marked copies of the same size under another name than their original's.
    fn renamed(&self) -> Vec<PathBuf> {
        let mut v = Vec::new();
        for g in &self.groups {
            for x in g.iter().filter(|x| x.marked && matches!(x.m.verdict, Some(Verdict::Same))) {
                let o = &g[x.m.dup_of.unwrap_or(0)].m;
                if (o.w, o.h) == (x.m.w, x.m.h) && o.path.file_name() != x.m.path.file_name() {
                    v.push(x.m.path.clone());
                }
            }
        }
        v
    }

    fn run_action(&mut self) {
        let marked = self.marked();
        if marked.is_empty() {
            return;
        }
        let n = marked.len().to_string();
        self.out = Some(if self.action == 0 {
            Outcome::Job { label: trf("dup_job", &[&n]), open: None, work: Box::new(move |p| trash(&marked, p)) }
        } else {
            let to = PathBuf::from(self.target.trim());
            Outcome::Job { label: trf("dup_move_job", &[&n]), open: None, work: Box::new(move |p| move_to(&marked, &to, p)) }
        });
        for g in &mut self.groups {
            g.retain(|r| !r.marked);
        }
        self.groups.retain(|g| g.len() > 1);
    }

    /// Runs the action, first asking about renamed copies when the rules say so.
    fn act(&mut self) {
        let renamed = self.renamed();
        if !self.rules.ask_renamed || renamed.is_empty() {
            return self.run_action();
        }
        let answer = Arc::new(Mutex::new(None));
        self.asked = Some(answer.clone());
        self.out = Some(Outcome::Window(Box::new(Ask { files: renamed, answer, done: false })));
    }

    /// The question window answered: renamed copies stay marked or not, then the action runs.
    fn poll_answer(&mut self) {
        let Some(a) = &self.asked else { return };
        let Some(yes) = *a.lock().unwrap_or_else(|e| e.into_inner()) else { return };
        self.asked = None;
        if !yes {
            let renamed = self.renamed();
            self.groups.iter_mut().flatten().filter(|r| renamed.contains(&r.m.path)).for_each(|r| r.marked = false);
        }
        self.run_action();
    }

    fn marked(&self) -> Vec<PathBuf> {
        self.groups.iter().flatten().filter(|r| r.marked).map(|r| r.m.path.clone()).collect()
    }

    fn controls(&mut self, ui: &mut Ui) {
        let running = self.running();
        ui.form_section(tr("dup_where"));
        for r in &self.roots {
            ui.label_wrapped(&r.to_string_lossy());
        }
        ui.horizontal(|ui| {
            ui.set_enabled(!running);
            ui.checkbox(&mut self.recursive, tr("dup_subfolders"));
            ui.checkbox(&mut self.crops, tr("dup_crops"));
            let mut lv = self.level;
            ui.combo_box("dup_level", tr(LEVELS[lv].1), 200.0, |ui| {
                for (i, l) in LEVELS.iter().enumerate() {
                    ui.selectable_value(&mut lv, i, tr(l.1));
                }
            });
            self.level = lv;
        });
        ui.horizontal(|ui| {
            if running {
                if ui.button(tr("dup_stop")).clicked {
                    if let Some(st) = &self.st {
                        st.cancel.store(true, Ordering::Relaxed);
                    }
                    self.st = None;
                }
            } else if ui.button(tr("dup_start")).clicked {
                self.start();
            }
        });
    }

    fn progress(&self, ui: &mut Ui) {
        let Some(st) = &self.st else { return };
        let key = match self.phase() {
            Some(Phase::Listing) | None => "dup_listing",
            Some(Phase::Hashing) => "dup_hashing",
            Some(Phase::Crops) => "dup_searching_crops",
            Some(Phase::Comparing) | Some(Phase::Done) => "dup_comparing",
        };
        let (d, t) = (st.done.load(Ordering::Relaxed), st.total.load(Ordering::Relaxed));
        ui.label(tr(key));
        if self.phase() != Some(Phase::Listing) {
            ui.progress_bar(d as f32 / t.max(1) as f32, Some(&format!("{d} / {t}")));
        } else {
            ui.label_dim(trf("dup_found_files", &[&t.to_string()]));
        }
        ui.repaint_handle().request_after(Duration::from_millis(150));
    }

    fn results(&mut self, ui: &mut Ui) {
        let c = sc_api::palette();
        let marked = self.marked();
        let bytes: u64 = self.groups.iter().flatten().filter(|r| r.marked).map(|r| r.m.bytes).sum();
        ui.form_section(tr("dup_results"));
        if self.groups.is_empty() {
            ui.label(tr("dup_none"));
        } else {
            ui.label(trf("dup_summary", &[&self.groups.len().to_string(), &marked.len().to_string(), &(sc_api::host().fmt_size)(bytes)]));
        }
        if self.failed > 0 {
            ui.label_dim(trf("dup_failed", &[&self.failed.to_string()]));
        }
        ui.form_section(tr("dup_actions"));
        let before = self.rules;
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.rules.smaller, tr("dup_rule_smaller"));
            ui.checkbox(&mut self.rules.same, tr("dup_rule_same"));
            ui.checkbox(&mut self.rules.ask_renamed, tr("dup_rule_ask"));
        });
        if self.rules != before {
            self.remark();
        }
        ui.horizontal(|ui| {
            let mut a = self.action;
            let names = ["dup_act_trash", "dup_act_move"];
            ui.combo_box("dup_action", tr(names[a]), 200.0, |ui| {
                for (i, k) in names.iter().enumerate() {
                    ui.selectable_value(&mut a, i, tr(k));
                }
            });
            self.action = a;
            if a == 1 {
                ui.text_edit(&mut self.target);
            }
        });
        ui.horizontal(|ui| {
            ui.set_enabled(!marked.is_empty() && self.asked.is_none() && (self.action == 0 || !self.target.trim().is_empty()));
            if ui.button(tr("dup_run")).clicked {
                self.act();
            }
            if ui.button(tr("dup_unmark")).clicked {
                self.groups.iter_mut().flatten().for_each(|r| r.marked = false);
            }
        });
        let mut go = None;
        ScrollArea::vertical().id("dup_list").show(ui, |ui| {
            for (gi, g) in self.groups.iter_mut().enumerate() {
                ui.separator();
                let keep = &g[0].m;
                ui.label(RichText::new(trf("dup_group", &[&(gi + 1).to_string(), &format!("{} × {}", keep.w, keep.h)])).strong());
                // Cut-outs show where they come from on the kept picture.
                let crops: Vec<[f32; 4]> = g.iter().filter_map(|r| match r.m.verdict { Some(Verdict::Crop(a)) if a != [0.0, 0.0, 1.0, 1.0] => Some(a), _ => None }).collect();
                let names: Vec<String> = g.iter().map(|r| r.m.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
                for (ri, r) in g.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        if ri == 0 {
                            ui.add_space(22.0);
                        } else {
                            ui.checkbox(&mut r.marked, "");
                        }
                        let frames: Vec<[f32; 4]> = match &r.m.verdict {
                            None => crops.clone(),
                            Some(Verdict::Differs(a)) => vec![*a],
                            _ => Vec::new(),
                        };
                        thumb(ui, r.img.as_ref(), &frames, c.error);
                        ui.vertical(|ui| {
                            let name = r.m.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            ui.label(name.as_str());
                            let dir = r.m.path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                            ui.label_dim(dir.as_str());
                            ui.label(format!("{} × {}   {}", r.m.w, r.m.h, (sc_api::host().fmt_size)(r.m.bytes)));
                            let (text, col) = match &r.m.verdict {
                                None => (tr("dup_keep").to_string(), c.accent),
                                Some(Verdict::Same | Verdict::Worse) if r.m.dup_of.is_some_and(|k| k > 0) => {
                                    let of = names.get(r.m.dup_of.unwrap_or(0)).cloned().unwrap_or_default();
                                    (trf("dup_copy_of", &[&of]), c.text_dim)
                                }
                                Some(Verdict::Same) => (tr("dup_same").to_string(), c.text_dim),
                                Some(Verdict::Worse) => (tr("dup_worse").to_string(), c.text_dim),
                                Some(Verdict::Differs(_)) => (tr("dup_differs").to_string(), c.error),
                                Some(Verdict::Crop(_)) => (tr("dup_crop").to_string(), c.warn),
                            };
                            ui.label(RichText::new(text).color(col));
                            if ui.small_button(tr("dup_show")).clicked {
                                go = r.m.path.parent().map(Path::to_path_buf);
                            }
                        });
                    });
                }
            }
        });
        if let Some(d) = go {
            self.out = Some(Outcome::Navigate(d));
        }
    }
}

/// A thumbnail in a fixed square, with hairline frames around regions (0..1).
fn thumb(ui: &mut Ui, img: Option<&Arc<Image>>, frames: &[[f32; 4]], col: guirust::geom::Color) {
    const S: f32 = 96.0;
    let r = ui.allocate(vec2(S, S));
    let _ = ui.interact(r, ui.make_id(("dup_thumb", r.min.x as i32, r.min.y as i32)), Sense::HOVER);
    let Some(img) = img else { return };
    let k = S / img.w.max(img.h) as f32;
    let (w, h) = (img.w as f32 * k, img.h as f32 * k);
    let ir = Rect::from_min_size(pos(r.center().x - w / 2.0, r.center().y - h / 2.0), vec2(w, h));
    let p = ui.painter();
    p.image(ir, img, 255);
    for f in frames {
        let fr = Rect::from_min_max(pos(ir.left() + f[0] * w, ir.top() + f[1] * h), pos(ir.left() + f[2] * w, ir.top() + f[3] * h));
        p.stroke(fr, 0.0, 1.0, col);
    }
}

impl Pane for View {
    fn title(&self) -> String {
        tr("dup_title").into()
    }
    fn ui(&mut self, ui: &mut Ui) {
        if self.phase() == Some(Phase::Done) {
            self.collect();
        }
        self.poll_answer();
        self.controls(ui);
        if self.running() {
            self.progress(ui);
        } else {
            self.results(ui);
        }
    }
    fn busy(&self) -> bool {
        self.running()
    }
    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
}

/// Asks whether copies under another name go too.
struct Ask {
    files: Vec<PathBuf>,
    answer: Arc<Mutex<Option<bool>>>,
    done: bool,
}

impl Pane for Ask {
    fn title(&self) -> String {
        tr("dup_ask_title").into()
    }
    fn ui(&mut self, ui: &mut Ui) {
        ui.label_wrapped(&trf("dup_ask", &[&self.files.len().to_string()]));
        ScrollArea::vertical().id("dup_ask_list").max_height(240.0).show(ui, |ui| {
            for f in &self.files {
                ui.label_wrapped(&f.to_string_lossy());
            }
        });
        ui.horizontal(|ui| {
            let mut say = |yes| {
                *self.answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(yes);
                self.done = true;
            };
            if ui.button(tr("dup_ask_yes")).clicked {
                say(true);
            }
            if ui.button(tr("dup_ask_no")).clicked {
                say(false);
            }
        });
    }
    fn closed(&self) -> bool {
        self.done
    }
}

/// Into one folder; a taken name gets " (2)", " (3)"...
fn move_to(paths: &[PathBuf], to: &Path, p: &(dyn JobProgress + 'static)) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    p.set_total(paths.len().max(1) as u64);
    for path in paths {
        if p.cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("dup_cancelled")));
        }
        p.set_current(&path.to_string_lossy());
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let mut dst = to.join(format!("{stem}{ext}"));
        let mut n = 2;
        while dst.exists() {
            dst = to.join(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        // Another drive: rename fails, copy then remove.
        if std::fs::rename(path, &dst).is_err() {
            std::fs::copy(path, &dst)?;
            std::fs::remove_file(path)?;
        }
        p.advance(1);
    }
    (sc_api::host().notify)();
    Ok(())
}

/// To the recycle bin, one by one (progress and cancel per file).
fn trash(paths: &[PathBuf], p: &(dyn JobProgress + 'static)) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[repr(C)]
    struct ShFileOp {
        hwnd: isize,
        func: u32,
        from: *const u16,
        to: *const u16,
        flags: u16,
        aborted: i32,
        mappings: *mut std::ffi::c_void,
        title: *const u16,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHFileOperationW(op: *mut ShFileOp) -> i32;
    }
    const FO_DELETE: u32 = 3;
    // Undo (= recycle bin), no dialogs of its own: the job shows progress.
    const FLAGS: u16 = 0x40 | 0x10 | 0x4 | 0x400;
    p.set_total(paths.len().max(1) as u64);
    for path in paths {
        if p.cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, tr("dup_cancelled")));
        }
        p.set_current(&path.to_string_lossy());
        let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
        from.extend([0, 0]);
        let mut op = ShFileOp { hwnd: 0, func: FO_DELETE, from: from.as_ptr(), to: std::ptr::null(), flags: FLAGS, aborted: 0, mappings: std::ptr::null_mut(), title: std::ptr::null() };
        // SAFETY: `op` and the buffer it points to live for the whole call.
        let r = unsafe { SHFileOperationW(&mut op) };
        if r != 0 || op.aborted != 0 {
            return Err(std::io::Error::other(trf("dup_trash_failed", &[&path.to_string_lossy(), &format!("0x{r:X}")])));
        }
        p.advance(1);
    }
    (sc_api::host().notify)();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_host() {
        static HOST: sc_api::Host = sc_api::Host {
            tr: |k| k,
            palette: || unreachable!(),
            layout: || unreachable!(),
            fmt_size: |n| n.to_string(),
            notify: || {},
            request_repaint: || {},
            mapped_drives: Vec::new,
            config_file: |n| std::env::temp_dir().join(n),
        };
        sc_api::set_host(&HOST);
    }

    struct Quiet;
    impl JobProgress for Quiet {
        fn set_total(&self, _: u64) {}
        fn advance(&self, _: u64) {}
        fn cancelled(&self) -> bool {
            false
        }
        fn set_current(&self, _: &str) {}
    }

    #[test]
    fn move_keeps_both_of_a_taken_name() {
        test_host();
        let d = std::env::temp_dir().join("sc_dupes_move");
        let _ = std::fs::remove_dir_all(&d);
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("x.png"), "1").unwrap();
        std::fs::write(b.join("x.png"), "2").unwrap();
        let to = d.join("Duplicates");
        move_to(&[a.join("x.png"), b.join("x.png")], &to, &Quiet).unwrap();
        assert_eq!(std::fs::read_to_string(to.join("x.png")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(to.join("x (2).png")).unwrap(), "2");
        assert!(!a.join("x.png").exists() && !b.join("x.png").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn row(name: &str, w: u32, verdict: Option<Verdict>, dup_of: Option<usize>) -> Row {
        let m = scan::Member { path: PathBuf::from(name), w, h: w, bytes: 1, thumb: None, verdict, dup_of };
        Row { m, img: None, marked: false }
    }

    #[test]
    fn rules_mark_and_renamed_copies_are_asked() {
        test_host();
        let mut v = View::new(vec![PathBuf::from("C:/p")]);
        v.groups = vec![vec![
            row("C:/p/a.png", 800, None, None),
            row("C:/q/a.png", 800, Some(Verdict::Same), Some(0)),
            row("C:/p/b.png", 800, Some(Verdict::Same), Some(0)),
            row("C:/p/small.png", 200, Some(Verdict::Worse), Some(0)),
            row("C:/p/var.png", 800, Some(Verdict::Differs([0.0; 4])), None),
        ]];
        v.remark();
        let m: Vec<bool> = v.groups[0].iter().map(|r| r.marked).collect();
        assert_eq!(m, [false, true, true, true, false]);
        v.rules.smaller = false;
        v.remark();
        assert!(!v.groups[0][3].marked);
        assert_eq!(v.renamed(), [PathBuf::from("C:/p/b.png")]);

        // Asked, answered "leave them": only the same-named copy goes.
        v.act();
        assert!(matches!(v.take_outcome(), Some(Outcome::Window(_))));
        *v.asked.as_ref().unwrap().lock().unwrap() = Some(false);
        v.poll_answer();
        assert!(matches!(v.take_outcome(), Some(Outcome::Job { .. })));
        let left: Vec<String> = v.groups[0].iter().map(|r| r.m.path.to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["C:/p/a.png", "C:/p/b.png", "C:/p/small.png", "C:/p/var.png"]);
    }
}
