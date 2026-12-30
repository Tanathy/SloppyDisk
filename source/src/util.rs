use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

#[cfg(windows)]
#[path = "util_windows.rs"]
mod sys;
#[cfg(not(windows))]
#[path = "util_linux.rs"]
mod sys;

pub use sys::*;

pub fn fmt_size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}

/// 1234567 -> "1,234,567".
pub fn fmt_grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Status-line size in KB, grouped, like "3,885 KB".
pub fn fmt_kb(n: u64) -> String {
    format!("{} KB", fmt_grouped(n.div_ceil(1024)))
}

pub fn fmt_date(t: Option<SystemTime>, fmt: &str) -> String {
    match t {
        Some(t) => sc_base::time::Local::at(t).format(fmt),
        None => String::new(),
    }
}

/// (free, total) bytes of the volume holding `p`.
pub fn disk_space(p: &Path) -> Option<(u64, u64)> {
    sc_base::space::of(p).ok().map(|s| (s.free, s.total))
}

/// The running program's file, as it was at the first call: an update renames it.
pub fn exe() -> &'static Path {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| std::env::current_exe().unwrap_or_default())
}

/// Folder containing the executable (config/, data/, extensions/ live here).
pub fn exe_dir() -> PathBuf {
    exe().parent().map(PathBuf::from).unwrap_or_default()
}

/// Installed by the system's package manager: its folder is read-only, updates come with the system's.
pub fn packaged() -> bool {
    cfg!(not(windows)) && exe_dir().starts_with("/usr")
}

pub const APP_NAME: &str = "Sloppy Disk";
/// Shown version; Cargo needs semver, this one is the release name.
pub const VERSION: &str = "0.95b";
pub const AUTHOR: &str = "Tanathy";
pub const DONATE_URL: &str = "https://ko-fi.com/tanathy";

/// Everything but the executable lives in one folder next to it: `<exe>/data/`; the user's
/// own folder when the program is in the system's.
pub fn app_dir() -> PathBuf {
    if packaged() { user_data().join("sloppydisk") } else { exe_dir().join("data") }
}

/// The layout under `<exe>/data/`, created at start: an exe on its own gets every folder,
/// the shipped files arrive later.
const APP_DIRS: [&str; 5] = ["config", "cache", "langs", "styles", "extensions"];

pub fn create_app_dirs() {
    let app = app_dir();
    for d in APP_DIRS {
        let _ = std::fs::create_dir_all(app.join(d));
    }
}

/// Shipped, read-only data: `<app>/<name>` (langs, styles, apps). A release replaces
/// these; what the app writes lives in config/ and cache/.
pub fn data_dir(name: &str) -> PathBuf {
    shipped(Path::new(name), Path::new("data").join(name))
}

/// The licence texts of the libraries, fonts and icons in the release.
pub fn licenses_file() -> PathBuf {
    data_dir("licenses").join("third-party.txt")
}

/// Opens the app's own page or file; under test it is only noted in `OPENED`.
pub fn open_link(p: &Path) -> std::io::Result<()> {
    #[cfg(not(test))]
    return open_system(p);
    #[cfg(test)]
    {
        OPENED.set(Some(p.to_path_buf()));
        Ok(())
    }
}

#[cfg(test)]
thread_local!(pub static OPENED: std::cell::Cell<Option<PathBuf>> = const { std::cell::Cell::new(None) });

/// `<app>/extensions`: one folder per extension.
pub fn ext_dir() -> PathBuf {
    shipped(Path::new("extensions"), PathBuf::from("extensions"))
}

/// A file the app writes and keeps: `<app>/config/<name>`. The folder is created, and a
/// file of an older layout is moved in once.
pub fn config_file(name: &str) -> PathBuf {
    let dir = app_dir().join("config");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(name);
    if !path.exists() {
        let exe = exe_dir();
        for old in [exe.join("sillycommander").join("config").join(name), exe.join("config").join(name), exe.join(name)] {
            if old.is_file() && std::fs::rename(&old, &path).is_ok() {
                break;
            }
        }
    }
    path
}

/// Rebuildable data: `<app>/cache/<name>`; deleting the folder loses nothing.
pub fn cache_file(name: &str) -> PathBuf {
    let dir = app_dir().join("cache");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

/// `rel` under the app folder; during development (.develop/build/<profile>/) the repo's
/// `repo_rel` is used. An empty local folder (created at start, nothing shipped into it
/// yet) does not hide the repo's.
fn shipped(rel: &Path, repo_rel: PathBuf) -> PathBuf {
    if packaged() {
        return exe_dir().join("data").join(rel);
    }
    let local = app_dir().join(rel);
    if has_entries(&local) {
        return local;
    }
    if cfg!(test) {
        return Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(repo_rel);
    }
    // Repo root: three levels up from .develop/build/<profile>/.
    exe_dir().ancestors().skip(3).take(1).map(|p| p.join(&repo_rel)).find(|p| p.exists()).unwrap_or(local)
}

fn has_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some())
}

