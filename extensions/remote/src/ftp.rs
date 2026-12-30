//! FTP and FTPS (explicit AUTH TLS or implicit), passive or active mode (RFC 959,
//! 2228, 2428, 3659, 4217). Listings use MLSD when the server has it (exact sizes
//! and UTC dates), else LIST.

use crate::pool::{Item, Session};
use crate::store::{Conn, Proto};
use crate::util::{at, err, other};
use sc_api::RemoteWriter;
use sc_net::http::{dial_tcp, read_line, Stream};
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A whole reply of the server.
const REPLY_MAX: u64 = 1 << 20;
/// A listing.
const LIST_MAX: u64 = 256 << 20;

struct Reply {
    code: u16,
    text: String,
}

impl Reply {
    fn error(self) -> io::Error {
        let msg = if self.text.is_empty() { format!("FTP {}", self.code) } else { self.text };
        // 530: not logged in; 550: no such file or no access.
        let kind = match self.code {
            530 | 532 => return crate::util::auth_err(msg),
            550 | 450 => io::ErrorKind::NotFound,
            553 => io::ErrorKind::InvalidInput,
            _ => io::ErrorKind::Other,
        };
        err(kind, msg)
    }
}

/// The control connection.
struct Ctl {
    /// None while it turns to TLS, and for good when that failed.
    s: Option<BufReader<Stream>>,
    /// A transfer was started whose closing reply has not been read.
    pending: bool,
}

impl Ctl {
    fn reply(&mut self) -> io::Result<Reply> {
        let s = self.s.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        let mut room = REPLY_MAX;
        let first = read_line(s, &mut room)?;
        let code = first.get(..3).filter(|c| c.bytes().all(|b| b.is_ascii_digit())).and_then(|c| c.parse().ok()).ok_or_else(|| other(format!("not an FTP reply: {first}")))?;
        let mut text = first.get(4..).unwrap_or("").to_string();
        if first.as_bytes().get(3) == Some(&b'-') {
            let end = format!("{code:03} ");
            loop {
                let l = read_line(s, &mut room)?;
                let last = l.starts_with(&end) || l == end.trim_end();
                text.push('\n');
                text.push_str(if last { l.get(4..).unwrap_or("") } else { &l });
                if last {
                    break;
                }
            }
        }
        Ok(Reply { code, text: text.trim().to_string() })
    }

    fn cmd(&mut self, line: &str) -> io::Result<Reply> {
        if line.contains(['\r', '\n', '\0']) {
            return Err(err(io::ErrorKind::InvalidInput, "control character in a command"));
        }
        if self.pending {
            // Of a transfer that was given up.
            self.reply()?;
            self.pending = false;
        }
        self.s.as_mut().ok_or(io::ErrorKind::NotConnected)?.get_mut().write_all(format!("{line}\r\n").as_bytes())?;
        self.reply()
    }

    /// A command that has to succeed: the first digit of its reply is `want`.
    fn ok(&mut self, line: &str, want: u16) -> io::Result<Reply> {
        let r = self.cmd(line)?;
        if r.code / 100 == want { Ok(r) } else { Err(r.error()) }
    }

    /// The closing reply of a transfer: only this tells that it is complete.
    fn end(&mut self) -> io::Result<()> {
        if !std::mem::take(&mut self.pending) {
            return Ok(());
        }
        let r = self.reply()?;
        if r.code / 100 == 2 { Ok(()) } else { Err(r.error()) }
    }
}

type Shared = Arc<Mutex<Ctl>>;

fn lock(c: &Shared) -> MutexGuard<'_, Ctl> {
    c.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Ftp {
    c: Shared,
    host: String,
    /// Where the control connection leads. PASV data goes there too, never to an address
    /// the server names: a hostile server could aim it at the local network.
    peer: IpAddr,
    local: IpAddr,
    /// One config for all the connections: servers want the control connection's TLS
    /// session resumed on the data connections.
    tls: Option<Arc<rustls::ClientConfig>>,
    timeout: Duration,
    passive: bool,
    epsv: bool,
    mlsd: bool,
}

enum Data {
    Open(TcpStream),
    /// Active mode: the server connects to us.
    Wait(TcpListener),
}

