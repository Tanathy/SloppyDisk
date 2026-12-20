//! Properties of remote files and folders over SSH (SFTP, SCP): owner, group,
//! permissions (also recursively), the size of a folder, a checksum made by the server.

use crate::pool::{self, Attrs, Change};
use guirust::ui::{TextEdit, Ui};
use sc_api::{tr, trf, Outcome, Pane};
use std::sync::{Arc, Mutex};

const ALGS: [&str; 4] = ["sha256", "md5", "sha1", "sha512"];
const LABEL_W: f32 = 110.0;

/// What the worker threads bring: None = not asked or still running.
#[derive(Default)]
struct Shared {
    attrs: Option<Result<Attrs, String>>,
    size: Option<Result<u64, String>>,
    sizing: bool,
    sum: Option<Result<String, String>>,
    summing: bool,
}

pub struct Props {
    conn: String,
    /// Absolute paths on the server.
    paths: Vec<String>,
    shared: Arc<Mutex<Shared>>,
    /// As loaded: only what differs is changed.
    orig: Option<Attrs>,
    owner: String,
    group: String,
    mode: u32,
    octal: String,
    recursive: bool,
    add_x: bool,
    alg: usize,
    done: bool,
    out: Option<Outcome>,
}

/// Runs `f` on a session of `conn` on a thread; the result goes through `put`.
fn work<T: Send + 'static>(conn: &str, shared: &Arc<Mutex<Shared>>, f: impl Fn(&mut dyn pool::Session) -> std::io::Result<T> + Send + 'static, put: impl FnOnce(&mut Shared, Result<T, String>) + Send + 'static) {
    let (conn, shared) = (conn.to_string(), shared.clone());
    std::thread::spawn(move || {
        let r = pool::pool(&conn).and_then(|p| p.call(&f)).map_err(|e| e.to_string());
        put(&mut shared.lock().unwrap_or_else(|e| e.into_inner()), r);
        (sc_api::host().request_repaint)();
    });
}

/// "0755" or "755" → bits; None: not an octal mode.
pub fn parse_octal(s: &str) -> Option<u32> {
    let s = s.trim();
    (!s.is_empty() && s.len() <= 4).then(|| u32::from_str_radix(s, 8).ok()).flatten()
}

impl Props {
    pub fn new(conn: String, paths: Vec<String>) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let first = paths[0].clone();
        work(&conn, &shared, move |s| s.attrs(&first), |sh, r| sh.attrs = Some(r));
        Props { conn, paths, shared, orig: None, owner: String::new(), group: String::new(), mode: 0, octal: String::new(), recursive: false, add_x: false, alg: 0, done: false, out: None }
    }

    /// The change OK makes: only what was edited (a recursive run sets the mode everywhere).
    fn change(&self) -> Change {
        let o = self.orig.clone().unwrap_or_default();
        let diff = |new: &str, old: &str| (new.trim() != old && !new.trim().is_empty()).then(|| new.trim().to_string());
        Change {
            mode: (self.mode != o.mode || self.recursive).then_some(self.mode),
            owner: diff(&self.owner, &o.owner),
            group: diff(&self.group, &o.group),
            recursive: self.recursive,
            add_x: self.recursive && self.add_x,
        }
    }

    fn apply(&mut self) {
        let ch = self.change();
        if ch.mode.is_some() || ch.owner.is_some() || ch.group.is_some() {
            let (conn, paths) = (self.conn.clone(), self.paths.clone());
            let label = trf("rm_p_job", &[&paths.len().to_string()]);
            self.out = Some(Outcome::Job {
                label,
                open: None,
                work: Box::new(move |p| {
                    p.set_total(paths.len() as u64);
                    let pool = pool::pool(&conn)?;
                    for path in &paths {
                        if p.cancelled() {
                            break;
                        }
                        p.set_current(path);
                        pool.call(|s| s.set_attrs(path, &ch))?;
                        p.advance(1);
                    }
                    crate::forget(&conn);
                    (sc_api::host().notify)();
                    Ok(())
                }),
            });
        }
        self.done = true;
    }

    fn mode_ui(&mut self, ui: &mut Ui) {
        let before = self.mode;
        ui.grid("rm_p_bits", |ui| {
            let rows = [("rm_p_owner_bits", 6, 0o4000, "rm_p_setuid"), ("rm_p_group_bits", 3, 0o2000, "rm_p_setgid"), ("rm_p_other_bits", 0, 0o1000, "rm_p_sticky")];
            for (label, shift, special, special_label) in rows {
                ui.label_dim(tr(label));
                for (bit, name) in [(4u32, "R"), (2, "W"), (1, "X"), (special, tr(special_label))] {
                    let mask = if bit == special { special } else { bit << shift };
                    let mut on = self.mode & mask != 0;
                    if ui.checkbox(&mut on, name).changed {
                        self.mode = if on { self.mode | mask } else { self.mode & !mask };
                    }
                }
                ui.end_row();
            }
        });
        if self.mode != before {
            self.octal = format!("{:04o}", self.mode);
        }
        ui.form_row(tr("rm_p_octal"), LABEL_W, |ui| {
            if TextEdit::new(&mut self.octal).width(70.0).show(ui).changed {
                if let Some(m) = parse_octal(&self.octal) {
                    self.mode = m;
                }
            }
        });
    }
}

impl Pane for Props {
    fn title(&self) -> String {
        tr("rm_props").into()
    }

