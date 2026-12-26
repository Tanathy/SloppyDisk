//! The physical disks of this computer. Each system's module gives the same functions.

use std::io;

#[cfg_attr(windows, path = "device_windows.rs")]
#[cfg_attr(not(windows), path = "device_linux.rs")]
mod system;

pub use system::{grow, hold, info, is_root, least, list, offline, open, refresh, resizes, shrink, tidies, tidy, Hold};

/// A volume the system has on a disk.
#[derive(Clone, PartialEq, Debug)]
pub struct Vol {
    pub start: u64,
    pub len: u64,
    /// Drive letter or mount point; empty: it has none.
    pub at: String,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Info {
    /// What it is opened by: `\\.\PhysicalDrive0`, `/dev/sda`.
    pub path: String,
    pub model: String,
    pub serial: String,
    pub bus: &'static str,
    pub size: u64,
    pub sector: u32,
    pub physical: u32,
    /// A disk with heads to move, not flash; None: it does not say.
    pub spins: Option<bool>,
    pub read_only: bool,
    /// The running system is on it.
    pub system: bool,
    pub vols: Vec<Vol>,
}

impl Info {
    /// Still the disk it was: another one may have got its number since.
    pub fn same(&self, o: &Info) -> bool {
        (&self.path, &self.model, &self.serial, self.size, self.sector) == (&o.path, &o.model, &o.serial, o.size, o.sector)
    }
}

/// A volume that something else uses.
fn busy(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::ResourceBusy, name.to_string())
}

/// Runs one of the system's own tools; its last words are the error.
fn run(c: &mut std::process::Command, fine: &[i32]) -> io::Result<String> {
    let o = c.stdin(std::process::Stdio::null()).output()?;
    if o.status.code().is_some_and(|c| fine.contains(&c)) {
        return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
    }
    let said = if o.stderr.is_empty() { &o.stdout } else { &o.stderr };
    Err(io::Error::other(String::from_utf8_lossy(said).trim().to_string()))
}

