//! Building and sending a request. The response body streams in on a worker thread:
//! small bodies stay in memory, large ones spill to a temp cache file (removed when
//! the app exits). Server-sent events are parsed as they arrive.

use crate::model::{enabled, AuthKind, BodyKind, Cookie, Request, Settings, RAW_TYPES};
use crate::util::*;
use crate::vars::Vars;
use guirust::RepaintHandle;
use sc_base::json;
use sc_net::http::{self, Client, Limits, Response, Stop};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Bodies up to this size stay in memory; above it they go to the cache file.
pub const MEM_LIMIT: usize = 16 << 20;
/// How much of a spilled body is kept in memory for the viewer.
pub const PREVIEW: usize = 1 << 20;

#[derive(Clone, Debug, Default)]
pub struct Prepared {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The body is x-www-form-urlencoded (OAuth 1.0 signs its fields).
    pub form_body: bool,
}

impl Prepared {
    pub fn header(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(k)).map(|h| h.1.as_str())
    }

    pub fn set_header(&mut self, k: &str, v: &str) {
        self.headers.retain(|h| !h.0.eq_ignore_ascii_case(k));
        self.headers.push((k.to_string(), v.to_string()));
    }

    pub fn add_query(&mut self, k: &str, v: &str) {
        let (base, frag) = match self.url.split_once('#') {
            Some((b, f)) => (b.to_string(), format!("#{f}")),
            None => (self.url.clone(), String::new()),
        };
        let sep = if base.contains('?') { '&' } else { '?' };
        self.url = format!("{base}{sep}{}={}{frag}", pct_query(k).replace('&', "%26").replace('=', "%3D"), pct_query(v).replace('&', "%26"));
    }

    /// As raw HTTP/1.1 text (for the console and code generation).
    pub fn raw(&self) -> String {
        let (_, host, path, q) = split_url(&self.url);
        let target = if q.is_empty() { path } else { format!("{path}?{q}") };
        let mut s = format!("{} {target} HTTP/1.1\r\nHost: {host}\r\n", self.method);
        for (k, v) in &self.headers {
            s.push_str(&format!("{k}: {v}\r\n"));
        }
        s.push_str("\r\n");
        s.push_str(&sc_net::bytes::show(&self.body));
        s
    }
}

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path.trim()).map_err(|e| format!("{}: {e}", path.trim()))
}

