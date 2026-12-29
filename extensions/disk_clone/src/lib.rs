//! Native extension (sc_api): clones disks and partitions, to disks or virtual disk files.
//! A window of its own leads through it: source, target, layout, summary.

mod block;
mod clone;
mod device;
mod engine;
mod icons;
mod map;
mod plan;
mod running;
mod table;
mod used;
mod vdisk;
mod window;

use sc_api::{tr, Command, Ctx, Outcome, Plugin};
use std::path::{Path, PathBuf};
use vdisk::Format;

pub struct DiskClone;

sc_api::export!(DiskClone);

fn is_image(p: &Path) -> bool {
    p.extension().is_some_and(|e| Format::ALL.iter().any(|f| e.eq_ignore_ascii_case(f.extension()))) && p.is_file()
}

impl Plugin for DiskClone {
    fn id(&self) -> &'static str {
        "disk_clone"
    }
    fn name(&self) -> String {
        tr("dcl_name").into()
    }
    fn description(&self) -> String {
        tr("dcl_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "dcl_open", keys: "" }]
    }
    fn context_items(&self, targets: &[PathBuf]) -> Vec<usize> {
        if targets.len() == 1 && (device::is_root(&targets[0]) || is_image(&targets[0])) { vec![0] } else { Vec::new() }
    }
    fn take_outcome(&self) -> Option<Outcome> {
        running::outcome()
    }
    fn exit(&self) {
        running::exit();
    }
    fn run(&self, _: &str, ctx: &Ctx) -> Outcome {
        let at = ctx.file.or(ctx.selected.first().map(PathBuf::as_path)).filter(|p| is_image(p) || device::is_root(p));
        Outcome::Window(Box::new(window::View::open(at, ctx.other)))
    }
}
