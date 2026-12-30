//! Native extension (sc_api): the local network at a glance. Sweeps the subnet,
//! draws the devices hung on the router, and tells what it knows of each (name,
//! maker, open services); ping and DNS lookup beside it.

mod icons;
mod oui;
mod probe;
mod scan;
mod sys;

use guirust::geom::{pos, vec2, Rect};
use guirust::text::Family;
use guirust::ui::{Cell, Column, LineChart, RichText, ScrollArea, Sense, Series, Sort, Table, TextEdit, Ui};
use sc_api::{look, tr, trf, Command, Ctx, Outcome, Pane, Plugin};
use sc_net::page;
use scan::{vendor_of, Node};
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct NetScan;

sc_api::export!(NetScan);

impl Plugin for NetScan {
    fn id(&self) -> &'static str {
        "netscan"
    }
    fn name(&self) -> String {
        tr("ns_name").into()
    }
    fn description(&self) -> String {
        tr("ns_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "ns_open", keys: "" }]
    }
    fn run(&self, _cmd: &str, _ctx: &Ctx) -> Outcome {
        Outcome::Pane(Box::new(View::new(sys::adapters())))
    }
}

const TABS: [&str; 3] = ["ns_tab_scan", "ns_tab_ping", "ns_tab_lookup"];
const LABEL_GAP: f32 = 16.0;
const ADAPTER_W: f32 = 320.0;
const ADAPTER_MIN: f32 = 160.0;
const NUM_W: f32 = 90.0;
const CHART_H: f32 = 140.0;
/// Rows the list, the map and the replies keep on a low pane.
const MIN_ROWS: f32 = 8.0;
/// Around the details, the map and the replies on their card.
const PAD: f32 = 6.0;
const NODE_R: f32 = 18.0;
const ICON: f32 = icons::SIZE as f32;
/// Map cell of one device.
const CELL_W: f32 = 120.0;

type Shared<T> = Arc<Mutex<T>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct PingRun {
    /// One line per try; true: answered.
    lines: Mutex<Vec<(String, bool)>>,
    rtts: Mutex<Vec<u32>>,
    sent: Mutex<u32>,
    cancel: AtomicBool,
    finished: AtomicBool,
}

struct View {
    tab: usize,
    adapters: Vec<sys::Adapter>,
    adapter: usize,
    scan: Option<Arc<scan::State>>,
    nodes: Vec<Node>,
    selected: Option<Ipv4Addr>,
    /// Map click: the list scrolls to it once shown.
    reveal: Option<Ipv4Addr>,
    /// 0: list, 1: map.
    shown: usize,
    /// Height of the selected device's details at the last frame.
    details_h: f32,
    ping_host: String,
    ping_count: u32,
    ping_forever: bool,
    ping: Option<Arc<PingRun>>,
    query: String,
    lookup: Shared<Option<Vec<(String, String)>>>,
    looking: Arc<AtomicBool>,
    out: Option<Outcome>,
    icons: icons::Icons,
    /// Started when a scan ends, for the devices it found.
    watch: Option<Arc<scan::Watch>>,
}

impl View {
    fn new(adapters: Vec<sys::Adapter>) -> Self {
        let adapter = adapters.iter().position(|a| a.gateway.is_some()).unwrap_or(0);
        View {
            tab: 0,
            adapters,
            adapter,
            scan: None,
            nodes: Vec::new(),
            selected: None,
            reveal: None,
            shown: 0,
            details_h: 0.0,
            ping_host: String::new(),
            ping_count: 4,
            ping_forever: false,
            ping: None,
            query: String::new(),
            lookup: Arc::default(),
            looking: Arc::default(),
            out: None,
            icons: icons::Icons::default(),
            watch: None,
        }
    }

    fn scanning(&self) -> bool {
        self.scan.as_ref().is_some_and(|s| !s.finished.load(Ordering::Relaxed))
    }

    fn pinging(&self) -> bool {
        self.ping.as_ref().is_some_and(|p| !p.finished.load(Ordering::Relaxed))
    }