fn mime_of(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "json" => "application/json",
        "xml" => "application/xml",
        "txt" | "log" | "csv" => "text/plain",
        "html" | "htm" => "text/html",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Request + resolved auth + variables → what goes on the wire (Digest is added later).
pub fn prepare(r: &Request, auth: &crate::model::Auth, v: &Vars, jar: &[Cookie]) -> Result<Prepared, String> {
    let mut url = v.apply(r.url.trim());
    if url.is_empty() {
        return Err("No URL".into());
    }
    if !url.contains("://") {
        url = format!("http://{url}");
    }
    let mut p = Prepared { method: v.apply(r.method.trim()).to_ascii_uppercase(), url, ..Default::default() };
    for k in enabled(&r.params) {
        p.add_query(&v.apply(&k.key), &v.apply(&k.value));
    }
    for k in enabled(&r.headers) {
        p.headers.push((v.apply(k.key.trim()), v.apply(&k.value)));
    }
    let set_type = |p: &mut Prepared, t: &str| {
        if p.header("Content-Type").is_none() {
            p.headers.push(("Content-Type".into(), t.into()));
        }
    };
    let b = &r.body;
    match b.kind {
        BodyKind::None => {}
        BodyKind::Raw => {
            p.body = v.apply(&b.raw).into_bytes();
            set_type(&mut p, RAW_TYPES.get(b.raw_type).map(|t| t.1).unwrap_or("text/plain"));
        }
        BodyKind::Urlencoded => {
            let pairs: Vec<(String, String)> = enabled(&b.urlencoded).map(|k| (v.apply(&k.key), v.apply(&k.value))).collect();
            p.body = form(&pairs).into_bytes();
            p.form_body = true;
            set_type(&mut p, "application/x-www-form-urlencoded");
        }
        BodyKind::FormData => {
            let boundary = format!("----SloppyDisk{}", sc_vault::hex(&crate::vars::random_bytes::<12>()));
            let mut out = Vec::new();
            for k in enabled(&b.form) {
                let name = v.apply(&k.key).replace('"', "%22");
                out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                if k.file {
                    let path = v.apply(&k.value);
                    let fname = std::path::Path::new(path.trim()).file_name().map(|n| n.to_string_lossy().replace('"', "%22")).unwrap_or_default();
                    out.extend_from_slice(format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\nContent-Type: {}\r\n\r\n", mime_of(&path)).as_bytes());
                    out.extend_from_slice(&read_file(&path)?);
                } else {
                    out.extend_from_slice(format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes());
                    out.extend_from_slice(v.apply(&k.value).as_bytes());
                }
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            p.body = out;
            p.set_header("Content-Type", &format!("multipart/form-data; boundary={boundary}"));
        }
        BodyKind::Binary => {
            let path = v.apply(&b.file);
            p.body = read_file(&path)?;
            set_type(&mut p, mime_of(&path));
        }
        BodyKind::GraphQl => {
            let vars = if b.gql_vars.trim().is_empty() { json::Value::Null } else { json::parse(&v.apply(&b.gql_vars)).map_err(|e| format!("GraphQL variables: {e}"))? };
            let mut o = sc_base::json_object! {"query": v.apply(&b.gql_query)};
            if !vars.is_null() {
                o["variables"] = vars;
            }
            p.body = o.to_string().into_bytes();
            set_type(&mut p, "application/json");
        }
    }
    if r.settings.cookies && p.header("Cookie").is_none() {
        let c = cookie_header(jar, &p.url, crate::vars::sc_api_time().0 as i64);
        if !c.is_empty() {
            p.headers.push(("Cookie".into(), c));
        }
    }
    crate::auth::apply(auth, v, &mut p)?;
    Ok(p)
}

// ---- cookies ----

fn domain_match(host: &str, c: &Cookie) -> bool {
    let (h, d) = (host.to_ascii_lowercase(), c.domain.to_ascii_lowercase());
    h == d || (c.sub && h.ends_with(&format!(".{d}")))
}

fn path_match(path: &str, cp: &str) -> bool {
    path == cp || (path.starts_with(cp) && (cp.ends_with('/') || path[cp.len()..].starts_with('/')))
}

pub fn cookie_header(jar: &[Cookie], url: &str, now: i64) -> String {
    let (scheme, host, path, _) = split_url(url);
    let (h, _) = host_port(&scheme, &host);
    jar.iter()
        .filter(|c| domain_match(&h, c) && path_match(&path, &c.path) && (!c.secure || scheme == "https") && c.expires.is_none_or(|e| e > now))
        .map(|c| format!("{}={}", c.name, c.value))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Unix seconds from an HTTP date ("Wed, 21 Oct 2015 07:28:00 GMT", also with dashes).
pub fn http_date(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.split([' ', '-', ',']).filter(|x| !x.is_empty()).collect();
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let (mut day, mut mon, mut year, mut hms) = (None, None, None, None);
    for p in parts {
        if p.contains(':') {
            hms = Some(p);
        } else if let Some(m) = months.iter().position(|m| p.to_ascii_lowercase().starts_with(m)) {
            mon = Some(m as i64 + 1);
        } else if let Ok(n) = p.parse::<i64>() {
            if day.is_none() && n <= 31 {
                day = Some(n);
            } else {
                year = Some(if n < 100 { n + if n < 70 { 2000 } else { 1900 } } else { n });
            }
        }
    }
    let (d, m, y) = (day?, mon?, year?);
    let t: Vec<i64> = hms?.split(':').filter_map(|x| x.parse().ok()).collect();
    // Days from civil (inverse of vars::civil).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + t.first()? * 3600 + t.get(1)? * 60 + t.get(2).copied().unwrap_or(0))
}

/// Stores one Set-Cookie header (RFC 6265, the parts a test tool needs).
pub fn store_cookie(jar: &mut Vec<Cookie>, url: &str, set: &str, now: i64) {
    let (scheme, host, path, _) = split_url(url);
    let (h, _) = host_port(&scheme, &host);
    let mut it = set.split(';');
    let Some((name, value)) = it.next().and_then(|nv| nv.split_once('=')) else { return };
    let dir = match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => path[..i].to_string(),
    };
    let mut c = Cookie { domain: h.clone(), sub: false, path: dir, name: name.trim().into(), value: value.trim().into(), secure: false, http_only: false, expires: None };
    for a in it {
        let (k, v) = a.split_once('=').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim())).unwrap_or((a.trim().to_ascii_lowercase(), ""));
        match k.as_str() {
            "domain" => {
                let d = v.trim_start_matches('.').to_ascii_lowercase();
                // A server may only set cookies for itself or a parent domain.
                if !d.is_empty() && (h.eq_ignore_ascii_case(&d) || h.to_ascii_lowercase().ends_with(&format!(".{d}"))) && d.contains('.') {
                    c.domain = d;
                    c.sub = true;
                } else {
                    return;
                }
            }
            "path" if v.starts_with('/') => c.path = v.into(),
            "secure" => c.secure = true,
            "httponly" => c.http_only = true,
            "max-age" => {
                if let Ok(n) = v.parse::<i64>() {
                    c.expires = Some(now + n);
                }
            }
            "expires" if c.expires.is_none() || !set.to_ascii_lowercase().contains("max-age") => c.expires = http_date(v),
            _ => {}
        }
    }
    jar.retain(|x| !(x.name == c.name && x.domain == c.domain && x.path == c.path));
    if c.expires.is_none_or(|e| e > now) {
        jar.push(c);
    }
}

// ---- the response ----

#[derive(Clone, Debug)]
pub struct Event {
    pub time: String,
    pub name: String,
    pub id: String,
    pub data: String,
}

#[derive(Clone, Debug, Default)]
pub struct Resp {
    pub status: u16,
    pub reason: String,
    pub version: String,
    pub url: String,
    pub redirects: Vec<String>,
    pub headers: Vec<(String, String)>,
    /// The whole body, or its first PREVIEW bytes when `spill` holds it.
    pub body: Vec<u8>,
    pub spill: Option<PathBuf>,
    pub size: u64,
    pub ttfb_ms: u64,
    pub ms: u64,
    /// Stopped at the size limit, or cancelled.
    pub truncated: bool,
    pub events: Vec<Event>,
    pub sent: Prepared,
}

impl Resp {
    pub fn header(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(k)).map(|h| h.1.as_str())
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn is_sse(&self) -> bool {
        self.header("content-type").is_some_and(|t| t.to_ascii_lowercase().starts_with("text/event-stream"))
    }
}

#[derive(Default)]
pub struct State {
    pub done: bool,
    pub error: Option<String>,
    pub resp: Option<Resp>,
}

/// A request in flight, shared with the UI.
#[derive(Default)]
pub struct Live {
    pub cancel: Arc<Stop>,
    pub state: Mutex<State>,
}

impl Live {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The temp folder for this process's large bodies.
pub fn cache_dir() -> PathBuf {
    std::env::temp_dir().join(format!("sloppydisk-apitest-{}", std::process::id()))
}

/// Removes our cache, and others' left over from a crash (older than a day).
pub fn clean_cache(all_old: bool) {
    let _ = std::fs::remove_dir_all(cache_dir());
    if !all_old {
        return;
    }
    let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d > Duration::from_secs(86400));
        if old && e.file_name().to_string_lossy().starts_with("sloppydisk-apitest-") {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn run_once(c: &Client, s: &Settings, p: &Prepared, stop: Option<&Arc<Stop>>) -> Result<Response, String> {
    let t = Duration::from_millis(s.timeout_ms.clamp(1000, 600_000));
    // No limit between two reads: an event stream may be silent for long.
    let mut r = http::Request::new(&p.method, p.url.as_str()).limits(Limits { connect: t, answer: t, step: None }).redirects(if s.follow { s.max_redirects } else { 0 });
    for (k, v) in &p.headers {
        r = r.header(k, v.as_str());
    }
    if !p.body.is_empty() {
        r = r.body(http::Payload::Bytes(&p.body));
    }
    if let Some(stop) = stop {
        r = r.stop(stop.clone());
    }
    c.run(r).map_err(|e| e.to_string())
}

fn sse_feed(buf: &mut String, cur: &mut Event, out: &mut Vec<Event>) {
    while let Some(i) = buf.find('\n') {
        let line: String = buf.drain(..=i).collect();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if !cur.data.is_empty() || !cur.name.is_empty() {
                cur.time = sc_net::now();
                if cur.data.ends_with('\n') {
                    cur.data.pop();
                }
                out.push(std::mem::replace(cur, Event { time: String::new(), name: String::new(), id: cur.id.clone(), data: String::new() }));
            }
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        let (f, v) = line.split_once(':').map(|(f, v)| (f, v.strip_prefix(' ').unwrap_or(v))).unwrap_or((line, ""));
        match f {
            "event" => cur.name = v.into(),
            "data" => {
                cur.data.push_str(v);
                cur.data.push('\n');
            }
            "id" => cur.id = v.into(),
            _ => {}
        }
    }
}

/// Sends on a worker thread. `digest`: (user, password) to answer a Digest challenge.
pub fn start(p: Prepared, s: Settings, digest: Option<(String, String)>, repaint: RepaintHandle) -> Arc<Live> {
    let live = Arc::new(Live::default());
    let l = live.clone();
    std::thread::spawn(move || {
        if let Err(e) = run(p, &s, digest, &l, Some(&repaint)) {
            l.lock().error = Some(e);
        }
        l.lock().done = true;
        repaint.request();
    });
    live
}

fn run(mut p: Prepared, s: &Settings, digest: Option<(String, String)>, live: &Live, repaint: Option<&RepaintHandle>) -> Result<(), String> {
    let repaint = || {
        if let Some(r) = repaint {
            r.request();
        }
    };
    let client = Client::new(s.verify);
    let t0 = Instant::now();
    let mut r = run_once(&client, s, &p, Some(&live.cancel))?;
    if let (401, Some((u, pw))) = (r.status(), &digest) {
        let ch = r.head.headers.iter().find(|h| h.0.eq_ignore_ascii_case("www-authenticate") && h.1.to_ascii_lowercase().starts_with("digest")).map(|h| h.1.clone());
        if let Some(ch) = ch {
            let (_, _, path, q) = split_url(&p.url);
            let uri = if q.is_empty() { path } else { format!("{path}?{q}") };
            if let Some(h) = crate::auth::digest(&ch, u, pw, &p.method, &uri, &sc_vault::hex(&crate::vars::random_bytes::<8>())) {
                p.set_header("Authorization", &h);
                r = run_once(&client, s, &p, Some(&live.cancel))?;
            }
        }
    }
    let ttfb = t0.elapsed().as_millis() as u64;
    let mut resp = Resp {
        status: r.head.status,
        reason: r.head.reason,
        version: r.head.version,
        url: r.urls.last().cloned().unwrap_or_default(),
        redirects: r.urls,
        headers: r.head.headers,
        ttfb_ms: ttfb,
        sent: p.clone(),
        ..Default::default()
    };
    let sse = resp.is_sse();
    live.lock().resp = Some(resp.clone());
    repaint();
    let mut reader = r.body;
    let mut chunk = vec![0u8; 64 * 1024];
    let mut file: Option<std::fs::File> = None;
    let (mut sse_buf, mut sse_cur) = (String::new(), Event { time: String::new(), name: String::new(), id: String::new(), data: String::new() });
    let mut last = Instant::now();
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) if live.cancel.is_set() => {
                resp.truncated = true;
                break;
            }
            Err(e) => {
                resp.ms = t0.elapsed().as_millis() as u64;
                live.lock().resp = Some(resp);
                return Err(e.to_string());
            }
        };
        let mut n = n;
        if s.max_body > 0 && resp.size + n as u64 > s.max_body {
            n = (s.max_body - resp.size) as usize;
            resp.truncated = true;
        }
        let data = &chunk[..n];
        resp.size += n as u64;
        if sse {
            sse_buf.push_str(&String::from_utf8_lossy(data));
            sse_feed(&mut sse_buf, &mut sse_cur, &mut resp.events);
        }
        if file.is_none() && resp.body.len() + n > MEM_LIMIT {
            let dir = cache_dir();
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = dir.join(format!("body-{}", sc_vault::hex(&crate::vars::random_bytes::<6>())));
            let mut f = std::fs::File::create(&path).map_err(|e| e.to_string())?;
            f.write_all(&resp.body).map_err(|e| e.to_string())?;
            resp.body.truncate(PREVIEW);
            resp.spill = Some(path);
            file = Some(f);
        }
        match &mut file {
            Some(f) => {
                f.write_all(data).map_err(|e| e.to_string())?;
                if resp.body.len() < PREVIEW {
                    let take = (PREVIEW - resp.body.len()).min(n);
                    resp.body.extend_from_slice(&data[..take]);
                }
            }
            None => resp.body.extend_from_slice(data),
        }
        if resp.truncated {
            break;
        }
        // Show progress (long downloads, event streams), at most ten times a second.
        if last.elapsed() >= Duration::from_millis(100) {
            last = Instant::now();
            resp.ms = t0.elapsed().as_millis() as u64;
            live.lock().resp = Some(resp.clone());
            repaint();
        }
    }
    resp.ms = t0.elapsed().as_millis() as u64;
    live.lock().resp = Some(resp);
    Ok(())
}

