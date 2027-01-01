//! The desktop's dialogs for a folder and a file: zenity (GTK) or kdialog (KDE), whichever is installed.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

/// KDE's own dialog first where KDE runs.
fn program() -> Option<&'static str> {
    static P: OnceLock<Option<&'static str>> = OnceLock::new();
    *P.get_or_init(|| {
        let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("KDE"));
        let path = std::env::var_os("PATH")?;
        let there = |n: &&str| std::env::split_paths(&path).any(|d| d.join(n).is_file());
        (if kde { ["kdialog", "zenity"] } else { ["zenity", "kdialog"] }).into_iter().find(there)
    })
}

pub fn available() -> bool {
    program().is_some()
}

fn command(program: &str, start: &Path, file: bool) -> Command {
    let mut c = Command::new(program);
    if program == "zenity" {
        // The slash at the end: opened, not selected in its parent.
        let mut at = OsString::from("--filename=");
        at.push(start.join(""));
        c.arg("--file-selection").args((!file).then_some("--directory")).arg(at);
    } else {
        c.arg(if file { "--getopenfilename" } else { "--getexistingdirectory" }).arg(if start.as_os_str().is_empty() { Path::new("/") } else { start });
    }
    c
}

/// What the dialog wrote: the path and a line end. None: cancelled.
fn chosen(ok: bool, mut out: Vec<u8>) -> Option<PathBuf> {
    if out.last() == Some(&b'\n') {
        out.pop();
    }
    (ok && !out.is_empty()).then(|| OsString::from_vec(out).into())
}

/// Opens the dialog at `start`; the chosen folder goes into `answer`, then `done` runs.
pub fn folder(start: &Path, answer: Arc<Mutex<Option<PathBuf>>>, done: fn()) {
    open(start, false, answer, done);
}

/// The same for a file; `start` is the folder it opens in.
pub fn file(start: &Path, answer: Arc<Mutex<Option<PathBuf>>>, done: fn()) {
    open(start, true, answer, done);
}

fn open(start: &Path, file: bool, answer: Arc<Mutex<Option<PathBuf>>>, done: fn()) {
    let Some(p) = program() else { return };
    let mut c = command(p, start, file);
    std::thread::spawn(move || {
        if let Some(d) = c.output().ok().and_then(|o| chosen(o.status.success(), o.stdout)) {
            *answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(d);
            done();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dialogs_language() {
        let args = |p, s: &str, file| command(p, Path::new(s), file).get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(args("zenity", "/home/a b", false), ["--file-selection", "--directory", "--filename=/home/a b/"]);
        assert_eq!(args("kdialog", "", false), ["--getexistingdirectory", "/"]);
        assert_eq!(args("zenity", "/home", true), ["--file-selection", "--filename=/home/"]);
        assert_eq!(args("kdialog", "/home", true), ["--getopenfilename", "/home"]);
        assert_eq!(chosen(true, b"/home/a b\n".to_vec()), Some("/home/a b".into()));
        assert_eq!(chosen(false, Vec::new()), None);
    }
}
