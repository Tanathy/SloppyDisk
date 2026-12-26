//! Extension: raw socket test bench (for testing only). TCP client (plain or TLS),
//! TCP server, UDP send/listen, MQTT 3.1.1 client, DNS lookups. Every exchange is
//! logged with time, direction and size.

mod net;

use guirust::ui::{TextArea, TextEdit, Ui};
use net::{Cmd, Conn, Mqtt, MqttConn, MqttOpts, Server, Udp};
use sc_api::{look, tr, trf, Command, Ctx, Outcome, Pane, Plugin};
use sc_net::log::LogView;
use sc_net::{page, Dir, Log};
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

/// Width of a number field (port, seconds).
const NUM_W: f32 = 90.0;
const DATA_H: f32 = 80.0;
/// Room beside the MQTT topic for its QoS and the box of "Retain", without its text.
const QOS_W: f32 = 190.0;

fn field(ui: &mut Ui, label: &str, text: &mut String, hint: &str) {
    look::row(ui, label, |ui| {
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

fn tls_of(on: bool, no_verify: bool) -> Option<bool> {
    on.then_some(!no_verify)
}

/// Port, and beside it TLS: off, on (verified), or on without verification (with a warning).
fn port_row(ui: &mut Ui, port: &mut String, hint: &str, tls: &mut bool, no_verify: &mut bool) {
    look::row(ui, tr("sk_port"), |ui| {
        ui.horizontal(|ui| {
            TextEdit::new(port).hint(hint).width(NUM_W).show(ui);
            ui.checkbox(tls, "TLS");
            if *tls {
                ui.checkbox(no_verify, tr("sk_no_verify"));
            }
        });
    });
    if *tls && *no_verify {
        ui.info_note(guirust::ui::Note::Warn, tr("sk_no_verify_warn"));
    }
}

/// Address and port to listen on.
fn bind_rows(ui: &mut Ui, host: &mut String, port: &mut String, hint: &str) {
    field(ui, tr("sk_bind"), host, "127.0.0.1");
    look::row(ui, tr("sk_port"), |ui| {
        TextEdit::new(port).hint(hint).width(NUM_W).show(ui);
    });
    if !is_local(host) {
        ui.info_note(guirust::ui::Note::Warn, tr("sk_bind_warn"));
    }
}

/// The "Data" heading with its send button and the hex switch; true: send.
fn data_heading(ui: &mut Ui, send: &str, enabled: bool, hex: &AtomicBool) -> bool {
    page::heading(ui, tr("sk_data"), |ui, _| {
        ui.set_enabled(enabled);
        let go = ui.button(send).clicked;
        ui.set_enabled(true);
        let mut h = hex.load(Ordering::Relaxed);
        if ui.checkbox(&mut h, tr("sk_hex")).changed {
            hex.store(h, Ordering::Relaxed);
        }
        go
    })
}

fn data_field(ui: &mut Ui, salt: &str, msg: &mut String) {
    let id = ui.make_id(salt);
    page::editor(ui, TextArea::new(msg).id(id).hint(tr("sk_msg_hint")).height(DATA_H));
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
    fn tcp_ui(&mut self, ui: &mut Ui, bottom: f32) {
        let t = &mut self.tcp;
        let on = alive(t.conn.as_ref().map(|c| &c.alive));
        page::heading(ui, tr("sk_connection"), |ui, _| {
            if !on && ui.button(tr("sk_connect")).clicked {
                if let Some(p) = port_of(&t.port, &t.log) {
                    t.conn = Some(net::tcp_client(t.host.trim().to_string(), p, tls_of(t.tls, t.no_verify), t.log.clone(), self.hex.clone()));
                }
            }
            if on && ui.button(tr("sk_disconnect")).clicked {
                if let Some(c) = &t.conn {
                    let _ = c.tx.send(Cmd::Close);
                }
            }
            state(ui, on);
        });
        look::card(ui, |ui| {
            field(ui, tr("sk_host"), &mut t.host, "example.org");
            port_row(ui, &mut t.port, "80", &mut t.tls, &mut t.no_verify);
        });
        if data_heading(ui, tr("sk_send"), on, &self.hex) {
            if let Some(c) = &t.conn {
                let _ = c.tx.send(Cmd::Send(payload(&t.msg)));
            }
        }
        data_field(ui, "sk-tcp-msg", &mut t.msg);
        t.view.ui(ui, &t.log, "sk-tcp", bottom);
    }

    fn server_ui(&mut self, ui: &mut Ui, bottom: f32) {
        let s = &mut self.server;
        let on = s.srv.as_ref().is_some_and(|v| !v.stop.load(Ordering::Relaxed));
        page::heading(ui, tr("sk_connection"), |ui, _| {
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
        look::card(ui, |ui| bind_rows(ui, &mut s.host, &mut s.port, "9000"));
        let peers: Vec<(u64, String)> = s.srv.as_ref().map(|v| v.peers.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|p| (p.id, p.addr.clone())).collect()).unwrap_or_default();
        if s.target.is_some_and(|t| !peers.iter().any(|p| p.0 == t)) {
            s.target = None;
        }
        if data_heading(ui, tr("sk_send"), on && !peers.is_empty(), &self.hex) {
            if let Some(v) = &s.srv {
                let b = payload(&s.msg);
                v.send(s.target, || Cmd::Send(b.clone()));
            }
        }
        look::card(ui, |ui| {
            let all = trf("sk_all_clients", &[&peers.len().to_string()]);
            look::row(ui, tr("sk_send_to"), |ui| {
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
                if let Some(t) = s.target {
                    if ui.button(tr("sk_kick")).clicked {
                        if let Some(v) = &s.srv {
                            v.send(Some(t), || Cmd::Close);
                        }
                    }
                }
            });
        });
        data_field(ui, "sk-srv-msg", &mut s.msg);
        s.view.ui(ui, &s.log, "sk-srv", bottom);
    }

    fn udp_ui(&mut self, ui: &mut Ui, bottom: f32) {
        let u = &mut self.udp;
        let on = u.sock.as_ref().is_some_and(|v| !v.stop.load(Ordering::Relaxed));
        page::heading(ui, tr("sk_connection"), |ui, _| {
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
        look::card(ui, |ui| bind_rows(ui, &mut u.host, &mut u.port, "0"));
        if data_heading(ui, tr("sk_send"), on, &self.hex) {
            if let Some(v) = &u.sock {
                v.send(&u.to, &payload(&u.msg), &u.log, self.hex.load(Ordering::Relaxed));
            }
        }
        look::card(ui, |ui| field(ui, tr("sk_udp_to"), &mut u.to, "127.0.0.1:9000"));
        data_field(ui, "sk-udp-msg", &mut u.msg);
        u.view.ui(ui, &u.log, "sk-udp", bottom);
    }

    fn mqtt_ui(&mut self, ui: &mut Ui, bottom: f32) {
        let m = &mut self.mqtt;
        let on = alive(m.conn.as_ref().map(|c| &c.alive));
        let tls = tls_of(m.tls, m.no_verify);
        page::heading(ui, tr("sk_connection"), |ui, _| {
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
        look::card(ui, |ui| {
            field(ui, tr("sk_host"), &mut m.host, "broker.example.org");
            port_row(ui, &mut m.port, "1883 / 8883", &mut m.tls, &mut m.no_verify);
            field(ui, tr("sk_mqtt_client_id"), &mut m.client_id, "");
            field(ui, tr("sk_user"), &mut m.user, "");
            look::row(ui, tr("sk_pass"), |ui| {
                let w = ui.available_width();
                TextEdit::new(&mut m.pass).password(true).width(w).show(ui);
            });
            if tls.is_none() && !m.pass.is_empty() && !is_local(&m.host) {
                ui.info_note(guirust::ui::Note::Warn, tr("sk_plain_pass"));
            }
            look::row(ui, tr("sk_mqtt_keep_alive"), |ui| {
                ui.horizontal(|ui| {
                    TextEdit::new(&mut m.keep_alive).width(NUM_W).show(ui);
                    ui.checkbox(&mut m.clean, tr("sk_mqtt_clean"));
                });
            });
        });
        let send = |c: &Option<MqttConn>, cmd: Mqtt| {
            if let Some(c) = c {
                let _ = c.tx.send(cmd);
            }
        };
        let topic = m.topic.trim().to_string();
        page::heading(ui, tr("sk_mqtt_topic"), |ui, _| {
            ui.set_enabled(on);
            if ui.button(tr("sk_mqtt_unsubscribe")).clicked {
                send(&m.conn, Mqtt::Unsubscribe(topic.clone()));
            }
            if ui.button(tr("sk_mqtt_subscribe")).clicked {
                send(&m.conn, Mqtt::Subscribe { topic: topic.clone(), qos: m.qos as u8 });
            }
        });
        look::card(ui, |ui| {
            look::row(ui, tr("sk_mqtt_topic_name"), |ui| {
                ui.horizontal(|ui| {
                    let used = QOS_W + ui.text_size(&tr("sk_mqtt_retain").into()).0;
                    let w = (ui.available_width() - used).max(NUM_W * 2.0);
                    TextEdit::new(&mut m.topic).hint("sensors/+/temp").width(w).show(ui);
                    ui.label("QoS");
                    for q in 0..3 {
                        if ui.selectable(m.qos == q, q.to_string()).clicked {
                            m.qos = q;
                        }
                    }
                    ui.checkbox(&mut m.retain, tr("sk_mqtt_retain"));
                });
            });
        });
        if data_heading(ui, tr("sk_mqtt_publish"), on && !topic.contains(['+', '#']), &self.hex) {
            send(&m.conn, Mqtt::Publish { topic, payload: payload(&m.msg), qos: m.qos as u8, retain: m.retain });
        }
        data_field(ui, "sk-mqtt-msg", &mut m.msg);
        m.view.ui(ui, &m.log, "sk-mqtt", bottom);
    }

    fn dns_ui(&mut self, ui: &mut Ui, bottom: f32) {
        let d = &mut self.dns;
        page::heading(ui, tr("sk_dns_lookup"), |ui, _| {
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
        look::card(ui, |ui| {
            field(ui, tr("sk_dns_name"), &mut d.name, "example.com / 1.2.3.4");
            field(ui, tr("sk_dns_server"), &mut d.server, "1.1.1.1  8.8.8.8:53");
            look::row(ui, tr("sk_dns_type"), |ui| {
                ui.combo_box("sk-dns-type", net::TYPES[d.kind].0, NUM_W, |ui| {
                    for (i, (n, _)) in net::TYPES.iter().enumerate() {
                        if ui.selectable(d.kind == i, *n).clicked {
                            d.kind = i;
                        }
                    }
                });
            });
        });
        d.view.ui(ui, &d.log, "sk-dns", bottom);
    }
}

impl Pane for Bench {
    fn title(&self) -> String {
        tr("sk_title").into()
    }

    fn ui(&mut self, ui: &mut Ui) {
        let titles = [tr("sk_tab_tcp"), tr("sk_tab_server"), "UDP", "MQTT", "DNS"];
        look::tabs(ui, "sk-tabs", &mut self.tab, &titles);
        page::page(ui, "sk-bench", |ui, bottom| match self.tab {
            0 => self.tcp_ui(ui, bottom),
            1 => self.server_ui(ui, bottom),
            2 => self.udp_ui(ui, bottom),
            3 => self.mqtt_ui(ui, bottom),
            _ => self.dns_ui(ui, bottom),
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
            trash: |_| Ok(()),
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
            sc_net::testing::shoot(&dir, &format!("sk_{tab}_{w}"), (w, 650.0), &mut |ui| b.ui(ui));
        }
    }
}

#[cfg(test)]
const LONG: &str = "C:\\Users\\Valaki\\Nagyon\\Hosszu\\Utvonal\\amiben\\nincs\\szokoz\\sehol\\de\\megis\\ki\\kell\\ferjen\\file.json: connection refused (os error 10061) after 3 retries";
