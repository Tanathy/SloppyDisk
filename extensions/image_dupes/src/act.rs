//! What happens to the marked pictures: the window that sums it up first, and the work.

use crate::results::beside;
use crate::scan::lock;
use guirust::ui::Ui;
use sc_api::{look, tr, trf, JobProgress, JobWork, Pane};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What a marked picture is to the one that stays.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Lower,
    Duplicate,
    /// An exact copy under another name.
    Renamed,
    Higher,
    /// Marked by hand though it is no copy.
    Similar,
}

pub const CLASSES: [(Class, &str); 5] = [(Class::Lower, "dup_sum_lower"), (Class::Duplicate, "dup_sum_same"), (Class::Renamed, "dup_sum_renamed"), (Class::Higher, "dup_sum_higher"), (Class::Similar, "dup_sum_similar")];

/// What the summary was answered: go ahead or not, and with the renamed ones or not.
pub type Answer = Arc<Mutex<Option<(bool, bool)>>>;

pub struct Summary {
    /// By class, in the order of `CLASSES`: how many and their size.
    pub sums: [(usize, u64); 5],
    /// None: the recycle bin.
    pub to: Option<PathBuf>,
    pub renamed: bool,
    pub answer: Answer,
}

impl Summary {
    fn say(&self, go: bool) {
        *lock(&self.answer) = Some((go, self.renamed));
    }

    fn total(&self) -> (usize, u64) {
        self.sums.iter().zip(CLASSES).filter(|(_, c)| c.0 != Class::Renamed || self.renamed).fold((0, 0), |t, (s, _)| (t.0 + s.0, t.1 + s.1))
    }
}

/// Closed by its title bar: that is a no.
impl Drop for Summary {
    fn drop(&mut self) {
        if lock(&self.answer).is_none() {
            self.say(false);
        }
    }
}

/// A line with something on the left, and `n` with its size at the right edge.
fn sum_line(ui: &mut Ui, (n, bytes): (usize, u64), left: impl FnOnce(&mut Ui)) {
    look::line(ui, |ui| {
        ui.right_to_left(|ui| {
            ui.label_dim(format!("{}   {}", sc_api::grouped(n as u64), sc_api::fmt_size(bytes)));
            beside(ui, left);
        });
    });
}

impl Pane for Summary {
    fn title(&self) -> String {
        tr("dup_title").into()
    }
    fn size(&self) -> (f32, f32) {
        (460.0, 320.0)
    }
    fn ui(&mut self, ui: &mut Ui) {
        look::section(ui, tr("dup_marked"), |ui| {
            for ((class, key), sum) in CLASSES.into_iter().zip(self.sums) {
                if sum.0 > 0 {
                    sum_line(ui, sum, |ui| {
                        if class == Class::Renamed {
                            ui.checkbox(&mut self.renamed, tr(key));
                        } else {
                            ui.label(tr(key));
                        }
                    });
                }
            }
        });
        let to = self.to.as_ref().map_or(tr("dup_act_trash").into(), |d| d.to_string_lossy());
        look::section(ui, tr("dup_to"), |ui| look::full(ui, |ui| look::value(ui, &to)));
        let total = self.total();
        match look::buttons(ui, &[(&trf("dup_run_n", &[&sc_api::grouped(total.0 as u64), &sc_api::fmt_size(total.1)]), total.0 > 0), (tr("dup_cancel"), true)]) {
            Some(0) => self.say(true),
            Some(_) => self.say(false),
            None => {}
        }
    }
    fn closed(&self) -> bool {
        lock(&self.answer).is_some()
    }
}

/// How the work went. A file that fails does not stop the others.
#[derive(Default)]
pub struct Report {
    pub done: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
    pub finished: bool,
}

/// Marks the report finished also when the job was thrown away before it began.
struct End(Arc<Mutex<Report>>);

impl Drop for End {
    fn drop(&mut self) {
        lock(&self.0).finished = true;
        (sc_api::host().request_repaint)();
    }
}

/// Moves `files` into `to`, or to the recycle bin.
pub fn work(files: Vec<PathBuf>, to: Option<PathBuf>, report: Arc<Mutex<Report>>) -> JobWork {
    let end = End(report);
    Box::new(move |p| run(&files, to.as_deref(), &end.0, p))
}

