//! What the app asks of the Linux desktop.

use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// Attribute column: "rwxr-xr-x".
pub fn fmt_attr(md: &std::fs::Metadata, _name: &str) -> String {
    let m = md.permissions().mode();
    let mut s: Vec<u8> = (0..9).map(|i| if m & (0o400 >> i) != 0 { b"rwx"[i % 3] } else { b'-' }).collect();
    // Set-user-id, set-group-id and sticky show in place of the x.
    for (bit, at, c) in [(0o4000, 2, b's'), (0o2000, 5, b's'), (0o1000, 8, b't')] {
        if m & bit != 0 {
            s[at] = if s[at] == b'x' { c } else { c.to_ascii_uppercase() };
        }
    }
    String::from_utf8(s).unwrap_or_default()
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from)
}

/// Without "." and "..", as a shell's `cd` takes them: up from a link is where the link is.
pub fn absolute(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => drop(out.pop()),
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// The user's folder for programs' data.
pub fn user_data() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".local/share"))
}

/// For files taken out of archives and off servers. The temp folder is everyone's: this one
/// is made for the user alone, and one that another user put there is not used.
pub fn temp_root() -> PathBuf {
    // SAFETY: takes nothing, cannot fail.
    let uid = unsafe { sc_base::sys::geteuid() };
    let dir = std::env::temp_dir().join(format!("sloppydisk-{uid}"));
    if private_dir(&dir, uid) { dir } else { super::cache_file("temp") }
}

/// Makes `dir`, or takes it when it is a folder (no link) that only `uid` can use.
fn private_dir(dir: &Path, uid: u32) -> bool {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let _ = std::fs::DirBuilder::new().mode(0o700).create(dir);
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0)
}

/// Where fonts are installed.
pub fn font_dirs() -> Vec<PathBuf> {
    vec!["/usr/share/fonts".into(), "/usr/local/share/fonts".into(), user_data().join("fonts"), home().join(".fonts")]
}

