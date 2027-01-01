//! Native extension (sc_api): checksum files, made and checked.

mod list;
mod sums;
mod view;

use sc_api::{tr, Command, Ctx, Outcome, Plugin};

pub struct Checksum;

sc_api::export!(Checksum);

impl Plugin for Checksum {
    fn id(&self) -> &'static str {
        "checksum"
    }
    fn name(&self) -> String {
        tr("cs_name").into()
    }
    fn description(&self) -> String {
        tr("cs_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "create", label: "cs_create", keys: "" }, Command { id: "verify", label: "cs_verify", keys: "" }]
    }
    fn run(&self, cmd: &str, ctx: &Ctx) -> Outcome {
        if ctx.selected.is_empty() {
            return Outcome::None;
        }
        match cmd {
            "create" => Outcome::Window(Box::new(view::View::create(ctx.selected.to_vec(), ctx.dir))),
            _ => match list::lists_for(ctx.selected) {
                l if l.is_empty() => Outcome::Message(tr("cs_no_list").into()),
                l => Outcome::Window(Box::new(view::View::verify(l))),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_language_has_every_text() {
        sc_net::testing::texts_match(env!("CARGO_MANIFEST_DIR"), "cs_", &["cs_ui_"]);
    }
}