/// `run` for what takes long: ended as soon as `stopped` says so.
fn run_until(c: &mut std::process::Command, stopped: &dyn Fn() -> bool) -> io::Result<()> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut out = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    // Read as it comes: a full pipe would stop the tool.
    let said = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.read_to_end(&mut b);
        b
    });
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if stopped() {
            child.kill()?;
            child.wait()?;
            return Err(io::ErrorKind::Interrupted.into());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    if status.success() {
        return Ok(());
    }
    // Some of them write in two bytes a letter.
    let said: Vec<u8> = said.join().unwrap_or_default().into_iter().filter(|b| *b != 0).collect();
    let said = String::from_utf8_lossy(&said);
    Err(io::Error::other(said.lines().rfind(|l| !l.trim().is_empty()).map_or(status.to_string(), |l| l.trim().to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::Disk;
    use crate::clone::{base, look, random, run, Done, Fail, Job, Mode, Place, Target};
    use crate::engine::{Phase, Watch};
    use crate::plan::layout;
    use crate::vdisk::Format;

    struct Quiet;
    impl Watch for Quiet {
        fn at(&self, _: Phase, _: u64, _: u64) {}
        fn stopped(&self) -> bool {
            false
        }
    }

    /// Runs a command once the copying is under way.
    struct Pull(String, std::sync::Once);
    impl Watch for Pull {
        fn at(&self, _: Phase, done: u64, _: u64) {
            if done > 0 {
                self.1.call_once(|| {
                    let (shell, flag) = if cfg!(windows) { ("powershell", "-Command") } else { ("sh", "-c") };
                    super::run(std::process::Command::new(shell).args([flag, &self.0]), &[0]).unwrap();
                });
            }
        }
        fn stopped(&self) -> bool {
            false
        }
    }

    /// This computer's own, only asked and read.
    #[test]
    fn disks_here() {
        let v = list();
        assert!(v.windows(2).all(|w| w[0].path != w[1].path));
        for i in &v {
            println!("{i:?}");
            assert!(i.size > 0 && i.physical >= i.sector && i.vols.iter().all(|v| v.start + v.len <= i.size));
            assert!(info(&i.path).is_some_and(|n| n.same(i)));
            match open(i, false) {
                Ok(mut d) => println!("{:?}", d.read(0, &mut vec![0; i.sector as usize]).and_then(|()| look(&mut d)).map(|l| l.parts)),
                Err(e) => println!("{e}"),
            }
        }
    }

    fn job(from: Place, part: Option<usize>, to: Target, grow: Option<usize>) -> Job {
        let seen = look(&mut *from.open().unwrap()).unwrap();
        let (size, sector, physical) = match &to {
            Target::Disk(i) | Target::Part(i, _) => (i.size, i.sector, i.physical),
            Target::File { size, sector, .. } => (*size, *sector, *sector),
        };
        let table = match to {
            Target::Part(..) => None,
            _ => base(&seen, part, random()).map(|t| layout(&t, &t.parts.iter().map(|p| p.len).collect::<Vec<_>>(), size, sector, physical, grow).unwrap()),
        };
        Job { from, seen, part, to, table, shrink: Vec::new(), grow, tidy: false, mode: Mode { raw: false, verify: true } }
    }

    fn done(j: &Job) -> Done {
        let d = run(j, &Quiet).unwrap();
        println!("{:?}", d);
        assert!(d.report.whole() && d.report.verified);
        d
    }

    /// The steps of SC_CLONE ("disk A B", "tidy A B", "part A n B start", "save A file", "load file A",
    /// "shrink A n B start megabytes", "busy A B",
    /// "gone A B command that takes one away"), one a line, on disks made for it: they are written over.
    /// Refuses whatever is no virtual disk.
    #[test]
    #[ignore]
    fn on_real_devices() {
        let disk = |p: &str| {
            let i = info(p).unwrap();
            assert!(i.bus == "Virtual" && i.model.contains("Virtual Disk") || i.path.starts_with("/dev/loop"), "{i:?}");
            assert!(i.size < 8 << 30 && !i.system, "{i:?}");
            i
        };
        for l in std::env::var("SC_CLONE").unwrap().lines() {
            println!("== {l}");
            let w: Vec<&str> = l.split_whitespace().collect();
            match w[0] {
                "disk" => {
                    let last = look(&mut open(&disk(w[1]), false).unwrap()).unwrap().parts.len() - 1;
                    done(&job(Place::Disk(disk(w[1])), None, Target::Disk(disk(w[2])), Some(last)));
                }
                "tidy" => {
                    let j = Job { tidy: true, ..job(Place::Disk(disk(w[1])), None, Target::Disk(disk(w[2])), Some(0)) };
                    assert_eq!(done(&j).notes, []);
                }
                "part" => _ = done(&job(Place::Disk(disk(w[1])), Some(w[2].parse().unwrap()), Target::Part(disk(w[3]), w[4].parse().unwrap()), None)),
                "save" => {
                    let i = disk(w[1]);
                    let (size, sector) = (i.size, i.sector);
                    done(&job(Place::Disk(i), None, Target::File { path: w[2].into(), format: Format::Vhdx, dynamic: true, size, sector }, None));
                }
                "load" => _ = done(&job(Place::Image(w[1].into()), None, Target::Disk(disk(w[2])), None)),
                "busy" => assert!(matches!(run(&job(Place::Disk(disk(w[1])), None, Target::Disk(disk(w[2])), None), &Quiet), Err(Fail::Busy(_)))),
                "gone" => {
                    let mut j = job(Place::Disk(disk(w[1])), None, Target::Disk(disk(w[2])), None);
                    j.mode.raw = true;
                    let r = run(&j, &Pull(w[3..].join(" "), std::sync::Once::new()));
                    assert!(matches!(r, Err(Fail::Gone)), "{r:?}");
                }
                "shrink" => {
                    let (a, n) = (disk(w[1]), w[2].parse::<usize>().unwrap());
                    let p = look(&mut open(&a, false).unwrap()).unwrap().parts[n].clone();
                    let least = least(&a, p.start, p.fs.unwrap()).unwrap();
                    let to = w[5].parse::<u64>().unwrap() << 20;
                    println!("least {least} of {}", p.len);
                    assert!(least < to && to < p.len);
                    let j = Job { shrink: vec![(n, to)], ..job(Place::Disk(a.clone()), Some(n), Target::Part(disk(w[3]), w[4].parse().unwrap()), None) };
                    done(&j);
                }
                _ => panic!("{l}"),
            }
        }
    }
}
