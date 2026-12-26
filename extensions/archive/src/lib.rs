//! Native extension (sc_api). Archives as folders: list, extract, test, pack, and add to / delete from an
//! existing archive. zip, 7z, tar, tar.gz/.bz2/.xz/.zst and single-file
//! .gz/.bz2/.xz/.zst. Every codec is pure Rust.
//! Changing an archive writes a new one next to it and swaps it in at the end, so
//! a failed or cancelled job never leaves a half-written archive behind.
//! Packing can cut by size: volumes ("a.zip.001", ".002"... opened as one by the
//! first) or standalone zips ("a_001.zip"...), none over the limit.

#[cfg(windows)]
#[path = "memory_windows.rs"]
mod memory;
#[cfg(not(windows))]
#[path = "memory_linux.rs"]
mod memory;

use sc_api::{tr, trf, ArcEntry, Archiver, JobProgress, PackFormat, PackSpec, Plugin, Volumes};
use chrono::{Datelike, Local, TimeZone, Timelike};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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

fn zerr(e: zip::result::ZipError) -> io::Error {
    let s = e.to_string();
    if s.to_lowercase().contains("password") { pw_error() } else { other(s) }
}

fn serr(e: sevenz_rust2::Error) -> io::Error {
    match e {
        sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => pw_error(),
        e => other(e.to_string()),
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

fn zip_time(t: zip::DateTime) -> Option<SystemTime> {
    let d = chrono::NaiveDate::from_ymd_opt(t.year().into(), t.month().into(), t.day().into())?;
    let dt = d.and_hms_opt(t.hour().into(), t.minute().into(), t.second().into())?;
    Local.from_local_datetime(&dt).earliest().map(SystemTime::from)
}

fn to_zip_time(t: SystemTime) -> Option<zip::DateTime> {
    let l: chrono::DateTime<Local> = t.into();
    zip::DateTime::from_date_and_time(l.year() as u16, l.month() as u8, l.day() as u8, l.hour() as u8, l.minute() as u8, l.second() as u8).ok()
}

fn decoder<'a, R: Read + 'a>(f: Format, r: R) -> io::Result<Box<dyn Read + 'a>> {
    let r = BufReader::with_capacity(1 << 16, r);
    Ok(match f {
        TarGz | Gz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        TarBz2 | Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        TarXz | Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
        TarZst | Zst => Box::new(zstd::stream::read::Decoder::with_buffer(r)?),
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
impl Sink for flate2::write::GzEncoder<BufWriter<Dest>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}
impl Sink for bzip2::write::BzEncoder<BufWriter<Dest>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}
impl Sink for lzma_rust2::XzWriter<BufWriter<Dest>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}
impl Sink for lzma_rust2::XzWriterMt<Stoppable<BufWriter<Dest>>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}
impl Sink for zstd::stream::write::Encoder<'static, BufWriter<Dest>> {
    fn done(self: Box<Self>) -> io::Result<()> {
        self.finish()?.flush()
    }
}

/// `level` is 0..=9 (store .. best) and is mapped onto each codec's own scale. True: the
/// encoder tells `pace` what it has coded.
fn encoder(f: Format, file: Dest, level: u32, pace: &Pace) -> io::Result<(Box<dyn Sink>, bool)> {
    let w = BufWriter::with_capacity(1 << 16, file);
    let level = level.min(9);
    if let (TarXz | Xz, (threads @ 2.., block)) = (f, lzma_threads(level, memory::free_memory())) {
        let mut o = lzma_rust2::XzOptions::with_preset(level);
        o.set_block_size(std::num::NonZeroU64::new(block));
        let mut x = lzma_rust2::XzWriterMt::new(Stoppable { inner: w, stop: pace.stop.clone() }, o, threads)?;
        if pace.counts {
            x.set_progress(pace.coded.clone())?;
        }
        return Ok((Box::new(x), pace.counts));
    }
    let sink: Box<dyn Sink> = match f {
        TarGz | Gz => Box::new(flate2::write::GzEncoder::new(w, flate2::Compression::new(level))),
        TarBz2 | Bz2 => Box::new(bzip2::write::BzEncoder::new(w, bzip2::Compression::new(level.max(1)))),
        TarXz | Xz => Box::new(lzma_rust2::XzWriter::new(w, lzma_rust2::XzOptions::with_preset(level))?),
        TarZst | Zst => Box::new(zstd::stream::write::Encoder::new(w, (level as i32 * 2).clamp(1, 19))?),
        _ => Box::new(w),
    };
    Ok((sink, false))
}

