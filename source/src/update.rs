//! Release manifest (`releases/<platform>/manifest.json` in the repo) and the packages listed
//! in it (archives in the repo, by their path): the exe, data/ and each extension, one each.
//! The system's own curl and tar do the transfer and the unpacking; every package is
//! checked against its SHA-256. The manifest an installation is at is kept beside it
//! (`data/manifest.json`): an update fetches the packages whose hash differs in the repo's.

use sc_base::json::{self, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

const REPO: &str = "Tanathy/SloppyDisk";
const PLATFORM: &str = if cfg!(windows) {
    "win-x64"
} else if cfg!(target_arch = "aarch64") {
    "linux-arm64"
} else {
    "linux-x64"
};
/// Days between two automatic checks; 0: never.
pub const PERIODS: [(u32, &str); 4] = [(7, "about_week"), (14, "about_weeks2"), (30, "about_month"), (0, "about_never")];
/// Installed with an exe that came alone; the others are switched on by the user.
const DEFAULT_EXTS: [&str; 10] = ["archive", "checksum", "file_compare", "folder_sync", "metadata", "mtp", "network", "remote", "split", "text_viewer"];

#[derive(Clone)]
pub struct Package {
    pub id: String,
    pub name: String,
    pub description: String,
    asset: String,
    sha256: String,
    /// The id it had in earlier releases.
    replaces: String,
}

#[derive(Clone)]
pub struct Manifest {
    pub version: String,
    /// The manifest as downloaded: saved as the local one once it is applied.
    raw: String,
    exe: Package,
    data: Package,
    pub exts: Vec<Package>,
}

#[derive(Clone, Default)]
pub enum Check {
    #[default]
    None,
    Running,
    Done(Box<Manifest>),
    Failed(String),
}

#[derive(Clone, Default, PartialEq)]
pub enum Apply {
    #[default]
    Idle,
    Running,
    /// Done; the new exe and staged extensions take over at the next start.
    Restart,
    Failed(String),
}

#[derive(Clone)]
struct Source {
    manifest: String,
    assets: String,
    /// The app's data folder and its exe.
    app: PathBuf,
    exe: PathBuf,
}

static SOURCE: Mutex<Option<Source>> = Mutex::new(None);
static PERIOD: AtomicU32 = AtomicU32::new(0);
static CHECK: Mutex<Check> = Mutex::new(Check::None);
static APPLY: Mutex<Apply> = Mutex::new(Apply::Idle);
/// Extensions being downloaded, and the ones whose download failed (id, reason).
static BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FAILED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn source() -> Source {
    lock(&SOURCE).clone().unwrap_or_else(|| Source {
        manifest: format!("https://raw.githubusercontent.com/{REPO}/main/releases/{PLATFORM}/manifest.json"),
        // Assets are paths in the repo (releases/, data/releases/, extensions/<id>/releases/).
        assets: format!("https://raw.githubusercontent.com/{REPO}/main/"),
        app: crate::util::app_dir(),
        exe: crate::util::exe().to_path_buf(),
    })
}

#[cfg(test)]
fn set_source(manifest: String, assets: String, app: PathBuf, exe: PathBuf) {
    *lock(&SOURCE) = Some(Source { manifest, assets, app, exe });
}

pub fn state() -> Check {
    lock(&CHECK).clone()
}

pub fn applying() -> Apply {
    lock(&APPLY).clone()
}

pub fn downloading(id: &str) -> bool {
    lock(&BUSY).iter().any(|b| b == id)
}

pub fn failure(id: &str) -> Option<String> {
    lock(&FAILED).iter().find(|(f, _)| f == id).map(|(_, e)| e.clone())
}

/// At start, before anything is loaded: drops the replaced exe, moves staged packages into
/// place, and fetches data/ when the exe came alone.
pub fn startup() {
    let src = source();
    let _ = std::fs::remove_file(old_exe(&src.exe));
    let staged = src.app.join("cache").join("update");
    if let Ok(rd) = std::fs::read_dir(&staged) {
        for e in rd.flatten() {
            if e.file_name() == "data" {
                // Over the shipped files only: the user's own files in config/ are not in the package.
                let _ = copy_over(&e.path(), &src.app);
                continue;
            }
            let dir = src.app.join("extensions").join(e.file_name());
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::rename(e.path(), &dir);
        }
    }
    let _ = std::fs::remove_dir_all(&staged);
    renamed(&src);
    let no_data = !crate::util::data_dir("langs").join("en").join("core.lang").is_file();
    let no_exts = std::fs::read_dir(crate::util::ext_dir()).map_or(true, |mut d| d.next().is_none());
    if no_data || no_exts {
        bootstrap(&src, no_data, no_exts);
    }
}

/// Extensions that got a new id: the settings follow, and an installed one is fetched again
/// under its new id. Until that succeeds its folder stays without an `extension.ini`.
fn renamed(src: &Source) {
    let Some(m) = local(src) else { return rename_in_config(src, &crate::extensions::replaced()) };
    let root = src.app.join("extensions");
    let mut ids = Vec::new();
    for e in &m.exts {
        let dir = root.join(&e.id);
        if !e.replaces.is_empty() {
            let old = root.join(&e.replaces);
            if dir.is_dir() {
                let _ = std::fs::remove_dir_all(&old);
            } else if old.is_dir() && std::fs::rename(&old, &dir).is_ok() {
                let _ = std::fs::remove_file(dir.join("extension.ini"));
            }
            ids.push((e.replaces.clone(), e.id.clone()));
        }
        if dir.is_dir() && !dir.join("extension.ini").exists() {
            install(e.clone());
        }
    }
    rename_in_config(src, &ids);
}

/// Extension ids in the settings: switched off, keys, buttons.
fn rename_in_config(src: &Source, ids: &[(String, String)]) {
    if ids.is_empty() {
        return;
    }
    for name in ["sloppydisk.ini", "toolbar.ini"] {
        let file = src.app.join("config").join(name);
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let new: String = text.split_inclusive('\n').map(|l| rename_ids(l, ids)).collect();
        if new != text {
            let _ = std::fs::write(&file, new);
        }
    }
}

fn rename_ids(line: &str, ids: &[(String, String)]) -> String {
    let Some((k, v)) = line.split_once('=') else { return line.into() };
    if k.trim() == "ext_disabled" {
        let end = &v[v.trim_end().len()..];
        let list: Vec<&str> = v.split(',').map(str::trim).map(|id| ids.iter().find(|(old, _)| old == id).map_or(id, |(_, new)| new)).collect();
        return format!("{k}={}{end}", list.join(","));
    }
    for (old, new) in ids {
        if let Some(cmd) = k.trim().strip_prefix("key.").and_then(|c| c.strip_prefix(old.as_str())).filter(|c| c.starts_with('.')) {
            return format!("key.{new}{cmd}={v}");
        }
        if let Some(cmd) = v.trim_start().strip_prefix("command.").and_then(|c| c.strip_prefix(old.as_str())).filter(|c| k.trim() == "command" && c.starts_with('.')) {
            return format!("{k}= command.{new}{cmd}");
        }
    }
    line.into()
}

/// First start of an exe that came alone: data/ and the default extensions.
fn bootstrap(src: &Source, data: bool, exts: bool) {
    let Ok(m) = fetch_manifest(src) else { return };
    if data {
        let _ = install_data(src, &m.data);
        // No data yet: this exe was just downloaded, so the installation is at this manifest.
        save(src, &m);
    }
    if exts {
        for e in m.exts.iter().filter(|e| DEFAULT_EXTS.contains(&e.id.as_str())) {
            // Extensions are not loaded yet: unpacked into place, loaded with the rest.
            let _ = fetch_zip(src, e, &src.app.join("extensions").join(&e.id));
        }
    }
}

/// Fetches the manifest in the background.
pub fn check() {
    {
        let mut c = lock(&CHECK);
        if matches!(*c, Check::Running) {
            return;
        }
        *c = Check::Running;
    }
    std::thread::spawn(|| {
        *lock(&CHECK) = match fetch_manifest(&source()) {
            Ok(m) => Check::Done(Box::new(m)),
            Err(e) => Check::Failed(e),
        };
        crate::plugin::notify();
    });
}

fn fetch_manifest(src: &Source) -> Result<Manifest, String> {
    let file = cache(src, "manifest.json");
    download(&src.manifest, &file)?;
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&file);
    parse(&text)
}

