//! Extension: API testing. Requests with
//! any method, params, headers, bodies (form-data, urlencoded, raw, binary,
//! GraphQL), auth schemes, variables and environments, collections with folders,
//! history, cookies, click-built checks and variable extraction, a collection
//! runner with data files, code generation, Postman v2.1 import/export, and
//! server-sent events. No scripting. Everything stored is encrypted (store.rs).

mod auth;
mod checks;
mod codegen;
mod http;
mod model;
mod postman;
mod runner;
mod store;
mod util;
mod vars;

use guirust::ui::{Cell, Column, Note, RichText, ScrollArea, Table, TextArea, TextEdit, Ui};
use model::*;
use sc_api::{look, tr, trf, Command, Ctx, Outcome, Pane, Plugin};
use sc_net::page;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use vars::Vars;

pub struct ApiTestExt;

sc_api::export!(ApiTestExt);

impl Plugin for ApiTestExt {
    fn id(&self) -> &'static str {
        "apitest"
    }
    fn name(&self) -> String {
        tr("at_name").into()
    }
    fn description(&self) -> String {
        tr("at_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "at_open", keys: "" }, Command { id: "import", label: "at_import_cmd", keys: "" }]
    }
    fn run(&self, cmd: &str, ctx: &Ctx) -> Outcome {
        let mut b = Bench::default();
        if cmd == "import" {
            // Only a Postman export (JSON) is imported; any other file just opens the tester.
            if let Some(f) = ctx.file.filter(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))) {
                b.import_path = f.to_string_lossy().into_owned();
                b.do_import(&mut global());
            }
            b.tab = 1;
        }
        Outcome::Pane(Box::new(b))
    }
    fn exit(&self) {
        let mut g = global();
        g.save(true);
        http::clean_cache(false);
    }
}

// ---- process-wide state: one workspace for every open pane ----

#[derive(Default)]
struct Global {
    started: bool,
    ws: Option<Workspace>,
    locked: bool,
    error: Option<String>,
    saved: String,
    checked: Option<Instant>,
}

static GLOBAL: Mutex<Global> = Mutex::new(Global { started: false, ws: None, locked: false, error: None, saved: String::new(), checked: None });

fn global() -> MutexGuard<'static, Global> {
    let mut g = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    if !g.started || g.locked {
        if !g.started {
            http::clean_cache(true);
        }
        g.started = true;
        g.locked = false;
        match store::load() {
            store::Loaded::Ready(w) => {
                g.saved = store::text(&w);
                g.ws = Some(w);
            }
            store::Loaded::Locked => g.locked = true,
            store::Loaded::Failed(e) => g.error = Some(e),
        }
    }
    g
}

impl Global {
    /// Writes the workspace when it changed (checked at most every 2 s unless `now`).
    fn save(&mut self, now: bool) {
        if !now && self.checked.is_some_and(|t| t.elapsed().as_secs() < 2) {
            return;
        }
        self.checked = Some(Instant::now());
        let Some(w) = &self.ws else { return };
        let t = store::text(w);
        if t == self.saved {
            return;
        }
        match store::save(&t) {
            Ok(()) => {
                self.saved = t;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }
}

// ---- small widgets ----

const NUM_W: f32 = 90.0;
/// What the response keeps on a low pane.
const RESPONSE_MIN: f32 = 180.0;
/// Lists and tables that fill the page.
const LIST_MIN: f32 = 160.0;
/// Longest request name on a tab, in characters; the field has it in full.
const TAB_NAME: usize = 28;
/// Around a scrolling list on its card.
const PAD: f32 = 6.0;

fn row(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui)) {
    look::row(ui, label, f);
}

fn field(ui: &mut Ui, label: &str, text: &mut String, hint: &str) {
    row(ui, label, |ui| {
        let w = ui.available_width();
        TextEdit::new(text).hint(hint).width(w).show(ui);
    });
}

fn num_field(ui: &mut Ui, label: &str, text: &mut String) {
    row(ui, label, |ui| {
        TextEdit::new(text).width(NUM_W).show(ui);
    });
}

fn note(ui: &mut Ui, n: &Option<(bool, String)>) {
    if let Some((err, m)) = n {
        ui.info_note(if *err { Note::Error } else { Note::Info }, m);
    }
}

/// Width of a button with this text, and the gap beside it.
fn button_w(ui: &Ui, text: &str) -> f32 {
    ui.text_size(&text.into()).0 + ui.style().padding.x * 2.0 + look::control_gap(ui)
}

/// What is left of a line for a field once `used` is taken; a whole line when that is too little.
fn field_w(ui: &Ui, used: f32) -> f32 {
    let w = ui.available_width();
    if w - used >= NUM_W { w - used } else { w }
}

/// A scrolling list on a card over the rest of the page.
fn list(ui: &mut Ui, salt: &str, f: impl FnOnce(&mut Ui)) {
    look::card_fill(ui, 0.0, PAD, |ui| {
        ScrollArea::vertical().id(salt).show(ui, |ui| look::full(ui, f));
    });
}

/// Title of a tab with the number of its rows.
fn counted(title: &str, n: usize) -> String {
    if n == 0 { title.into() } else { format!("{title} {n}") }
}

/// A dropdown over `items`; returns the picked index.
fn pick(ui: &mut Ui, salt: &str, cur: usize, items: &[&str], least: f32) -> Option<usize> {
    let w = look::combo_width(ui, items, least);
    pick_wide(ui, salt, cur, items, w)
}

/// `pick` at a given width: in a line that wraps the width is taken before the line starts,
/// so the end of a full line does not cut it.
fn pick_wide(ui: &mut Ui, salt: &str, cur: usize, items: &[&str], w: f32) -> Option<usize> {
    let mut out = None;
    ui.combo_box(salt, items.get(cur).copied().unwrap_or(""), w, |ui| {
        for (i, it) in items.iter().enumerate() {
            if ui.selectable(i == cur, *it).clicked {
                out = Some(i);
            }
        }
    });
    out
}

/// Key–value rows: enabled, key, value, (file or secret), remove; "Add" appends one.
fn kv_table(ui: &mut Ui, salt: &str, list: &mut Vec<Kv>, files: bool, secrets: bool) {
    look::full(ui, |ui| kv_rows(ui, salt, list, files, secrets));
}

fn kv_rows(ui: &mut Ui, salt: &str, list: &mut Vec<Kv>, files: bool, secrets: bool) {
    let mut remove = None;
    let gap = ui.style().spacing.x;
    let check = |ui: &Ui, t: &str| ui.style().font_size + ui.style().label_gap + ui.text_size(&t.into()).0 + gap;
    let on = ui.style().row_height;
    let extra = if files { check(ui, tr("at_file")) } else if secrets { check(ui, tr("at_secret")) } else { 0.0 };
    let near = look::control_gap(ui);
    // Beside a switch the button is as far as from a text.
    let w = ui.available_width() - on - button_w(ui, "×") - gap - if files || secrets { gap - near } else { 0.0 };
    // On a narrow pane the switch goes to a second line.
    let w = if w - extra >= NUM_W * 2.0 { w - extra } else { w };
    let kw = (w * 0.4).round();
    let vw = (w - kw - near).max(40.0);
    if !list.is_empty() {
        let size = guirust::geom::vec2(ui.available_width(), ui.style().font_size * 1.4);
        let r = ui.allocate(size);
        let (p, fs, dim) = (ui.painter().clone(), ui.style().font_size, ui.style().text_dim);
        let x = r.left() + on + gap;
        for (x, t) in [(x, tr("at_name_label")), (x + kw + near, tr("at_value"))] {
            p.text(guirust::geom::pos(x, r.top()), t, fs, guirust::text::Family::Proportional, dim);
        }
    }
    for (i, k) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            let at = ui.cursor().x;
            ui.checkbox(&mut k.on, "");
            let used = ui.cursor().x - at;
            ui.add_space(on + gap - used);
            TextEdit::new(&mut k.key).id(ui.make_id((salt, "k", i))).width(kw).show(ui);
            TextEdit::new(&mut k.value).id(ui.make_id((salt, "v", i))).hint(if k.file { tr("at_file_path") } else { "" }).password(k.secret).width(vw).show(ui);
            if files {
                ui.checkbox(&mut k.file, tr("at_file"));
            }
            if secrets {
                ui.checkbox(&mut k.secret, tr("at_secret"));
            }
            if ui.button("×").clicked {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        list.remove(i);
    }
    if ui.button(tr("at_add_row")).clicked {
        list.push(Kv::new("", ""));
    }
}

fn status_color(code: u16) -> guirust::geom::Color {
    let p = sc_api::palette();
    match code {
        200..=299 => p.accent_text(),
        300..=399 => p.text,
        _ => p.error,
    }
}

// ---- one open request ----

type TokenSlot = Arc<Mutex<Option<Result<(String, String), String>>>>;

#[derive(Default)]
struct Open {
    req: Request,
    /// Where it is saved: collection index and path.
    origin: Option<(usize, Path)>,
    live: Option<Arc<http::Live>>,
    resp: Option<http::Resp>,
    error: Option<String>,
    results: Vec<(bool, String)>,
    rtab: usize,
    otab: usize,
    view: usize,
    lang: usize,
    shown: String,
    shown_key: (u64, usize, usize),
    code: String,
    token: Option<TokenSlot>,
    save_path: String,
    note: Option<(bool, String)>,
}

impl Open {
    fn new(req: Request, origin: Option<(usize, Path)>) -> Open {
        Open { req, origin, ..Default::default() }
    }
}

#[derive(Default)]
struct RunTab {
    coll: usize,
    iterations: String,
    delay: String,
    data: String,
    stop_on_fail: bool,
    run: Option<runner::Run>,
    applied: bool,
    error: Option<String>,
}

pub struct Bench {
    tab: usize,
    open: Vec<Open>,
    cur: usize,
    expanded: HashSet<(usize, Path)>,
    sel: Option<(usize, Path)>,
    confirm: Option<(usize, Path)>,
    import_path: String,
    export_dir: String,
    msg: Option<(bool, String)>,
    runner: RunTab,
}

impl Default for Bench {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE").map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
        Bench {
            tab: 0,
            open: vec![Open::new(Request::default(), None)],
            cur: 0,
            expanded: HashSet::new(),
            sel: None,
            confirm: None,
            import_path: String::new(),
            export_dir: home,
            msg: None,
            runner: RunTab { iterations: "1".into(), delay: "0".into(), ..Default::default() },
        }
    }
}