/// Memory the threads of one LZMA2 encoder may take together, and never more than a quarter
/// of what is free.
const LZMA_MEMORY: u64 = 1 << 30;

/// Threads for LZMA2 at `level`, and the bytes each codes on its own. An encoder takes about
/// 12 times its dictionary, and holds a block and what it became.
fn lzma_threads(level: u32, free: u64) -> (u32, u64) {
    let dict = lzma_rust2::LzmaOptions::with_preset(level).dict_size as u64;
    let block = (dict * 2).max(16 << 20);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) as u64;
    (cores.min(LZMA_MEMORY.min(free / 4) / (dict * 12 + block * 2)).max(1) as u32, block)
}

/// Between a job and an encoder that works on threads: it has read far ahead of what is done.
struct Pace {
    /// Bytes coded so far; they are the progress when `counts`, else the bytes read are.
    coded: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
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
    let pace = Pace { coded: Arc::default(), stop: Arc::default(), counts };
    let ended = AtomicBool::new(false);
    let res = std::thread::scope(|s| {
        let watch = s.spawn(|| {
            let mut told = 0;
            loop {
                let last = ended.load(Ordering::Acquire);
                let n = pace.coded.load(Ordering::Relaxed).min(total);
                p.advance(n - told);
                told = n;
                if last {
                    break;
                }
                if p.cancelled() {
                    pace.stop.store(true, Ordering::Relaxed);
                }
                std::thread::park_timeout(Duration::from_millis(100));
            }
        });
        let _end = End(&ended, watch.thread().clone());
        f(&pace)
    });
    res.or_else(|e| cancelled(p).and(Err(e)))
}

/// Refuses to write once stopped: the encoder behind it then ends.
struct Stoppable<W> {
    inner: W,
    stop: Arc<AtomicBool>,
}

