use std::path::{Path, PathBuf};
use std::time::SystemTime;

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
        Some(t) => chrono::DateTime::<chrono::Local>::from(t).format(fmt).to_string(),
        None => String::new(),
    }
}

/// Attribute column: Windows "rahs", elsewhere r (read-only), x (executable), h (dot-file).
pub fn fmt_attr(md: &std::fs::Metadata, _name: &str) -> String {
    use std::os::windows::fs::MetadataExt;
    let a = md.file_attributes();
    let f = |bit: u32, c: char| if a & bit != 0 { c } else { '-' };
    [f(0x1, 'r'), f(0x20, 'a'), f(0x2, 'h'), f(0x4, 's')].iter().collect()
}

/// (free, total) bytes of the volume holding `p`.
pub fn disk_space(p: &Path) -> Option<(u64, u64)> {
    Some((fs2::available_space(p).ok()?, fs2::total_space(p).ok()?))
}

/// Folder containing the executable (config/, data/, extensions/ live here).
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_default()
}

pub const APP_NAME: &str = "Sloppy Disk";
/// Shown version; Cargo needs semver, this one is the release name.
pub const VERSION: &str = "0.89e";
pub const AUTHOR: &str = "Tanathy";
pub const DONATE_URL: &str = "https://ko-fi.com/tanathy";

/// Everything but the executable lives in one folder next to it: `<exe>/data/`.
pub fn app_dir() -> PathBuf {
    exe_dir().join("data")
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
    let local = app_dir().join(rel);
    if has_entries(&local) {
        return local;
    }
    // Repo root: three levels up from .develop/build/<profile>/, four from a test's deps/.
    exe_dir().ancestors().skip(3).take(2).map(|p| p.join(&repo_rel)).find(|p| p.exists()).unwrap_or(local)
}

fn has_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some())
}

pub fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\"))
}

/// Quick-jump roots shown above each panel: the drives.
/// No drive is touched here: a dead network drive must not hold up the UI.
pub fn roots() -> Vec<(String, PathBuf)> {
    crate::drives::letters().into_iter().filter(|&c| !crate::drives::no_medium(c)).map(|c| (c.to_string(), PathBuf::from(format!("{c}:\\")))).collect()
}

/// Opens a file with the OS default application, without blocking the UI.
pub fn open_system(p: &Path) -> std::io::Result<()> {
    use std::process::Command;
    // explorer.exe avoids the console flash that `cmd /C start` causes.
    Command::new("explorer").arg(p).spawn().map(|_| ())
}

pub fn open_editor(p: &Path) -> std::io::Result<()> {
    std::process::Command::new("notepad").arg(p).spawn().map(|_| ())
}

/// Runs a command line in `dir` through the system shell, detached.
pub fn run_shell(line: &str, dir: &Path) -> std::io::Result<()> {
    use std::process::Command;
    let mut c = Command::new("cmd");
    c.args(["/C", line]);
    c.current_dir(dir).spawn().map(|_| ())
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
    let mut roots = vec![(exe_dir(), false)];
    if let Some(w) = std::env::var_os("WINDIR") {
        roots.push((PathBuf::from(w).join("Fonts"), true));
    }
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        roots.push((PathBuf::from(l).join("Microsoft").join("Windows").join("Fonts"), true));
    }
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
/// A UNC path under a share that is mapped to a drive letter, rewritten to that
/// letter: `\\server\share\a` → `Z:\a`. Other paths come back unchanged.
pub fn to_drive_path(p: &Path) -> PathBuf {
    {
        if p.to_string_lossy().starts_with(r"\\") {
            return map_unc(p, &mapped_drives());
        }
    }
    p.to_path_buf()
}

/// `to_drive_path` with the mappings given.
#[cfg_attr(not(windows), allow(dead_code))]
fn map_unc(p: &Path, drives: &[(char, String)]) -> PathBuf {
    {
        let s = p.to_string_lossy();
        let unc = if let Some(r) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{r}")
        } else if s.starts_with(r"\\") && !s.starts_with(r"\\?\") && !s.starts_with(r"\\.\") {
            s.into_owned()
        } else {
            return p.to_path_buf();
        };
        let low = unc.to_lowercase();
        for (letter, remote) in drives {
            let r = remote.trim_end_matches('\\').to_lowercase();
            let rest = match low.strip_prefix(&r) {
                Some(rest) if rest.is_empty() || rest.starts_with('\\') => &unc[r.len()..],
                _ => continue,
            };
            return PathBuf::from(format!("{letter}:\\{}", rest.trim_start_matches('\\')));
        }
    }
    p.to_path_buf()
}

