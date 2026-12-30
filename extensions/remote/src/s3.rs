//! Amazon S3 and compatible stores (MinIO, Wasabi, Backblaze B2, Cloudflare R2...),
//! signed with AWS Signature V4. "/" lists the buckets, "/bucket/a/b" is a key; folders
//! are key prefixes ending in '/'. Large uploads go up in parts (multipart upload).

use crate::pool::{Item, Session};
use crate::store::Conn;
use crate::util::{amz_dates, elements, err, escape, hex, other, parse_http_date, parse_iso, pct, status_err, text, Pipe};
use hmac::{Hmac, Mac};
use sc_api::{RStat, RemoteWriter};
use sc_net::http::{Request, Response, Payload};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::time::SystemTime;

#[derive(Clone)]
pub struct S3 {
    scheme: &'static str,
    /// "s3.eu-central-1.amazonaws.com" or "minio.local:9000".
    endpoint: String,
    region: String,
    key: String,
    secret: String,
    path_style: bool,
    timeout: std::time::Duration,
}

const UNSIGNED: &str = "UNSIGNED-PAYLOAD";
/// Above this an upload goes in parts.
const SINGLE_MAX: u64 = 64 * 1024 * 1024;

fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(data.as_bytes());
    m.finalize().into_bytes().to_vec()
}

/// S3 bucket naming rules: 3-63 of a-z 0-9 . - (also keeps the URL host intact).
fn valid_bucket(b: &str) -> bool {
    (3..=63).contains(&b.len()) && b.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-') && !b.starts_with(['.', '-'])
}

/// "/bucket/a/b" → ("bucket", "a/b").
fn split_bk(path: &str) -> (&str, &str) {
    let p = path.trim_start_matches('/');
    p.split_once('/').unwrap_or((p, ""))
}

impl S3 {
    pub fn new(c: &Conn) -> Self {
        let h = c.host.trim();
        let scheme = if h.starts_with("http://") { "http" } else { "https" };
        let region = if c.region.trim().is_empty() { "us-east-1".to_string() } else { c.region.trim().to_string() };
        let mut endpoint = h.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_string();
        if endpoint.is_empty() {
            endpoint = format!("s3.{region}.amazonaws.com");
        }
        if c.port != 0 && !endpoint.contains(':') {
            endpoint = format!("{endpoint}:{}", c.port);
        }
        S3 { scheme, endpoint, region, key: c.user.clone(), secret: c.password.clone(), path_style: c.path_style, timeout: c.timeout() }
    }

    /// Signs and sends one request. `key` is the object key (no leading '/').
    fn send(&self, method: &str, (bucket, key): (&str, &str), query: &[(&str, String)], extra: &[(&str, String)], payload: &str, body: Payload) -> io::Result<Response> {
        // The bucket goes into the host name: "x@evil.com#" would send the signed request elsewhere.
        if !bucket.is_empty() && !valid_bucket(bucket) {
            return Err(err(io::ErrorKind::InvalidInput, format!("bucket name: {bucket}")));
        }
        let (host, uri) = if bucket.is_empty() {
            (self.endpoint.clone(), "/".to_string())
        } else if self.path_style {
            (self.endpoint.clone(), format!("/{}/{}", pct(bucket, false), pct(key, true)))
        } else {
            (format!("{bucket}.{}", self.endpoint), format!("/{}", pct(key, true)))
        };
        let mut q: Vec<(String, String)> = query.iter().map(|(k, v)| (pct(k, false), pct(v, false))).collect();
        q.sort();
        let qs = q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
        let (amz, date) = amz_dates(SystemTime::now());
        let mut hs: Vec<(String, String)> = vec![("host".into(), host.clone()), ("x-amz-content-sha256".into(), payload.into()), ("x-amz-date".into(), amz.clone())];
        for (k, v) in extra {
            if k.starts_with("x-amz-") {
                hs.push((k.to_string(), v.trim().to_string()));
            }
        }
        hs.sort();
        let canon_h: String = hs.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let signed = hs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
        let creq = format!("{method}\n{uri}\n{qs}\n{canon_h}\n{signed}\n{payload}");
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let sts = format!("AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}", sha256_hex(creq.as_bytes()));
        let k = hmac(format!("AWS4{}", self.secret).as_bytes(), &date);
        let k = hmac(&k, &self.region);
        let k = hmac(&k, "s3");
        let k = hmac(&k, "aws4_request");
        let sig = hex(&hmac(&k, &sts));
        let auth = format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={sig}", self.key);
        let url = if qs.is_empty() { format!("{}://{host}{uri}", self.scheme) } else { format!("{}://{host}{uri}?{qs}", self.scheme) };
        let mut b = Request::new(method, url).header("Host", host).header("Authorization", auth).header("x-amz-date", amz).header("x-amz-content-sha256", payload);
        for (k, v) in extra {
            b = b.header(k, v.as_str());
        }
        crate::util::run_timed(b.body(body), self.timeout)
    }

