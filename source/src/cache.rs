//! Smart Cache: copies from one slow drive share a single reader. It loads their
//! small files into a memory bucket common to all slow drives, and each copy writes
//! from there to its own target. A file that goes to several targets is read once.
//! What does not go through memory (too large, dropped to make room) is copied from
//! a finished copy on a fast target when there is one (a twin), else from the slow
//! drive, one file at a time. Every loaded file carries a CRC, checked on the target.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

const MB: u64 = 1_000_000;
/// Share of the bucket emptied at once when a copy waits for room.
const DROP_SHARE: u64 = 16;
const TICK: Duration = Duration::from_millis(100);

/// The preferences: bucket size (0: off) and largest file that goes through it, in bytes.
static LIMITS: Mutex<(u64, u64)> = Mutex::new((0, 0));
/// Bytes in memory for all drives.
static USED: AtomicU64 = AtomicU64::new(0);
static DRIVES: Mutex<Option<HashMap<String, Arc<Shared>>>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set_limits(bucket_mb: u32, file_mb: u32) {
    // The tests set their own.
    if cfg!(test) {
        return;
    }
    *lock(&LIMITS) = (bucket_mb as u64 * MB, file_mb as u64 * MB);
}

/// Takes `size` bytes of the bucket, if they fit: within the bucket, and never more
/// than half of the memory that is free now.
fn reserve(size: u64) -> bool {
    let bucket = lock(&LIMITS).0;
    size <= free_memory() / 2 && USED.try_update(Ordering::Relaxed, Ordering::Relaxed, |used| used.checked_add(size).filter(|n| *n <= bucket)).is_ok()
}

fn free_memory() -> u64 {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        load: u32,
        total_phys: u64,
        avail_phys: u64,
        rest: [u64; 5],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(s: *mut MemoryStatusEx) -> i32;
    }
    let mut s = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, avail_phys: 0, rest: [0; 5] };
    // SAFETY: `s` has the documented layout and its length is set.
    if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 { 0 } else { s.avail_phys }
}

/// A file in memory; its bytes leave the bucket with the last user.
pub struct Loaded {
    pub bytes: Vec<u8>,
    pub crc: u32,
    pub modified: Option<SystemTime>,
}

impl Drop for Loaded {
    fn drop(&mut self) {
        USED.fetch_sub(self.bytes.len() as u64, Ordering::Relaxed);
    }
}

enum State {
    /// To be loaded.
    Planned,
    Loading,
    Ready(Arc<Loaded>),
    /// Not through memory: too large, dropped, or not readable as plain bytes.
    Direct,
}

/// Which file it is on its volume, whatever its name.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FileId {
    volume: u64,
    id: [u8; 16],
}

/// The file's id and the time of its last change of any kind (NTFS ChangeTime: also
/// set by renames and by writes that put the date back). None: the volume has none.
fn mark(f: &fs::File) -> Option<(FileId, i64)> {
    #[repr(C)]
    #[derive(Default)]
    struct BasicInfo {
        created: i64,
        accessed: i64,
        written: i64,
        changed: i64,
        attributes: u32,
    }
    const FILE_BASIC_INFO: i32 = 0;
    let mut b = BasicInfo::default();
    let id = file_id(f)?;
    (info(f, FILE_BASIC_INFO, &mut b) && b.changed != 0).then_some((id, b.changed))
}

pub fn file_id(f: &fs::File) -> Option<FileId> {
    #[repr(C)]
    #[derive(Default)]
    struct IdInfo {
        volume: u64,
        id: [u8; 16],
    }
    const FILE_ID_INFO: i32 = 18;
    let mut i = IdInfo::default();
    info(f, FILE_ID_INFO, &mut i).then_some(FileId { volume: i.volume, id: i.id })
}

/// `T` is the structure of information class `class`.
fn info<T>(f: &fs::File, class: i32, out: &mut T) -> bool {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandleEx(h: *mut c_void, class: i32, out: *mut c_void, size: u32) -> i32;
    }
    // SAFETY: an open handle and a buffer of the given size.
    unsafe { GetFileInformationByHandleEx(f.as_raw_handle(), class, (out as *mut T).cast(), std::mem::size_of::<T>() as u32) != 0 }
}

/// A finished copy of a file on a fast target.
struct Twin {
    path: PathBuf,
    /// Another one now: something replaced or changed the copy.
    mark: (FileId, i64),
    /// Copies being made from it.
    users: usize,
}

struct File {
    size: u64,
    state: State,
    /// Known once loaded.
    crc: Option<u32>,
    /// A copy of it failed its check: the next ones are checked whatever the preferences say.
    suspect: bool,
    /// The copies that still need it.
    wanted: Vec<u64>,
    twins: Vec<Twin>,
}

