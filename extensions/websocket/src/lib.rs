//! Extension: WebSocket test bench (for testing only). A client (ws/wss, custom
//! headers and subprotocols), a server that listens and talks to many clients
//! (echo, send to one or all), and a Socket.IO (v4) client on top of WebSocket.
//! Everything sent and received is logged with time, direction and size.

mod net;

use guirust::ui::{TextArea, TextEdit, Ui};
use net::{Client, ClientOpts, Cmd, Server};
use sc_api::{tr, trf, Command, Ctx, Outcome, Pane, Plugin};
use sc_net::log::LogView;
use sc_net::{Dir, Log};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct WebSocketExt;

sc_api::export!(WebSocketExt);

impl Plugin for WebSocketExt {
    fn id(&self) -> &'static str {
        "websocket"
    }
    fn name(&self) -> String {
        tr("ws_name").into()
    }
    fn description(&self) -> String {
        tr("ws_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "ws_open", keys: "" }]
    }
    fn run(&self, _cmd: &str, _ctx: &Ctx) -> Outcome {
        Outcome::Pane(Box::new(Bench::default()))
    }
}

const LW: f32 = 110.0;

fn row(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui)) {
    ui.form_row(label, LW, f);
}

fn field(ui: &mut Ui, label: &str, text: &mut String, hint: &str) {
    row(ui, label, |ui| {
        let w = ui.available_width();
        TextEdit::new(text).hint(hint).width(w).show(ui);
    });
}

/// Text typed for a binary message: hex ("01 ff") when it is hex, else escapes ("\x01").
fn binary_of(s: &str) -> Vec<u8> {
    sc_net::bytes::parse_hex(s).unwrap_or_else(|| sc_net::bytes::unescape(s))
}

#[derive(Default)]
struct ClientTab {
    url: String,
    headers: String,
    protocols: String,
    no_verify: bool,
    msg: String,
    conn: Option<Client>,
    log: Log,
    view: LogView,
}

struct ServerTab {
    host: String,
    port: String,
    msg: String,
    target: Option<u64>,
    srv: Option<Server>,
    echo: bool,
    log: Log,
    view: LogView,
}

impl Default for ServerTab {
    fn default() -> Self {
        ServerTab { host: "127.0.0.1".into(), port: "8080".into(), msg: String::new(), target: None, srv: None, echo: false, log: Log::default(), view: LogView::default() }
    }
}

struct SioTab {
    url: String,
    ns: String,
    event: String,
    args: String,
    no_verify: bool,
    conn: Option<Client>,
    log: Log,
    view: LogView,
}

impl Default for SioTab {
    fn default() -> Self {
        SioTab { url: "http://localhost:3000".into(), ns: "/".into(), event: "message".into(), args: String::new(), no_verify: false, conn: None, log: Log::default(), view: LogView::default() }
    }
}

#[derive(Default)]
pub struct Bench {
    tab: usize,
    hex: Arc<AtomicBool>,
    client: ClientTab,
    server: ServerTab,
    sio: SioTab,
}

fn alive(c: &Option<Client>) -> bool {
    c.as_ref().is_some_and(|c| c.alive.load(Ordering::Relaxed))
}

fn tls_warning(ui: &mut Ui, no_verify: &mut bool) {
    row(ui, "", |ui| {
        ui.checkbox(no_verify, tr("ws_no_verify"));
    });
    if *no_verify {
        ui.info_note(guirust::ui::Note::Warn, tr("ws_no_verify_warn"));
    }
}

/// Send buttons for a message editor; returns the command to send.
fn send_buttons(ui: &mut Ui, msg: &str, enabled: bool, hex: &AtomicBool) -> Option<Cmd> {
    let mut out = None;
    ui.horizontal(|ui| {
        ui.set_enabled(enabled);
        if ui.button(tr("ws_send_text")).clicked {
            out = Some(Cmd::Text(msg.to_string()));
        }
        if ui.button(tr("ws_send_binary")).clicked {
            out = Some(Cmd::Binary(binary_of(msg)));
        }
        if ui.button(tr("ws_ping")).clicked {
            out = Some(Cmd::Ping(msg.as_bytes().iter().copied().take(125).collect()));
        }
        ui.set_enabled(true);
        let mut h = hex.load(Ordering::Relaxed);
        if ui.checkbox(&mut h, tr("ws_hex")).changed {
            hex.store(h, Ordering::Relaxed);
        }
    });
    out
}