    /// A request whose answer is small: the answer and its body as text.
    fn small(&self, method: &str, bucket: &str, key: &str, query: &[(&str, String)], extra: &[(&str, String)], body: &[u8]) -> io::Result<(Response, String)> {
        let mut r = self.send(method, (bucket, key), query, extra, &sha256_hex(body), if body.is_empty() { Payload::None } else { Payload::Bytes(body) })?;
        let text = r.text().unwrap_or_default();
        Ok((r, text))
    }

    fn ok(&self, method: &str, bucket: &str, key: &str, query: &[(&str, String)], extra: &[(&str, String)], body: &[u8]) -> io::Result<String> {
        let (r, text) = self.small(method, bucket, key, query, extra, body)?;
        if r.is_ok() { Ok(text) } else { Err(status_err(r.status(), &text)) }
    }

    /// One folder level under `prefix` ("" or "a/b/"): sub-prefixes and objects.
    fn list_level(&self, bucket: &str, prefix: &str, max: Option<usize>) -> io::Result<Vec<Item>> {
        let mut v = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut q = vec![("list-type", "2".to_string()), ("delimiter", "/".to_string()), ("prefix", prefix.to_string())];
            if let Some(t) = &token {
                q.push(("continuation-token", t.clone()));
            }
            if let Some(m) = max {
                q.push(("max-keys", m.to_string()));
            }
            let body = self.ok("GET", bucket, "", &q, &[], b"")?;
            for p in elements(&body, "CommonPrefixes") {
                if let Some(p) = text(p, "Prefix") {
                    let name = p.strip_prefix(prefix).unwrap_or(&p).trim_end_matches('/').to_string();
                    if !name.is_empty() {
                        v.push(Item { name, is_dir: true, size: 0, modified: None });
                    }
                }
            }
            for c in elements(&body, "Contents") {
                let Some(k) = text(c, "Key") else { continue };
                let name = k.strip_prefix(prefix).unwrap_or(&k).to_string();
                // The folder's own marker object ("a/b/").
                if name.is_empty() || name.ends_with('/') {
                    continue;
                }
                let size = text(c, "Size").and_then(|s| s.parse().ok()).unwrap_or(0);
                v.push(Item { name, is_dir: false, size, modified: text(c, "LastModified").and_then(|s| parse_iso(&s)) });
            }
            token = (text(&body, "IsTruncated").as_deref() == Some("true")).then(|| text(&body, "NextContinuationToken")).flatten();
            if token.is_none() || max.is_some() {
                return Ok(v);
            }
        }
    }
}

/// Multipart upload: parts buffered in memory, each sent when full.
struct Multi {
    s3: S3,
    bucket: String,
    key: String,
    id: String,
    part: usize,
    buf: Vec<u8>,
    etags: Vec<String>,
    done: bool,
}

impl Multi {
    fn send_part(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let n = self.etags.len() + 1;
        let q = [("partNumber", n.to_string()), ("uploadId", self.id.clone())];
        let body = std::mem::take(&mut self.buf);
        let mut r = self.s3.send("PUT", (&self.bucket, &self.key), &q, &[], UNSIGNED, Payload::Bytes(&body))?;
        if !r.is_ok() {
            return Err(status_err(r.status(), &r.text().unwrap_or_default()));
        }
        let etag = r.header("etag").unwrap_or("").to_string();
        self.etags.push(etag);
        self.buf = Vec::with_capacity(self.part);
        Ok(())
    }
}