impl Ftp {
    pub fn connect(c: &Conn) -> io::Result<Self> {
        let host = c.host.trim().to_string();
        let timeout = c.timeout();
        let tcp = dial_tcp(&host, c.port(), Instant::now() + timeout)?;
        tcp.set_nodelay(true)?;
        let (peer, local) = (tcp.peer_addr()?.ip(), tcp.local_addr()?.ip());
        let mut s = Stream::new(tcp);
        s.set_limit(Some(timeout));
        let tls = if c.proto == Proto::Ftp { None } else { Some(sc_net::tls::client_config(true, &[])?) };
        if let (Proto::FtpsImplicit, Some(t)) = (c.proto, &tls) {
            s = s.start_tls(t.clone(), &host)?;
        }
        let mut ctl = Ctl { s: Some(BufReader::new(s)), pending: false };
        // 120: ready in a while.
        let mut hello = ctl.reply()?;
        while hello.code / 100 == 1 {
            hello = ctl.reply()?;
        }
        if hello.code / 100 != 2 {
            return Err(hello.error());
        }
        if let (Proto::Ftps, Some(t)) = (c.proto, &tls) {
            ctl.ok("AUTH TLS", 2)?;
            let s = ctl.s.take().ok_or(io::ErrorKind::NotConnected)?;
            if !s.buffer().is_empty() {
                // Slipped in before the encryption: would be taken for the server's own.
                return Err(other("unencrypted data after AUTH TLS"));
            }
            ctl.s = Some(BufReader::new(s.into_inner().start_tls(t.clone(), &host)?));
        }
        if tls.is_some() {
            ctl.ok("PBSZ 0", 2)?;
            ctl.ok("PROT P", 2)?;
        }
        let user = if c.user.is_empty() { "anonymous" } else { c.user.as_str() };
        let r = ctl.cmd(&format!("USER {user}"))?;
        match r.code / 100 {
            2 => {}
            3 => drop(ctl.ok(&format!("PASS {}", c.password), 2)?),
            _ => return Err(r.error()),
        }
        ctl.ok("TYPE I", 2)?;
        let feat = ctl.cmd("FEAT")?;
        let has = |name: &str| feat.code / 100 == 2 && feat.text.lines().any(|l| l.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case(name)));
        if has("UTF8") {
            ctl.cmd("OPTS UTF8 ON")?;
        }
        let mlsd = has("MLSD") || has("MLST");
        Ok(Ftp { c: Arc::new(Mutex::new(ctl)), host, peer, local, tls, timeout, passive: c.passive, epsv: true, mlsd })
    }

    fn passive(&mut self, c: &mut Ctl) -> io::Result<TcpStream> {
        let to = |port| TcpStream::connect_timeout(&SocketAddr::new(self.peer, port), self.timeout);
        if self.epsv {
            let r = c.cmd("EPSV")?;
            if let Some(s) = epsv_port(&r).and_then(|p| to(p).ok()) {
                return Ok(s);
            }
            // Refused, or a firewall that only follows PASV.
            self.epsv = false;
        }
        let r = c.ok("PASV", 2)?;
        to(pasv_port(&r.text).ok_or_else(|| other(format!("PASV: {}", r.text)))?)
    }

    fn active(&self, c: &mut Ctl) -> io::Result<TcpListener> {
        let l = TcpListener::bind((self.local, 0))?;
        let port = l.local_addr()?.port();
        let r = match self.local {
            IpAddr::V4(a) => {
                let [a, b, c4, d] = a.octets();
                c.cmd(&format!("PORT {a},{b},{c4},{d},{},{}", port >> 8, port & 255))?
            }
            IpAddr::V6(a) => c.cmd(&format!("EPRT |2|{a}|{port}|"))?,
        };
        if r.code / 100 == 2 { Ok(l) } else { Err(r.error()) }
    }

    /// Waits for the server's data connection; anybody else's is dropped.
    fn accept(&self, l: &TcpListener) -> io::Result<TcpStream> {
        l.set_nonblocking(true)?;
        let t = Instant::now();
        loop {
            match l.accept() {
                Ok((s, from)) if from.ip() == self.peer => {
                    s.set_nonblocking(false)?;
                    return Ok(s);
                }
                Ok(_) => {}
                Err(e) if e.kind() != io::ErrorKind::WouldBlock => return Err(e),
                Err(_) if t.elapsed() > self.timeout => return Err(io::ErrorKind::TimedOut.into()),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// Starts a transfer: the data connection, open and encrypted.
    fn transfer(&mut self, line: &str, offset: u64) -> io::Result<Stream> {
        let shared = self.c.clone();
        let mut c = lock(&shared);
        let data = if self.passive { Data::Open(self.passive(&mut c)?) } else { Data::Wait(self.active(&mut c)?) };
        if offset > 0 {
            c.ok(&format!("REST {offset}"), 3)?;
        }
        let r = c.cmd(line)?;
        // A 2xx at once: it was so short that it is over.
        c.pending = r.code / 100 == 1;
        if !c.pending && r.code / 100 != 2 {
            return Err(r.error());
        }
        let tcp = match data {
            Data::Open(s) => s,
            Data::Wait(l) => self.accept(&l)?,
        };
        let mut s = Stream::new(tcp);
        s.set_limit(Some(self.timeout));
        match &self.tls {
            Some(t) => s.start_tls(t.clone(), &self.host),
            None => Ok(s),
        }
    }

    fn lines(&mut self, line: &str) -> io::Result<Vec<String>> {
        let mut b = Vec::new();
        let data = self.transfer(line, 0)?;
        Down { data: Some(data), c: self.c.clone() }.take(LIST_MAX).read_to_end(&mut b)?;
        Ok(String::from_utf8_lossy(&b).lines().map(str::to_string).collect())
    }
}

/// "Entering Extended Passive Mode (|||6446|)"
fn epsv_port(r: &Reply) -> Option<u16> {
    if r.code != 229 {
        return None;
    }
    let inner = r.text.split_once('(')?.1.split_once(')')?.0;
    let mark = inner.chars().next()?;
    inner.split(mark).nth(3)?.parse().ok().filter(|p| *p > 0)
}

/// "Entering Passive Mode (192,168,1,2,25,46)", also without the brackets.
fn pasv_port(text: &str) -> Option<u16> {
    text.split(|c: char| !c.is_ascii_digit() && c != ',').find_map(|w| {
        let n: Vec<u8> = w.trim_matches(',').split(',').map(|x| x.parse().ok()).collect::<Option<_>>()?;
        (n.len() == 6).then(|| u16::from_be_bytes([n[4], n[5]]))
    })
}

struct Down {
    data: Option<Stream>,
    c: Shared,
}

impl Read for Down {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let Some(s) = &mut self.data else { return Ok(0) };
        match s.read(b) {
            Ok(n) if n > 0 => Ok(n),
            // Many servers leave TLS without a goodbye; the closing reply tells whether all came.
            Err(e) if e.kind() != io::ErrorKind::UnexpectedEof => Err(e),
            _ => {
                // A strict server waits for our goodbye before it reports success.
                let _ = self.data.take().map(Stream::finish);
                lock(&self.c).end().map(|_| 0)
            }
        }
    }
}

struct Up {
    data: Option<Stream>,
    c: Shared,
}

impl Write for Up {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let r = self.data.as_mut().ok_or_else(|| other("closed"))?.write(b);
        if r.as_ref().is_err_and(|e| matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe)) {
            // The server broke it off and says why (no space, no permission).
            self.data = None;
            lock(&self.c).end()?;
        }
        r
    }
    fn flush(&mut self) -> io::Result<()> {
        self.data.as_mut().map_or(Ok(()), |s| s.flush())
    }
}

