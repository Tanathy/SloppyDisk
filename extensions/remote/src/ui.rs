//! Third-column views: the connection manager (Ctrl+F) and URL download.

use crate::store::{self, Conn, Proto};
use guirust::geom::{pos, vec2, Rect};
use guirust::text::Family;
use guirust::ui::{Sense, TextEdit, Ui};
use sc_api::{look, tr, trf, JobProgress, Outcome, Pane};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Width of the list of saved connections beside the form, and the least of the pane for it.
const LIST_W: f32 = 190.0;
const WIDE: f32 = 560.0;
/// Label column, less in a narrow form.
const LABEL_W: f32 = 200.0;
/// Width of a number's field.
const NUM_W: f32 = 64.0;

pub struct Manager {
    sel: Option<usize>,
    edit: Conn,
    port: String,
    timeout: String,
    keepalive: String,
    retries: String,
    retry_wait: String,
    next_wait: String,
    idle_close: String,
    /// Key exchange algorithms the SSH library has, in its own order.
    kex_all: Vec<String>,
    msg: String,
    out: Option<Outcome>,
    /// Height the messages and buttons under the form took.
    below: f32,
}

/// Row of a form, every label in the same column.
fn row<R>(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    let inner = ui.available_width() - ui.style().padding.x * 2.0;
    ui.form_row(label, LABEL_W.min(inner * 0.4), f)
}

fn field(ui: &mut Ui, label: &str, text: &mut String, password: bool) {
    row(ui, label, |ui| {
        let w = ui.available_width();
        TextEdit::new(text).password(password).width(w).show(ui);
    });
}

impl Manager {
    pub fn new(fresh: bool) -> Self {
        let mut m = Manager {
            sel: None,
            edit: Conn::new(String::new()),
            port: String::new(),
            timeout: String::new(),
            keepalive: "30".into(),
            retries: "2".into(),
            retry_wait: "5".into(),
            next_wait: "1".into(),
            idle_close: "10".into(),
            kex_all: crate::ssh::kex_algorithms(),
            msg: String::new(),
            out: None,
            below: 0.0,
        };
        if !fresh && store::with(|s| !s.conns.is_empty()) {
            m.select(0);
        }
        m
    }

    fn select(&mut self, i: usize) {
        if let Some(c) = store::with(|s| s.conns.get(i).cloned()) {
            let num = |n: u32| if n == 0 { String::new() } else { n.to_string() };
            self.port = num(c.port as u32);
            self.timeout = num(c.timeout);
            self.keepalive = c.keepalive.to_string();
            self.retries = c.retries.to_string();
            self.retry_wait = c.retry_wait.to_string();
            self.next_wait = c.next_wait.to_string();
            self.idle_close = c.idle_close.to_string();
            self.edit = c;
            self.sel = Some(i);
            self.msg.clear();
        }
    }

    fn report(&mut self, r: io::Result<()>, ok: &str) {
        self.msg = match r {
            Ok(()) => ok.to_string(),
            Err(e) => e.to_string(),
        };
    }

