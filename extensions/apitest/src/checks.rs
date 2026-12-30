//! Click-built tests and variable extraction (instead of scripts).

use crate::http::Resp;
use crate::model::{Check, CheckKind, Extract, From, OPS};
use sc_base::json::{self, Value};

/// `$.a.b[0]["c d"]`, `a.b.0`, `items[*].id` → the matching values.
pub fn json_path<'a>(root: &'a Value, path: &str) -> Vec<&'a Value> {
    let p = path.trim();
    let p = p.strip_prefix('$').unwrap_or(p);
    let mut steps: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = p.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '.' => {
                if !cur.is_empty() {
                    steps.push(std::mem::take(&mut cur));
                }
            }
            '[' => {
                if !cur.is_empty() {
                    steps.push(std::mem::take(&mut cur));
                }
                let mut inner = String::new();
                for d in chars.by_ref() {
                    if d == ']' {
                        break;
                    }
                    inner.push(d);
                }
                steps.push(inner.trim().trim_matches(['"', '\'']).to_string());
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        steps.push(cur);
    }
    let mut at: Vec<&Value> = vec![root];
    for s in &steps {
        let mut next = Vec::new();
        for v in at {
            match (s.as_str(), v) {
                ("*", Value::Array(a)) => next.extend(a.iter()),
                ("*", Value::Object(o)) => next.extend(o.iter().map(|m| m.1)),
                (k, Value::Array(a)) => {
                    if let Ok(i) = k.parse::<i64>() {
                        let i = if i < 0 { a.len() as i64 + i } else { i };
                        if let Some(x) = usize::try_from(i).ok().and_then(|i| a.get(i)) {
                            next.push(x);
                        }
                    }
                }
                (k, Value::Object(o)) => {
                    if let Some(x) = o.get(k) {
                        next.push(x);
                    }
                }
                _ => {}
            }
        }
        at = next;
    }
    at
}

/// A JSON value as plain text (strings without quotes).
pub fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn compare(actual: Option<&str>, op: &str, want: &str) -> bool {
    let num = |s: &str| s.trim().parse::<f64>().ok();
    match (op, actual) {
        ("exists", a) => a.is_some(),
        ("not exists", a) => a.is_none(),
        (_, None) => false,
        ("equals", Some(a)) => a == want || num(a).zip(num(want)).is_some_and(|(x, y)| x == y),
        ("not equals", Some(a)) => !(a == want || num(a).zip(num(want)).is_some_and(|(x, y)| x == y)),
        ("contains", Some(a)) => a.contains(want),
        ("not contains", Some(a)) => !a.contains(want),
        ("less than", Some(a)) => num(a).zip(num(want)).is_some_and(|(x, y)| x < y),
        ("greater than", Some(a)) => num(a).zip(num(want)).is_some_and(|(x, y)| x > y),
        _ => false,
    }
}

/// (passed, description with the actual value).
pub fn run(c: &Check, r: &Resp, want: &str, target: &str) -> (bool, String) {
    let op = OPS.get(c.op).copied().unwrap_or("equals");
    let json = || json::parse_bytes(&r.body).ok();
    let (what, actual): (String, Option<String>) = match c.kind {
        CheckKind::Status => ("status".into(), Some(r.status.to_string())),
        CheckKind::Time => ("time".into(), Some(r.ms.to_string())),
        CheckKind::Header => (format!("header {target}"), r.header(target).map(str::to_string)),
        CheckKind::Body => ("body".into(), Some(r.text())),
        CheckKind::Json => {
            let j = json();
            let Some(j) = j else { return (false, format!("{target}: body is not JSON")) };
            let hits = json_path(&j, target);
            if op == "matches type" {
                let t = hits.first().map(|v| type_name(v)).unwrap_or("missing");
                return (t == want.trim(), format!("{target} is {t}, expected {}", want.trim()));
            }
            (target.to_string(), hits.first().map(|v| plain(v)))
        }
    };
    let ok = compare(actual.as_deref(), op, want);
    let shown = actual.map(|a| if a.chars().count() > 80 { format!("{}…", a.chars().take(80).collect::<String>()) } else { a }).unwrap_or_else(|| "(missing)".into());
    let tail = if matches!(op, "exists" | "not exists") { String::new() } else { format!(" {want}") };
    (ok, format!("{what} {op}{tail} — actual: {shown}"))
}

/// The value an extraction takes from the response.
pub fn extract(e: &Extract, r: &Resp, path: &str) -> Option<String> {
    match e.from {
        From::Status => Some(r.status.to_string()),
        From::Body => Some(r.text()),
        From::Header => r.header(path).map(str::to_string),
        From::Cookie => r.headers.iter().filter(|h| h.0.eq_ignore_ascii_case("set-cookie")).filter_map(|h| h.1.split(';').next()?.split_once('=')).find(|(k, _)| k.trim() == path.trim()).map(|(_, v)| v.trim().to_string()),
        From::Json => {
            let j = json::parse_bytes(&r.body).ok()?;
            json_path(&j, path).first().map(|v| plain(v))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_base::json::ToJson;

    fn resp(body: &str) -> Resp {
        Resp { status: 201, ms: 50, headers: vec![("Content-Type".into(), "application/json".into()), ("Set-Cookie".into(), "sid=abc; Path=/".into())], body: body.as_bytes().to_vec(), ..Default::default() }
    }

    #[test]
    fn paths_and_checks() {
        let j = json::parse(r#"{"a":{"b":[{"c":1},{"c":2}]},"x y":"s"}"#).unwrap();
        assert_eq!(json_path(&j, "$.a.b[1].c")[0], &2u32.to_json());
        assert_eq!(json_path(&j, "a.b.0.c")[0], &1u32.to_json());
        assert_eq!(json_path(&j, "a.b[-1].c")[0], &2u32.to_json());
        assert_eq!(json_path(&j, "$['x y']")[0], &"s".to_json());
        assert_eq!(json_path(&j, "a.b[*].c").len(), 2);
        let r = resp(r#"{"id": 7, "name": "n", "tags": []}"#);
        let c = |kind, target: &str, op: &str, value: &str| Check { on: true, kind, target: target.into(), op: OPS.iter().position(|o| *o == op).unwrap(), value: value.into() };
        let t = |ch: Check| run(&ch, &r, &ch.value, &ch.target).0;
        assert!(t(c(CheckKind::Status, "", "equals", "201")));
        assert!(t(c(CheckKind::Time, "", "less than", "200")));
        assert!(t(c(CheckKind::Header, "content-type", "contains", "json")));
        assert!(t(c(CheckKind::Json, "$.id", "equals", "7.0")));
        assert!(t(c(CheckKind::Json, "$.tags", "matches type", "array")));
        assert!(t(c(CheckKind::Json, "$.nope", "not exists", "")));
        assert!(!t(c(CheckKind::Json, "$.name", "equals", "m")));
        let e = Extract { on: true, var: "v".into(), from: From::Cookie, path: "sid".into(), ..Default::default() };
        assert_eq!(extract(&e, &r, "sid").as_deref(), Some("abc"));
        let e = Extract { from: From::Json, ..e };
        assert_eq!(extract(&e, &r, "name").as_deref(), Some("n"));
    }
}
