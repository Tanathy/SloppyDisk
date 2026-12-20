//! Error console: every error the app shows somewhere is also kept here, with its
//! time. Its tab in the third column can be closed; a new error opens it again.

use crate::i18n::tr;
use guirust::ui::{ScrollArea, Ui};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// (time, text), oldest first.
static LOG: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static GEN: AtomicU64 = AtomicU64::new(0);
const MAX: usize = 500;

pub fn push(text: &str) {
    let mut l = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let time = chrono::Local::now().format("%H:%M:%S").to_string();
    l.push((time, text.to_string()));
    let over = l.len().saturating_sub(MAX);
    l.drain(..over);
    GEN.fetch_add(1, Ordering::Relaxed);
}

/// Bumped by every error; the app compares it once a frame.
pub fn generation() -> u64 {
    GEN.load(Ordering::Relaxed)
}

// Tests run apps side by side: only the one testing the console opens it.
#[cfg(test)]
thread_local! {
    pub static OPENS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub fn last() -> Option<String> {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).last().map(|e| e.1.clone())
}

pub struct Console;

impl sc_api::Pane for Console {
    fn title(&self) -> String {
        tr("errors").into()
    }
    fn ui(&mut self, ui: &mut Ui) {
        let c = crate::theme::p();
        if ui.button(tr("clear")).clicked {
            LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        let log = LOG.lock().unwrap_or_else(|e| e.into_inner()).clone();
        ScrollArea::vertical().id("errlog").show(ui, |ui| {
            // Newest on top.
            for (time, text) in log.iter().rev() {
                ui.separator();
                ui.label_dim(time.as_str());
                ui.label_wrapped_color(text, c.error);
            }
        });
    }
}