impl Bench {
    fn client_ui(&mut self, ui: &mut Ui, log_h: f32) {
        let c = &mut self.client;
        let on = alive(&c.conn);
        field(ui, tr("ws_url"), &mut c.url, "wss://echo.example.org/socket");
        field(ui, tr("ws_protocols"), &mut c.protocols, "chat, superchat");
        row(ui, tr("ws_headers"), |ui| {
            TextArea::new(&mut c.headers).hint("Authorization: Bearer …").height(56.0).show(ui);
        });
        tls_warning(ui, &mut c.no_verify);
        ui.horizontal(|ui| {
            if !on && ui.button(tr("ws_connect")).clicked {
                let o = ClientOpts { url: c.url.clone(), headers: c.headers.clone(), protocols: c.protocols.clone(), verify: !c.no_verify };
                c.conn = Some(net::client(o, c.log.clone(), self.hex.clone(), Vec::new(), |_| None));
            }
            if on && ui.button(tr("ws_disconnect")).clicked {
                if let Some(k) = &c.conn {
                    let _ = k.tx.send(Cmd::Close);
                }
            }
            ui.label_dim(if on { tr("ws_state_open") } else { tr("ws_state_closed") });
        });
        TextArea::new(&mut c.msg).id(ui.make_id("ws-client-msg")).hint(tr("ws_msg_hint")).height(80.0).show(ui);
        if let Some(cmd) = send_buttons(ui, &c.msg, on, &self.hex) {
            if let Some(k) = &c.conn {
                let _ = k.tx.send(cmd);
            }
        }
        c.view.ui(ui, &c.log, "ws-client", log_h);
    }

    fn server_ui(&mut self, ui: &mut Ui, log_h: f32) {
        let s = &mut self.server;
        let on = s.srv.as_ref().is_some_and(|v| !v.stop.load(Ordering::Relaxed));
        field(ui, tr("ws_bind"), &mut s.host, "127.0.0.1");
        field(ui, tr("ws_port"), &mut s.port, "8080");
        if !matches!(s.host.trim(), "127.0.0.1" | "localhost" | "::1" | "[::1]") {
            ui.info_note(guirust::ui::Note::Warn, tr("ws_bind_warn"));
        }
        ui.horizontal(|ui| {
            if !on && ui.button(tr("ws_listen")).clicked {
                let host = s.host.trim();
                let addr = if host.contains(':') && !host.starts_with('[') { format!("[{host}]:{}", s.port.trim()) } else { format!("{host}:{}", s.port.trim()) };
                match net::listen(&addr, s.log.clone(), self.hex.clone()) {
                    Ok(v) => {
                        v.echo.store(s.echo, Ordering::Relaxed);
                        s.srv = Some(v);
                    }
                    Err(e) => s.log.push(Dir::Error, "", format!("{addr}: {e}")),
                }
            }
            if on && ui.button(tr("ws_stop")).clicked {
                if let Some(v) = &s.srv {
                    v.stop.store(true, Ordering::Relaxed);
                }
            }
            if ui.checkbox(&mut s.echo, tr("ws_echo")).changed {
                if let Some(v) = &s.srv {
                    v.echo.store(s.echo, Ordering::Relaxed);
                }
            }
        });
        let peers: Vec<(u64, String)> = s.srv.as_ref().map(|v| v.peers.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|p| (p.id, p.addr.clone())).collect()).unwrap_or_default();
        if s.target.is_some_and(|t| !peers.iter().any(|p| p.0 == t)) {
            s.target = None;
        }
        row(ui, tr("ws_send_to"), |ui| {
            let cur = match s.target {
                Some(t) => peers.iter().find(|p| p.0 == t).map(|p| format!("#{} {}", p.0, p.1)).unwrap_or_default(),
                None => trf("ws_all_clients", &[&peers.len().to_string()]),
            };
            let w = ui.available_width();
            ui.combo_box("ws-target", &cur, w, |ui| {
                if ui.selectable(s.target.is_none(), trf("ws_all_clients", &[&peers.len().to_string()])).clicked {
                    s.target = None;
                }
                for (id, a) in &peers {
                    if ui.selectable(s.target == Some(*id), format!("#{id} {a}")).clicked {
                        s.target = Some(*id);
                    }
                }
            });
        });
        TextArea::new(&mut s.msg).id(ui.make_id("ws-server-msg")).hint(tr("ws_msg_hint")).height(80.0).show(ui);
        let msg = s.msg.clone();
        if let Some(cmd) = send_buttons(ui, &msg, on && !peers.is_empty(), &self.hex) {
            if let Some(v) = &s.srv {
                // One command per client.
                let mk = move || match &cmd {
                    Cmd::Text(t) => Cmd::Text(t.clone()),
                    Cmd::Binary(b) => Cmd::Binary(b.clone()),
                    Cmd::Ping(b) => Cmd::Ping(b.clone()),
                    Cmd::Close => Cmd::Close,
                };
                v.send(s.target, mk);
            }
        }
        if let Some(t) = s.target {
            if ui.small_button(tr("ws_kick")).clicked {
                if let Some(v) = &s.srv {
                    v.send(Some(t), || Cmd::Close);
                }
            }
        }
        s.view.ui(ui, &s.log, "ws-server", log_h);
    }

    fn sio_ui(&mut self, ui: &mut Ui, log_h: f32) {
        let s = &mut self.sio;
        let on = alive(&s.conn);
        field(ui, tr("ws_url"), &mut s.url, "http://localhost:3000");
        field(ui, tr("ws_sio_ns"), &mut s.ns, "/");
        tls_warning(ui, &mut s.no_verify);
        ui.horizontal(|ui| {
            if !on && ui.button(tr("ws_connect")).clicked {
                let ns = sio_ns(&s.ns);
                let o = ClientOpts { url: sio_url(&s.url), headers: String::new(), protocols: String::new(), verify: !s.no_verify };
                s.conn = Some(net::client(o, s.log.clone(), self.hex.clone(), Vec::new(), move |t| sio_reply(t, &ns)));
            }
            if on && ui.button(tr("ws_disconnect")).clicked {
                if let Some(k) = &s.conn {
                    let _ = k.tx.send(Cmd::Text(format!("41{}", sio_prefix(&sio_ns(&s.ns)))));
                    let _ = k.tx.send(Cmd::Close);
                }
            }
            ui.label_dim(if on { tr("ws_state_open") } else { tr("ws_state_closed") });
        });
        field(ui, tr("ws_sio_event"), &mut s.event, "message");
        row(ui, tr("ws_sio_args"), |ui| {
            TextArea::new(&mut s.args).hint(r#""hello", {"n": 1}"#).height(60.0).show(ui);
        });
        ui.horizontal(|ui| {
            ui.set_enabled(on);
            if ui.button(tr("ws_sio_emit")).clicked {
                if let Some(k) = &s.conn {
                    let _ = k.tx.send(Cmd::Text(sio_emit(&sio_ns(&s.ns), &s.event, &s.args)));
                }
            }
            ui.set_enabled(true);
        });
        s.view.ui(ui, &s.log, "ws-sio", log_h);
    }
}

