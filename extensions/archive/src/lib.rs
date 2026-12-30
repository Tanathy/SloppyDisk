//! Native extension (sc_api). Archives as folders: list, extract, test, pack, and add to / delete from an
//! existing archive. zip, 7z, tar, tar.gz/.bz2/.xz/.zst and single-file
//! .gz/.bz2/.xz/.zst. Every codec is pure Rust.
//! Changing an archive writes a new one next to it and swaps it in at the end, so
//! a failed or cancelled job never leaves a half-written archive behind.
//! Packing can cut by size: volumes ("a.zip.001", ".002"... opened as one by the
//! first) or standalone zips ("a_001.zip"...), none over the limit.

mod crypto;
#[cfg(windows)]
#[path = "memory_windows.rs"]
mod memory;
#[cfg(not(windows))]
#[path = "memory_linux.rs"]
mod memory;

use sc_api::{tr, trf, ArcEntry, Archiver, JobProgress, PackFormat, PackSpec, Plugin, Volumes};
use sc_base::blocks;
use sc_base::bzip2;
use sc_base::deflate::{Gunzip, Gzip};
use sc_base::lzma;
use sc_base::tar;
use sc_base::{sevenz, xz, zip, zstd};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct Archives;

/// The pack format the app's dialog starts with (`config/archive.ini`).
static DEFAULT: Mutex<Option<Format>> = Mutex::new(None);

fn ini() -> PathBuf {
    (sc_api::host().config_file)("archive.ini")
}

fn default_format() -> Format {
    *DEFAULT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| {
        let text = fs::read_to_string(ini()).unwrap_or_default();
        let v = text.lines().find_map(|l| l.strip_prefix("default_format=")).unwrap_or("zip").trim().to_string();
        PACK.into_iter().find(|f| f.ext() == v).unwrap_or(Zip)
    })
}

fn set_default_format(f: Format) {
    *DEFAULT.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    let _ = fs::write(ini(), format!("default_format={}\n", f.ext()));
}

sc_api::export!(Archives);

impl Plugin for Archives {
    fn id(&self) -> &'static str {
        "archive"
    }
    fn name(&self) -> String {
        tr("archive_name").into()
    }
    fn description(&self) -> String {
        tr("archive_desc").into()
    }
    fn archiver(&self) -> Option<&dyn Archiver> {
        Some(self)
    }
    fn has_settings(&self) -> bool {
        true
    }
    fn settings_ui(&self, ui: &mut guirust::ui::Ui) -> bool {
        let mut cur = default_format();
        let before = cur;
        ui.form_row(tr("archive_default_format"), 230.0, |ui| {
            ui.combo_box("archive_default", cur.ext(), ui.available_width(), |ui| {
                for f in PACK {
                    ui.selectable_value(&mut cur, f, f.ext());
                }
            });
        });
        if cur != before {
            set_default_format(cur);
        }
        cur != before
    }
}

impl Archiver for Archives {
    fn formats(&self) -> sc_api::ArcFormats {
        // The default format first: the app's pack dialog starts with it.
        let d = default_format();
        let order = std::iter::once(d).chain(PACK.into_iter().filter(|f| *f != d));
        // Every suffix also as the first volume of a split archive.
        static OPEN: OnceLock<Vec<&'static str>> = OnceLock::new();
        let open = OPEN.get_or_init(|| SUFFIXES.iter().map(|(s, _)| *s).chain(SUFFIXES.iter().map(|(s, _)| &*Box::leak(format!("{s}{FIRST_VOL}").into_boxed_str()))).collect());
        let pack = order.map(|f| PackFormat { ext: f.ext(), password: f.has_password(), separate: f == Zip }).collect();
        sc_api::ArcFormats { open: open.clone(), pack }
    }
    fn list(&self, arc: &Path, password: Option<&str>) -> io::Result<Vec<ArcEntry>> {
        list(arc, password)
    }
    fn extract(&self, arc: &Path, base: &str, items: &[String], dest: Option<&Path>, password: Option<&str>, p: &Progress) -> io::Result<()> {
        extract(arc, base, items, dest, password, p)
    }
    fn pack(&self, sources: &[PathBuf], dest: &Path, s: &PackSpec, p: &Progress) -> io::Result<Vec<PathBuf>> {
        let format = PACK.into_iter().find(|f| f.ext() == s.format).ok_or_else(|| other(tr("err_not_archive")))?;
        pack(sources, dest, &PackOpts { format, level: s.level, password: s.password.into(), volumes: s.volumes }, p)
    }
    fn modify(&self, arc: &Path, delete: &[String], sources: &[PathBuf], dir: &str, password: Option<&str>, p: &Progress) -> io::Result<()> {
        modify(arc, delete, sources, dir, password, p)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    Gz,
    Bz2,
    Xz,
    Zst,
}

use Format::*;

/// Longest suffixes first, so "x.tar.gz" is a tarball and not a plain ".gz".
const SUFFIXES: [(&str, Format); 17] = [
    (".tar.gz", TarGz),
    (".tar.bz2", TarBz2),
    (".tar.xz", TarXz),
    (".tar.zst", TarZst),
    (".tgz", TarGz),
    (".tbz2", TarBz2),
    (".tbz", TarBz2),
    (".txz", TarXz),
    (".tzst", TarZst),
    (".zip", Zip),
    (".jar", Zip),
    (".7z", SevenZ),
    (".tar", Tar),
    (".gz", Gz),
    (".bz2", Bz2),
    (".xz", Xz),
    (".zst", Zst),
];

/// Formats offered by the pack dialog.
pub const PACK: [Format; 11] = [Zip, SevenZ, Tar, TarGz, TarBz2, TarXz, TarZst, Gz, Bz2, Xz, Zst];

impl Format {
    pub fn of(path: &Path) -> Option<Format> {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        let name = name.strip_suffix(FIRST_VOL).unwrap_or(&name);
        SUFFIXES.iter().find(|(s, _)| name.len() > s.len() && name.ends_with(s)).map(|(_, f)| *f)
    }

    pub fn ext(self) -> &'static str {
        match self {
            Zip => "zip",
            SevenZ => "7z",
            Tar => "tar",
            TarGz => "tar.gz",
            TarBz2 => "tar.bz2",
            TarXz => "tar.xz",
            TarZst => "tar.zst",
            Gz => "gz",
            Bz2 => "bz2",
            Xz => "xz",
            Zst => "zst",
        }
    }

    fn is_tar(self) -> bool {
        matches!(self, Tar | TarGz | TarBz2 | TarXz | TarZst)
    }

    /// One compressed file, no directory: .gz, .bz2, .xz, .zst.
    pub fn single(self) -> bool {
        matches!(self, Gz | Bz2 | Xz | Zst)
    }

    pub fn has_password(self) -> bool {
        matches!(self, Zip | SevenZ)
    }
}

/// File name without the archive suffix: "a.tar.gz" -> "a".
pub fn stem(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let vol = if is_first_volume(path) { FIRST_VOL.len() } else { 0 };
    let name = name[..name.len() - vol].to_string();
    match Format::of(path) {
        Some(f) => {
            let cut = SUFFIXES.iter().find(|(s, g)| *g == f && name.to_lowercase().ends_with(s)).map_or(0, |(s, _)| s.len());
            name[..name.len() - cut].to_string()
        }
        None => name,
    }
}

// ---------------------------------------------------------------- volumes

const FIRST_VOL: &str = ".001";

fn is_first_volume(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(FIRST_VOL))
}

/// "a.zip" -> "a.zip.001" for i = 0.
fn vol_name(base: &Path, i: usize) -> PathBuf {
    let mut s = base.as_os_str().to_os_string();
    s.push(format!(".{:03}", i + 1));
    PathBuf::from(s)
}