    fn start_scan(&mut self) {
        let Some(a) = self.adapters.get(self.adapter).cloned() else { return };
        let st = Arc::new(scan::State::default());
        let s2 = st.clone();
        std::thread::spawn(move || scan::run(a, s2));
        self.scan = Some(st);
        self.nodes.clear();
        self.selected = None;
        if let Some(w) = self.watch.take() {
            w.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Keeps the found devices pinged once the scan is done; marks the ones gone.
    fn follow(&mut self) {
        let Some(st) = &self.scan else { return };
        if self.watch.is_none() && st.finished.load(Ordering::Relaxed) && !st.cancel.load(Ordering::Relaxed) {
            let hosts = self.nodes.iter().filter(|n| !n.this).map(|n| (n.ip, n.rtt.is_some())).collect();
            let w = Arc::new(scan::Watch::default());
            let w2 = w.clone();
            std::thread::spawn(move || scan::watch(hosts, w2));
            self.watch = Some(w);
        }
        if let Some(w) = &self.watch {
            let down = lock(&w.down);
            for n in &mut self.nodes {
                n.down_since = down.get(&n.ip).cloned();
            }
        }
    }

    fn start_ping(&mut self) {
        let run = Arc::new(PingRun::default());
        let (host, n, forever, r2) = (self.ping_host.trim().to_string(), self.ping_count, self.ping_forever, run.clone());
        std::thread::spawn(move || {
            ping_loop(&host, if forever { u32::MAX } else { n.max(1) }, &r2);
            r2.finished.store(true, Ordering::Relaxed);
            (sc_api::host().request_repaint)();
        });
        self.ping = Some(run);
    }

    fn start_lookup(&mut self) {
        let q = self.query.trim().to_string();
        if q.is_empty() {
            return;
        }
        let (out, busy, adapters) = (self.lookup.clone(), self.looking.clone(), self.adapters.clone());
        busy.store(true, Ordering::Relaxed);
        *lock(&out) = None;
        std::thread::spawn(move || {
            let rows = lookup(&q, &adapters);
            *lock(&out) = Some(rows);
            busy.store(false, Ordering::Relaxed);
            (sc_api::host().request_repaint)();
        });
    }

    fn scan_tab(&mut self, ui: &mut Ui, bottom: f32) {
        let running = self.scanning();
        if let Some(st) = &self.scan {
            self.nodes = lock(&st.nodes).clone();
        }
        self.follow();
        let title = tr("ns_network");
        let title_w = page::title_width(ui, title);
        page::heading(ui, title, |ui, fit| {
            if self.adapters.is_empty() {
                return;
            }
            if running {
                if ui.button(tr("ns_stop")).clicked {
                    if let Some(st) = &self.scan {
                        st.cancel.store(true, Ordering::Relaxed);
                    }
                }
            } else if ui.button(tr("ns_scan")).clicked {
                self.start_scan();
            }
            ui.set_enabled(!running);
            let room = if fit.beside { ui.available_width() - title_w } else { ui.available_width() };
            let w = room.clamp(ADAPTER_MIN, ADAPTER_W);
            fit.slack = w - ADAPTER_MIN;
            let mut a = self.adapter;
            let name = |a: &sys::Adapter| format!("{}  {}", a.description, subnet(a));
            ui.combo_box("ns_adapter", &name(&self.adapters[a]), w, |ui| {
                for (i, x) in self.adapters.iter().enumerate() {
                    ui.selectable_value(&mut a, i, name(x));
                }
            });
            self.adapter = a;
        });
        if self.adapters.is_empty() {
            look::strip(ui, |ui| ui.label_wrapped(tr("ns_no_adapter")));
            return;
        }
        if !running {
            look::heading_end(ui);
        } else {
            if let Some(st) = &self.scan {
                let (d, t) = (st.done.load(Ordering::Relaxed), st.total.load(Ordering::Relaxed));
                look::strip(ui, |ui| ui.progress_bar(d as f32 / t.max(1) as f32, Some(&format!("{d} / {t}"))));
            }
        }
        let list = if self.nodes.is_empty() { tr("ns_list").to_string() } else { format!("{} {}", tr("ns_list"), self.nodes.len()) };
        look::sub_tabs(ui, "ns_shown", &mut self.shown, &[&list, tr("ns_map")]);
        let min = sc_api::layout().row_height * MIN_ROWS;
        let node = self.selected.and_then(|ip| self.nodes.iter().find(|n| n.ip == ip)).cloned();
        let head = ui.style().tile_gap + look::heading_height(ui);
        let least = if node.is_some() { min * 2.0 } else { min };
        page::rest(ui, bottom, least, |ui| {
            // The details take what they need, but leave half of the room to the list.
            let details = self.details_h.min(ui.available_height() * 0.5 - head).max(0.0);
            let below = if node.is_some() { details + head } else { 0.0 };
            if self.shown == 0 {
                look::card_fill(ui, below, 0.0, |ui| self.list(ui));
            } else {
                look::card_fill(ui, below, PAD, |ui| ScrollArea::vertical().id("ns_map").show(ui, |ui| self.map(ui)));
            }
            if let Some(n) = &node {
                let mut r = ui.max_rect();
                r.min.y = r.bottom() - below;
                r.min.y += ui.style().tile_gap;
                ui.scope_at(r, "ns_details", |ui| self.details(ui, n));
            }
        });
    }

    /// The devices found, one a row.
    fn list(&mut self, ui: &mut Ui) {
        let columns = [
            Column::new(tr("ns_f_name"), 150.0).min(110.0).fill(1.0),
            Column::new(tr("ns_f_ip"), 110.0),
            Column::new(tr("ns_f_vendor"), 150.0).min(130.0).fill(1.0),
            Column::new(tr("ns_services"), 150.0).min(120.0).fill(1.0),
        ];
        let id = ui.make_id("ns_sort");
        let sort = *ui.memory().data::<Option<Sort>>(id);
        let rows: Vec<(&Node, [String; 4])> = {
            let mut v: Vec<_> = self.nodes.iter().map(|n| (n, cells(n))).collect();
            // By address the router and this computer come first.
            v.sort_by_key(|(n, _)| (!n.gateway, !n.this, n.ip));
            if let Some(s) = sort {
                if s.column == 1 {
                    v.sort_by_key(|(n, _)| n.ip);
                } else {
                    // Nothing known goes last in both directions.
                    v.sort_by_cached_key(|(_, t)| t[s.column].to_lowercase());
                }
                if !s.ascending {
                    v.reverse();
                }
                v.sort_by_key(|(_, t)| t[s.column].is_empty());
            }
            v
        };
        let dim = sc_api::palette().text_dim;
        let reveal = self.reveal.take().and_then(|ip| rows.iter().position(|(n, _)| n.ip == ip));
        let tip = |i: usize| Some(summary(rows[i].0));
        let out = Table::new("ns_list", &columns)
            .inset(look::INSET)
            .reveal(reveal)
            .row_tooltip(&tip)
            .show(ui, rows.len(), |i| self.selected == Some(rows[i].0.ip), |i| {
                let (n, t) = &rows[i];
                let text = |s: &String| if n.down_since.is_some() { RichText::new(s).color(dim) } else { RichText::new(s) };
                t.iter().map(|s| Cell::Text(text(s))).collect()
            });
        if out.sort != sort {
            *ui.memory().data::<Option<Sort>>(id) = out.sort;
            ui.request_repaint();
        }
        if let Some(u) = out.double_clicked.and_then(|i| rows[i].0.url()) {
            let _ = sc_net::open_url(&u);
        }
        if let Some(i) = out.clicked {
            self.selected = Some(rows[i].0.ip);
        }
    }

    /// The router on top, a bus under it, and the devices hung on the bus in rows.
    fn map(&mut self, ui: &mut Ui) {
        let c = sc_api::palette();
        let fs = sc_api::layout().font_size;
        let small = (fs - 1.0).max(9.0);
        let top = self.nodes.iter().position(|n| n.gateway);
        let rest: Vec<usize> = (0..self.nodes.len()).filter(|&i| Some(i) != top).collect();
        let w = ui.available_width();
        let cols = ((w / CELL_W) as usize).clamp(1, rest.len().max(1));
        // In several rows an even number: the trunk passes between the devices.
        let cols = if rest.len() > cols && cols > 1 { cols & !1 } else { cols };
        let rows = rest.len().div_ceil(cols);
        let p = ui.painter().clone();
        let lh = p.line_height(small, Family::Proportional);
        // Its name (else its type) and address under each node, wrapped to its cell.
        let labels: Vec<Vec<String>> = self
            .nodes
            .iter()
            .map(|n| {
                let mut l = wrap(&p, &n.best_name().unwrap_or_else(|| tr(n.kind()).into()), small, CELL_W - 8.0);
                l.push(n.ip.to_string());
                l
            })
            .collect();
        let lines = labels.iter().map(Vec::len).max().unwrap_or(1) as f32;
        let row_h = NODE_R * 2.0 + lines * lh + 30.0;
        let head = top.map_or(0.0, |t| NODE_R * 2.0 + labels[t].len() as f32 * lh + 24.0);
        let area = ui.allocate(vec2(w, head + rows as f32 * row_h + 8.0));
        let x0 = area.center().x - cols as f32 * CELL_W / 2.0;
        let mut at = vec![area.center(); self.nodes.len()];
        if let Some(t) = top {
            at[t] = pos(area.center().x, area.top() + NODE_R + 4.0);
        }
        for (k, &i) in rest.iter().enumerate() {
            let (r, col) = (k / cols, k % cols);
            at[i] = pos(x0 + (col as f32 + 0.5) * CELL_W, area.top() + head + r as f32 * row_h + 14.0 + NODE_R);
        }
        // Trunk from the router down to the last row; one bus per row.
        let trunk = area.center().x;
        // Neutral gray, but light enough to follow on the background.
        let link = c.text_dim.with_alpha(140);
        if top.is_some() && rows > 0 {
            let last_bus = area.top() + head + (rows - 1) as f32 * row_h;
            // From under the router's label.
            p.vline(trunk, area.top() + head - 14.0, last_bus, 1.0, link);
        }
        for r in 0..rows {
            let y = area.top() + head + r as f32 * row_h;
            let n = (rest.len() - r * cols).min(cols);
            let (a, b) = (x0 + CELL_W / 2.0, x0 + (n as f32 - 0.5) * CELL_W);
            p.hline(a.min(trunk), b.max(trunk), y, 1.0, link);
            for col in 0..n {
                let x = x0 + (col as f32 + 0.5) * CELL_W;
                p.vline(x, y, y + 14.0, 1.0, link);
            }
        }
        for (i, n) in self.nodes.iter().enumerate() {
            let r = Rect::from_center_size(at[i], vec2(NODE_R * 2.0, NODE_R * 2.0));
            let resp = ui.interact(r, ui.make_id(("ns_node", u32::from(n.ip))), Sense::CLICK);
            let sel = self.selected == Some(n.ip);
            let fill = if sel {
                c.accent
            } else if resp.hovered {
                c.hover
            } else {
                c.panel_active
            };
            p.rect(r, NODE_R, fill);
            p.stroke(r, NODE_R, 1.0, c.hover);
            let gone = n.down_since.is_some();
            let img = self.icons.get(n.kind(), if sel { c.cursor_text } else if gone { c.text_dim } else { c.text });
            p.image(Rect::from_center_size(r.center(), vec2(ICON, ICON)), &img, 255);
            let mut y = r.bottom() + 3.0;
            for (li, line) in labels[i].iter().enumerate() {
                let lw = p.text_width(line, small, Family::Proportional);
                // The address line turns to the error color while the device is gone.
                let col = if gone && li + 1 == labels[i].len() { c.error } else { c.text_dim };
                p.text(pos(r.center().x - lw / 2.0, y), line, small, Family::Proportional, col);
                y += lh;
            }
            if resp.hovered {
                ui.tooltip(&resp, &summary(n));
            }
            if resp.clicked {
                self.selected = Some(n.ip);
                self.reveal = Some(n.ip);
            }
            if resp.double_clicked {
                if let Some(u) = n.url() {
                    let _ = sc_net::open_url(&u);
                }
            }
        }
    }

    /// Everything known of the selected device, with its actions.
    fn details(&mut self, ui: &mut Ui, n: &Node) {
        let title = n.best_name().unwrap_or_else(|| n.ip.to_string());
        let act = page::heading(ui, &title, |ui, _| {
            let mut act = None;
            if ui.button(tr("ns_lookup")).clicked {
                act = Some(Act::Lookup);
            }
            if ui.button(tr("ns_ping")).clicked {
                act = Some(Act::Ping);
            }
            if n.ports.contains(&445) && ui.button(tr("ns_shares")).clicked {
                act = Some(Act::Shares);
            }
            if let Some(u) = n.url() {
                if ui.button(tr("ns_browser")).clicked {
                    let _ = sc_net::open_url(&u);
                }
            }
            act
        });
        let out = look::card_fill(ui, 0.0, 0.0, |ui| ScrollArea::vertical().id("ns_facts").show(ui, |ui| fields(ui, &facts(n))));
        if (out.content_height - self.details_h).abs() > 0.5 {
            self.details_h = out.content_height;
            ui.request_repaint();
        }
        match act {
            Some(Act::Ping) => {
                self.ping_host = n.ip.to_string();
                self.tab = 1;
                self.start_ping();
            }
            Some(Act::Lookup) => {
                self.query = n.ip.to_string();
                self.tab = 2;
                self.start_lookup();
            }
            Some(Act::Shares) => self.out = Some(Outcome::Navigate(PathBuf::from(format!(r"\\{}", n.ip)))),
            None => {}
        }
    }

    fn ping_tab(&mut self, ui: &mut Ui, bottom: f32) {
        let running = self.pinging();
        look::card(ui, |ui| {
            let (label, enabled) = if running { (tr("ns_stop"), true) } else { (tr("ns_ping"), !self.ping_host.trim().is_empty()) };
            if go_row(ui, tr("ns_host"), "ns_host", &mut self.ping_host, !running, label, enabled) {
                match &self.ping {
                    Some(p) if running => p.cancel.store(true, Ordering::Relaxed),
                    _ => self.start_ping(),
                }
            }
            look::row(ui, tr("ns_count"), |ui| {
                ui.horizontal(|ui| {
                    ui.set_enabled(!running);
                    let mut n = self.ping_count.to_string();
                    if TextEdit::new(&mut n).id(ui.make_id("ns_count")).width(NUM_W).show(ui).changed {
                        self.ping_count = n.trim().parse::<u32>().unwrap_or(1).clamp(1, 1000);
                    }
                    ui.checkbox(&mut self.ping_forever, tr("ns_forever"));
                });
            });
        });
        let run = self.ping.clone().unwrap_or_default();
        let rtts = lock(&run.rtts).clone();
        let sent = *lock(&run.sent);
        let got = rtts.len() as u32;
        page::heading(ui, tr("ns_replies"), |ui, _| {
            if let Some(loss) = (100 * (sent - got)).checked_div(sent) {
                ui.add_space(look::INSET);
                ui.label_dim(trf("ns_ping_stats", &[&sent.to_string(), &got.to_string(), &loss.to_string()]));
            }
        });
        if rtts.len() > 1 {
            look::card(ui, |ui| {
                let v: Vec<f32> = rtts.iter().map(|&r| r as f32).collect();
                let f = |x: f32| format!("{x:.0} ms");
                LineChart::new("ns_rtt", CHART_H).format(&f).show(ui, &[Series { name: "RTT", color: sc_api::palette().accent, values: &v, area: false }]);
                if let (Some(lo), Some(hi)) = (rtts.iter().min(), rtts.iter().max()) {
                    let avg = rtts.iter().sum::<u32>() / got.max(1);
                    look::full(ui, |ui| ui.label_wrapped(&trf("ns_ping_times", &[&lo.to_string(), &avg.to_string(), &hi.to_string()])));
                }
            });
        }
        let lines = lock(&run.lines).clone();
        let c = sc_api::palette();
        page::rest(ui, bottom, sc_api::layout().row_height * MIN_ROWS, |ui| {
            look::card_fill(ui, 0.0, PAD, |ui| {
                ScrollArea::vertical().id("ns_ping_lines").show(ui, |ui| {
                    for (l, ok) in lines.iter().rev() {
                        look::full(ui, |ui| ui.label_wrapped_color(l, if *ok { c.text } else { c.error }));
                    }
                });
            });
        });
    }

    fn lookup_tab(&mut self, ui: &mut Ui, bottom: f32) {
        let busy = self.looking.load(Ordering::Relaxed);
        look::card(ui, |ui| {
            let enabled = !busy && !self.query.trim().is_empty();
            if go_row(ui, tr("ns_query"), "ns_query", &mut self.query, !busy, tr("ns_lookup"), enabled) {
                self.start_lookup();
            }
        });
        page::heading(ui, tr("ns_result"), |ui, _| {
            if busy {
                ui.add_space(look::INSET);
                ui.label_dim(tr("ns_looking"));
            }
        });
        page::rest(ui, bottom, sc_api::layout().row_height * MIN_ROWS, |ui| {
            look::card_fill(ui, 0.0, 0.0, |ui| {
                if let Some(rows) = lock(&self.lookup).as_ref() {
                    ScrollArea::vertical().id("ns_lookup_rows").show(ui, |ui| fields(ui, rows));
                }
            });
        });
    }
}

/// A field and the main button of its page beside it; true when it was pressed.
fn go_row(ui: &mut Ui, label: &str, salt: &str, text: &mut String, edit: bool, button: &str, enabled: bool) -> bool {
    look::row(ui, label, |ui| {
        ui.horizontal(|ui| {
            let b = ui.text_size(&button.into()).0 + ui.style().padding.x * 2.0 + look::control_gap(ui);
            let w = ui.available_width() - b;
            ui.set_enabled(edit);
            TextEdit::new(text).id(ui.make_id(salt)).width(w).show(ui);
            ui.set_enabled(true);
            look::main_button(ui, button, enabled).clicked
        })
    })
}

fn subnet(a: &sys::Adapter) -> String {
    format!("{}/{}", Ipv4Addr::from(u32::from(a.ip) & u32::from(a.mask)), u32::from(a.mask).count_ones())
}

/// A device in the list: name (else its type), address, maker, services.
fn cells(n: &Node) -> [String; 4] {
    let mut services: Vec<String> = n.ports.iter().map(|&p| scan::service(p)).filter(|s| !s.is_empty()).map(String::from).collect();
    services.extend(n.mdns.iter().flat_map(|m| &m.services).map(|s| service_name(s)));
    let mut seen = std::collections::HashSet::new();
    services.retain(|s| seen.insert(s.to_lowercase()));
    [
        n.best_name().unwrap_or_else(|| tr(n.kind()).into()),
        n.ip.to_string(),
        n.told_maker().or_else(|| n.vendor.as_ref().map(|v| v.0.clone())).unwrap_or_default(),
        services.join(", "),
    ]
}

enum Act {
    Ping,
    Lookup,
    Shares,
}

/// Lines of at most `max` px, broken at spaces and dots; a longer piece is cut.
fn wrap(p: &guirust::paint::Painter, text: &str, size: f32, max: f32) -> Vec<String> {
    let fits = |s: &str| p.text_width(s, size, Family::Proportional) <= max;
    let mut pieces: Vec<String> = Vec::new();
    for word in text.split_inclusive(['.', ' ']).map(str::trim) {
        let mut cur = String::new();
        for ch in word.chars() {
            cur.push(ch);
            if !fits(&cur) && cur.chars().count() > 1 {
                let last = cur.pop().unwrap_or('-');
                pieces.push(std::mem::replace(&mut cur, last.to_string()));
            }
        }
        pieces.push(cur);
    }
    let mut out: Vec<String> = Vec::new();
    for word in pieces.iter().filter(|w| !w.is_empty()) {
        match out.last_mut() {
            Some(l) if fits(&join(l, word)) => *l = join(l, word),
            _ => out.push(word.to_string()),
        }
    }
    out
}

/// Pieces of a name stay together ("pi." + "hole"), words get a space.
fn join(a: &str, b: &str) -> String {
    if a.ends_with('.') {
        format!("{a}{b}")
    } else {
        format!("{a} {b}")
    }
}

/// Rows of a label column (the one of `look::row`, or as wide as the longest label), the
/// values wrapped beside it; from edge to edge of a card.
fn fields(ui: &mut Ui, rows: &[(String, String)]) {
    let c = sc_api::palette();
    let fs = ui.style().font_size;
    let p = ui.painter().clone();
    let w = rows.iter().map(|r| p.text_width(&r.0, fs, Family::Proportional) + LABEL_GAP).fold(look::LABEL, f32::max);
    ui.add_space(PAD);
    for (label, value) in rows {
        ui.horizontal(|ui| {
            ui.add_space(look::INSET);
            let r = ui.allocate(vec2(w, p.line_height(fs, Family::Proportional)));
            p.text(r.min, label, fs, Family::Proportional, c.text);
            ui.vertical(|ui| ui.label_wrapped_color(value, c.text));
        });
    }
    ui.allocate(vec2(0.0, PAD));
}

fn summary(n: &Node) -> String {
    let mut s = vec![n.ip.to_string(), tr(n.kind()).to_string()];
    s.extend(n.best_name());
    s.extend(n.model());
    s.extend(n.told_maker().or_else(|| n.vendor.as_ref().map(|v| v.0.clone())));
    s.join("\n")
}

fn vendor_text(v: &(String, String)) -> String {
    if v.1.is_empty() {
        v.0.clone()
    } else {
        format!("{} ({})", v.0, v.1)
    }
}

fn ports_text(ports: &[u16]) -> String {
    ports.iter().map(|&p| format!("{p} {}", scan::service(p))).collect::<Vec<_>>().join(", ")
}

/// mDNS service types people know by another name.
const SERVICES: [(&str, &str); 20] = [
    ("_airplay", "AirPlay"),
    ("_raop", "AirPlay audio"),
    ("_googlecast", "Chromecast"),
    ("_spotify-connect", "Spotify Connect"),
    ("_androidtvremote2", "Android TV"),
    ("_hap", "HomeKit"),
    ("_homekit", "HomeKit"),
    ("_matter", "Matter"),
    ("_matterc", "Matter"),
    ("_hue", "Philips Hue"),
    ("_companion-link", "Apple Continuity"),
    ("_ipp", "IPP"),
    ("_ipps", "IPPS"),
    ("_printer", "LPD"),
    ("_pdl-datastream", "JetDirect"),
    ("_smb", "SMB"),
    ("_afpovertcp", "AFP"),
    ("_sftp-ssh", "SFTP"),
    ("_workstation", "Workstation"),
    ("_esphomelib", "ESPHome"),
];

fn service_name(s: &str) -> String {
    SERVICES.iter().find(|x| x.0 == s).map(|x| x.1.to_string()).unwrap_or_else(|| s.trim_start_matches('_').to_string())
}

/// Everything known of a device, as (label, value) rows.
fn facts(n: &Node) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    let unknown = || tr("ns_unknown").to_string();
    let mut add = |k: &'static str, s: String| v.push((tr(k).into(), s));
    add("ns_f_ip", n.ip.to_string());
    add("ns_f_kind", tr(n.kind()).into());
    add("ns_f_name", n.best_name().unwrap_or_else(unknown));
    if let Some(m) = n.model() {
        add("ns_f_model", m);
    }
    add("ns_f_mac", n.mac_text().unwrap_or_else(unknown));
    let private = n.vendor.as_ref().is_some_and(|v| v.0 == tr("ns_private_mac"));
    let maker = match (&n.vendor, n.told_maker()) {
        (Some(v), Some(t)) if private => format!("{t} ({})", v.0),
        (Some(v), _) => vendor_text(v),
        (None, Some(t)) => t,
        (None, None) => unknown(),
    };
    add("ns_f_vendor", maker);
    if let Some(os) = n.os().filter(|_| !n.this) {
        add("ns_f_os", tr(os).into());
    }
    let ping = match (n.rtt, n.ttl) {
        (Some(r), Some(t)) => trf("ns_rtt_ttl", &[&r.to_string(), &t.to_string()]),
        _ if n.this => "-".into(),
        _ => tr("ns_no_echo").into(),
    };
    add("ns_f_ping", ping);
    if !n.this {
        add("ns_f_state", n.down_since.as_ref().map_or_else(|| tr("ns_up").into(), |t| trf("ns_down_since", &[t])));
    }
    if let Some((name, group)) = &n.netbios {
        add("ns_f_netbios", group.as_ref().map_or_else(|| name.clone(), |g| format!("{name} / {g}")));
    }
    if let Some(m) = n.mdns.as_ref().filter(|m| !m.services.is_empty()) {
        add("ns_f_services", m.services.iter().map(|s| service_name(s)).collect::<Vec<_>>().join(", "));
    }
    if let Some(u) = &n.upnp {
        let s: Vec<String> = [u.friendly.clone(), u.maker.clone(), u.kind.clone()].into_iter().flatten().collect();
        if !s.is_empty() {
            add("ns_f_upnp", s.join(", "));
        }
    }
    for w in &n.web {
        let scheme = if w.tls { "https" } else { "http" };
        let mut s = format!("{scheme}://{}:{}", n.ip, w.port);
        if let Some(t) = &w.title {
            s += &format!("  {t}");
        }
        if let Some(sv) = &w.server {
            s += &format!("  ({sv})");
        }
        add("ns_f_web", s);
    }
    for (p, b) in &n.banners {
        add("ns_f_banner", format!("{p} {}: {b}", scan::service(*p)));
    }
    add("ns_f_ports", if n.ports.is_empty() { tr("ns_none").into() } else { ports_text(&n.ports) });
    v
}

fn resolve(host: &str) -> Option<Ipv4Addr> {
    if let Ok(ip) = host.parse() {
        return Some(ip);
    }
    (host, 0).to_socket_addrs().ok()?.find_map(|a| match a.ip() {
        std::net::IpAddr::V4(v) => Some(v),
        _ => None,
    })
}

fn ping_loop(host: &str, n: u32, run: &PingRun) {
    let say = |s: String, ok| {
        lock(&run.lines).push((s, ok));
        (sc_api::host().request_repaint)();
    };
    let Some(ip) = resolve(host) else {
        return say(trf("ns_no_host", &[host]), false);
    };
    for i in 0..n {
        if run.cancel.load(Ordering::Relaxed) {
            break;
        }
        let t0 = std::time::Instant::now();
        let r = sys::ping(ip, Duration::from_secs(2));
        *lock(&run.sent) += 1;
        match r {
            Some(e) => {
                lock(&run.rtts).push(e.rtt);
                say(trf("ns_reply", &[&ip.to_string(), &e.rtt.to_string(), &e.ttl.to_string()]), true);
            }
            None => say(trf("ns_timeout", &[&ip.to_string()]), false),
        }
        if i + 1 < n {
            // One try a second, cancellable.
            while t0.elapsed() < Duration::from_secs(1) && !run.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// 12 hex digits with or without separators.
fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let hex: String = s.chars().filter(|c| !matches!(c, ':' | '-' | '.' | ' ')).collect();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut m = [0u8; 6];
    for (i, b) in m.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(m)
}

/// A MAC (maker), an address (name, and on the local network what the scan knows)
/// or a name (its DNS records).
fn lookup(q: &str, adapters: &[sys::Adapter]) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if let Some(m) = parse_mac(q) {
        rows.push((tr("ns_f_mac").into(), scan::fmt_mac(&m)));
        let v = vendor_of(&m).map(|v| vendor_text(&v));
        rows.push((tr("ns_f_vendor").into(), v.unwrap_or_else(|| tr("ns_unknown").into())));
        return rows;
    }
    if let Ok(ip) = q.parse::<Ipv4Addr>() {
        let local = adapters.iter().find(|a| u32::from(a.ip) & u32::from(a.mask) == u32::from(ip) & u32::from(a.mask));
        let n = match local {
            Some(a) => scan::probe(ip, a),
            None => None,
        };
        return facts(&n.unwrap_or_else(|| scan::inspect(ip, sys::ping(ip, Duration::from_secs(2)))));
    }
    let mut err = None;
    for (kind, _) in sys::KINDS.iter().filter(|k| k.1 != "PTR") {
        match sys::dns(q, *kind) {
            Ok(recs) => {
                for r in recs {
                    let row = (r.kind.to_string(), trf("ns_record", &[&r.value, &r.ttl.to_string()]));
                    if !rows.contains(&row) {
                        rows.push(row);
                    }
                }
            }
            Err(e) => err = Some(e),
        }
    }
    if rows.is_empty() {
        // 9003: DNS_ERROR_RCODE_NAME_ERROR.
        let e = match err {
            Some(9003) | None => tr("ns_no_such_name").to_string(),
            Some(e) => trf("ns_dns_error", &[&e.to_string()]),
        };
        rows.push((tr("ns_error").into(), e));
    }
    rows
}

impl Pane for View {
    fn title(&self) -> String {
        tr("ns_title").into()
    }
    fn ui(&mut self, ui: &mut Ui) {
        let titles: Vec<&str> = TABS.iter().map(|k| tr(k)).collect();
        look::tabs(ui, "ns_tabs", &mut self.tab, &titles);
        if self.scanning() || self.pinging() {
            ui.repaint_handle().request_after(Duration::from_millis(200));
        }
        page::page(ui, "ns_page", |ui, bottom| match self.tab {
            0 => self.scan_tab(ui, bottom),
            1 => self.ping_tab(ui, bottom),
            _ => self.lookup_tab(ui, bottom),
        });
    }
    fn busy(&self) -> bool {
        self.scanning() || self.pinging()
    }
    fn take_outcome(&mut self) -> Option<Outcome> {
        self.out.take()
    }
}

impl Drop for View {
    fn drop(&mut self) {
        if let Some(s) = &self.scan {
            s.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(p) = &self.ping {
            p.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(w) = &self.watch {
            w.stop.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macs() {
        sc_net::testing::host();
        assert_eq!(parse_mac("00-1b-c5-00-0f-01"), Some([0, 0x1B, 0xC5, 0, 0x0F, 1]));
        assert_eq!(parse_mac("001B.C500.0F01"), Some([0, 0x1B, 0xC5, 0, 0x0F, 1]));
        assert_eq!(parse_mac("example.com"), None);
        assert_eq!(vendor_of(&[0x02, 0, 0, 0, 0, 1]), Some((tr("ns_private_mac").into(), String::new())));
    }

    struct App<'a>(&'a mut View);

    impl guirust::App for App<'_> {
        fn update(&mut self, fr: &mut guirust::Frame) {
            fr.central_panel(4.0, |ui| self.0.ui(ui));
        }
    }

    fn node(last: u8, ports: &[u16]) -> Node {
        let mac = Some([0x00, 0x00, 0x0C, 0, 0, last]);
        let vendor = Some(("Cisco Systems, Inc".to_string(), "US".to_string()));
        Node { mac, vendor, rtt: Some(3), ttl: Some(64), ports: ports.to_vec(), gateway: last == 1, this: last == 20, ..Node::new(Ipv4Addr::new(192, 168, 1, last)) }
    }

    /// No web port anywhere: a double click must not start a real browser here.
    fn fake() -> View {
        let a = sys::Adapter { description: "Test adapter".into(), mac: [2, 0, 0, 0, 0, 20], ip: Ipv4Addr::new(192, 168, 1, 20), mask: Ipv4Addr::new(255, 255, 255, 0), gateway: Some(Ipv4Addr::new(192, 168, 1, 1)), dhcp: None };
        let mut v = View::new(vec![a]);
        v.nodes = vec![node(1, &[53]), node(20, &[445, 139]), node(31, &[9100]), node(40, &[22]), node(41, &[554]), node(77, &[])];
        v.nodes[5].name = Some("a-really-long-hostname-without-spaces.home.arpa".into());
        v
    }

    /// Finds the first y (top to bottom, at `x`) where a click makes `hit` true.
    fn click_until(h: &mut guirust::testing::Harness<App>, x: f32, ys: std::ops::Range<i32>, hit: impl Fn(&View) -> bool) -> Option<f32> {
        ys.step_by(3).map(|y| y as f32).find(|&y| {
            h.click(pos(x, y));
            h.step();
            hit(h.app.0)
        })
    }

    /// The list selects a device and shows what is known of it, a header click sorts,
    /// the map selects the same devices, and "Ping" in the details pings.
    #[test]
    fn list_and_map_select_and_act() {
        sc_net::testing::host();
        let mut v = fake();
        let mut h = guirust::testing::Harness::new(App(&mut v), (900.0, 900.0));
        h.step();
        let ip = |last| Some(Ipv4Addr::new(192, 168, 1, last));
        // Router first, then this computer, then by address.
        let y = click_until(&mut h, 300.0, 110..700, |v| v.selected.is_some()).expect("a row selects");
        assert_eq!(h.app.0.selected, ip(1));
        click_until(&mut h, 300.0, y as i32..700, |v| v.selected != ip(1));
        assert_eq!(h.app.0.selected, ip(20));
        // Each row between the header and the first device: the address header sorts.
        h.app.0.selected = None;
        h.click(pos(400.0, y - 20.0));
        h.step();
        h.click(pos(400.0, y - 20.0));
        h.step();
        h.step();
        h.click(pos(300.0, y + 2.0));
        h.step();
        assert_ne!(h.app.0.selected, ip(1), "another device is first after sorting");

        h.app.0.shown = 1;
        h.app.0.selected = None;
        h.step();
        let y = click_until(&mut h, 450.0, 100..700, |v| v.selected.is_some());
        assert_eq!(h.app.0.selected, ip(1), "the router is on top");
        h.app.0.selected = None;
        h.step();
        click_until(&mut h, 450.0, y.unwrap() as i32 + 40..700, |v| v.selected.is_some());
        assert_eq!(h.app.0.selected, ip(40), "the devices hang on the bus in a row");
        h.step();
        h.step();
        // At the right end of the details' heading, left of "Lookup".
        let hit = click_until(&mut h, 760.0, 440..860, |v| v.tab == 1);
        assert!(hit.is_some(), "the details have a Ping button");
        assert_eq!(h.app.0.ping_host, "192.168.1.40");
        h.app.0.ping.as_ref().inspect(|p| p.cancel.store(true, Ordering::Relaxed));
    }

    /// Ping by typing a host; the replies, the stats and the chart come in.
    #[test]
    fn ping_tab_pings_what_is_typed() {
        sc_net::testing::host();
        let mut v = fake();
        v.tab = 1;
        v.ping_count = 2;
        let mut h = guirust::testing::Harness::new(App(&mut v), (700.0, 900.0));
        h.step();
        let y = (40..300).step_by(3).map(|y| y as f32).find(|&y| {
            h.click(pos(400.0, y));
            h.type_text("1");
            h.step();
            !h.app.0.ping_host.is_empty()
        });
        assert!(y.is_some(), "the host field takes typing");
        h.type_text("27.0.0.1");
        h.step();
        assert_eq!(h.app.0.ping_host, "127.0.0.1");
        let hit = click_until(&mut h, 665.0, y.unwrap() as i32 - 6..600, |v| v.ping.is_some());
        assert!(hit.is_some(), "the Ping button starts it");
        for _ in 0..100 {
            if !h.app.0.pinging() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        h.step();
        let run = h.app.0.ping.clone().unwrap();
        assert_eq!(*lock(&run.sent), 2);
        assert_eq!(lock(&run.rtts).len(), 2, "{:?}", lock(&run.lines));
    }

    /// Lookup of a MAC tells its maker; of a name, its records.
    #[test]
    fn lookup_of_a_mac_and_a_name() {
        sc_net::testing::host();
        let rows = lookup("00:00:0c:12:34:56", &[]);
        assert_eq!(rows[1].1, "Cisco Systems, Inc (US)");
        let rows = lookup("localhost", &[]);
        assert!(!rows.is_empty());
        let rows = lookup("no-such-host.invalid", &[]);
        assert_eq!(rows[0].0, tr("ns_error"));
    }

    /// Pictures: `SC_PICS=<folder> cargo test -p ext_netscan pictures -- --ignored`;
    /// with NS_LIVE=1 also the real network of this machine.
    #[test]
    #[ignore]
    fn pictures() {
        let Some(dir) = std::env::var_os("SC_PICS") else { return };
        let dir = PathBuf::from(dir);
        sc_net::testing::host();
        for w in [360.0, 520.0, 900.0] {
            let mut v = fake();
            v.selected = Some(Ipv4Addr::new(192, 168, 1, 41));
            v.reveal = v.selected;
            v.nodes[4].down_since = Some("19:52:10".into());
            for (shown, name) in ["list", "map"].iter().enumerate() {
                v.shown = shown;
                sc_net::testing::shoot(&dir, &format!("netscan_{name}_{w}"), (w, 650.0), &mut |ui| v.ui(ui));
            }
        }
        let mut v = fake();
        v.tab = 2;
        v.query = "00:00:0c:12:34:56".into();
        *lock(&v.lookup) = Some(lookup(&v.query, &[]));
        sc_net::testing::shoot(&dir, "netscan_lookup", (600.0, 400.0), &mut |ui| v.ui(ui));
        v.tab = 1;
        v.ping_host = "192.168.1.1".into();
        let run = PingRun { finished: true.into(), ..Default::default() };
        *lock(&run.sent) = 4;
        *lock(&run.rtts) = vec![3, 8, 4];
        for i in 0..4 {
            lock(&run.lines).push(if i == 1 { (trf("ns_timeout", &["192.168.1.1"]), false) } else { (trf("ns_reply", &["192.168.1.1", "3", "64"]), true) });
        }
        v.ping = Some(Arc::new(run));
        for w in [360.0, 640.0] {
            sc_net::testing::shoot(&dir, &format!("netscan_ping_{w}"), (w, 650.0), &mut |ui| v.ui(ui));
        }
        if std::env::var_os("NS_LIVE").is_some() {
            let mut v = View::new(sys::adapters());
            let st = Arc::new(scan::State::default());
            scan::run(v.adapters[v.adapter].clone(), st.clone());
            v.selected = lock(&st.nodes).iter().find(|n| !n.gateway && !n.this && !n.ports.is_empty()).map(|n| n.ip);
            v.reveal = v.selected;
            v.scan = Some(st);
            sc_net::testing::shoot(&dir, "netscan_live", (1000.0, 1600.0), &mut |ui| v.ui(ui));
            let mut p = View::new(Vec::new());
            p.tab = 1;
            p.ping_host = "1.1.1.1".into();
            p.ping_count = 5;
            p.start_ping();
            while p.pinging() {
                std::thread::sleep(Duration::from_millis(100));
            }
            sc_net::testing::shoot(&dir, "netscan_ping_live", (700.0, 700.0), &mut |ui| p.ui(ui));
        }
    }
}