fn parse(text: &str) -> Result<Manifest, String> {
    let j = json::parse(text).map_err(|e| format!("manifest.json: {e}"))?;
    let pkg = |e: &Value, id: &str| Package {
        id: if id.is_empty() { e["id"].text().to_string() } else { id.to_string() },
        name: e["name"].text().to_string(),
        description: e["description"].text().to_string(),
        asset: e["asset"].text().to_string(),
        sha256: e["sha256"].text().to_lowercase(),
        replaces: e["replaces"].text().to_string(),
    };
    let exts = j
        ["extensions"]
        .list()
        .iter()
        .map(|e| pkg(e, ""))
        // The id names a folder: nothing that could leave the extensions folder.
        .filter(|e| !e.id.is_empty() && e.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .collect();
    Ok(Manifest { version: j["version"].text().to_string(), raw: text.to_string(), exe: pkg(&j["exe"], "exe"), data: pkg(&j["data"], "data"), exts })
}

/// The manifest this installation is at.
fn local(src: &Source) -> Option<Manifest> {
    parse(&std::fs::read_to_string(src.app.join("manifest.json")).ok()?).ok()
}

fn save(src: &Source, m: &Manifest) {
    let _ = std::fs::write(src.app.join("manifest.json"), &m.raw);
}

/// What an update would fetch: the exe, data/ and the installed extensions whose hash in
/// `m` differs from the local manifest's (everything, when there is no local one), and
/// extensions that are new and come by default.
pub fn pending(m: &Manifest) -> Vec<Package> {
    let src = source();
    let at = local(&src);
    let changed = |p: &Package, was: Option<&Package>| !p.asset.is_empty() && was.is_none_or(|w| w.sha256 != p.sha256);
    let mut v = Vec::new();
    if changed(&m.exe, at.as_ref().map(|l| &l.exe)) {
        v.push(m.exe.clone());
    }
    if changed(&m.data, at.as_ref().map(|l| &l.data)) {
        v.push(m.data.clone());
    }
    let was = |id: &str| at.as_ref().and_then(|l| l.exts.iter().find(|x| x.id == id));
    let new = |id: &str| at.is_some() && was(id).is_none() && DEFAULT_EXTS.contains(&id);
    v.extend(m.exts.iter().filter(|e| (src.app.join("extensions").join(&e.id).is_dir() || new(&e.id)) && changed(e, was(&e.id))).cloned());
    v
}

/// Downloads and applies every pending package in the background.
pub fn update(m: Manifest) {
    {
        let mut a = lock(&APPLY);
        if *a == Apply::Running {
            return;
        }
        *a = Apply::Running;
    }
    std::thread::spawn(move || {
        apply(&source(), &m);
        crate::plugin::notify();
    });
}

pub fn set_period(days: u32) {
    PERIOD.store(days, Ordering::Relaxed);
}

/// In the background and without asking, once in every period: fetches what a newer release changed.
pub fn auto() {
    // Only an installation that knows its manifest (not a development or hand-made copy).
    if local(&source()).is_none() {
        return;
    }
    std::thread::spawn(|| loop {
        let src = source();
        if due(&src) && *lock(&APPLY) != Apply::Running {
            auto_check(&src);
        }
        // Also reached by an app that runs for weeks; a failed check is repeated.
        std::thread::sleep(Duration::from_secs(3600));
    });
}

/// The local manifest is written at every successful check: its age is the time since the last one.
fn due(src: &Source) -> bool {
    let days = PERIOD.load(Ordering::Relaxed);
    let last = std::fs::metadata(src.app.join("manifest.json")).and_then(|m| m.modified());
    // A time in the future (the clock was set back) counts as old.
    days > 0 && last.is_ok_and(|t| SystemTime::now().duration_since(t).map_or(true, |d| d >= Duration::from_secs(u64::from(days) * 86400)))
}

fn auto_check(src: &Source) {
    let Ok(m) = fetch_manifest(src) else { return };
    if pending(&m).is_empty() {
        save(src, &m);
    } else {
        *lock(&APPLY) = Apply::Running;
        apply(src, &m);
    }
    *lock(&CHECK) = Check::Done(Box::new(m));
    crate::plugin::notify();
}

/// Everything is downloaded and checked first, then staged for the next start: the exe and
/// the extensions only work together, and a loaded library is locked.
fn apply(src: &Source, m: &Manifest) {
    let (part, staged) = (src.app.join("cache").join("update.part"), src.app.join("cache").join("update"));
    let r = (|| {
        let _ = std::fs::remove_dir_all(&part);
        let pkgs = pending(m);
        for p in &pkgs {
            fetch_zip(src, p, &part.join(&p.id))?;
        }
        std::fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
        for p in pkgs.iter().filter(|p| p.id != "exe") {
            let to = staged.join(&p.id);
            let _ = std::fs::remove_dir_all(&to);
            std::fs::rename(part.join(&p.id), to).map_err(|e| e.to_string())?;
        }
        if pkgs.iter().any(|p| p.id == "exe") { install_exe(src, &part.join("exe")) } else { Ok(()) }
    })();
    let _ = std::fs::remove_dir_all(&part);
    *lock(&APPLY) = match r {
        Ok(()) => {
            save(src, m);
            Apply::Restart
        }
        Err(e) => Apply::Failed(e),
    };
}

/// Starts the (new) exe and ends this one.
pub fn restart() {
    if std::process::Command::new(source().exe).spawn().is_ok() {
        std::process::exit(0);
    }
}

/// Puts the exe unpacked in `dir` in the place of this one.
fn install_exe(src: &Source, dir: &Path) -> Result<(), String> {
    let new = dir.join(format!("sloppydisk{}", std::env::consts::EXE_SUFFIX));
    // A running exe cannot be overwritten, but it can be renamed.
    let old = old_exe(&src.exe);
    let _ = std::fs::remove_file(&old);
    // Still there: that is the running one, and the exe in its place came with an earlier update.
    if old.exists() { std::fs::remove_file(&src.exe) } else { std::fs::rename(&src.exe, &old) }.map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&new, &src.exe) {
        let _ = std::fs::rename(&old, &src.exe);
        return Err(e.to_string());
    }
    Ok(())
}