fn vars_for(ws: &Workspace, origin: &Option<(usize, Path)>) -> Vars {
    let env: &[Kv] = ws.active_env.and_then(|i| ws.envs.get(i)).map(|e| e.vars.as_slice()).unwrap_or(&[]);
    let coll: &[Kv] = origin.as_ref().and_then(|o| ws.collections.get(o.0)).map(|c| c.vars.as_slice()).unwrap_or(&[]);
    Vars::new(&[env, coll, &ws.globals])
}

fn auth_for(ws: &Workspace, origin: &Option<(usize, Path)>, own: &Auth) -> Auth {
    match origin.as_ref().and_then(|o| ws.collections.get(o.0).map(|c| (c, &o.1))) {
        Some((c, p)) => c.auth_for(p, own),
        None if own.kind == AuthKind::Inherit => Auth { kind: AuthKind::None, ..Default::default() },
        None => own.clone(),
    }
}

fn set_var(ws: &mut Workspace, origin: &Option<(usize, Path)>, scope: Scope, k: &str, v: &str) {
    let list = match scope {
        Scope::Environment => match ws.active_env.and_then(|i| ws.envs.get_mut(i)) {
            Some(e) => &mut e.vars,
            None => &mut ws.globals,
        },
        Scope::Collection => match origin.as_ref().and_then(|o| ws.collections.get_mut(o.0)) {
            Some(c) => &mut c.vars,
            None => &mut ws.globals,
        },
        Scope::Global => &mut ws.globals,
    };
    match list.iter_mut().find(|x| x.key == k) {
        Some(x) => x.value = v.into(),
        None => list.push(Kv::new(k, v)),
    }
}

impl Bench {
    fn do_import(&mut self, g: &mut Global) {
        let Some(ws) = g.ws.as_mut() else { return };
        let path = self.import_path.trim().trim_matches('"').to_string();
        let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Only JSON files of sane size; anything else gets a plain answer, not a parser error.
        let is_json = name.to_ascii_lowercase().ends_with(".json");
        let small = std::fs::metadata(&path).map(|m| m.len() <= 64 << 20).unwrap_or(true);
        if !is_json || !small {
            self.msg = Some((true, trf("at_import_not_postman", &[&name])));
            return;
        }
        self.msg = Some(match std::fs::read_to_string(&path).map_err(|_| tr("at_import_not_text").to_string()).and_then(|t| postman::import(&t)) {
            Ok(postman::Imported::Collection(c)) => {
                let n = c.name.clone();
                ws.collections.push(c);
                self.expanded.insert((ws.collections.len() - 1, vec![]));
                (false, trf("at_imported_coll", &[&n]))
            }
            Ok(postman::Imported::Env(e)) => {
                let n = e.name.clone();
                ws.envs.push(e);
                (false, trf("at_imported_env", &[&n]))
            }
            Err(e) => (true, format!("{path}: {e}")),
        });
    }

    fn export(&mut self, name: &str, kind: &str, text: String) {
        let safe: String = name.chars().map(|c| if c.is_alphanumeric() || " -_.".contains(c) { c } else { '_' }).collect();
        let p = std::path::Path::new(self.export_dir.trim()).join(format!("{}.{kind}.json", if safe.trim().is_empty() { "export" } else { safe.trim() }));
        self.msg = Some(match std::fs::write(&p, text) {
            Ok(()) => (false, trf("at_exported", &[&p.to_string_lossy()])),
            Err(e) => (true, format!("{}: {e}", p.display())),
        });
    }

    /// Sends the open request `i`.
    fn send(&mut self, i: usize, ws: &Workspace, ui: &Ui) {
        let o = &mut self.open[i];
        let v = vars_for(ws, &o.origin);
        let a = auth_for(ws, &o.origin, &o.req.auth);
        o.error = None;
        o.results.clear();
        match http::prepare(&o.req, &a, &v, &ws.cookies) {
            Ok(p) => {
                o.resp = None;
                o.live = Some(http::start(p, o.req.settings.clone(), http::digest_of(&a, &v), ui.repaint_handle()));
            }
            Err(e) => o.error = Some(e),
        }
    }

    /// Picks up finished sends: checks, extractions, cookies, history.
    fn poll(&mut self, ws: &mut Workspace) {
        for o in &mut self.open {
            let Some(live) = &o.live else { continue };
            let (done, resp, err) = {
                let st = live.lock();
                (st.done, st.resp.clone(), st.error.clone())
            };
            if resp.is_some() {
                o.resp = resp;
            }
            if !done {
                continue;
            }
            o.live = None;
            o.error = err;
            let Some(r) = &o.resp else { continue };
            let v = vars_for(ws, &o.origin);
            o.results = o.req.checks.iter().filter(|c| c.on).map(|c| checks::run(c, r, &v.apply(&c.value), &v.apply(&c.target))).collect();
            for e in o.req.extracts.iter().filter(|e| e.on && !e.var.trim().is_empty()) {
                if let Some(val) = checks::extract(e, r, &v.apply(&e.path)) {
                    set_var(ws, &o.origin, e.scope, e.var.trim(), &val);
                }
            }
            runner::absorb(&mut ws.cookies, r, o.req.settings.cookies);
            ws.history.insert(0, HistoryEntry { when: sc_net::now(), status: r.status, ms: r.ms, req: o.req.clone() });
            ws.history.truncate(HISTORY_MAX);
        }
        for o in &mut self.open {
            let res = o.token.as_ref().and_then(|t| t.lock().unwrap_or_else(|e| e.into_inner()).take());
            if let Some(res) = res {
                o.token = None;
                o.note = Some(match res {
                    Ok((a, r)) => {
                        o.req.auth.f.insert("accessToken".into(), a);
                        if !r.is_empty() {
                            o.req.auth.f.insert("refreshToken".into(), r);
                        }
                        (false, tr("at_token_ok").into())
                    }
                    Err(e) => (true, e),
                });
            }
        }
    }

    /// Keeps open tabs pointing at the right node after one is removed.
    fn removed(&mut self, c: usize, at: &[usize]) {
        for o in &mut self.open {
            let Some((oc, p)) = &mut o.origin else { continue };
            if *oc != c {
                continue;
            }
            if p.starts_with(at) {
                o.origin = None;
            } else if p.len() >= at.len() && p[..at.len() - 1] == at[..at.len() - 1] && p[at.len() - 1] > at[at.len() - 1] {
                p[at.len() - 1] -= 1;
            }
        }
    }

    fn removed_collection(&mut self, c: usize) {
        for o in &mut self.open {
            match &mut o.origin {
                Some((oc, _)) if *oc == c => o.origin = None,
                Some((oc, _)) if *oc > c => *oc -= 1,
                _ => {}
            }
        }
        self.sel = None;
    }

    // ---- Request tab ----

