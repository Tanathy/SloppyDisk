//! Release manifest (`releases/win-x64/manifest.json` in the repo) and downloads of the
//! extension packages listed in it (GitHub Release assets). Windows' own curl.exe and
//! tar.exe do the transfer and the unzip; every package is checked against its SHA-256.

use crate::discover::Json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const REPO: &str = "Tanathy/SloppyDisk";
const PLATFORM: &str = "win-x64";

#[derive(Clone)]
pub struct RemoteExt {
    pub id: String,
    pub name: String,
    pub description: String,
    asset: String,
    sha256: String,
}

#[derive(Clone, Default)]
pub enum Check {
    #[default]
    None,
    Running,
    Done { version: String, exts: Vec<RemoteExt> },
    Failed(String),
}

struct Source {
    manifest: String,
    assets: String,
    target: Option<PathBuf>,
}

static SOURCE: Mutex<Option<Source>> = Mutex::new(None);
static CHECK: Mutex<Check> = Mutex::new(Check::None);
/// Extensions being downloaded, and the ones whose download failed (id, reason).
static BUSY: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FAILED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn urls() -> (String, String) {
    match &*lock(&SOURCE) {
        Some(s) => (s.manifest.clone(), s.assets.clone()),
        None => (
            format!("https://raw.githubusercontent.com/{REPO}/main/releases/{PLATFORM}/manifest.json"),
            format!("https://github.com/{REPO}/releases/latest/download/"),
        ),
    }
}

/// Where downloaded extensions go: `<app>/extensions/`.
fn target() -> PathBuf {
    lock(&SOURCE).as_ref().and_then(|s| s.target.clone()).unwrap_or_else(|| crate::util::app_dir().join("extensions"))
}

#[cfg(test)]
pub fn set_source(manifest: String, assets: String, target: PathBuf) {
    *lock(&SOURCE) = Some(Source { manifest, assets, target: Some(target) });
}

pub fn state() -> Check {
    lock(&CHECK).clone()
}

pub fn downloading(id: &str) -> bool {
    lock(&BUSY).iter().any(|b| b == id)
}

pub fn failure(id: &str) -> Option<String> {
    lock(&FAILED).iter().find(|(f, _)| f == id).map(|(_, e)| e.clone())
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
        let r = fetch_manifest();
        *lock(&CHECK) = match r {
            Ok((version, exts)) => Check::Done { version, exts },
            Err(e) => Check::Failed(e),
        };
        crate::plugin::notify();
    });
}

fn fetch_manifest() -> Result<(String, Vec<RemoteExt>), String> {
    let file = crate::util::cache_file("manifest.json");
    download(&urls().0, &file)?;
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&file);
    parse(&text)
}

fn parse(text: &str) -> Result<(String, Vec<RemoteExt>), String> {
    let j = Json::parse(text).map_err(|e| format!("manifest.json: {e}"))?;
    let exts = j
        .get("extensions")
        .items()
        .iter()
        .map(|e| RemoteExt {
            id: e.get("id").str().to_string(),
            name: e.get("name").str().to_string(),
            description: e.get("description").str().to_string(),
            asset: e.get("asset").str().to_string(),
            sha256: e.get("sha256").str().to_lowercase(),
        })
        // The id names a folder: nothing that could leave the extensions folder.
        .filter(|e| !e.id.is_empty() && e.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .collect();
    Ok((j.get("version").str().to_string(), exts))
}

/// Downloads, verifies and unpacks an extension in the background, then loads it.
pub fn install(ext: RemoteExt) {
    {
        let mut busy = lock(&BUSY);
        if busy.contains(&ext.id) {
            return;
        }
        busy.push(ext.id.clone());
    }
    lock(&FAILED).retain(|(f, _)| f != &ext.id);
    std::thread::spawn(move || {
        let r = fetch_ext(&ext);
        lock(&BUSY).retain(|b| b != &ext.id);
        if let Err(e) = r {
            lock(&FAILED).push((ext.id.clone(), e));
        }
        crate::plugin::notify();
    });
}

fn fetch_ext(ext: &RemoteExt) -> Result<(), String> {
    let zip = crate::util::cache_file(&format!("{}.zip.part", ext.id));
    let r = (|| {
        download(&format!("{}{}", urls().1, ext.asset), &zip)?;
        let bytes = std::fs::read(&zip).map_err(|e| e.to_string())?;
        let hash: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if hash != ext.sha256 {
            return Err(format!("{}: checksum mismatch", ext.asset));
        }
        // Unpacked beside the final folder, then renamed: a broken download leaves no half extension.
        let root = target();
        let tmp = root.join(format!(".{}.part", ext.id));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        run("tar", &["-xf".as_ref(), zip.as_os_str(), "-C".as_ref(), tmp.as_os_str()])?;
        let dir = root.join(&ext.id);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&tmp, &dir).map_err(|e| e.to_string())?;
        if crate::plugin::add(&dir) { Ok(()) } else { Err(format!("{}: could not be loaded", ext.id)) }
    })();
    let _ = std::fs::remove_file(&zip);
    r
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    run("curl", &["-fsSL".as_ref(), "--max-time".as_ref(), "600".as_ref(), "-o".as_ref(), to.as_os_str(), url.as_ref()])
}