    fn closed(&self) -> bool {
        self.done
    }

    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }

    fn ui(&mut self, ui: &mut Ui) {
        let c = sc_api::palette();
        let (dir, name) = crate::util::split(&self.paths[0]);
        let title = if self.paths.len() == 1 { name.to_string() } else { trf("rm_p_items", &[&self.paths.len().to_string()]) };
        ui.label_wrapped(&title);
        ui.form_row(tr("rm_p_location"), LABEL_W, |ui| ui.label_wrapped(&format!("{}:{dir}", self.conn)));
        let (attrs, size, sizing, sum, summing) = {
            let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (s.attrs.clone(), s.size.clone(), s.sizing, s.sum.clone(), s.summing)
        };
        let a = match attrs {
            None => {
                ui.label_dim(tr("rm_p_loading"));
                return;
            }
            Some(Err(e)) => {
                ui.label_wrapped_color(&e, c.error);
                if ui.button(tr("rm_p_close")).clicked {
                    self.done = true;
                }
                return;
            }
            Some(Ok(a)) => a,
        };
        if self.orig.is_none() {
            (self.owner, self.group, self.mode, self.octal) = (a.owner.clone(), a.group.clone(), a.mode, format!("{:04o}", a.mode));
            self.orig = Some(a.clone());
        }
        let one_file = self.paths.len() == 1 && !a.is_dir;
        ui.form_row(tr("rm_p_size"), LABEL_W, |ui| {
            ui.horizontal(|ui| match (&size, one_file) {
                (_, true) => {
                    ui.label((sc_api::host().fmt_size)(a.size));
                }
                (Some(Ok(n)), _) => {
                    ui.label((sc_api::host().fmt_size)(*n));
                }
                (other, _) => {
                    if let Some(Err(e)) = other {
                        ui.label_wrapped_color(e, c.error);
                    }
                    ui.set_enabled(!sizing);
                    if ui.button(tr("rm_p_calculate")).clicked {
                        let paths = self.paths.clone();
                        self.shared.lock().unwrap_or_else(|e| e.into_inner()).sizing = true;
                        work(&self.conn, &self.shared, move |s| paths.iter().try_fold(0u64, |sum, p| Ok(sum + s.tree_size(p)?)), |sh, r| (sh.size, sh.sizing) = (Some(r), false));
                    }
                    ui.set_enabled(true);
                }
            });
        });
        ui.form_section(tr("rm_p_sec_owner"));
        for (label, text) in [("rm_p_owner", &mut self.owner), ("rm_p_group", &mut self.group)] {
            ui.form_row(tr(label), LABEL_W, |ui| {
                let w = ui.available_width();
                TextEdit::new(text).id(ui.make_id(("rm_p", label))).width(w).show(ui);
            });
        }
        ui.form_section(tr("rm_p_sec_perm"));
        self.mode_ui(ui);
        if a.is_dir || self.paths.len() > 1 {
            ui.checkbox(&mut self.recursive, tr("rm_p_recursive"));
            ui.set_enabled(self.recursive);
            ui.checkbox(&mut self.add_x, tr("rm_p_add_x"));
            ui.set_enabled(true);
        }
        if one_file {
            ui.form_section(tr("rm_p_sec_sum"));
            ui.horizontal(|ui| {
                let mut alg = self.alg;
                ui.combo_box("rm_p_alg", &ALGS[alg].to_uppercase(), 110.0, |ui| {
                    for (i, n) in ALGS.iter().enumerate() {
                        ui.selectable_value(&mut alg, i, n.to_uppercase());
                    }
                });
                self.alg = alg;
                ui.set_enabled(!summing);
                if ui.button(tr("rm_p_calculate")).clicked {
                    let (path, alg) = (self.paths[0].clone(), ALGS[self.alg]);
                    {
                        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                        (s.summing, s.sum) = (true, None);
                    }
                    work(&self.conn, &self.shared, move |s| s.checksum(&path, alg), |sh, r| (sh.sum, sh.summing) = (Some(r), false));
                }
                ui.set_enabled(true);
            });
            match sum {
                Some(Ok(mut h)) => {
                    // A field: the digest can be selected and copied.
                    let w = ui.available_width();
                    TextEdit::new(&mut h).id(ui.make_id("rm_p_sum")).width(w).show(ui);
                }
                Some(Err(e)) => ui.label_wrapped_color(&e, c.error),
                None => {}
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(tr("ok")).clicked {
                self.apply();
            }
            if ui.button(tr("cancel")).clicked {
                self.done = true;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_changed_is_set() {
        assert_eq!(parse_octal("0755"), Some(0o755));
        assert_eq!(parse_octal("1777"), Some(0o1777));
        assert_eq!(parse_octal("9"), None);
        let orig = Attrs { owner: "me".into(), group: "grp".into(), mode: 0o644, size: 1, is_dir: false };
        let mut p = Props { conn: String::new(), paths: vec!["/a".into()], shared: Default::default(), orig: Some(orig), owner: "me".into(), group: "www".into(), mode: 0o644, octal: String::new(), recursive: false, add_x: true, alg: 0, done: false, out: None };
        let ch = p.change();
        assert_eq!((ch.mode, ch.owner, ch.group.as_deref(), ch.add_x), (None, None, Some("www"), false));
        p.recursive = true;
        let ch = p.change();
        assert_eq!((ch.mode, ch.add_x), (Some(0o644), true), "a recursive run sets the mode everywhere");
    }
}