// ---- Socket.IO v4 over WebSocket (Engine.IO 4) ----

/// "http://host:3000/x" → "ws://host:3000/socket.io/?EIO=4&transport=websocket".
fn sio_url(u: &str) -> String {
    let u = u.trim();
    let (scheme, rest) = u.split_once("://").unwrap_or(("http", u));
    let ws = if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("wss") { "wss" } else { "ws" };
    let host = rest.split('/').next().unwrap_or(rest);
    format!("{ws}://{host}/socket.io/?EIO=4&transport=websocket")
}

fn sio_ns(ns: &str) -> String {
    let n = ns.trim();
    if n.is_empty() || n == "/" { "/".into() } else if n.starts_with('/') { n.into() } else { format!("/{n}") }
}

/// The namespace part of a packet ("" for the main one).
fn sio_prefix(ns: &str) -> String {
    if ns == "/" { String::new() } else { format!("{ns},") }
}

/// Engine.IO open → Socket.IO connect; ping → pong.
fn sio_reply(t: &str, ns: &str) -> Option<String> {
    if t.starts_with('0') {
        Some(format!("40{}", sio_prefix(ns)))
    } else if t == "2" {
        Some("3".into())
    } else {
        None
    }
}

fn sio_emit(ns: &str, event: &str, args: &str) -> String {
    let ev = event.replace('\\', "\\\\").replace('"', "\\\"");
    let args = args.trim();
    if args.is_empty() { format!("42{}[\"{ev}\"]", sio_prefix(ns)) } else { format!("42{}[\"{ev}\",{args}]", sio_prefix(ns)) }
}

impl Pane for Bench {
    fn title(&self) -> String {
        tr("ws_title").into()
    }

