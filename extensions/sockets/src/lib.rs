//! Extension: raw socket test bench (for testing only). TCP client (plain or TLS),
//! TCP server, UDP send/listen, MQTT 3.1.1 client, DNS lookups. Every exchange is
//! logged with time, direction and size.

mod net;

use guirust::ui::{TextArea, TextEdit, Ui};
use net::{Cmd, Conn, Mqtt, MqttConn, MqttOpts, Server, Udp};
use sc_api::{tr, trf, Command, Ctx, Outcome, Pane, Plugin};
use sc_net::log::LogView;
use sc_net::{Dir, Log};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct SocketsExt;

sc_api::export!(SocketsExt);

impl Plugin for SocketsExt {
    fn id(&self) -> &'static str {
        "sockets"
    }
    fn name(&self) -> String {
        tr("sk_name").into()
    }
    fn description(&self) -> String {
        tr("sk_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "sk_open", keys: "" }]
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

/// Hex ("01 ff") when the text is hex, else the text with escapes (\r\n, \x01).
fn payload(s: &str) -> Vec<u8> {
    sc_net::bytes::parse_hex(s).unwrap_or_else(|| sc_net::bytes::unescape(s))
}

fn is_local(host: &str) -> bool {
    matches!(host.trim(), "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn bind_addr(host: &str, port: &str) -> String {
    let h = host.trim();
    if h.contains(':') && !h.starts_with('[') { format!("[{h}]:{}", port.trim()) } else { format!("{h}:{}", port.trim()) }
}

fn port_of(s: &str, log: &Log) -> Option<u16> {
    let p = s.trim().parse().ok();
    if p.is_none() {
        log.push(Dir::Error, "", trf("sk_bad_port", &[s.trim()]));
    }
    p
}

/// TLS choice: off, on (verified), on without verification (with a warning).
fn tls_row(ui: &mut Ui, tls: &mut bool, no_verify: &mut bool) -> Option<bool> {
    row(ui, "", |ui| {
        ui.horizontal(|ui| {
            ui.checkbox(tls, "TLS");
            if *tls {
                ui.checkbox(no_verify, tr("sk_no_verify"));
            }
        });
    });
    if *tls && *no_verify {
        ui.info_note(guirust::ui::Note::Warn, tr("sk_no_verify_warn"));
    }
    tls.then_some(!*no_verify)
}

fn send_row(ui: &mut Ui, enabled: bool, hex: &AtomicBool) -> bool {
    let mut go = false;
    ui.horizontal(|ui| {
        ui.set_enabled(enabled);
        go = ui.button(tr("sk_send")).clicked;
        ui.set_enabled(true);
        let mut h = hex.load(Ordering::Relaxed);
        if ui.checkbox(&mut h, tr("sk_hex")).changed {
            hex.store(h, Ordering::Relaxed);
        }
    });
    go
}

fn state(ui: &mut Ui, on: bool) {
    ui.label_dim(if on { tr("sk_state_open") } else { tr("sk_state_closed") });
}

struct TcpTab {
    host: String,
    port: String,
    tls: bool,
    no_verify: bool,
    msg: String,
    conn: Option<Conn>,
    log: Log,
    view: LogView,
}

struct ServerTab {
    host: String,
    port: String,
    msg: String,
    target: Option<u64>,
    srv: Option<Server>,
    log: Log,
    view: LogView,
}

struct UdpTab {
    host: String,
    port: String,
    to: String,
    msg: String,
    sock: Option<Udp>,
    log: Log,
    view: LogView,
}

struct MqttTab {
    host: String,
    port: String,
    tls: bool,
    no_verify: bool,
    client_id: String,
    user: String,
    pass: String,
    keep_alive: String,
    clean: bool,
    topic: String,
    qos: usize,
    retain: bool,
    msg: String,
    conn: Option<MqttConn>,
    log: Log,
    view: LogView,
}

struct DnsTab {
    name: String,
    server: String,
    kind: usize,
    log: Log,
    view: LogView,
}

pub struct Bench {
    tab: usize,
    hex: Arc<AtomicBool>,
    tcp: TcpTab,
    server: ServerTab,
    udp: UdpTab,
    mqtt: MqttTab,
    dns: DnsTab,
}

impl Default for Bench {
    fn default() -> Self {
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() % 1_000_000;
        Bench {
            tab: 0,
            hex: Arc::default(),
            tcp: TcpTab { host: "localhost".into(), port: "80".into(), tls: false, no_verify: false, msg: String::new(), conn: None, log: Log::default(), view: LogView::default() },
            server: ServerTab { host: "127.0.0.1".into(), port: "9000".into(), msg: String::new(), target: None, srv: None, log: Log::default(), view: LogView::default() },
            udp: UdpTab { host: "127.0.0.1".into(), port: "0".into(), to: "127.0.0.1:9000".into(), msg: String::new(), sock: None, log: Log::default(), view: LogView::default() },
            mqtt: MqttTab {
                host: "localhost".into(),
                port: "1883".into(),
                tls: false,
                no_verify: false,
                client_id: format!("sloppydisk-{id}"),
                user: String::new(),
                pass: String::new(),
                keep_alive: "60".into(),
                clean: true,
                topic: "test/#".into(),
                qos: 0,
                retain: false,
                msg: String::new(),
                conn: None,
                log: Log::default(),
                view: LogView::default(),
            },
            dns: DnsTab { name: "example.com".into(), server: "1.1.1.1".into(), kind: 0, log: Log::default(), view: LogView::default() },
        }
    }
}

fn alive(a: Option<&Arc<AtomicBool>>) -> bool {
    a.is_some_and(|a| a.load(Ordering::Relaxed))
}

impl Bench {
    fn tcp_ui(&mut self, ui: &mut Ui, log_h: f32) {
        let t = &mut self.tcp;
        let on = alive(t.conn.as_ref().map(|c| &c.alive));
        field(ui, tr("sk_host"), &mut t.host, "example.org");
        field(ui, tr("sk_port"), &mut t.port, "80");
        let tls = tls_row(ui, &mut t.tls, &mut t.no_verify);
        ui.horizontal(|ui| {
            if !on && ui.button(tr("sk_connect")).clicked {
                if let Some(p) = port_of(&t.port, &t.log) {
                    t.conn = Some(net::tcp_client(t.host.trim().to_string(), p, tls, t.log.clone(), self.hex.clone()));
                }
            }
            if on && ui.button(tr("sk_disconnect")).clicked {
                if let Some(c) = &t.conn {
                    let _ = c.tx.send(Cmd::Close);
                }
            }
            state(ui, on);
        });
        TextArea::new(&mut t.msg).id(ui.make_id("sk-tcp-msg")).hint(tr("sk_msg_hint")).height(80.0).show(ui);
        if send_row(ui, on, &self.hex) {
            if let Some(c) = &t.conn {
                let _ = c.tx.send(Cmd::Send(payload(&t.msg)));
            }
        }
        t.view.ui(ui, &t.log, "sk-tcp", log_h);
    }

    fn server_ui(&mut self, ui: &mut Ui, log_h: f32) {
        let s = &mut self.server;
        let on = s.srv.as_ref().is_some_and(|v| !v.stop.load(Ordering::Relaxed));
        field(ui, tr("sk_bind"), &mut s.host, "127.0.0.1");
        field(ui, tr("sk_port"), &mut s.port, "9000");
        if !is_local(&s.host) {
            ui.info_note(guirust::ui::Note::Warn, tr("sk_bind_warn"));
        }
        ui.horizontal(|ui| {
            if !on && ui.button(tr("sk_listen")).clicked {
                let addr = bind_addr(&s.host, &s.port);
                match net::tcp_server(&addr, s.log.clone(), self.hex.clone()) {
                    Ok(v) => s.srv = Some(v),
                    Err(e) => s.log.push(Dir::Error, "", format!("{addr}: {e}")),
                }
            }
            if on && ui.button(tr("sk_stop")).clicked {
                if let Some(v) = &s.srv {
                    v.stop.store(true, Ordering::Relaxed);
                }
            }
        });
        let peers: Vec<(u64, String)> = s.srv.as_ref().map(|v| v.peers.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|p| (p.id, p.addr.clone())).collect()).unwrap_or_default();
        if s.target.is_some_and(|t| !peers.iter().any(|p| p.0 == t)) {
            s.target = None;
        }
        let all = trf("sk_all_clients", &[&peers.len().to_string()]);
        row(ui, tr("sk_send_to"), |ui| {
            let cur = match s.target {
                Some(t) => peers.iter().find(|p| p.0 == t).map(|p| format!("#{} {}", p.0, p.1)).unwrap_or_default(),
                None => all.clone(),
            };
            let w = ui.available_width();
            ui.combo_box("sk-target", &cur, w, |ui| {
                if ui.selectable(s.target.is_none(), &all).clicked {
                    s.target = None;
                }
                for (id, a) in &peers {
                    if ui.selectable(s.target == Some(*id), format!("#{id} {a}")).clicked {
                        s.target = Some(*id);
                    }
                }
            });
        });
        TextArea::new(&mut s.msg).id(ui.make_id("sk-srv-msg")).hint(tr("sk_msg_hint")).height(80.0).show(ui);
        if send_row(ui, on && !peers.is_empty(), &self.hex) {
            if let Some(v) = &s.srv {
                let b = payload(&s.msg);
                v.send(s.target, || Cmd::Send(b.clone()));
            }
        }
        if let Some(t) = s.target {
            if ui.small_button(tr("sk_kick")).clicked {
                if let Some(v) = &s.srv {
                    v.send(Some(t), || Cmd::Close);
                }
            }
        }
        s.view.ui(ui, &s.log, "sk-srv", log_h);
    }

    fn udp_ui(&mut self, ui: &mut Ui, log_h: f32) {
        let u = &mut self.udp;
        let on = u.sock.as_ref().is_some_and(|v| !v.stop.load(Ordering::Relaxed));
        field(ui, tr("sk_bind"), &mut u.host, "127.0.0.1");
        field(ui, tr("sk_port"), &mut u.port, "0");
        if !is_local(&u.host) {
            ui.info_note(guirust::ui::Note::Warn, tr("sk_bind_warn"));
        }
        ui.horizontal(|ui| {
            if !on && ui.button(tr("sk_open_socket")).clicked {
                let addr = bind_addr(&u.host, &u.port);
                match net::udp(&addr, u.log.clone(), self.hex.clone()) {
                    Ok(v) => u.sock = Some(v),
                    Err(e) => u.log.push(Dir::Error, "", format!("{addr}: {e}")),
                }
            }
            if on && ui.button(tr("sk_stop")).clicked {
                if let Some(v) = &u.sock {
                    v.stop.store(true, Ordering::Relaxed);
                }
            }
            state(ui, on);
        });
        field(ui, tr("sk_udp_to"), &mut u.to, "127.0.0.1:9000");
        TextArea::new(&mut u.msg).id(ui.make_id("sk-udp-msg")).hint(tr("sk_msg_hint")).height(80.0).show(ui);
        if send_row(ui, on, &self.hex) {
            if let Some(v) = &u.sock {
                v.send(&u.to, &payload(&u.msg), &u.log, self.hex.load(Ordering::Relaxed));
            }
        }
        u.view.ui(ui, &u.log, "sk-udp", log_h);
    }

    fn mqtt_ui(&mut self, ui: &mut Ui, log_h: f32) {
        let m = &mut self.mqtt;
        let on = alive(m.conn.as_ref().map(|c| &c.alive));
        field(ui, tr("sk_host"), &mut m.host, "broker.example.org");
        field(ui, tr("sk_port"), &mut m.port, "1883 / 8883");
        let tls = tls_row(ui, &mut m.tls, &mut m.no_verify);
        field(ui, tr("sk_mqtt_client_id"), &mut m.client_id, "");
        field(ui, tr("sk_user"), &mut m.user, "");
        row(ui, tr("sk_pass"), |ui| {
            let w = ui.available_width();
            TextEdit::new(&mut m.pass).password(true).width(w).show(ui);
        });
        if tls.is_none() && !m.pass.is_empty() && !is_local(&m.host) {
            ui.info_note(guirust::ui::Note::Warn, tr("sk_plain_pass"));
        }
        row(ui, tr("sk_mqtt_keep_alive"), |ui| {
            ui.horizontal(|ui| {
                TextEdit::new(&mut m.keep_alive).width(60.0).show(ui);
                ui.checkbox(&mut m.clean, tr("sk_mqtt_clean"));
            });
        });
        ui.horizontal(|ui| {
            if !on && ui.button(tr("sk_connect")).clicked {
                if let Some(p) = port_of(&m.port, &m.log) {
                    let o = MqttOpts {
                        host: m.host.trim().to_string(),
                        port: p,
                        tls,
                        client_id: m.client_id.trim().to_string(),
                        user: m.user.clone(),
                        pass: m.pass.clone(),
                        keep_alive: m.keep_alive.trim().parse().unwrap_or(60),
                        clean: m.clean,
                    };
                    m.conn = Some(net::mqtt(o, m.log.clone(), self.hex.clone()));
                }
            }
            if on && ui.button(tr("sk_disconnect")).clicked {
                if let Some(c) = &m.conn {
                    let _ = c.tx.send(Mqtt::Close);
                }
            }
            state(ui, on);
        });
        field(ui, tr("sk_mqtt_topic"), &mut m.topic, "sensors/+/temp");
        row(ui, "QoS", |ui| {
            ui.horizontal(|ui| {
                for q in 0..3 {
                    if ui.selectable(m.qos == q, q.to_string()).clicked {
                        m.qos = q;
                    }
                }
                ui.checkbox(&mut m.retain, tr("sk_mqtt_retain"));
            });
        });
        let send = |c: &Option<MqttConn>, cmd: Mqtt| {
            if let Some(c) = c {
                let _ = c.tx.send(cmd);
            }
        };
        ui.horizontal(|ui| {
            ui.set_enabled(on);
            if ui.button(tr("sk_mqtt_subscribe")).clicked {
                send(&m.conn, Mqtt::Subscribe { topic: m.topic.trim().into(), qos: m.qos as u8 });
            }
            if ui.button(tr("sk_mqtt_unsubscribe")).clicked {
                send(&m.conn, Mqtt::Unsubscribe(m.topic.trim().into()));
            }
            ui.set_enabled(true);
        });
        TextArea::new(&mut m.msg).id(ui.make_id("sk-mqtt-msg")).hint(tr("sk_msg_hint")).height(80.0).show(ui);
        ui.horizontal(|ui| {
            ui.set_enabled(on && !m.topic.contains(['+', '#']));
            if ui.button(tr("sk_mqtt_publish")).clicked {
                send(&m.conn, Mqtt::Publish { topic: m.topic.trim().into(), payload: payload(&m.msg), qos: m.qos as u8, retain: m.retain });
            }
            ui.set_enabled(true);
            let mut h = self.hex.load(Ordering::Relaxed);
            if ui.checkbox(&mut h, tr("sk_hex")).changed {
                self.hex.store(h, Ordering::Relaxed);
            }
        });
        m.view.ui(ui, &m.log, "sk-mqtt", log_h);
    }

    fn dns_ui(&mut self, ui: &mut Ui, log_h: f32) {
        let d = &mut self.dns;
        field(ui, tr("sk_dns_name"), &mut d.name, "example.com / 1.2.3.4");
        field(ui, tr("sk_dns_server"), &mut d.server, "1.1.1.1  8.8.8.8:53");
        row(ui, tr("sk_dns_type"), |ui| {
            ui.combo_box("sk-dns-type", net::TYPES[d.kind].0, 120.0, |ui| {
                for (i, (n, _)) in net::TYPES.iter().enumerate() {
                    if ui.selectable(d.kind == i, *n).clicked {
                        d.kind = i;
                    }
                }
            });
        });
        ui.horizontal(|ui| {
            if ui.button(tr("sk_dns_query")).clicked {
                let (n, t) = net::TYPES[d.kind];
                let name = if t == 12 { net::ptr_name(&d.name) } else { d.name.trim().to_string() };
                let (server, log) = (d.server.trim().to_string(), d.log.clone());
                log.push(Dir::Out, &server, format!("{name} {n}"));
                std::thread::spawn(move || match net::dns(&server, &name, t) {
                    Ok(s) => log.push(Dir::In, &server, s),
                    Err(e) => log.push(Dir::Error, &server, e.to_string()),
                });
            }
            if ui.button(tr("sk_dns_system")).clicked {
                let (name, log) = (d.name.trim().to_string(), d.log.clone());
                log.push(Dir::Out, tr("sk_dns_os"), name.clone());
                std::thread::spawn(move || match net::system_resolve(&name) {
                    Ok(s) => log.push(Dir::In, tr("sk_dns_os"), s),
                    Err(e) => log.push(Dir::Error, tr("sk_dns_os"), e.to_string()),
                });
            }
        });
        d.view.ui(ui, &d.log, "sk-dns", log_h);
    }
}

impl Pane for Bench {
    fn title(&self) -> String {
        tr("sk_title").into()
    }

    fn ui(&mut self, ui: &mut Ui) {
        let titles = [tr("sk_tab_tcp"), tr("sk_tab_server"), "UDP", "MQTT", "DNS"];
        ui.tabs("sk-tabs", &mut self.tab, &titles);
        let log_h = (ui.available_height() - 330.0).max(220.0);
        guirust::ui::ScrollArea::vertical().id("sk-bench").show(ui, |ui| match self.tab {
            0 => self.tcp_ui(ui, log_h),
            1 => self.server_ui(ui, log_h),
            2 => self.udp_ui(ui, log_h),
            3 => self.mqtt_ui(ui, log_h),
            _ => self.dns_ui(ui, log_h),
        });
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        // The tab closed: everything it opened goes with it.
        if let Some(c) = &self.tcp.conn {
            let _ = c.tx.send(Cmd::Close);
        }
        if let Some(c) = &self.mqtt.conn {
            let _ = c.tx.send(Mqtt::Close);
        }
        if let Some(s) = &self.server.srv {
            s.stop.store(true, Ordering::Relaxed);
        }
        if let Some(u) = &self.udp.sock {
            u.stop.store(true, Ordering::Relaxed);
        }
    }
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
            players: |_| Vec::new(),
        };
        sc_api::set_host(&HOST);
    }

    fn wait(f: &dyn Fn() -> bool) -> bool {
        for _ in 0..100 {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        false
    }

    fn port(log: &Log) -> u16 {
        log.text().lines().find(|l| l.contains("sk_listening")).and_then(|l| l.rsplit(':').next()).and_then(|p| p.trim().parse().ok()).unwrap()
    }

    /// Our TCP server and client, and two UDP sockets, on localhost.
    #[test]
    fn local_round_trip() {
        test_host();
        let hex = Arc::new(AtomicBool::new(false));
        let slog = Log::default();
        let Ok(srv) = net::tcp_server("127.0.0.1:0", slog.clone(), hex.clone()) else { return }; // no sockets here
        let clog = Log::default();
        let c = net::tcp_client("127.0.0.1".into(), port(&slog), None, clog.clone(), hex.clone());
        assert!(wait(&|| srv.peers.lock().unwrap().len() == 1));
        let _ = c.tx.send(Cmd::Send(b"ping\r\n".to_vec()));
        assert!(wait(&|| slog.text().contains("ping")), "{}", slog.text());
        srv.send(None, || Cmd::Send(b"pong".to_vec()));
        assert!(wait(&|| clog.text().contains("pong")), "{}", clog.text());
        let _ = c.tx.send(Cmd::Close);
        assert!(wait(&|| !c.alive.load(Ordering::Relaxed)));
        srv.stop.store(true, Ordering::Relaxed);

        let (al, bl) = (Log::default(), Log::default());
        let a = net::udp("127.0.0.1:0", al.clone(), hex.clone()).unwrap();
        let b = net::udp("127.0.0.1:0", bl.clone(), hex).unwrap();
        a.send(&format!("127.0.0.1:{}", port(&bl)), b"hello udp", &al, false);
        assert!(wait(&|| bl.text().contains("hello udp")), "{}", bl.text());
        a.stop.store(true, Ordering::Relaxed);
        b.stop.store(true, Ordering::Relaxed);
    }
}

/// Pictures of every tab, narrow and wide: `SC_PICS=<dir> cargo test -p ext_sockets pictures -- --ignored`.
#[cfg(test)]
#[test]
#[ignore]
fn pictures() {
    let Some(dir) = std::env::var_os("SC_PICS") else { return };
    let dir = std::path::PathBuf::from(dir);
    sc_net::testing::host();
    for w in [360.0, 640.0] {
        for tab in 0..5 {
            let mut b = Bench::default();
            b.tab = tab;
            b.tcp.tls = true;
            b.tcp.no_verify = true;
            b.mqtt.tls = false;
            b.mqtt.host = "broker.example.org".into();
            b.mqtt.pass = "secret".into();
            b.server.host = "0.0.0.0".into();
            b.udp.host = "0.0.0.0".into();
            for l in [&b.tcp.log, &b.server.log, &b.udp.log, &b.mqtt.log, &b.dns.log] {
                l.push(Dir::Error, "", LONG);
                l.push(Dir::In, "1.1.1.1", "status: NOERROR, flags: rd ra\n;; ANSWER\nexample.com\t300\tA\t93.184.215.14");
            }
            sc_net::testing::shoot(&dir, &format!("sk_{tab}_{w}"), (w, 1100.0), &mut |ui| b.ui(ui));
        }
    }
}

#[cfg(test)]
const LONG: &str = "C:\\Users\\Valaki\\Nagyon\\Hosszu\\Utvonal\\amiben\\nincs\\szokoz\\sehol\\de\\megis\\ki\\kell\\ferjen\\file.json: connection refused (os error 10061) after 3 retries";
