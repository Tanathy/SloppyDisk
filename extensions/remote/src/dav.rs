//! WebDAV over http or https (Nextcloud, ownCloud, Apache mod_dav, IIS...). The host
//! field may carry a base path: "cloud.example.com/remote.php/dav/files/me".

use crate::pool::{Item, Session};
use crate::store::{Conn, Proto};
use crate::util::{elements, err, has, parse_http_date, pct, pct_decode, status_err, text, Pipe};
use sc_api::{RStat, RemoteWriter};
use sc_net::bytes::base64;
use sc_net::http::{Request, Response, Payload};
use std::io::{self, Read};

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

    fn req(&self, method: &str, path: &str) -> Request<'static> {
        let r = Request::new(method, self.url(path));
        match &self.auth {
            Some(a) => r.header("Authorization", a.as_str()),
            None => r,
        }
    }

    fn run(&self, r: Request) -> io::Result<Response> {
        crate::util::run_timed(r, self.timeout)
    }

    /// Sends a request without a meaningful answer body; non-2xx is an error.
    fn simple(&self, r: Request) -> io::Result<()> {
        let mut resp = self.run(r)?;
        if resp.is_ok() {
            return Ok(());
        }
        Err(status_err(resp.status(), &resp.text().unwrap_or_default()))
    }

    fn propfind(&self, path: &str, depth: &str) -> io::Result<Option<String>> {
        let mut resp = self.run(self.req("PROPFIND", path).header("Depth", depth).header("Content-Type", "application/xml; charset=utf-8").body(Payload::Bytes(PROPFIND.as_bytes())))?;
        let code = resp.status();
        let body = resp.text()?;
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
        let mut resp = self.run(b)?;
        if !resp.is_ok() {
            return Err(status_err(resp.status(), &resp.text().unwrap_or_default()));
        }
        Ok(Box::new(resp.body))
    }

    fn create(&mut self, path: &str, _offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>> {
        let b = self.req("PUT", path);
        let this = Dav { origin: self.origin.clone(), base: self.base.clone(), auth: self.auth.clone(), timeout: self.timeout };
        Ok(Box::new(Pipe::start(move |r| this.simple(b.body(Payload::Reader(r, size))))))
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        self.simple(self.req("MKCOL", path))
    }

    fn remove(&mut self, path: &str, is_dir: bool) -> io::Result<()> {
        let p = if is_dir && !path.ends_with('/') { format!("{path}/") } else { path.to_string() };
        self.simple(self.req("DELETE", &p))
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        self.simple(self.req("MOVE", from).header("Destination", self.url(to)).header("Overwrite", "T"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn dav(at: &str) -> Dav {
        let mut c = Conn::new("t".into());
        (c.proto, c.host, c.user, c.password) = (Proto::WebDav, format!("127.0.0.1:{}/base dir", at.rsplit(':').next().unwrap()), "u".into(), "p".into());
        let mut d = Dav::new(&c);
        d.origin = at.into();
        d
    }

    #[test]
    fn folders_and_files() {
        let list = "HTTP/1.1 207 Multi-Status\r\nContent-Length: 370\r\n\r\n<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/base%20dir/a/</d:href><d:resourcetype><d:collection/></d:resourcetype></d:response><d:response><d:href>/base%20dir/a/%C3%A9%26.txt</d:href><d:getcontentlength>12</d:getcontentlength><d:getlastmodified>Tue, 15 Nov 1994 08:12:31 GMT</d:getlastmodified></d:response>                                                                       </d:multistatus>";
        let list: &'static str = list.replace("370", &list.split_once("\r\n\r\n").unwrap().1.len().to_string()).leak();
        let (at, t) = sc_net::testing::server(vec![vec![
            list,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\n\r\nxyz",
            "HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n",
        ]]);
        let mut d = dav(&at);
        let v = d.list("/a").unwrap();
        assert_eq!((v.len(), v[0].name.as_str(), v[0].is_dir, v[0].size), (1, "é&.txt", false, 12));
        assert!(d.stat("/none").unwrap().is_none());
        let mut text = String::new();
        d.open("/a/é&.txt", 5).unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "xyz");
        let mut w = d.create("/new", 0, 4).unwrap();
        w.write_all(b"data").unwrap();
        w.finish().unwrap();
        d.rename("/new", "/a/b c").unwrap();
        assert_eq!(d.remove("/a", true).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        let s: Vec<String> = t.join().unwrap().into_iter().map(|s| s.1).collect();
        assert!(s[0].starts_with("PROPFIND /base%20dir/a/ HTTP/1.1\n") && s[0].contains("\nDepth: 1\n") && s[0].contains("\nAuthorization: Basic dTpw\n") && s[0].ends_with(PROPFIND));
        assert!(s[2].starts_with("GET /base%20dir/a/%C3%A9%26.txt ") && s[2].contains("\nRange: bytes=5-\n"));
        assert!(s[3].starts_with("PUT /base%20dir/new ") && s[3].contains("\nContent-Length: 4\n") && s[3].ends_with("\n\ndata"));
        assert!(s[4].starts_with("MOVE /base%20dir/new ") && s[4].contains(&format!("\nDestination: {at}/base%20dir/a/b%20c\n")));
        assert!(s[5].starts_with("DELETE /base%20dir/a/ "));
    }
}