    fn request_ui(&mut self, ui: &mut Ui, ws: &mut Workspace, bottom: f32) {
        let mut titles: Vec<String> = self.open.iter().map(tab_title).collect();
        titles.push("+".into());
        let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
        look::sub_tabs(ui, "at-open", &mut self.cur, &refs);
        if self.cur == self.open.len() {
            self.open.push(Open::new(Request::default(), None));
        }
        let i = self.cur;
        let (mut send, mut close) = (false, false);
        look::card(ui, |ui| {
            send = self.url_line(ui, i);
            close = self.save_line(ui, ws, i);
            let o = &self.open[i];
            let missing = vars_for(ws, &o.origin).missing(&format!("{} {}", o.req.url, o.req.headers.iter().map(|h| h.value.as_str()).collect::<Vec<_>>().join(" ")));
            if !missing.is_empty() {
                ui.info_note(Note::Warn, &trf("at_missing_vars", &[&missing.join(", ")]));
            }
            note(ui, &o.note);
        });
        if send {
            self.send(i, ws, ui);
        }
        let o = &mut self.open[i];
        let named = |l: &[Kv]| l.iter().filter(|k| k.on && !k.key.is_empty()).count();
        let titles = [
            counted(tr("at_params"), named(&o.req.params)),
            counted(tr("at_headers"), named(&o.req.headers)),
            tr("at_body").into(),
            tr("at_auth").into(),
            counted(tr("at_checks"), o.req.checks.iter().filter(|c| c.on).count()),
            counted(tr("at_extract"), o.req.extracts.iter().filter(|e| e.on).count()),
            tr("at_settings").into(),
            tr("at_code").into(),
            tr("at_docs").into(),
        ];
        look::sub_tabs(ui, "at-rtab", &mut o.rtab, &titles.each_ref().map(|t| t.as_str()));
        look::card(ui, |ui| request_part(ui, o, ws, i));
        response_ui(ui, o, bottom);
        if close {
            if let Some(l) = &self.open[i].live {
                l.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            self.open.remove(i);
            self.cur = i.min(self.open.len() - 1);
        }
    }

    /// Method, URL and "Send" (or "Cancel"); true: send.
    fn url_line(&mut self, ui: &mut Ui, i: usize) -> bool {
        let o = &mut self.open[i];
        let busy = o.live.is_some();
        let mut send = false;
        look::line(ui, |ui| {
            let m = METHODS.iter().position(|x| *x == o.req.method).unwrap_or(0);
            if let Some(n) = pick(ui, "at-method", m, &METHODS, NUM_W) {
                o.req.method = METHODS[n].into();
            }
            let label = if busy { tr("at_cancel") } else { tr("at_send") };
            let w = field_w(ui, button_w(ui, label));
            TextEdit::new(&mut o.req.url).id(ui.make_id(("at-url", i))).hint("https://api.example.com/v1/users?page=1").width(w).show(ui);
            if look::main_button(ui, label, true).clicked {
                match &o.live {
                    Some(l) => l.cancel.store(true, std::sync::atomic::Ordering::Relaxed),
                    None => send = true,
                }
            }
        });
        let ctrl_enter = ui.input().key_pressed(&guirust::keyboard::Key::Named(guirust::keyboard::NamedKey::Enter)) && ui.input().mods.ctrl;
        send || ctrl_enter && !busy
    }

    /// Name, and where the request is or can be saved; true: close it.
    fn save_line(&mut self, ui: &mut Ui, ws: &mut Workspace, i: usize) -> bool {
        let to_w = look::combo_width(ui, &[tr("at_save_to")], 180.0);
        let several = self.open.len() > 1;
        let o = &mut self.open[i];
        let mut close = false;
        look::line(ui, |ui| {
            let where_ = o.origin.as_ref().and_then(|(c, _)| ws.collections.get(*c)).map(|c| c.name.clone());
            let gap = ui.style().spacing.x;
            let mut used = match &where_ {
                Some(n) => button_w(ui, tr("at_save")) + ui.text_size(&n.as_str().into()).0 + gap * 2.0 - look::control_gap(ui),
                None => to_w + look::control_gap(ui),
            };
            if several {
                used += button_w(ui, "×");
            }
            let w = field_w(ui, used);
            TextEdit::new(&mut o.req.name).id(ui.make_id(("at-name", i))).hint(tr("at_name_label")).width(w).show(ui);
            match (&o.origin, where_) {
                (Some((c, p)), Some(name)) => {
                    ui.label_dim(&name);
                    if ui.button(tr("at_save")).clicked {
                        if let Some(Node::Req(r)) = ws.collections.get_mut(*c).and_then(|c| c.node_mut(p)) {
                            *r = o.req.clone();
                            o.note = Some((false, trf("at_saved_to", &[&name])));
                        } else {
                            o.origin = None;
                        }
                    }
                }
                _ => {
                    let names: Vec<String> = ws.collections.iter().map(|c| c.name.clone()).chain(std::iter::once(tr("at_new_collection").to_string())).collect();
                    let mut target = None;
                    ui.combo_box("at-save-to", tr("at_save_to"), to_w, |ui| {
                        for (n, name) in names.iter().enumerate() {
                            if ui.selectable(false, name).clicked {
                                target = Some(n);
                            }
                        }
                    });
                    if let Some(n) = target {
                        if n == ws.collections.len() {
                            ws.collections.push(Collection { name: tr("at_my_requests").into(), ..Default::default() });
                        }
                        let c = &mut ws.collections[n];
                        c.items.push(Node::Req(o.req.clone()));
                        o.origin = Some((n, vec![c.items.len() - 1]));
                        o.note = Some((false, trf("at_saved_to", &[&c.name])));
                    }
                }
            }
            close = several && ui.button("×").clicked;
        });
        close
    }

    // ---- Collections tab ----

    fn collections_ui(&mut self, ui: &mut Ui, ws: &mut Workspace) {
        look::card(ui, |ui| {
            row(ui, tr("at_import"), |ui| {
                ui.horizontal(|ui| {
                    let w = field_w(ui, button_w(ui, tr("at_import_btn")));
                    TextEdit::new(&mut self.import_path).hint(tr("at_import_hint")).width(w).show(ui);
                    if ui.button(tr("at_import_btn")).clicked {
                        let mut g = Global { ws: Some(std::mem::take(ws)), ..Default::default() };
                        self.do_import(&mut g);
                        *ws = g.ws.take().unwrap_or_default();
                    }
                });
            });
            field(ui, tr("at_export_dir"), &mut self.export_dir, "");
            note(ui, &self.msg);
        });
        page::heading(ui, tr("at_saved"), |ui, _| {
            if ui.button(tr("at_new_collection")).clicked {
                ws.collections.push(Collection { name: trf("at_collection_n", &[&(ws.collections.len() + 1).to_string()]), ..Default::default() });
            }
        });
        enum Act {
            Open(usize, Path),
            AddReq(usize, Path),
            AddFolder(usize, Path),
            Run(usize),
            Export(usize),
        }
        let mut act = None;
        if ws.collections.is_empty() {
            look::strip(ui, |ui| ui.label_dim(tr("at_no_collections")));
        } else {
            look::card(ui, |ui| look::full(ui, |ui| {
                for (ci, c) in ws.collections.iter().enumerate() {
                    let open = self.expanded.contains(&(ci, vec![]));
                    ui.horizontal(|ui| {
                        if ui.small_button(if open { "▾" } else { "▸" }).clicked {
                            if open {
                                self.expanded.remove(&(ci, vec![]));
                            } else {
                                self.expanded.insert((ci, vec![]));
                            }
                        }
                        if ui.selectable(self.sel == Some((ci, vec![])), RichText::new(&c.name).strong()).clicked {
                            self.sel = Some((ci, vec![]));
                        }
                        if ui.small_button(tr("at_add_request")).clicked {
                            act = Some(Act::AddReq(ci, vec![]));
                        }
                        if ui.small_button(tr("at_add_folder")).clicked {
                            act = Some(Act::AddFolder(ci, vec![]));
                        }
                        if ui.small_button(tr("at_run")).clicked {
                            act = Some(Act::Run(ci));
                        }
                        if ui.small_button(tr("at_export")).clicked {
                            act = Some(Act::Export(ci));
                        }
                    });
                    if open {
                        let mut path = Vec::new();
                        self.tree(ui, ci, &c.items, &mut path, &mut |a| act = Some(a), &|ci, p| Act::Open(ci, p), &|ci, p| Act::AddReq(ci, p), &|ci, p| Act::AddFolder(ci, p));
                    }
                }
            }));
        }
        match act {
            Some(Act::Open(c, p)) => {
                if let Some(i) = self.open.iter().position(|o| o.origin.as_ref() == Some(&(c, p.clone()))) {
                    self.cur = i;
                } else if let Some(Node::Req(r)) = ws.collections[c].node(&p) {
                    self.open.push(Open::new(r.clone(), Some((c, p))));
                    self.cur = self.open.len() - 1;
                }
                self.tab = 0;
            }
            Some(Act::AddReq(c, p)) => {
                if let Some(l) = ws.collections[c].list_mut(&p) {
                    l.push(Node::Req(Request::default()));
                    let mut at = p.clone();
                    at.push(l.len() - 1);
                    self.expanded.insert((c, p));
                    self.open.push(Open::new(Request::default(), Some((c, at))));
                    self.cur = self.open.len() - 1;
                    self.tab = 0;
                }
            }
            Some(Act::AddFolder(c, p)) => {
                if let Some(l) = ws.collections[c].list_mut(&p) {
                    l.push(Node::Folder(Folder { name: tr("at_new_folder").into(), ..Default::default() }));
                    let mut at = p.clone();
                    at.push(l.len() - 1);
                    self.expanded.insert((c, p));
                    self.sel = Some((c, at));
                }
            }
            Some(Act::Run(c)) => {
                self.runner.coll = c;
                self.tab = 4;
            }
            Some(Act::Export(c)) => {
                let (n, t) = (ws.collections[c].name.clone(), postman::export_collection(&ws.collections[c]));
                self.export(&n, "postman_collection", t);
            }
            None => {}
        }
        self.node_editor(ui, ws);
    }

    #[allow(clippy::too_many_arguments)]
    fn tree<A>(&mut self, ui: &mut Ui, ci: usize, items: &[Node], path: &mut Path, act: &mut dyn FnMut(A), open: &dyn Fn(usize, Path) -> A, add_req: &dyn Fn(usize, Path) -> A, add_folder: &dyn Fn(usize, Path) -> A) {
        for (i, n) in items.iter().enumerate() {
            path.push(i);
            let depth = path.len() as f32;
            match n {
                Node::Folder(f) => {
                    let ex = self.expanded.contains(&(ci, path.clone()));
                    ui.horizontal(|ui| {
                        ui.add_space(depth * 16.0);
                        if ui.small_button(if ex { "▾" } else { "▸" }).clicked {
                            if ex {
                                self.expanded.remove(&(ci, path.clone()));
                            } else {
                                self.expanded.insert((ci, path.clone()));
                            }
                        }
                        if ui.selectable(self.sel.as_ref() == Some(&(ci, path.clone())), format!("[{}]", f.name)).clicked {
                            self.sel = Some((ci, path.clone()));
                        }
                        if ui.small_button(tr("at_add_request")).clicked {
                            act(add_req(ci, path.clone()));
                        }
                        if ui.small_button(tr("at_add_folder")).clicked {
                            act(add_folder(ci, path.clone()));
                        }
                    });
                    if ex {
                        self.tree(ui, ci, &f.items, path, act, open, add_req, add_folder);
                    }
                }
                Node::Req(r) => {
                    ui.horizontal(|ui| {
                        ui.add_space(depth * 16.0 + 22.0);
                        ui.label_dim(RichText::new(format!("{:<7}", r.method)).monospace());
                        let resp = ui.selectable(self.sel.as_ref() == Some(&(ci, path.clone())), &r.name);
                        if resp.clicked {
                            self.sel = Some((ci, path.clone()));
                            act(open(ci, path.clone()));
                        }
                    });
                }
            }
            path.pop();
        }
    }

    /// Editor for the selected collection / folder / request: name, auth, variables, delete.
    fn node_editor(&mut self, ui: &mut Ui, ws: &mut Workspace) {
        let Some((c, p)) = self.sel.clone() else { return };
        if c >= ws.collections.len() {
            self.sel = None;
            return;
        }
        let sure = self.confirm.as_ref() == Some(&(c, p.clone()));
        let title = match ws.collections[c].node(&p) {
            _ if p.is_empty() => tr("at_collection"),
            Some(Node::Folder(_)) => tr("at_folder"),
            Some(Node::Req(_)) => tr("at_request"),
            None => {
                self.sel = None;
                return;
            }
        };
        let pressed = page::heading(ui, title, |ui, _| ui.button(if sure { tr("at_delete_sure") } else { tr("at_delete") }).clicked);
        if pressed && !sure {
            self.confirm = Some((c, p.clone()));
        }
        let delete = pressed && sure;
        if p.is_empty() {
            let coll = &mut ws.collections[c];
            look::card(ui, |ui| {
                field(ui, tr("at_name_label"), &mut coll.name, "");
                auth_ui(ui, &mut coll.auth, false, &mut |_| {});
                row(ui, tr("at_docs"), |ui| {
                    TextArea::new(&mut coll.docs).id(ui.make_id(("at-cdocs", c))).proportional().height(80.0).show(ui);
                });
            });
            look::heading(ui, tr("at_coll_vars"), |_| {});
            look::card(ui, |ui| kv_table(ui, "at-coll-vars", &mut coll.vars, false, true));
        } else {
            look::card(ui, |ui| match ws.collections[c].node_mut(&p) {
                Some(Node::Folder(f)) => {
                    field(ui, tr("at_name_label"), &mut f.name, "");
                    auth_ui(ui, &mut f.auth, false, &mut |_| {});
                }
                Some(Node::Req(r)) => field(ui, tr("at_name_label"), &mut r.name, ""),
                None => {}
            });
        }
        if delete {
            self.confirm = None;
            if p.is_empty() {
                ws.collections.remove(c);
                self.removed_collection(c);
                self.expanded.clear();
            } else if let Some(l) = ws.collections[c].list_mut(&p[..p.len() - 1]) {
                l.remove(p[p.len() - 1]);
                self.removed(c, &p);
                self.sel = None;
                self.expanded.retain(|(ec, ep)| *ec != c || !ep.starts_with(&p));
            }
        }
    }

    // ---- Environments tab ----

    fn envs_ui(&mut self, ui: &mut Ui, ws: &mut Workspace) {
        const COMBO_W: f32 = 180.0;
        let (mut del, mut exp) = (false, false);
        ws.active_env = ws.active_env.filter(|&i| i < ws.envs.len());
        page::heading(ui, tr("at_scope_env"), |ui, _| {
            if ui.button(tr("at_new_env")).clicked {
                ws.envs.push(Env { name: trf("at_env_n", &[&(ws.envs.len() + 1).to_string()]), vars: Vec::new() });
                ws.active_env = Some(ws.envs.len() - 1);
            }
            if ws.active_env.is_some() {
                del = ui.button(tr("at_delete")).clicked;
                exp = ui.button(tr("at_export")).clicked;
            }
            // The one requests use; "none" first.
            let names: Vec<&str> = std::iter::once(tr("at_no_env")).chain(ws.envs.iter().map(|e| e.name.as_str())).collect();
            if let Some(n) = pick(ui, "at-env-pick", ws.active_env.map_or(0, |i| i + 1), &names, COMBO_W) {
                ws.active_env = n.checked_sub(1);
            }
        });
        if let Some(i) = ws.active_env {
            let e = &mut ws.envs[i];
            look::card(ui, |ui| {
                field(ui, tr("at_name_label"), &mut e.name, "");
                kv_table(ui, "at-env", &mut e.vars, false, true);
            });
            if exp {
                let (n, t) = (e.name.clone(), postman::export_env(e));
                self.export(&n, "postman_environment", t);
            }
            if del {
                ws.envs.remove(i);
                ws.active_env = None;
            }
        }
        if self.msg.is_some() {
            look::strip(ui, |ui| note(ui, &self.msg));
        }
        look::heading(ui, tr("at_globals"), |_| {});
        look::card(ui, |ui| kv_table(ui, "at-globals", &mut ws.globals, false, true));
    }

    // ---- History, cookies ----

    fn history_ui(&mut self, ui: &mut Ui, ws: &mut Workspace, bottom: f32) {
        let clear = page::heading(ui, tr("at_history_list"), |ui, _| ui.button(tr("at_clear_history")).clicked);
        if clear {
            ws.history.clear();
        }
        let cols = [
            Column::new(tr("at_when"), 120.0).fixed_order(),
            Column::new(tr("at_ck_status"), 60.0).fixed_order(),
            Column::new("ms", 60.0).right().fixed_order(),
            Column::new(tr("at_method"), 70.0).fixed_order(),
            Column::new("URL", 240.0).min(160.0).fill(1.0).fixed_order(),
        ];
        let tip = |i: usize| ws.history.get(i).map(|h| h.req.url.clone());
        let out = page::rest(ui, bottom, LIST_MIN, |ui| {
            look::card_fill(ui, 0.0, 0.0, |ui| {
                Table::new("at-history", &cols).inset(look::INSET).row_tooltip(&tip).show(ui, ws.history.len(), |_| false, |i| {
                    let h = &ws.history[i];
                    vec![h.when.as_str().into(), RichText::new(h.status.to_string()).color(status_color(h.status)).into(), h.ms.to_string().into(), h.req.method.as_str().into(), h.req.url.as_str().into()]
                })
            })
        });
        if let Some(h) = out.clicked.and_then(|i| ws.history.get(i)) {
            self.open.push(Open::new(h.req.clone(), None));
            self.cur = self.open.len() - 1;
            self.tab = 0;
        }
    }

    fn cookies_ui(&mut self, ui: &mut Ui, ws: &mut Workspace, bottom: f32) {
        let clear = page::heading(ui, tr("at_saved"), |ui, _| ui.button(tr("at_clear_cookies")).clicked);
        if clear {
            ws.cookies.clear();
        }
        let now = vars::sc_api_time().0 as i64;
        ws.cookies.retain(|c| c.expires.is_none_or(|e| e > now));
        let cols = [
            Column::new(tr("at_domain"), 140.0).min(100.0).fill(1.0).fixed_order(),
            Column::new(tr("at_path"), 80.0).fixed_order(),
            Column::new(tr("at_name_label"), 100.0).fixed_order(),
            Column::new(tr("at_value"), 160.0).min(100.0).fill(1.0).fixed_order(),
            Column::new("", 130.0).fixed_order(),
            Column::new("", 40.0).fixed_order(),
        ];
        let tip = |i: usize| ws.cookies.get(i).map(|c| format!("{}{}\n{}", c.domain, c.path, c.value));
        let out = page::rest(ui, bottom, LIST_MIN, |ui| {
            look::card_fill(ui, 0.0, 0.0, |ui| {
                Table::new("at-cookies", &cols).inset(look::INSET).row_tooltip(&tip).show(ui, ws.cookies.len(), |_| false, |i| {
                    let c = &ws.cookies[i];
                    let flags: Vec<&str> = [(c.secure, "Secure"), (c.http_only, "HttpOnly")].into_iter().filter(|f| f.0).map(|f| f.1).collect();
                    vec![
                        format!("{}{}", if c.sub { "." } else { "" }, c.domain).into(),
                        c.path.as_str().into(),
                        c.name.as_str().into(),
                        sc_net::bytes::one_line(&c.value).to_string().into(),
                        flags.join(" ").into(),
                        Cell::Buttons(vec!["×".into()]),
                    ]
                })
            })
        });
        if let Some((i, ..)) = out.button {
            ws.cookies.remove(i);
        }
    }

    // ---- Runner ----

    fn runner_ui(&mut self, ui: &mut Ui, ws: &mut Workspace, bottom: f32) {
        let r = &mut self.runner;
        if ws.collections.is_empty() {
            look::strip(ui, |ui| ui.label_dim(tr("at_no_collections")));
            return;
        }
        r.coll = r.coll.min(ws.collections.len() - 1);
        let names: Vec<&str> = ws.collections.iter().map(|c| c.name.as_str()).collect();
        let running = r.run.as_ref().is_some_and(|x| !x.progress.lock().unwrap_or_else(|e| e.into_inner()).done);
        let pressed = page::heading(ui, tr("at_settings"), |ui, _| look::main_button(ui, if running { tr("at_stop") } else { tr("at_run") }, true).clicked);
        look::card(ui, |ui| {
            row(ui, tr("at_collection"), |ui| {
                let w = ui.available_width();
                if let Some(n) = pick(ui, "at-run-coll", r.coll, &names, w) {
                    r.coll = n;
                }
            });
            num_field(ui, tr("at_iterations"), &mut r.iterations);
            num_field(ui, tr("at_delay"), &mut r.delay);
            field(ui, tr("at_data_file"), &mut r.data, "C:\\data\\users.csv / .json");
            row(ui, "", |ui| {
                ui.checkbox(&mut r.stop_on_fail, tr("at_stop_on_fail"));
            });
            if let Some(e) = &r.error {
                ui.info_note(Note::Error, e);
            }
        });
        if pressed && running {
            if let Some(x) = &r.run {
                x.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        } else if pressed {
            r.error = None;
            let data = if r.data.trim().is_empty() { Ok(Vec::new()) } else { std::fs::read_to_string(r.data.trim().trim_matches('"')).map_err(|e| e.to_string()).and_then(|t| runner::data_rows(&t)) };
            match data {
                Ok(data) => {
                    let plan = runner::Plan {
                        coll: ws.collections[r.coll].clone(),
                        at: Vec::new(),
                        env: ws.active_env.and_then(|i| ws.envs.get(i)).map(|e| e.vars.clone()).unwrap_or_default(),
                        globals: ws.globals.clone(),
                        cookies: ws.cookies.clone(),
                        iterations: r.iterations.trim().parse().unwrap_or(1),
                        data,
                        delay_ms: r.delay.trim().parse().unwrap_or(0),
                        stop_on_fail: r.stop_on_fail,
                    };
                    r.run = Some(runner::start(plan, ui.repaint_handle()));
                    r.applied = false;
                }
                Err(e) => r.error = Some(e),
            }
        }
        let progress = r.run.as_ref().map(|x| x.progress.lock().unwrap_or_else(|e| e.into_inner()));
        let summary = progress.as_ref().map(|p| {
            let passed = p.rows.iter().filter(|x| x.passed()).count();
            trf("at_run_summary", &[&p.rows.len().to_string(), &p.total.to_string(), &passed.to_string(), &(p.rows.len() - passed).to_string()])
        });
        page::heading(ui, tr("at_results"), |ui, _| {
            if let Some(t) = &summary {
                ui.add_space(look::INSET);
                ui.label_dim(t);
            }
        });
        if let Some(p) = progress.as_ref().filter(|p| !p.done) {
            look::strip(ui, |ui| ui.progress_bar(p.rows.len() as f32 / p.total.max(1) as f32, None));
        }
        let pal = sc_api::palette();
        page::rest(ui, bottom, LIST_MIN, |ui| {
            list(ui, "at-results", |ui| {
                for x in progress.iter().flat_map(|p| &p.rows) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(if x.passed() { "✓" } else { "✗" }).color(if x.passed() { pal.accent_text() } else { pal.error }));
                        ui.label_dim(format!("#{}", x.iteration));
                        ui.label(RichText::new(x.status.to_string()).color(status_color(x.status)).monospace());
                        ui.label_dim(format!("{} ms", x.ms));
                        ui.label(format!("{} {}", x.method, x.name));
                    });
                    if let Some(e) = &x.error {
                        ui.label(RichText::new(format!("      {e}")).color(pal.error));
                    }
                    for (_, t) in x.checks.iter().filter(|c| !c.0) {
                        ui.label(RichText::new(format!("      {t}")).color(pal.error));
                    }
                }
            });
        });
        let Some(p) = progress else { return };
        // At the end, variables and cookies the run set go into the workspace.
        if p.done && !r.applied {
            r.applied = true;
            let (sets, cookies) = (p.sets.clone(), p.cookies.clone());
            drop(p);
            let origin = Some((r.coll, Vec::new()));
            for (scope, k, v) in sets {
                set_var(ws, &origin, scope, &k, &v);
            }
            if !cookies.is_empty() {
                ws.cookies = cookies;
            }
        }
    }
}