#[derive(Default)]
struct Job {
    /// Its files in copy order.
    files: Vec<Arc<Path>>,
    /// The next one to load, and the one it is at.
    load: usize,
    at: usize,
    /// Loaded for it and not copied yet.
    ahead: u64,
    /// It waits for a file that is not loaded.
    starved: bool,
}

#[derive(Default)]
struct Drive {
    files: HashMap<Arc<Path>, File>,
    jobs: HashMap<u64, Job>,
    /// Who may read the drive: the first in line does (the first two with `both`), the
    /// others wait.
    line: VecDeque<u64>,
    next_ticket: u64,
    reader: bool,
    /// A network share: two files at once may be faster than one.
    network: bool,
    both: bool,
    trial: Trial,
    /// Turns whose file is being checked: what they read is not counted.
    checking: Vec<u64>,
    /// Fewer than two in line since then.
    alone: Option<Instant>,
    /// Bytes read so far.
    read: u64,
}

/// Whether two files at once are read faster than one: measured while a second waits.
#[derive(Default, Clone, Copy)]
enum Trial {
    #[default]
    Idle,
    /// One file at a time, since then and from so many bytes.
    One(Instant, u64),
    /// Two at a time, not measured yet; and the speed of one.
    Start(Instant, f64),
    Two(Instant, u64, f64),
    Over,
}

/// How long each side of the trial is measured, and how long two streams take to get going.
const TRIAL: Duration = Duration::from_secs(4);
const GET_GOING: Duration = Duration::from_secs(2);
/// A copy leaves the line for a moment between two files.
const GAP: Duration = Duration::from_secs(1);
/// Two streams stay if they bring this much more.
const WORTH: f64 = 1.15;

impl Drive {
    fn may_read(&self, ticket: u64) -> bool {
        self.line.iter().take(1 + self.both as usize).any(|t| *t == ticket)
    }

    /// Moves the trial on; true if the places in line changed.
    fn try_two(&mut self, now: Instant) -> bool {
        if !self.network {
            return false;
        }
        let was = self.both;
        if self.line.len() >= 2 {
            self.alone = None;
        } else if now.duration_since(*self.alone.get_or_insert(now)) < GAP {
            return false;
        }
        let speed = |since: Instant, from: u64| self.read.saturating_sub(from) as f64 / now.duration_since(since).as_secs_f64();
        self.trial = match self.trial {
            Trial::Over => return false,
            // It says something only while there are two to read.
            _ if self.alone.is_some() || !self.checking.is_empty() => {
                self.both = false;
                Trial::Idle
            }
            Trial::Idle => Trial::One(now, self.read),
            Trial::One(since, from) if now.duration_since(since) >= TRIAL => {
                self.both = true;
                Trial::Start(now, speed(since, from))
            }
            Trial::Start(since, one) if now.duration_since(since) >= GET_GOING => Trial::Two(now, self.read, one),
            Trial::Two(since, from, one) if now.duration_since(since) >= TRIAL => {
                self.both = speed(since, from) > one * WORTH;
                Trial::Over
            }
            t => t,
        };
        self.both != was
    }
}

#[derive(Default)]
struct Shared {
    drive: Mutex<Drive>,
    changed: Condvar,
}

/// The right to read the slow drive, for one file.
pub struct Turn {
    on: Arc<Shared>,
    ticket: u64,
}

impl Turn {
    /// `n` bytes were read; false if the turn is over: two at once were no faster.
    pub fn read(&self, n: u64) -> bool {
        let mut d = lock(&self.on.drive);
        d.read += n;
        if d.try_two(Instant::now()) {
            self.on.changed.notify_all();
        }
        d.may_read(self.ticket)
    }

    /// From here to its end the turn only checks a file.
    pub fn check(&self) {
        lock(&self.on.drive).checking.push(self.ticket);
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut d = lock(&self.on.drive);
        d.line.retain(|t| *t != self.ticket);
        d.checking.retain(|t| *t != self.ticket);
        drop(d);
        self.on.changed.notify_all();
    }
}