/// Sends and waits (the runner). `stop` ends it at any point.
pub fn send_sync(p: Prepared, s: &Settings, digest: Option<(String, String)>, stop: &Arc<Stop>) -> Result<Resp, String> {
    let live = Live { cancel: stop.clone(), ..Default::default() };
    let r = run(p, s, digest, &live, None);
    let st = live.state.into_inner().unwrap_or_else(|e| e.into_inner());
    r.and_then(|_| st.resp.ok_or_else(|| "no response".into()))
}

/// OAuth 2.0: gets tokens → (access token, refresh token). For authorization_code
/// the system browser opens the provider's login page and a one-shot listener on
/// 127.0.0.1 takes the redirect (RFC 8252), protected with PKCE and `state`.
pub fn oauth2_token(a: &crate::model::Auth, v: &Vars, s: &Settings, cancel: &AtomicBool) -> Result<(String, String), String> {
    oauth2_token_with(a, v, s, cancel, &|u| sc_net::open_url(u).map_err(|e| e.to_string()))
}

fn oauth2_token_with(a: &crate::model::Auth, v: &Vars, s: &Settings, cancel: &AtomicBool, browser: &dyn Fn(&str) -> Result<(), String>) -> Result<(String, String), String> {
    let g = |k: &str| v.apply(a.get(k));
    let grant = g("grant");
    let mut pairs: Vec<(String, String)> = vec![("grant_type".into(), grant.clone())];
    match grant.as_str() {
        "authorization_code" => {
            let (code, verifier, redirect) = oauth2_browser(&g, cancel, browser)?;
            pairs.push(("code".into(), code));
            pairs.push(("redirect_uri".into(), redirect));
            pairs.push(("code_verifier".into(), verifier));
        }
        "client_credentials" => {}
        "password" => {
            pairs.push(("username".into(), g("username")));
            pairs.push(("password".into(), g("password")));
        }
        "refresh_token" => pairs.push(("refresh_token".into(), g("refreshToken"))),
        x => return Err(format!("OAuth 2.0: unknown grant type {x}")),
    }
    if grant != "authorization_code" {
        for k in ["scope", "audience"] {
            if !g(k).is_empty() {
                pairs.push((k.into(), g(k)));
            }
        }
    }
    let mut p = Prepared { method: "POST".into(), url: g("tokenUrl"), form_body: true, ..Default::default() };
    if p.url.is_empty() {
        return Err("OAuth 2.0: no token URL".into());
    }
    p.headers.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
    p.headers.push(("Accept".into(), "application/json".into()));
    if g("clientAuth").eq_ignore_ascii_case("body") || g("clientSecret").is_empty() {
        // Public clients (PKCE without a secret) send only their id.
        pairs.push(("client_id".into(), g("clientId")));
        if !g("clientSecret").is_empty() {
            pairs.push(("client_secret".into(), g("clientSecret")));
        }
    } else {
        p.headers.push(("Authorization".into(), format!("Basic {}", base64(format!("{}:{}", pct(&g("clientId")), pct(&g("clientSecret"))).as_bytes()))));
    }
    p.body = form(&pairs).into_bytes();
    let mut r = run_once(&Client::new(s.verify), s, &p, None)?;
    let code = r.status();
    let text = r.text().map_err(|e| e.to_string())?;
    // Most providers answer JSON; some (old GitHub) a form.
    let j = json::parse(&text).unwrap_or_else(|_| json::Value::Object(query_pairs(&text).into_iter().map(|(k, v)| (k, json::Value::String(v))).collect()));
    match j.get("access_token").and_then(|t| t.as_str()) {
        Some(t) => Ok((t.to_string(), j.get("refresh_token").and_then(|t| t.as_str()).unwrap_or("").to_string())),
        None => Err(format!("HTTP {code}: {}", j.get("error_description").or(j.get("error")).map(|e| e.to_string()).unwrap_or(text))),
    }
}

