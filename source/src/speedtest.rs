//! Drive speed test (Preferences → "IO operations"): writes and reads temporary files
//! past the OS cache and stores the result as the device's speed, so the queue knows
//! it before the first copy.

use crate::i18n::tr;
use crate::volume::{self, Kind};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Barrier, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Each direction ends after this long, or when the files are full.
const TIME: Duration = Duration::from_secs(3);
/// Per stream. Below 4 GB together with the others, so FAT32 takes it too.
const MAX_FILE: u64 = 1 << 30;
/// Files smaller than this tell nothing.
const MIN_FILE: u64 = 16 << 20;
/// Parallel streams on flash; the limits the queue keeps are those of parallel jobs.
const STREAMS: usize = 4;
const BLOCK: usize = 4 << 20;
/// Covers every common sector size (unbuffered IO).
const ALIGN: usize = 4096;

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Idle,
    Waiting,
    Running,
    Failed(String),
}

/// One device with all its drives.
#[derive(Clone, Debug)]
pub struct Row {
    /// Keys in `speeds.ini`: several for a volume that spans disks.
    pub keys: Vec<String>,
    pub letters: String,
    pub kind: Kind,
    /// The disk's model or the share's path.
    pub name: String,
    /// Where the test files go: the volume with the most free space.
    root: PathBuf,
    free: u64,
    pub state: State,
}

#[derive(Default)]
struct Test {
    /// The drives the rows were made for.
    drives: Vec<(String, PathBuf)>,
    rows: Vec<Row>,
    /// Devices with copies or deletes on them.
    busy: Vec<String>,
    running: bool,
}

static TEST: Mutex<Option<Test>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);
/// Stops the current measurement: a job started on the device.
static DISTURBED: AtomicBool = AtomicBool::new(false);

fn lock() -> MutexGuard<'static, Option<Test>> {
    let mut g = TEST.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_default();
    g
}

fn with<R>(f: impl FnOnce(&mut Test) -> R) -> R {
    f(lock().get_or_insert_default())
}

/// The devices to test and whether a test runs. The list is made on a thread: a dead
/// network drive must not hold up the UI.
pub fn rows() -> (Vec<Row>, bool) {
    let now = crate::drives::roots();
    with(|t| {
        if t.drives != now && !t.running {
            t.drives.clone_from(&now);
            t.rows.clear();
            std::thread::spawn(move || {
                for (label, root) in &now {
                    let Some(row) = row_of(label, root) else { continue };
                    let current = with(|t| {
                        let ok = t.drives == now;
                        if ok {
                            merge(&mut t.rows, row);
                        }
                        ok
                    });
                    if !current {
                        return;
                    }
                    crate::plugin::request_repaint();
                }
            });
        }
        (t.rows.clone(), t.running)
    })
}