impl RemoteWriter for Up {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        let sent = self.data.take().map_or(Ok(()), Stream::finish);
        lock(&self.c).end().and(sent)
    }
}

// ---- listings ----

/// "type=file;size=12;modify=20200105123400; name" (RFC 3659).
fn mlsd(line: &str) -> Option<Item> {
    let (facts, name) = line.split_once(' ')?;
    let mut i = Item { name: name.to_string(), is_dir: false, size: 0, modified: None };
    for f in facts.split(';') {
        let (k, v) = f.split_once('=').unwrap_or((f, ""));
        match k.to_ascii_lowercase().as_str() {
            "type" => match v.to_ascii_lowercase().as_str() {
                "cdir" | "pdir" => return None,
                t => i.is_dir = t == "dir",
            },
            "size" => i.size = v.parse().unwrap_or(0),
            "modify" => {
                let n = |r: std::ops::Range<usize>| v.get(r)?.parse::<i64>().ok();
                i.modified = (|| at(n(0..4)?, n(4..6)? as u32, n(6..8)? as u32, n(8..10)?, n(10..12)?, n(12..14)?))();
            }
            _ => {}
        }
    }
    Some(i)
}

/// The words of a line with the position after each.
fn words(line: &str) -> Vec<(&str, usize)> {
    let start = |w: &str| w.as_ptr() as usize - line.as_ptr() as usize;
    line.split_ascii_whitespace().map(|w| (w, start(w) + w.len())).collect()
}