/// Quick-jump roots shown above each panel: the drives.
/// No drive is touched here: a dead network drive must not hold up the UI.
pub fn roots() -> Vec<(String, PathBuf)> {
    crate::drives::roots()
}

/// Font file for `name`: a path as it is (guirust refuses one from a foreign place), or a
/// file name (extension optional, case ignored) among the fonts `list_fonts` offers.
pub fn find_font(name: &str) -> Option<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    if name.contains(['/', '\\']) {
        return Some(name.into());
    }
    let want = name.to_lowercase();
    let mut found = None;
    walk_fonts(|path, file, stem| {
        if file == want || stem == want {
            found = Some(path.to_path_buf());
            return true;
        }
        false
    });
    found
}

/// Fonts below the program's folder and installed ones: file stems, as `find_font` takes them, sorted.
pub fn list_fonts() -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    walk_fonts(|path, _, _| {
        if let Some(stem) = path.file_stem() {
            v.push(stem.to_string_lossy().into_owned());
        }
        false
    });
    v.sort_by_key(|s| s.to_lowercase());
    v.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    v
}

/// Calls `f(path, lowercase file name, lowercase stem)` for every .ttf below the program's
/// folder and every .ttf/.otf in the system and user font folders until it returns true.
fn walk_fonts(mut f: impl FnMut(&std::path::Path, &str, &str) -> bool) {
    let roots = [(exe_dir(), false)].into_iter().chain(sys::font_dirs().into_iter().map(|d| (d, true)));
    for (root, installed) in roots {
        // Bounded: font trees are shallow.
        let mut queue = vec![root];
        let mut seen = 0;
        while let Some(d) = queue.pop() {
            seen += 1;
            if seen > 500 {
                break;
            }
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let path = e.path();
                if path.is_dir() {
                    queue.push(path);
                    continue;
                }
                let file = e.file_name().to_string_lossy().to_lowercase();
                let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
                let font = file.ends_with(".ttf") || (installed && file.ends_with(".otf"));
                if font && f(&path, &file, &stem) {
                    return;
                }
            }
        }
    }
}

/// Total size of the files under `dir`; links are not followed.
pub fn dir_size(dir: &std::path::Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if let Ok(md) = e.metadata() {
                total += md.len();
            }
        }
    }
    total
}
/// File mask: "*.txt *.doc|*.bak" (include|exclude, space or ; separated).
/// A leading '<' makes the rest a regular expression (case-insensitive).
pub struct Mask {
    inc: Vec<String>,
    exc: Vec<String>,
    re: Option<sc_base::regex::Regex>,
    bad: bool,
}

impl Mask {
    pub fn new(s: &str) -> Self {
        let s = s.trim();
        if let Some(r) = s.strip_prefix('<') {
            let re = sc_base::regex::Regex::new(&format!("(?i){r}")).ok();
            return Mask { inc: Vec::new(), exc: Vec::new(), bad: re.is_none(), re };
        }
        let (inc, exc) = s.split_once('|').unwrap_or((s, ""));
        let pats = |s: &str| s.split([' ', ';']).filter(|p| !p.is_empty()).map(str::to_lowercase).collect::<Vec<_>>();
        Mask { inc: pats(inc), exc: pats(exc), re: None, bad: false }
    }

    /// An invalid regular expression (it matches nothing).
    pub fn is_bad(&self) -> bool {
        self.bad
    }

    /// `lname`: the lower-case file name.
    pub fn matches(&self, lname: &str) -> bool {
        if self.bad {
            return false;
        }
        if let Some(re) = &self.re {
            return re.is_match(lname);
        }
        let hit = |ps: &[String]| ps.iter().any(|p| wild_match(p, lname));
        (self.inc.is_empty() || hit(&self.inc)) && !hit(&self.exc)
    }
}

/// DOS-style wildcard match (`*`, `?`) on lowercase names; `*.*` matches every name.
pub fn wild_match(pat: &str, name: &str) -> bool {
    if pat == "*.*" || pat == "*" {
        return true;
    }
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_empty_folder_has_no_entries() {
        let dir = std::env::temp_dir().join(format!("sd_entries_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!super::has_entries(&dir), "empty");
        std::fs::write(dir.join("x"), "").unwrap();
        assert!(super::has_entries(&dir), "one file");
        assert!(!super::has_entries(&dir.join("missing")), "missing");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    use super::*;

    #[test]
    fn fonts_come_from_the_program_folder_and_the_installed_ones() {
        let name = format!("own_font_{}", std::process::id());
        let file = exe_dir().join(format!("{name}.ttf"));
        std::fs::write(&file, "").unwrap();
        assert!(list_fonts().contains(&name));
        let found = find_font(&name.to_uppercase());
        std::fs::remove_file(&file).unwrap();
        assert_eq!(found, Some(file));
        let installed = list_fonts().into_iter().find(|f| *f != name && find_font(f).is_some_and(|p| !p.starts_with(exe_dir())));
        assert!(installed.is_some());
        assert_eq!((find_font(" "), find_font("no such font")), (None, None));
    }
}