/// None: nothing to test there (optical, tape, no medium, a drive no disk stands behind).
fn row_of(label: &str, root: &Path) -> Option<Row> {
    if crate::drives::no_medium(root) {
        return None;
    }
    let v = volume::of(root)?;
    let skip = matches!(v.kind, Kind::Optical | Kind::OpticalWriter | Kind::Floppy | Kind::Tape);
    // No disk and no share behind it, a cloud drive for one: the test would upload its files.
    let share = if cfg!(windows) { v.id.starts_with(r"\\") && !v.id.starts_with(r"\\?\") } else { v.kind == Kind::Network };
    let virtual_fs = v.disks.is_empty() && v.kind != Kind::Ram && !share;
    let free = free_space(&v.root)?;
    (!skip && !virtual_fs).then(|| Row { keys: v.keys(), letters: if cfg!(windows) { format!("{label}:") } else { label.into() }, kind: v.kind, name: v.name, root: test_folder(root, v.root), free, state: State::Idle })
}

/// Drive letters of one device share a row.
fn merge(rows: &mut Vec<Row>, new: Row) {
    let Some(r) = rows.iter_mut().find(|r| r.keys == new.keys) else {
        rows.push(new);
        return;
    };
    r.letters = format!("{} {}", r.letters, new.letters);
    if new.free > r.free {
        (r.root, r.free) = (new.root, new.free);
    }
}

/// Where a test may write: only root can in the root of a Linux disk, the user can at home.
fn test_folder(drive: &Path, root: PathBuf) -> PathBuf {
    if cfg!(windows) {
        return root;
    }
    let home = crate::util::home();
    if crate::drives::root_of(&home) == crate::drives::root_of(drive) { home } else { drive.to_path_buf() }
}

fn free_space(root: &Path) -> Option<u64> {
    sc_base::space::of(root).ok().map(|s| s.free)
}

/// The queue tells which devices work now; their test would measure the rest only,
/// and would hold up the job.
pub fn set_busy(keys: Vec<String>) {
    with(|t| {
        if t.rows.iter().any(|r| r.state == State::Running && r.keys.iter().any(|k| keys.contains(k))) {
            DISTURBED.store(true, Ordering::Relaxed);
        }
        t.busy = keys;
    });
}

pub fn cancel() {
    CANCEL.store(true, Ordering::Relaxed);
}

/// Tests the devices of `letters` one after the other (None: all of them).
pub fn start(letters: Option<&str>) {
    let started = with(|t| {
        let on = !t.running && !t.rows.is_empty();
        if on {
            t.running = true;
            for r in t.rows.iter_mut().filter(|r| letters.is_none_or(|l| l == r.letters)) {
                r.state = State::Waiting;
            }
        }
        on
    });
    if !started {
        return;
    }
    CANCEL.store(false, Ordering::Relaxed);
    std::thread::spawn(|| {
        while let Some(row) = next() {
            crate::plugin::request_repaint();
            let state = if DISTURBED.load(Ordering::Relaxed) {
                State::Failed(tr("speed_busy").into())
            } else {
                let stop = || CANCEL.load(Ordering::Relaxed) || DISTURBED.load(Ordering::Relaxed);
                match measure(&row.root, row.free, if volume::flash(row.kind) { STREAMS } else { 1 }, &stop) {
                    Ok((write, read)) => {
                        for k in &row.keys {
                            volume::set_tested(k, read, write);
                        }
                        State::Idle
                    }
                    Err(_) if DISTURBED.load(Ordering::Relaxed) => State::Failed(tr("speed_busy").into()),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => State::Idle,
                    Err(e) => State::Failed(e.to_string()),
                }
            };
            with(|t| {
                if let Some(r) = t.rows.iter_mut().find(|r| r.keys == row.keys) {
                    r.state = state;
                }
            });
        }
        crate::plugin::request_repaint();
    });
}

/// The next waiting device, marked as running; None: the test is over.
fn next() -> Option<Row> {
    with(|t| {
        if CANCEL.load(Ordering::Relaxed) {
            t.rows.iter_mut().filter(|r| r.state == State::Waiting).for_each(|r| r.state = State::Idle);
        }
        let Some(r) = t.rows.iter_mut().find(|r| r.state == State::Waiting) else {
            t.running = false;
            return None;
        };
        r.state = State::Running;
        DISTURBED.store(r.keys.iter().any(|k| t.busy.contains(k)), Ordering::Relaxed);
        Some(r.clone())
    })
}

/// The test folder goes with its files, however the test ends.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// (write, read) in bytes per second in a folder of its own under `root`.
/// `Interrupted`: `stop` said so.
fn measure(root: &Path, free: u64, streams: usize, stop: &(dyn Fn() -> bool + Sync)) -> io::Result<(f64, f64)> {
    // At most a quarter of the free space, in whole blocks.
    let size = (free / 4 / streams as u64).min(MAX_FILE) / BLOCK as u64 * BLOCK as u64;
    if size < MIN_FILE {
        return Err(io::ErrorKind::StorageFull.into());
    }
    let path = root.join(format!("~speedtest{}", std::process::id()));
    std::fs::create_dir(&path)?;
    let dir = Dir(path);
    let mut files = Vec::new();
    for i in 0..streams {
        let f = create(&dir.0.join(i.to_string()))?;
        f.set_len(size)?;
        files.push((f, 0u64));
    }
    let write = pass(&mut files, stop, |f, buf, _| f.write_all(buf).map(|()| buf.len()), |f| f.sync_all(), size)?;
    let read = pass(&mut files, stop, |f, buf, left| f.read(&mut buf[..left]), |_| Ok(()), 0)?;
    Ok((write, read))
}

/// A new file past the OS cache that is gone once closed.
#[cfg(windows)]
fn create(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new().read(true).write(true).create_new(true).custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_DELETE_ON_CLOSE).open(path)
}

#[cfg(not(windows))]
fn create(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let open = |flags| std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).custom_flags(flags).open(path);
    // Memory file systems and some network ones have no unbuffered IO.
    let f = open(sc_base::sys::O_DIRECT).or_else(|e| if e.raw_os_error() == Some(sc_base::sys::EINVAL) { open(0) } else { Err(e) });
    // The name goes now, the data with the last handle.
    std::fs::remove_file(path)?;
    f
}