fn turn(on: &Arc<Shared>, stop: &dyn Fn() -> bool) -> Option<Turn> {
    let mut d = lock(&on.drive);
    d.next_ticket += 1;
    let ticket = d.next_ticket;
    d.line.push_back(ticket);
    while !d.may_read(ticket) {
        if d.try_two(Instant::now()) {
            on.changed.notify_all();
            continue;
        }
        if stop() {
            d.line.retain(|t| *t != ticket);
            on.changed.notify_all();
            return None;
        }
        d = on.changed.wait_timeout(d, TICK).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(d);
    Some(Turn { on: on.clone(), ticket })
}

/// Bytes read so far from the slow drive `key` while copies share it.
pub fn read_from(key: &str) -> Option<u64> {
    let on = lock(&DRIVES).as_ref()?.get(key)?.clone();
    let n = lock(&on.drive).read;
    Some(n)
}

/// Where a copy gets a file from.
pub enum Take {
    Memory(Arc<Loaded>),
    Twin(TwinUse),
    /// The slow drive itself, in turn.
    Drive(Turn),
    /// The copy was cancelled while it waited.
    Stopped,
}

pub struct TwinUse {
    on: Arc<Shared>,
    file: PathBuf,
    pub path: PathBuf,
    /// Known if the file was loaded once.
    pub crc: Option<u32>,
    /// Keeps writers off the twin until the copy from it is done.
    _hold: fs::File,
}

impl Drop for TwinUse {
    fn drop(&mut self) {
        let mut d = lock(&self.on.drive);
        if let Some(t) = d.files.get_mut(self.file.as_path()).and_then(|f| f.twins.iter_mut().find(|t| t.path == self.path)) {
            t.users = t.users.saturating_sub(1);
        }
    }
}

/// One copy job's end of the cache.
pub struct Feed {
    on: Arc<Shared>,
    key: String,
    id: u64,
    /// Its target is a fast drive that keeps everything a file has.
    twins: bool,
}

impl Feed {
    /// Joins the copies from drive `key`. `id` is the job's, `twins`: its finished
    /// files may serve the others.
    pub fn join(key: &str, id: u64, twins: bool) -> Feed {
        let mut g = lock(&DRIVES);
        let on = g.get_or_insert_with(HashMap::new).entry(key.to_string()).or_default().clone();
        lock(&on.drive).jobs.insert(id, Job::default());
        Feed { on, key: key.to_string(), id, twins }
    }

    /// The drive is a network share.
    pub fn network(&self) {
        lock(&self.on.drive).network = true;
    }

    /// Announces a file in copy order; the reader loads it when its turn comes.
    pub fn plan(&self, src: &Path, size: u64) {
        let (bucket, max) = *lock(&LIMITS);
        let mut d = lock(&self.on.drive);
        let path: Arc<Path> = match d.files.get_key_value(src) {
            Some((k, _)) => k.clone(),
            None => src.into(),
        };
        let direct = size > max.min(bucket);
        let f = d.files.entry(path.clone()).or_insert_with(|| File { size, state: if direct { State::Direct } else { State::Planned }, crc: None, suspect: false, wanted: Vec::new(), twins: Vec::new() });
        f.wanted.push(self.id);
        let ready = matches!(f.state, State::Ready(_)).then_some(f.size);
        if let Some(j) = d.jobs.get_mut(&self.id) {
            j.files.push(path);
            j.ahead += ready.unwrap_or(0);
        }
        if !d.reader {
            d.reader = true;
            let on = self.on.clone();
            std::thread::spawn(move || read_ahead(&on));
        }
        self.on.changed.notify_all();
    }

    /// Where to copy `src` from; waits for the reader or for a turn on the drive.
    pub fn take(&self, src: &Path, stop: &dyn Fn() -> bool) -> Take {
        let mut d = lock(&self.on.drive);
        if let Some(j) = d.jobs.get_mut(&self.id) {
            // Files come in order, except those put off for a question.
            if let Some(i) = j.files[j.at..].iter().take(1000).position(|f| **f == *src) {
                j.at += i;
            }
        }
        loop {
            if stop() {
                self.starve(&mut d, false);
                return Take::Stopped;
            }
            match d.files.get(src).map(|f| &f.state) {
                Some(State::Ready(l)) => {
                    let l = l.clone();
                    self.starve(&mut d, false);
                    return Take::Memory(l);
                }
                Some(State::Loading) => {}
                Some(State::Planned) if d.files[src].wanted.contains(&self.id) => {}
                _ => break,
            }
            if self.has_twin(&d, src) {
                break;
            }
            self.starve(&mut d, true);
            self.on.changed.notify_all();
            d = self.on.changed.wait_timeout(d, TICK).unwrap_or_else(|e| e.into_inner()).0;
        }
        self.starve(&mut d, false);
        drop(d);
        if let Some(t) = self.twin(src) {
            return Take::Twin(t);
        }
        let Some(turn) = turn(&self.on, stop) else { return Take::Stopped };
        // Another copy may have finished it while this one stood in line.
        match self.twin(src) {
            Some(t) => Take::Twin(t),
            None => Take::Drive(turn),
        }
    }

    fn starve(&self, d: &mut Drive, on: bool) {
        if let Some(j) = d.jobs.get_mut(&self.id) {
            j.starved = on;
        }
    }

    fn has_twin(&self, d: &Drive, src: &Path) -> bool {
        d.files.get(src).is_some_and(|f| !f.twins.is_empty())
    }

    /// The least used finished copy that is still what was written.
    fn twin(&self, src: &Path) -> Option<TwinUse> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        loop {
            let (path, crc, known) = {
                let mut d = lock(&self.on.drive);
                let f = d.files.get_mut(src)?;
                let t = f.twins.iter_mut().min_by_key(|t| t.users)?;
                t.users += 1;
                (t.path.clone(), f.crc, t.mark)
            };
            let hold = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path).ok().filter(|h| {
                mark(h) == Some(known)
                    && match (fs::metadata(src), h.metadata()) {
                        (Ok(a), Ok(b)) => a.len() == b.len() && crate::copy::same_time(a.modified().ok(), b.modified().ok()),
                        _ => false,
                    }
            });
            if let Some(hold) = hold {
                return Some(TwinUse { on: self.on.clone(), file: src.to_path_buf(), path, crc, _hold: hold });
            }
            let mut d = lock(&self.on.drive);
            if let Some(f) = d.files.get_mut(src) {
                f.twins.retain(|x| x.path != path || x.mark != known);
                // The reader has passed it because of the twin and does not come back.
                if f.twins.is_empty() && matches!(f.state, State::Planned) {
                    f.state = State::Direct;
                }
            }
            drop(d);
            self.on.changed.notify_all();
        }
    }

    /// `src` was copied to `dst`, whole and checked, as the file `id`. `from_drive`: read
    /// from the slow drive, maybe changed since it was loaded.
    pub fn copied(&self, src: &Path, dst: &Path, id: Option<FileId>, from_drive: bool) {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        let twin = if self.twins { fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).open(dst).ok().and_then(|f| mark(&f)) } else { None };
        // Another id: another job has replaced it already.
        let twin = twin.filter(|m| Some(m.0) == id);
        if let Some(f) = lock(&self.on.drive).files.get_mut(src) {
            if from_drive {
                f.crc = None;
            }
            if let Some(mark) = twin {
                f.twins.push(Twin { path: dst.to_path_buf(), mark, users: 0 });
            }
        }
        self.on.changed.notify_all();
    }

    /// The memory copy or the twin gave a wrong file: it is read from the drive again.
    pub fn distrust(&self, src: &Path) {
        let mut d = lock(&self.on.drive);
        drop_file(&mut d, src);
        if let Some(f) = d.files.get_mut(src) {
            f.crc = None;
            f.suspect = true;
            f.twins.clear();
        }
    }

    pub fn suspect(&self, src: &Path) -> bool {
        lock(&self.on.drive).files.get(src).is_some_and(|f| f.suspect)
    }

    /// The job is through with `src` for now (copied, skipped, or put off).
    pub fn release(&self, src: &Path) {
        let mut d = lock(&self.on.drive);
        let Some(f) = d.files.get_mut(src) else { return };
        let Some(i) = f.wanted.iter().position(|w| *w == self.id) else { return };
        f.wanted.swap_remove(i);
        let size = if matches!(f.state, State::Ready(_)) { f.size } else { 0 };
        if f.wanted.is_empty() && size > 0 {
            f.state = State::Direct;
        }
        if let Some(j) = d.jobs.get_mut(&self.id) {
            j.ahead = j.ahead.saturating_sub(size);
        }
        self.on.changed.notify_all();
    }

    /// Waits for a turn on the slow drive (a comparison reads it outside the cache).
    pub fn turn(&self, stop: &dyn Fn() -> bool) -> Option<Turn> {
        turn(&self.on, stop)
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let mut g = lock(&DRIVES);
        let mut d = lock(&self.on.drive);
        d.jobs.remove(&self.id);
        if d.jobs.is_empty() {
            d.files.clear();
            if let Some(m) = g.as_mut() {
                m.remove(&self.key);
            }
        } else {
            for f in d.files.values_mut().filter(|f| f.wanted.contains(&self.id)) {
                f.wanted.retain(|w| *w != self.id);
                if f.wanted.is_empty() && matches!(f.state, State::Ready(_)) {
                    f.state = State::Direct;
                }
            }
        }
        drop(d);
        self.on.changed.notify_all();
    }
}