/// A Windows tool from System32 (not one earlier in PATH), without a console window.
fn run(tool: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    let out = std::process::Command::new(sys.join("System32").join(format!("{tool}.exe")))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("{tool}: {e}"))?;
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

    #[test]
    fn manifest_ids_cannot_leave_the_folder() {
        let (v, e) = parse(r#"{"version":"1","extensions":[{"id":"ok-1"},{"id":"..\\x"},{"id":""}]}"#).unwrap();
        assert_eq!(v, "1");
        assert_eq!(e.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["ok-1"]);
    }

    /// Check, then switching on an extension that is not here: it is downloaded,
    /// verified, unpacked and loaded; a package with a wrong checksum is not.
    #[test]
    fn check_then_install_loads_the_extension() {
        let root = std::env::temp_dir().join(format!("sd_update_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pkg = root.join("pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("extension.ini"), "name = Demo\ndescription = Test\ntype = tool\ncommand = cmd /c echo %F\n").unwrap();
        let zip = root.join("sddemo-win-x64.zip");
        run("tar", &["-a".as_ref(), "-cf".as_ref(), zip.as_os_str(), "-C".as_ref(), pkg.as_os_str(), ".".as_ref()]).unwrap();
        let hash: String = Sha256::digest(std::fs::read(&zip).unwrap()).iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(
            root.join("manifest.json"),
            format!(
                r#"{{"version":"9.9","extensions":[{{"id":"sddemo","name":"Demo","description":"Test","asset":"sddemo-win-x64.zip","sha256":"{hash}"}},{{"id":"sdbad","name":"Bad","asset":"sddemo-win-x64.zip","sha256":"00"}}]}}"#
            ),
        )
        .unwrap();
        let url = format!("file:///{}/", root.to_string_lossy().replace('\\', "/"));
        let exts = root.join("exts");
        std::fs::create_dir_all(&exts).unwrap();
        set_source(format!("{url}manifest.json"), url, exts.clone());

        check();
        wait(|| !matches!(state(), Check::Running));
        let Check::Done { version, exts: list } = state() else { panic!("check failed: {:?}", matches!(state(), Check::Failed(_))) };
        assert_eq!(version, "9.9");
        assert_eq!(list.len(), 2);

        install(list[0].clone());
        install(list[1].clone());
        assert!(downloading("sddemo"), "shown as downloading until done");
        wait(|| !downloading("sddemo") && !downloading("sdbad"));
        assert_eq!(failure("sddemo"), None);
        assert!(crate::plugin::all().iter().any(|p| p.id() == "sddemo"), "active without a restart");
        assert!(exts.join("sddemo").join("extension.ini").is_file());
        assert!(failure("sdbad").is_some_and(|e| e.contains("checksum")));
        assert!(!exts.join("sdbad").exists() && !exts.join(".sdbad.part").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