    /// Saves the form; Some(index) when it is in the store.
    fn save(&mut self) -> Option<usize> {
        let name = self.edit.name.trim().replace(['/', '\\'], "_");
        if name.is_empty() {
            self.msg = tr("rm_need_name").into();
            return None;
        }
        self.edit.name = name;
        self.edit.port = self.port.trim().parse().unwrap_or(0);
        self.edit.timeout = self.timeout.trim().parse().unwrap_or(0);
        self.edit.keepalive = self.keepalive.trim().parse().unwrap_or(0);
        self.edit.retries = self.retries.trim().parse().unwrap_or(0);
        self.edit.retry_wait = self.retry_wait.trim().parse().unwrap_or(0);
        self.edit.next_wait = self.next_wait.trim().parse().unwrap_or(0);
        self.edit.idle_close = self.idle_close.trim().parse().unwrap_or(0);
        let edit = self.edit.clone();
        let sel = self.sel;
        let r = store::with(|s| {
            if s.conns.iter().enumerate().any(|(i, c)| c.name == edit.name && Some(i) != sel) {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, trf("rm_name_taken", &[&edit.name])));
            }
            let old = sel.and_then(|i| s.conns.get(i).cloned());
            let mut c = edit.clone();
            // A changed address forgets the learned host key.
            if let Some(o) = &old {
                if o.host != c.host || o.port != c.port || o.proto != c.proto {
                    c.host_key.clear();
                }
            }
            let i = match sel {
                Some(i) if i < s.conns.len() => {
                    s.conns[i] = c;
                    i
                }
                _ => {
                    s.conns.push(c);
                    s.conns.len() - 1
                }
            };
            s.save().map(|_| i)
        });
        match r {
            Ok(i) => {
                self.sel = Some(i);
                self.msg = tr("rm_saved").into();
                Some(i)
            }
            Err(e) => {
                self.msg = e.to_string();
                None
            }
        }
    }

    fn locked_ui(&mut self, ui: &mut Ui) {
        look::strip(ui, |ui| ui.label_wrapped(tr("rm_locked")));
        look::footer(ui, |ui| {
            if look::main_button(ui, tr("rm_unlock"), true).clicked {
                sc_api::vault().ask_unlock();
            }
        });
    }

    /// The saved connections; a double click connects.
    fn list_ui(&mut self, ui: &mut Ui) {
        let names: Vec<(String, &'static str)> = store::with(|s| s.conns.iter().map(|c| (c.name.clone(), c.proto.label())).collect());
        let online = crate::pool::connected();
        let new = look::heading(ui, tr("rm_connections"), |ui| ui.button(tr("rm_new")).clicked);
        if names.is_empty() {
            look::heading_end(ui);
        } else {
            let (mut pick, mut open) = (None, false);
            look::card_m(ui, 0.0, |ui| {
                let gap = std::mem::take(&mut ui.style_mut().spacing.y);
                for (i, (name, proto)) in names.iter().enumerate() {
                    let r = conn_row(ui, i, name, proto, self.sel == Some(i), online.contains(name));
                    if r.clicked || r.double_clicked {
                        (pick, open) = (Some(i), r.double_clicked);
                    }
                }
                ui.style_mut().spacing.y = gap;
            });
            if let Some(i) = pick {
                self.select(i);
                if open {
                    self.connect(i);
                }
            }
        }
        if new {
            *self = Manager { below: self.below, ..Manager::new(true) };
        }
    }

    fn connect(&mut self, i: usize) {
        let name = store::with(|s| s.conns[i].name.clone());
        crate::links::set_on(&name);
        self.out = Some(Outcome::Navigate(crate::pool::path_of(&name, "")));
    }

    fn delete(&mut self) {
        let i = self.sel.take().unwrap_or(0);
        let r = store::with(|s| {
            if i < s.conns.len() {
                let c = s.conns.remove(i);
                crate::pool::disconnect(&c.name);
            }
            s.save()
        });
        self.report(r, tr("rm_deleted"));
        self.edit = Conn::new(String::new());
        (sc_api::host().notify)();
    }

    /// What happened last, then the buttons.
    fn footer_ui(&mut self, ui: &mut Ui) {
        for m in [self.msg.clone(), crate::status()] {
            if !m.is_empty() {
                look::strip(ui, |ui| ui.label_wrapped(&m));
            }
        }
        look::footer(ui, |ui| {
            if look::main_button(ui, tr("rm_connect"), true).clicked {
                if let Some(i) = self.save() {
                    self.connect(i);
                }
            }
            if ui.button(tr("rm_save")).clicked && self.save().is_some() {
                (sc_api::host().notify)();
            }
            if crate::pool::connected().contains(&self.edit.name) && ui.button(tr("rm_disconnect")).clicked {
                crate::links::disconnect(&self.edit.name);
                self.msg = trf("rm_disconnected", &[&self.edit.name]);
                (sc_api::host().notify)();
            }
            if self.sel.is_some() && ui.button(tr("rm_delete")).clicked {
                self.delete();
            }
        });
    }

    fn form_ui(&mut self, ui: &mut Ui) {
        look::section(ui, tr("rm_edit"), |ui| self.address_ui(ui));
        look::section(ui, tr("rm_sec_reconnect"), |ui| self.reconnect_ui(ui));
        if self.edit.proto.is_ssh() {
            look::section(ui, tr("rm_sec_ssh"), |ui| self.ssh_ui(ui));
        }
    }

    fn address_ui(&mut self, ui: &mut Ui) {
        let e = &mut self.edit;
        field(ui, tr("rm_f_name"), &mut e.name, false);
        row(ui, tr("rm_f_proto"), |ui| {
            let w = ui.available_width();
            ui.combo_box("rm-proto", e.proto.label(), w, |ui| {
                for p in Proto::ALL {
                    if ui.selectable(p == e.proto, p.label()).clicked {
                        e.proto = p;
                    }
                }
            });
        });
        // Passwords and data in clear text over the network: say so where it is chosen.
        if matches!(e.proto, Proto::Ftp | Proto::WebDav) || (e.proto == Proto::S3 && e.host.trim().starts_with("http://")) {
            ui.info_note(guirust::ui::Note::Warn, tr("rm_plaintext"));
        }
        let host_label = if e.proto == Proto::S3 { tr("rm_f_endpoint") } else { tr("rm_f_host") };
        row(ui, host_label, |ui| {
            ui.horizontal(|ui| {
                let w = ui.available_width() - NUM_W - look::control_gap(ui);
                TextEdit::new(&mut e.host).width(w).show(ui);
                let port = TextEdit::new(&mut self.port).hint(&e.proto.default_port().to_string()).width(NUM_W).show(ui);
                ui.tooltip(&port, tr("rm_f_port"));
            });
        });
        let (user_l, pass_l) = match e.proto {
            Proto::S3 => (tr("rm_f_access_key"), tr("rm_f_secret_key")),
            p if p.is_ssh() && !e.key_file.trim().is_empty() => (tr("rm_f_user"), tr("rm_f_passphrase")),
            _ => (tr("rm_f_user"), tr("rm_f_password")),
        };
        field(ui, user_l, &mut e.user, false);
        field(ui, pass_l, &mut e.password, true);
        if e.proto.is_ssh() {
            field(ui, tr("rm_f_key_file"), &mut e.key_file, false);
        }
        let path_l = if e.proto == Proto::S3 { tr("rm_f_bucket_path") } else { tr("rm_f_path") };
        field(ui, path_l, &mut e.path, false);
        match e.proto {
            p if p.is_ssh() && !e.host_key.is_empty() => {
                row(ui, tr("rm_f_host_key"), |ui| {
                    ui.vertical(|ui| {
                        ui.label_wrapped(&format!("SHA256 {}", e.host_key));
                        // Accepts a new key on the next connect (the server was reinstalled).
                        if ui.button(tr("rm_forget_key")).clicked {
                            e.host_key.clear();
                        }
                    });
                });
            }
            Proto::Ftp | Proto::Ftps | Proto::FtpsImplicit => {
                row(ui, "", |ui| ui.checkbox(&mut e.passive, tr("rm_f_passive")));
            }
            Proto::S3 => {
                field(ui, tr("rm_f_region"), &mut e.region, false);
                row(ui, "", |ui| ui.checkbox(&mut e.path_style, tr("rm_f_path_style")));
            }
            _ => {}
        }
    }

    fn reconnect_ui(&mut self, ui: &mut Ui) {
        let num = |ui: &mut Ui, label: &str, text: &mut String, hint: &str| {
            row(ui, label, |ui| {
                TextEdit::new(text).hint(hint).width(NUM_W).show(ui);
            });
        };
        num(ui, tr("rm_f_retries"), &mut self.retries, "0");
        num(ui, tr("rm_f_retry_wait"), &mut self.retry_wait, "0");
        num(ui, tr("rm_f_next_wait"), &mut self.next_wait, "0");
        // FTP and SSH hold a connection; S3 and WebDAV open one per request.
        if !matches!(self.edit.proto, Proto::S3 | Proto::WebDav | Proto::WebDavs) {
            num(ui, tr("rm_f_idle_close"), &mut self.idle_close, "0");
            num(ui, tr("rm_f_keepalive"), &mut self.keepalive, "0");
        }
        num(ui, tr("rm_f_timeout"), &mut self.timeout, &store::TIMEOUT.to_string());
    }

    fn ssh_ui(&mut self, ui: &mut Ui) {
        let e = &mut self.edit;
        row(ui, tr("rm_f_auth"), |ui| {
            ui.vertical(|ui| {
                ui.checkbox(&mut e.agent, tr("rm_f_agent"));
                ui.checkbox(&mut e.kbd, tr("rm_f_kbd"));
            });
        });
        row(ui, "", |ui| {
            ui.vertical(|ui| {
                ui.checkbox(&mut e.compress, tr("rm_f_compress"));
                if e.proto == Proto::Sftp {
                    ui.checkbox(&mut e.scp_fallback, tr("rm_f_scp_fallback"));
                }
            });
        });
        // Key exchange: the connection's order, then what it does not name.
        let mut order: Vec<String> = e.kex.split(',').map(|k| k.trim().to_string()).filter(|k| self.kex_all.contains(k)).collect();
        order.extend(self.kex_all.iter().filter(|k| !order.contains(k)).cloned().collect::<Vec<_>>());
        let mut swap = None;
        // On lines of their own: the names are long.
        row(ui, tr("rm_f_kex"), |ui| {
            ui.set_enabled(!e.kex.is_empty());
            if ui.button(tr("rm_kex_default")).clicked {
                e.kex.clear();
            }
            ui.set_enabled(true);
        });
        for (i, k) in order.iter().enumerate() {
            look::line(ui, |ui| {
                ui.set_enabled(i > 0);
                if ui.small_button("▲").clicked {
                    swap = Some((i, i - 1));
                }
                ui.set_enabled(i + 1 < order.len());
                if ui.small_button("▼").clicked {
                    swap = Some((i, i + 1));
                }
                ui.set_enabled(true);
                ui.label(k.as_str());
            });
        }
        if let Some((a, b)) = swap {
            order.swap(a, b);
            e.kex = order.join(",");
        }
    }
}

