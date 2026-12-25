//! Which programs hold a file or folder open, and closing them.

#[cfg(windows)]
#[path = "locks_windows.rs"]
mod sys;
#[cfg(not(windows))]
#[path = "locks_linux.rs"]
mod sys;

pub use sys::{close, programs};

/// Every process of one name that holds something.
#[derive(Clone, Debug)]
pub struct Program {
    pub name: String,
    /// A normal program: no service, no part of Windows.
    pub closable: bool,
    processes: Vec<sys::Process>,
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

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    /// A process that keeps `file` open for writing.
    pub fn hold(file: &Path) -> Child {
        let mut out = std::fs::OpenOptions::new();
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut out, 1);
        ping().stdout(out.write(true).open(file).unwrap()).spawn().unwrap()
    }

    /// A process whose working folder is `dir`.
    pub fn stay(dir: &Path) -> Child {
        let c = ping().current_dir(dir).stdout(Stdio::null()).spawn().unwrap();
        // It opens the folder itself while it starts.
        while !sys::holders(dir).unwrap().contains(&c.id()) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        c
    }

    #[cfg(windows)]
    fn ping() -> Command {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new("ping");
        c.args(["-n", "60", "127.0.0.1"]).stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
        c
    }

    #[cfg(not(windows))]
    fn ping() -> Command {
        let mut c = Command::new("sleep");
        c.arg("60").stdin(Stdio::null());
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
        #[cfg(windows)]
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
        #[cfg(windows)]
        assert!(ids.iter().all(|id| exe.iter().any(|p| p.processes.iter().any(|x| x.pid == *id))), "{exe:?}");
        let mut all = first[0].clone();
        merge(&mut all, first[1].clone());
        assert_eq!((all.len(), all[0].processes.len()), (1, 2), "one program, two processes");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A program with a window closes when asked; it opens a window: run by hand (`--ignored`).
    #[cfg(windows)]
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

    /// A program ends when asked, also one whose parent has not taken its exit code yet.
    #[cfg(not(windows))]
    #[test]
    fn closes_a_program() {
        let file = std::env::temp_dir().join(format!("sc_close_{}", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        let mut c = hold(&file);
        let found = programs(&file, &[]);
        let r = found.first().map(close);
        let ended = c.try_wait().unwrap().is_some();
        let _ = c.kill();
        let _ = c.wait();
        assert!(matches!(r, Some(Ok(()))) && ended && found[0].closable && found[0].name == "sleep", "{r:?} {found:?}");
        std::fs::remove_file(&file).unwrap();
    }
}
