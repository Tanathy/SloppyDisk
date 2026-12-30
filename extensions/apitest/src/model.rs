//! What is stored: requests, collections with folders, environments, globals,
//! history and cookies. All of it goes into the app's encrypted vault.

use sc_base::json::{self, FromJson, ToJson};
use sc_base::{json_names, json_object, json_struct};
use std::collections::BTreeMap;

pub const METHODS: [&str; 9] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE", "CONNECT"];

/// One row of a key–value table (params, headers, form fields, variables).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kv {
    pub on: bool,
    pub key: String,
    pub value: String,
    /// form-data: `value` is a file path.
    pub file: bool,
    /// Variables: hide the value on screen (still stored encrypted like the rest).
    pub secret: bool,
}
json_struct!(Kv { on, key, value, file, secret });

impl Kv {
    pub fn new(k: &str, v: &str) -> Kv {
        Kv { on: true, key: k.into(), value: v.into(), file: false, secret: false }
    }
}

pub fn enabled(v: &[Kv]) -> impl Iterator<Item = &Kv> {
    v.iter().filter(|k| k.on && !k.key.trim().is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BodyKind {
    #[default]
    None,
    FormData,
    Urlencoded,
    Raw,
    Binary,
    GraphQl,
}
json_names!(BodyKind { None, FormData, Urlencoded, Raw, Binary, GraphQl });

pub const BODY_KINDS: [(BodyKind, &str); 6] = [(BodyKind::None, "none"), (BodyKind::FormData, "form-data"), (BodyKind::Urlencoded, "x-www-form-urlencoded"), (BodyKind::Raw, "raw"), (BodyKind::Binary, "binary"), (BodyKind::GraphQl, "GraphQL")];

/// Raw body languages and the Content-Type each implies.
pub const RAW_TYPES: [(&str, &str); 5] = [("Text", "text/plain"), ("JSON", "application/json"), ("XML", "application/xml"), ("HTML", "text/html"), ("JavaScript", "application/javascript")];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Body {
    pub kind: BodyKind,
    pub raw: String,
    /// Index into RAW_TYPES.
    pub raw_type: usize,
    pub form: Vec<Kv>,
    pub urlencoded: Vec<Kv>,
    pub file: String,
    pub gql_query: String,
    pub gql_vars: String,
}
json_struct!(Body { kind, raw, raw_type, form, urlencoded, file, gql_query, gql_vars });

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AuthKind {
    /// From the folder or collection above.
    #[default]
    Inherit,
    None,
    Basic,
    Bearer,
    ApiKey,
    Digest,
    OAuth1,
    OAuth2,
    AwsV4,
    Hawk,
    Jwt,
}
json_names!(AuthKind { Inherit, None, Basic, Bearer, ApiKey, Digest, OAuth1, OAuth2, AwsV4, Hawk, Jwt });

pub const AUTH_KINDS: [(AuthKind, &str); 11] = [
    (AuthKind::Inherit, "at_auth_inherit_name"),
    (AuthKind::None, "at_auth_none_name"),
    (AuthKind::Basic, "Basic"),
    (AuthKind::Bearer, "Bearer token"),
    (AuthKind::ApiKey, "API key"),
    (AuthKind::Digest, "Digest"),
    (AuthKind::OAuth1, "OAuth 1.0"),
    (AuthKind::OAuth2, "OAuth 2.0"),
    (AuthKind::AwsV4, "AWS Signature v4"),
    (AuthKind::Hawk, "Hawk"),
    (AuthKind::Jwt, "JWT bearer (HMAC)"),
];

/// One field of an auth scheme: stored key, label (i18n key), default, secret,
/// and the allowed values (a dropdown) when it is a choice.
pub struct AuthField {
    pub key: &'static str,
    pub label: &'static str,
    pub default: &'static str,
    pub secret: bool,
    pub choices: &'static [&'static str],
}

const fn fld(key: &'static str, label: &'static str, default: &'static str, secret: bool, choices: &'static [&'static str]) -> AuthField {
    AuthField { key, label, default, secret, choices }
}

pub fn auth_fields(k: AuthKind) -> &'static [AuthField] {
    const NONE: &[&str] = &[];
    match k {
        AuthKind::Inherit | AuthKind::None => &[],
        AuthKind::Basic | AuthKind::Digest => const { &[fld("username", "at_f_username", "", false, NONE), fld("password", "at_f_password", "", true, NONE)] },
        AuthKind::Bearer => const { &[fld("token", "at_f_token", "", true, NONE)] },
        AuthKind::ApiKey => const { &[fld("key", "at_f_key", "X-API-Key", false, NONE), fld("value", "at_f_value", "", true, NONE), fld("in", "at_f_in", "header", false, &["header", "query"])] },
        AuthKind::OAuth1 => const {
            &[
            fld("consumerKey", "at_f_consumer_key", "", false, NONE),
            fld("consumerSecret", "at_f_consumer_secret", "", true, NONE),
            fld("token", "at_f_access_token", "", false, NONE),
            fld("tokenSecret", "at_f_token_secret", "", true, NONE),
            fld("signatureMethod", "at_f_signature", "HMAC-SHA1", false, &["HMAC-SHA1", "HMAC-SHA256", "PLAINTEXT"]),
            fld("realm", "at_f_realm", "", false, NONE),
        ] },
        AuthKind::OAuth2 => const {
            &[
            fld("grant", "at_f_grant", "authorization_code", false, &["authorization_code", "client_credentials", "password", "refresh_token"]),
            fld("authUrl", "at_f_auth_url", "", false, NONE),
            fld("redirectUri", "at_f_callback", "http://127.0.0.1:53682/callback", false, NONE),
            fld("tokenUrl", "at_f_token_url", "", false, NONE),
            fld("clientId", "at_f_client_id", "", false, NONE),
            fld("clientSecret", "at_f_client_secret", "", true, NONE),
            fld("username", "at_f_username", "", false, NONE),
            fld("password", "at_f_password", "", true, NONE),
            fld("scope", "at_f_scope", "", false, NONE),
            fld("audience", "at_f_audience", "", false, NONE),
            fld("clientAuth", "at_f_client_auth", "header", false, &["header", "body"]),
            fld("accessToken", "at_f_access_token", "", true, NONE),
            fld("refreshToken", "at_f_refresh_token", "", true, NONE),
            fld("prefix", "at_f_prefix", "Bearer", false, NONE),
        ] },
        AuthKind::AwsV4 => const {
            &[
            fld("accessKey", "at_f_access_key", "", false, NONE),
            fld("secretKey", "at_f_secret_key", "", true, NONE),
            fld("region", "at_f_region", "us-east-1", false, NONE),
            fld("service", "at_f_service", "execute-api", false, NONE),
            fld("sessionToken", "at_f_session_token", "", true, NONE),
        ] },
        AuthKind::Hawk => const { &[fld("id", "at_f_hawk_id", "", false, NONE), fld("key", "at_f_hawk_key", "", true, NONE), fld("algorithm", "at_f_algorithm", "sha256", false, &["sha256", "sha1"]), fld("ext", "at_f_ext", "", false, NONE)] },
        AuthKind::Jwt => const {
            &[
            fld("algorithm", "at_f_algorithm", "HS256", false, &["HS256", "HS384", "HS512"]),
            fld("secret", "at_f_secret", "", true, NONE),
            fld("payload", "at_f_payload", "{\"sub\": \"test\"}", false, NONE),
            fld("header", "at_f_jwt_header", "{}", false, NONE),
            fld("prefix", "at_f_prefix", "Bearer", false, NONE),
        ] },
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Auth {
    pub kind: AuthKind,
    pub f: BTreeMap<String, String>,
}
json_struct!(Auth { kind, f });

impl Auth {
    pub fn get(&self, k: &str) -> &str {
        self.f.get(k).map(String::as_str).filter(|v| !v.is_empty()).unwrap_or_else(|| auth_fields(self.kind).iter().find(|f| f.key == k).map(|f| f.default).unwrap_or(""))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CheckKind {
    #[default]
    Status,
    Time,
    Header,
    Body,
    Json,
}
json_names!(CheckKind { Status, Time, Header, Body, Json });

pub const CHECK_KINDS: [(CheckKind, &str); 5] = [(CheckKind::Status, "at_ck_status"), (CheckKind::Time, "at_ck_time"), (CheckKind::Header, "at_ck_header"), (CheckKind::Body, "at_ck_body"), (CheckKind::Json, "at_ck_json")];

pub const OPS: [&str; 9] = ["equals", "not equals", "contains", "not contains", "less than", "greater than", "exists", "not exists", "matches type"];
/// i18n keys of OPS, in the same order.
pub const OP_LABELS: [&str; 9] = ["at_op_eq", "at_op_ne", "at_op_contains", "at_op_not_contains", "at_op_lt", "at_op_gt", "at_op_exists", "at_op_not_exists", "at_op_type"];

/// A click-built test: `kind`, `target` (header name / JSON path), `op`, `value`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Check {
    pub on: bool,
    pub kind: CheckKind,
    pub target: String,
    pub op: usize,
    pub value: String,
}
json_struct!(Check { on, kind, target, op, value });

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum From {
    #[default]
    Json,
    Header,
    Cookie,
    Status,
    Body,
}
json_names!(From { Json, Header, Cookie, Status, Body });

pub const FROMS: [(From, &str); 5] = [(From::Json, "at_ck_json"), (From::Header, "at_ck_header"), (From::Cookie, "at_from_cookie"), (From::Status, "at_ck_status"), (From::Body, "at_from_body")];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Environment,
    Collection,
    Global,
}
json_names!(Scope { Environment, Collection, Global });

/// Saves part of the response into a variable (instead of a script).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extract {
    pub on: bool,
    pub var: String,
    pub from: From,
    pub path: String,
    pub scope: Scope,
}
json_struct!(Extract { on, var, from, path, scope });

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub follow: bool,
    pub max_redirects: u32,
    pub verify: bool,
    pub timeout_ms: u64,
    /// Stop reading a body after this many bytes (0 = no limit).
    pub max_body: u64,
    pub cookies: bool,
}
json_struct!(Settings { follow, max_redirects, verify, timeout_ms, max_body, cookies });

impl Default for Settings {
    fn default() -> Self {
        Settings { follow: true, max_redirects: 10, verify: true, timeout_ms: 30_000, max_body: 0, cookies: true }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub name: String,
    pub method: String,
    pub url: String,
    pub params: Vec<Kv>,
    pub headers: Vec<Kv>,
    pub body: Body,
    pub auth: Auth,
    pub checks: Vec<Check>,
    pub extracts: Vec<Extract>,
    pub settings: Settings,
    pub docs: String,
}
json_struct!(Request { name, method, url, params, headers, body, auth, checks, extracts, settings, docs });

impl Default for Request {
    fn default() -> Self {
        Request {
            name: "New request".into(),
            method: "GET".into(),
            url: String::new(),
            params: Vec::new(),
            headers: Vec::new(),
            body: Body::default(),
            auth: Auth::default(),
            checks: Vec::new(),
            extracts: Vec::new(),
            settings: Settings::default(),
            docs: String::new(),
        }
    }
}

// Requests outnumber folders, so boxing the big variant would not save memory.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Folder(Folder),
    Req(Request),
}

impl ToJson for Node {
    fn to_json(&self) -> json::Value {
        match self {
            Node::Folder(f) => json_object! {"Folder": f},
            Node::Req(r) => json_object! {"Req": r},
        }
    }
}

impl FromJson for Node {
    fn from_json(v: &json::Value) -> Result<Node, String> {
        if let Some(f) = v.get("Folder") {
            return Folder::from_json(f).map(Node::Folder);
        }
        Request::from_json(v.get("Req").ok_or("expected a folder or a request")?).map(Node::Req)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folder {
    pub name: String,
    pub items: Vec<Node>,
    pub auth: Auth,
    pub docs: String,
}
json_struct!(Folder { name, items, auth, docs });

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Collection {
    pub name: String,
    pub items: Vec<Node>,
    pub vars: Vec<Kv>,
    pub auth: Auth,
    pub docs: String,
}
json_struct!(Collection { name, items, vars, auth, docs });

/// A path into a collection: collection index, then item indexes down the folders.
pub type Path = Vec<usize>;

impl Collection {
    pub fn node(&self, at: &[usize]) -> Option<&Node> {
        let (first, rest) = at.split_first()?;
        let mut n = self.items.get(*first)?;
        for i in rest {
            n = match n {
                Node::Folder(f) => f.items.get(*i)?,
                Node::Req(_) => return None,
            };
        }
        Some(n)
    }

    pub fn node_mut(&mut self, at: &[usize]) -> Option<&mut Node> {
        let (first, rest) = at.split_first()?;
        let mut n = self.items.get_mut(*first)?;
        for i in rest {
            n = match n {
                Node::Folder(f) => f.items.get_mut(*i)?,
                Node::Req(_) => return None,
            };
        }
        Some(n)
    }

    /// The list a node at `at` sits in (`at` without its last index).
    pub fn list_mut(&mut self, parent: &[usize]) -> Option<&mut Vec<Node>> {
        if parent.is_empty() {
            return Some(&mut self.items);
        }
        match self.node_mut(parent)? {
            Node::Folder(f) => Some(&mut f.items),
            Node::Req(_) => None,
        }
    }

    /// The auth that applies at `at`: the nearest non-inherit one going up.
    pub fn auth_for(&self, at: &[usize], own: &Auth) -> Auth {
        if own.kind != AuthKind::Inherit {
            return own.clone();
        }
        for n in (0..at.len()).rev() {
            if let Some(Node::Folder(f)) = self.node(&at[..n]) {
                if f.auth.kind != AuthKind::Inherit {
                    return f.auth.clone();
                }
            }
        }
        if self.auth.kind != AuthKind::Inherit {
            return self.auth.clone();
        }
        Auth { kind: AuthKind::None, f: BTreeMap::new() }
    }

    /// Every request below `at` (all of them for an empty path), in order.
    pub fn requests(&self, at: &[usize]) -> Vec<Path> {
        fn walk(items: &[Node], base: &mut Path, out: &mut Vec<Path>) {
            for (i, n) in items.iter().enumerate() {
                base.push(i);
                match n {
                    Node::Req(_) => out.push(base.clone()),
                    Node::Folder(f) => walk(&f.items, base, out),
                }
                base.pop();
            }
        }
        let mut out = Vec::new();
        let mut base = at.to_vec();
        match if at.is_empty() { None } else { self.node(at) } {
            None if at.is_empty() => walk(&self.items, &mut base, &mut out),
            Some(Node::Folder(f)) => walk(&f.items, &mut base, &mut out),
            Some(Node::Req(_)) => out.push(base),
            None => {}
        }
        out
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Env {
    pub name: String,
    pub vars: Vec<Kv>,
}
json_struct!(Env { name, vars });

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cookie {
    pub domain: String,
    /// Domain cookie (also for subdomains) or host-only.
    pub sub: bool,
    pub path: String,
    pub name: String,
    pub value: String,
    pub secure: bool,
    pub http_only: bool,
    /// Unix seconds; None = session cookie.
    pub expires: Option<i64>,
}
json_struct!(Cookie { domain, sub, path, name, value, secure, http_only, expires });

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryEntry {
    pub when: String,
    pub status: u16,
    pub ms: u64,
    pub req: Request,
}
json_struct!(HistoryEntry { when, status, ms, req });

pub const HISTORY_MAX: usize = 200;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workspace {
    pub collections: Vec<Collection>,
    pub envs: Vec<Env>,
    pub active_env: Option<usize>,
    pub globals: Vec<Kv>,
    pub history: Vec<HistoryEntry>,
    pub cookies: Vec<Cookie>,
}
json_struct!(Workspace { collections, envs, active_env, globals, history, cookies });