/// A saved connection: the name at the left (wrapped, never cut), the protocol at the
/// right, and under the name that it is connected.
fn conn_row(ui: &mut Ui, i: usize, name: &str, proto: &str, selected: bool, connected: bool) -> guirust::ui::Response {
    let (fs, text, dim) = (ui.style().font_size, ui.style().text, ui.style().text_dim);
    let p = ui.painter().clone();
    let (th, pw) = (p.line_height(fs, Family::Proportional), p.text_width(proto, fs, Family::Proportional));
    let w = ui.available_width();
    let mut lines: Vec<(String, _)> = ui.wrap(name, fs, (w - pw - look::INSET * 3.0).max(40.0)).into_iter().map(|l| (l, text)).collect();
    if connected {
        lines.push((tr("rm_connected").into(), dim));
    }
    let one = ui.style().row_height;
    let r = ui.allocate(vec2(w, one + (lines.len() - 1) as f32 * th));
    let resp = ui.interact(r, ui.make_id(("rm-conn", i)), Sense::CLICK);
    if selected || resp.hovered {
        p.rect(r, 0.0, if selected { ui.style().active_bg } else { ui.style().hover });
    }
    let y = r.top() + (one - th) * 0.5;
    for (k, (l, c)) in lines.iter().enumerate() {
        p.text(pos(r.left() + look::INSET, y + k as f32 * th), l, fs, Family::Proportional, *c);
    }
    p.text(pos(r.right() - look::INSET - pw, y), proto, fs, Family::Proportional, dim);
    resp
}