impl<W: Write> Write for Stoppable<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(other("stopped"));
        }
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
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
            let z = zip::ZipArchive::new(BufReader::new(open(arc)?)).map_err(zerr)?;
            // Central directory only: `by_index_raw` would seek to every local header.
            for i in 0..z.len() {
                let f = z.by_index_data(i).map_err(zerr)?;
                let name = String::from_utf8_lossy(f.name_raw()).into_owned();
                v.push(ArcEntry {
                    name: clean(&name),
                    is_dir: f.is_dir(),
                    size: f.size(),
                    modified: f.last_modified().and_then(zip_time),
                    encrypted: f.encrypted(),
                });
            }
        }
        SevenZ => {
            let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
            let a = sevenz_rust2::Archive::read(&mut open(arc)?, &pw).map_err(serr)?;
            for (i, e) in a.files.iter().enumerate() {
                v.push(ArcEntry {
                    name: clean(e.name()),
                    is_dir: e.is_directory(),
                    size: e.size(),
                    modified: e.has_last_modified_date.then(|| e.last_modified_date().into()),
                    encrypted: a.is_file_encrypted(i),
                });
            }
        }
        f if f.is_tar() => {
            let mut t = tar::Archive::new(decoder(f, open(arc)?)?);
            for e in t.entries()? {
                let e = e?;
                let h = e.header();
                v.push(ArcEntry {
                    name: clean(&String::from_utf8_lossy(&e.path_bytes())),
                    is_dir: h.entry_type().is_dir(),
                    size: h.size().unwrap_or(0),
                    modified: h.mtime().ok().map(|s| UNIX_EPOCH + Duration::from_secs(s)),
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
            let mut z = zip::ZipArchive::new(BufReader::new(open(arc)?)).map_err(zerr)?;
            let mut todo = Vec::new();
            let mut total = 0;
            for i in 0..z.len() {
                let f = z.by_index_data(i).map_err(zerr)?;
                let name = clean(&String::from_utf8_lossy(f.name_raw()));
                if !sel.hit(&name) {
                    continue;
                }
                total += f.size();
                todo.push((i, name, f.is_dir(), f.encrypted(), f.last_modified().and_then(zip_time), f.unix_mode()));
            }
            p.set_total(total.max(1));
            for (i, name, is_dir, enc, mtime, _mode) in todo {
                let Some(out) = target(&name) else { continue };
                set_current(p, &name);
                if is_dir {
                    mkdir(&out)?;
                    continue;
                }
                let mut f = match (enc, password) {
                    (true, None) => return Err(pw_error()),
                    (true, Some(pw)) => z.by_index_decrypt(i, pw.as_bytes()).map_err(zerr)?,
                    _ => z.by_index(i).map_err(zerr)?,
                };
                write(&mut f, &out, mtime, true).map_err(|e| if enc && e.kind() == io::ErrorKind::InvalidData { pw_error() } else { e })?;
            }
        }
        SevenZ => {
            let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
            let mut src = open(arc)?;
            let a = sevenz_rust2::Archive::read(&mut src, &pw).map_err(serr)?;
            let hit = |e: &sevenz_rust2::ArchiveEntry| sel.hit(&clean(e.name()));
            p.set_total(a.files.iter().filter(|e| hit(e)).map(|e| e.size()).sum::<u64>().max(1));
            let step = |e: &sevenz_rust2::ArchiveEntry, data: &mut dyn Read| -> io::Result<()> {
                let name = clean(e.name());
                let Some(out) = target(&name).filter(|_| hit(e)) else {
                    // The entries after it build on its data.
                    return io::copy(&mut Counted { inner: data, p, count: false }, &mut io::sink()).map(|_| ());
                };
                set_current(p, &name);
                if e.is_directory() {
                    return mkdir(&out);
                }
                let mtime = e.has_last_modified_date.then(|| e.last_modified_date().into());
                write(data, &out, mtime, true)
            };
            let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as u32;
            for i in 0..a.blocks.len() {
                let block = sevenz_rust2::BlockDecoder::new(threads, i, &a, &pw, &mut src);
                let mut left = block.entries().iter().filter(|e| hit(e)).count();
                if left == 0 {
                    continue;
                }
                let mut failed: Option<io::Error> = None;
                let res = block.for_each_entries(&mut |e, data| {
                    if left == 0 {
                        return Ok(false);
                    }
                    left -= hit(e) as usize;
                    failed = step(e, data).err();
                    Ok(failed.is_none())
                });
                if let Some(e) = failed {
                    return Err(e);
                }
                res.map_err(serr)?;
            }
            // Folders and empty files are in no block.
            for (e, block) in a.files.iter().zip(&a.stream_map.file_block_index) {
                if block.is_none() && hit(e) {
                    step(e, &mut io::empty())?;
                }
            }
        }
        f if f.is_tar() => {
            // Tarballs are streams: progress follows the compressed bytes read.
            p.set_total(arc_len.max(1));
            let mut t = tar::Archive::new(decoder(f, Counted { inner: open(arc)?, p, count: true })?);
            for e in t.entries()? {
                let mut e = e?;
                let name = clean(&String::from_utf8_lossy(&e.path_bytes()));
                if name.is_empty() || !sel.hit(&name) {
                    continue;
                }
                let Some(out) = target(&name) else { continue };
                set_current(p, &name);
                let kind = e.header().entry_type();
                let mtime = e.header().mtime().ok().map(|s| UNIX_EPOCH + Duration::from_secs(s));
                if kind.is_dir() {
                    mkdir(&out)?;
                } else if kind.is_file() || kind == tar::EntryType::Continuous {
                    write(&mut e, &out, mtime, false)?;
                } else if kind.is_symlink() && dest.is_some() {
                } else if kind.is_hard_link() && dest.is_some() {
                    // Hard links point at an entry extracted earlier: copy it.
                    if let (Ok(Some(l)), Some(d)) = (e.link_name(), dest) {
                        if let Some(src) = rel(&clean(&l.to_string_lossy())).and_then(|r| safe_join(d, &r)) {
                            let _ = fs::copy(src, &out);
                        }
                    }
                }
            }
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
        let mut cur: Option<(zip::ZipWriter<BufWriter<File>>, u64)> = None;
        for it in items {
            {
                let mut w = zip::ZipWriter::new(BufWriter::new(File::create(&one)?));
                zip_add(&mut w, std::slice::from_ref(it), o, p)?;
                w.finish().map_err(zerr)?.flush()?;
            }
            let cost = fs::metadata(&one)?.len().saturating_sub(ZIP_EOCD);
            if ZIP_EOCD + cost > limit {
                return Err(other(trf("err_volume_fit", &[&it.name, &fmt_size(ZIP_EOCD + cost), &fmt_size(limit)])));
            }
            if cur.as_ref().is_some_and(|(_, used)| used + cost > limit) {
                if let Some((w, _)) = cur.take() {
                    w.finish().map_err(zerr)?.flush()?;
                }
            }
            let (w, used) = match &mut cur {
                Some(c) => c,
                None => {
                    let part = part_path(&numbered(parts.len()));
                    let w = zip::ZipWriter::new(BufWriter::new(File::create(&part)?));
                    parts.push(part);
                    cur.insert((w, ZIP_EOCD))
                }
            };
            let mut src = zip::ZipArchive::new(BufReader::new(File::open(&one)?)).map_err(zerr)?;
            w.raw_copy_file(src.by_index_raw(0).map_err(zerr)?).map_err(zerr)?;
            *used += cost;
        }
        if let Some((w, _)) = cur {
            w.finish().map_err(zerr)?.flush()?;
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
    let o = PackOpts { format: fmt, level: 6, password: String::new(), volumes: Volumes::One };
    // What stays is coded again too, but is no part of the job's total.
    let res = paced(p, false, 0, |pace| {
        match fmt {
            Zip => {
                let mut old = zip::ZipArchive::new(BufReader::new(File::open(arc)?)).map_err(zerr)?;
                let mut w = zip::ZipWriter::new(BufWriter::new(File::create(&part)?));
                for i in 0..old.len() {
                    cancelled(p)?;
                    let f = old.by_index_raw(i).map_err(zerr)?;
                    let name = clean(&String::from_utf8_lossy(f.name_raw()));
                    if keep(&name, f.is_dir()) {
                        // Raw copy: no recompression, encrypted entries stay intact.
                        w.raw_copy_file(f).map_err(zerr)?;
                    }
                }
                zip_add(&mut w, &items, &o, p)?;
                w.finish().map_err(zerr)?.flush()
            }
            SevenZ => {
                let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
                let mut r = sevenz_rust2::ArchiveReader::new(File::open(arc)?, pw).map_err(serr)?;
                let mut w = sevenz_rust2::ArchiveWriter::create(&part).map_err(serr)?;
                let mut failed: Option<io::Error> = None;
                r.for_each_entries(|e, data| {
                    let name = clean(e.name());
                    let step = (|| -> io::Result<()> {
                        cancelled(p)?;
                        if !keep(&name, e.is_directory()) {
                            io::copy(data, &mut io::sink())?;
                            return Ok(());
                        }
                        let reader = (!e.is_directory()).then_some(data);
                        sevenz_methods(&mut w, &o, e.size(), pace);
                        w.push_archive_entry(e.clone(), reader).map_err(serr)?;
                        Ok(())
                    })();
                    match step {
                        Ok(()) => Ok(true),
                        Err(err) => {
                            failed = Some(err);
                            Ok(false)
                        }
                    }
                })
                .map_err(serr)?;
                if let Some(e) = failed {
                    return Err(e);
                }
                sevenz_add(&mut w, &items, &o, p, pace)?;
                w.finish()?;
                Ok(())
            }
            f => {
                let mut old = tar::Archive::new(decoder(f, File::open(arc)?)?);
                let mut b = tar::Builder::new(encoder(f, Dest::File(File::create(&part)?), o.level, pace)?.0);
                for e in old.entries()? {
                    cancelled(p)?;
                    let mut e = e?;
                    let path = e.path_bytes().into_owned();
                    let name = clean(&String::from_utf8_lossy(&path));
                    let mut h = e.header().clone();
                    if !keep(&name, h.entry_type().is_dir()) {
                        continue;
                    }
                    let link = e.link_name_bytes().map(|l| l.into_owned());
                    let path = String::from_utf8_lossy(&path).into_owned();
                    match link {
                        Some(l) if h.entry_type().is_symlink() || h.entry_type().is_hard_link() => {
                            b.append_link(&mut h, &path, String::from_utf8_lossy(&l).as_ref())?
                        }
                        _ => b.append_data(&mut h, &path, &mut e)?,
                    }
                }
                tar_add(&mut b, &items, p, true)?;
                b.into_inner()?.done()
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
            let mut w = zip::ZipWriter::new(BufWriter::new(out));
            zip_add(&mut w, items, o, p)?;
            w.finish().map_err(zerr)?.flush()
        }
        SevenZ => {
            let mut w = sevenz_rust2::ArchiveWriter::new(out).map_err(serr)?;
            // The header's too, whatever the entries need.
            sevenz_methods(&mut w, o, 0, pace);
            if !o.password.is_empty() {
                w.set_encrypt_header(true);
            }
            sevenz_add(&mut w, items, o, p, pace)?;
            w.finish()?;
            Ok(())
        }
        f if f.is_tar() => {
            let (e, coded) = encoder(f, out, o.level, pace)?;
            let mut b = tar::Builder::new(e);
            tar_add(&mut b, items, p, !coded)?;
            b.into_inner()?.done()
        }
        f => {
            let (mut w, coded) = encoder(f, out, o.level, pace)?;
            set_current(p, &items[0].name);
            io::copy(&mut Counted { inner: File::open(&items[0].src)?, p, count: !coded }, &mut w)?;
            w.done()
        }
    }
}

fn zip_add<W: Write + io::Seek>(w: &mut zip::ZipWriter<W>, items: &[Item], o: &PackOpts, p: &Progress) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    let method = if o.level == 0 { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
    for it in items {
        cancelled(p)?;
        set_current(p, &it.name);
        let md = fs::metadata(&it.src)?;
        let mut opts = SimpleFileOptions::default()
            .compression_method(method)
            .compression_level((o.level > 0).then_some(o.level as i64))
            .large_file(it.len >= u32::MAX as u64);
        if let Some(t) = md.modified().ok().and_then(to_zip_time) {
            opts = opts.last_modified_time(t);
        }
        let opts = if o.password.is_empty() { opts } else { opts.with_aes_encryption(zip::AesMode::Aes256, &o.password) };
        if it.is_dir {
            w.add_directory(format!("{}/", it.name), opts).map_err(zerr)?;
        } else {
            w.start_file(&it.name, opts).map_err(zerr)?;
            io::copy(&mut Counted { inner: File::open(&it.src)?, p, count: true }, w)?;
        }
    }
    Ok(())
}

/// Sets how the next entry of `len` bytes is coded: on threads when it has more than one block.
/// True: the encoder tells `pace` what it has coded.
fn sevenz_methods<W: Write + io::Seek>(w: &mut sevenz_rust2::ArchiveWriter<W>, o: &PackOpts, len: u64, pace: &Pace) -> bool {
    use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
    let mut methods: Vec<sevenz_rust2::EncoderConfiguration> = Vec::new();
    if !o.password.is_empty() {
        methods.push(AesEncoderOptions::new(sevenz_rust2::Password::from(o.password.as_str())).into());
    }
    let (threads, block) = lzma_threads(o.level, memory::free_memory());
    let many = o.level > 0 && threads > 1 && len > block;
    methods.push(if o.level == 0 {
        sevenz_rust2::EncoderMethod::COPY.into()
    } else if many {
        let mut l = Lzma2Options::from_level_mt(o.level, threads, block);
        l.set_cancellation(pace.stop.clone());
        if pace.counts {
            l.set_progress(pace.coded.clone());
        }
        l.into()
    } else {
        Lzma2Options::from_level(o.level).into()
    });
    w.set_content_methods(methods);
    many && pace.counts
}

fn sevenz_add<W: Write + io::Seek>(w: &mut sevenz_rust2::ArchiveWriter<W>, items: &[Item], o: &PackOpts, p: &Progress, pace: &Pace) -> io::Result<()> {
    for it in items {
        cancelled(p)?;
        set_current(p, &it.name);
        let entry = sevenz_rust2::ArchiveEntry::from_path(&it.src, it.name.clone());
        if it.is_dir {
            w.push_archive_entry::<File>(entry, None).map_err(serr)?;
        } else {
            let coded = sevenz_methods(w, o, it.len, pace);
            w.push_archive_entry(entry, Some(Counted { inner: File::open(&it.src)?, p, count: !coded })).map_err(serr)?;
        }
    }
    Ok(())
}

fn tar_add<W: Write>(b: &mut tar::Builder<W>, items: &[Item], p: &Progress, count: bool) -> io::Result<()> {
    for it in items {
        cancelled(p)?;
        set_current(p, &it.name);
        let md = fs::metadata(&it.src)?;
        let mut h = tar::Header::new_gnu();
        h.set_metadata(&md);
        if it.is_dir {
            h.set_size(0);
            b.append_data(&mut h, format!("{}/", it.name), io::empty())?;
        } else {
            h.set_size(it.len);
            b.append_data(&mut h, &it.name, Counted { inner: File::open(&it.src)?, p, count })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) as u32;
        assert_eq!([64 << 30, 1 << 30, 100 << 20, 0].map(|free| lzma_threads(6, free).0), [cores, cores.min(2), 1, 1]);
        assert_eq!(lzma_threads(9, 64 << 30).0, 1);
        assert!(memory::free_memory() > 0);
        for (f, pw) in [(SevenZ, ""), (SevenZ, "secret"), (TarXz, ""), (Xz, "")] {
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
        let mut w = sevenz_rust2::ArchiveWriter::new(File::create(&arc).unwrap()).unwrap();
        for block in 0..2 {
            let entries = names.iter().map(|n| sevenz_rust2::ArchiveEntry::new_file(&format!("{block}{n}"))).collect();
            let data: Vec<sevenz_rust2::SourceReader<&[u8]>> = names.iter().map(|n| n.as_bytes().into()).collect();
            w.push_archive_entries(entries, data).unwrap();
        }
        w.finish().unwrap();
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
    fn zip_slip_is_refused() {
        assert!(safe_join(Path::new("/x"), "../evil").is_none());
        assert!(safe_join(Path::new("/x"), "a/../../evil").is_none());
        assert_eq!(safe_join(Path::new("/x"), "a/b"), Some(Path::new("/x").join("a").join("b")));
    }
}