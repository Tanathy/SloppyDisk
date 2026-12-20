//! The workspace, kept whole in the app's encrypted vault: tokens, passwords and
//! API keys live in requests and variables, so none of it is stored readable.

use crate::model::Workspace;
use sc_api::tr;

pub enum Loaded {
    Ready(Workspace),
    Locked,
    Failed(String),
}

fn parse(text: &str) -> Loaded {
    match serde_json::from_str(text) {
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

/// The serialized form (compared to skip writes when nothing changed).
pub fn text(w: &Workspace) -> String {
    serde_json::to_string(w).unwrap_or_default()
}

pub fn save(text: &str) -> Result<(), String> {
    sc_api::vault().write(text).map_err(|e| e.to_string())
}
