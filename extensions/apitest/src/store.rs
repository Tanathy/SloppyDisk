//! The workspace, kept whole in the app's encrypted vault: tokens, passwords and
//! API keys live in requests and variables, so none of it is stored readable.

use crate::model::Workspace;
use sc_base::json::{self, FromJson, ToJson};
use sc_api::tr;

pub enum Loaded {
    Ready(Workspace),
    Locked,
    Failed(String),
}

fn parse(text: &str) -> Loaded {
    match json::parse(text).map_err(|e| e.to_string()).and_then(|v| Workspace::from_json(&v)) {
        Ok(w) => Loaded::Ready(w),
        Err(e) => Loaded::Failed(format!("{}: {e}", tr("at_vault_damaged"))),
    }
}

pub fn load() -> Loaded {
    match sc_api::vault().read() {
        Ok(None) => Loaded::Ready(Workspace::default()),
        Ok(Some(t)) => parse(&t),
        Err(sc_api::VaultLocked) => Loaded::Locked,
    }
}

fn text(w: &Workspace) -> String {
    w.to_json().to_string()
}

pub fn save(w: &Workspace) -> Result<(), String> {
    sc_api::vault().write(&text(w)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn sample() -> Workspace {
        let kv = Kv { on: false, key: "k\"é\n".into(), value: "\u{1}\\/".into(), file: true, secret: true };
        let auth = Auth { kind: AuthKind::ApiKey, f: [("in".to_string(), "query".to_string()), ("key".into(), "X".into())].into() };
        let req = Request {
            name: "r".into(),
            params: vec![kv.clone()],
            body: Body { kind: BodyKind::GraphQl, raw_type: 3, form: vec![Kv::new("a", "b")], gql_query: "{x}".into(), ..Default::default() },
            auth: auth.clone(),
            checks: vec![Check { on: true, kind: CheckKind::Json, target: "$.a".into(), op: 2, value: "1".into() }],
            extracts: vec![Extract { on: true, var: "v".into(), from: From::Cookie, path: "p".into(), scope: Scope::Global }],
            ..Default::default()
        };
        let folder = Folder { name: "f".into(), items: vec![Node::Req(req.clone()), Node::Folder(Folder::default())], auth, docs: "d".into() };
        Workspace {
            collections: vec![Collection { name: "c".into(), items: vec![Node::Folder(folder)], vars: vec![kv.clone()], ..Default::default() }],
            envs: vec![Env { name: "e".into(), vars: vec![kv] }],
            active_env: Some(0),
            globals: Vec::new(),
            history: vec![HistoryEntry { when: "w".into(), status: 200, ms: u64::MAX, req }],
            cookies: [None, Some(-5)].map(|expires| Cookie { domain: "d".into(), sub: true, path: "/".into(), name: "n".into(), value: "v".into(), secure: false, http_only: true, expires }).into(),
        }
    }

    /// Workspaces saved by earlier versions stay readable.
    #[test]
    fn the_stored_form_does_not_change() {
        sc_net::testing::host();
        let stored = include_str!("workspace.json").trim_end();
        assert_eq!(text(&sample()), stored);
        let Loaded::Ready(w) = parse(stored) else { panic!() };
        assert_eq!(w, sample());
        assert!(matches!(parse("{\"envs\":[{\"vars\":1}]}"), Loaded::Failed(_)));
    }
}