/// The parts of a split archive, from its first one, as long as they follow on.
fn volume_files(first: &Path) -> Vec<PathBuf> {
    let s = first.to_string_lossy();
    let base = PathBuf::from(&s[..s.len() - FIRST_VOL.len()]);
    (0..).map(|i| vol_name(&base, i)).take_while(|p| p.is_file()).collect()
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// The volumes of a split archive read as one stream.
struct Joined {
    files: Vec<(File, u64)>,
    len: u64,
    pos: u64,
}

impl Joined {
    fn open(first: &Path) -> io::Result<Joined> {
        let files = volume_files(first).iter().map(|p| Ok((File::open(p)?, fs::metadata(p)?.len()))).collect::<io::Result<Vec<_>>>()?;
        let len = files.iter().map(|f| f.1).sum();
        Ok(Joined { files, len, pos: 0 })
    }
}

impl Read for Joined {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut start = 0;
        for (f, n) in &mut self.files {
            if self.pos < start + *n {
                let off = self.pos - start;
                f.seek(SeekFrom::Start(off))?;
                let want = buf.len().min((*n - off) as usize);
                let got = f.read(&mut buf[..want])?;
                self.pos += got as u64;
                return Ok(got);
            }
            start += *n;
        }
        Ok(0)
    }
}

impl Seek for Joined {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
        };
        self.pos = u64::try_from(p).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

/// The archive's bytes: the file itself, or all volumes of a split one.
fn open(arc: &Path) -> io::Result<Box<dyn ReadSeek>> {
    Ok(if is_first_volume(arc) { Box::new(Joined::open(arc)?) } else { Box::new(File::open(arc)?) })
}

fn arc_len(arc: &Path) -> io::Result<u64> {
    if is_first_volume(arc) {
        volume_files(arc).iter().map(|p| Ok(fs::metadata(p)?.len())).sum()
    } else {
        Ok(fs::metadata(arc)?.len())
    }
}

/// Writes one stream as volume files of `size` bytes, under ".part" names until
/// `commit`. Seekable, so zip and 7z can patch their headers in place.
struct SplitWriter {
    base: PathBuf,
    size: u64,
    files: Vec<File>,
    pos: u64,
    len: u64,
}

/// More would only come from a limit far too small for the data.
const MAX_VOLUMES: usize = 9999;

impl SplitWriter {
    fn new(base: &Path, size: u64) -> io::Result<SplitWriter> {
        // A stale second part would be read as part of the new set.
        for i in 0..2 {
            let v = vol_name(base, i);
            if v.exists() {
                return Err(other(trf("err_exists", &[&v.to_string_lossy()])));
            }
        }
        Ok(SplitWriter { base: base.to_path_buf(), size: size.max(1), files: Vec::new(), pos: 0, len: 0 })
    }

}

/// The ".part" volumes a finished (dropped) `SplitWriter` left for `base`.
fn split_parts(base: &Path) -> Vec<PathBuf> {
    (0..).map(|i| part_path(&vol_name(base, i))).take_while(|p| p.is_file()).collect()
}

/// Renames the volumes to their real names after success, removes them otherwise.
fn finish_split(base: &Path, res: io::Result<()>) -> io::Result<Vec<PathBuf>> {
    let parts = split_parts(base);
    if let Err(e) = res {
        parts.iter().for_each(|p| drop(fs::remove_file(p)));
        return Err(e);
    }
    parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let v = vol_name(base, i);
            fs::rename(p, &v)?;
            Ok(v)
        })
        .collect()
}

/// Where a new archive's bytes go.
enum Dest {
    File(File),
    Split(SplitWriter),
}

impl Write for Dest {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Dest::File(f) => f.write(buf),
            Dest::Split(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Dest::File(f) => f.flush(),
            Dest::Split(s) => s.flush(),
        }
    }
}

impl Seek for Dest {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            Dest::File(f) => f.seek(to),
            Dest::Split(s) => s.seek(to),
        }
    }
}

impl Write for SplitWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let i = (self.pos / self.size) as usize;
        if i >= MAX_VOLUMES {
            return Err(other(tr("err_volume_many")));
        }
        while self.files.len() <= i {
            let p = part_path(&vol_name(&self.base, self.files.len()));
            self.files.push(File::options().read(true).write(true).create(true).truncate(true).open(p)?);
        }
        let off = self.pos % self.size;
        let f = &mut self.files[i];
        f.seek(SeekFrom::Start(off))?;
        let n = f.write(&buf[..buf.len().min((self.size - off) as usize)])?;
        self.pos += n as u64;
        self.len = self.len.max(self.pos);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.files.iter_mut().try_for_each(|f| f.flush())
    }
}

impl Seek for SplitWriter {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = match to {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
        };
        self.pos = u64::try_from(p).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

fn other(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// Wrong or missing password: PermissionDenied, so the UI can ask for one.
fn pw_error() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, tr("err_password"))
}

/// Of a refused password, with the text for it.
fn named(e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::PermissionDenied { pw_error() } else { e }
}

/// Of the data of something encrypted: it comes out as nonsense when the password is wrong.
fn sealed(e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::InvalidData { pw_error() } else { named(e) }
}

/// Everything a zip or 7z reads from.
type Source = Box<dyn ReadSeek>;

fn open_zip(arc: &Path) -> io::Result<zip::Archive<Source>> {
    zip::Archive::new(open(arc)?)
}

fn zip_data<'a>(z: &'a mut zip::Archive<Source>, i: usize, password: Option<&'a str>) -> io::Result<Box<dyn Read + 'a>> {
    z.data(i, |cipher, packed, r| crypto::open_zip(password, cipher, packed, r)).map_err(named)
}

/// A 7z and the key to it.
struct Seven {
    a: sevenz::Archive<Source>,
    key: crypto::SevenZ,
    limits: sevenz::Limits,
}

impl Seven {
    fn open(arc: &Path, password: Option<&str>) -> io::Result<Seven> {
        let key = crypto::SevenZ::new(password)?;
        let a = sevenz::Archive::new(open(arc)?, &key).map_err(named)?;
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Ok(Seven { a, key, limits: sevenz::Limits { threads: cores, memory: THREAD_MEMORY.min(memory::free_memory() / 4) } })
    }

    fn files(&self, folder: usize) -> io::Result<sevenz::Files<'_>> {
        self.a.files(folder, &self.key, self.limits).map_err(named)
    }
}

/// The job's progress, as the app hands it over.
type Progress = dyn JobProgress;

fn cancelled(p: &Progress) -> io::Result<()> {
    if p.cancelled() {
        Err(io::Error::new(io::ErrorKind::Interrupted, tr("err_cancelled")))
    } else {
        Ok(())
    }
}

fn set_current(p: &Progress, s: &str) {
    p.set_current(s);
}

fn clean(name: &str) -> String {
    let n = name.replace('\\', "/");
    let n = n.trim_start_matches("./").trim_matches('/');
    n.to_string()
}

fn tar_time(secs: i64) -> Option<SystemTime> {
    let d = Duration::from_secs(secs.unsigned_abs());
    if secs < 0 { UNIX_EPOCH.checked_sub(d) } else { UNIX_EPOCH.checked_add(d) }
}

fn decoder<'a, R: Read + 'a>(f: Format, r: R) -> io::Result<Box<dyn Read + 'a>> {
    let r = BufReader::with_capacity(1 << 16, r);
    Ok(match f {
        TarGz | Gz => Box::new(Gunzip::new(r)),
        TarBz2 | Bz2 => Box::new(bzip2::Reader::new(r)),
        TarXz | Xz => Box::new(xz::Reader::new(r)),
        TarZst | Zst => Box::new(zstd::Reader::new(r)),
        _ => Box::new(r),
    })
}