impl Pane for Manager {
    fn title(&self) -> String {
        tr("rm_title").into()
    }

    fn ui(&mut self, ui: &mut Ui) {
        if store::with(|s| s.locked) {
            return self.locked_ui(ui);
        }
        let area = ui.available_rect();
        let gap = ui.style().tile_gap;
        let split = (area.bottom() - self.below).max(area.top());
        let part = |x0: f32, x1: f32| Rect::from_min_max(pos(x0, area.top()), pos(x1, split - gap));
        if area.width() >= WIDE {
            let x = area.left() + LIST_W;
            ui.scope_at(part(area.left(), x), "rm-list", |ui| look::scroll(ui, "rm-list", |ui| self.list_ui(ui)));
            ui.scope_at(part(x + gap, area.right()), "rm-form", |ui| look::scroll(ui, "rm-form", |ui| self.form_ui(ui)));
        } else {
            ui.scope_at(part(area.left(), area.right()), "rm-all", |ui| {
                look::scroll(ui, "rm-all", |ui| {
                    self.list_ui(ui);
                    self.form_ui(ui);
                })
            });
        }
        let foot = Rect::from_min_max(pos(area.left(), split), area.max);
        let used = ui.scope_at(foot, "rm-foot", |ui| {
            self.footer_ui(ui);
            ui.min_rect().bottom() - split
        });
        ui.allocate(area.size());
        if (used - self.below).abs() > 0.5 {
            self.below = used;
            ui.request_repaint();
        }
    }

    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
}

