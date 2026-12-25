//! Release manifest (`releases/<platform>/manifest.json` in the repo) and the packages listed
//! in it (archives in the repo, by their path): the exe, data/ and each extension, one each.
//! The system's own curl and tar do the transfer and the unpacking; every package is
//! checked against its SHA-256. The manifest an installation is at is kept beside it
//! (`data/manifest.json`): an update fetches the packages whose hash differs in the repo's.

use crate::discover::Json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const REPO: &str = "Tanathy/SloppyDisk";
const PLATFORM: &str = if cfg!(windows) {
    "win-x64"
} else if cfg!(target_arch = "aarch64") {
    "linux-arm64"
} else {
    "linux-x64"
};
/// Installed with an exe that came alone; the others are switched on by the user.
const DEFAULT_EXTS: [&str; 5] = ["archive", "metadata", "mtp", "network", "remote"];

#[derive(Clone)]
pub struct Package {
    pub id: String,
    pub name: String,
    pub description: String,
    asset: String,
    sha256: String,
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

/// At start, before extensions load: drops the replaced exe, moves staged extensions into
/// place, and fetches data/ when the exe came alone.
pub fn startup() {
    let src = source();
    let _ = std::fs::remove_file(old_exe(&src.exe));
    let staged = src.app.join("cache").join("update");
    if let Ok(rd) = std::fs::read_dir(&staged) {
        for e in rd.flatten() {
            let dir = src.app.join("extensions").join(e.file_name());
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::rename(e.path(), &dir);
        }
    }
    let _ = std::fs::remove_dir_all(&staged);
    let no_data = !crate::util::data_dir("langs").join("en").join("core.lang").is_file();
    let no_exts = std::fs::read_dir(crate::util::ext_dir()).map_or(true, |mut d| d.next().is_none());
    if no_data || no_exts {
        bootstrap(&src, no_data, no_exts);
    }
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
    let j = Json::parse(text).map_err(|e| format!("manifest.json: {e}"))?;
    let pkg = |e: &Json, id: &str| Package {
        id: if id.is_empty() { e.get("id").str().to_string() } else { id.to_string() },
        name: e.get("name").str().to_string(),
        description: e.get("description").str().to_string(),
        asset: e.get("asset").str().to_string(),
        sha256: e.get("sha256").str().to_lowercase(),
    };
    let exts = j
        .get("extensions")
        .items()
        .iter()
        .map(|e| pkg(e, ""))
        // The id names a folder: nothing that could leave the extensions folder.
        .filter(|e| !e.id.is_empty() && e.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .collect();
    Ok(Manifest { version: j.get("version").str().to_string(), raw: text.to_string(), exe: pkg(j.get("exe"), "exe"), data: pkg(j.get("data"), "data"), exts })
}

/// The manifest this installation is at.
fn local(src: &Source) -> Option<Manifest> {
    parse(&std::fs::read_to_string(src.app.join("manifest.json")).ok()?).ok()
}

fn save(src: &Source, m: &Manifest) {
    let _ = std::fs::write(src.app.join("manifest.json"), &m.raw);
}

/// What an update would fetch: the exe, data/ and the installed extensions whose hash in
/// `m` differs from the local manifest's (everything, when there is no local one).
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
    v.extend(m.exts.iter().filter(|e| src.app.join("extensions").join(&e.id).is_dir() && changed(e, was(&e.id))).cloned());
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

/// At start, in the background and without asking: fetches what a newer release changed.
/// data/ is in place at once; the new exe and extensions take over at the next start.
pub fn auto() {
    let src = source();
    // Only an installation that knows its manifest (not a development or hand-made copy).
    if local(&src).is_none() {
        return;
    }
    std::thread::spawn(move || {
        let Ok(m) = fetch_manifest(&src) else { return };
        *lock(&CHECK) = Check::Done(Box::new(m.clone()));
        if !pending(&m).is_empty() {
            *lock(&APPLY) = Apply::Running;
            apply(&src, &m);
        }
        crate::plugin::notify();
    });
}

fn apply(src: &Source, m: &Manifest) {
    let r = pending(m).iter().try_for_each(|p| match p.id.as_str() {
        "exe" => install_exe(src, p),
        "data" => install_data(src, p),
        // A loaded extension's library is locked: staged, moved into place at the next start.
        _ => fetch_zip(src, p, &src.app.join("cache").join("update").join(&p.id)),
    });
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

fn install_exe(src: &Source, p: &Package) -> Result<(), String> {
    let tmp = src.app.join("cache").join("exe.part");
    fetch_zip(src, p, &tmp)?;
    let new = tmp.join(format!("sloppydisk{}", std::env::consts::EXE_SUFFIX));
    // A running exe cannot be overwritten, but it can be renamed.
    let old = old_exe(&src.exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&src.exe, &old).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&new, &src.exe) {
        let _ = std::fs::rename(&old, &src.exe);
        return Err(e.to_string());
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

fn install_data(src: &Source, p: &Package) -> Result<(), String> {
    let tmp = src.app.join("cache").join("data.part");
    fetch_zip(src, p, &tmp)?;
    // Over the shipped files only: the user's own files in config/ are not in the zip.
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
        if sha256(&bytes) != p.sha256 {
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

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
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
        sha256(&std::fs::read(to).unwrap())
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
        assert!(app.join("langs").join("en").join("core.lang").is_file());
        assert_eq!(std::fs::read_to_string(app.join("config").join("mine.ini")).unwrap(), "keep", "the user's config stays");
        assert!(app.join("cache").join("update").join("sddemo").join("extension.ini").is_file(), "staged");
        assert!(pending(&m).is_empty(), "the applied manifest is the local one");
        // Only what differs between the two manifests is fetched.
        std::fs::write(app.join("manifest.json"), m.raw.replace(&hd, "0000")).unwrap();
        assert_eq!(pending(&m).into_iter().map(|p| p.id).collect::<Vec<_>>(), ["data"]);
        save(&source(), &m);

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
        assert!(app.join("extensions").join("sddemo").join("extension.ini").is_file(), "the staged extension is in place");
        let _ = std::fs::remove_dir_all(&root);
    }
}
