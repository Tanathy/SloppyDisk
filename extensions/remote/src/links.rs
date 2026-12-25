//! Connecting and disconnecting saved connections by hand, several at once, and
//! reconnecting one that dropped.

use crate::{pool, store, util};
use sc_api::trf;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

/// Being connected here, waiting for their turn included.
static LINKING: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Disconnected by hand and not entered since.
static OFF: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Failures for the app to show.
static MESSAGES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn notify() {
    (sc_api::host().notify)();
}

pub fn is_off(name: &str) -> bool {
    lock(&OFF).iter().any(|n| n == name)
}

pub fn set_on(name: &str) {
    lock(&OFF).retain(|n| n != name);
}

/// Connections on their way: from here or by a listing.
pub fn connecting() -> Vec<String> {
    let mut v = pool::dialing();
    v.extend(lock(&LINKING).iter().cloned());
    v
}

pub fn take_message() -> Option<String> {
    let all = std::mem::take(&mut *lock(&MESSAGES));
    (!all.is_empty()).then(|| all.join("\n"))
}

pub fn disconnect(name: &str) {
    lock(&LINKING).retain(|n| n != name);
    let mut off = lock(&OFF);
    if !off.iter().any(|n| n == name) {
        off.push(name.to_string());
    }
    drop(off);
    pool::disconnect(name);
    crate::forget(name);
}

/// Connects each on a thread of its own, one start after the other with the pause the
/// connection sets.
pub fn connect(names: Vec<String>) {
    let up = [pool::connected(), connecting()].concat();
    let names: Vec<String> = names.into_iter().filter(|n| !up.contains(n)).collect();
    if names.is_empty() {
        return;
    }
    names.iter().for_each(|n| set_on(n));
    lock(&LINKING).extend(names.iter().cloned());
    notify();
    std::thread::spawn(move || {
        let last = names.len() - 1;
        for (i, name) in names.into_iter().enumerate() {
            let pause = store::find(&name).map_or(0, |c| c.next_wait);
            // Disconnected while it waited for its turn.
            if !lock(&LINKING).contains(&name) {
                continue;
            }
            std::thread::spawn(move || link(&name));
            if i < last {
                std::thread::sleep(Duration::from_secs(pause as u64));
            }
        }
    });
}

/// The last session of a connection broke: connects again, unless the user ended it.
pub fn dropped(name: &str) {
    if !is_off(name) {
        connect(vec![name.to_string()]);
    }
}

fn link(name: &str) {
    let r = open(name);
    lock(&LINKING).retain(|n| n != name);
    match r {
        Err(e) if !is_off(name) && !(util::is_auth(&e) && crate::ask_login(name, &e.to_string())) => {
            lock(&MESSAGES).push(format!("{name}: {e}"));
        }
        _ => {}
    }
    notify();
}