/// Drive letters mapped to network shares: (letter, `\\server\share`). Remembered
/// but disconnected mappings count too.
pub fn mapped_drives() -> Vec<(char, String)> {
    #[link(name = "mpr")]
    extern "system" {
        fn WNetGetConnectionW(local: *const u16, remote: *mut u16, len: *mut u32) -> u32;
    }
    const ERROR_CONNECTION_UNAVAIL: u32 = 1201;
    let mut out = Vec::new();
    for c in 'A'..='Z' {
        let local: Vec<u16> = format!("{c}:").encode_utf16().chain([0]).collect();
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `local` is NUL-terminated, `buf` holds `len` u16s.
        let rc = unsafe { WNetGetConnectionW(local.as_ptr(), buf.as_mut_ptr(), &mut len) };
        if rc == 0 || rc == ERROR_CONNECTION_UNAVAIL {
            let n = buf.iter().position(|&x| x == 0).unwrap_or(0);
            if n > 0 {
                out.push((c, String::from_utf16_lossy(&buf[..n])));
            }
        }
    }
    out
}
/// ShellExecuteExW: `verb` (properties, runas, or None = open) on `file`.
fn shell_execute(verb: Option<&str>, file: &std::ffi::OsStr, params: &str, dir: Option<&Path>, show: i32, mask: u32) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    #[repr(C)]
    struct ExecInfo {
        size: u32,
        mask: u32,
        hwnd: isize,
        verb: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
        inst: isize,
        idlist: *mut std::ffi::c_void,
        class: *const u16,
        hkey: isize,
        hotkey: u32,
        icon: isize,
        process: isize,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteExW(info: *mut ExecInfo) -> i32;
    }
    let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain([0]).collect() };
    let verb = verb.map(|v| wide(v.as_ref()));
    let file = wide(file);
    let params = wide(params.as_ref());
    let dir = dir.map(|d| wide(d.as_os_str()));
    let mut info = ExecInfo {
        size: std::mem::size_of::<ExecInfo>() as u32,
        mask,
        hwnd: 0,
        verb: verb.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
        file: file.as_ptr(),
        params: if params.len() > 1 { params.as_ptr() } else { std::ptr::null() },
        dir: dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
        show,
        inst: 0,
        idlist: std::ptr::null_mut(),
        class: std::ptr::null(),
        hkey: 0,
        hotkey: 0,
        icon: 0,
        process: 0,
    };
    // SAFETY: the strings live for the whole call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

/// The window under the mouse pointer belongs to another program.
pub fn pointer_on_other_app() -> bool {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetCursorPos(p: *mut Point) -> i32;
        fn WindowFromPoint(p: Point) -> isize;
        fn GetWindowThreadProcessId(w: isize, pid: *mut u32) -> u32;
    }
    let (mut at, mut pid) = (Point::default(), 0);
    // SAFETY: valid out-pointers; an unknown window leaves `pid` 0.
    unsafe {
        if GetCursorPos(&mut at) == 0 {
            return false;
        }
        GetWindowThreadProcessId(WindowFromPoint(at), &mut pid);
    }
    pid != 0 && pid != std::process::id()
}

/// Alt+Enter: the system's properties dialog (Windows); elsewhere a one-line summary.
pub fn show_properties(path: &Path) -> Result<(), String> {
    const SEE_MASK_INVOKEIDLIST: u32 = 0xC;
    shell_execute(Some("properties"), path.as_os_str(), "", None, 5, SEE_MASK_INVOKEIDLIST)
}

/// Starts a program (or opens a document) from a button: arguments, start folder,
/// window state (0 normal, 1 minimized, 2 maximized), elevated if `admin`.
pub fn launch(file: &Path, args: &str, dir: &Path, show: u8, admin: bool) -> Result<(), String> {
    let sw = match show {
        1 => 7, // SW_SHOWMINNOACTIVE
        2 => 3, // SW_SHOWMAXIMIZED
        _ => 1, // SW_SHOWNORMAL
    };
    shell_execute(admin.then_some("runas"), file.as_os_str(), args, Some(dir), sw, 0)
}

/// TC file mask: "*.txt *.doc|*.bak" (include|exclude, space or ; separated).
/// A leading '<' makes the rest a regular expression (case-insensitive).
pub struct Mask {
    inc: Vec<String>,
    exc: Vec<String>,
    re: Option<regex_lite::Regex>,
    bad: bool,
}

impl Mask {
    pub fn new(s: &str) -> Self {
        let s = s.trim();
        if let Some(r) = s.strip_prefix('<') {
            let re = regex_lite::Regex::new(&format!("(?i){r}")).ok();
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
        assert!(find_font("consola").is_some_and(|p| p.ends_with("consola.ttf")));
        assert_eq!((find_font(" "), find_font("no such font")), (None, None));
    }

    #[test]
    fn unc_under_mapped_share_gets_the_letter() {
        let d = vec![('Z', r"\\nas\Media".to_string())];
        assert_eq!(map_unc(Path::new(r"\\NAS\media\Films\a.mkv"), &d), PathBuf::from(r"Z:\Films\a.mkv"));
        assert_eq!(map_unc(Path::new(r"\\nas\Media"), &d), PathBuf::from(r"Z:\"));
        assert_eq!(map_unc(Path::new(r"\\?\UNC\nas\Media\x"), &d), PathBuf::from(r"Z:\x"));
        // Another share whose name only starts the same stays UNC.
        assert_eq!(map_unc(Path::new(r"\\nas\MediaOld\x"), &d), PathBuf::from(r"\\nas\MediaOld\x"));
    }
}