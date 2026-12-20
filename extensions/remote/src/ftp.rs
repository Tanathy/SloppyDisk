//! FTP and FTPS (explicit AUTH TLS or implicit), passive or active mode. Listings
//! use MLSD when the server has it (exact sizes and UTC dates), else LIST.

use crate::pool::{Item, Session};
use crate::store::{Conn, Proto};
use crate::util::other;
use sc_api::RemoteWriter;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;
use suppaftp::list::ListParser;
use suppaftp::types::FileType;
use suppaftp::{FtpError, FtpStream, Mode, RustlsConnector, RustlsFtpStream, TlsStream, TransferStream};

enum Ctl {
    Plain(FtpStream),
    Tls(RustlsFtpStream),
}

/// The same call on either stream type.
macro_rules! on {
    ($s:expr, $c:ident => $e:expr) => {
        match &mut $s.c {
            Ctl::Plain($c) => $e,
            Ctl::Tls($c) => $e,
        }
    };
}

pub struct Ftp {
    c: Ctl,
    mlsd: bool,
}

fn fe(e: FtpError) -> io::Error {
    match e {
        FtpError::ConnectionError(e) => e,
        FtpError::UnexpectedResponse(r) => {
            let code = r.status.code();
            let msg = String::from_utf8_lossy(&r.body).trim().to_string();
            // 550: no such file / no access; 530: not logged in.
            if matches!(code, 530 | 532) {
                return crate::util::auth_err(msg);
            }
            let kind = match code {
                550 | 450 => io::ErrorKind::NotFound,
                553 => io::ErrorKind::InvalidInput,
                _ => io::ErrorKind::Other,
            };
            io::Error::new(kind, msg)
        }
        e => other(e),
    }
}

fn tcp(c: &Conn) -> io::Result<TcpStream> {
    let mut last = other("no address");
    for a in (c.host.trim(), c.port()).to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, c.timeout()) {
            Ok(s) => {
                s.set_read_timeout(Some(c.timeout()))?;
                s.set_write_timeout(Some(c.timeout()))?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

impl Ftp {
    pub fn connect(c: &Conn) -> io::Result<Self> {
        let host = c.host.trim();
        let ctl = match c.proto {
            Proto::Ftp => setup(FtpStream::connect_with_stream(tcp(c)?).map_err(fe)?, c, Ctl::Plain)?,
            Proto::Ftps => {
                let s = RustlsFtpStream::connect_with_stream(tcp(c)?).map_err(fe)?;
                setup(s.into_secure(RustlsConnector::from(crate::util::tls_config()?), host).map_err(fe)?, c, Ctl::Tls)?
            }
            _ => setup(RustlsFtpStream::connect_secure_implicit_with_stream(tcp(c)?, RustlsConnector::from(crate::util::tls_config()?), host).map_err(fe)?, c, Ctl::Tls)?,
        };
        let mut f = ctl;
        // Some servers refuse EPSV: try once, fall back to PASV.
        if c.passive && f.list_raw("/").is_err() {
            on!(f, s => s.set_mode(Mode::Passive));
        }
        Ok(f)
    }
    fn list_raw(&mut self, dir: &str) -> io::Result<Vec<String>> {
        let mlsd = self.mlsd;
        on!(self, s => if mlsd { s.mlsd(Some(dir)) } else { s.list(Some(dir)) }).map_err(fe)
    }
}

/// Mode, login, binary type, UTF-8 and MLSD detection on a fresh control connection.
fn setup<T: TlsStream>(mut s: suppaftp::ImplFtpStream<T>, c: &Conn, wrap: fn(suppaftp::ImplFtpStream<T>) -> Ctl) -> io::Result<Ftp> {
    if c.passive {
        s.set_mode(Mode::ExtendedPassive);
        // PASV data goes to the control connection's address, never to one the server
        // names: a hostile server could aim it at the local network.
        s.set_passive_nat_workaround(true);
    } else {
        s = s.active_mode(Duration::from_secs(30));
    }
    let user = if c.user.is_empty() { "anonymous" } else { c.user.as_str() };
    s.login(user, c.password.as_str()).map_err(fe)?;
    // Implicit TLS: suppaftp encrypts the data channel but does not ask the server to (RFC 4217).
    if c.proto == Proto::FtpsImplicit {
        s.custom_command("PBSZ 0", &[suppaftp::Status::CommandOk]).map_err(fe)?;
        s.custom_command("PROT P", &[suppaftp::Status::CommandOk]).map_err(fe)?;
    }
    s.transfer_type(FileType::Binary).map_err(fe)?;
    let feat = s.feat().ok();
    if feat.as_ref().is_some_and(|f| f.contains_key("UTF8")) {
        let _ = s.opts("UTF8", Some("ON"));
    }
    let mlsd = feat.is_some_and(|f| f.contains_key("MLSD") || f.contains_key("MLST"));
    Ok(Ftp { c: wrap(s), mlsd })
}
struct Up<T: TlsStream>(Option<TransferStream<T>>);

impl<T: TlsStream> Write for Up<T> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.as_mut().ok_or_else(|| other("closed"))?.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.as_mut().map_or(Ok(()), |s| s.flush())
    }
}

impl<T: TlsStream + Send + 'static> RemoteWriter for Up<T>
where
    TransferStream<T>: Send,
{
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        match self.0.take() {
            Some(s) => s.finish().map_err(fe),
            None => Ok(()),
        }
    }
}

struct Down<T: TlsStream>(TransferStream<T>);

impl<T: TlsStream> Read for Down<T> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}

impl Session for Ftp {
    fn home(&mut self) -> io::Result<String> {
        let p = on!(self, s => s.pwd()).map_err(fe)?;
        Ok(if p.starts_with('/') { p } else { "/".into() })
    }
    fn list(&mut self, dir: &str) -> io::Result<Vec<Item>> {
        let mlsd = self.mlsd;
        let lines = self.list_raw(dir)?;
        let mut v = Vec::with_capacity(lines.len());
        for l in lines {
            let f = if mlsd { ListParser::parse_mlsd(&l).ok() } else { ListParser::parse_posix(&l).or_else(|_| ListParser::parse_dos(&l)).ok() };
            let Some(f) = f else { continue };
            let name = f.name().to_string();
            if name == "." || name == ".." || name.is_empty() {
                continue;
            }
            v.push(Item { name, is_dir: f.is_directory(), size: f.size() as u64, modified: Some(f.modified()) });
        }
        Ok(v)
    }

    fn open(&mut self, path: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        on!(self, s => {
            if offset > 0 {
                s.resume_transfer(offset as usize).map_err(fe)?;
            }
            Ok(Box::new(Down(s.retr_as_stream(path).map_err(fe)?)) as Box<dyn Read + Send>)
        })
    }

    fn create(&mut self, path: &str, offset: u64, _size: u64) -> io::Result<Box<dyn RemoteWriter>> {
        on!(self, s => {
            // Resume appends to the partial file (APPE needs no REST support).
            let t = if offset > 0 { s.append_with_stream(path) } else { s.put_with_stream(path) };
            Ok(Box::new(Up(Some(t.map_err(fe)?))) as Box<dyn RemoteWriter>)
        })
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        on!(self, s => s.mkdir(path)).map_err(fe)
    }

    fn remove(&mut self, path: &str, is_dir: bool) -> io::Result<()> {
        on!(self, s => if is_dir { s.rmdir(path) } else { s.rm(path) }).map_err(fe)
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        on!(self, s => s.rename(from, to)).map_err(fe)
    }

    fn alive(&mut self) -> bool {
        on!(self, s => s.noop()).is_ok()
    }
}
