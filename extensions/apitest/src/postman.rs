//! Postman Collection v2.1 and Environment files: import and export. Scripts
//! (pre-request / test) are not run here; on import they are kept in the docs so
//! nothing is silently lost.

use crate::model::*;
use sc_base::json::{self, Object, ToJson, Value};
use sc_base::json_object;

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn kvs(v: Option<&Value>) -> Vec<Kv> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|x| Kv {
                    on: !x.get("disabled").and_then(Value::as_bool).unwrap_or(false) && x.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                    key: s(x, "key"),
                    value: match x.get("value") {
                        Some(Value::String(t)) => t.clone(),
                        Some(Value::Null) | None => x.get("src").and_then(Value::as_str).unwrap_or("").to_string(),
                        Some(v) => v.to_string(),
                    },
                    file: s(x, "type") == "file",
                    secret: s(x, "type") == "secret",
                })
                .collect()
        })
        .unwrap_or_default()
}

fn auth_in(v: Option<&Value>) -> Auth {
    let Some(a) = v else { return Auth::default() };
    let t = s(a, "type");
    let kind = match t.as_str() {
        "noauth" => AuthKind::None,
        "basic" => AuthKind::Basic,
        "bearer" => AuthKind::Bearer,
        "apikey" => AuthKind::ApiKey,
        "digest" => AuthKind::Digest,
        "oauth1" => AuthKind::OAuth1,
        "oauth2" => AuthKind::OAuth2,
        "awsv4" => AuthKind::AwsV4,
        "hawk" => AuthKind::Hawk,
        "jwt" => AuthKind::Jwt,
        _ => return Auth::default(),
    };
    let mut f = std::collections::BTreeMap::new();
    for x in a.get(&t).and_then(Value::as_array).into_iter().flatten() {
        let v = match x.get("value") {
            Some(Value::String(t)) => t.clone(),
            Some(v) => v.to_string(),
            None => String::new(),
        };
        let k = s(x, "key");
        // Postman's names → ours, where they differ.
        let k = match (kind, k.as_str()) {
            (AuthKind::Bearer, "token") => "token".into(),
            (AuthKind::OAuth2, "grant_type") => "grant".into(),
            (AuthKind::OAuth2, "accessTokenUrl") => "tokenUrl".into(),
            (AuthKind::OAuth2, "headerPrefix") => "prefix".into(),
            (AuthKind::OAuth2, "client_authentication") => "clientAuth".into(),
            (AuthKind::Hawk, "authId") => "id".into(),
            (AuthKind::Hawk, "authKey") => "key".into(),
            (AuthKind::Jwt, "addTokenTo") => continue,
            _ => k,
        };
        f.insert(k, v);
    }
    if kind == AuthKind::OAuth2 {
        if let Some(g) = f.get_mut("grant") {
            *g = match g.as_str() {
                "client_credentials" | "password" | "refresh_token" => g.clone(),
                "password_credentials" => "password".into(),
                other => other.into(),
            };
        }
        if let Some(c) = f.get_mut("clientAuth") {
            *c = if c == "body" { "body".into() } else { "header".into() };
        }
    }
    Auth { kind, f }
}

fn auth_out(a: &Auth) -> Option<Value> {
    let t = match a.kind {
        AuthKind::Inherit => return None,
        AuthKind::None => "noauth",
        AuthKind::Basic => "basic",
        AuthKind::Bearer => "bearer",
        AuthKind::ApiKey => "apikey",
        AuthKind::Digest => "digest",
        AuthKind::OAuth1 => "oauth1",
        AuthKind::OAuth2 => "oauth2",
        AuthKind::AwsV4 => "awsv4",
        AuthKind::Hawk => "hawk",
        AuthKind::Jwt => "jwt",
    };
    let fields: Vec<Value> = a
        .f
        .iter()
        .map(|(k, v)| {
            let k = match (a.kind, k.as_str()) {
                (AuthKind::OAuth2, "grant") => "grant_type",
                (AuthKind::OAuth2, "tokenUrl") => "accessTokenUrl",
                (AuthKind::OAuth2, "prefix") => "headerPrefix",
                (AuthKind::OAuth2, "clientAuth") => "client_authentication",
                (AuthKind::Hawk, "id") => "authId",
                (AuthKind::Hawk, "key") => "authKey",
                (_, k) => k,
            };
            json_object! {"key": k, "value": v, "type": "string"}
        })
        .collect();
    let mut m = Object::default();
    m.insert("type".into(), t.to_json());
    if a.kind != AuthKind::None {
        m.insert(t.into(), Value::Array(fields));
    }
    Some(Value::Object(m))
}

fn scripts(ev: Option<&Value>) -> String {
    let mut out = String::new();
    for e in ev.and_then(Value::as_array).into_iter().flatten() {
        let exec = e["script"].get("exec").map(|x| match x {
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
            Value::String(s) => s.clone(),
            _ => String::new(),
        });
        if let Some(code) = exec.filter(|c| !c.trim().is_empty()) {
            out.push_str(&format!("\n\n[Postman {} script, not run here]\n{code}", s(e, "listen")));
        }
    }
    out
}