    fn ui(&mut self, ui: &mut Ui) {
        let titles = [tr("ws_tab_client"), tr("ws_tab_server"), tr("ws_tab_sio")];
        ui.tabs("ws-tabs", &mut self.tab, &titles);
        let log_h = (ui.available_height() - 330.0).max(220.0);
        guirust::ui::ScrollArea::vertical().id("ws-bench").show(ui, |ui| match self.tab {
            0 => self.client_ui(ui, log_h),
            1 => self.server_ui(ui, log_h),
            _ => self.sio_ui(ui, log_h),
        });
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        // The tab closed: connections and the listener go with it.
        for c in [&self.client.conn, &self.sio.conn].into_iter().flatten() {
            let _ = c.tx.send(Cmd::Close);
        }
        if let Some(s) = &self.server.srv {
            s.stop.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_io_packets() {
        assert_eq!(sio_url("https://x.org:8443/app"), "wss://x.org:8443/socket.io/?EIO=4&transport=websocket");
        assert_eq!(sio_reply("0{\"sid\":\"a\"}", "/"), Some("40".into()));
        assert_eq!(sio_reply("0{}", "/chat"), Some("40/chat,".into()));
        assert_eq!(sio_reply("2", "/"), Some("3".into()));
        assert_eq!(sio_emit("/", "hi", r#"1, "a""#), r#"42["hi",1, "a"]"#);
        assert_eq!(sio_emit("/n", "e\"v", ""), r#"42/n,["e\"v"]"#);
        assert_eq!(binary_of("01 ff"), vec![1, 255]);
        assert_eq!(binary_of(r"a\x00"), b"a\0");
    }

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
            players: |_| Vec::new(),
        };
        sc_api::set_host(&HOST);
    }

    /// Our server and our client on localhost: handshake, text both ways, echo, close.
    #[test]
    fn local_round_trip() {
        test_host();
        let slog = Log::default();
        let hex = Arc::new(AtomicBool::new(false));
        let srv = net::listen("127.0.0.1:0", slog.clone(), hex.clone());
        let Ok(srv) = srv else { return }; // no sockets in this sandbox
        let text = slog.text();
        let port = text.rsplit(':').next().unwrap().trim().trim_end_matches('/').to_string();
        srv.echo.store(true, Ordering::Relaxed);
        let clog = Log::default();
        let o = ClientOpts { url: format!("ws://127.0.0.1:{port}/x"), headers: "X-Test: 1".into(), protocols: String::new(), verify: true };
        let c = net::client(o, clog.clone(), hex, vec!["hello".into()], |_| None);
        let wait = |f: &dyn Fn() -> bool| {
            for _ in 0..100 {
                if f() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            false
        };
        assert!(wait(&|| clog.text().contains("← ") && clog.text().contains("hello")), "client log:\n{}", clog.text());
        assert!(slog.text().contains("GET /x") && slog.text().contains("x-test: 1"), "server log:\n{}", slog.text());
        let _ = c.tx.send(Cmd::Close);
        assert!(wait(&|| !c.alive.load(Ordering::Relaxed)));
        srv.stop.store(true, Ordering::Relaxed);
    }
}

/// Pictures of every tab, narrow and wide: `SC_PICS=<dir> cargo test -p ext_websocket pictures -- --ignored`.
#[cfg(test)]
#[test]
#[ignore]
fn pictures() {
    let Some(dir) = std::env::var_os("SC_PICS") else { return };
    let dir = std::path::PathBuf::from(dir);
    sc_net::testing::host();
    for w in [360.0, 640.0] {
        for tab in 0..3 {
            let mut b = Bench::default();
            b.tab = tab;
            b.client.no_verify = true;
            b.sio.no_verify = true;
            b.server.host = "0.0.0.0".into();
            for l in [&b.client.log, &b.server.log, &b.sio.log] {
                l.push(Dir::Error, "", LONG);
                l.push(Dir::In, "#1 127.0.0.1:50000", "{\"message\":\"hello\",\"list\":[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20]}");
            }
            sc_net::testing::shoot(&dir, &format!("ws_{tab}_{w}"), (w, 900.0), &mut |ui| b.ui(ui));
        }
    }
}

#[cfg(test)]
const LONG: &str = "C:\\Users\\Valaki\\Nagyon\\Hosszu\\Utvonal\\amiben\\nincs\\szokoz\\sehol\\de\\megis\\ki\\kell\\ferjen\\file.json: connection refused (os error 10061) after 3 retries";
