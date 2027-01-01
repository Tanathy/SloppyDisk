//! What the app asks of Windows itself.

use std::path::{Path, PathBuf};

/// Attribute column: "rahs".
pub fn fmt_attr(md: &std::fs::Metadata, _name: &str) -> String {
    use std::os::windows::fs::MetadataExt;
    let a = md.file_attributes();
    let f = |bit: u32, c: char| if a & bit != 0 { c } else { '-' };
    [f(0x1, 'r'), f(0x20, 'a'), f(0x2, 'h'), f(0x4, 's')].iter().collect()
}

pub fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\"))
}

/// Without "." and "..".
pub fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.into())
}

/// The user's folder for programs' data.
pub fn user_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map_or_else(home, PathBuf::from)
}

/// For files taken out of archives and off servers; the temp folder is the user's own.
pub fn temp_root() -> PathBuf {
    std::env::temp_dir().join("sloppydisk")
}

/// Where fonts are installed.
pub fn font_dirs() -> Vec<PathBuf> {
    let system = std::env::var_os("WINDIR").map(|w| PathBuf::from(w).join("Fonts"));
    let user = std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Microsoft").join("Windows").join("Fonts"));
    system.into_iter().chain(user).collect()
}

/// Starts a program that lives on by itself.
pub fn detach(c: &mut std::process::Command) -> std::io::Result<()> {
    c.spawn().map(|_| ())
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

/// Names a terminal tab whose shell has set no title.
pub fn shell_name() -> String {
    "CMD".into()
}

/// Runs a command line in `dir` through the system shell, detached. `stay`: its window
/// remains open.
pub fn run_shell(line: &str, dir: &Path, stay: bool) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    let mut c = std::process::Command::new("cmd");
    // The shell reads quotes its own way: the line goes as it was typed, in one outer pair.
    c.raw_arg(format!("/S /{} \"{line}\"", if stay { 'K' } else { 'C' }));
    c.creation_flags(CREATE_NEW_CONSOLE).current_dir(dir).spawn().map(|_| ())
}

/// Text in the code page of this machine.
pub fn from_ansi(raw: &[u8]) -> String {
    #[link(name = "kernel32")]
    extern "system" {
        fn MultiByteToWideChar(page: u32, flags: u32, from: *const u8, len: i32, to: *mut u16, room: i32) -> i32;
    }
    const CP_ACP: u32 = 0;
    let len = raw.len().min(i32::MAX as usize);
    let mut wide = vec![0u16; len];
    // SAFETY: both lengths are those of the buffers.
    let n = unsafe { MultiByteToWideChar(CP_ACP, 0, raw.as_ptr(), len as i32, wide.as_mut_ptr(), len as i32) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

/// A UNC path under a share that is mapped to a drive letter, rewritten to that
/// letter: `\\server\share\a` → `Z:\a`. `c:\` from a launcher's working folder becomes
/// `C:\` like everywhere else. Other paths come back unchanged.
pub fn to_drive_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\") {
        return map_unc(p, &mapped_drives());
    }
    if s.as_bytes().get(1) == Some(&b':') && s.as_bytes()[0].is_ascii_lowercase() {
        return PathBuf::from(format!("{}{}", s[..1].to_ascii_uppercase(), &s[1..]));
    }
    p.to_path_buf()
}

/// `to_drive_path` with the mappings given.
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

/// Alt+Enter: the system's properties dialog.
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

/// Sleep, or a shutdown in which programs with unsaved work may still object.
pub fn power(p: sc_api::Power) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if p == sc_api::Power::Off {
        let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        // Any wait but 0 would force the programs to close.
        let out = std::process::Command::new(sys.join("System32").join("shutdown.exe")).args(["/s", "/t", "0"]).creation_flags(CREATE_NO_WINDOW).output()?;
        return if out.status.success() { Ok(()) } else { Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_string())) };
    }
    shutdown_privilege()?;
    #[link(name = "powrprof")]
    extern "system" {
        fn SetSuspendState(hibernate: u8, force: u8, no_wake: u8) -> u8;
    }
    // SAFETY: plain values.
    if unsafe { SetSuspendState(0, 0, 0) } == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// The right to end or suspend the system, which a process has but must turn on.
fn shutdown_privilege() -> std::io::Result<()> {
    use std::ffi::c_void;
    #[repr(C)]
    #[derive(Default)]
    struct Privileges {
        count: u32,
        luid: [u32; 2],
        attributes: u32,
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut [u32; 2]) -> i32;
        fn AdjustTokenPrivileges(token: *mut c_void, disable_all: i32, new: *const Privileges, len: u32, old: *mut Privileges, old_len: *mut u32) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn SetLastError(code: u32);
    }
    const TOKEN_ADJUST_PRIVILEGES: u32 = 0x20;
    const SE_PRIVILEGE_ENABLED: u32 = 2;
    let name: Vec<u16> = "SeShutdownPrivilege".encode_utf16().chain([0]).collect();
    let mut p = Privileges { count: 1, attributes: SE_PRIVILEGE_ENABLED, ..Default::default() };
    let mut token = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated, the out-pointers are valid, the token is closed once.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // Success with an error code left behind: the process does not have the right.
        SetLastError(0);
        let _ = LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut p.luid) != 0 && AdjustTokenPrivileges(token, 0, &p, 0, std::ptr::null_mut(), std::ptr::null_mut()) != 0;
        let e = std::io::Error::last_os_error();
        CloseHandle(token);
        if e.raw_os_error() == Some(0) { Ok(()) } else { Err(e) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unc_under_mapped_share_gets_the_letter() {
        let d = vec![('Z', r"\\nas\Media".to_string())];
        assert_eq!(map_unc(Path::new(r"\\NAS\media\Films\a.mkv"), &d), PathBuf::from(r"Z:\Films\a.mkv"));
        assert_eq!(map_unc(Path::new(r"\\nas\Media"), &d), PathBuf::from(r"Z:\"));
        assert_eq!(map_unc(Path::new(r"\\?\UNC\nas\Media\x"), &d), PathBuf::from(r"Z:\x"));
        // Another share whose name only starts the same stays UNC.
        assert_eq!(map_unc(Path::new(r"\\nas\MediaOld\x"), &d), PathBuf::from(r"\\nas\MediaOld\x"));
    }

    #[test]
    fn may_suspend_the_system() {
        shutdown_privilege().unwrap();
    }
}