fn hour_minute(s: &str) -> Option<(i64, i64)> {
    let (h, m) = s.split_once(':')?;
    Some((h.parse().ok().filter(|h| (0..24).contains(h))?, m.get(..2)?.parse().ok().filter(|m| (0..60).contains(m))?))
}

/// A line of `ls -l`: "drwxr-xr-x 2 me grp 4096 Jan 5 12:34 name". The owner and group
/// columns vary, so the date is looked for, with the size before it.
fn posix(line: &str, now: SystemTime) -> Option<Item> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let kind = line.chars().next().filter(|c| "-dlbcps".contains(*c))?;
    let w = words(line);
    if w[0].0.len() < 10 {
        return None;
    }
    let month = |s: &str| MONTHS.iter().position(|m| m.eq_ignore_ascii_case(s)).map(|m| m as u32 + 1);
    let day = |s: &str| s.parse::<u32>().ok().filter(|d| (1..=31).contains(d));
    for k in 2..w.len().saturating_sub(2) {
        let Ok(size) = w[k].0.parse::<u64>() else { continue };
        let (a, b) = (w[k + 1].0, w[k + 2].0);
        let (modified, end) = if let Some((m, d)) = month(a).zip(day(b)).or_else(|| day(a).zip(month(b)).map(|(d, m)| (m, d))) {
            let Some(&(y, end)) = w.get(k + 3) else { continue };
            let t = if let Some((h, mi)) = hour_minute(y) {
                // Without a year: the last such day.
                let days = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86400) as i64;
                let year = crate::util::civil_from_days(days).0;
                let t = at(year, m, d, h, mi, 0);
                if t.is_some_and(|t| t > now + Duration::from_secs(86400)) { at(year - 1, m, d, h, mi, 0) } else { t }
            } else if let Some(y) = y.parse().ok().filter(|y| (1900..10000).contains(y)) {
                at(y, m, d, 0, 0, 0)
            } else {
                continue;
            };
            (t, end)
        } else if let (Some(d), Some((h, mi))) = (a.split('-').map(|n| n.parse::<i64>().ok()).collect::<Option<Vec<_>>>().filter(|d| d.len() == 3), hour_minute(b)) {
            // "2020-01-05 12:34"
            (at(d[0], d[1] as u32, d[2] as u32, h, mi, 0), w[k + 2].1)
        } else {
            continue;
        };
        // One space, the rest belongs to the name.
        let name = line.get(end + 1..)?;
        let name = if kind == 'l' { name.split(" -> ").next()? } else { name };
        return Some(Item { name: name.to_string(), is_dir: kind == 'd', size, modified });
    }
    None
}

/// "01-05-20  12:34PM  <DIR>  name" (IIS), the year also with four digits or first.
fn dos(line: &str) -> Option<Item> {
    let w = words(line);
    let n: Vec<i64> = w.first()?.0.split(['-', '/']).map(|n| n.parse().ok()).collect::<Option<_>>()?;
    let [a, b, c] = n[..] else { return None };
    let (y, m, d) = if a > 31 { (a, b, c) } else { (if c < 70 { c + 2000 } else if c < 100 { c + 1900 } else { c }, a, b) };
    let t = w.get(1)?.0.to_ascii_uppercase();
    let (clock, noon) = match (t.strip_suffix("AM"), t.strip_suffix("PM")) {
        (Some(c), _) => (c, Some(0)),
        (_, Some(c)) => (c, Some(12)),
        _ => (t.as_str(), None),
    };
    let (h, mi) = hour_minute(clock)?;
    let h = noon.map_or(h, |n| h % 12 + n);
    let (size, end) = *w.get(2)?;
    let is_dir = size.eq_ignore_ascii_case("<dir>");
    let size = if is_dir { 0 } else { size.replace(',', "").parse().ok()? };
    Some(Item { name: line[end..].trim_start().to_string(), is_dir, size, modified: at(y, m as u32, d as u32, h, mi, 0) })
}