fn description(v: &Value) -> String {
    match v.get("description") {
        Some(Value::String(t)) => t.clone(),
        Some(o) => s(o, "content"),
        None => String::new(),
    }
}

fn request_in(name: &str, r: &Value, item: &Value) -> Request {
    // A request can also be a bare URL string.
    if let Value::String(u) = r {
        return Request { name: name.into(), url: u.clone(), ..Default::default() };
    }
    let url = match r.get("url") {
        Some(Value::String(u)) => u.clone(),
        Some(u) => s(u, "raw"),
        None => String::new(),
    };
    // Keep the query in the URL (Postman's raw form); our params are extra ones.
    let mut req = Request { name: name.into(), method: if s(r, "method").is_empty() { "GET".into() } else { s(r, "method") }, url, headers: kvs(r.get("header")), auth: auth_in(r.get("auth")), ..Default::default() };
    if let Some(b) = r.get("body") {
        let mode = s(b, "mode");
        req.body = match mode.as_str() {
            "raw" => {
                let lang = b["options"]["raw"]["language"].as_str().unwrap_or("text");
                let raw_type = match lang {
                    "json" => 1,
                    "xml" => 2,
                    "html" => 3,
                    "javascript" => 4,
                    _ => 0,
                };
                Body { kind: BodyKind::Raw, raw: s(b, "raw"), raw_type, ..Default::default() }
            }
            "urlencoded" => Body { kind: BodyKind::Urlencoded, urlencoded: kvs(b.get("urlencoded")), ..Default::default() },
            "formdata" => Body { kind: BodyKind::FormData, form: kvs(b.get("formdata")), ..Default::default() },
            "file" => Body { kind: BodyKind::Binary, file: b["file"]["src"].as_str().unwrap_or("").into(), ..Default::default() },
            "graphql" => Body { kind: BodyKind::GraphQl, gql_query: b["graphql"]["query"].as_str().unwrap_or("").into(), gql_vars: b["graphql"]["variables"].as_str().unwrap_or("").into(), ..Default::default() },
            _ => Body::default(),
        };
        // A raw JSON body may come without a Content-Type header; prepare adds it.
    }
    req.docs = format!("{}{}", description(r), scripts(item.get("event")));
    req
}

fn items_in(v: Option<&Value>) -> Vec<Node> {
    let mut out = Vec::new();
    for it in v.and_then(Value::as_array).into_iter().flatten() {
        let name = s(it, "name");
        if let Some(sub) = it.get("item") {
            out.push(Node::Folder(Folder { name, items: items_in(Some(sub)), auth: auth_in(it.get("auth")), docs: format!("{}{}", description(it), scripts(it.get("event"))) }));
        } else if let Some(r) = it.get("request") {
            out.push(Node::Req(request_in(&name, r, it)));
        }
    }
    out
}

pub enum Imported {
    Collection(Collection),
    Env(Env),
}

/// Detects the kind of file and reads it.
pub fn import(text: &str) -> Result<Imported, String> {
    let v = json::parse(text).map_err(|e| format!("JSON: {e}"))?;
    if let Some(info) = v.get("info") {
        let schema = s(info, "schema");
        if !schema.is_empty() && !schema.contains("v2.") {
            return Err(format!("Unsupported collection schema: {schema}"));
        }
        return Ok(Imported::Collection(Collection { name: s(info, "name"), items: items_in(v.get("item")), vars: kvs(v.get("variable")), auth: auth_in(v.get("auth")), docs: format!("{}{}", description(info), scripts(v.get("event"))) }));
    }
    if v.get("values").is_some() {
        return Ok(Imported::Env(Env { name: s(&v, "name"), vars: kvs(v.get("values")) }));
    }
    Err("Not a Postman collection (v2.x) or environment".into())
}

fn kvs_out(v: &[Kv]) -> Value {
    Value::Array(
        v.iter()
            .map(|k| {
                let mut o = json_object! {"key": k.key, "value": k.value};
                if !k.on {
                    o["disabled"] = true.to_json();
                }
                if k.file {
                    o = json_object! {"key": k.key, "src": k.value, "type": "file"};
                }
                o
            })
            .collect(),
    )
}