/// Starts a program that lives on by itself.
pub fn detach(c: &mut Command) -> std::io::Result<()> {
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    // Somebody has to take the exit code, or the ended process stays in the list.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Something the system can start: marked executable, and really a program or a script. On
/// a disk without modes every file is marked.
fn runs(p: &Path) -> bool {
    use std::io::Read;
    let mut head = [0; 4];
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        && std::fs::File::open(p).is_ok_and(|mut f| f.read(&mut head).is_ok())
        && (head == *b"\x7fELF" || head.starts_with(b"#!"))
}

/// Opens a file with the desktop's default application, without blocking the UI.
pub fn open_system(p: &Path) -> std::io::Result<()> {
    if runs(p) {
        return detach(Command::new(p).current_dir(p.parent().unwrap_or(p)));
    }
    detach(Command::new("xdg-open").arg(p))
}

pub fn open_editor(p: &Path) -> std::io::Result<()> {
    detach(Command::new("xdg-open").arg(p))
}

/// Names a terminal tab whose shell has set no title.
pub fn shell_name() -> String {
    let sh = std::env::var("SHELL").unwrap_or_default();
    Path::new(&sh).file_name().map_or("sh".into(), |n| n.to_string_lossy().into_owned())
}

/// Runs a command line in `dir` through the shell, detached. `stay`: in a terminal that
/// remains open.
pub fn run_shell(line: &str, dir: &Path, stay: bool) -> std::io::Result<()> {
    if stay {
        let sh = std::env::var("SHELL").unwrap_or_else(|_| "sh".into());
        let line = format!("{line}\nexec {sh}");
        let mut last = std::io::ErrorKind::NotFound.into();
        for (term, run) in [("x-terminal-emulator", "-e"), ("gnome-terminal", "--"), ("konsole", "-e"), ("xfce4-terminal", "-x"), ("xterm", "-e")] {
            match detach(Command::new(term).args([run, "sh", "-c", &line]).current_dir(dir)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => last = e,
                r => return r,
            }
        }
        return Err(last);
    }
    detach(Command::new("sh").args(["-c", line]).current_dir(dir))
}

pub fn from_ansi(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

/// No shares are mapped to letters here.
pub fn to_drive_path(p: &Path) -> PathBuf {
    p.to_path_buf()
}

pub fn mapped_drives() -> Vec<(char, String)> {
    Vec::new()
}

/// A path as it stands in an address: `/a b` → `/a%20b`.
pub fn percent(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~/".contains(&b);
    p.as_os_str().as_bytes().iter().map(|&b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The window under the mouse pointer belongs to another program: not told here.
pub fn pointer_on_other_app() -> bool {
    false
}

/// An absolute path, or a file address as file managers write it.
pub fn path_of(line: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let line = line.trim_end_matches('\r');
    let Some(uri) = line.strip_prefix("file://") else {
        return line.starts_with('/').then(|| line.into());
    };
    // A host name may stand before the path.
    let (b, mut out) = (&uri.as_bytes()[uri.find('/')?..], Vec::new());
    let mut i = 0;
    while i < b.len() {
        let hex = |k: usize| (*b.get(i + k)? as char).to_digit(16);
        match (b[i], hex(1), hex(2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(std::ffi::OsString::from_vec(out).into())
}

/// Alt+Enter: the properties dialog of the desktop's own file manager (org.freedesktop.FileManager1).
pub fn show_properties(path: &Path) -> Result<(), String> {
    let mut c = Command::new("dbus-send");
    c.args(["--session", "--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItemProperties"]);
    c.args([format!("array:string:file://{}", percent(path)), "string:".into()]);
    detach(&mut c).map_err(|e| format!("dbus-send: {e}"))
}

/// Starts a program (or opens a document) from a button: arguments, start folder, as root
/// if `admin`. The window's state is up to the window manager.
pub fn launch(file: &Path, args: &str, dir: &Path, _show: u8, admin: bool) -> Result<(), String> {
    // A bare name is looked up in PATH.
    if !runs(file) && file.components().count() > 1 {
        return open_system(file).map_err(|e| e.to_string());
    }
    let mut c = Command::new(if admin { Path::new("pkexec") } else { file });
    if admin {
        c.arg(file);
    }
    c.args(crate::extensions::split_args(args)).current_dir(dir);
    detach(&mut c).map_err(|e| format!("{}: {e}", file.display()))
}

/// Sleep or shutdown, as systemd and its inhibitors allow it.
pub fn power(p: sc_api::Power) -> std::io::Result<()> {
    let out = Command::new("systemctl").arg(if p == sc_api::Power::Off { "poweroff" } else { "suspend" }).output()?;
    if out.status.success() { Ok(()) } else { Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_string())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_as_letters_and_what_can_run() {
        let f = std::env::temp_dir().join(format!("sc_mode_{}", std::process::id()));
        let set = |m| std::fs::set_permissions(&f, std::fs::Permissions::from_mode(m)).unwrap();
        std::fs::write(&f, "#!/bin/sh\n").unwrap();
        for (mode, text) in [(0o640, "rw-r-----"), (0o755, "rwxr-xr-x"), (0o4755, "rwsr-xr-x"), (0o1644, "rw-r--r-T")] {
            set(mode);
            assert_eq!(fmt_attr(&std::fs::metadata(&f).unwrap(), ""), text);
            assert_eq!(runs(&f), mode & 0o100 != 0);
        }
        std::fs::write(&f, "a text").unwrap();
        set(0o755);
        assert!(!runs(&f), "marked, but no program");
        std::fs::remove_file(&f).unwrap();
        assert_eq!(absolute(Path::new("/a/b/./../../../c")), Path::new("/c"));
        assert_eq!(percent(Path::new("/a b/ő%,c")), "/a%20b/%C5%91%25%2Cc");
    }

    #[test]
    fn temp_files_are_the_users_alone() {
        let base = std::env::temp_dir().join(format!("sc_private_{}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        let uid = unsafe { sc_base::sys::geteuid() };
        let own = base.join("own");
        assert!(private_dir(&own, uid) && private_dir(&own, uid), "made, then taken again");
        assert_eq!(std::fs::metadata(&own).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(!private_dir(&own, uid + 1), "another user's");
        std::os::unix::fs::symlink(&own, base.join("link")).unwrap();
        assert!(!private_dir(&base.join("link"), uid), "a link");
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!private_dir(&own, uid), "open to others");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn lines_become_paths() {
        let p = PathBuf::from("/a b/ő%.txt");
        assert_eq!(path_of("/a b/ő%.txt"), Some(p.clone()));
        assert_eq!(path_of(&format!("file://{}\r", percent(&p))), Some(p.clone()));
        assert_eq!(path_of("file://host/a%20b/%C5%91%25.txt"), Some(p));
        assert_eq!((path_of("text"), path_of("")), (None, None));
    }
}