fn run(files: &[PathBuf], to: Option<&Path>, report: &Mutex<Report>, p: &(dyn JobProgress + 'static)) -> io::Result<()> {
    p.set_total(files.len() as u64);
    let mut taken = false;
    for f in files {
        if p.cancelled() {
            break;
        }
        p.set_current(&f.to_string_lossy());
        let r = match to {
            Some(d) => move_to(f, d),
            None => (sc_api::host().trash)(f),
        };
        match r {
            Ok(()) => {
                taken = true;
                lock(report).done.push(f.clone());
            }
            Err(e) => lock(report).failed.push((f.clone(), e.to_string())),
        }
        p.advance(1);
    }
    if taken {
        (sc_api::host().notify)();
    }
    Ok(())
}

/// Into the folder; a taken name gets " (2)", " (3)"...
fn move_to(path: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut dst = to.join(format!("{stem}{ext}"));
    let mut n = 2;
    while dst.exists() {
        dst = to.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    if std::fs::rename(path, &dst).is_ok() {
        return Ok(());
    }
    // Another drive: a copy, then the original goes; what is half there does not stay.
    if let Err(e) = std::fs::copy(path, &dst).and_then(|_| std::fs::remove_file(path)) {
        let _ = std::fs::remove_file(&dst);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use guirust::testing::Harness;

    pub struct Quiet;
    impl JobProgress for Quiet {
        fn set_total(&self, _: u64) {}
        fn advance(&self, _: u64) {}
        fn cancelled(&self) -> bool {
            false
        }
        fn set_current(&self, _: &str) {}
    }

    #[test]
    fn a_taken_name_stays_and_a_failure_stops_nothing() {
        sc_net::testing::host();
        let d = std::env::temp_dir().join(format!("sc_image_dupes_move_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("x.png"), "1").unwrap();
        std::fs::write(b.join("x.png"), "2").unwrap();
        let to = d.join("Duplicates");
        let report = Arc::new(Mutex::new(Report::default()));
        let files = vec![a.join("x.png"), a.join("missing.png"), b.join("x.png")];
        work(files.clone(), Some(to.clone()), report.clone())(&Quiet).unwrap();
        assert_eq!(std::fs::read_to_string(to.join("x.png")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(to.join("x (2).png")).unwrap(), "2");
        assert!(!files[0].exists() && !files[2].exists());
        let r = lock(&report);
        assert!(r.finished);
        assert_eq!(r.done, [files[0].clone(), files[2].clone()]);
        assert_eq!(r.failed.iter().map(|f| &f.0).collect::<Vec<_>>(), [&files[1]]);
        drop(r);
        // A job that never began is over, too.
        let report = Arc::new(Mutex::new(Report::default()));
        drop(work(Vec::new(), None, report.clone()));
        assert!(lock(&report).finished);
        std::fs::remove_dir_all(&d).unwrap();
    }

    struct A(Summary);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(0.0, |ui| self.0.ui(ui));
        }
    }

    #[test]
    fn the_summary_is_answered_by_its_buttons_or_its_end() {
        sc_net::testing::host();
        let answer = Answer::default();
        let s = Summary { sums: [(3, 30), (2, 20), (4, 40), (0, 0), (0, 0)], to: None, renamed: true, answer: answer.clone() };
        let mut h = Harness::new(A(s), (460.0, 320.0));
        h.step();
        let run = |n: &str, b: &str| trf("dup_run_n", &[n, &sc_api::fmt_size(b.parse().unwrap())]);
        assert!(!h.text_rects(&run("9", "90")).is_empty() && h.text_rects(tr("dup_sum_higher")).is_empty(), "{:?}", h.texts());
        h.click(h.text_rects(tr("dup_sum_renamed"))[0].center());
        h.click(h.text_rects(&run("5", "50"))[0].center());
        assert_eq!(*lock(&answer), Some((true, false)));
        let answer = Answer::default();
        drop(Summary { sums: Default::default(), to: None, renamed: true, answer: answer.clone() });
        assert_eq!(*lock(&answer), Some((false, true)));
    }
}