fn request_out(r: &Request) -> Value {
    let mut url_raw = r.url.clone();
    // Our extra params go into the exported raw URL.
    for k in enabled(&r.params) {
        url_raw.push(if url_raw.contains('?') { '&' } else { '?' });
        url_raw.push_str(&format!("{}={}", k.key, k.value));
    }
    let mut o = json_object! {"method": r.method, "header": kvs_out(&r.headers), "url": json_object! {"raw": url_raw}};
    let b = &r.body;
    let body = match b.kind {
        BodyKind::None => None,
        BodyKind::Raw => {
            let lang = ["text", "json", "xml", "html", "javascript"].get(b.raw_type).copied().unwrap_or("text");
            Some(json_object! {"mode": "raw", "raw": b.raw, "options": json_object! {"raw": json_object! {"language": lang}}})
        }
        BodyKind::Urlencoded => Some(json_object! {"mode": "urlencoded", "urlencoded": kvs_out(&b.urlencoded)}),
        BodyKind::FormData => Some(json_object! {"mode": "formdata", "formdata": kvs_out(&b.form)}),
        BodyKind::Binary => Some(json_object! {"mode": "file", "file": json_object! {"src": b.file}}),
        BodyKind::GraphQl => Some(json_object! {"mode": "graphql", "graphql": json_object! {"query": b.gql_query, "variables": b.gql_vars}}),
    };
    if let Some(b) = body {
        o["body"] = b;
    }
    if let Some(a) = auth_out(&r.auth) {
        o["auth"] = a;
    }
    if !r.docs.is_empty() {
        o["description"] = r.docs.to_json();
    }
    o
}

fn items_out(items: &[Node]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|n| match n {
                Node::Folder(f) => {
                    let mut o = json_object! {"name": f.name, "item": items_out(&f.items)};
                    if let Some(a) = auth_out(&f.auth) {
                        o["auth"] = a;
                    }
                    o
                }
                Node::Req(r) => json_object! {"name": r.name, "request": request_out(r)},
            })
            .collect(),
    )
}

pub fn export_collection(c: &Collection) -> String {
    let mut o = json_object! {
        "info": json_object! {"name": c.name, "_postman_id": crate::vars::uuid(), "description": c.docs, "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
        "item": items_out(&c.items),
        "variable": kvs_out(&c.vars),
    };
    if let Some(a) = auth_out(&c.auth) {
        o["auth"] = a;
    }
    o.pretty()
}

pub fn export_env(e: &Env) -> String {
    let values: Vec<Value> = e.vars.iter().map(|k| json_object! {"key": k.key, "value": k.value, "enabled": k.on, "type": if k.secret { "secret" } else { "default" }}).collect();
    json_object! {"id": crate::vars::uuid(), "name": e.name, "values": values, "_postman_variable_scope": "environment"}.pretty()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "info": {"name": "Demo", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
      "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{tok}}", "type": "string"}]},
      "variable": [{"key": "base", "value": "https://x.io"}],
      "item": [
        {"name": "Users", "item": [
          {"name": "List", "event": [{"listen": "test", "script": {"exec": ["pm.test('ok')"]}}],
           "request": {"method": "GET", "header": [{"key": "Accept", "value": "application/json"}, {"key": "X-Off", "value": "1", "disabled": true}],
                       "url": {"raw": "{{base}}/users?page=2", "host": ["{{base}}"], "path": ["users"]}}},
          {"name": "Create", "request": {"method": "POST", "url": "{{base}}/users",
            "body": {"mode": "raw", "raw": "{\"n\":1}", "options": {"raw": {"language": "json"}}},
            "auth": {"type": "basic", "basic": [{"key": "username", "value": "u"}, {"key": "password", "value": "p"}]}}}
        ]},
        {"name": "Form", "request": {"method": "POST", "url": "{{base}}/f", "body": {"mode": "formdata", "formdata": [{"key": "a", "value": "1", "type": "text"}, {"key": "f", "src": "C:/x.bin", "type": "file"}]}}}
      ]
    }"#;

    #[test]
    fn round_trip() {
        let Imported::Collection(c) = import(SAMPLE).unwrap() else { panic!() };
        assert_eq!(c.name, "Demo");
        assert_eq!(c.auth.kind, AuthKind::Bearer);
        assert_eq!(c.vars[0].value, "https://x.io");
        let Node::Folder(users) = &c.items[0] else { panic!() };
        let Node::Req(list) = &users.items[0] else { panic!() };
        assert_eq!(list.url, "{{base}}/users?page=2");
        assert!(!list.headers[1].on);
        assert!(list.docs.contains("pm.test"));
        let Node::Req(create) = &users.items[1] else { panic!() };
        assert_eq!((create.body.kind, create.body.raw_type, create.auth.kind), (BodyKind::Raw, 1, AuthKind::Basic));
        let Node::Req(f) = &c.items[1] else { panic!() };
        assert!(f.body.form[1].file && f.body.form[1].value == "C:/x.bin");
        let Imported::Collection(again) = import(&export_collection(&c)).unwrap() else { panic!() };
        assert_eq!(again.items.len(), 2);
        let Node::Folder(u2) = &again.items[0] else { panic!() };
        let Node::Req(c2) = &u2.items[1] else { panic!() };
        assert_eq!((c2.body.raw.as_str(), c2.auth.get("username")), ("{\"n\":1}", "u"));
        let env = Env { name: "dev".into(), vars: vec![Kv::new("k", "v")] };
        let Imported::Env(e2) = import(&export_env(&env)).unwrap() else { panic!() };
        assert_eq!(e2, env);
        assert!(import("{}").is_err());
    }
}
