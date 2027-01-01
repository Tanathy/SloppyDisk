//! Native extension (sc_api): comparison of two files. Texts line by line, editable; anything
//! else byte by byte.

mod bytes;
mod diff;
mod pair;
mod text;
mod view;

use sc_api::{tr, Command, Ctx, Outcome, Plugin};
use std::path::PathBuf;

pub struct FileCompare;

sc_api::export!(FileCompare);

/// The two files: both marked ones, or one and its namesake in the other panel.
fn files(ctx: &Ctx) -> [PathBuf; 2] {
    let of = |k: usize| ctx.selected.get(k).cloned();
    match (of(0), of(1)) {
        (Some(a), Some(b)) => [a, b],
        (Some(a), None) if a.is_file() => {
            let b = a.file_name().map(|n| ctx.other.join(n)).filter(|b| *b != a && b.is_file());
            [a, b.unwrap_or_default()]
        }
        _ => Default::default(),
    }
}

impl Plugin for FileCompare {
    fn id(&self) -> &'static str {
        "file_compare"
    }
    fn name(&self) -> String {
        tr("fc_name").into()
    }
    fn description(&self) -> String {
        tr("fc_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "fc_open", keys: "" }]
    }
    fn run(&self, _cmd: &str, ctx: &Ctx) -> Outcome {
        Outcome::Window(Box::new(view::View::open(files(ctx), [ctx.dir.into(), ctx.other.into()])))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_language_has_every_text() {
        sc_net::testing::texts_match(env!("CARGO_MANIFEST_DIR"), "fc_", &["fc_ui_"]);
    }
}