// ---- request editors ----

fn tab_title(o: &Open) -> String {
    let name = if o.req.name.is_empty() { "?" } else { &o.req.name };
    let mut t: String = name.chars().take(TAB_NAME).collect();
    if t.len() < name.len() || o.live.is_some() {
        t.push('…');
    }
    format!("{} {t}", o.req.method)
}

/// The open part of request `i`: params, headers, body...
fn request_part(ui: &mut Ui, o: &mut Open, ws: &Workspace, i: usize) {
    let rp0 = ui.repaint_handle();
    match o.rtab {
        0 => kv_table(ui, "at-params", &mut o.req.params, false, false),
        1 => kv_table(ui, "at-headers", &mut o.req.headers, false, false),
        2 => look::full(ui, |ui| body_ui(ui, &mut o.req.body)),
        3 => auth_ui(ui, &mut o.req.auth, o.token.is_some(), &mut |a| {
            let slot: TokenSlot = Arc::default();
            let (s2, a, v, st, rp) = (slot.clone(), a.clone(), vars_for(ws, &o.origin), o.req.settings.clone(), rp0.clone());
            std::thread::spawn(move || {
                let res = http::oauth2_token(&a, &v, &st, &std::sync::atomic::AtomicBool::new(false));
                *s2.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
                rp.request();
            });
            o.token = Some(slot);
        }),
        4 => look::full(ui, |ui| checks_ui(ui, &mut o.req.checks)),
        5 => look::full(ui, |ui| extract_ui(ui, &mut o.req.extracts)),
        6 => settings_ui(ui, &mut o.req.settings),
        7 => look::full(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(n) = pick(ui, "at-lang", o.lang, &codegen::LANGS, 200.0) {
                    o.lang = n;
                }
                if ui.button(tr("at_copy")).clicked {
                    ui.memory().clipboard_set(&o.code);
                }
            });
            let v = vars_for(ws, &o.origin);
            let a = auth_for(ws, &o.origin, &o.req.auth);
            o.code = match http::prepare(&o.req, &a, &v, &ws.cookies) {
                Ok(p) => codegen::generate(o.lang, &p),
                Err(e) => e,
            };
            TextArea::new(&mut o.code).id(ui.make_id("at-code")).read_only(true).height(160.0).show(ui);
        }),
        _ => look::full(ui, |ui| {
            TextArea::new(&mut o.req.docs).id(ui.make_id(("at-docs", i))).proportional().height(160.0).show(ui);
        }),
    }
}

