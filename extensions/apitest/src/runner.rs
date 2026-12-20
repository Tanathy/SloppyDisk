//! Collection runner: every request of a collection (or folder) in order, for each
//! iteration, with data rows from a CSV or JSON file; checks and extractions run
//! as in single sends. Variables extracted along the way feed the next requests.

use crate::checks;
use crate::http::{self, Resp};
use crate::model::*;
use crate::vars::Vars;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Row {
    pub iteration: usize,
    pub name: String,
    pub method: String,
    pub url: String,
    pub status: u16,
    pub ms: u64,
    pub checks: Vec<(bool, String)>,
    pub error: Option<String>,
}

impl Row {
    pub fn passed(&self) -> bool {
        self.error.is_none() && self.checks.iter().all(|c| c.0)
    }
}

#[derive(Default)]
pub struct Progress {
    pub rows: Vec<Row>,
    pub total: usize,
    pub done: bool,
    /// Variables set by extractions: (scope, name, value), applied to the workspace at the end.
    pub sets: Vec<(Scope, String, String)>,
    pub cookies: Vec<Cookie>,
}

pub struct Run {
    pub stop: Arc<AtomicBool>,
    pub progress: Arc<Mutex<Progress>>,
}

/// CSV (first row = names) or a JSON array of objects → one map per iteration.
pub fn data_rows(text: &str) -> Result<Vec<HashMap<String, String>>, String> {
    let t = text.trim_start_matches('\u{feff}').trim();
    if t.starts_with('[') {
        let v: serde_json::Value = serde_json::from_str(t).map_err(|e| format!("JSON: {e}"))?;
        return Ok(v.as_array().ok_or("JSON data must be an array of objects")?.iter().filter_map(|o| o.as_object()).map(|o| o.iter().map(|(k, v)| (k.clone(), checks::plain(v))).collect()).collect());
    }
    let mut lines = csv(t).into_iter();
    let head = lines.next().ok_or("empty data file")?;
    Ok(lines.filter(|r| r.iter().any(|c| !c.is_empty())).map(|r| head.iter().cloned().zip(r).collect()).collect())
}

/// RFC 4180 CSV: quotes, doubled quotes, newlines inside quotes.
fn csv(t: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let (mut row, mut cell, mut q) = (Vec::new(), String::new(), false);
    let mut it = t.chars().peekable();
    while let Some(c) = it.next() {
        match (c, q) {
            ('"', true) if it.peek() == Some(&'"') => {
                cell.push('"');
                it.next();
            }
            ('"', _) => q = !q,
            (',', false) => row.push(std::mem::take(&mut cell)),
            ('\r', false) => {}
            ('\n', false) => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            (c, _) => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

pub struct Plan {
    pub coll: Collection,
    pub at: Path,
    pub env: Vec<Kv>,
    pub globals: Vec<Kv>,
    pub cookies: Vec<Cookie>,
    pub iterations: usize,
    pub data: Vec<HashMap<String, String>>,
    pub delay_ms: u64,
    pub stop_on_fail: bool,
}

pub fn start(plan: Plan, repaint: guirust::RepaintHandle) -> Run {
    let stop = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Mutex::new(Progress::default()));
    let (st, pr) = (stop.clone(), progress.clone());
    std::thread::spawn(move || {
        run(plan, &st, &pr, &|| repaint.request_after(Duration::from_millis(100)));
        pr.lock().unwrap_or_else(|e| e.into_inner()).done = true;
        repaint.request();
    });
    Run { stop, progress }
}

fn set(list: &mut Vec<Kv>, k: &str, v: &str) {
    match list.iter_mut().find(|x| x.key == k) {
        Some(x) => x.value = v.to_string(),
        None => list.push(Kv::new(k, v)),
    }
}

pub fn run(mut plan: Plan, stop: &AtomicBool, pr: &Mutex<Progress>, tick: &dyn Fn()) {
    let paths = plan.coll.requests(&plan.at);
    let iters = if plan.data.is_empty() { plan.iterations.max(1) } else { plan.data.len() };
    pr.lock().unwrap_or_else(|e| e.into_inner()).total = iters * paths.len();
    let mut jar = plan.cookies.clone();
    for it in 0..iters {
        for path in &paths {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let Some(Node::Req(req)) = plan.coll.node(path).cloned() else { continue };
            let data = plan.data.get(it).cloned().unwrap_or_default();
            let v = Vars::new(&[&plan.env, &plan.coll.vars, &plan.globals]).with_data(&data);
            let auth = plan.coll.auth_for(path, &req.auth);
            let mut row = Row { iteration: it + 1, name: req.name.clone(), method: req.method.clone(), url: v.apply(&req.url), status: 0, ms: 0, checks: Vec::new(), error: None };
            match http::prepare(&req, &auth, &v, &jar).and_then(|p| http::send_sync(p, &req.settings, http::digest_of(&auth, &v), stop)) {
                Ok(r) => {
                    row.status = r.status;
                    row.ms = r.ms;
                    row.url = r.url.clone();
                    absorb(&mut jar, &r, req.settings.cookies);
                    row.checks = req.checks.iter().filter(|c| c.on).map(|c| checks::run(c, &r, &v.apply(&c.value), &v.apply(&c.target))).collect();
                    for e in req.extracts.iter().filter(|e| e.on && !e.var.trim().is_empty()) {
                        if let Some(val) = checks::extract(e, &r, &v.apply(&e.path)) {
                            let k = e.var.trim();
                            match e.scope {
                                Scope::Environment => set(&mut plan.env, k, &val),
                                Scope::Collection => set(&mut plan.coll.vars, k, &val),
                                Scope::Global => set(&mut plan.globals, k, &val),
                            }
                            pr.lock().unwrap_or_else(|e| e.into_inner()).sets.push((e.scope, k.to_string(), val));
                        }
                    }
                }
                Err(e) => row.error = Some(e),
            }
            let failed = !row.passed();
            {
                let mut p = pr.lock().unwrap_or_else(|e| e.into_inner());
                p.rows.push(row);
                p.cookies = jar.clone();
            }
            tick();
            if failed && plan.stop_on_fail {
                return;
            }
            if plan.delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(plan.delay_ms.min(60_000)));
            }
        }
    }
}

