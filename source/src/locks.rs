//! Which programs hold a file or folder open, and closing them (Restart Manager).

use std::ffi::c_void;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

/// RM_UNIQUE_PROCESS: the start time tells a reused process id apart.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct Process {
    pid: u32,
    start: [u32; 2],
}

/// RM_PROCESS_INFO.
#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    process: Process,
    name: [u16; 256],
    service: [u16; 64],
    kind: u32,
    status: u32,
    session: u32,
    restartable: i32,
}

/// Every process of one name that holds something.
#[derive(Clone, Debug)]
pub struct Program {
    pub name: String,
    /// A normal program: no service, no part of Windows.
    pub closable: bool,
    processes: Vec<Process>,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationFile(file: *mut c_void, status: *mut [usize; 2], info: *mut usize, len: u32, class: u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn GetProcessTimes(process: *mut c_void, start: *mut [u32; 2], exit: *mut [u32; 2], kernel: *mut [u32; 2], user: *mut [u32; 2]) -> i32;
    fn CloseHandle(h: *mut c_void) -> i32;
}

#[link(name = "rstrtmgr")]
extern "system" {
    fn RmStartSession(session: *mut u32, flags: u32, key: *mut u16) -> u32;
    fn RmRegisterResources(session: u32, files: u32, names: *const *const u16, apps: u32, processes: *const Process, services: u32, service_names: *const *const u16) -> u32;
    fn RmGetList(session: u32, needed: *mut u32, count: *mut u32, infos: *mut Info, reasons: *mut u32) -> u32;
    fn RmShutdown(session: u32, flags: u32, status: *const c_void) -> u32;
    fn RmEndSession(session: u32) -> u32;
}

fn check(code: u32) -> io::Result<()> {
    if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}

/// A Restart Manager session over some processes.
struct Session(u32);

impl Session {
    fn new(processes: &[Process]) -> io::Result<Session> {
        let mut id = 0;
        let mut key = [0u16; 33];
        // SAFETY: the key buffer has CCH_RM_SESSION_KEY + 1 characters; the list lives for the call.
        unsafe {
            check(RmStartSession(&mut id, 0, key.as_mut_ptr()))?;
            let s = Session(id);
            check(RmRegisterResources(id, 0, std::ptr::null(), processes.len() as u32, processes.as_ptr(), 0, std::ptr::null()))?;
            Ok(s)
        }
    }

