//! Against the `openssl` program: `openssl s_server` on this machine, with certificates made here.

use super::*;
use std::io::{BufRead, BufReader};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

fn openssl() -> Command {
    let git = Path::new(r"C:\Program Files\Git\usr\bin\openssl.exe");
    Command::new(if git.exists() { git } else { Path::new("openssl") })
}

struct Dir(PathBuf);

impl Dir {
    fn run(&self, args: &str) {
        let o = openssl().current_dir(&self.0).args(args.split(' ')).output().expect("these tests need the openssl program");
        assert!(o.status.success(), "{args}: {}", String::from_utf8_lossy(&o.stderr));
    }

    /// `name.pem` and `name.key`, issued by `by` (itself, when it is the same).
    fn cert(&self, name: &str, by: &str, days: &str, ext: &str) {
        std::fs::write(self.0.join(format!("{name}.ext")), ext).unwrap();
        self.run(&format!("req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -subj /CN={name} -keyout {name}.key -out {name}.csr"));
        let by = if by == name { format!("-signkey {name}.key") } else { format!("-CA {by}.pem -CAkey {by}.key -CAcreateserial -CAserial {name}.srl") };
        self.run(&format!("x509 -req -in {name}.csr {by} -days {days} -extfile {name}.ext -out {name}.pem"));
    }
}

/// The certificates, made once for all the tests.
fn dir() -> &'static Dir {
    static DIR: OnceLock<Dir> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = Dir(std::env::current_exe().unwrap().with_file_name("tls_tests"));
        std::fs::create_dir_all(&d.0).unwrap();
        let ca = "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign\n";
        let site = "basicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:good.test,DNS:*.wild.test,IP:127.0.0.1\n";
        d.cert("root", "root", "30", ca);
        d.cert("stranger", "stranger", "30", ca);
        d.cert("good", "root", "30", site);
        d.cert("expired", "root", "-1", site);
        d.cert("foreign", "stranger", "30", site);
        d.cert("alone", "alone", "30", site);
        d.cert("client", "root", "30", &site.replace("serverAuth", "clientAuth"));
        d.cert("under", "good", "30", site);
        d.cert("middle", "root", "30", ca);
        d.cert("through", "middle", "30", site);
        d.run("x509 -in root.pem -outform DER -out root.der");
        d
    })
}

struct Server {
    child: Child,
    port: u16,
    out: BufReader<std::process::ChildStdout>,
}

impl Server {
    fn new(cert: &str, args: &str) -> Server {
        let mut child = openssl()
            .current_dir(&dir().0)
            .args(["s_server", "-accept", "127.0.0.1:0", "-cert", &format!("{cert}.pem"), "-key", &format!("{cert}.key")])
            .args(args.split_whitespace())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let port = loop {
            let mut l = String::new();
            assert_ne!(out.read_line(&mut l).unwrap(), 0, "the server ended");
            if let Some(a) = l.strip_prefix("ACCEPT ") {
                break a.trim().rsplit(':').next().unwrap().parse().unwrap();
            }
        };
        Server { child, port, out }
    }

    fn tcp(&self) -> TcpStream {
        let s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s
    }

    fn connect(&self, cfg: &Arc<Config>, name: &str) -> io::Result<Stream<TcpStream>> {
        Stream::connect(cfg, name, self.tcp())
    }

