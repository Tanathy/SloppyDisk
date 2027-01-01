//! Native extension (sc_api): folder synchronization. Compares two folder trees, tells what
//! differs and copies or removes files until both sides are the same.

mod compare;
mod settings;
mod view;

use sc_api::{tr, Command, Ctx, Outcome, Plugin};

pub struct FolderSync;

sc_api::export!(FolderSync);

impl Plugin for FolderSync {
    fn id(&self) -> &'static str {
        "folder_sync"
    }
    fn name(&self) -> String {
        tr("fs_name").into()
    }
    fn description(&self) -> String {
        tr("fs_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "fs_open", keys: "" }]
    }
    fn run(&self, _cmd: &str, ctx: &Ctx) -> Outcome {
        Outcome::Window(Box::new(view::View::open(ctx.dir, ctx.other)))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_language_has_every_text() {
        sc_net::testing::texts_match(env!("CARGO_MANIFEST_DIR"), "fs_", &["fs_ui_"]);
    }
}