    fn list(&self) -> io::Result<Vec<Info>> {
        const ERROR_MORE_DATA: u32 = 234;
        let mut v: Vec<Info> = Vec::new();
        loop {
            let (mut needed, mut count, mut reasons) = (0, v.capacity() as u32, 0);
            // SAFETY: `count` is the room in `v`; that many entries at most are written.
            let r = unsafe { RmGetList(self.0, &mut needed, &mut count, v.as_mut_ptr(), &mut reasons) };
            if r == ERROR_MORE_DATA {
                v.reserve(needed as usize + 4);
                continue;
            }
            check(r)?;
            // SAFETY: the call filled `count` entries.
            unsafe { v.set_len(count as usize) };
            return Ok(v);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: a session this value started.
        unsafe { RmEndSession(self.0) };
    }
}

/// Ids of the processes with `path` open; unlike the Restart Manager, for folders too.
fn holders(path: &Path) -> io::Result<Vec<u32>> {
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const BACKUP_SEMANTICS_OPEN_REPARSE_POINT: u32 = 0x0220_0000;
    const FILE_PROCESS_IDS_USING_FILE: u32 = 47;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    let f = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).share_mode(7).custom_flags(BACKUP_SEMANTICS_OPEN_REPARSE_POINT).open(path)?;
    let mut buf = vec![0usize; 64];
    loop {
        let mut status = [0; 2];
        // SAFETY: the handle is open and the buffer as long as told.
        let r = unsafe { NtQueryInformationFile(f.as_raw_handle(), &mut status, buf.as_mut_ptr(), (buf.len() * size_of::<usize>()) as u32, FILE_PROCESS_IDS_USING_FILE) };
        if r == STATUS_INFO_LENGTH_MISMATCH && buf.len() < 1 << 16 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if r < 0 {
            return Err(io::Error::other(format!("0x{r:X}")));
        }
        // The count is 32-bit; the ids follow, pointer-sized and aligned.
        let n = buf[0] as u32 as usize;
        // This process is always there, with the handle just opened.
        return Ok(buf[1..].iter().take(n).map(|&id| id as u32).filter(|&id| id != std::process::id()).collect());
    }
}

fn process(pid: u32) -> Option<Process> {
    const QUERY_LIMITED: u32 = 0x1000;
    let (mut start, mut rest) = ([0; 2], [[0; 2]; 3]);
    let [exit, kernel, user] = &mut rest;
    // SAFETY: plain out parameters; the handle is closed here.
    unsafe {
        let h = OpenProcess(QUERY_LIMITED, 0, pid);
        if h.is_null() {
            return None;
        }
        let ok = GetProcessTimes(h, &mut start, exit, kernel, user);
        CloseHandle(h);
        (ok != 0).then_some(Process { pid, start })
    }
}

/// The other programs that hold `path` open; empty if there are none or they cannot be told.
/// `known`: the ones found before; asking the system for a name is slow.
pub fn programs(path: &Path, known: &[Program]) -> Vec<Program> {
    let mut out = Vec::new();
    let mut new = Vec::new();
    for x in holders(path).unwrap_or_default().into_iter().filter_map(process) {
        match known.iter().find(|k| k.processes.contains(&x)) {
            Some(k) => merge(&mut out, vec![Program { processes: vec![x], ..k.clone() }]),
            None => new.push(x),
        }
    }
    if !new.is_empty() {
        let infos = Session::new(&new).and_then(|s| s.list()).unwrap_or_default();
        merge(&mut out, infos.iter().map(program).collect());
    }
    out
}

fn program(i: &Info) -> Program {
    // RmMainWindow, RmOtherWindow, RmConsole; the others are services, Explorer and critical processes.
    const CLOSABLE: [u32; 3] = [1, 2, 5];
    let end = i.name.iter().position(|&c| c == 0).unwrap_or(i.name.len());
    Program { name: String::from_utf16_lossy(&i.name[..end]), closable: CLOSABLE.contains(&i.kind), processes: vec![i.process] }
}

/// Adds `more` to `list`, one entry per name.
pub fn merge(list: &mut Vec<Program>, more: Vec<Program>) {
    for m in more {
        match list.iter_mut().find(|p| p.name == m.name) {
            Some(p) => {
                p.closable |= m.closable;
                for x in m.processes {
                    if !p.processes.contains(&x) {
                        p.processes.push(x);
                    }
                }
            }
            None => list.push(m),
        }
    }
}

/// Asks the program to close, as an installer does, and waits for it; nothing is killed.
pub fn close(p: &Program) -> io::Result<()> {
    let s = Session::new(&p.processes)?;
    // Shutdown works on the processes the list call found.
    s.list()?;
    // SAFETY: a live session; no progress callback.
    check(unsafe { RmShutdown(s.0, 0, std::ptr::null()) })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    /// A process that keeps `file` open for writing.
    pub fn hold(file: &Path) -> Child {
        let out = std::fs::OpenOptions::new().write(true).share_mode(1).open(file).unwrap();
        ping().stdout(out).spawn().unwrap()
    }

    /// A process whose working folder is `dir`.
    pub fn stay(dir: &Path) -> Child {
        let c = ping().current_dir(dir).stdout(Stdio::null()).spawn().unwrap();
        // It opens the folder itself while it starts.
        while !holders(dir).unwrap().contains(&c.id()) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        c
    }

    fn ping() -> Command {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new("ping");
        c.args(["-n", "60", "127.0.0.1"]).stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
        c
    }

    #[test]
    fn names_who_holds_a_file_and_a_folder() {
        let dir = std::env::temp_dir().join(format!("sc_locks_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("cwd")).unwrap();
        std::fs::write(dir.join("a"), b"x").unwrap();
        assert!(programs(&dir.join("a"), &[]).is_empty() && programs(&dir.join("missing"), &[]).is_empty());
        let mut held = [hold(&dir.join("a")), stay(&dir.join("cwd"))];
        let first = ["a", "cwd"].map(|f| programs(&dir.join(f), &[]));
        let again = programs(&dir.join("a"), &first[0]);
        let ids = held.each_ref().map(Child::id);
        // A running program holds its own file.
        let exe = programs(&Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/ping.exe"), &[]);
        for c in &mut held {
            c.kill().unwrap();
            c.wait().unwrap();
        }
        for (p, id) in first.iter().zip(ids) {
            assert_eq!(p.len(), 1, "{p:?}");
            assert_eq!(p[0].processes.iter().map(|x| x.pid).collect::<Vec<_>>(), [id]);
            assert!(!p[0].name.is_empty());
        }
        assert_eq!((&again[0].name, &again[0].processes), (&first[0][0].name, &first[0][0].processes));
        assert!(ids.iter().all(|id| exe.iter().any(|p| p.processes.iter().any(|x| x.pid == *id))), "{exe:?}");
        let mut all = first[0].clone();
        merge(&mut all, first[1].clone());
        assert_eq!((all.len(), all[0].processes.len()), (1, 2), "one program, two processes");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A program with a window closes when asked; it opens a window: run by hand (`--ignored`).
    #[test]
    #[ignore]
    fn closes_a_program_with_a_window() {
        let file = std::env::temp_dir().join(format!("sc_close_{}", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        let script = format!("Add-Type -AssemblyName System.Windows.Forms; $f=[IO.File]::Open('{}','Open','ReadWrite','Read'); [Windows.Forms.Application]::Run((New-Object Windows.Forms.Form))", file.display());
        let mut c = Command::new("powershell").args(["-NoProfile", "-Command", &script]).spawn().unwrap();
        let mut found = Vec::new();
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            found = programs(&file, &[]);
            if !found.is_empty() {
                break;
            }
        }
        // The window comes after the file.
        std::thread::sleep(std::time::Duration::from_secs(1));
        let r = found.first().map(close);
        let ended = c.try_wait().unwrap().is_some();
        let _ = c.kill();
        let _ = c.wait();
        assert!(matches!(r, Some(Ok(()))) && ended && found[0].closable, "{r:?} {found:?}");
        std::fs::remove_file(&file).unwrap();
    }
}
