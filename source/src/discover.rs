//! App discovery: which free viewers, players and editors are installed.
//! The catalogue is data (`data/config/discover.json`), not code.

use sc_base::json::{self, Value};
use std::path::PathBuf;

use crate::util;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Image,
    Video,
    Text,
}

/// One installed program.
#[derive(Clone, Debug)]
pub struct App {
    pub name: String,
    pub kinds: Vec<Kind>,
    /// Can also edit (offered as the F4 editor).
    pub edit: bool,
    /// Console program: runs in the built-in terminal.
    pub terminal: bool,
    pub path: String,
    pub args: String,
}

impl App {
    pub fn is(&self, k: Kind) -> bool {
        self.kinds.contains(&k)
    }
}

/// Searches every catalogue entry; slow (disk, registry), so call it on a thread.
pub fn run() -> Result<Vec<App>, String> {
    run_file(&util::data_dir("config/discover.json"))
}

/// `sc_api::Host::players`.
pub fn players(start: &str) -> Vec<sc_api::Player> {
    let text = std::fs::read_to_string(util::data_dir("config/discover.json")).unwrap_or_default();
    let Ok(json) = json::parse(&text) else { return Vec::new() };
    json.list()
        .iter()
        .filter_map(|a| {
            let args: Vec<String> = a["preview"][start].list().iter().map(|s| s.text().to_string()).collect();
            let path = (!args.is_empty()).then(|| installed(a)).flatten()?;
            Some((path.to_string_lossy().into_owned(), args))
        })
        .collect()
}

/// The part of a catalogue entry for this system.
const SYSTEM: &str = if cfg!(windows) { "windows" } else { "linux" };

/// Where the program of a catalogue entry is.
fn installed(a: &Value) -> Option<PathBuf> {
    let sys = &a[SYSTEM];
    let exes: Vec<&str> = sys["exe"].list().iter().map(Value::text).filter(|s| !s.is_empty()).collect();
    let dirs: Vec<PathBuf> = sys["dirs"].list().iter().map(|d| expand(d.text())).collect();
    find(&exes, &dirs, sys["app_paths"].text())
}

fn run_file(file: &std::path::Path) -> Result<Vec<App>, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let json = json::parse(&text).map_err(|e| format!("discover.json: {e}"))?;
    let mut out = Vec::new();
    for a in json.list() {
        let name = a["name"].text().to_string();
        let kinds: Vec<Kind> = a["kind"]
            .list()
            .iter()
            .filter_map(|k| match k.text() {
                "image" => Some(Kind::Image),
                "video" => Some(Kind::Video),
                "text" => Some(Kind::Text),
                _ => None,
            })
            .collect();
        if name.is_empty() || kinds.is_empty() || a[SYSTEM].is_null() {
            continue;
        }
        if let Some(path) = installed(a) {
            let args = match a["args"].text() {
                "" => "\"%F\"".to_string(),
                s => s.to_string(),
            };
            out.push(App { name, kinds, edit: a["edit"].as_bool() == Some(true), terminal: a["terminal"].as_bool() == Some(true), path: path.to_string_lossy().into_owned(), args });
        }
    }
    Ok(out)
}

/// First existing exe: the app's own folders, then App Paths, then the common
/// package-manager folders and PATH.
fn find(exes: &[&str], dirs: &[PathBuf], app_paths: &str) -> Option<PathBuf> {
    for d in dirs {
        for e in exes {
            let p = d.join(e);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if !app_paths.is_empty() {
        if let Some(p) = registry_app_path(app_paths).filter(|p| p.is_file()) {
            return Some(p);
        }
    }
    let mut common: Vec<PathBuf> = common_dirs();
    if let Some(path) = std::env::var_os("PATH") {
        common.extend(std::env::split_paths(&path));
    }
    for d in &common {
        for e in exes {
            let p = d.join(e);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn common_dirs() -> Vec<PathBuf> {
    const DIRS: &[&str] = if cfg!(windows) {
        &["%USERPROFILE%\\scoop\\shims", "%ProgramData%\\chocolatey\\bin", "%LOCALAPPDATA%\\Microsoft\\WindowsApps"]
    } else {
        &["/snap/bin", "/var/lib/flatpak/exports/bin", "~/.local/share/flatpak/exports/bin"]
    };
    DIRS.iter().map(|s| expand(s)).collect()
}

/// `%VAR%` (Windows) and a leading `~` (home).
fn expand(s: &str) -> PathBuf {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) => {
                out.push_str(&std::env::var(&after[..j]).unwrap_or_default());
                rest = &after[j + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    match out.strip_prefix('~') {
        Some(tail) => util::home().join(tail.trim_start_matches(['/', '\\'])),
        None => PathBuf::from(out),
    }
}

#[cfg(not(windows))]
fn registry_app_path(_exe: &str) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn registry_app_path(exe: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, ty: *mut u32, data: *mut u16, len: *mut u32) -> i32;
    }
    const HKLM: isize = 0x8000_0002u32 as i32 as isize;
    const HKCU: isize = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x2;
    let sub: Vec<u16> = std::ffi::OsStr::new(&format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}")).encode_wide().chain([0]).collect();
    for key in [HKCU, HKLM] {
        let mut buf = [0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: buffer and length describe the same writable array; strings are NUL-terminated.
        let r = unsafe { RegGetValueW(key, sub.as_ptr(), std::ptr::null(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr(), &mut len) };
        if r == 0 {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let s = String::from_utf16_lossy(&buf[..n]);
            return Some(PathBuf::from(s.trim_matches('"')));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real search on this machine; run by hand with --ignored --nocapture.
    #[test]
    #[ignore]
    fn discovers_here() {
        for a in run_file(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../data/config/discover.json"))).unwrap() {
            println!("{} {:?} edit={} {}", a.name, a.kinds, a.edit, a.path);
        }
    }

    #[test]
    fn catalogue_is_valid() {
        let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../data/config/discover.json")).unwrap();
        let j = json::parse(&text).unwrap();
        assert!(j.list().len() > 30);
        for a in j.list() {
            assert!(!a["name"].text().is_empty());
            assert!(!a["kind"].list().is_empty(), "{}", a["name"].text());
        }
    }
}
