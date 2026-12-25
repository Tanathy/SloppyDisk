//! Extension: network browser. A "Net" button in the drive bar opens a virtual
//! folder with the mapped drives, the network locations (Explorer's "Network
//! Shortcuts") and the computers seen on the network; a computer opens to its
//! shares.

#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(not(windows), path = "linux.rs")]
mod system;

use sc_api::{tr, Command, Ctx, Outcome, Plugin, VEntry};
use std::path::{Path, PathBuf};

/// The virtual root folder.
pub const ROOT: &str = "net:";

pub struct Network;

sc_api::export!(Network);

impl Plugin for Network {
    fn id(&self) -> &'static str {
        "network"
    }
    fn name(&self) -> String {
        tr("net_name").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "net_open", keys: "" }]
    }
    fn run(&self, _cmd: &str, _ctx: &Ctx) -> Outcome {
        Outcome::Navigate(PathBuf::from(ROOT))
    }
    fn description(&self) -> String {
        tr("net_desc").into()
    }
    fn roots(&self) -> Vec<(String, PathBuf)> {
        vec![(tr("net_root_label").into(), PathBuf::from(ROOT))]
    }
    fn list(&self, path: &Path) -> Option<std::io::Result<Vec<VEntry>>> {
        system::list(path)
    }
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        system::parent(path)
    }
    fn enter(&self, path: &Path) {
        system::enter(path)
    }
    fn take_outcome(&self) -> Option<Outcome> {
        system::take_outcome()
    }
}