fn install_data(src: &Source, p: &Package) -> Result<(), String> {
    let tmp = src.app.join("cache").join("data.part");
    fetch_zip(src, p, &tmp)?;
    copy_over(&tmp, &src.app).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

fn copy_over(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let dst = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_over(&e.path(), &dst)?;
        } else {
            std::fs::copy(e.path(), dst)?;
        }
    }
    Ok(())
}

fn old_exe(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    exe.with_file_name(name)
}

/// Downloads an extension that is not here yet, then loads it.
pub fn install(ext: Package) {
    {
        let mut busy = lock(&BUSY);
        if busy.contains(&ext.id) {
            return;
        }
        busy.push(ext.id.clone());
    }
    lock(&FAILED).retain(|(f, _)| f != &ext.id);
    std::thread::spawn(move || {
        let r = install_ext(&source(), &ext);
        lock(&BUSY).retain(|b| b != &ext.id);
        if let Err(e) = r {
            lock(&FAILED).push((ext.id.clone(), e));
        }
        crate::plugin::notify();
    });
}

fn install_ext(src: &Source, ext: &Package) -> Result<(), String> {
    // Unpacked beside the final folder, then renamed: a broken download leaves no half extension.
    let root = src.app.join("extensions");
    let tmp = root.join(format!(".{}.part", ext.id));
    fetch_zip(src, ext, &tmp)?;
    let dir = root.join(&ext.id);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&tmp, &dir).map_err(|e| e.to_string())?;
    if crate::plugin::add(&dir) { Ok(()) } else { Err(format!("{}: could not be loaded", ext.id)) }
}