/// Takes a file out of memory; whoever still needs it reads it elsewhere.
fn drop_file(d: &mut Drive, src: &Path) {
    let Some(f) = d.files.get_mut(src) else { return };
    let size = if matches!(f.state, State::Ready(_)) { f.size } else { 0 };
    f.state = State::Direct;
    let wanted = f.wanted.clone();
    for id in wanted {
        if let Some(j) = d.jobs.get_mut(&id) {
            j.ahead = j.ahead.saturating_sub(size);
        }
    }
}

/// Empties a part of the bucket while a copy waits: the files needed last go first.
fn make_room(d: &mut Drive, need: u64) {
    let mut order: HashMap<Arc<Path>, usize> = HashMap::new();
    for j in d.jobs.values() {
        for (i, f) in j.files[j.at.min(j.files.len())..j.load.max(j.at).min(j.files.len())].iter().enumerate() {
            let at = order.entry(f.clone()).or_insert(i);
            *at = (*at).min(i);
        }
    }
    let mut ready: Vec<(usize, Arc<Path>, u64)> = d.files.iter().filter(|(_, f)| matches!(f.state, State::Ready(_))).map(|(k, f)| (order.get(k).copied().unwrap_or(usize::MAX), k.clone(), f.size)).collect();
    ready.sort_by_key(|x| std::cmp::Reverse(x.0));
    let target = need.max(lock(&LIMITS).0 / DROP_SHARE);
    let mut freed = 0;
    for (_, path, size) in ready {
        if freed >= target {
            break;
        }
        drop_file(d, &path);
        freed += size;
    }
}