/// Set-Cookie headers of a response into the jar.
pub fn absorb(jar: &mut Vec<Cookie>, r: &Resp, on: bool) {
    if !on {
        return;
    }
    let now = crate::vars::sc_api_time().0 as i64;
    for (k, v) in &r.headers {
        if k.eq_ignore_ascii_case("set-cookie") {
            http::store_cookie(jar, &r.url, v, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_files() {
        let d = data_rows("id,name\n1,\"a, \"\"b\"\"\"\n2,c\n").unwrap();
        assert_eq!(d.len(), 2);
        assert_eq!(d[0]["name"], "a, \"b\"");
        assert_eq!(d[1]["id"], "2");
        let j = data_rows(r#"[{"id": 1, "n": "x"}, {"id": 2}]"#).unwrap();
        assert_eq!((j[0]["id"].as_str(), j[0]["n"].as_str(), j.len()), ("1", "x", 2));
        assert!(data_rows("").is_err());
    }

    /// A tiny local HTTP server; the runner sends, checks and carries a variable on.
    #[test]
    fn local_run() {
        let Ok(l) = std::net::TcpListener::bind("127.0.0.1:0") else { return };
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for s in l.incoming().take(4).flatten() {
                let mut s = s;
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = if req.starts_with("GET /token") { r#"{"token":"t-123"}"#.to_string() } else { format!("{{\"echo\":\"{}\"}}", req.lines().find(|l| l.to_ascii_lowercase().starts_with("x-token:")).unwrap_or("").split(':').nth(1).unwrap_or("").trim()) };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: s=1; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        let base = format!("http://127.0.0.1:{port}");
        let r1 = Request { name: "token".into(), url: format!("{base}/token"), extracts: vec![Extract { on: true, var: "tok".into(), from: From::Json, path: "$.token".into(), scope: Scope::Environment }], ..Default::default() };
        let r2 = Request {
            name: "use".into(),
            url: format!("{base}/use"),
            headers: vec![Kv::new("X-Token", "{{tok}}")],
            checks: vec![Check { on: true, kind: CheckKind::Json, target: "echo".into(), op: 0, value: "t-123".into() }, Check { on: true, kind: CheckKind::Status, target: String::new(), op: 0, value: "200".into() }],
            ..Default::default()
        };
        let coll = Collection { name: "c".into(), items: vec![Node::Req(r1), Node::Req(r2)], ..Default::default() };
        let plan = Plan { coll, at: vec![], env: vec![], globals: vec![], cookies: vec![], iterations: 2, data: vec![], delay_ms: 0, stop_on_fail: false };
        let pr = Mutex::new(Progress::default());
        run(plan, &AtomicBool::new(false), &pr, &|| {});
        let p = pr.into_inner().unwrap();
        assert_eq!(p.rows.len(), 4, "{:?}", p.rows);
        assert!(p.rows.iter().all(Row::passed), "{:?}", p.rows);
        assert_eq!(p.sets[0], (Scope::Environment, "tok".into(), "t-123".into()));
        assert_eq!(p.cookies.len(), 1);
    }
}