/// Downloads `p`, checks its SHA-256 and unpacks it into `dir` (emptied first).
fn fetch_zip(src: &Source, p: &Package, dir: &Path) -> Result<(), String> {
    let zip = cache(src, &format!("{}.zip.part", p.id));
    let r = (|| {
        download(&format!("{}{}", src.assets, p.asset), &zip)?;
        let bytes = std::fs::read(&zip).map_err(|e| e.to_string())?;
        if sha256(&bytes).map_err(|e| e.to_string())? != p.sha256 {
            return Err(format!("{}: checksum mismatch", p.asset));
        }
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        run("tar", &["-xf".as_ref(), zip.as_os_str(), "-C".as_ref(), dir.as_os_str()]).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(dir);
        })
    })();
    let _ = std::fs::remove_file(&zip);
    r
}

fn sha256(bytes: &[u8]) -> std::io::Result<String> {
    Ok(sc_vault::hex(&sc_crypt::hash(sc_crypt::Kind::Sha256, bytes)?))
}

fn cache(src: &Source, name: &str) -> PathBuf {
    let dir = src.app.join("cache");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    run("curl", &["-fsSL".as_ref(), "--max-time".as_ref(), "600".as_ref(), "-o".as_ref(), to.as_os_str(), url.as_ref()])
}