impl Write for Multi {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let room = self.part - self.buf.len();
        let n = b.len().min(room);
        self.buf.extend_from_slice(&b[..n]);
        if self.buf.len() >= self.part {
            self.send_part()?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl RemoteWriter for Multi {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.send_part()?;
        let parts: String = self.etags.iter().enumerate().map(|(i, e)| format!("<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>", i + 1, escape(e))).collect();
        let body = format!("<CompleteMultipartUpload>{parts}</CompleteMultipartUpload>");
        let text = self.s3.ok("POST", &self.bucket, &self.key, &[("uploadId", self.id.clone())], &[], body.as_bytes())?;
        // S3 can answer 200 with an error inside.
        if crate::util::has(&text, "Error") {
            return Err(status_err(500, &text));
        }
        self.done = true;
        Ok(())
    }
}

impl Drop for Multi {
    fn drop(&mut self) {
        if !self.done {
            // Aborted: free the stored parts (they cost money).
            let _ = self.s3.small("DELETE", &self.bucket, &self.key, &[("uploadId", self.id.clone())], &[], b"");
        }
    }
}

impl Session for S3 {
    fn list(&mut self, dir: &str) -> io::Result<Vec<Item>> {
        let (bucket, key) = split_bk(dir);
        if bucket.is_empty() {
            let body = self.ok("GET", "", "", &[], &[], b"")?;
            return Ok(elements(&body, "Bucket")
                .into_iter()
                .filter_map(|b| Some(Item { name: text(b, "Name")?, is_dir: true, size: 0, modified: text(b, "CreationDate").and_then(|s| parse_iso(&s)) }))
                .collect());
        }
        let prefix = if key.is_empty() { String::new() } else { format!("{}/", key.trim_end_matches('/')) };
        self.list_level(bucket, &prefix, None)
    }

    fn stat(&mut self, path: &str) -> io::Result<Option<RStat>> {
        let (bucket, key) = split_bk(path);
        let key = key.trim_end_matches('/');
        if bucket.is_empty() {
            return Ok(Some(RStat { is_dir: true, size: 0, modified: None }));
        }
        if key.is_empty() {
            let (r, t) = self.small("HEAD", bucket, "", &[], &[], b"")?;
            return match r.status() {
                200..=299 => Ok(Some(RStat { is_dir: true, size: 0, modified: None })),
                404 => Ok(None),
                c => Err(status_err(c, &t)),
            };
        }
        let (r, t) = self.small("HEAD", bucket, key, &[], &[], b"")?;
        match r.status() {
            200..=299 => {
                let size = r.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                let modified = r.header("last-modified").and_then(parse_http_date);
                Ok(Some(RStat { is_dir: false, size, modified }))
            }
            404 => {
                let any = !self.list_level(bucket, &format!("{key}/"), Some(1))?.is_empty();
                Ok(any.then_some(RStat { is_dir: true, size: 0, modified: None }))
            }
            c => Err(status_err(c, &t)),
        }
    }

    fn open(&mut self, path: &str, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        let (bucket, key) = split_bk(path);
        let range = (offset > 0).then(|| ("Range", format!("bytes={offset}-")));
        let mut r = self.send("GET", (bucket, key), &[], range.as_slice(), &sha256_hex(b""), Payload::None)?;
        if !r.is_ok() {
            return Err(status_err(r.status(), &r.text().unwrap_or_default()));
        }
        Ok(Box::new(r.body))
    }

    fn create(&mut self, path: &str, _offset: u64, size: u64) -> io::Result<Box<dyn RemoteWriter>> {
        let (bucket, key) = split_bk(path);
        if key.is_empty() {
            return Err(err(io::ErrorKind::InvalidInput, sc_api::tr("rm_s3_bucket_root")));
        }
        let (bucket, key) = (bucket.to_string(), key.to_string());
        if size <= SINGLE_MAX {
            let s3 = self.clone();
            return Ok(Box::new(Pipe::start(move |r| {
                let mut resp = s3.send("PUT", (&bucket, &key), &[], &[], UNSIGNED, Payload::Reader(r, size))?;
                if resp.is_ok() { Ok(()) } else { Err(status_err(resp.status(), &resp.text().unwrap_or_default())) }
            })));
        }
        let body = self.ok("POST", &bucket, &key, &[("uploads", String::new())], &[], b"")?;
        let id = text(&body, "UploadId").ok_or_else(|| other("no UploadId"))?;
        // At most 10000 parts; at least 16 MiB each.
        let part = (size.div_ceil(9000) as usize).max(16 * 1024 * 1024);
        Ok(Box::new(Multi { s3: self.clone(), bucket, key, id, part, buf: Vec::with_capacity(part), etags: Vec::new(), done: false }))
    }