/// Runs `step` on every file at once from its start: up to `limit` bytes, or (0) to
/// where the last pass ended, within `TIME`. Returns the bytes per second of all.
fn pass(files: &mut [(std::fs::File, u64)], stop: &(dyn Fn() -> bool + Sync), step: impl Fn(&mut std::fs::File, &mut [u8], usize) -> io::Result<usize> + Sync, end: impl Fn(&std::fs::File) -> io::Result<()> + Sync, limit: u64) -> io::Result<f64> {
    let gate = Barrier::new(files.len());
    let runs: Vec<io::Result<(u64, Instant, Instant)>> = std::thread::scope(|s| {
        let threads: Vec<_> = files
            .iter_mut()
            .enumerate()
            .map(|(i, (f, reach))| {
                let (gate, step, end) = (&gate, &step, &end);
                s.spawn(move || {
                    let mut raw = noise(i as u64 + 1);
                    let off = raw.as_ptr().align_offset(ALIGN);
                    let buf = &mut raw[off..off + BLOCK];
                    let sought = f.seek(SeekFrom::Start(0));
                    gate.wait();
                    sought?;
                    let to = if limit > 0 { limit } else { *reach };
                    let (t0, mut n) = (Instant::now(), 0u64);
                    while n < to && t0.elapsed() < TIME {
                        if stop() {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        match step(f, buf, (to - n).min(BLOCK as u64) as usize)? {
                            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                            k => n += k as u64,
                        }
                    }
                    end(f)?;
                    *reach = n;
                    Ok((n, t0, Instant::now()))
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(io::Error::other("speed test")))).collect()
    });
    let runs = runs.into_iter().collect::<io::Result<Vec<_>>>()?;
    let (from, to) = (runs.iter().map(|r| r.1).min(), runs.iter().map(|r| r.2).max());
    let secs = from.zip(to).map_or(0.0, |(a, b)| (b - a).as_secs_f64());
    Ok(runs.iter().map(|r| r.0).sum::<u64>() as f64 / secs.max(1e-6))
}

/// A block (and room to align it) that neither a file system nor a controller can compress.
fn noise(seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut v = Vec::with_capacity(BLOCK + ALIGN);
    while v.len() < BLOCK + ALIGN {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

/// Made-up devices for the pictures of the README.
#[cfg(test)]
pub fn demo() {
    let gb = 1e9;
    let list = [("C:", Kind::Nvme, "Fast NVMe SSD 1TB", 6.4 * gb, 4.9 * gb), ("D:", Kind::Hdd, "Archive HDD 8TB", 0.24 * gb, 0.22 * gb), ("E:", Kind::ExtSsd, "Portable SSD 500GB", 0.98 * gb, 0.9 * gb), ("N:", Kind::Network, r"\\nas\media", 0.11 * gb, 0.1 * gb)];
    let rows = list.iter().map(|&(l, kind, name, read, write)| {
        let key = format!("demo-{l}");
        volume::set_tested(&key, read, write);
        Row { keys: vec![key], letters: l.into(), kind, name: name.into(), root: PathBuf::new(), free: 0, state: State::Idle }
    });
    let rows = rows.collect();
    with(|t| (t.drives, t.rows) = (crate::drives::roots(), rows));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_speed_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn measures_and_leaves_nothing() {
        let d = temp("ok");
        // 16 MB per stream: a quick one.
        let (w, r) = measure(&d, 128 << 20, 2, &|| false).unwrap();
        assert!(w > 0.0 && r > 0.0, "{w} {r}");
        assert_eq!(measure(&d, 128 << 20, 2, &|| true).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(measure(&d, 32 << 20, 1, &|| false).unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "test files stayed");
        std::fs::remove_dir(&d).unwrap();
    }

    #[test]
    fn letters_of_a_disk_share_a_row() {
        let row = |l: &str, k: &str, free| Row { keys: vec![k.into()], letters: l.into(), kind: Kind::Ssd, name: String::new(), root: PathBuf::from(l), free, state: State::Idle };
        let mut v = Vec::new();
        for r in [row("C:", "disk0", 5), row("D:", "disk1", 5), row("E:", "disk0", 9)] {
            merge(&mut v, r);
        }
        assert_eq!(v.iter().map(|r| r.letters.as_str()).collect::<Vec<_>>(), ["C: E:", "D:"]);
        assert_eq!(v[0].root, PathBuf::from("E:"));
    }

    fn wait(f: impl Fn(&[Row], bool) -> bool) -> Vec<Row> {
        for _ in 0..600 {
            let (r, running) = rows();
            if f(&r, running) {
                return r;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("{:?}", rows());
    }

    /// The whole way on the system drive: a cancelled test, one given up for a job, a good one.
    #[test]
    #[ignore]
    fn test_from_the_page() {
        let c = if cfg!(windows) { std::env::var("SystemDrive").unwrap() } else { "~".into() };
        let of = |v: &[Row]| v.iter().find(|r| r.letters.contains(&c)).cloned();
        let row = of(&wait(|r, _| of(r).is_some())).unwrap();
        let go = || {
            start(Some(&row.letters));
            wait(|r, _| of(r).unwrap().state == State::Running);
        };
        go();
        cancel();
        assert_eq!(of(&wait(|_, running| !running)).unwrap().state, State::Idle);
        assert_eq!(volume::speed(&row.keys[0]), None);
        go();
        set_busy(row.keys.clone());
        assert_eq!(of(&wait(|_, running| !running)).unwrap().state, State::Failed(tr("speed_busy").into()));
        set_busy(Vec::new());
        go();
        assert_eq!(of(&wait(|_, running| !running)).unwrap().state, State::Idle);
        let s = volume::speed(&row.keys[0]).unwrap();
        assert!(s.read > 0.0 && s.write > 0.0);
        println!("{:?} {s:?}", rows().0);
    }

    /// Prints the speed of this machine's drives: `cargo test speeds_here -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn speeds_here() {
        for r in crate::drives::roots().iter().filter_map(|(l, p)| row_of(l, p)).filter(|r| r.kind != Kind::Network) {
            let t = Instant::now();
            let m = measure(&r.root, r.free, if volume::flash(r.kind) { STREAMS } else { 1 }, &|| false);
            println!("{} {:?} {:?} (write, read) MB/s in {:.1} s", r.letters, r.keys, m.map(|(w, r)| (w as u64 / 1_000_000, r as u64 / 1_000_000)), t.elapsed().as_secs_f32());
        }
    }
}