/// A compressing writer that must be finished explicitly (trailers, checksums).
trait Sink: Write {
    fn done(self: Box<Self>) -> io::Result<()>;
}

impl Sink for BufWriter<Dest> {
    fn done(mut self: Box<Self>) -> io::Result<()> {
        self.flush()
    }
}
impl Sink for Gzip<BufWriter<Dest>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}
impl Sink for bzip2::Writer<BufWriter<Dest>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}
impl Sink for xz::Writer<BufWriter<Dest>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}
impl Sink for zstd::Writer<BufWriter<Dest>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}

/// `level` is 0..=9 (store .. best) and is mapped onto each codec's own scale. True: the
/// encoder tells `pace` what it has coded.
fn encoder(f: Format, file: Dest, level: u32, pace: &Pace) -> io::Result<(Box<dyn Sink>, bool)> {
    let w = BufWriter::with_capacity(1 << 16, file);
    let level = level.min(9);
    let sink: Box<dyn Sink> = match f {
        TarGz | Gz => Box::new(Gzip::new(w, level as u8)?),
        TarBz2 | Bz2 => Box::new(bzip2::Writer::new(w, level as u8)),
        TarXz | Xz => {
            let (threads, block) = lzma_threads(level, memory::free_memory());
            return Ok((Box::new(xz::Writer::new(w, lzma::Options::level(level as u8), block, threads, pace.shared.clone())?), pace.counts));
        }
        TarZst | Zst => {
            let threads = threads(zstd::Writer::<Dest>::block(level as u8).1, memory::free_memory());
            return Ok((Box::new(zstd::Writer::new(w, level as u8, threads, pace.shared.clone())), pace.counts));
        }
        _ => Box::new(w),
    };
    Ok((sink, false))
}

/// Memory the threads of one encoder may take together, and never more than a quarter of what
/// is free.
const THREAD_MEMORY: u64 = 1 << 30;

/// Threads for an encoder that takes `each` bytes on every one.
fn threads(each: u64, free: u64) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) as u64;
    cores.min(THREAD_MEMORY.min(free / 4) / each).max(1) as usize
}

/// Threads for LZMA2 at `level`, and the bytes each codes on its own. An encoder takes its
/// tables, and holds a block and what it became.
fn lzma_threads(level: u32, free: u64) -> (usize, usize) {
    let o = lzma::Options::level(level as u8);
    let block = (o.dict as usize * 2).max(16 << 20);
    (threads(o.memory() + block as u64 * 2, free), block)
}

/// Between a job and an encoder that works on threads: it has read far ahead of what is done.
struct Pace {
    /// The bytes coded are the progress when `counts`, else the bytes read are.
    shared: blocks::Pace,
    counts: bool,
}

/// Runs `f`, meanwhile telling the job what its encoder has coded (at most `total`), and the
/// encoder when the job is cancelled.
fn paced(p: &Progress, counts: bool, total: u64, f: impl FnOnce(&Pace) -> io::Result<()>) -> io::Result<()> {
    struct End<'a>(&'a AtomicBool, std::thread::Thread);
    impl Drop for End<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
            self.1.unpark();
        }
    }
    let pace = Pace { shared: blocks::Pace::default(), counts };
    let ended = AtomicBool::new(false);
    let res = std::thread::scope(|s| {
        let watch = s.spawn(|| {
            let mut told = 0;
            loop {
                let last = ended.load(Ordering::Acquire);
                let n = pace.shared.coded.load(Ordering::Relaxed).min(total);
                p.advance(n - told);
                told = n;
                if last {
                    break;
                }
                if p.cancelled() {
                    pace.shared.stop.store(true, Ordering::Relaxed);
                }
                std::thread::park_timeout(Duration::from_millis(100));
            }
        });
        let _end = End(&ended, watch.thread().clone());
        f(&pace)
    });
    cancelled(p).and(res)
}

/// Bytes read (compressed input or source files) go into the job progress when `count`. A
/// cancelled job ends it with a plain error: `io::copy` and others try again after `Interrupted`.
struct Counted<'a, R> {
    inner: R,
    p: &'a Progress,
    count: bool,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.p.cancelled() {
            return Err(other("stopped"));
        }
        let n = self.inner.read(buf)?;
        if self.count {
            self.p.advance(n as u64);
        }
        Ok(n)
    }
}

// ---------------------------------------------------------------- listing

pub fn list(arc: &Path, password: Option<&str>) -> io::Result<Vec<ArcEntry>> {
    let fmt = Format::of(arc).ok_or_else(|| other(tr("err_not_archive")))?;
    let mut v = Vec::new();
    match fmt {
        Zip => {
            for e in open_zip(arc)?.entries {
                v.push(ArcEntry { name: clean(&e.name), is_dir: e.is_dir, size: e.size, modified: e.modified, encrypted: e.cipher.is_some() });
            }
        }
        SevenZ => {
            let s = Seven::open(arc, password)?;
            for e in &s.a.entries {
                v.push(ArcEntry { name: clean(&e.name), is_dir: e.is_dir, size: e.size, modified: e.modified(), encrypted: s.a.encrypted(e) });
            }
        }
        f if f.is_tar() => {
            let mut t = tar::Reader::new(decoder(f, open(arc)?)?);
            while let Some(e) = t.next_entry()? {
                v.push(ArcEntry {
                    name: clean(&String::from_utf8_lossy(&e.name)),
                    is_dir: e.kind == tar::Kind::Dir,
                    size: e.size,
                    modified: tar_time(e.mtime),
                    encrypted: false,
                });
            }
        }
        _ => {
            let md = fs::metadata(arc)?;
            let size = single_size(arc, fmt).unwrap_or(arc_len(arc)?);
            v.push(ArcEntry { name: stem(arc), is_dir: false, size, modified: md.modified().ok(), encrypted: false });
        }
    }
    v.retain(|e| !e.name.is_empty());
    // Archives may skip directory records ("a/b/c.txt" only): add the implied ones.
    let mut have: HashSet<String> = v.iter().map(|e| e.name.clone()).collect();
    let mut implied = Vec::new();
    for e in &v {
        let mut n = e.name.as_str();
        while let Some(i) = n.rfind('/') {
            n = &n[..i];
            if have.insert(n.to_string()) {
                implied.push(ArcEntry { name: n.to_string(), is_dir: true, size: 0, modified: None, encrypted: false });
            }
        }
    }
    v.extend(implied);
    Ok(v)
}

/// gzip stores the uncompressed size (mod 4 GiB) in its last four bytes.
fn single_size(arc: &Path, f: Format) -> Option<u64> {
    if f != Gz {
        return None;
    }
    let mut file = open(arc).ok()?;
    file.seek(SeekFrom::End(-4)).ok()?;
    let mut b = [0u8; 4];
    file.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b) as u64)
}

// ---------------------------------------------------------------- extract / test

/// Joins an archive path onto `dest`, refusing anything that could escape it
/// ("..", absolute paths, drive prefixes): the zip-slip guard.
fn safe_join(dest: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = dest.to_path_buf();
    for part in rel.split('/').filter(|p| !p.is_empty() && *p != ".") {
        let mut c = Path::new(part).components();
        match (c.next(), c.next()) {
            (Some(Component::Normal(n)), None) => out.push(n),
            _ => return None,
        }
    }
    (out != dest).then_some(out)
}

/// Which entries a job touches: `items` are inner paths, a folder means its subtree.
struct Select {
    exact: HashSet<String>,
    prefixes: Vec<String>,
    all: bool,
}

impl Select {
    fn new(items: &[String]) -> Self {
        Select {
            exact: items.iter().cloned().collect(),
            prefixes: items.iter().map(|i| format!("{i}/")).collect(),
            all: items.is_empty(),
        }
    }
    fn hit(&self, name: &str) -> bool {
        self.all || self.exact.contains(name) || self.prefixes.iter().any(|p| name.starts_with(p.as_str()))
    }
}