impl Session for Ftp {
    fn home(&mut self) -> io::Result<String> {
        let r = lock(&self.c).ok("PWD", 2)?;
        // Quotes in the path are doubled.
        let p = r.text.split_once('"').and_then(|p| p.1.rsplit_once('"')).map_or(String::new(), |p| p.0.replace("\"\"", "\""));
        Ok(if p.starts_with('/') { p } else { "/".into() })
    }

    fn list(&mut self, dir: &str) -> io::Result<Vec<Item>> {
        let lines = self.lines(&format!("{} {dir}", if self.mlsd { "MLSD" } else { "LIST" }))?;
        let now = SystemTime::now();
        let read = |l: &String| if self.mlsd { mlsd(l) } else { posix(l, now).or_else(|| dos(l)) };
        Ok(lines.iter().filter_map(read).filter(|i| !matches!(i.name.as_str(), "" | "." | "..")).collect())
    }

    fn open(&mut self, path: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        let data = self.transfer(&format!("RETR {path}"), offset)?;
        Ok(Box::new(Down { data: Some(data), c: self.c.clone() }))
    }

    fn create(&mut self, path: &str, offset: u64, _size: u64) -> io::Result<Box<dyn RemoteWriter>> {
        // Resume appends to the partial file (APPE needs no REST support).
        let data = self.transfer(&format!("{} {path}", if offset > 0 { "APPE" } else { "STOR" }), 0)?;
        Ok(Box::new(Up { data: Some(data), c: self.c.clone() }))
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        lock(&self.c).ok(&format!("MKD {path}"), 2).map(drop)
    }

    fn remove(&mut self, path: &str, is_dir: bool) -> io::Result<()> {
        lock(&self.c).ok(&format!("{} {path}", if is_dir { "RMD" } else { "DELE" }), 2).map(drop)
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        let mut c = lock(&self.c);
        c.ok(&format!("RNFR {from}"), 3)?;
        c.ok(&format!("RNTO {to}"), 2).map(drop)
    }