/// The system's own tool: on Windows from System32 (not one earlier in PATH), without a console window.
fn command(tool: &str) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        let mut c = std::process::Command::new(sys.join("System32").join(format!("{tool}.exe")));
        c.creation_flags(CREATE_NO_WINDOW);
        c
    }
    #[cfg(not(windows))]
    std::process::Command::new(tool)
}

fn run(tool: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let out = command(tool).args(args).output().map_err(|e| format!("{tool}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("{tool}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(mut done: impl FnMut() -> bool) {
        let t = std::time::Instant::now();
        while !done() {
            assert!(t.elapsed().as_secs() < 30, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn zip(dir: &Path, to: &Path) -> String {
        run("tar", &["-a".as_ref(), "-cf".as_ref(), to.as_os_str(), "-C".as_ref(), dir.as_os_str(), ".".as_ref()]).unwrap();
        sha256(&std::fs::read(to).unwrap()).unwrap()
    }

    fn files(root: &Path, name: &str, content: &[(&str, &str)]) -> PathBuf {
        let d = root.join(name);
        for (f, t) in content {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        }
        d
    }

    /// The period is one for the whole process.
    static ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn the_period_is_picked_in_preferences() {
        use crate::i18n::tr;
        const SIZE: (f32, f32) = (760.0, 600.0);
        let _one = lock(&ONE);
        crate::INLINE.store(true, Ordering::Relaxed);
        let mut h = guirust::testing::Harness::new(crate::App::new(), (1280.0, 820.0));
        h.app.settings.update_days = 7;
        h.app.prefs_open = true;
        h.app.prefs_tab = crate::ABOUT_TAB;
        h.step();
        assert!(!h.text_rects(&format!("Sloppy Disk {}", crate::util::VERSION)).is_empty(), "the version is in the title bar");
        for (days, name) in [(0, "about_never"), (30, "about_month"), (14, "about_weeks2")] {
            let from = PERIODS.iter().find(|p| p.0 == h.app.settings.update_days).unwrap().1;
            let at = h.viewport_text_rects("prefs", SIZE, tr(from))[0].center();
            h.viewport_click("prefs", SIZE, at);
            let to = h.viewport_text_rects("prefs", SIZE, tr(name))[0].center();
            h.viewport_click("prefs", SIZE, to);
            assert_eq!((h.app.settings.update_days, PERIOD.load(Ordering::Relaxed)), (days, days));
        }
    }

    #[test]
    fn manifest_ids_cannot_leave_the_folder() {
        let m = parse(r#"{"version":"1","extensions":[{"id":"ok-1"},{"id":"..\\x"},{"id":""}]}"#).unwrap();
        assert_eq!(m.version, "1");
        assert_eq!(m.exts.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["ok-1"]);
    }

    /// Check; switching on an extension that is not here downloads, verifies, unpacks and
    /// loads it (a wrong checksum does not); then an update replaces the running exe,
    /// data/ and a changed extension (staged, moved into place at the next start).
    #[test]
    fn check_install_and_update() {
        let _one = lock(&ONE);
        const NAME: &str = if cfg!(windows) { "sloppydisk.exe" } else { "sloppydisk" };
        let root = std::env::temp_dir().join(format!("sd_update_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ext = files(&root, "pkg_ext", &[("extension.ini", "name = Demo\ndescription = Test\ntype = tool\ncommand = cmd /c echo %F\n"), ("langs/en.lang", "sddemo_text = Hello\n")]);
        let data = files(&root, "pkg_data", &[("langs/en/core.lang", "x = y\n"), ("config/discover.json", "[]")]);
        let exe = files(&root, "pkg_exe", &[(NAME, "new exe")]);
        let up = root.join("up");
        std::fs::create_dir_all(&up).unwrap();
        let (he, hd, hx) = (zip(&ext, &up.join("sddemo.zip")), zip(&data, &up.join("data.zip")), zip(&exe, &up.join("app.zip")));
        std::fs::write(
            up.join("manifest.json"),
            format!(
                r#"{{"version":"9.9","exe":{{"asset":"app.zip","sha256":"{hx}"}},"data":{{"asset":"data.zip","sha256":"{hd}"}},
                "extensions":[{{"id":"sddemo","name":"Demo","description":"Test","asset":"sddemo.zip","sha256":"{he}"}},
                {{"id":"sdbad","name":"Bad","asset":"sddemo.zip","sha256":"00"}},
                {{"id":"mtp","name":"Phones","asset":"sddemo.zip","sha256":"{he}"}}]}}"#
            ),
        )
        .unwrap();
        let url = format!("file:///{}/", up.to_string_lossy().replace('\\', "/"));
        let app = root.join("app").join("data");
        let my_exe = root.join("app").join(NAME);
        std::fs::create_dir_all(app.join("config")).unwrap();
        std::fs::write(&my_exe, "old exe").unwrap();
        std::fs::write(app.join("config").join("mine.ini"), "keep").unwrap();
        set_source(format!("{url}manifest.json"), url.clone(), app.clone(), my_exe.clone());

        check();
        wait(|| !matches!(state(), Check::Running));
        let Check::Done(m) = state() else { panic!("check failed") };
        assert_eq!(m.version, "9.9");
        assert_eq!(m.exts.len(), 3);

        install(m.exts[0].clone());
        install(m.exts[1].clone());
        assert!(downloading("sddemo"), "shown as downloading until done");
        wait(|| !downloading("sddemo") && !downloading("sdbad"));
        assert_eq!(failure("sddemo"), None);
        assert!(crate::plugin::all().iter().any(|p| p.id() == "sddemo"), "active without a restart");
        assert_eq!(crate::i18n::tr("sddemo_text"), "Hello", "its texts are loaded with it");
        assert!(failure("sdbad").is_some_and(|e| e.contains("checksum")));
        assert!(!app.join("extensions").join("sdbad").exists() && !app.join("extensions").join(".sdbad.part").exists());

        // No local manifest yet: the exe, data/ and the installed extension are fetched.
        assert!(local(&source()).is_none());
        let ids: Vec<String> = pending(&m).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, ["exe", "data", "sddemo"]);
        // Automatic at start: nothing is asked, the same packages are fetched.
        apply(&source(), &m);
        assert!(applying() == Apply::Restart, "update failed");
        assert_eq!(std::fs::read_to_string(&my_exe).unwrap(), "new exe");
        assert_eq!(std::fs::read_to_string(old_exe(&my_exe)).unwrap(), "old exe");
        assert!(app.join("cache").join("update").join("sddemo").join("extension.ini").is_file(), "staged");
        assert!(app.join("cache").join("update").join("data").is_dir() && !app.join("langs").exists(), "data/ waits for the next start too");
        assert!(!app.join("cache").join("update.part").exists());
        assert!(pending(&m).is_empty(), "the applied manifest is the local one");
        // Only what differs between the two manifests is fetched.
        std::fs::write(app.join("manifest.json"), m.raw.replace(&hd, "0000")).unwrap();
        assert_eq!(pending(&m).into_iter().map(|p| p.id).collect::<Vec<_>>(), ["data"]);
        save(&source(), &m);
        // An extension that is new and comes by default is fetched, others are not.
        let mut more = (*m).clone();
        for id in ["text_viewer", "hex"] {
            more.exts.push(Package { id: id.into(), ..more.exts[0].clone() });
        }
        assert_eq!(pending(&more).into_iter().map(|p| p.id).collect::<Vec<_>>(), ["text_viewer"]);

        // A package that cannot be fetched: nothing of the update is installed.
        let mut broken = (*m).clone();
        broken.exe.sha256 = "11".into();
        broken.exts[0].sha256 = "22".into();
        apply(&source(), &broken);
        assert!(matches!(applying(), Apply::Failed(_)));
        assert_eq!(std::fs::read_to_string(&my_exe).unwrap(), "new exe");
        assert_eq!(local(&source()).unwrap().exe.sha256, hx);

        // Checked again only when the period is over; every successful check restarts it.
        let stamp = app.join("manifest.json");
        let age = |days: u64| std::fs::File::options().write(true).open(&stamp).unwrap().set_modified(SystemTime::now() - Duration::from_secs(days * 86400 + 60)).unwrap();
        for (period, _) in PERIODS {
            set_period(period);
            age(u64::from(period).saturating_sub(1));
            assert!(!due(&source()), "{period} days: too early");
            age(u64::from(period));
            assert_eq!(due(&source()), period > 0, "{period} days: over");
        }
        set_period(7);
        age(8);
        std::fs::write(up.join("manifest.json"), m.raw.replace("9.9", "9.9a")).unwrap();
        auto_check(&source());
        assert!(!due(&source()));
        assert_eq!(local(&source()).unwrap().version, "9.9a");

        // An exe that came alone: data/ and only the default extensions.
        let fresh = root.join("fresh").join("data");
        set_source(format!("{url}manifest.json"), url.clone(), fresh.clone(), my_exe.clone());
        bootstrap(&source(), true, true);
        assert!(fresh.join("langs").join("en").join("core.lang").is_file());
        assert!(!pending(&m).iter().any(|p| p.id == "exe"), "a freshly downloaded exe is current");
        assert!(fresh.join("extensions").join("mtp").join("extension.ini").is_file(), "a default");
        assert!(!fresh.join("extensions").join("sddemo").exists(), "not a default");
        set_source(format!("{url}manifest.json"), url, app.clone(), my_exe.clone());

        startup();
        assert!(!old_exe(&my_exe).exists(), "the replaced exe is gone at the next start");
        assert!(!app.join("cache").join("update").exists());
        assert!(app.join("langs").join("en").join("core.lang").is_file(), "the staged data/ is in place");
        assert_eq!(std::fs::read_to_string(app.join("config").join("mine.ini")).unwrap(), "keep", "the user's config stays");
        assert!(app.join("extensions").join("sddemo").join("extension.ini").is_file(), "the staged extension is in place");

        // An extension under a new id: fetched again, and the settings follow.
        let old = m.raw.replace(r#""id":"sddemo","#, r#""id":"sddemo2","replaces":"sddemo","#);
        std::fs::write(app.join("manifest.json"), old).unwrap();
        std::fs::write(app.join("config").join("sloppydisk.ini"), "lang=en\next_disabled=hex,sddemo\nkey.sddemo.open=Ctrl+U\n").unwrap();
        startup();
        wait(|| !downloading("sddemo2"));
        assert_eq!(failure("sddemo2"), None);
        assert!(!app.join("extensions").join("sddemo").exists());
        assert!(app.join("extensions").join("sddemo2").join("extension.ini").is_file());
        assert_eq!(std::fs::read_to_string(app.join("config").join("sloppydisk.ini")).unwrap(), "lang=en\next_disabled=hex,sddemo2\nkey.sddemo2.open=Ctrl+U\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_renamed_id_changes_only_as_an_id() {
        let ids = [("dupes".to_string(), "image_dupes".to_string())];
        for (from, to) in [
            ("ext_disabled=dupes,hex\n", "ext_disabled=image_dupes,hex\n"),
            ("ext_disabled=\n", "ext_disabled=\n"),
            ("key.dupes.open=Ctrl+D\r\n", "key.image_dupes.open=Ctrl+D\r\n"),
            ("command = command.dupes.open\n", "command = command.image_dupes.open\n"),
            ("command = command.dupes2.open\n", "command = command.dupes2.open\n"),
            ("path=C:\\dupes.old\n", "path=C:\\dupes.old\n"),
        ] {
            assert_eq!(rename_ids(from, &ids), to);
        }
    }
}