/// Extracts `items` (empty = everything) into `dest`, with names taken relative to
/// `base` (the panel's folder inside the archive). `dest == None` tests: every
/// entry is decoded (checksums verified) and thrown away.
pub fn extract(arc: &Path, base: &str, items: &[String], dest: Option<&Path>, password: Option<&str>, p: &Progress) -> io::Result<()> {
    unpack(arc, base, items, dest, password, p).or_else(|e| cancelled(p).and(Err(e)))
}

fn unpack(arc: &Path, base: &str, items: &[String], dest: Option<&Path>, password: Option<&str>, p: &Progress) -> io::Result<()> {
    let fmt = Format::of(arc).ok_or_else(|| other(tr("err_not_archive")))?;
    let sel = Select::new(items);
    let rel = |name: &str| -> Option<String> {
        if base.is_empty() {
            Some(name.to_string())
        } else {
            name.strip_prefix(base).and_then(|r| r.strip_prefix('/')).map(str::to_string)
        }
    };
    // Target path; None = skip (test mode returns a dummy).
    let target = |name: &str| -> Option<PathBuf> {
        let r = rel(name)?;
        match dest {
            Some(d) => safe_join(d, &r),
            None => Some(PathBuf::new()),
        }
    };
    // Written under a temporary name and renamed at the end: an aborted or failed
    // extraction never leaves a half file under the real name.
    let write = |r: &mut dyn Read, out: &Path, mtime: Option<SystemTime>, count: bool| -> io::Result<()> {
        let mut buf = vec![0u8; 1 << 20];
        let tmp = out.with_file_name(format!("{}.sc-part", out.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()));
        let mut w: Box<dyn Write> = match dest {
            Some(_) => {
                if let Some(parent) = out.parent() {
                    fs::create_dir_all(parent)?;
                }
                Box::new(BufWriter::new(File::create(&tmp)?))
            }
            None => Box::new(io::sink()),
        };
        let res = (|| -> io::Result<()> {
            loop {
                cancelled(p)?;
                let n = r.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                w.write_all(&buf[..n])?;
                if count {
                    p.advance(n as u64);
                }
            }
            w.flush()
        })();
        drop(w);
        if dest.is_none() {
            return res;
        }
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        if let Some(t) = mtime {
            if let Ok(f) = File::options().write(true).open(&tmp) {
                let _ = f.set_modified(t);
            }
        }
        fs::rename(&tmp, out).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    };
    let mkdir = |out: &Path| -> io::Result<()> {
        if dest.is_some() {
            fs::create_dir_all(out)?;
        }
        Ok(())
    };
    let arc_len = arc_len(arc)?;
    match fmt {
        Zip => {
            let mut z = open_zip(arc)?;
            let todo: Vec<usize> = (0..z.entries.len()).filter(|i| sel.hit(&clean(&z.entries[*i].name))).collect();
            p.set_total(todo.iter().map(|i| z.entries[*i].size).sum::<u64>().max(1));
            for i in todo {
                let e = z.entries[i].clone();
                let name = clean(&e.name);
                let Some(out) = target(&name) else { continue };
                set_current(p, &name);
                if e.is_dir {
                    mkdir(&out)?;
                    continue;
                }
                let mut data = zip_data(&mut z, i, password)?;
                write(&mut data, &out, e.modified, true).map_err(|x| if e.cipher.is_some() { sealed(x) } else { x })?;
            }
        }
        SevenZ => {
            let s = Seven::open(arc, password)?;
            let hit = |e: &sevenz::Entry| sel.hit(&clean(&e.name));
            p.set_total(s.a.entries.iter().filter(|e| hit(e)).map(|e| e.size).sum::<u64>().max(1));
            let step = |e: &sevenz::Entry, data: &mut dyn Read| -> io::Result<()> {
                let name = clean(&e.name);
                let Some(out) = target(&name).filter(|_| hit(e)) else {
                    // The entries after it build on its data.
                    return io::copy(&mut Counted { inner: data, p, count: false }, &mut io::sink()).map(|_| ());
                };
                set_current(p, &name);
                if e.is_dir {
                    return mkdir(&out);
                }
                write(data, &out, e.modified(), true)
            };
            for (i, folder) in s.a.folders.iter().enumerate() {
                let mut left = folder.files.iter().filter(|f| hit(&s.a.entries[**f])).count();
                if left == 0 {
                    continue;
                }
                let mut run = || -> io::Result<()> {
                    let mut files = s.files(i)?;
                    while left > 0 {
                        let Some(k) = files.next_file()? else { break };
                        let e = &s.a.entries[k];
                        left -= hit(e) as usize;
                        step(e, &mut files)?;
                    }
                    Ok(())
                };
                run().map_err(|x| if folder.encrypted() { sealed(x) } else { x })?;
            }
            // Folders and empty files.
            for e in s.a.entries.iter().filter(|e| e.folder.is_none() && hit(e)) {
                step(e, &mut io::empty())?;
            }
        }
        f if f.is_tar() => {
            // Tarballs are streams: progress follows the compressed bytes read.
            p.set_total(arc_len.max(1));
            let mut t = tar::Reader::new(decoder(f, Counted { inner: open(arc)?, p, count: true })?);
            while let Some(e) = t.next_entry()? {
                let name = clean(&String::from_utf8_lossy(&e.name));
                if name.is_empty() || !sel.hit(&name) {
                    continue;
                }
                let Some(out) = target(&name) else { continue };
                set_current(p, &name);
                match e.kind {
                    tar::Kind::Dir => mkdir(&out)?,
                    tar::Kind::File => write(&mut t, &out, tar_time(e.mtime), false)?,
                    tar::Kind::HardLink => {
                        // To an entry extracted earlier: copy it.
                        if let Some(d) = dest {
                            if let Some(src) = rel(&clean(&String::from_utf8_lossy(&e.link))).and_then(|r| safe_join(d, &r)) {
                                let _ = fs::copy(src, &out);
                            }
                        }
                    }
                    tar::Kind::Symlink | tar::Kind::Other => {}
                }
            }
            t.drain()?;
        }
        f => {
            p.set_total(arc_len.max(1));
            let name = stem(arc);
            let Some(out) = target(&name) else { return Ok(()) };
            set_current(p, &name);
            let mut r = decoder(f, Counted { inner: open(arc)?, p, count: true })?;
            write(&mut r, &out, fs::metadata(arc)?.modified().ok(), false)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- pack / modify

/// A file system item to store: source, name inside the archive, is_dir.
struct Item {
    src: PathBuf,
    name: String,
    is_dir: bool,
    len: u64,
}

fn walk(src: &Path, name: String, out: &mut Vec<Item>) -> io::Result<()> {
    let md = fs::metadata(src)?;
    if md.is_dir() {
        out.push(Item { src: src.to_path_buf(), name: name.clone(), is_dir: true, len: 0 });
        let mut kids: Vec<_> = fs::read_dir(src)?.flatten().collect();
        kids.sort_by_key(|e| e.file_name());
        for e in kids {
            walk(&e.path(), format!("{name}/{}", e.file_name().to_string_lossy()), out)?;
        }
    } else {
        out.push(Item { src: src.to_path_buf(), name, is_dir: false, len: md.len() });
    }
    Ok(())
}

/// Items for `sources`, stored under the inner folder `prefix` ("" = root).
fn collect(sources: &[PathBuf], prefix: &str) -> io::Result<Vec<Item>> {
    let mut v = Vec::new();
    for s in sources {
        let n = s.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| other("invalid source"))?;
        let name = if prefix.is_empty() { n } else { format!("{prefix}/{n}") };
        walk(s, name, &mut v)?;
    }
    Ok(v)
}

pub struct PackOpts {
    pub format: Format,
    /// 0 = store .. 9 = best.
    pub level: u32,
    /// Empty = no encryption (zip: AES-256, 7z: AES-256 incl. data).
    pub password: String,
    pub volumes: Volumes,
}

/// Temp file next to `dest`; renamed over it only after everything succeeded.
fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

fn finish_part(part: &Path, dest: &Path, res: io::Result<()>) -> io::Result<()> {
    match res {
        Ok(()) => fs::rename(part, dest),
        Err(e) => {
            let _ = fs::remove_file(part);
            Err(e)
        }
    }
}

/// Returns the files written: the archive, its volumes, or the standalone parts.
pub fn pack(sources: &[PathBuf], dest: &Path, o: &PackOpts, p: &Progress) -> io::Result<Vec<PathBuf>> {
    if dest.exists() {
        return Err(other(trf("err_exists", &[&dest.to_string_lossy()])));
    }
    let items = collect(sources, "")?;
    if o.format.single() && !(items.len() == 1 && !items[0].is_dir) {
        return Err(other(tr("err_single_file")));
    }
    p.set_total(items.iter().map(|i| i.len).sum::<u64>().max(1));
    match o.volumes {
        Volumes::One => {
            let part = part_path(dest);
            let res = File::create(&part).and_then(|f| write_new(Dest::File(f), o, &items, p));
            finish_part(&part, dest, res).map(|()| vec![dest.to_path_buf()])
        }
        Volumes::Split(size) => {
            let res = SplitWriter::new(dest, size).and_then(|w| write_new(Dest::Split(w), o, &items, p));
            finish_split(dest, res)
        }
        Volumes::Separate(_) if o.format != Zip => Err(other(tr("err_not_archive"))),
        Volumes::Separate(limit) => pack_separate(&items, dest, o, limit, p),
    }
}

/// End-of-central-directory record: every zip has one, of this size without a comment.
const ZIP_EOCD: u64 = 22;

/// Standalone zips "<stem>_001.zip"... (just "<dest>" when everything fits in one),
/// none larger than `limit`. Each item is compressed on its own first, so its real
/// size is known; then it is copied raw into the current zip or starts the next.
fn pack_separate(items: &[Item], dest: &Path, o: &PackOpts, limit: u64, p: &Progress) -> io::Result<Vec<PathBuf>> {
    let dir = dest.parent().unwrap_or(Path::new(""));
    let numbered = |i: usize| dir.join(format!("{}_{:03}.{}", stem(dest), i + 1, o.format.ext()));
    let one = part_path(&PathBuf::from(format!("{}.item", dest.display())));
    let fmt_size = sc_api::host().fmt_size;
    let mut parts: Vec<PathBuf> = Vec::new();
    let res = (|| -> io::Result<()> {
        let mut cur: Option<(zip::Writer<BufWriter<File>>, u64)> = None;
        for it in items {
            {
                let mut w = zip::Writer::new(BufWriter::new(File::create(&one)?));
                zip_add(&mut w, std::slice::from_ref(it), o, p)?;
                w.finish()?;
            }
            let cost = fs::metadata(&one)?.len().saturating_sub(ZIP_EOCD);
            if ZIP_EOCD + cost > limit {
                return Err(other(trf("err_volume_fit", &[&it.name, &fmt_size(ZIP_EOCD + cost), &fmt_size(limit)])));
            }
            if cur.as_ref().is_some_and(|(_, used)| used + cost > limit) {
                if let Some((w, _)) = cur.take() {
                    w.finish()?;
                }
            }
            let (w, used) = match &mut cur {
                Some(c) => c,
                None => {
                    let part = part_path(&numbered(parts.len()));
                    let w = zip::Writer::new(BufWriter::new(File::create(&part)?));
                    parts.push(part);
                    cur.insert((w, ZIP_EOCD))
                }
            };
            w.copy(&mut open_zip(&one)?, 0)?;
            *used += cost;
        }
        if let Some((w, _)) = cur {
            w.finish()?;
        }
        // The estimate leaves out rare extras (zip64 records): the real size decides.
        for part in &parts {
            let n = fs::metadata(part)?.len();
            if n > limit {
                return Err(other(trf("err_volume_fit", &[&stem(part), &fmt_size(n), &fmt_size(limit)])));
            }
        }
        Ok(())
    })();
    let _ = fs::remove_file(&one);
    let finals: Vec<PathBuf> = if parts.len() == 1 { vec![dest.to_path_buf()] } else { (0..parts.len()).map(numbered).collect() };
    let res = res.and_then(|()| match finals.iter().find(|f| f.exists()) {
        Some(f) => Err(other(trf("err_exists", &[&f.to_string_lossy()]))),
        None => Ok(()),
    });
    if let Err(e) = res {
        parts.iter().for_each(|p| drop(fs::remove_file(p)));
        return Err(e);
    }
    for (part, f) in parts.iter().zip(&finals) {
        fs::rename(part, f)?;
    }
    Ok(finals)
}

/// Adds `sources` under inner folder `dir` and/or deletes `delete` (inner paths,
/// folders with their subtree). Same-named entries are replaced by the new files.
pub fn modify(arc: &Path, delete: &[String], sources: &[PathBuf], dir: &str, password: Option<&str>, p: &Progress) -> io::Result<()> {
    let fmt = Format::of(arc).ok_or_else(|| other(tr("err_not_archive")))?;
    if fmt.single() {
        return Err(other(tr("err_readonly_archive")));
    }
    if is_first_volume(arc) {
        return Err(other(tr("err_split_readonly")));
    }
    let items = collect(sources, dir)?;
    p.set_total(items.iter().map(|i| i.len).sum::<u64>().max(1));
    let sel = Select::new(delete);
    let replaced: HashSet<&str> = items.iter().filter(|i| !i.is_dir).map(|i| i.name.as_str()).collect();
    let keep = |name: &str, is_dir: bool| !(!delete.is_empty() && sel.hit(name)) && (is_dir || !replaced.contains(name));
    let part = part_path(arc);
    let mut o = PackOpts { format: fmt, level: 6, password: String::new(), volumes: Volumes::One };
    // What stays is coded again too, but is no part of the job's total.
    let res = paced(p, false, 0, |pace| {
        match fmt {
            Zip => {
                let mut old = open_zip(arc)?;
                // What is new gets the password of what is there.
                if let Some(i) = (0..old.entries.len()).find(|i| old.entries[*i].cipher.is_some()).filter(|_| !items.is_empty()) {
                    io::copy(&mut Counted { inner: zip_data(&mut old, i, password)?, p, count: false }, &mut io::sink()).map_err(sealed)?;
                    o.password = password.unwrap_or_default().into();
                }
                let mut w = zip::Writer::new(BufWriter::new(File::create(&part)?));
                for i in 0..old.entries.len() {
                    cancelled(p)?;
                    if keep(&clean(&old.entries[i].name), old.entries[i].is_dir) {
                        // As it is: no recompression, encrypted entries stay intact.
                        w.copy(&mut old, i)?;
                    }
                }
                zip_add(&mut w, &items, &o, p)?;
                w.finish()?;
                Ok(())
            }
            SevenZ => {
                let old = Seven::open(arc, password)?;
                let encrypted = |i: &usize| old.a.folders[*i].encrypted();
                let size = |i: &usize| old.a.folders[*i].files.iter().map(|f| old.a.entries[*f].size).sum::<u64>();
                if !items.is_empty() {
                    if let Some(i) = (0..old.a.folders.len()).filter(encrypted).min_by_key(size) {
                        let mut files = old.files(i)?;
                        while files.next_file().map_err(sealed)?.is_some() {
                            io::copy(&mut Counted { inner: &mut files, p, count: false }, &mut io::sink()).map_err(sealed)?;
                        }
                        o.password = password.unwrap_or_default().into();
                    }
                    if old.a.sealed {
                        o.password = password.unwrap_or_default().into();
                    }
                }
                let mut w = sevenz::Writer::new(BufWriter::new(File::create(&part)?))?;
                let packing = sevenz_packing(&o, pace);
                let mut last = None;
                for e in &old.a.entries {
                    cancelled(p)?;
                    let stays = |e: &sevenz::Entry| keep(&clean(&e.name), e.is_dir);
                    let Some(folder) = e.folder else {
                        if stays(e) {
                            w.add(e, &mut io::empty(), &packing, None)?;
                        }
                        continue;
                    };
                    // All of a folder's files go with the first one.
                    if last.replace(folder) == Some(folder) {
                        continue;
                    }
                    let files = &old.a.folders[folder].files;
                    if files.iter().all(|i| stays(&old.a.entries[*i])) {
                        w.copy(&old.a, folder)?;
                    } else if files.iter().any(|i| stays(&old.a.entries[*i])) {
                        let mut run = || -> io::Result<()> {
                            let mut files = old.files(folder)?;
                            while let Some(i) = files.next_file()? {
                                let e = &old.a.entries[i];
                                let mut data = Counted { inner: &mut files, p, count: false };
                                if stays(e) {
                                    let mut seal = encrypted(&folder).then(|| old.key.seal()).transpose()?;
                                    w.add(e, &mut data, &packing, seal.as_mut().map(|s| s as _))?;
                                } else {
                                    io::copy(&mut data, &mut io::sink())?;
                                }
                            }
                            Ok(())
                        };
                        run().map_err(|x| if encrypted(&folder) { sealed(x) } else { x })?;
                    }
                }
                sevenz_add(&mut w, &items, &packing, &old.key, !o.password.is_empty(), p, false)?;
                let mut seal = old.a.sealed.then(|| old.key.seal()).transpose()?;
                w.finish(seal.as_mut().map(|s| s as _))?;
                Ok(())
            }
            f => {
                let mut old = tar::Reader::new(decoder(f, File::open(arc)?)?);
                let mut w = tar::Writer::new(encoder(f, Dest::File(File::create(&part)?), o.level, pace)?.0);
                loop {
                    cancelled(p)?;
                    let e = old.next_entry()?;
                    w.raw(&old.take_globals())?;
                    let Some(e) = e else { break };
                    if keep(&clean(&String::from_utf8_lossy(&e.name)), e.kind == tar::Kind::Dir) {
                        old.copy_to(&e, &mut w)?;
                    }
                }
                old.drain()?;
                tar_add(&mut w, &items, p, true)?;
                w.finish()?.done()
            }
        }
    });
    finish_part(&part, arc, res)
}

fn write_new(out: Dest, o: &PackOpts, items: &[Item], p: &Progress) -> io::Result<()> {
    // A tar's headers are coded too, but are no part of the job's total.
    let total = items.iter().map(|i| i.len).sum();
    paced(p, true, total, |pace| write_paced(out, o, items, p, pace))
}

fn write_paced(out: Dest, o: &PackOpts, items: &[Item], p: &Progress, pace: &Pace) -> io::Result<()> {
    match o.format {
        Zip => {
            let mut w = zip::Writer::new(BufWriter::new(out));
            zip_add(&mut w, items, o, p)?;
            w.finish()?;
            Ok(())
        }
        SevenZ => {
            let mut w = sevenz::Writer::new(BufWriter::new(out))?;
            let key = crypto::SevenZ::new(Some(&o.password))?;
            let sealed = !o.password.is_empty();
            sevenz_add(&mut w, items, &sevenz_packing(o, pace), &key, sealed, p, true)?;
            let mut seal = sealed.then(|| key.seal()).transpose()?;
            w.finish(seal.as_mut().map(|s| s as _))?;
            Ok(())
        }
        f if f.is_tar() => {
            let (e, coded) = encoder(f, out, o.level, pace)?;
            let mut w = tar::Writer::new(e);
            tar_add(&mut w, items, p, !coded)?;
            w.finish()?.done()
        }
        f => {
            let (mut w, coded) = encoder(f, out, o.level, pace)?;
            set_current(p, &items[0].name);
            io::copy(&mut Counted { inner: File::open(&items[0].src)?, p, count: !coded }, &mut w)?;
            w.done()
        }
    }
}

fn zip_add<W: Write + Seek>(w: &mut zip::Writer<W>, items: &[Item], o: &PackOpts, p: &Progress) -> io::Result<()> {
    for it in items {
        cancelled(p)?;
        set_current(p, &it.name);
        let m = tar::Meta::of(&fs::metadata(&it.src)?);
        let meta = zip::Meta { name: &it.name, is_dir: it.is_dir, modified: Some(m.mtime), mode: m.mode, size: it.len };
        if it.is_dir {
            w.add(&meta, 0, &mut io::empty(), None)?;
        } else {
            let mut seal = (!o.password.is_empty()).then(|| crypto::WinZip::new(&o.password)).transpose()?;
            let mut data = Counted { inner: File::open(&it.src)?, p, count: true };
            w.add(&meta, o.level.min(9) as u8, &mut data, seal.as_mut().map(|s| s as _))?;
        }
    }
    Ok(())
}

fn sevenz_packing(o: &PackOpts, pace: &Pace) -> sevenz::Packing {
    let (threads, block) = lzma_threads(o.level, memory::free_memory());
    sevenz::Packing { lzma: (o.level > 0).then(|| lzma::Options::level(o.level as u8)), block, threads, pace: pace.shared.clone() }
}

#[cfg(windows)]
fn attributes(md: &fs::Metadata) -> u32 {
    std::os::windows::fs::MetadataExt::file_attributes(md)
}

/// Unix' own stand in the upper half.
#[cfg(not(windows))]
fn attributes(md: &fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::mode(md) << 16 | 0x8000 | if md.is_dir() { 0x10 } else { 0x20 }
}

/// `total`: the items are the job's progress, which the encoder tells unless they are stored.
fn sevenz_add<W: Write + Seek>(w: &mut sevenz::Writer<W>, items: &[Item], packing: &sevenz::Packing, key: &crypto::SevenZ, sealed: bool, p: &Progress, total: bool) -> io::Result<()> {
    for it in items {
        cancelled(p)?;
        set_current(p, &it.name);
        let md = fs::metadata(&it.src)?;
        let e = sevenz::Entry::new(&it.name, it.is_dir, md.modified().ok(), attributes(&md));
        if it.is_dir {
            w.add(&e, &mut io::empty(), packing, None)?;
        } else {
            let mut seal = sealed.then(|| key.seal()).transpose()?;
            let mut data = Counted { inner: File::open(&it.src)?, p, count: !total || packing.lzma.is_none() };
            w.add(&e, &mut data, packing, seal.as_mut().map(|s| s as _))?;
        }
    }
    Ok(())
}

fn tar_add<W: Write>(w: &mut tar::Writer<W>, items: &[Item], p: &Progress, count: bool) -> io::Result<()> {
    for it in items {
        cancelled(p)?;
        set_current(p, &it.name);
        let m = tar::Meta::of(&fs::metadata(&it.src)?);
        if it.is_dir {
            w.add(&it.name, &m, &mut io::empty())?;
        } else {
            // It may have grown since it was listed.
            let m = tar::Meta { size: it.len, ..m };
            w.add(&it.name, &m, &mut Counted { inner: File::open(&it.src)?, p, count })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[derive(Default)]
    struct Progress {
        total: AtomicU64,
        done: AtomicU64,
        cancel: AtomicBool,
        /// Cancelled once this much is done; 0: never.
        cancel_at: u64,
    }

    impl JobProgress for Progress {
        fn set_total(&self, n: u64) {
            self.total.store(n, Ordering::Relaxed);
        }
        fn advance(&self, n: u64) {
            let done = self.done.fetch_add(n, Ordering::Relaxed) + n;
            if self.cancel_at > 0 && done >= self.cancel_at {
                self.cancel.store(true, Ordering::Relaxed);
            }
        }
        fn cancelled(&self) -> bool {
            self.cancel.load(Ordering::Relaxed)
        }
        fn set_current(&self, _: &str) {}
    }

    fn host() {
        static H: sc_api::Host = sc_api::Host {
            tr: |k| k,
            palette: || unreachable!(),
            layout: || unreachable!(),
            fmt_size: |n| n.to_string(),
            notify: || {},
            request_repaint: || {},
            mapped_drives: Vec::new,
            trash: |_| Ok(()),
            config_file: |n| std::path::PathBuf::from(n),
            players: |_| Vec::new(),
        };
        sc_api::set_host(&H);
    }

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("src/sub")).unwrap();
        fs::write(root.join("src/a.txt"), b"hello archive").unwrap();
        fs::write(root.join("src/sub/b.bin"), vec![7u8; 300_000]).unwrap();
    }

    #[test]
    fn round_trip_all_formats() {
        host();
        let base = std::env::temp_dir().join(format!("sc_arc_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        tree(&base);
        for f in PACK {
            for pw in ["", "secret"] {
                if !pw.is_empty() && !f.has_password() {
                    continue;
                }
                let p = Progress::default();
                let arc = base.join(format!("t{}.{}", pw.len(), f.ext()));
                let src = if f.single() { vec![base.join("src/a.txt")] } else { vec![base.join("src")] };
                pack(&src, &arc, &PackOpts { format: f, level: 6, password: pw.into(), volumes: Volumes::One }, &p).unwrap_or_else(|e| panic!("{} pack: {e}", f.ext()));
                let pwo = (!pw.is_empty()).then_some(pw);
                let l = list(&arc, pwo).unwrap_or_else(|e| panic!("{} list: {e}", f.ext()));
                let out = base.join(format!("out_{}_{}", pw.len(), f.ext()));
                extract(&arc, "", &[], Some(&out), pwo, &p).unwrap_or_else(|e| panic!("{} extract: {e}", f.ext()));
                extract(&arc, "", &[], None, pwo, &p).unwrap_or_else(|e| panic!("{} test: {e}", f.ext()));
                if f.single() {
                    assert_eq!(fs::read(out.join(stem(&arc))).unwrap(), b"hello archive");
                    continue;
                }
                assert!(l.iter().any(|e| e.name == "src/sub/b.bin" && e.size == 300_000), "{} listing", f.ext());
                assert_eq!(fs::read(out.join("src/a.txt")).unwrap(), b"hello archive", "{}", f.ext());
                assert_eq!(fs::read(out.join("src/sub/b.bin")).unwrap().len(), 300_000);
                if !pw.is_empty() && f == Zip {
                    assert!(extract(&arc, "", &[], None, None, &p).is_err(), "zip without password must fail");
                }
                // Partial extract relative to an inner folder.
                let part = base.join(format!("part_{}_{}", pw.len(), f.ext()));
                extract(&arc, "src", &["src/sub".into()], Some(&part), pwo, &p).unwrap();
                assert!(part.join("sub/b.bin").is_file() && !part.join("a.txt").exists());
                // Delete + add.
                modify(&arc, &["src/a.txt".into()], &[base.join("src/sub/b.bin")], "src", pwo, &p).unwrap_or_else(|e| panic!("{} modify: {e}", f.ext()));
                let l = list(&arc, pwo).unwrap();
                assert!(!l.iter().any(|e| e.name == "src/a.txt"), "{} delete", f.ext());
                assert!(l.iter().any(|e| e.name == "src/b.bin"), "{} add", f.ext());
            }
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Files of several blocks, coded on threads: the same comes back, the progress ends at the
    /// job's total, and a cancelled job leaves nothing behind.
    #[test]
    fn large_files_on_threads() {
        host();
        let base = std::env::temp_dir().join(format!("sc_arc_large_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("src")).unwrap();
        let mut x = 7u32;
        let piece: Vec<u8> = (0..50_021)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        let big: Vec<u8> = piece.iter().copied().cycle().take((36 << 20) + 5).collect();
        fs::write(base.join("src/big.bin"), &big).unwrap();
        fs::write(base.join("src/small.txt"), b"small").unwrap();
        assert_eq!(lzma_threads(1, 64 << 30).1, 16 << 20);
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        assert_eq!([64 << 30, 1 << 30, 100 << 20, 0].map(|free| lzma_threads(6, free).0), [cores, cores.min(2), 1, 1]);
        assert_eq!(lzma_threads(9, 64 << 30).0, 1);
        assert!(memory::free_memory() > 0);
        for (f, pw) in [(SevenZ, ""), (SevenZ, "secret"), (TarXz, ""), (Xz, ""), (TarZst, ""), (Zst, "")] {
            let what = format!("{}{pw}", f.ext());
            let src = [base.join(if f.single() { "src/big.bin" } else { "src" })];
            let arc = base.join(format!("t{pw}.{}", f.ext()));
            let o = PackOpts { format: f, level: 1, password: pw.into(), volumes: Volumes::One };
            let p = Progress::default();
            pack(&src, &arc, &o, &p).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed), "{what}");
            let pwo = (!pw.is_empty()).then_some(pw);
            let check = |sub: &str| {
                let out = base.join(sub);
                extract(&arc, "", &[], Some(&out), pwo, &Progress::default()).unwrap_or_else(|e| panic!("{what} {sub}: {e}"));
                let got = fs::read(out.join(if f.single() { stem(&arc) } else { "src/big.bin".into() })).unwrap();
                assert!(got == big, "{what} {sub}");
                fs::remove_dir_all(&out).unwrap();
            };
            check("out");
            if !f.single() && pw.is_empty() {
                let p = Progress::default();
                modify(&arc, &["src/small.txt".into()], &[base.join("src/small.txt")], "", pwo, &p).unwrap_or_else(|e| panic!("{what} modify: {e}"));
                assert_eq!(p.done.load(Ordering::Relaxed), 5, "{what} modify");
                check("modified");
            }
            fs::remove_file(&arc).unwrap();
            let p = Progress { cancel_at: 1 << 20, ..Default::default() };
            let e = pack(&src, &arc, &o, &p).expect_err(&what);
            assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{what}: {e}");
            assert_eq!(fs::read_dir(&base).unwrap().count(), 1, "{what}: only the sources are left");
        }
        fs::remove_dir_all(&base).unwrap();
    }

    /// Cancelled in the middle of a file: the job ends, in every format, packing and unpacking.
    #[test]
    fn cancelled_midway() {
        host();
        let base = std::env::temp_dir().join(format!("sc_arc_stop_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("src")).unwrap();
        // Noise: some formats count the packed bytes.
        let mut x = 7u32;
        let big: Vec<u8> = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .take(3 << 20)
        .collect();
        fs::write(base.join("src/a.bin"), &big).unwrap();
        fs::write(base.join("src/b.txt"), b"b").unwrap();
        for f in PACK {
            let src = [base.join(if f.single() { "src/a.bin" } else { "src" })];
            let arc = base.join(format!("t.{}", f.ext()));
            let o = PackOpts { format: f, level: 1, password: String::new(), volumes: Volumes::One };
            let stop = || Progress { cancel_at: 100_000, ..Default::default() };
            let e = pack(&src, &arc, &o, &stop()).expect_err(f.ext());
            assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{}: {e}", f.ext());
            assert!(!arc.exists(), "{}", f.ext());
            pack(&src, &arc, &o, &Progress::default()).unwrap();
            let e = extract(&arc, "", &[], Some(&base.join("out")), None, &stop()).expect_err(f.ext());
            assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{} out: {e}", f.ext());
            fs::remove_file(&arc).unwrap();
        }
        fs::remove_dir_all(&base).unwrap();
    }

    /// Two folders of three files each, which hold their own names.
    const SOLID: &str = "\
        377abcaf271c000489f925159b0000000000000021000000000000000cadbbb1e0001400115d00320bc8230df163f8fa75897c727aacfc0000e0001400115d00320bc8230df163f8fa7589\
        7c727aacfc00000000813307ae3199ef6a4c15d5c53250eb2d327ef7972d7bf4832e1cb4fe6db0fcd6dedc72f5d3560679bf50f10d9be08fd360d1b2f90570ae803c5fcbd90957c8367624\
        ba09a26aa70cd0c2a6093ef1743784f0ea11748c256eea503b164904dd684a07be3dddd1e017063201096900070b01000123030101055d001000000c80ee0a01b9d795740000";

    /// One file of a 7z whose files share a block: the ones before it are decoded for nothing,
    /// and that can be cancelled too.
    #[test]
    fn one_file_of_a_solid_7z() {
        host();
        let base = std::env::temp_dir().join(format!("sc_arc_solid_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let arc = base.join("s.7z");
        let names = ["d/a.txt", "d/b.txt", "d/c.txt"];
        let bytes: Vec<u8> = (0..SOLID.len() / 2).map(|i| u8::from_str_radix(&SOLID[i * 2..i * 2 + 2], 16).unwrap()).collect();
        fs::write(&arc, bytes).unwrap();
        for n in names {
            let (out, p) = (base.join("out"), Progress::default());
            extract(&arc, "1d", &[format!("1{n}")], Some(&out), None, &p).unwrap();
            assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
            assert_eq!(fs::read(out.join(&n[2..])).unwrap(), n.as_bytes());
            assert_eq!(p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
            fs::remove_dir_all(&out).unwrap();
        }
        let p = Progress { cancel: true.into(), ..Default::default() };
        let e = extract(&arc, "1d", &["1d/c.txt".into()], Some(&base.join("out")), None, &p).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{e}");
        assert!(!base.join("out").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn volumes_and_separate_archives() {
        host();
        let base = std::env::temp_dir().join(format!("sc_arc_vol_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        // Incompressible data, so the sizes are predictable.
        let mut x: u64 = 0x9E3779B97F4A7C15;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 }).collect()
        };
        fs::create_dir_all(base.join("src")).unwrap();
        for i in 0..5 {
            fs::write(base.join(format!("src/f{i}.bin")), noise(40_000)).unwrap();
        }
        let p = Progress::default();
        // Split: one archive in 30 KB volumes, opened and extracted through the first.
        for f in [Zip, SevenZ, TarGz] {
            let arc = base.join(format!("split.{}", f.ext()));
            let o = PackOpts { format: f, level: 6, password: String::new(), volumes: Volumes::Split(30_000) };
            let vols = pack(&[base.join("src")], &arc, &o, &p).unwrap_or_else(|e| panic!("{} split: {e}", f.ext()));
            assert!(vols.len() >= 7, "{} volumes: {}", f.ext(), vols.len());
            assert!(vols.iter().all(|v| fs::metadata(v).unwrap().len() <= 30_000));
            assert_eq!(vols[0], vol_name(&arc, 0));
            let first = &vols[0];
            assert!(Format::of(first) == Some(f));
            assert!(list(first, None).unwrap().iter().any(|e| e.name == "src/f4.bin" && e.size == 40_000));
            let out = base.join(format!("out_split_{}", f.ext()));
            extract(first, "", &[], Some(&out), None, &p).unwrap();
            assert_eq!(fs::read(out.join("src/f3.bin")).unwrap(), fs::read(base.join("src/f3.bin")).unwrap());
            assert!(modify(first, &["src/f0.bin".into()], &[], "", None, &p).is_err(), "split archives are read-only");
            assert!(base.read_dir().unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".part")));
        }
        // Separate: standalone zips of at most 100 KB, two 40 KB files each.
        let arc = base.join("sep.zip");
        let o = PackOpts { format: Zip, level: 6, password: "pw".into(), volumes: Volumes::Separate(100_000) };
        let zips = pack(&[base.join("src")], &arc, &o, &p).unwrap();
        assert_eq!(zips, (1..=3).map(|i| base.join(format!("sep_{i:03}.zip"))).collect::<Vec<_>>());
        let mut names = Vec::new();
        for z in &zips {
            assert!(fs::metadata(z).unwrap().len() <= 100_000);
            extract(z, "", &[], None, Some("pw"), &p).unwrap();
            names.extend(list(z, None).unwrap().into_iter().filter(|e| !e.is_dir).map(|e| e.name));
        }
        names.sort();
        assert_eq!(names, (0..5).map(|i| format!("src/f{i}.bin")).collect::<Vec<_>>());
        // Everything in one: the plain name.
        let o = PackOpts { volumes: Volumes::Separate(1 << 30), ..o };
        assert_eq!(pack(&[base.join("src")], &base.join("all.zip"), &o, &p).unwrap(), vec![base.join("all.zip")]);
        // A file that cannot fit: an error, and nothing is left behind.
        let o = PackOpts { volumes: Volumes::Separate(20_000), ..o };
        let e = pack(&[base.join("src")], &base.join("small.zip"), &o, &p).unwrap_err();
        assert!(e.to_string().starts_with("err_volume_fit"), "{e}");
        assert!(!base.join("small_001.zip").exists() && !base.join("small.zip").exists());
        assert!(base.read_dir().unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains(".part")));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn changing_an_encrypted_archive_keeps_it_encrypted() {
        host();
        let base = std::env::temp_dir().join(format!("sc_arc_change_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        tree(&base);
        let (new, p) = (base.join("new.txt"), Progress::default());
        fs::write(&new, b"added later").unwrap();
        for f in [Zip, SevenZ] {
            let arc = base.join(format!("a.{}", f.ext()));
            pack(&[base.join("src")], &arc, &PackOpts { format: f, level: 6, password: "pw".into(), volumes: Volumes::One }, &p).unwrap();
            let before = fs::read(&arc).unwrap();
            for wrong in [None, Some("other")] {
                let e = modify(&arc, &[], std::slice::from_ref(&new), "src", wrong, &p).unwrap_err();
                assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{} {e}", f.ext());
                assert!(fs::read(&arc).unwrap() == before);
            }
            modify(&arc, &["src/a.txt".into()], std::slice::from_ref(&new), "src", Some("pw"), &p).unwrap();
            let out = base.join("out");
            for name in ["src/new.txt", "src/sub/b.bin"] {
                let e = extract(&arc, "src", &[name.into()], Some(&out), None, &p).unwrap_err();
                assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{} {name} {e}", f.ext());
            }
            extract(&arc, "", &[], Some(&out), Some("pw"), &p).unwrap();
            assert_eq!(fs::read(out.join("src/new.txt")).unwrap(), b"added later");
            assert_eq!(fs::read(out.join("src/sub/b.bin")).unwrap(), vec![7u8; 300_000]);
            assert!(!out.join("src/a.txt").exists());
            fs::remove_dir_all(&out).unwrap();
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn zip_slip_is_refused() {
        assert!(safe_join(Path::new("/x"), "../evil").is_none());
        assert!(safe_join(Path::new("/x"), "a/../../evil").is_none());
        assert_eq!(safe_join(Path::new("/x"), "a/b"), Some(Path::new("/x").join("a").join("b")));
    }
}