fn body_ui(ui: &mut Ui, b: &mut Body) {
    ui.horizontal(|ui| {
        for (k, name) in BODY_KINDS {
            if ui.radio(b.kind == k, name).clicked {
                b.kind = k;
            }
        }
    });
    match b.kind {
        BodyKind::None => ui.label_dim(tr("at_no_body")).union(guirust::ui::Response::default()),
        BodyKind::FormData => {
            kv_rows(ui, "at-form", &mut b.form, true, false);
            guirust::ui::Response::default()
        }
        BodyKind::Urlencoded => {
            kv_rows(ui, "at-urlenc", &mut b.urlencoded, false, false);
            guirust::ui::Response::default()
        }
        BodyKind::Raw => {
            ui.horizontal(|ui| {
                let names: Vec<&str> = RAW_TYPES.iter().map(|t| t.0).collect();
                if let Some(n) = pick(ui, "at-raw-type", b.raw_type, &names, 140.0) {
                    b.raw_type = n;
                }
                if b.raw_type == 1 && ui.button(tr("at_beautify")).clicked {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&b.raw) {
                        b.raw = serde_json::to_string_pretty(&v).unwrap_or_default();
                    }
                }
            });
            TextArea::new(&mut b.raw).id(ui.make_id("at-raw")).line_numbers(true).height(140.0).show(ui);
            if b.raw_type == 1 && !b.raw.trim().is_empty() && !b.raw.contains("{{") {
                if let Err(e) = serde_json::from_str::<serde_json::Value>(&b.raw) {
                    ui.info_note(Note::Warn, &format!("JSON: {e}"));
                }
            }
            guirust::ui::Response::default()
        }
        BodyKind::Binary => {
            field(ui, tr("at_file_path"), &mut b.file, "C:\\path\\to\\file.bin");
            guirust::ui::Response::default()
        }
        BodyKind::GraphQl => {
            ui.label_dim(tr("at_gql_query"));
            TextArea::new(&mut b.gql_query).id(ui.make_id("at-gql")).line_numbers(true).height(110.0).show(ui);
            ui.label_dim(tr("at_gql_vars"));
            TextArea::new(&mut b.gql_vars).id(ui.make_id("at-gqlv")).height(60.0).show(ui);
            guirust::ui::Response::default()
        }
    };
}