// ---- login prompt ----

/// Asks for what a connection has no saved value of: the password, or user and password.
pub struct Login {
    conn: Conn,
    /// The server's refusal of the last try.
    why: String,
    user: String,
    password: String,
    remember: bool,
    done: bool,
    out: Option<Outcome>,
}

impl Login {
    pub fn new(conn: Conn, why: String) -> Self {
        let user = conn.user.clone();
        Login { conn, why, user, password: String::new(), remember: false, done: false, out: None }
    }

    /// Logs in with the typed values: kept for this run, saved when asked.
    fn accept(&mut self) {
        let name = self.conn.name.clone();
        store::set_typed(&name, self.user.trim().to_string(), self.password.clone());
        if self.remember {
            let (u, p) = (self.user.trim().to_string(), self.password.clone());
            let r = store::with(|s| {
                if let Some(c) = s.conns.iter_mut().find(|c| c.name == name) {
                    (c.user, c.password) = (u, p);
                }
                s.save()
            });
            if let Err(e) = r {
                crate::set_status(e.to_string());
            }
        }
        crate::forget(&name);
        crate::links::set_on(&name);
        self.done = true;
        (sc_api::host().notify)();
    }
}

/// Closed by its title bar counts as closed too: the next refusal may ask again.
impl Drop for Login {
    fn drop(&mut self) {
        crate::login_done(&self.conn.name);
    }
}

impl Pane for Login {
    fn title(&self) -> String {
        trf("rm_login_title", &[&self.conn.name])
    }
    fn closed(&self) -> bool {
        self.done
    }
    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
    fn ui(&mut self, ui: &mut Ui) {
        let enter = look::body(ui, |ui| {
        ui.label_wrapped(&format!("{} ({}:{})", self.conn.proto.label(), self.conn.host, self.conn.port()));
        if !self.why.is_empty() {
            ui.label_wrapped_color(&self.why, sc_api::palette().error);
        }
        ui.add_space(4.0);
        look::field(ui, tr("rm_f_user"), |ui| {
            let w = ui.available_width();
            TextEdit::new(&mut self.user).width(w).show(ui);
        });
        let enter = look::field(ui, tr("rm_f_password"), |ui| {
            let w = ui.available_width();
            let r = TextEdit::new(&mut self.password).password(true).width(w).show(ui);
            r.lost_focus && ui.input().key_pressed(&guirust::keyboard::Key::Named(guirust::keyboard::NamedKey::Enter))
        });
        ui.checkbox(&mut self.remember, tr("rm_login_remember"));
        enter
        });
        look::footer(ui, |ui| {
            let ready = !self.user.trim().is_empty();
            if look::main_button(ui, tr("rm_connect"), ready).clicked || (enter && ready) {
                self.accept();
            }
            if ui.button(tr("cancel")).clicked {
                // Back out of the folder that cannot be listed.
                self.out = Some(Outcome::Navigate(PathBuf::from(crate::ROOT)));
                self.done = true;
            }
        });
    }
}

