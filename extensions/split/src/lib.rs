//! Native extension (sc_api): a file cut into parts, and parts put together.

mod parts;
mod view;

use sc_api::{tr, trf, Command, Ctx, Outcome, Plugin};

pub struct Split;

sc_api::export!(Split);

impl Plugin for Split {
    fn id(&self) -> &'static str {
        "split"
    }
    fn name(&self) -> String {
        tr("sp_name").into()
    }
    fn description(&self) -> String {
        tr("sp_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "split", label: "sp_split", keys: "" }, Command { id: "combine", label: "sp_combine", keys: "" }]
    }
    fn run(&self, cmd: &str, ctx: &Ctx) -> Outcome {
        let Some(file) = ctx.selected.first().filter(|f| f.is_file()) else { return Outcome::None };
        if cmd == "split" {
            return Outcome::Window(Box::new(view::View::split(file, ctx.other)));
        }
        match parts::find(file) {
            Some(set) => Outcome::Window(Box::new(view::View::combine(set, ctx.other))),
            None => Outcome::Message(trf("sp_no_parts", &[&file.file_name().unwrap_or_default().to_string_lossy()])),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_language_has_every_text() {
        sc_net::testing::texts_match(env!("CARGO_MANIFEST_DIR"), "sp_", &["sp_ui_"]);
    }
}