fn open(name: &str) -> io::Result<()> {
    let c = store::find(name).ok_or_else(|| util::err(io::ErrorKind::NotFound, trf("rm_disconnected", &[name])))?;
    // SSH has no anonymous login.
    if c.proto.is_ssh() && c.user.trim().is_empty() {
        crate::ask_login(name, "");
        return Ok(());
    }
    let p = pool::pool(name)?;
    if matches!(c.proto, store::Proto::S3 | store::Proto::WebDav | store::Proto::WebDavs) {
        // No standing connection: a listing tells whether the server answers.
        let dir = crate::resolve(name, "")?;
        return p.call(|s| s.list(&dir)).map(drop);
    }
    p.lease().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_api::{Ctx, Outcome, Plugin};
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Instant;

    type Clients = Arc<Mutex<Vec<(Instant, TcpStream)>>>;

    /// An FTP server that logs anyone in; its port and the control connections it took.
    fn server() -> (u16, Clients) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (port, clients) = (l.local_addr().unwrap().port(), Clients::default());
        let seen = clients.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                seen.lock().unwrap().push((Instant::now(), s.try_clone().unwrap()));
                std::thread::spawn(move || {
                    let mut out = s.try_clone().unwrap();
                    let _ = out.write_all(b"220 hi\r\n");
                    for line in BufReader::new(s).lines().map_while(Result::ok) {
                        let answer = match line.split(' ').next().unwrap_or("") {
                            "USER" => "331 password",
                            "PASS" => "230 in",
                            "PWD" => "257 \"/\"",
                            "FEAT" => "211 none",
                            _ => "200 ok",
                        };
                        if out.write_all(format!("{answer}\r\n").as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (port, clients)
    }

    fn save(name: &str, port: u16, path: &str) {
        let mut c = store::Conn::new(name.into());
        (c.proto, c.host, c.port, c.path) = (store::Proto::Ftp, "127.0.0.1".into(), port, path.into());
        (c.user, c.password) = ("me".into(), "pw".into());
        (c.timeout, c.retries, c.retry_wait, c.next_wait, c.keepalive) = (2, 1, 0, 1, 1);
        store::with(|s| s.conns.push(c));
    }

    fn until(what: &str, f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn run(cmd: &str, selected: &[PathBuf]) -> Outcome {
        let repaint = guirust::RepaintHandle::headless();
        crate::Remote.run(cmd, &Ctx { file: None, dir: Path::new(crate::ROOT), other: Path::new("C:/"), selected, repaint: &repaint })
    }

    /// Marked connections connect one after the other; one that drops comes back by
    /// itself, one disconnected by hand does not until it is entered.
    #[test]
    fn a_group_connects_reconnects_and_stays_off() {
        let _turn = crate::tests::test_host();
        let (port, clients) = server();
        save("g1", port, "/start");
        save("g2", port, "");
        // What Ctrl+A marks: the "New connection" row too.
        let all: Vec<PathBuf> = crate::root_entries().unwrap().into_iter().map(|e| e.path).filter(|p| ["remote:g1", "remote:g2", "command:remote.new"].contains(&&*p.to_string_lossy())).collect();
        assert_eq!(all.len(), 3, "an entry names the connection, not a folder on it: {all:?}");
        let on = |n: &str| pool::connected().iter().any(|x| x == n);
        assert_eq!(crate::Remote.context_items(&all), [5], "Connect only");
        run("link", &all);
        assert!(connecting().contains(&"g2".to_string()), "it waits for its turn");
        until("both connect", || on("g1") && on("g2") && connecting().is_empty());
        let at: Vec<Instant> = clients.lock().unwrap().iter().map(|c| c.0).collect();
        assert_eq!(at.len(), 2);
        assert!(at[1] - at[0] >= Duration::from_millis(900), "{:?}", at[1] - at[0]);
        assert_eq!(crate::Remote.context_items(&all), [2], "Disconnect only");

        // g2 is ended by hand, then the server drops everyone.
        run("disconnect", &all[1..]);
        assert!(!on("g2"));
        clients.lock().unwrap().drain(..).for_each(|c| drop(c.1.shutdown(Shutdown::Both)));
        std::thread::sleep(Duration::from_millis(1100));
        pool::sweep_all();
        until("g1 comes back", || on("g1") && connecting().is_empty());
        assert_eq!(clients.lock().unwrap().len(), 1, "only g1");
        assert_eq!(crate::Remote.context_items(&all), [5, 2]);

        // A panel still showing g2 re-lists it: nothing connects.
        let g2 = Path::new("remote:g2");
        assert!(matches!(crate::Remote.list(g2), Some(Ok(v)) if v.is_empty()));
        assert!(!on("g2") && clients.lock().unwrap().len() == 1);
        crate::Remote.enter(g2);
        assert!(!is_off("g2"));
        run("disconnect", &all);
        assert!(!on("g1") && take_message().is_none());
    }

    /// A server that is not there: the tries run out, then one message.
    #[test]
    fn an_unreachable_server_ends_with_a_message() {
        let _turn = crate::tests::test_host();
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        save("gone", port, "");
        run("link", &[PathBuf::from("remote:gone")]);
        assert!(connecting().contains(&"gone".to_string()));
        until("it gives up", || connecting().is_empty());
        let m = crate::Remote.take_outcome();
        assert!(matches!(&m, Some(Outcome::Message(m)) if m.starts_with("gone: ")));
        assert!(crate::Remote.take_outcome().is_none() && pool::connected().iter().all(|n| n != "gone"));
    }

    /// The start folder is part of the listing, not of the entry: F8 on the entry
    /// removes the saved connection and touches nothing on the server.
    #[test]
    fn deleting_an_entry_with_a_start_folder_removes_the_connection() {
        let _turn = crate::tests::test_host();
        save("del", 1, "/home/me");
        let e = crate::root_entries().unwrap().into_iter().find(|e| e.name == "del").unwrap();
        assert_eq!(crate::resolve("del", "").unwrap(), "/home/me");
        assert!(matches!(crate::Remote.delete(&[e.path]), Some(Ok(()))));
        assert!(store::find("del").is_none());
    }
}