// ---- URL download ----

pub struct Download {
    url: String,
    dest: String,
    msg: String,
    out: Option<Outcome>,
}

impl Download {
    pub fn new(dest: &Path) -> Self {
        Download { url: String::new(), dest: dest.to_string_lossy().into_owned(), msg: String::new(), out: None }
    }
}

/// File name for a URL: its last path part, else "download".
fn url_name(url: &str) -> String {
    let p = url.split(['?', '#']).next().unwrap_or(url);
    let p = p.split_once("://").map_or(p, |x| x.1);
    let last = p.split('/').skip(1).filter(|s| !s.is_empty()).last().unwrap_or("");
    let n: String = crate::util::pct_decode(last).chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let n = n.trim_end_matches(['.', ' ']).to_string();
    if n.is_empty() || n.chars().all(|c| c == '.') { "download".into() } else { n }
}

/// Downloads `url` into the folder `dest`: under `name.sc-part` first (continued
/// when it is already there and the server takes ranges), renamed when complete.
fn download(url: &str, dest: &Path, p: &dyn JobProgress) -> io::Result<()> {
    let name = url_name(url);
    let target = dest.join(&name);
    let part = dest.join(format!("{name}.sc-part"));
    let have = std::fs::metadata(&part).map_or(0, |m| m.len());
    p.set_current(&name);
    let mut req = ureq::http::Request::builder().method("GET").uri(url);
    if have > 0 {
        req = req.header("Range", format!("bytes={have}-"));
    }
    let resp = crate::util::agent().run(req.body(()).map_err(crate::util::other)?).map_err(crate::util::http_err)?;
    let code = resp.status().as_u16();
    if !(200..300).contains(&code) {
        return Err(crate::util::status_err(code, ""));
    }
    let resumed = code == 206;
    let len = resp.body().content_length().unwrap_or(0);
    p.set_total(if resumed { have + len } else { len }.max(1));
    let f = if resumed {
        p.advance(have);
        std::fs::OpenOptions::new().append(true).open(&part)?
    } else {
        std::fs::File::create(&part)?
    };
    let mut f = f;
    let mut r = resp.into_body().into_reader();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if p.cancelled() {
            // The partial file stays: the next download of the same URL continues it.
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")));
        }
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n])?;
        p.advance(n as u64);
    }
    f.sync_all()?;
    drop(f);
    if target.exists() {
        let mut i = 2;
        let (stem, ext) = match name.rfind('.') {
            Some(d) if d > 0 => (&name[..d], &name[d..]),
            _ => (name.as_str(), ""),
        };
        let free = loop {
            let c = dest.join(format!("{stem} ({i}){ext}"));
            if !c.exists() {
                break c;
            }
            i += 1;
        };
        std::fs::rename(&part, free)
    } else {
        std::fs::rename(&part, target)
    }
}

impl Pane for Download {
    fn title(&self) -> String {
        tr("rm_dl_title").into()
    }

