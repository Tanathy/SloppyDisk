//! Native extension (sc_api): duplicate pictures. Finds copies whatever their size, format,
//! noise or turn, tells them from look-alikes whose content differs, finds cut-outs, and
//! moves the marked ones away.

mod act;
mod compare;
mod groups;
mod hash;
mod overview;
mod pair;
#[cfg_attr(windows, path = "pick_windows.rs")]
#[cfg_attr(not(windows), path = "pick_linux.rs")]
mod pick;
mod results;
mod scan;
mod settings;
mod start;
#[cfg(test)]
#[path = "tests.rs"]
mod ui_tests;
mod turn;
mod view;

use sc_api::{tr, Command, Ctx, Outcome, Plugin};
use std::path::PathBuf;

pub struct Dupes;

sc_api::export!(Dupes);

impl Plugin for Dupes {
    fn id(&self) -> &'static str {
        "image_dupes"
    }
    fn name(&self) -> String {
        tr("dup_name").into()
    }
    fn description(&self) -> String {
        tr("dup_desc").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "dup_open", keys: "" }]
    }
    fn context_items(&self, targets: &[PathBuf]) -> Vec<usize> {
        if !targets.is_empty() && targets.iter().all(|t| t.is_dir()) { vec![0] } else { Vec::new() }
    }
    fn run(&self, _cmd: &str, ctx: &Ctx) -> Outcome {
        let dirs: Vec<PathBuf> = ctx.selected.iter().filter(|p| p.is_dir()).cloned().collect();
        Outcome::Window(Box::new(view::View::open(&dirs, ctx.dir)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    /// Every language has the English keys, and every key is used.
    #[test]
    fn every_language_has_every_text() {
        let langs = sc_net::testing::langs(env!("CARGO_MANIFEST_DIR"));
        let keys = |code: &str| langs.iter().find(|l| l.0 == code).unwrap().1.keys().cloned().collect::<HashSet<_>>();
        let en = keys("en");
        assert_eq!(langs.len(), 24);
        for (code, t) in &langs {
            assert_eq!(&keys(code), &en, "{code}");
            for (k, v) in t {
                let of = |s: &str| (0..4).filter(|i| s.contains(&format!("{{{i}}}"))).count();
                assert_eq!(of(v), of(&langs.iter().find(|l| l.0 == "en").unwrap().1[k]), "{code} {k}");
            }
        }
        let src: String = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap().flatten().map(|e| std::fs::read_to_string(e.path()).unwrap()).collect();
        let unused: Vec<_> = en.iter().filter(|k| !src.contains(&format!("\"{k}\""))).collect();
        assert!(unused.is_empty(), "{unused:?}");
        let used = src.split('"').filter(|s| s.starts_with("dup_") && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        let missing: HashSet<_> = used.filter(|k| !en.contains(*k) && *k != "dup_" && !k.starts_with("dup_ui_")).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