fn auth_ui(ui: &mut Ui, a: &mut Auth, fetching: bool, get_token: &mut dyn FnMut(&Auth)) {
    let names: Vec<&str> = AUTH_KINDS.iter().map(|k| if k.1.starts_with("at_") { tr(k.1) } else { k.1 }).collect();
    let cur = AUTH_KINDS.iter().position(|k| k.0 == a.kind).unwrap_or(0);
    row(ui, tr("at_auth_type"), |ui| {
        let w = ui.available_width();
        if let Some(n) = pick(ui, "at-auth-kind", cur, &names, w) {
            a.kind = AUTH_KINDS[n].0;
        }
    });
    if a.kind == AuthKind::Inherit {
        look::full(ui, |ui| ui.label_wrapped(tr("at_auth_inherit")));
    }
    for fd in auth_fields(a.kind) {
        // username/password only matter for the password grant.
        if a.kind == AuthKind::OAuth2 && matches!(fd.key, "username" | "password") && a.get("grant") != "password" {
            continue;
        }
        if a.kind == AuthKind::OAuth2 && matches!(fd.key, "authUrl" | "redirectUri") && a.get("grant") != "authorization_code" {
            continue;
        }
        let v = a.f.entry(fd.key.to_string()).or_default();
        row(ui, tr(fd.label), |ui| {
            let w = ui.available_width();
            if fd.choices.is_empty() {
                TextEdit::new(v).id(ui.make_id(("at-auth", fd.key))).hint(fd.default).password(fd.secret).width(w).show(ui);
            } else {
                let cur = fd.choices.iter().position(|c| *c == v.as_str()).or_else(|| fd.choices.iter().position(|c| *c == fd.default)).unwrap_or(0);
                if let Some(n) = pick(ui, &format!("at-auth-{}", fd.key), cur, fd.choices, w) {
                    *v = fd.choices[n].to_string();
                }
            }
        });
    }
    if a.kind == AuthKind::OAuth2 {
        row(ui, "", |ui| {
            ui.set_enabled(!fetching);
            if ui.button(if fetching { tr("at_token_wait") } else { tr("at_get_token") }).clicked {
                get_token(a);
            }
            ui.set_enabled(true);
        });
        look::full(ui, |ui| ui.label_wrapped(tr("at_oauth2_note")));
    }
    if matches!(a.kind, AuthKind::Basic | AuthKind::Digest | AuthKind::Bearer | AuthKind::ApiKey) {
        look::full(ui, |ui| ui.label_wrapped(tr("at_auth_tls_note")));
    }
}

fn checks_ui(ui: &mut Ui, list: &mut Vec<Check>) {
    let kinds: Vec<&str> = CHECK_KINDS.iter().map(|k| tr(k.1)).collect();
    let ops: Vec<&str> = OP_LABELS.iter().map(|k| tr(k)).collect();
    let (kinds_w, ops_w) = (look::combo_width(ui, &kinds, 150.0), look::combo_width(ui, &ops, 120.0));
    let mut del = None;
    for (i, c) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.checkbox(&mut c.on, "");
            let cur = CHECK_KINDS.iter().position(|k| k.0 == c.kind).unwrap_or(0);
            if let Some(n) = pick_wide(ui, &format!("at-ck-{i}"), cur, &kinds, kinds_w) {
                c.kind = CHECK_KINDS[n].0;
            }
            if matches!(c.kind, CheckKind::Header | CheckKind::Json) {
                TextEdit::new(&mut c.target).id(ui.make_id(("at-ckt", i))).hint(if c.kind == CheckKind::Json { "$.data[0].id" } else { "Content-Type" }).width(140.0).show(ui);
            }
            if let Some(n) = pick_wide(ui, &format!("at-cko-{i}"), c.op, &ops, ops_w) {
                c.op = n;
            }
            let w = (ui.available_width() - 30.0).max(60.0);
            TextEdit::new(&mut c.value).id(ui.make_id(("at-ckv", i))).hint(tr("at_value")).width(w).show(ui);
            if ui.button("×").clicked {
                del = Some(i);
            }
        });
    }
    if let Some(i) = del {
        list.remove(i);
    }
    if ui.button(tr("at_add_check")).clicked {
        list.push(Check { on: true, value: "200".into(), ..Default::default() });
    }
}

fn extract_ui(ui: &mut Ui, list: &mut Vec<Extract>) {
    ui.label_dim(tr("at_extract_note"));
    let froms: Vec<&str> = FROMS.iter().map(|k| tr(k.1)).collect();
    let scopes = [tr("at_scope_env"), tr("at_scope_coll"), tr("at_scope_global")];
    let (froms_w, scopes_w) = (look::combo_width(ui, &froms, 120.0), look::combo_width(ui, &scopes, 110.0));
    let mut del = None;
    for (i, e) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.checkbox(&mut e.on, "");
            TextEdit::new(&mut e.var).id(ui.make_id(("at-exv", i))).hint(tr("at_var_name")).width(120.0).show(ui);
            let cur = FROMS.iter().position(|k| k.0 == e.from).unwrap_or(0);
            if let Some(n) = pick_wide(ui, &format!("at-exf-{i}"), cur, &froms, froms_w) {
                e.from = FROMS[n].0;
            }
            if matches!(e.from, From::Json | From::Header | From::Cookie) {
                TextEdit::new(&mut e.path).id(ui.make_id(("at-exp", i))).hint("$.token").width(140.0).show(ui);
            }
            let sc = match e.scope {
                Scope::Environment => 0,
                Scope::Collection => 1,
                Scope::Global => 2,
            };
            if let Some(n) = pick_wide(ui, &format!("at-exs-{i}"), sc, &scopes, scopes_w) {
                e.scope = [Scope::Environment, Scope::Collection, Scope::Global][n];
            }
            if ui.button("×").clicked {
                del = Some(i);
            }
        });
    }
    if let Some(i) = del {
        list.remove(i);
    }
    if ui.button(tr("at_add_extract")).clicked {
        list.push(Extract { on: true, ..Default::default() });
    }
}