    /// Typed at the server: a single letter is a command to it, the rest goes to the client.
    fn say(&mut self, s: &str) {
        // Only the first letter of what it reads at once can be a command.
        std::thread::sleep(Duration::from_millis(300));
        self.child.stdin.as_mut().unwrap().write_all(s.as_bytes()).unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn trusting(alpn: &[&[u8]]) -> Arc<Config> {
    let mut c = client_config(true, alpn).unwrap();
    let d = &dir().0;
    sys::tests::trust(Arc::get_mut(&mut c).unwrap(), &std::fs::read(d.join("root.der")).unwrap(), &d.join("root.pem"));
    c
}

fn line(s: &mut impl Read) -> String {
    let (mut l, mut b) = (Vec::new(), [0]);
    while !l.ends_with(b"\n") {
        s.read_exact(&mut b).unwrap();
        l.push(b[0]);
    }
    String::from_utf8(l).unwrap()
}

#[test]
fn talks_and_goes_on_after_a_time_limit() {
    for v in ["1_2", "1_3"] {
        let cfg = trusting(&[b"h9", b"http/1.1"]);
        let s = Server::new("good", &format!("-rev -alpn http/1.1 -tls{v}"));
        let mut c = s.connect(&cfg, "good.test").unwrap();
        let about = c.session().describe();
        assert!(about.starts_with(&format!("TLSv{}, TLS_", v.replace('_', "."))) && about.contains("ALPN http/1.1") && about.contains(" 1 cert(s), SHA-256 "), "{about}");
        c.sock().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        for word in ["abc", "defg"] {
            for _ in 0..2 {
                let e = c.read(&mut [0; 9]).unwrap_err();
                assert!(matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut), "{e:?}");
            }
            c.write_all(format!("{word}\n").as_bytes()).unwrap();
            c.sock().set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            assert_eq!(line(&mut c), word.chars().rev().chain(['\n']).collect::<String>());
            c.sock().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        }
        c.close().unwrap();
        assert!(c.write(b"x").is_err());
    }
}

#[test]
fn carries_much_both_ways() {
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    std::fs::write(dir().0.join("much.bin"), &data).unwrap();
    for v in ["1_2", "1_3"] {
        let cfg = trusting(&[]);
        let s = Server::new("good", &format!("-WWW -tls{v}"));
        let mut c = s.connect(&cfg, "good.test").unwrap();
        c.write_all(b"GET /much.bin HTTP/1.0\r\n\r\n").unwrap();
        while line(&mut c) != "\r\n" {}
        let mut got = vec![0; data.len()];
        c.read_exact(&mut got).unwrap();
        assert!(got == data);
        let mut more = Vec::new();
        c.read_to_end(&mut more).unwrap();
        assert!(more.is_empty(), "{} bytes after the end", more.len());

        let mut s = Server::new("good", &format!("-tls{v}"));
        let mut c = s.connect(&cfg, "good.test").unwrap();
        let text: Vec<u8> = data.iter().map(|b| b'a' + b % 26).chain(*b"\nEND\n").collect();
        let sent = text.clone();
        let t = std::thread::spawn(move || {
            c.write_all(&sent).unwrap();
            c.close().unwrap();
            // Hanging up over unread session tickets would reset the connection.
            let _ = io::copy(&mut c, &mut io::sink());
        });
        while !line(&mut s.out).starts_with("CIPHER is ") {}
        let mut all = Vec::new();
        while !all.ends_with(b"\nEND\n") {
            s.out.read_until(b'\n', &mut all).unwrap();
        }
        t.join().unwrap();
        assert!(all.ends_with(&text));
    }
}

#[test]
fn checks_the_certificate() {
    for (cert, name, good) in [
        ("good", "good.test", true),
        ("good", "GOOD.test.", true),
        ("good", "a.wild.test", true),
        ("good", "127.0.0.1", true),
        ("good", "other.test", false),
        ("good", "good.test.other", false),
        ("good", "a.b.wild.test", false),
        ("good", "wild.test", false),
        ("good", "127.0.0.2", false),
        ("good", "::1", false),
        ("expired", "good.test", false),
        ("foreign", "good.test", false),
        ("alone", "good.test", false),
        ("client", "good.test", false),
        ("under -cert_chain good.pem", "good.test", false),
        ("through -cert_chain middle.pem", "good.test", true),
        ("through", "good.test", false),
    ] {
        for v in ["1_2", "1_3"] {
            let (cert, more) = cert.split_once(' ').unwrap_or((cert, ""));
            let s = Server::new(cert, &format!("-rev -tls{v} {more}"));
            let (cfg, system, any) = (trusting(&[]), client_config(true, &[]).unwrap(), client_config(false, &[]).unwrap());
            let r = s.connect(&cfg, name).map(drop);
            assert_eq!(r.is_ok(), good, "{cert} as {name}, {v}: {r:?}");
            if let Err(e) = r {
                assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
                println!("{cert} as {name}, {v}: {e}");
            }
            // The system does not know this authority; without the check all of them will do.
            assert!(s.connect(&system, name).is_err());
            let mut c = s.connect(&any, name).unwrap();
            c.write_all(b"ab\n").unwrap();
            assert_eq!(line(&mut c), "ba\n");
        }
    }
    for bad in ["", "a b", "a\0b", "é.test", ".test", "a..test", "good.test.."] {
        assert!(host(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn resumes_sessions_within_a_config() {
    for v in ["1_2", "1_3"] {
        let s = Server::new("good", &format!("-www -tls{v}"));
        let ask = |cfg: &Arc<Config>, name: &str| {
            let mut c = s.connect(cfg, name).unwrap();
            c.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
            let mut page = Vec::new();
            let _ = c.read_to_end(&mut page);
            let page = String::from_utf8_lossy(&page);
            let _ = c.close();
            assert!(c.session().describe().contains(" 1 cert(s)"));
            assert_ne!(page.contains("\nNew, TLS"), page.contains("\nReused, TLS"), "{page}");
            page.contains("\nReused, TLS")
        };
        let cfg = trusting(&[]);
        assert_eq!([(); 6].map(|_| ask(&cfg, "good.test")), [false, true, true, true, true, true], "{v}");
        // A session says nothing about another name, nor to another config.
        assert!(!ask(&cfg, "a.wild.test"));
        assert!(!ask(&trusting(&[]), "good.test"));
    }
}

#[test]
fn a_kept_session_vouches_for_no_other_server() {
    for v in ["1_2", "1_3"] {
        let cfg = trusting(&[]);
        let good = Server::new("good", &format!("-rev -tls{v}"));
        let mut c = good.connect(&cfg, "good.test").unwrap();
        c.write_all(b"ab\n").unwrap();
        assert_eq!(line(&mut c), "ba\n");
        drop(c);
        for cert in ["expired", "foreign", "client"] {
            let bad = Server::new(cert, &format!("-rev -tls{v}"));
            assert!(bad.connect(&cfg, "good.test").is_err(), "{cert}, {v}");
        }
    }
}

#[test]
fn takes_new_keys_and_refuses_a_second_handshake() {
    let cfg = trusting(&[]);
    let mut s = Server::new("good", "-tls1_3");
    let mut c = s.connect(&cfg, "good.test").unwrap();
    for command in ["k", "K"] {
        s.say(&format!("{command}\n"));
        s.say("after\n");
        assert_eq!(line(&mut c).trim_end(), "after");
        c.write_all(b"back\n").unwrap();
        while line(&mut s.out).trim_end() != "back" {}
    }

    let mut s = Server::new("good", "-tls1_2");
    let mut c = s.connect(&cfg, "good.test").unwrap();
    s.say("r\n");
    let mut b = [0; 9];
    c.sock().set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert!(c.read(&mut b).is_err());
}

#[test]
fn has_no_certificate_of_its_own() {
    for v in ["1_2", "1_3"] {
        let cfg = trusting(&[]);
        let s = Server::new("good", &format!("-rev -verify 1 -tls{v}"));
        let mut c = s.connect(&cfg, "good.test").unwrap();
        c.write_all(b"ab\n").unwrap();
        assert_eq!(line(&mut c), "ba\n");
    }
}

#[test]
fn a_cut_connection_is_an_error() {
    let cfg = trusting(&[]);
    let s = Server::new("good", "-rev");
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (at, to) = (l.local_addr().unwrap(), s.tcp());
    // Passes everything on, and hangs up on the client when it says so.
    let between = std::thread::spawn(move || {
        let (a, _) = l.accept().unwrap();
        let (mut from, mut into) = (a.try_clone().unwrap(), to.try_clone().unwrap());
        std::thread::spawn(move || io::copy(&mut from, &mut into));
        let (mut from, mut into) = (to, a.try_clone().unwrap());
        std::thread::spawn(move || io::copy(&mut from, &mut into));
        a
    });
    let mut c = Stream::connect(&cfg, "good.test", TcpStream::connect(at).unwrap()).unwrap();
    c.write_all(b"ab\n").unwrap();
    assert_eq!(line(&mut c), "ba\n");
    between.join().unwrap().shutdown(Shutdown::Write).unwrap();
    assert_eq!(c.read(&mut [0; 9]).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn something_else_than_tls_is_an_error() {
    for answer in ["HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n", ""] {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.read(&mut [0; 4096]);
            let _ = s.write_all(answer.as_bytes());
        });
        let e = Stream::connect(&client_config(false, &[]).unwrap(), "good.test", TcpStream::connect(at).unwrap()).map(drop).unwrap_err();
        println!("{e}");
    }
}
