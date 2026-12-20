//! WebDAV over http or https (Nextcloud, ownCloud, Apache mod_dav, IIS...). The host
//! field may carry a base path: "cloud.example.com/remote.php/dav/files/me".

use crate::pool::{Item, Session};
use crate::store::{Conn, Proto};
use crate::util::{base64, elements, err, has, http_err, parse_http_date, pct, pct_decode, status_err, text, Pipe};
use sc_api::{RStat, RemoteWriter};
use std::io::{self, Read};
use ureq::http::Request;
use ureq::SendBody;

pub struct Dav {
    /// "https://host:port"
    origin: String,
    /// Base path without a trailing '/' ("" or "/remote.php/dav/files/me").
    base: String,
    auth: Option<String>,
    timeout: std::time::Duration,
}

const PROPFIND: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>"#;

impl Dav {
    pub fn new(c: &Conn) -> Self {
        let scheme = if c.proto == Proto::WebDavs { "https" } else { "http" };
        let h = c.host.trim().trim_start_matches("https://").trim_start_matches("http://");
        let (host, base) = match h.find('/') {
            Some(i) => (&h[..i], h[i..].trim_end_matches('/').to_string()),
            None => (h, String::new()),
        };
        let auth = (!c.user.is_empty()).then(|| format!("Basic {}", base64(format!("{}:{}", c.user, c.password).as_bytes())));
        Dav { origin: format!("{scheme}://{host}:{}", c.port()), base, auth, timeout: c.timeout() }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}{}", self.origin, pct(&self.base, true), pct(path, true))
    }

    fn req(&self, method: &str, path: &str) -> ureq::http::request::Builder {
        let mut b = Request::builder().method(method).uri(self.url(path));
        if let Some(a) = &self.auth {
            b = b.header("Authorization", a);
        }
        b
    }

    fn run(&self, r: Result<Request<impl ureq::AsSendBody>, ureq::http::Error>) -> io::Result<ureq::http::Response<ureq::Body>> {
        crate::util::run_timed(r.map_err(crate::util::other)?, self.timeout)
    }

    /// Sends a request without a meaningful answer body; non-2xx is an error.
    fn simple(&self, r: Result<Request<impl ureq::AsSendBody>, ureq::http::Error>) -> io::Result<()> {
        let mut resp = self.run(r)?;
        let code = resp.status().as_u16();
        if (200..300).contains(&code) {
            return Ok(());
        }
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        Err(status_err(code, &body))
    }

    fn propfind(&self, path: &str, depth: &str) -> io::Result<Option<String>> {
        let mut resp = self.run(self.req("PROPFIND", path).header("Depth", depth).header("Content-Type", "application/xml; charset=utf-8").body(PROPFIND))?;
        let code = resp.status().as_u16();
        let body = resp.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().map_err(http_err)?;
        match code {
            207 | 200 => Ok(Some(body)),
            404 => Ok(None),
            _ => Err(status_err(code, &body)),
        }
    }

    /// The path of an href relative to the base ("/a/b"), decoded.
    fn rel(&self, href: &str) -> String {
        let mut h = pct_decode(href.trim());
        if let Some(i) = h.find("://") {
            h = h[i + 3..].find('/').map_or("/".into(), |j| h[i + 3 + j..].to_string());
        }
        let r = h.strip_prefix(&self.base).unwrap_or(&h);
        if r.starts_with('/') { r.to_string() } else { format!("/{r}") }
    }
}

fn item(resp: &str, name: String) -> Item {
    let is_dir = has(resp, "collection");
    let size = text(resp, "getcontentlength").and_then(|s| s.parse().ok()).unwrap_or(0);
    let modified = text(resp, "getlastmodified").and_then(|s| parse_http_date(&s));
    Item { name, is_dir, size, modified }
}

impl Session for Dav {
    fn list(&mut self, dir: &str) -> io::Result<Vec<Item>> {
        let d = if dir.ends_with('/') { dir.to_string() } else { format!("{dir}/") };
        let body = self.propfind(&d, "1")?.ok_or_else(|| err(io::ErrorKind::NotFound, dir))?;
        let mut v = Vec::new();
        for r in elements(&body, "response") {
            let Some(href) = text(r, "href") else { continue };
            let p = self.rel(&href);
            let p = p.trim_end_matches('/');
            if p == d.trim_end_matches('/') || p.is_empty() {
                continue;
            }
            let name = p.rsplit('/').next().unwrap_or(p).to_string();
            v.push(item(r, name));
        }
        Ok(v)
    }

    fn stat(&mut self, path: &str) -> io::Result<Option<RStat>> {
        let Some(body) = self.propfind(path, "0")? else { return Ok(None) };
        let r = elements(&body, "response");
        let Some(r) = r.first() else { return Ok(None) };
        let i = item(r, String::new());
        Ok(Some(RStat { is_dir: i.is_dir, size: i.size, modified: i.modified }))
    }

    fn open(&mut self, path: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        let mut b = self.req("GET", path);
        if offset > 0 {
            b = b.header("Range", format!("bytes={offset}-"));
        }
        let mut resp = self.run(b.body(()))?;
        let code = resp.status().as_u16();
        if !(200..300).contains(&code) {
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(status_err(code, &body));
        }
        Ok(Box::new(resp.into_body().into_reader()))
    }

    fn create(&mut self, path: &str, _offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>> {
        let b = self.req("PUT", path).header("Content-Length", size.to_string());
        let this = Dav { origin: self.origin.clone(), base: self.base.clone(), auth: self.auth.clone(), timeout: self.timeout };
        Ok(Box::new(Pipe::start(move |r| this.simple(b.body(SendBody::from_owned_reader(r))))))
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        self.simple(self.req("MKCOL", path).body(()))
    }

    fn remove(&mut self, path: &str, is_dir: bool) -> io::Result<()> {
        let p = if is_dir && !path.ends_with('/') { format!("{path}/") } else { path.to_string() };
        self.simple(self.req("DELETE", &p).body(()))
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        self.simple(self.req("MOVE", from).header("Destination", self.url(to)).header("Overwrite", "T").body(()))
    }
}