    fn alive(&mut self) -> bool {
        lock(&self.c).ok("NOOP", 2).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(i: Option<Item>) -> String {
        i.map_or("-".into(), |i| format!("{}|{}|{}|{}", i.name, i.is_dir, i.size, i.modified.map_or(-1, |t| t.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64)))
    }

    #[test]
    fn listing_lines() {
        // 2024-03-10 00:00 UTC.
        let now = UNIX_EPOCH + Duration::from_secs(1710028800);
        for (l, want) in [
            ("-rw-r--r--   1 me   grp   1234 Jan  5  2020  a  b.txt", " a  b.txt|false|1234|1578182400"),
            ("drwxr-xr-x+  2 me   grp   4096 Mar  9 12:34 dir", "dir|true|4096|1709987640"),
            ("-rw-r--r--   1 me   the grp   7 Dec 31 23:59 x", "x|false|7|1704067140"),
            ("-rw-r--r--   1 me   7 31 Dec 23:59 x", "x|false|7|1704067140"),
            ("lrwxrwxrwx   1 me   grp   4 Jan  5  2020 ln -> /x/y", "ln|false|4|1578182400"),
            ("-rw-r--r-- 1 1000 1000 12 2020-01-05 00:00 é.txt", "é.txt|false|12|1578182400"),
            ("total 12", "-"), ("", "-"), ("-rw-r--r-- 1 me grp 12 Jan 5", "-"), ("drwxr-xr-x", "-"),
        ] {
            assert_eq!(show(posix(l, now)), want, "{l}");
        }
        for (l, want) in [
            ("01-05-20  12:00AM       <DIR>          my dir", "my dir|true|0|1578182400"),
            ("01-05-2020  01:30PM            1,234 a b.txt", "a b.txt|false|1234|1578231000"),
            ("2020-01-05  00:00  5 x", "x|false|5|1578182400"), ("x", "-"), ("", "-"),
        ] {
            assert_eq!(show(dos(l)), want, "{l}");
        }
        for (l, want) in [
            ("type=file;size=12;modify=20200105000000.123; a; b=c", "a; b=c|false|12|1578182400"),
            ("Type=dir;Modify=20200105000000;UNIX.mode=0755; d", "d|true|0|1578182400"),
            ("type=cdir; .", "-"), ("size=3; n", "n|false|3|-1"), ("junk", "-"),
        ] {
            assert_eq!(show(mlsd(l)), want, "{l}");
        }
    }

    #[test]
    fn ports_in_replies() {
        let e = |text: &str| epsv_port(&Reply { code: 229, text: text.into() });
        assert_eq!((e("Entering Extended Passive Mode (|||6446|)"), e("x (!!!21!)"), e("(|||0|)"), e("no")), (Some(6446), Some(21), None, None));
        assert_eq!((pasv_port("Entering Passive Mode (192,168,1,2,25,46)."), pasv_port("= 1,2,3,4,0,21"), pasv_port("(1,2,3,4,5)"), pasv_port("1,2,3,4,999,1")), (Some(6446), Some(21), None, None));
    }

    /// A server that knows neither EPSV nor MLSD, and cuts a download short.
    #[test]
    fn an_old_server() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let mut c = BufReader::new(l.accept().unwrap().0);
            let (mut seen, mut data) = (Vec::new(), None::<TcpListener>);
            c.get_mut().write_all(b"220-Welcome\r\n220 is not yet the end of it\r\n").unwrap();
            while let Ok(l) = read_line(&mut c, &mut 1000) {
                let mut send = |s: &str| data.take().unwrap().accept().unwrap().0.write_all(s.as_bytes()).unwrap();
                let reply = match l.split(' ').next().unwrap() {
                    "USER" => "331 pw?".into(),
                    "PASS" => "230-Hi\r\n 230 no\r\n230 in".into(),
                    "PASV" => {
                        let d = TcpListener::bind("127.0.0.1:0").unwrap();
                        let p = d.local_addr().unwrap().port();
                        data = Some(d);
                        format!("227 ok (10,0,0,1,{},{})", p >> 8, p & 255)
                    }
                    "LIST" => {
                        send("total 1\r\n-rw-r--r-- 1 a b 3 Jan 5 2020 x y\r\n");
                        "150 here\r\n226 done".into()
                    }
                    "RETR" => {
                        send("par");
                        "150 here\r\n426 broke".into()
                    }
                    "TYPE" | "NOOP" => "200 ok".into(),
                    "PWD" => "257 \"/a \"\"b\"\"\" is it".into(),
                    "DELE" => "550 no such file".into(),
                    _ => "500 what?".to_string(),
                };
                seen.push(l);
                c.get_mut().write_all(format!("{reply}\r\n").as_bytes()).unwrap();
            }
            seen
        });
        let mut c = Conn::new("t".into());
        (c.proto, c.host, c.port, c.user, c.password) = (Proto::Ftp, "127.0.0.1".into(), port, "u".into(), "p w".into());
        let mut f = Ftp::connect(&c).unwrap();
        assert_eq!(f.home().unwrap(), "/a \"b\"");
        assert_eq!(f.list("/d").unwrap().into_iter().map(|i| i.name).collect::<Vec<_>>(), ["x y"]);
        let mut got = String::new();
        assert_eq!(f.open("/x", 0).unwrap().read_to_string(&mut got).unwrap_err().to_string(), "broke");
        // Given up in the middle: the next command is not confused by its closing reply.
        drop(f.open("/x", 0).unwrap());
        assert_eq!(f.remove("/x", false).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(f.alive());
        assert!(f.remove("/x\r\nDELE y", false).is_err());
        drop(f);
        let seen = t.join().unwrap();
        assert_eq!(seen.iter().filter(|s| *s == "EPSV").count(), 1);
        assert!(seen.contains(&"PASS p w".to_string()) && seen.contains(&"LIST /d".to_string()) && !seen.iter().any(|s| s.contains(" y")));
    }
}
