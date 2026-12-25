//! An installed player's window in the view, for what the system cannot decode. It ends with the view.

use guirust::embed::{EmbedOptions, Embedded};
use guirust::RepaintHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

/// Moving on through the files starts no player for each.
pub const DELAY: Duration = Duration::from_millis(300);

type Players = Vec<sc_api::Player>;

pub struct External {
    file: PathBuf,
    found: Receiver<Players>,
    /// Still to try, the next one last; None: not known yet.
    left: Option<Players>,
    running: Option<Embedded>,
    repaint: RepaintHandle,
}

impl External {
    /// `start`: see `sc_api::Host::players`.
    pub fn find(file: &Path, start: &'static str, repaint: &RepaintHandle) -> Self {
        let (tx, found) = channel();
        let rp = repaint.clone();
        std::thread::spawn(move || {
            std::thread::sleep(DELAY);
            let mut all = (sc_api::host().players)(start);
            all.reverse();
            if tx.send(all).is_ok() {
                rp.request();
            }
        });
        External { file: file.to_path_buf(), found, left: None, running: None, repaint: repaint.clone() }
    }

    /// The player to show; one that exits without a window gives way to the next.
    pub fn window(&mut self) -> Option<&mut Embedded> {
        if self.left.is_none() {
            self.left = self.found.try_recv().ok();
        }
        if let Some(left) = &mut self.left {
            if self.running.as_ref().is_some_and(Embedded::gone) {
                let closed = self.running.take().is_some_and(|e| e.reason().is_empty());
                if closed {
                    left.clear();
                }
            }
            while self.running.is_none() {
                let Some((program, args)) = left.pop() else { break };
                let args: Vec<String> = args.iter().map(|a| a.replace("%F", &self.file.to_string_lossy())).collect();
                self.running = Embedded::spawn_with(&program, &args, EmbedOptions { owned: true }, &self.repaint).ok();
                if let Some(e) = &mut self.running {
                    e.status_text = false;
                }
            }
        }
        self.running.as_mut()
    }

    /// No player is left to try.
    pub fn none(&self) -> bool {
        self.running.is_none() && self.left.as_ref().is_some_and(Vec::is_empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    struct A {
        e: External,
        from: Instant,
        shown: Option<Instant>,
    }

    impl guirust::App for A {
        fn update(&mut self, fr: &mut guirust::Frame) {
            let ready = self.e.window().is_some_and(|e| e.ready());
            fr.central_panel(4.0, |ui| {
                if let Some(e) = self.e.window() {
                    let size = ui.available_rect().size();
                    ui.embedded(e, size);
                }
            });
            if ready && self.shown.is_none() {
                self.shown = Some(Instant::now());
                println!("shown after {} ms", self.from.elapsed().as_millis());
            }
            assert!(!self.e.none(), "no player");
            assert!(self.from.elapsed() < Duration::from_secs(20), "no window");
            if self.shown.is_some_and(|t| t.elapsed() > Duration::from_secs(3)) {
                std::process::exit(0);
            }
            fr.repaint_handle().request();
        }
    }

    /// A real player in a real window: SC_PLAYER=<exe> SC_ARGS=<a|b|%F> SC_FILE=<file>
    /// cargo test real_player -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_player() {
        let var = |k: &str| std::env::var(k).unwrap();
        static HOST: sc_api::Host = sc_api::Host {
            tr: |k| k,
            palette: || unreachable!(),
            layout: || unreachable!(),
            fmt_size: |n| n.to_string(),
            notify: || {},
            request_repaint: || {},
            mapped_drives: Vec::new,
            trash: |_| Ok(()),
            config_file: |n| std::env::temp_dir().join(n),
            players: |_| {
                let args = std::env::var("SC_ARGS").unwrap().split('|').map(String::from).collect();
                vec![("C:/nothing/here.exe".into(), Vec::new()), (std::env::var("SC_PLAYER").unwrap(), args)]
            },
        };
        sc_api::set_host(&HOST);
        let file = PathBuf::from(var("SC_FILE"));
        let opts = guirust::Options { title: "sc_media test".into(), size: (640.0, 420.0), ..Default::default() };
        guirust::run(opts, move |rp| A { e: External::find(&file, "play", rp), from: Instant::now(), shown: None }).unwrap();
    }
}
