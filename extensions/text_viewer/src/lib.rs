//! Native extension (sc_api): texts, source code, markdown and documents in the quick view
//! (F3, Ctrl+Q). Which files are which is told by lists the user can edit (`lists.rs`).

mod document;
mod lists;
mod load;
mod markdown;
mod page;
mod search;
mod syntax;
mod view;

use guirust::ui::{TextArea, Ui};
use lists::{Kind, Lists, KINDS};
use sc_base::encoding;
use sc_api::{tr, Outcome, Plugin, ViewKind, Viewer};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct TextViewer;

sc_api::export!(TextViewer);

/// The file a link in a page leads to.
static FOLLOW: Mutex<Option<PathBuf>> = Mutex::new(None);

impl Plugin for TextViewer {
    fn id(&self) -> &'static str {
        "text_viewer"
    }
    fn name(&self) -> String {
        tr("text_viewer").into()
    }
    fn description(&self) -> String {
        tr("text_viewer_desc").into()
    }
    fn views(&self, name: &str) -> bool {
        lists::kind(name).is_some()
    }
    fn claims(&self, file: &Path) -> bool {
        load::is_text(file)
    }
    fn views_any(&self) -> bool {
        true
    }
    fn view_kind(&self) -> ViewKind {
        ViewKind::Text
    }
    fn viewer(&self) -> Option<Box<dyn Viewer>> {
        Some(Box::new(view::View::default()))
    }
    fn take_outcome(&self) -> Option<Outcome> {
        FOLLOW.lock().unwrap_or_else(|e| e.into_inner()).take().map(Outcome::View)
    }
    fn has_settings(&self) -> bool {
        true
    }
    fn settings_ui(&self, ui: &mut Ui) -> bool {
        let before = lists::get();
        let mut l = before.clone();
        for (kind, key) in KINDS {
            let title = match kind {
                Kind::Text => tr("text_plain"),
                Kind::Markdown => tr("text_markdown"),
                Kind::Document => tr("text_documents"),
            };
            let list = &mut l.0[kind as usize];
            ui.horizontal(|ui| {
                ui.label(title);
                if *list != lists::default(kind) && ui.small_button(tr("default")).clicked {
                    *list = lists::default(kind).into();
                }
            });
            let rows = if kind == Kind::Text { 10.0 } else { 2.0 };
            TextArea::new(list).id(ui.make_id(("list", key))).proportional().wrap(true).height(rows * sc_api::layout().row_height).show(ui);
        }
        let changed = l != before;
        if changed {
            lists::set(Lists(l.0));
        }
        changed
    }
}
