//! Extension: API testing in the style of Postman (for testing only). Requests with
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

use guirust::ui::{Note, RichText, ScrollArea, TextArea, TextEdit, Ui};
use model::*;
use sc_api::{tr, trf, Command, Ctx, Outcome, Pane, Plugin};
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

const LW: f32 = 120.0;

fn row(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui)) {
    ui.form_row(label, LW, f);
}

fn field(ui: &mut Ui, label: &str, text: &mut String, hint: &str) {
    row(ui, label, |ui| {
        let w = ui.available_width();
        TextEdit::new(text).hint(hint).width(w).show(ui);
    });
}

/// Tabs; they wrap onto more rows when the column is narrow (GUIRUST).
fn tab_bar(ui: &mut Ui, salt: &str, sel: &mut usize, titles: &[&str]) {
    ui.tabs(salt, sel, titles);
}

/// A dropdown over `items`; returns the picked index.
fn pick(ui: &mut Ui, salt: &str, cur: usize, items: &[&str], w: f32) -> Option<usize> {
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

/// Key–value rows: enabled, key, value, (file), remove; an empty row adds a new one.
fn kv_table(ui: &mut Ui, salt: &str, list: &mut Vec<Kv>, files: bool, secrets: bool) {
    let mut remove = None;
    let w = ui.available_width();
    let extra = if files || secrets { 60.0 } else { 0.0 };
    let kw = ((w - 70.0 - extra) * 0.4).max(60.0);
    let vw = (w - 70.0 - extra - kw).max(60.0);
    for (i, k) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.checkbox(&mut k.on, "");
            TextEdit::new(&mut k.key).id(ui.make_id((salt, "k", i))).hint(tr("at_key")).width(kw).show(ui);
            TextEdit::new(&mut k.value).id(ui.make_id((salt, "v", i))).hint(if k.file { tr("at_file_path") } else { tr("at_value") }).password(k.secret).width(vw).show(ui);
            if files {
                ui.checkbox(&mut k.file, tr("at_file"));
            }
            if secrets {
                ui.checkbox(&mut k.secret, tr("at_secret"));
            }
            if ui.small_button("×").clicked {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        list.remove(i);
    }
    if ui.small_button(tr("at_add_row")).clicked {
        list.push(Kv::new("", ""));
    }
}

fn status_color(code: u16) -> guirust::geom::Color {
    let p = sc_api::palette();
    match code {
        200..=299 => p.accent,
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
    env_sel: Option<usize>,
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
            env_sel: None,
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

    fn request_ui(&mut self, ui: &mut Ui, ws: &mut Workspace) {
        // Open request tabs.
        let mut close = None;
        ui.horizontal(|ui| {
            for (i, o) in self.open.iter().enumerate() {
                let busy = if o.live.is_some() { " …" } else { "" };
                let name = format!("{} {}{busy}", o.req.method, if o.req.name.is_empty() { "?" } else { &o.req.name });
                if ui.toggle_button(i == self.cur, name).clicked {
                    self.cur = i;
                }
                if self.open.len() > 1 && ui.small_button("×").clicked {
                    close = Some(i);
                }
            }
            if ui.small_button("+").clicked {
                self.open.push(Open::new(Request::default(), None));
                self.cur = self.open.len() - 1;
            }
        });
        if let Some(i) = close {
            if let Some(l) = &self.open[i].live {
                l.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            self.open.remove(i);
            self.cur = self.cur.min(self.open.len() - 1);
        }
        let i = self.cur;
        let busy = self.open[i].live.is_some();
        let mut send = false;
        {
            let o = &mut self.open[i];
            ui.horizontal(|ui| {
                let m = METHODS.iter().position(|x| *x == o.req.method).unwrap_or(0);
                if let Some(n) = pick(ui, "at-method", m, &METHODS, 92.0) {
                    o.req.method = METHODS[n].into();
                }
                let w = (ui.available_width() - 150.0).max(120.0);
                TextEdit::new(&mut o.req.url).id(ui.make_id(("at-url", i))).hint("https://api.example.com/v1/users?page=1").width(w).show(ui);
                if busy {
                    if ui.button(tr("at_cancel")).clicked {
                        if let Some(l) = &o.live {
                            l.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                } else if ui.button(tr("at_send")).clicked {
                    send = true;
                }
            });
            if ui.input().key_pressed(&guirust::winit::keyboard::Key::Named(guirust::winit::keyboard::NamedKey::Enter)) && ui.input().mods.ctrl && !busy {
                send = true;
            }
            let v = vars_for(ws, &o.origin);
            let missing = v.missing(&format!("{} {}", o.req.url, o.req.headers.iter().map(|h| h.value.as_str()).collect::<Vec<_>>().join(" ")));
            if !missing.is_empty() {
                ui.info_note(Note::Warn, &trf("at_missing_vars", &[&missing.join(", ")]));
            }
        }
        if send {
            self.send(i, ws, ui);
        }
        self.save_row(ui, ws, i);
        let o = &mut self.open[i];
        let titles = [tr("at_params"), tr("at_headers"), tr("at_body"), tr("at_auth"), tr("at_checks"), tr("at_extract"), tr("at_settings"), tr("at_code"), tr("at_docs")];
        tab_bar(ui, "at-rtab", &mut o.rtab, &titles);
        let rp0 = ui.repaint_handle();
        match o.rtab {
            0 => {
                ui.label_dim(tr("at_params_note"));
                kv_table(ui, "at-params", &mut o.req.params, false, false);
            }
            1 => kv_table(ui, "at-headers", &mut o.req.headers, false, false),
            2 => body_ui(ui, &mut o.req.body),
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
            4 => checks_ui(ui, &mut o.req.checks),
            5 => extract_ui(ui, &mut o.req.extracts),
            6 => settings_ui(ui, &mut o.req.settings),
            7 => {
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
                TextArea::new(&mut o.code).id(ui.make_id("at-code")).read_only(true).height(220.0).show(ui);
            }
            _ => {
                field(ui, tr("at_name_label"), &mut o.req.name, "");
                TextArea::new(&mut o.req.docs).id(ui.make_id(("at-docs", i))).proportional().height(160.0).show(ui);
            }
        }
        if let Some((err, m)) = &o.note {
            ui.info_note(if *err { Note::Error } else { Note::Info }, m);
        }
        ui.separator();
        response_ui(ui, o);
    }

    fn save_row(&mut self, ui: &mut Ui, ws: &mut Workspace, i: usize) {
        let o = &mut self.open[i];
        ui.horizontal(|ui| {
            TextEdit::new(&mut o.req.name).id(ui.make_id(("at-name", i))).hint(tr("at_name_label")).width(220.0).show(ui);
            match &o.origin {
                Some((c, p)) => {
                    let where_ = ws.collections.get(*c).map(|c| c.name.clone()).unwrap_or_default();
                    if ui.button(tr("at_save")).clicked {
                        if let Some(Node::Req(r)) = ws.collections.get_mut(*c).and_then(|c| c.node_mut(p)) {
                            *r = o.req.clone();
                            o.note = Some((false, trf("at_saved_to", &[&where_])));
                        } else {
                            o.origin = None;
                        }
                    }
                    ui.label_dim(&where_);
                }
                None => {
                    let names: Vec<String> = ws.collections.iter().map(|c| c.name.clone()).chain(std::iter::once(tr("at_new_collection").to_string())).collect();
                    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                    let mut target = None;
                    ui.combo_box("at-save-to", tr("at_save_to"), 200.0, |ui| {
                        for (n, name) in refs.iter().enumerate() {
                            if ui.selectable(false, *name).clicked {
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
        });
    }

    // ---- Collections tab ----

    fn collections_ui(&mut self, ui: &mut Ui, ws: &mut Workspace) {
        ui.horizontal(|ui| {
            if ui.button(tr("at_new_collection")).clicked {
                ws.collections.push(Collection { name: trf("at_collection_n", &[&(ws.collections.len() + 1).to_string()]), ..Default::default() });
            }
        });
        row(ui, tr("at_import"), |ui| {
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 90.0).max(100.0);
                TextEdit::new(&mut self.import_path).hint(tr("at_import_hint")).width(w).show(ui);
                if ui.button(tr("at_import_btn")).clicked {
                    let mut g = Global { ws: Some(std::mem::take(ws)), ..Default::default() };
                    self.do_import(&mut g);
                    *ws = g.ws.take().unwrap_or_default();
                }
            });
        });
        field(ui, tr("at_export_dir"), &mut self.export_dir, "");
        if let Some((err, m)) = &self.msg {
            ui.info_note(if *err { Note::Error } else { Note::Info }, m);
        }
        ui.separator();
        enum Act {
            Open(usize, Path),
            AddReq(usize, Path),
            AddFolder(usize, Path),
            Run(usize),
            Export(usize),
        }
        let mut act = None;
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
        ui.separator();
        let mut delete = false;
        let sure = self.confirm.as_ref() == Some(&(c, p.clone()));
        if p.is_empty() {
            let coll = &mut ws.collections[c];
            ui.label(RichText::new(tr("at_collection")).strong());
            field(ui, tr("at_name_label"), &mut coll.name, "");
            ui.label_dim(tr("at_coll_vars"));
            kv_table(ui, "at-coll-vars", &mut coll.vars, false, true);
            auth_ui(ui, &mut coll.auth, false, &mut |_| {});
            TextArea::new(&mut coll.docs).id(ui.make_id(("at-cdocs", c))).hint(tr("at_docs")).proportional().height(80.0).show(ui);
        } else {
            match ws.collections[c].node_mut(&p) {
                Some(Node::Folder(f)) => {
                    ui.label(RichText::new(tr("at_folder")).strong());
                    field(ui, tr("at_name_label"), &mut f.name, "");
                    auth_ui(ui, &mut f.auth, false, &mut |_| {});
                }
                Some(Node::Req(r)) => {
                    ui.label(RichText::new(tr("at_request")).strong());
                    field(ui, tr("at_name_label"), &mut r.name, "");
                }
                None => {
                    self.sel = None;
                    return;
                }
            }
        }
        ui.horizontal(|ui| {
            if ui.button(if sure { tr("at_delete_sure") } else { tr("at_delete") }).clicked {
                if sure {
                    delete = true;
                } else {
                    self.confirm = Some((c, p.clone()));
                }
            }
        });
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
        ui.horizontal(|ui| {
            if ui.selectable(ws.active_env.is_none(), tr("at_no_env")).clicked {
                ws.active_env = None;
            }
            for (i, e) in ws.envs.iter().enumerate() {
                if ui.selectable(ws.active_env == Some(i), &e.name).clicked {
                    ws.active_env = Some(i);
                    self.env_sel = Some(i);
                }
            }
            if ui.small_button(tr("at_new_env")).clicked {
                ws.envs.push(Env { name: trf("at_env_n", &[&(ws.envs.len() + 1).to_string()]), vars: Vec::new() });
                self.env_sel = Some(ws.envs.len() - 1);
            }
        });
        if let Some(i) = self.env_sel.filter(|i| *i < ws.envs.len()) {
            let mut del = false;
            let mut exp = None;
            {
                let e = &mut ws.envs[i];
                field(ui, tr("at_name_label"), &mut e.name, "");
                kv_table(ui, "at-env", &mut e.vars, false, true);
                ui.horizontal(|ui| {
                    if ui.button(tr("at_export")).clicked {
                        exp = Some((e.name.clone(), postman::export_env(e)));
                    }
                    if ui.button(tr("at_delete")).clicked {
                        del = true;
                    }
                });
            }
            if let Some((n, t)) = exp {
                self.export(&n, "postman_environment", t);
            }
            if del {
                ws.envs.remove(i);
                ws.active_env = match ws.active_env {
                    Some(a) if a == i => None,
                    Some(a) if a > i => Some(a - 1),
                    a => a,
                };
                self.env_sel = None;
            }
        }
        ui.separator();
        ui.label(RichText::new(tr("at_globals")).strong());
        kv_table(ui, "at-globals", &mut ws.globals, false, true);
        if let Some((err, m)) = &self.msg {
            ui.info_note(if *err { Note::Error } else { Note::Info }, m);
        }
    }

    // ---- History, cookies ----

    fn history_ui(&mut self, ui: &mut Ui, ws: &mut Workspace) {
        if ui.button(tr("at_clear_history")).clicked {
            ws.history.clear();
        }
        let mut open = None;
        for (i, h) in ws.history.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label_dim(&h.when);
                ui.label(RichText::new(h.status.to_string()).color(status_color(h.status)).monospace());
                ui.label_dim(format!("{} ms", h.ms));
                if ui.selectable(false, format!("{} {}", h.req.method, h.req.url)).clicked {
                    open = Some(i);
                }
            });
        }
        if let Some(i) = open {
            self.open.push(Open::new(ws.history[i].req.clone(), None));
            self.cur = self.open.len() - 1;
            self.tab = 0;
        }
    }

    fn cookies_ui(&mut self, ui: &mut Ui, ws: &mut Workspace) {
        if ui.button(tr("at_clear_cookies")).clicked {
            ws.cookies.clear();
        }
        let now = vars::sc_api_time().0 as i64;
        ws.cookies.retain(|c| c.expires.is_none_or(|e| e > now));
        let mut del = None;
        for (i, c) in ws.cookies.iter().enumerate() {
            ui.horizontal(|ui| {
                if ui.small_button("×").clicked {
                    del = Some(i);
                }
                ui.label(RichText::new(format!("{}{}", if c.sub { "." } else { "" }, c.domain)).strong());
                ui.label_dim(&c.path);
                ui.label(format!("{}={}", c.name, sc_net::bytes::one_line(&c.value)));
                let mut flags = Vec::new();
                if c.secure {
                    flags.push("Secure");
                }
                if c.http_only {
                    flags.push("HttpOnly");
                }
                ui.label_dim(flags.join(" "));
            });
        }
        if let Some(i) = del {
            ws.cookies.remove(i);
        }
    }

    // ---- Runner ----

    fn runner_ui(&mut self, ui: &mut Ui, ws: &mut Workspace) {
        let r = &mut self.runner;
        if ws.collections.is_empty() {
            ui.label_dim(tr("at_no_collections"));
            return;
        }
        r.coll = r.coll.min(ws.collections.len() - 1);
        let names: Vec<&str> = ws.collections.iter().map(|c| c.name.as_str()).collect();
        let running = r.run.as_ref().is_some_and(|x| !x.progress.lock().unwrap_or_else(|e| e.into_inner()).done);
        row(ui, tr("at_collection"), |ui| {
            if let Some(n) = pick(ui, "at-run-coll", r.coll, &names, 260.0) {
                r.coll = n;
            }
        });
        field(ui, tr("at_iterations"), &mut r.iterations, "1");
        field(ui, tr("at_delay"), &mut r.delay, "0");
        field(ui, tr("at_data_file"), &mut r.data, "C:\\data\\users.csv / .json");
        row(ui, "", |ui| {
            ui.checkbox(&mut r.stop_on_fail, tr("at_stop_on_fail"));
        });
        ui.horizontal(|ui| {
            if running {
                if ui.button(tr("at_stop")).clicked {
                    if let Some(x) = &r.run {
                        x.stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            } else if ui.button(tr("at_run")).clicked {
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
        });
        if let Some(e) = &r.error {
            ui.info_note(Note::Error, e);
        }
        let Some(run) = &r.run else { return };
        let p = run.progress.lock().unwrap_or_else(|e| e.into_inner());
        let passed = p.rows.iter().filter(|x| x.passed()).count();
        let frac = if p.total == 0 { 1.0 } else { p.rows.len() as f32 / p.total as f32 };
        ui.progress_bar(frac, Some(&trf("at_run_summary", &[&p.rows.len().to_string(), &p.total.to_string(), &passed.to_string(), &(p.rows.len() - passed).to_string()])));
        let pal = sc_api::palette();
        for x in p.rows.iter() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(if x.passed() { "✓" } else { "✗" }).color(if x.passed() { pal.accent } else { pal.error }));
                ui.label_dim(format!("#{}", x.iteration));
                ui.label(RichText::new(x.status.to_string()).color(status_color(x.status)).monospace());
                ui.label_dim(format!("{} ms", x.ms));
                ui.label(format!("{} {}", x.method, x.name));
            });
            if let Some(e) = &x.error {
                ui.label(RichText::new(format!("      {e}")).color(pal.error));
            }
            for (ok, t) in x.checks.iter().filter(|c| !c.0) {
                ui.label(RichText::new(format!("      {t}")).color(if *ok { pal.text } else { pal.error }));
            }
        }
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
            kv_table(ui, "at-form", &mut b.form, true, false);
            guirust::ui::Response::default()
        }
        BodyKind::Urlencoded => {
            kv_table(ui, "at-urlenc", &mut b.urlencoded, false, false);
            guirust::ui::Response::default()
        }
        BodyKind::Raw => {
            ui.horizontal(|ui| {
                let names: Vec<&str> = RAW_TYPES.iter().map(|t| t.0).collect();
                if let Some(n) = pick(ui, "at-raw-type", b.raw_type, &names, 140.0) {
                    b.raw_type = n;
                }
                if b.raw_type == 1 && ui.small_button(tr("at_beautify")).clicked {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&b.raw) {
                        b.raw = serde_json::to_string_pretty(&v).unwrap_or_default();
                    }
                }
            });
            TextArea::new(&mut b.raw).id(ui.make_id("at-raw")).line_numbers(true).height(200.0).show(ui);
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
            TextArea::new(&mut b.gql_query).id(ui.make_id("at-gql")).line_numbers(true).height(160.0).show(ui);
            ui.label_dim(tr("at_gql_vars"));
            TextArea::new(&mut b.gql_vars).id(ui.make_id("at-gqlv")).height(80.0).show(ui);
            guirust::ui::Response::default()
        }
    };
}

fn auth_ui(ui: &mut Ui, a: &mut Auth, fetching: bool, get_token: &mut dyn FnMut(&Auth)) {
    let names: Vec<&str> = AUTH_KINDS.iter().map(|k| if k.1.starts_with("at_") { tr(k.1) } else { k.1 }).collect();
    let cur = AUTH_KINDS.iter().position(|k| k.0 == a.kind).unwrap_or(0);
    row(ui, tr("at_auth_type"), |ui| {
        let w = ui.available_width().min(260.0);
        if let Some(n) = pick(ui, "at-auth-kind", cur, &names, w) {
            a.kind = AUTH_KINDS[n].0;
        }
    });
    if a.kind == AuthKind::Inherit {
        ui.label_wrapped(tr("at_auth_inherit"));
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
                if let Some(n) = pick(ui, &format!("at-auth-{}", fd.key), cur, fd.choices, w.min(260.0)) {
                    *v = fd.choices[n].to_string();
                }
            }
        });
    }
    if a.kind == AuthKind::OAuth2 {
        ui.horizontal(|ui| {
            ui.set_enabled(!fetching);
            if ui.button(if fetching { tr("at_token_wait") } else { tr("at_get_token") }).clicked {
                get_token(a);
            }
            ui.set_enabled(true);
        });
        ui.label_wrapped(tr("at_oauth2_note"));
    }
    if matches!(a.kind, AuthKind::Basic | AuthKind::Digest | AuthKind::Bearer | AuthKind::ApiKey) {
        ui.label_wrapped(tr("at_auth_tls_note"));
    }
}