/// The next file to load: for the copy with the least loaded ahead of it.
fn next_file(d: &mut Drive) -> Option<(Arc<Path>, u64)> {
    let mut ids: Vec<(u64, u64)> = d.jobs.iter().map(|(id, j)| (j.ahead, *id)).collect();
    ids.sort_unstable();
    for (_, id) in ids {
        let Some(j) = d.jobs.get_mut(&id) else { continue };
        j.load = j.load.max(j.at);
        while let Some(path) = j.files.get(j.load) {
            match d.files.get(path) {
                Some(f) if matches!(f.state, State::Planned) && f.twins.is_empty() && f.wanted.contains(&id) => return Some((path.clone(), f.size)),
                _ => j.load += 1,
            }
        }
    }
    None
}

/// The reader of one slow drive; ends with the last copy from it.
fn read_ahead(on: &Arc<Shared>) {
    let mut d = lock(&on.drive);
    loop {
        if d.jobs.is_empty() {
            d.reader = false;
            return;
        }
        let Some((path, size)) = next_file(&mut d) else {
            d = on.changed.wait_timeout(d, TICK).unwrap_or_else(|e| e.into_inner()).0;
            continue;
        };
        // Counted before the read, so that readers of other drives see it.
        if !reserve(size) {
            // A copy without a file does not wait for a slower one: its files give way.
            if d.jobs.values().any(|j| j.starved) {
                make_room(&mut d, size);
                if reserve(size) {
                    USED.fetch_sub(size, Ordering::Relaxed);
                } else {
                    // Other drives (or programs) hold the memory: past the bucket.
                    drop_file(&mut d, &path);
                    on.changed.notify_all();
                }
            } else {
                d = on.changed.wait_timeout(d, TICK).unwrap_or_else(|e| e.into_inner()).0;
            }
            continue;
        }
        if let Some(f) = d.files.get_mut(&path) {
            f.state = State::Loading;
        }
        drop(d);
        let got = turn(on, &|| false).and_then(|turn| {
            let l = load(&path, size);
            turn.read(size);
            l
        });
        d = lock(&on.drive);
        if got.is_none() {
            USED.fetch_sub(size, Ordering::Relaxed);
        }
        let Some(f) = d.files.get_mut(&path) else { continue };
        match got {
            Some(l) if !f.wanted.is_empty() => {
                f.crc = Some(l.crc);
                f.state = State::Ready(Arc::new(l));
                let wanted = f.wanted.clone();
                for id in wanted {
                    if let Some(j) = d.jobs.get_mut(&id) {
                        j.ahead += size;
                    }
                }
            }
            _ => f.state = State::Direct,
        }
        on.changed.notify_all();
    }
}