fn settings_ui(ui: &mut Ui, s: &mut Settings) {
    row(ui, "", |ui| {
        ui.checkbox(&mut s.follow, tr("at_follow"));
    });
    let n = |ui: &mut Ui, label: &str, v: &mut u64| {
        let mut t = v.to_string();
        row(ui, label, |ui| {
            if TextEdit::new(&mut t).width(120.0).show(ui).changed {
                *v = t.trim().parse().unwrap_or(*v);
            }
        });
    };
    let mut mr = s.max_redirects as u64;
    n(ui, tr("at_max_redirects"), &mut mr);
    s.max_redirects = mr.min(100) as u32;
    n(ui, tr("at_timeout"), &mut s.timeout_ms);
    n(ui, tr("at_max_body"), &mut s.max_body);
    row(ui, "", |ui| {
        ui.checkbox(&mut s.verify, tr("at_verify"));
    });
    if !s.verify {
        ui.info_note(Note::Warn, tr("at_no_verify_warn"));
    }
    row(ui, "", |ui| {
        ui.checkbox(&mut s.cookies, tr("at_cookies_on"));
    });
}

const VIEW_W: f32 = 120.0;
const VIEWS: [&str; 3] = ["at_view_pretty", "at_view_raw", "Hex"];

/// Heading with the outcome, and the response over the rest of the page; there before
/// the first send too.
fn response_ui(ui: &mut Ui, o: &mut Open, bottom: f32) {
    let state = match &o.resp {
        Some(r) => {
            let mut t = format!("{} {} · {} ms · {}", r.status, r.reason, r.ms, sc_api::fmt_size(r.size));
            for (on, k) in [(r.truncated, "at_truncated"), (o.live.is_some(), "at_receiving")] {
                if on {
                    t += &format!(" · {}", tr(k));
                }
            }
            t
        }
        None if o.live.is_some() => tr("at_waiting").into(),
        None => String::new(),
    };
    page::heading(ui, tr("at_response"), |ui, _| {
        ui.set_enabled(o.resp.is_some());
        if ui.button(tr("at_copy")).clicked {
            if let Some(r) = &o.resp {
                ui.memory().clipboard_set(&r.text());
            }
        }
        ui.set_enabled(true);
        ui.label_dim(state);
    });
    if let Some(e) = &o.error {
        look::strip(ui, |ui| ui.info_note(Note::Error, e));
    }
    if o.resp.is_none() {
        page::rest(ui, bottom, RESPONSE_MIN, |ui| look::card_fill(ui, 0.0, 0.0, |_| {}));
        return;
    }
    let events = o.resp.as_ref().map_or(0, |r| r.events.len());
    let passed = o.results.iter().filter(|c| c.0).count();
    let checks = if o.results.is_empty() { tr("at_checks").to_string() } else { format!("{} {passed}/{}", tr("at_checks"), o.results.len()) };
    let events = counted(tr("at_events"), events);
    let titles = [tr("at_body"), tr("at_headers"), tr("at_cookies"), checks.as_str(), events.as_str(), tr("at_sent")];
    look::sub_tabs(ui, "at-otab", &mut o.otab, &titles);
    if o.otab == 0 {
        look::card(ui, |ui| body_tools(ui, o));
    }
    page::rest(ui, bottom, RESPONSE_MIN, |ui| response_part(ui, o));
}

/// How the body is shown, and saving it to a file.
fn body_tools(ui: &mut Ui, o: &mut Open) {
    let Some(r) = &o.resp else { return };
    look::line(ui, |ui| {
        if let Some(n) = pick(ui, "at-view", o.view, &VIEWS.map(tr), VIEW_W) {
            o.view = n;
        }
        let w = field_w(ui, button_w(ui, tr("at_save_body")));
        TextEdit::new(&mut o.save_path).hint(tr("at_save_body_hint")).width(w).show(ui);
        if ui.button(tr("at_save_body")).clicked && !o.save_path.trim().is_empty() {
            let to = o.save_path.trim().trim_matches('"').to_string();
            let res = match &r.spill {
                Some(f) => std::fs::copy(f, &to).map(|_| ()),
                None => std::fs::write(&to, &r.body),
            };
            o.note = Some(match res {
                Ok(()) => (false, trf("at_exported", &[&to])),
                Err(e) => (true, format!("{to}: {e}")),
            });
        }
    });
    if let Some(p) = &r.spill {
        look::full(ui, |ui| ui.label_wrapped(&trf("at_spilled", &[&p.to_string_lossy()])));
    }
}

fn response_part(ui: &mut Ui, o: &mut Open) {
    let Some(r) = &o.resp else { return };
    let h = ui.available_height();
    match o.otab {
        0 => {
            let key = (r.size, o.view, r.body.len());
            if o.shown_key != key {
                o.shown_key = key;
                o.shown = match o.view {
                    0 => serde_json::from_slice::<serde_json::Value>(&r.body).ok().and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or_else(|| sc_net::bytes::show(&r.body)),
                    1 => sc_net::bytes::show(&r.body),
                    _ => sc_net::bytes::hex_dump(&r.body[..r.body.len().min(256 << 10)]),
                };
            }
            let id = ui.make_id("at-resp");
            page::editor(ui, TextArea::new(&mut o.shown).id(id).read_only(true).line_numbers(true).height(h));
        }
        1 => list(ui, "at-rheaders", |ui| {
            ui.label_dim(format!("{} · TTFB {} ms", r.version, r.ttfb_ms));
            for (k, v) in &r.headers {
                ui.horizontal(|ui| {
                    ui.label_dim(k);
                    ui.label(v);
                });
            }
            if r.redirects.len() > 1 {
                ui.separator();
                ui.label_dim(tr("at_redirects"));
                for u in &r.redirects {
                    ui.label(u);
                }
            }
        }),
        2 => list(ui, "at-rcookies", |ui| {
            for (_, v) in r.headers.iter().filter(|h| h.0.eq_ignore_ascii_case("set-cookie")) {
                ui.label(v);
            }
        }),
        3 => list(ui, "at-rchecks", |ui| {
            let pal = sc_api::palette();
            for (ok, t) in &o.results {
                ui.label(RichText::new(format!("{} {t}", if *ok { "✓" } else { "✗" })).color(if *ok { pal.accent_text() } else { pal.error }));
            }
        }),
        4 => list(ui, "at-revents", |ui| {
            for e in r.events.iter().rev().take(500) {
                ui.horizontal(|ui| {
                    ui.label_dim(&e.time);
                    if !e.name.is_empty() {
                        ui.label(RichText::new(&e.name).strong());
                    }
                    if !e.id.is_empty() {
                        ui.label_dim(format!("id={}", e.id));
                    }
                });
                ui.label(sc_net::bytes::one_line(&e.data));
            }
        }),
        _ => {
            let mut raw = r.sent.raw();
            let id = ui.make_id("at-sent");
            page::editor(ui, TextArea::new(&mut raw).id(id).read_only(true).height(h));
        }
    }
}

impl Pane for Bench {
    fn title(&self) -> String {
        tr("at_title").into()
    }