fn checks_ui(ui: &mut Ui, list: &mut Vec<Check>) {
    let kinds: Vec<&str> = CHECK_KINDS.iter().map(|k| tr(k.1)).collect();
    let ops: Vec<&str> = OP_LABELS.iter().map(|k| tr(k)).collect();
    let mut del = None;
    for (i, c) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.checkbox(&mut c.on, "");
            let cur = CHECK_KINDS.iter().position(|k| k.0 == c.kind).unwrap_or(0);
            if let Some(n) = pick(ui, &format!("at-ck-{i}"), cur, &kinds, 150.0) {
                c.kind = CHECK_KINDS[n].0;
            }
            if matches!(c.kind, CheckKind::Header | CheckKind::Json) {
                TextEdit::new(&mut c.target).id(ui.make_id(("at-ckt", i))).hint(if c.kind == CheckKind::Json { "$.data[0].id" } else { "Content-Type" }).width(140.0).show(ui);
            }
            if let Some(n) = pick(ui, &format!("at-cko-{i}"), c.op, &ops, 120.0) {
                c.op = n;
            }
            let w = (ui.available_width() - 30.0).max(60.0);
            TextEdit::new(&mut c.value).id(ui.make_id(("at-ckv", i))).hint(tr("at_value")).width(w).show(ui);
            if ui.small_button("×").clicked {
                del = Some(i);
            }
        });
    }
    if let Some(i) = del {
        list.remove(i);
    }
    if ui.small_button(tr("at_add_check")).clicked {
        list.push(Check { on: true, value: "200".into(), ..Default::default() });
    }
}