/// Reads a file of `size` bytes; None if it changed, failed, or holds more than its
/// bytes (alternate streams, encryption): the system copier takes those.
fn load(path: &Path, size: u64) -> Option<Loaded> {
    use std::os::windows::fs::MetadataExt;
    const ENCRYPTED: u32 = 0x4000;
    let md = fs::metadata(path).ok()?;
    if md.len() != size || md.file_attributes() & ENCRYPTED != 0 || has_streams(path) {
        return None;
    }
    let read = || -> io::Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(size as usize);
        fs::File::open(path)?.take(size + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let bytes = read().ok().filter(|b| b.len() as u64 == size)?;
    let crc = crc32fast::hash(&bytes);
    Some(Loaded { bytes, crc, modified: md.modified().ok() })
}

/// Also true if it cannot be told.
fn has_streams(path: &Path) -> bool {
    use std::ffi::c_void;
    const ERROR_HANDLE_EOF: i32 = 38;
    /// The file system has no streams (FAT).
    const ERROR_INVALID_PARAMETER: i32 = 87;
    #[repr(C)]
    struct FindStreamData {
        size: i64,
        name: [u16; 296],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn FindFirstStreamW(name: *const u16, level: i32, data: *mut FindStreamData, flags: u32) -> *mut c_void;
        fn FindNextStreamW(h: *mut c_void, data: *mut FindStreamData) -> i32;
        fn FindClose(h: *mut c_void) -> i32;
    }
    let name = crate::copy::wide(path);
    let mut data = FindStreamData { size: 0, name: [0; 296] };
    // SAFETY: a NUL-terminated name and a buffer of the documented layout; the
    // handle is closed.
    unsafe {
        let h = FindFirstStreamW(name.as_ptr(), 0, &mut data, 0);
        if h as isize == -1 {
            return !matches!(io::Error::last_os_error().raw_os_error(), Some(ERROR_HANDLE_EOF | ERROR_INVALID_PARAMETER));
        }
        let more = FindNextStreamW(h, &mut data) != 0 || io::Error::last_os_error().raw_os_error() != Some(ERROR_HANDLE_EOF);
        FindClose(h);
        more
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    /// The bucket is common: one test at a time.
    fn alone(bucket: u64, file: u64) -> MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        let g = lock(&ONE);
        *lock(&LIMITS) = (bucket, file);
        g
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_cache_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn go() -> bool {
        false
    }

    #[test]
    fn two_copies_share_one_read() {
        let _g = alone(1000, 100);
        let d = dir("share");
        let (small, big) = (d.join("a"), d.join("b"));
        fs::write(&small, [1; 50]).unwrap();
        fs::write(&big, [2; 200]).unwrap();
        let (a, b) = (Feed::join("t-share", 1, true), Feed::join("t-share", 2, false));
        for f in [&a, &b] {
            f.plan(&small, 50);
            f.plan(&big, 200);
        }
        let (Take::Memory(x), Take::Memory(y)) = (a.take(&small, &go), b.take(&small, &go)) else { panic!("not in memory") };
        assert!(Arc::ptr_eq(&x, &y));
        assert_eq!(x.crc, crc32fast::hash(&[1; 50]));
        drop((x, y));
        a.release(&small);
        assert_eq!(USED.load(Ordering::Relaxed), 50);
        b.release(&small);
        assert_eq!(USED.load(Ordering::Relaxed), 0);
        // The large one comes from the drive, then from the first finished copy.
        let Take::Drive(t) = a.take(&big, &go) else { panic!("not from the drive") };
        let copy = d.join("b2");
        fs::copy(&big, &copy).unwrap();
        drop(t);
        a.copied(&big, &copy, id(&copy), true);
        let Take::Twin(t) = b.take(&big, &go) else { panic!("no twin") };
        assert_eq!(t.path, copy);
        drop(t);
        // A changed copy serves nobody.
        fs::write(&copy, [3; 7]).unwrap();
        assert!(matches!(b.take(&big, &go), Take::Drive(_)));
        drop((a, b));
        assert!(!lock(&DRIVES).as_ref().unwrap().contains_key("t-share"));
        fs::remove_dir_all(&d).unwrap();
    }

    /// A copy that stands still fills the bucket; the other goes on, and the bucket holds.
    #[test]
    fn a_slow_copy_gives_way() {
        let _g = alone(1000, 100);
        let d = dir("slow");
        let files: Vec<PathBuf> = (0..60).map(|i| d.join(format!("{i:02}"))).collect();
        for f in &files {
            fs::write(f, [7; 100]).unwrap();
        }
        let (fast, slow) = (Feed::join("t-slow", 1, false), Feed::join("t-slow", 2, false));
        for f in &files {
            slow.plan(f, 100);
            fast.plan(f, 100);
        }
        for f in &files {
            assert!(!matches!(fast.take(f, &go), Take::Stopped));
            assert!(USED.load(Ordering::Relaxed) <= 1000);
            fast.release(f);
        }
        for f in &files {
            assert!(!matches!(slow.take(f, &go), Take::Stopped));
            slow.release(f);
        }
        drop((fast, slow));
        assert_eq!(USED.load(Ordering::Relaxed), 0);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_with_streams_is_left_to_the_system_copier() {
        let _g = alone(1000, 100);
        let d = dir("ads");
        let f = d.join("a");
        fs::write(&f, b"x").unwrap();
        assert!(load(&f, 1).is_some_and(|l| { USED.fetch_add(1, Ordering::Relaxed); l.bytes == b"x" }));
        fs::write(format!("{}:more", f.display()), b"y").unwrap();
        assert!(load(&f, 1).is_none());

        let deep = (0..6).fold(d.clone(), |d, _| d.join("x".repeat(60)));
        fs::create_dir_all(&deep).unwrap();
        let f = deep.join("a");
        fs::write(&f, b"x").unwrap();
        assert!(!has_streams(&f));
        let mut stream = f.clone().into_os_string();
        stream.push(":more");
        fs::write(stream, b"y").unwrap();
        assert!(has_streams(&f));
        assert!(has_streams(&d.join("none")));
        fs::remove_dir_all(&d).unwrap();
    }

    /// Copies `src` to `dst` as job `id` on the slow drive `key`; its problems.
    fn copy(key: &str, id: u64, src: &Path, dst: &Path) -> Vec<(PathBuf, String)> {
        let p = crate::ops::Progress::default();
        *lock(&p.engine.cache) = Some(crate::copy::CacheUse { key: key.into(), id, twins: true, network: false });
        crate::copy::job_with(vec![src.to_path_buf()], dst.to_path_buf(), false, crate::copy::RuleSet::new("t"), Default::default())(&p).unwrap();
        assert_eq!(p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
        let r = lock(&p.engine.report).clone();
        r
    }

    /// One folder to several targets at once: small files, a large one, dates kept.
    #[test]
    fn a_folder_goes_to_many_targets() {
        let _g = alone(5000, 1000);
        let d = dir("many");
        let src = d.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        let body = |i: usize| vec![i as u8; i * 97 % 1000];
        for i in 0..40 {
            fs::write(src.join("sub").join(format!("{i}")), body(i)).unwrap();
        }
        fs::write(src.join("large"), vec![9; 3_000_000]).unwrap();
        std::thread::scope(|s| {
            for n in 0..8u64 {
                let (d, src) = (&d, &src);
                s.spawn(move || {
                    let dst = d.join(format!("t{n}"));
                    fs::create_dir_all(&dst).unwrap();
                    assert!(copy("t-many", n, src, &dst).is_empty());
                });
            }
        });
        for n in 0..8 {
            let t = d.join(format!("t{n}")).join("src");
            for i in 0..40 {
                assert_eq!(fs::read(t.join("sub").join(format!("{i}"))).unwrap(), body(i));
            }
            assert_eq!(fs::read(t.join("large")).unwrap(), vec![9; 3_000_000]);
            assert_eq!(fs::metadata(t.join("large")).unwrap().modified().unwrap(), fs::metadata(src.join("large")).unwrap().modified().unwrap());
        }
        assert_eq!(USED.load(Ordering::Relaxed), 0);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Bytes that went bad in memory do not reach the target: the CRC finds them and
    /// the file is read from the drive again.
    #[test]
    fn bad_memory_is_noticed() {
        let _g = alone(1000, 100);
        let d = dir("crc");
        let (src, dst) = (d.join("a"), d.join("dst"));
        fs::create_dir_all(&dst).unwrap();
        fs::write(&src, [5; 80]).unwrap();
        let other = Feed::join("t-crc", 1, false);
        other.plan(&src, 80);
        let Take::Memory(good) = other.take(&src, &go) else { panic!("not in memory") };
        let mut bytes = good.bytes.clone();
        bytes[40] ^= 1;
        USED.fetch_add(80, Ordering::Relaxed);
        lock(&other.on.drive).files.get_mut(src.as_path()).unwrap().state = State::Ready(Arc::new(Loaded { bytes, crc: good.crc, modified: good.modified }));
        drop(good);
        assert!(copy("t-crc", 2, &src, &dst).is_empty());
        assert_eq!(fs::read(dst.join("a")).unwrap(), [5; 80]);
        assert!(other.suspect(&src));
        drop(other);
        assert_eq!(USED.load(Ordering::Relaxed), 0);
        fs::remove_dir_all(&d).unwrap();
    }

    fn id(f: &Path) -> Option<FileId> {
        file_id(&fs::File::open(f).unwrap())
    }

    /// Gives up after a while, so that a hang fails the test.
    fn soon() -> impl Fn() -> bool {
        let end = std::time::Instant::now() + Duration::from_secs(10);
        move || std::time::Instant::now() > end
    }

    fn until(what: impl Fn() -> bool) {
        let late = soon();
        while !what() {
            assert!(!late(), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A job held back while it stands in line passes its turn on.
    #[test]
    fn a_held_copy_does_not_keep_the_drive() {
        let _g = alone(1000, 100);
        let d = dir("held");
        let (src, dst) = (d.join("a"), d.join("dst"));
        fs::create_dir_all(&dst).unwrap();
        fs::write(&src, vec![4; 5000]).unwrap();
        let other = Feed::join("t-held", 1, false);
        let p = crate::ops::Progress::default();
        *lock(&p.engine.cache) = Some(crate::copy::CacheUse { key: "t-held".into(), id: 2, twins: false, network: false });
        let mine = other.turn(&go).unwrap();
        std::thread::scope(|s| {
            let job = s.spawn(|| crate::copy::job_with(vec![src.clone()], dst.clone(), false, crate::copy::RuleSet::new("t"), Default::default())(&p));
            until(|| lock(&other.on.drive).line.len() == 2);
            p.engine.parked.store(true, Ordering::Relaxed);
            drop(mine);
            let got = other.turn(&soon()).is_some();
            assert!(!dst.join("a").exists());
            p.engine.parked.store(false, Ordering::Relaxed);
            job.join().unwrap().unwrap();
            assert!(got);
        });
        assert_eq!(fs::read(dst.join("a")).unwrap(), vec![4; 5000]);
        drop(other);
        fs::remove_dir_all(&d).unwrap();
    }

    /// The reader passes a file that has a twin; with the twin gone it is still copied.
    #[test]
    fn a_lost_twin_leaves_nobody_waiting() {
        let _g = alone(1000, 100);
        let d = dir("lost");
        let (first, file, copy) = (d.join("a"), d.join("b"), d.join("b2"));
        for f in [&first, &file] {
            fs::write(f, [1; 50]).unwrap();
        }
        fs::copy(&file, &copy).unwrap();
        let (b, c) = (Feed::join("t-lost", 1, true), Feed::join("t-lost", 2, false));
        let held = b.turn(&go).unwrap();
        for f in [&b, &c] {
            f.plan(&first, 50);
            f.plan(&file, 50);
        }
        b.copied(&file, &copy, id(&copy), true);
        drop(held);
        until(|| lock(&b.on.drive).jobs.values().all(|j| j.load == 2));
        fs::remove_file(&copy).unwrap();
        for f in [&b, &c] {
            assert!(matches!(f.take(&file, &soon()), Take::Drive(_)));
        }
        drop((b, c));
        fs::remove_dir_all(&d).unwrap();
    }

    /// Size and date alone do not make a twin, and nobody writes to one in use.
    #[test]
    fn only_the_very_copy_is_a_twin() {
        let _g = alone(1000, 100);
        let d = dir("twin");
        let (src, copy, new) = (d.join("a"), d.join("a2"), d.join("new"));
        fs::write(&src, [1; 200]).unwrap();
        let time = fs::metadata(&src).unwrap().modified().unwrap();
        let put = |to: &Path, byte: u8| {
            // The change time of a file steps with the system clock, up to 16 ms at once.
            std::thread::sleep(std::time::Duration::from_millis(20));
            let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).open(to).unwrap();
            io::Write::write_all(&mut f, &[byte; 200]).unwrap();
            f.set_modified(time).unwrap();
        };
        let f = Feed::join("t-twin", 1, true);
        f.plan(&src, 200);

        put(&copy, 1);
        f.copied(&src, &copy, id(&copy), true);
        let Take::Twin(t) = f.take(&src, &go) else { panic!("no twin") };
        assert!(fs::OpenOptions::new().write(true).open(&copy).is_err());
        drop(t);
        // Reading it does not change it.
        fs::read(&copy).unwrap();
        assert!(matches!(f.take(&src, &go), Take::Twin(_)));

        put(&copy, 2);
        assert!(matches!(f.take(&src, &go), Take::Drive(_)));

        put(&copy, 1);
        f.copied(&src, &copy, id(&copy), true);
        put(&new, 2);
        fs::rename(&new, &copy).unwrap();
        assert!(matches!(f.take(&src, &go), Take::Drive(_)));

        // Replaced before it was announced.
        f.copied(&src, &copy, id(&src), true);
        assert!(matches!(f.take(&src, &go), Take::Drive(_)));
        drop(f);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Two streams from a share stay only if they are faster than one.
    #[test]
    fn two_streams_must_be_worth_it() {
        for (two, stay) in [(210, true), (105, false)] {
            let mut d = Drive { network: true, line: [1, 2, 3].into(), ..Default::default() };
            let t0 = Instant::now();
            let mut seen = false;
            for s in 0..20 {
                d.try_two(t0 + Duration::from_secs(s));
                seen |= d.both;
                d.read += if d.both { two } else { 100 };
            }
            assert!(seen);
            assert_eq!((d.may_read(1), d.may_read(2), d.may_read(3)), (true, stay, false));
        }
        // A short gap between files does not matter, a check starts it again.
        let mut d = Drive { network: true, line: [1, 2].into(), ..Default::default() };
        let t0 = Instant::now();
        d.try_two(t0);
        d.line.pop_back();
        d.try_two(t0 + Duration::from_millis(3000));
        d.line.push_back(3);
        d.try_two(t0 + Duration::from_millis(3100));
        assert!(matches!(d.trial, Trial::One(t, _) if t == t0));
        d.checking.push(1);
        d.try_two(t0 + Duration::from_secs(5));
        assert!(!d.both && matches!(d.trial, Trial::Idle));
        // Not on one head or a slow bridge.
        let mut d = Drive { line: [1, 2].into(), ..Default::default() };
        for s in 0..20 {
            assert!(!d.try_two(Instant::now() + Duration::from_secs(s)));
        }
    }

    #[test]
    fn a_waiting_copy_can_be_stopped() {
        let _g = alone(1000, 100);
        let f = Feed::join("t-stop", 1, false);
        let held = f.turn(&go).unwrap();
        assert!(matches!(f.take(Path::new("none"), &|| true), Take::Stopped));
        assert!(f.turn(&|| true).is_none());
        drop(held);
        assert!(f.turn(&go).is_some());
    }
}