    fn ui(&mut self, ui: &mut Ui) {
        let mut g = global();
        if g.locked {
            ui.info_note(Note::Info, tr("at_locked"));
            if ui.button(tr("at_unlock")).clicked {
                sc_api::vault().ask_unlock();
            }
            return;
        }
        if let Some(e) = g.error.clone() {
            look::strip(ui, |ui| ui.info_note(Note::Error, &e));
        }
        let titles = [tr("at_tab_request"), tr("at_tab_collections"), tr("at_tab_envs"), tr("at_tab_history"), tr("at_tab_runner"), tr("at_tab_cookies")];
        let before = self.tab;
        look::tabs(ui, "at-tabs", &mut self.tab, &titles);
        if self.tab != before {
            self.msg = None;
        }
        // A damaged vault is not overwritten with an empty workspace.
        let Some(mut ws) = g.ws.take() else { return };
        self.poll(&mut ws);
        page::page(ui, "at-main", |ui, bottom| match self.tab {
            0 => self.request_ui(ui, &mut ws, bottom),
            1 => self.collections_ui(ui, &mut ws),
            2 => self.envs_ui(ui, &mut ws),
            3 => self.history_ui(ui, &mut ws, bottom),
            4 => self.runner_ui(ui, &mut ws, bottom),
            _ => self.cookies_ui(ui, &mut ws, bottom),
        });
        g.ws = Some(ws);
        g.save(false);
        // A pending save, or a request in flight, needs another look later.
        if self.open.iter().any(|o| o.live.is_some() || o.token.is_some()) || g.saved != store::text(g.ws.as_ref().unwrap_or(&Workspace::default())) {
            ui.repaint_handle().request_after(std::time::Duration::from_millis(500));
        }
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        for o in &self.open {
            if let Some(l) = &o.live {
                l.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if let Some(r) = &self.runner.run {
            r.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        global().save(true);
    }
}

/// The test host, with a vault in memory.
#[cfg(test)]
fn test_host() {
    struct MemVault(Mutex<Option<String>>);
    impl sc_api::Vault for MemVault {
        fn read(&self) -> Result<Option<String>, sc_api::VaultLocked> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn write(&self, text: &str) -> std::io::Result<()> {
            *self.0.lock().unwrap() = Some(text.into());
            Ok(())
        }
        fn ask_unlock(&self) {}
    }
    sc_net::testing::host();
    sc_api::set_vault(Box::new(MemVault(Mutex::new(None))));
}

/// "+" opens a request, "×" closes one, and "Send" sends: the answer comes into the
/// response's place, which is there before too.
#[cfg(test)]
#[test]
fn open_send_and_close() {
    use guirust::geom::pos;
    use std::io::{Read, Write};
    struct A(Bench);
    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }
    test_host();
    {
        let mut g = global();
        (g.locked, g.error) = (false, None);
        let ws = Workspace::default();
        g.saved = store::text(&ws);
        g.ws = Some(ws);
    }
    let Ok(l) = std::net::TcpListener::bind("127.0.0.1:0") else { return }; // no sockets here
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut c, _)) = l.accept() {
            let _ = c.read(&mut [0u8; 4096]);
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi");
        }
    });
    let mut h = guirust::testing::Harness::new(A(Bench::default()), (700.0, 700.0));
    h.step();
    // The tabs of the open requests are under the page's tabs.
    let click = |h: &mut guirust::testing::Harness<A>, mut xs: Box<dyn Iterator<Item = i32>>, y: f32, done: &dyn Fn(&Bench) -> bool| {
        xs.any(|x| {
            h.click(pos(x as f32, y));
            h.step();
            done(&h.app.0)
        })
    };
    assert!(click(&mut h, Box::new((10..400).step_by(8)), 60.0, &|b| b.open.len() == 2), "+ opens one");
    assert_eq!(h.app.0.cur, 1);
    h.app.0.open[1].req.url = format!("http://{addr}/");
    h.step();
    assert!(click(&mut h, Box::new((640..690).rev().step_by(8)), 96.0, &|b| b.open[1].live.is_some() || b.open[1].resp.is_some()), "Send sends");
    for _ in 0..200 {
        if h.app.0.open[1].resp.is_some() && h.app.0.open[1].live.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        h.step();
    }
    h.step();
    assert_eq!(h.app.0.open[1].resp.as_ref().map(|r| r.status), Some(200), "{:?}", h.app.0.open[1].error);
    assert_eq!(h.app.0.open[1].shown, "hi");
    assert!(click(&mut h, Box::new((640..690).rev().step_by(8)), 132.0, &|b| b.open.len() == 1), "× closes it");
    assert_eq!(h.app.0.cur, 0);
}

/// Pictures of every tab and sub-tab, narrow and wide:
/// `SC_PICS=<dir> cargo test -p ext_apitest pictures -- --ignored`.
#[cfg(test)]
#[test]
#[ignore]
fn pictures() {
    let Some(dir) = std::env::var_os("SC_PICS") else { return };
    let dir = std::path::PathBuf::from(dir);
    test_host();
    let long = "C:\\Users\\Valaki\\Nagyon\\Hosszu\\Utvonal\\amiben\\nincs\\szokoz\\sehol\\de\\megis\\ki\\kell\\ferjen\\file.json: connection refused (os error 10061) after 3 retries";
    {
        let mut g = global();
        g.locked = false;
        g.error = None;
        let mut ws = Workspace::default();
        let mut req = Request { name: "Felhasználók listázása nagyon hosszú névvel".into(), url: "https://api.example.com/v1/users?page=1&per_page=100&sort=created_at&filter={{missing_variable}}".into(), ..Default::default() };
        req.headers = vec![Kv::new("Authorization", "Bearer {{token}}"), Kv::new("X-Very-Long-Header-Name-For-Testing", long)];
        req.checks = vec![Check { on: true, kind: CheckKind::Json, target: "$.data[0].attributes.name".into(), op: 0, value: "valami".into() }];
        req.extracts = vec![Extract { on: true, var: "token".into(), from: From::Json, path: "$.access_token".into(), scope: Scope::Environment }];
        req.auth = Auth { kind: AuthKind::OAuth2, ..Default::default() };
        let folder = Folder { name: "Nagyon hosszú mappanév, ami nem fér ki egy sorba".into(), items: vec![Node::Req(req.clone())], ..Default::default() };
        ws.collections.push(Collection { name: "Gyűjtemény hosszú névvel".into(), items: vec![Node::Folder(folder), Node::Req(req.clone())], vars: vec![Kv::new("base", long)], ..Default::default() });
        ws.envs.push(Env { name: "fejlesztői környezet".into(), vars: vec![Kv::new("token", "abc")] });
        ws.active_env = Some(0);
        ws.globals.push(Kv::new("g", long));
        for i in 0..3 {
            ws.history.push(HistoryEntry { when: "12:00:00.000".into(), status: 200 + i * 100, ms: 1234, req: req.clone() });
        }
        ws.cookies.push(Cookie { domain: "nagyon.hosszu.aldomain.example.com".into(), sub: true, path: "/api/v1/very/long/path".into(), name: "session".into(), value: long.into(), secure: true, http_only: true, expires: None });
        g.saved = store::text(&ws);
        g.ws = Some(ws);
    }
    let resp = http::Resp {
        status: 404,
        reason: "Not Found".into(),
        version: "HTTP_11".into(),
        url: "https://api.example.com/v1/users".into(),
        headers: vec![("Content-Type".into(), "application/json".into()), ("X-Request-Id".into(), long.into()), ("Set-Cookie".into(), format!("session={long}; Path=/; HttpOnly"))],
        body: format!("{{\"error\":\"{}\",\"items\":[1,2,3]}}", long.replace('\\', "/")).into_bytes(),
        size: 300,
        ms: 1234,
        ttfb_ms: 200,
        truncated: true,
        events: vec![http::Event { time: "12:00:00.000".into(), name: "update".into(), id: "7".into(), data: long.into() }],
        ..Default::default()
    };
    for w in [360.0, 640.0] {
        for tab in 0..6 {
            let mut b = Bench::default();
            b.tab = tab;
            b.msg = Some((true, long.into()));
            b.expanded.insert((0, vec![]));
            b.expanded.insert((0, vec![0]));
            b.sel = Some((0, vec![]));
            b.runner.error = Some(long.into());
            let gw = global().ws.clone().unwrap_or_default();
            let o = &mut b.open[0];
            o.req = gw.collections[0].items.get(1).and_then(|n| if let Node::Req(r) = n { Some(r.clone()) } else { None }).unwrap_or_default();
            o.origin = Some((0, vec![1]));
            o.resp = Some(resp.clone());
            o.error = Some(long.into());
            o.results = vec![(false, format!("$.data[0].attributes.name equals valami — actual: {long}")), (true, "status equals 404".into())];
            o.note = Some((true, long.into()));
            if tab == 0 {
                for rt in 0..9 {
                    b.open[0].rtab = rt;
                    b.open[0].otab = rt % 6;
                    sc_net::testing::shoot(&dir, &format!("at_0_{rt}_{w}"), (w, 1000.0), &mut |ui| b.ui(ui));
                }
            } else {
                sc_net::testing::shoot(&dir, &format!("at_{tab}_{w}"), (w, 900.0), &mut |ui| b.ui(ui));
            }
        }
    }
}

/// The rows of checks and variables stay on the page in the longest words, too.
#[test]
fn the_rows_with_dropdowns_fit_in_every_language() {
    sc_net::testing::host();
    for (code, t) in sc_net::testing::langs(env!("CARGO_MANIFEST_DIR")) {
        sc_net::testing::draw((700.0, 200.0), &mut |ui| {
            let widest = |ui: &Ui, keys: &[&str], least: f32| look::combo_width(ui, &keys.iter().map(|k| t[*k].as_str()).collect::<Vec<_>>(), least);
            let (gap, room) = (ui.style().spacing.x, ui.available_width() - ui.style().padding.x * 2.0);
            let kinds: Vec<&str> = CHECK_KINDS.iter().map(|k| k.1).collect();
            let check = 24.0 + widest(ui, &kinds, 150.0) + 140.0 + widest(ui, &OP_LABELS, 120.0) + 60.0 + 30.0 + gap * 5.0;
            let froms: Vec<&str> = FROMS.iter().map(|k| k.1).collect();
            let var = 24.0 + 120.0 + widest(ui, &froms, 120.0) + 140.0 + widest(ui, &["at_scope_env", "at_scope_coll", "at_scope_global"], 110.0) + 30.0 + gap * 5.0;
            assert!(check <= room && var <= room, "{code}: {check} and {var} in {room}");
        });
    }
}