    fn mkdir(&mut self, path: &str) -> io::Result<()> {
        let (bucket, key) = split_bk(path);
        if key.is_empty() {
            let body = if self.region == "us-east-1" {
                String::new()
            } else {
                format!("<CreateBucketConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><LocationConstraint>{}</LocationConstraint></CreateBucketConfiguration>", self.region)
            };
            let saved = std::mem::replace(&mut self.path_style, true);
            // Path style for the bucket itself: its virtual host name does not resolve yet.
            let r = self.ok("PUT", bucket, "", &[], &[], body.as_bytes()).map(drop);
            self.path_style = saved;
            return r;
        }
        self.ok("PUT", bucket, &format!("{}/", key.trim_end_matches('/')), &[], &[], b"").map(drop)
    }

    fn remove(&mut self, path: &str, is_dir: bool) -> io::Result<()> {
        let (bucket, key) = split_bk(path);
        if key.is_empty() {
            return self.ok("DELETE", bucket, "", &[], &[], b"").map(drop);
        }
        let k = if is_dir { format!("{}/", key.trim_end_matches('/')) } else { key.to_string() };
        self.ok("DELETE", bucket, &k, &[], &[], b"").map(drop)
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        let (fb, fk) = split_bk(from);
        let (tb, tk) = split_bk(to);
        if fk.is_empty() || tk.is_empty() || self.stat(from)?.is_some_and(|s| s.is_dir) {
            return Err(err(io::ErrorKind::Unsupported, sc_api::tr("rm_s3_no_dir_rename")));
        }
        // S3 has no rename: copy on the server, then delete.
        let src = format!("/{}/{}", pct(fb, false), pct(fk, true));
        let t = self.ok("PUT", tb, tk, &[], &[("x-amz-copy-source", src)], b"")?;
        if crate::util::has(&t, "Error") {
            return Err(status_err(500, &t));
        }
        self.ok("DELETE", fb, fk, &[], &[], b"").map(drop)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bucket_key() {
        assert_eq!(super::split_bk("/b/a/c"), ("b", "a/c"));
        assert_eq!(super::split_bk("/b"), ("b", ""));
        assert_eq!(super::split_bk("/"), ("", ""));
        assert!(super::valid_bucket("my-bucket.1"));
        for b in ["x@evil.com#", "ab", "UPPER", "a/b", "-x1"] {
            assert!(!super::valid_bucket(b), "{b}");
        }
    }

    #[test]
    fn listing_upload_and_errors() {
        use super::*;
        let list: &'static str = "<ListBucketResult><IsTruncated>false</IsTruncated><CommonPrefixes><Prefix>d/sub/</Prefix></CommonPrefixes><Contents><Key>d/</Key></Contents><Contents><Key>d/a.txt</Key><Size>7</Size><LastModified>2009-10-12T17:50:30.000Z</LastModified></Contents></ListBucketResult>";
        let list: &'static str = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{list}", list.len()).leak();
        let (at, t) = sc_net::testing::server(vec![vec![
            list,
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nLast-Modified: Tue, 15 Nov 1994 08:12:31 GMT\r\n\r\n",
            "HTTP/1.1 404 Not Found\r\nContent-Length: 51\r\n\r\n<Error><Message>No such key &amp; so</Message></Error>",
        ]]);
        let mut c = Conn::new("t".into());
        (c.host, c.user, c.password, c.path_style) = (at.clone(), "id".into(), "secret".into(), true);
        let mut s = S3::new(&c);
        let v = s.list("/buck/d").unwrap();
        assert_eq!(v.iter().map(|i| (i.name.as_str(), i.is_dir, i.size)).collect::<Vec<_>>(), [("sub", true, 0), ("a.txt", false, 7)]);
        let mut w = s.create("/buck/d/ő", 0, 4).unwrap();
        w.write_all(b"data").unwrap();
        w.finish().unwrap();
        assert_eq!(s.stat("/buck/d/a.txt").unwrap().unwrap().size, 7);
        let e = s.open("/buck/x", 0).err().unwrap();
        assert_eq!((e.kind(), e.to_string().as_str()), (io::ErrorKind::NotFound, "HTTP 404 No such key & so"));
        let q: Vec<String> = t.join().unwrap().into_iter().map(|s| s.1).collect();
        assert!(q[0].starts_with("GET /buck/?delimiter=%2F&list-type=2&prefix=d%2F HTTP/1.1\n") && q[0].contains(&format!("\nHost: {}\n", &at[7..])) && q[0].contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
        assert!(q[1].starts_with("PUT /buck/d/%C5%91 ") && q[1].contains("\nContent-Length: 4\n") && q[1].ends_with("\n\ndata"));
        assert!(q[2].starts_with("HEAD /buck/d/a.txt "));
    }
}