    fn ui(&mut self, ui: &mut Ui) {
        look::card(ui, |ui| {
            field(ui, tr("rm_dl_url"), &mut self.url, false);
            field(ui, tr("rm_dl_dest"), &mut self.dest, false);
        });
        if look::footer(ui, |ui| look::main_button(ui, tr("rm_dl_start"), !self.url.trim().is_empty()).clicked) {
            let url = self.url.trim().to_string();
            let dest = PathBuf::from(self.dest.trim());
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                self.msg = tr("rm_dl_bad_url").into();
            } else if !dest.is_dir() {
                self.msg = trf("rm_dl_bad_dest", &[&self.dest]);
            } else {
                self.msg = trf("rm_dl_started", &[&url_name(&url)]);
                let label = url_name(&url);
                self.out = Some(Outcome::Job { label, open: None, work: Box::new(move |p| download(&url, &dest, p)) });
                self.url.clear();
            }
        }
        if !self.msg.is_empty() {
            look::strip(ui, |ui| ui.label_wrapped(&self.msg));
        }
    }

    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_from_urls() {
        assert_eq!(super::url_name("https://x.org/a/b%20c.zip?x=1"), "b c.zip");
        assert_eq!(super::url_name("https://x.org/"), "download");
        assert_eq!(super::url_name("https://x.org"), "download");
        assert_eq!(super::url_name("https://x.org/.."), "download");
        assert_eq!(super::url_name("https://x.org/a%2F..%5Cb"), "a_.._b");
    }

    struct App(super::Manager);
    impl guirust::App for App {
        fn update(&mut self, f: &mut guirust::Frame) {
            f.ui(|ui| {
                // As the app has it.
                (ui.style_mut().spacing.y, ui.style_mut().row_height) = (6.0, 24.0);
                sc_api::Pane::ui(&mut self.0, ui);
            });
        }
    }

    /// The saved list stands beside the form, on a narrow pane above it; a click loads a
    /// connection into the form, New empties it, and the buttons stay in view.
    #[test]
    fn saved_list_and_form() {
        use super::*;
        let _turn = crate::tests::test_host();
        store::with(|s| s.conns = ["One", "Two"].map(|n| Conn { host: format!("{n}.example.org"), ..Conn::new(n.into()) }).into());
        for (w, beside) in [(700.0, true), (360.0, false)] {
            let mut h = guirust::testing::Harness::new(App(Manager::new(false)), (w, 420.0));
            h.step();
            h.step();
            assert_eq!(h.app.0.edit.name, "One");
            let two = h.text_rects("Two")[0];
            let form = h.text_rects(tr("rm_edit"))[0];
            assert_eq!(form.left() > two.right(), beside, "{w}");
            h.click(two.center());
            assert_eq!((h.app.0.sel, h.app.0.edit.host.as_str()), (Some(1), "Two.example.org"));
            let connect = h.text_rects(tr("rm_connect")).last().copied().unwrap();
            assert!(connect.bottom() <= 420.0 && connect.top() > 380.0);
            // Room for the gap and a whole button.
            assert_eq!(h.app.0.below, 24.0 + 6.0, "{w}: cut at the bottom");
            h.click(h.text_rects(tr("rm_new"))[0].center());
            assert_eq!((h.app.0.sel, h.app.0.edit.host.as_str()), (None, ""));
        }
        store::with(|s| s.conns.clear());
    }
}

#[test]
#[ignore]
fn pictures() {
    let Some(dir) = std::env::var_os("SC_PICS") else { return };
    let dir = std::path::PathBuf::from(dir);
    sc_net::testing::host();
    let _turn = crate::tests::test_host();
    store::with(|s| s.conns = ["Web server", "Backup NAS a pincében, a kazán mellett", "Photo bucket"].map(|n| Conn::new(n.into())).into());
    let mut login = Login::new(Conn { host: "example.org".into(), ..Conn::new("Web server".into()) }, "connection refused (os error 10061)".into());
    for w in [360.0, 640.0] {
        let mut m = Manager::new(false);
        m.edit.host = "nagyon-hosszu-szervernev.valahol.example.org".into();
        m.msg = "C:\\Users\\Valaki\\Nagyon\\Hosszu\\Utvonal\\amiben\\nincs\\szokoz: connection refused (os error 10061)".into();
        sc_net::testing::shoot(&dir, &format!("rm_mgr_{w}"), (w, 1100.0), &mut |ui| m.ui(ui));
        let mut d = Download::new(std::path::Path::new("C:\\Users\\Valaki\\Nagyon\\Hosszu\\Utvonal\\amiben\\nincs\\szokoz"));
        sc_net::testing::shoot(&dir, &format!("rm_login_{w}"), (w, 300.0), &mut |ui| login.ui(ui));
        d.url = "https://example.org/nagyon/hosszu/eleresi/ut/file.zip".into();
        sc_net::testing::shoot(&dir, &format!("rm_dl_{w}"), (w, 400.0), &mut |ui| d.ui(ui));
    }
}
