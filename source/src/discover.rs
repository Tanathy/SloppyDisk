//! App discovery: which free viewers, players and editors are installed.
//! The catalogue is data (`data/config/discover.json`), not code.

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
    let Ok(json) = Json::parse(&text) else { return Vec::new() };
    json.items()
        .iter()
        .filter_map(|a| {
            let args: Vec<String> = a.get("preview").get(start).items().iter().map(|s| s.str().to_string()).collect();
            let path = (!args.is_empty()).then(|| installed(a)).flatten()?;
            Some((path.to_string_lossy().into_owned(), args))
        })
        .collect()
}

/// The part of a catalogue entry for this system.
const SYSTEM: &str = if cfg!(windows) { "windows" } else { "linux" };

/// Where the program of a catalogue entry is.
fn installed(a: &Json) -> Option<PathBuf> {
    let sys = a.get(SYSTEM);
    let exes: Vec<&str> = sys.get("exe").items().iter().map(Json::str).filter(|s| !s.is_empty()).collect();
    let dirs: Vec<PathBuf> = sys.get("dirs").items().iter().map(|d| expand(d.str())).collect();
    find(&exes, &dirs, sys.get("app_paths").str())
}

fn run_file(file: &std::path::Path) -> Result<Vec<App>, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let json = Json::parse(&text).map_err(|e| format!("discover.json: {e}"))?;
    let mut out = Vec::new();
    for a in json.items() {
        let name = a.get("name").str().to_string();
        let kinds: Vec<Kind> = a
            .get("kind")
            .items()
            .iter()
            .filter_map(|k| match k.str() {
                "image" => Some(Kind::Image),
                "video" => Some(Kind::Video),
                "text" => Some(Kind::Text),
                _ => None,
            })
            .collect();
        if name.is_empty() || kinds.is_empty() || a.get(SYSTEM).is_null() {
            continue;
        }
        if let Some(path) = installed(a) {
            let args = match a.get("args").str() {
                "" => "\"%F\"".to_string(),
                s => s.to_string(),
            };
            out.push(App { name, kinds, edit: a.get("edit").bool(), terminal: a.get("terminal").bool(), path: path.to_string_lossy().into_owned(), args });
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

/// Minimal JSON value: enough for the catalogue and the release manifest (no serde).
#[derive(Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

static NULL: Json = Json::Null;

impl Json {
    pub fn parse(s: &str) -> Result<Json, String> {
        let mut p = Parser { b: s.as_bytes(), i: 0 };
        let v = p.value()?;
        p.ws();
        if p.i != p.b.len() {
            return Err(format!("trailing data at byte {}", p.i));
        }
        Ok(v)
    }
    pub fn get(&self, k: &str) -> &Json {
        match self {
            Json::Obj(v) => v.iter().find(|(n, _)| n == k).map_or(&NULL, |(_, v)| v),
            _ => &NULL,
        }
    }
    pub fn items(&self) -> &[Json] {
        match self {
            Json::Arr(v) => v,
            _ => &[],
        }
    }
    pub fn str(&self) -> &str {
        match self {
            Json::Str(s) => s,
            _ => "",
        }
    }
    fn bool(&self) -> bool {
        matches!(self, Json::Bool(true))
    }
    fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{what} at byte {}", self.i))
    }
    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.b.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn value(&mut self) -> Result<Json, String> {
        self.ws();
        match self.b.get(self.i) {
            Some(b'{') => {
                self.i += 1;
                let mut v = Vec::new();
                if self.eat(b'}') {
                    return Ok(Json::Obj(v));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    if !self.eat(b':') {
                        return self.err("expected ':'");
                    }
                    v.push((k, self.value()?));
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b'}') {
                        return Ok(Json::Obj(v));
                    }
                    return self.err("expected ',' or '}'");
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut v = Vec::new();
                if self.eat(b']') {
                    return Ok(Json::Arr(v));
                }
                loop {
                    v.push(self.value()?);
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b']') {
                        return Ok(Json::Arr(v));
                    }
                    return self.err("expected ',' or ']'");
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(_) => {
                for (word, v) in [("true", Json::Bool(true)), ("false", Json::Bool(false)), ("null", Json::Null)] {
                    if self.b[self.i..].starts_with(word.as_bytes()) {
                        self.i += word.len();
                        return Ok(v);
                    }
                }
                let start = self.i;
                while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.i += 1;
                }
                std::str::from_utf8(&self.b[start..self.i]).ok().and_then(|s| s.parse().ok()).map(Json::Num).ok_or_else(|| format!("bad value at byte {start}"))
            }
            None => self.err("unexpected end"),
        }
    }
    fn string(&mut self) -> Result<String, String> {
        if self.b.get(self.i) != Some(&b'"') {
            return self.err("expected string");
        }
        self.i += 1;
        let mut out = Vec::new();
        loop {
            let Some(&c) = self.b.get(self.i) else { return self.err("unterminated string") };
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).map_err(|e| e.to_string()),
                b'\\' => {
                    let Some(&e) = self.b.get(self.i) else { return self.err("bad escape") };
                    self.i += 1;
                    let ch = match e {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let hex = self.b.get(self.i..self.i + 4).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u32::from_str_radix(h, 16).ok());
                            self.i += 4;
                            hex.and_then(char::from_u32).unwrap_or('\u{fffd}')
                        }
                        c => c as char,
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                c => out.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json() {
        let j = Json::parse(r#" [ {"name": "A\"b", "kind": ["image", "text"], "edit": true, "n": -1.5e2, "x": null, "u": "á"} ] "#).unwrap();
        let a = &j.items()[0];
        assert_eq!(a.get("name").str(), "A\"b");
        assert_eq!(a.get("kind").items().len(), 2);
        assert!(a.get("edit").bool());
        assert_eq!(a.get("n"), &Json::Num(-150.0));
        assert!(a.get("x").is_null() && a.get("missing").is_null());
        assert_eq!(a.get("u").str(), "á");
        assert!(Json::parse("[1,]").is_err());
    }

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
        let j = Json::parse(&text).unwrap();
        assert!(j.items().len() > 30);
        for a in j.items() {
            assert!(!a.get("name").str().is_empty());
            assert!(!a.get("kind").items().is_empty(), "{}", a.get("name").str());
        }
    }
}