/// PKCE pair (verifier, S256 challenge), RFC 7636.
pub fn pkce() -> Result<(String, String), String> {
    let verifier = b64url(&crate::vars::random_bytes::<32>());
    let challenge = b64url(&hash(Kind::Sha256, verifier.as_bytes())?);
    Ok((verifier, challenge))
}

/// Browser login → (code, PKCE verifier, redirect URI). Waits up to 5 minutes.
fn oauth2_browser(g: &dyn Fn(&str) -> String, cancel: &AtomicBool, browser: &dyn Fn(&str) -> Result<(), String>) -> Result<(String, String, String), String> {
    let redirect = g("redirectUri");
    let (scheme, host, path, _) = split_url(&redirect);
    let (h, port) = host_port(&scheme, &host);
    // Only a loopback listener: the code must not be catchable from the network.
    if scheme != "http" || !(h == "127.0.0.1" || h == "localhost" || h == "::1") {
        return Err("OAuth 2.0: the callback URL must be http://127.0.0.1:<port>/… (or localhost)".into());
    }
    let auth = g("authUrl");
    if auth.is_empty() {
        return Err("OAuth 2.0: no auth URL".into());
    }
    let listener = std::net::TcpListener::bind((if h == "::1" { "::1" } else { "127.0.0.1" }, port)).map_err(|e| format!("127.0.0.1:{port}: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let (verifier, challenge) = pkce()?;
    let state = sc_vault::hex(&crate::vars::random_bytes::<16>());
    let mut q = vec![
        ("response_type".to_string(), "code".to_string()),
        ("client_id".into(), g("clientId")),
        ("redirect_uri".into(), redirect.clone()),
        ("state".into(), state.clone()),
        ("code_challenge".into(), challenge),
        ("code_challenge_method".into(), "S256".into()),
    ];
    for k in ["scope", "audience"] {
        if !g(k).is_empty() {
            q.push((k.into(), g(k)));
        }
    }
    let url = format!("{auth}{}{}", if auth.contains('?') { '&' } else { '?' }, form(&q));
    browser(&url)?;
    let t0 = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("OAuth 2.0: cancelled".into());
        }
        if t0.elapsed() > Duration::from_secs(300) {
            return Err("OAuth 2.0: no answer from the browser in 5 minutes".into());
        }
        let mut s = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let _ = s.set_nonblocking(false);
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = vec![0u8; 8192];
        let n = s.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let target = req.split_whitespace().nth(1).unwrap_or("");
        let (p, query) = target.split_once('?').unwrap_or((target, ""));
        // Browsers also ask for /favicon.ico; only our path counts.
        if p != path {
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        let qs = query_pairs(query);
        let get = |k: &str| qs.iter().find(|x| x.0 == k).map(|x| x.1.clone());
        let (ok, msg) = match (get("state"), get("code"), get("error")) {
            (_, _, Some(e)) => (Err(format!("OAuth 2.0: {e} {}", get("error_description").unwrap_or_default())), "Login failed. You can close this window."),
            (Some(st), Some(code), None) if st == state => (Ok(code), "Login done. You can close this window and return to Sloppy Disk."),
            _ => (Err("OAuth 2.0: the answer's state does not match (possible forgery); ignored".into()), "Invalid answer. You can close this window."),
        };
        let body = format!("<!DOCTYPE html><meta charset=utf-8><title>Sloppy Disk</title><p style=\"font:16px sans-serif;margin:3em\">{msg}</p>");
        let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        return ok.map(|code| (code, verifier, redirect));
    }
}

/// The digest credentials, when the request's auth is Digest.
pub fn digest_of(a: &crate::model::Auth, v: &Vars) -> Option<(String, String)> {
    (a.kind == AuthKind::Digest).then(|| (v.apply(a.get("username")), v.apply(a.get("password"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Body, Kv};

    #[test]
    fn prepare_request() {
        let v = Vars::new(&[&[Kv::new("h", "api.test"), Kv::new("q", "a b")]]);
        let mut r = Request { url: "{{h}}/x".into(), method: "post".into(), ..Default::default() };
        r.params = vec![Kv::new("q", "{{q}}"), Kv { on: false, ..Kv::new("off", "1") }];
        r.headers = vec![Kv::new("X-A", "1")];
        r.body = Body { kind: BodyKind::Raw, raw: "{\"q\":\"{{q}}\"}".into(), raw_type: 1, ..Default::default() };
        let p = prepare(&r, &crate::model::Auth::default(), &v, &[]).unwrap();
        assert_eq!(p.url, "http://api.test/x?q=a%20b");
        assert_eq!(p.method, "POST");
        assert_eq!(p.header("content-type"), Some("application/json"));
        assert_eq!(p.body, b"{\"q\":\"a b\"}");
        r.body = Body { kind: BodyKind::Urlencoded, urlencoded: vec![Kv::new("a", "1 2"), Kv::new("b", "&")], ..Default::default() };
        let p = prepare(&r, &crate::model::Auth::default(), &v, &[]).unwrap();
        assert_eq!(p.body, b"a=1+2&b=%26");
        r.body = Body { kind: BodyKind::FormData, form: vec![Kv::new("f", "v")], ..Default::default() };
        let p = prepare(&r, &crate::model::Auth::default(), &v, &[]).unwrap();
        let t = String::from_utf8(p.body.clone()).unwrap();
        assert!(t.contains("name=\"f\"\r\n\r\nv\r\n") && p.header("content-type").unwrap().starts_with("multipart/form-data; boundary="));
    }

    #[test]
    fn cookies() {
        let mut jar = Vec::new();
        let now = 1_700_000_000;
        store_cookie(&mut jar, "https://a.example.com/app/x", "sid=1; Path=/; Domain=example.com; Secure; HttpOnly", now);
        store_cookie(&mut jar, "https://a.example.com/app/x", "local=2", now);
        store_cookie(&mut jar, "https://a.example.com/", "evil=3; Domain=other.com", now);
        store_cookie(&mut jar, "https://a.example.com/", "old=4; Max-Age=0", now);
        assert_eq!(jar.len(), 2);
        assert_eq!(cookie_header(&jar, "https://b.example.com/", now), "sid=1");
        assert_eq!(cookie_header(&jar, "http://b.example.com/", now), "");
        assert_eq!(cookie_header(&jar, "https://a.example.com/app/y", now), "sid=1; local=2");
        assert_eq!(cookie_header(&jar, "https://a.example.com/apple", now), "sid=1");
        assert_eq!(http_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1445412480));
    }

    /// The whole authorization-code flow against a fake provider on localhost.
    #[test]
    fn oauth2_code_flow() {
        use std::net::TcpListener;
        let Ok(tok) = TcpListener::bind("127.0.0.1:0") else { return };
        let tport = tok.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(String::new()));
        let s2 = seen.clone();
        std::thread::spawn(move || {
            let (mut s, _) = tok.accept().unwrap();
            // Headers and body may come in separate reads.
            let mut got = Vec::new();
            let mut buf = vec![0u8; 8192];
            loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let t = String::from_utf8_lossy(&got).into_owned();
                if let Some((head, body)) = t.split_once("\r\n\r\n") {
                    let len = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                    if body.len() >= len || n == 0 {
                        break;
                    }
                }
            }
            *s2.lock().unwrap() = String::from_utf8_lossy(&got).into_owned();
            let body = r#"{"access_token":"AT","refresh_token":"RT"}"#;
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let cb_port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut f = std::collections::BTreeMap::new();
        for (k, v) in [("grant", "authorization_code".to_string()), ("authUrl", "https://login.example/auth".into()), ("redirectUri", format!("http://127.0.0.1:{cb_port}/cb")), ("tokenUrl", format!("http://127.0.0.1:{tport}/token")), ("clientId", "cid".into())] {
            f.insert(k.to_string(), v);
        }
        let a = crate::model::Auth { kind: AuthKind::OAuth2, f };
        // The "browser": logs in and follows the redirect with code and state.
        let browser = |url: &str| -> Result<(), String> {
            let q = query_pairs(url.split_once('?').unwrap().1);
            let get = |k: &str| q.iter().find(|x| x.0 == k).unwrap().1.clone();
            assert_eq!(get("code_challenge_method"), "S256");
            let back = format!("{}?code=C0DE&state={}", get("redirect_uri"), get("state"));
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                let (_, host, path, q) = split_url(&back);
                let mut s = std::net::TcpStream::connect(host).unwrap();
                write!(s, "GET {path}?{q} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
                let mut r = String::new();
                let _ = s.read_to_string(&mut r);
                assert!(r.contains("Login done"), "{r}");
            });
            Ok(())
        };
        let r = oauth2_token_with(&a, &Vars::default(), &Settings::default(), &AtomicBool::new(false), &browser).unwrap();
        assert_eq!(r, ("AT".to_string(), "RT".to_string()));
        let sent = seen.lock().unwrap().clone();
        assert!(sent.contains("grant_type=authorization_code") && sent.contains("code=C0DE") && sent.contains("code_verifier=") && sent.contains("client_id=cid"), "{sent}");
    }

    #[test]
    fn pkce_pair() {
        let (v, c) = pkce().unwrap();
        assert_eq!(v.len(), 43);
        assert_eq!(c, b64url(&hash(Kind::Sha256, v.as_bytes()).unwrap()));
        assert!(v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn sse_parsing() {
        let mut out = Vec::new();
        let mut cur = Event { time: String::new(), name: String::new(), id: String::new(), data: String::new() };
        let mut buf = String::from(": comment\nevent: tick\nid: 7\ndata: a\ndata: b\n\ndata: c\r\n\r\npartial");
        sse_feed(&mut buf, &mut cur, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].name.as_str(), out[0].id.as_str(), out[0].data.as_str()), ("tick", "7", "a\nb"));
        assert_eq!((out[1].name.as_str(), out[1].id.as_str(), out[1].data.as_str()), ("", "7", "c"));
        assert_eq!(buf, "partial");
    }

    /// An event stream that has gone silent ends as soon as it is stopped, with what came so far.
    #[test]
    fn stopping_a_silent_stream() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let r = Request { url: format!("http://{}/", l.local_addr().unwrap()), ..Default::default() };
        let stop = Arc::new(Stop::default());
        let s2 = stop.clone();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.read(&mut [0; 4096]).unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: one\n\n").unwrap();
            std::thread::sleep(Duration::from_millis(200));
            s2.cancel();
            // Held open: only the stop can end the request.
            std::thread::sleep(Duration::from_secs(3));
        });
        let t0 = Instant::now();
        let p = prepare(&r, &crate::model::Auth::default(), &Vars::default(), &[]).unwrap();
        let resp = send_sync(p, &r.settings, None, &stop).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!((resp.truncated, resp.events.len(), resp.events[0].data.as_str()), (true, 1, "one"));
        t.join().unwrap();
    }

    /// Real HTTPS: `cargo test -p ext_apitest -- --ignored`.
    #[test]
    #[ignore]
    fn live_https() {
        let r = Request { url: "https://example.com/".into(), ..Default::default() };
        let p = prepare(&r, &crate::model::Auth::default(), &Vars::default(), &[]).unwrap();
        let resp = send_sync(p, &r.settings, None, &Arc::default()).unwrap();
        assert_eq!(resp.status, 200);
        assert!(resp.text().contains("Example Domain"));
        assert!(resp.ms >= resp.ttfb_ms);
    }

    /// A server with a certificate of its own making: `SC_TLS=https://127.0.0.1:port/`.
    #[test]
    #[ignore]
    fn live_unknown_certificate() {
        let mut r = Request { url: std::env::var("SC_TLS").unwrap(), ..Default::default() };
        let send = |r: &Request| send_sync(prepare(r, &crate::model::Auth::default(), &Vars::default(), &[]).unwrap(), &r.settings, None, &Arc::default());
        let e = send(&r).err().unwrap();
        println!("{e}");
        assert!(e.to_lowercase().contains("certificate"), "{e}");
        r.settings.verify = false;
        assert_eq!(send(&r).unwrap().status, 200);
    }
}