fn extract_ui(ui: &mut Ui, list: &mut Vec<Extract>) {
    ui.label_dim(tr("at_extract_note"));
    let froms: Vec<&str> = FROMS.iter().map(|k| tr(k.1)).collect();
    let scopes = [tr("at_scope_env"), tr("at_scope_coll"), tr("at_scope_global")];
    let mut del = None;
    for (i, e) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.checkbox(&mut e.on, "");
            TextEdit::new(&mut e.var).id(ui.make_id(("at-exv", i))).hint(tr("at_var_name")).width(120.0).show(ui);
            let cur = FROMS.iter().position(|k| k.0 == e.from).unwrap_or(0);
            if let Some(n) = pick(ui, &format!("at-exf-{i}"), cur, &froms, 120.0) {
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
            if let Some(n) = pick(ui, &format!("at-exs-{i}"), sc, &scopes, 110.0) {
                e.scope = [Scope::Environment, Scope::Collection, Scope::Global][n];
            }
            if ui.small_button("×").clicked {
                del = Some(i);
            }
        });
    }
    if let Some(i) = del {
        list.remove(i);
    }
    if ui.small_button(tr("at_add_extract")).clicked {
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

const VIEWS: [&str; 3] = ["at_view_pretty", "at_view_raw", "Hex"];

fn response_ui(ui: &mut Ui, o: &mut Open) {
    if let Some(e) = &o.error {
        ui.info_note(Note::Error, e);
    }
    let Some(r) = &o.resp else {
        if o.live.is_some() {
            ui.label_dim(tr("at_waiting"));
        }
        return;
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{} {}", r.status, r.reason)).color(status_color(r.status)).strong());
        ui.label_dim(format!("{} ms (TTFB {} ms)", r.ms, r.ttfb_ms));
        ui.label_dim(sc_api::fmt_size(r.size));
        ui.label_dim(&r.version);
        if r.truncated {
            ui.label(RichText::new(tr("at_truncated")).color(sc_api::palette().error));
        }
        if o.live.is_some() {
            ui.label_dim(tr("at_receiving"));
        }
    });
    let passed = o.results.iter().filter(|c| c.0).count();
    let checks_title = if o.results.is_empty() { tr("at_checks").to_string() } else { format!("{} {passed}/{}", tr("at_checks"), o.results.len()) };
    let events_title = format!("{} ({})", tr("at_events"), r.events.len());
    let titles = [tr("at_body"), tr("at_headers"), tr("at_cookies"), checks_title.as_str(), events_title.as_str(), tr("at_sent")];
    tab_bar(ui, "at-otab", &mut o.otab, &titles);
    match o.otab {
        0 => {
            ui.horizontal(|ui| {
                if let Some(n) = pick(ui, "at-view", o.view, &VIEWS.map(tr), 100.0) {
                    o.view = n;
                }
                if ui.button(tr("at_copy")).clicked {
                    ui.memory().clipboard_set(&r.text());
                }
                if let Some(p) = &r.spill {
                    ui.label_dim(trf("at_spilled", &[&p.to_string_lossy()]));
                }
            });
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 110.0).max(100.0);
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
            let key = (r.size, o.view, r.body.len());
            if o.shown_key != key {
                o.shown_key = key;
                o.shown = match o.view {
                    0 => serde_json::from_slice::<serde_json::Value>(&r.body).ok().and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or_else(|| sc_net::bytes::show(&r.body)),
                    1 => sc_net::bytes::show(&r.body),
                    _ => sc_net::bytes::hex_dump(&r.body[..r.body.len().min(256 << 10)]),
                };
            }
            TextArea::new(&mut o.shown).id(ui.make_id("at-resp")).read_only(true).line_numbers(true).height(320.0).show(ui);
        }
        1 => {
            for (k, v) in &r.headers {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(k).strong());
                    ui.label(v);
                });
            }
            if r.redirects.len() > 1 {
                ui.separator();
                ui.label_dim(tr("at_redirects"));
                for u in &r.redirects {
                    ui.label_dim(u);
                }
            }
        }
        2 => {
            for (_, v) in r.headers.iter().filter(|h| h.0.eq_ignore_ascii_case("set-cookie")) {
                ui.label(v);
            }
        }
        3 => {
            let pal = sc_api::palette();
            for (ok, t) in &o.results {
                ui.label(RichText::new(format!("{} {t}", if *ok { "✓" } else { "✗" })).color(if *ok { pal.accent } else { pal.error }));
            }
        }
        4 => {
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
        }
        _ => {
            let mut raw = r.sent.raw();
            TextArea::new(&mut raw).id(ui.make_id("at-sent")).read_only(true).height(220.0).show(ui);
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
            ui.info_note(Note::Error, &e);
        }
        let titles = [tr("at_tab_request"), tr("at_tab_collections"), tr("at_tab_envs"), tr("at_tab_history"), tr("at_tab_runner"), tr("at_tab_cookies")];
        let before = self.tab;
        tab_bar(ui, "at-tabs", &mut self.tab, &titles);
        if self.tab != before {
            self.msg = None;
        }
        // A damaged vault is not overwritten with an empty workspace.
        let Some(mut ws) = g.ws.take() else { return };
        self.poll(&mut ws);
        ScrollArea::vertical().id("at-main").show(ui, |ui| match self.tab {
            0 => self.request_ui(ui, &mut ws),
            1 => self.collections_ui(ui, &mut ws),
            2 => self.envs_ui(ui, &mut ws),
            3 => self.history_ui(ui, &mut ws),
            4 => self.runner_ui(ui, &mut ws),
            _ => self.cookies_ui(ui, &mut ws),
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

/// Pictures of every tab and sub-tab, narrow and wide:
/// `SC_PICS=<dir> cargo test -p ext_apitest pictures -- --ignored`.
#[cfg(test)]
#[test]
#[ignore]
fn pictures() {
    let Some(dir) = std::env::var_os("SC_PICS") else { return };
    let dir = std::path::PathBuf::from(dir);
    sc_net::testing::host();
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
        for tab in 0..7 {
            let mut b = Bench::default();
            b.tab = tab;
            b.msg = Some((true, long.into()));
            b.expanded.insert((0, vec![]));
            b.expanded.insert((0, vec![0]));
            b.sel = Some((0, vec![]));
            b.env_sel = Some(0);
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
                    sc_net::testing::shoot(&dir, &format!("at_0_{rt}_{w}"), (w, 1400.0), &mut |ui| b.ui(ui));
                }
            } else {
                sc_net::testing::shoot(&dir, &format!("at_{tab}_{w}"), (w, 1100.0), &mut |ui| b.ui(ui));
            }
        }
    }
}
