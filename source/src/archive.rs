//! Archives as folders. The app knows no format: an enabled extension with an
//! `Archiver` says which suffixes it opens and which formats it packs. Without one,
//! archives are plain files and no archive command is offered.

use crate::i18n::{tr, trf};
use crate::ops::Progress;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

pub use sc_api::{ArcEntry, PackFormat, Volumes};

/// Enabled archivers with their formats (asked each time: an extension's settings
/// may reorder them).
fn archivers() -> impl Iterator<Item = (&'static dyn sc_api::Archiver, sc_api::ArcFormats)> {
    crate::plugin::enabled().filter_map(|p| p.archiver().map(|a| (a, a.formats())))
}

/// The longest suffix an enabled archiver opens for `path`, with that archiver.
fn opener(path: &Path) -> Option<(&'static dyn sc_api::Archiver, usize)> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    archivers()
        .flat_map(|(a, f)| f.open.into_iter().filter(|s| name.len() > s.len() && name.ends_with(*s)).map(move |s| (a, s.len())).collect::<Vec<_>>())
        .max_by_key(|(_, n)| *n)
}

/// True when an enabled extension opens this file as a folder.
pub fn is_archive(path: &Path) -> bool {
    opener(path).is_some()
}

/// Pack targets of the enabled archivers.
pub fn pack_formats() -> Vec<PackFormat> {
    let mut v: Vec<PackFormat> = Vec::new();
    for (_, f) in archivers() {
        for &pf in &f.pack {
            if !v.iter().any(|x| x.ext == pf.ext) {
                v.push(pf);
            }
        }
    }
    v
}

/// File name without the archive suffix: "a.tar.gz" -> "a".
pub fn stem(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match opener(path) {
        Some((_, cut)) if name.is_char_boundary(name.len() - cut) => name[..name.len() - cut].to_string(),
        _ => name,
    }
}

/// Splits "C:\a\b.zip\dir\x" into the archive file and the inner path ("dir/x").
/// Only names with an archive suffix are stat-ed, so plain folders cost nothing.
pub fn split(path: &Path) -> Option<(PathBuf, String)> {
    for a in path.ancestors() {
        if is_archive(a) && a.is_file() {
            let inner = path.strip_prefix(a).ok()?;
            let parts: Vec<String> = inner.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            return Some((a.to_path_buf(), parts.join("/")));
        }
    }
    None
}

/// "C:\a\b.zip\dir\x" -> "dir/x" for the archive "C:\a\b.zip".
pub fn inner_name(file: &Path, path: &Path) -> Option<String> {
    let r = path.strip_prefix(file).ok()?;
    let s: Vec<String> = r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    (!s.is_empty()).then(|| s.join("/"))
}

pub fn is_password_error(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
}

pub struct PackOpts {
    /// Suffix without the dot, from `pack_formats`.
    pub format: String,
    /// 0 = store .. 9 = best.
    pub level: u32,
    /// Empty = no encryption (zip: AES-256, 7z: AES-256 incl. data).
    pub password: String,
    pub volumes: Volumes,
}

impl sc_api::JobProgress for Progress {
    fn set_total(&self, n: u64) {
        self.total.store(n, Ordering::Relaxed);
    }
    fn advance(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn set_current(&self, s: &str) {
        if let Ok(mut c) = self.current.lock() {
            c.clear();
            c.push_str(s);
        }
    }
}

fn archiver(arc: &Path) -> io::Result<&'static dyn sc_api::Archiver> {
    opener(arc).map(|(a, _)| a).ok_or_else(|| io::Error::other(tr("err_no_archiver")))
}

pub fn list(arc: &Path, password: Option<&str>) -> io::Result<Vec<ArcEntry>> {
    archiver(arc)?.list(arc, password)
}

pub fn extract(arc: &Path, base: &str, items: &[String], dest: Option<&Path>, password: Option<&str>, p: &Progress) -> io::Result<()> {
    archiver(arc)?.extract(arc, base, items, dest, password, p)
}

/// Extracts the file a panel shows as `path` (see `inner_name`) into the folder `dest`.
pub fn extract_one(arc: &Path, path: &Path, dest: &Path, password: Option<&str>, p: &(dyn sc_api::JobProgress + 'static)) -> io::Result<()> {
    let Some(item) = inner_name(arc, path) else { return Ok(()) };
    let base = item.rsplit_once('/').map_or("", |(dir, _)| dir);
    archiver(arc)?.extract(arc, base, std::slice::from_ref(&item), Some(dest), password, p)
}

/// Returns the files written (one archive, its volumes, or standalone parts).
pub fn pack(sources: &[PathBuf], dest: &Path, o: &PackOpts, p: &Progress) -> io::Result<Vec<PathBuf>> {
    let a = archivers().find(|(_, f)| f.pack.iter().any(|pf| pf.ext == o.format)).map(|(a, _)| a).ok_or_else(|| io::Error::other(tr("err_no_archiver")))?;
    a.pack(sources, dest, &sc_api::PackSpec { format: &o.format, level: o.level, password: &o.password, volumes: o.volumes }, p)
}

/// Packs, then tests every archive written (each checksum decoded) before the
/// sources are deleted: a move never loses data to a bad archive.
pub fn pack_move(sources: &[PathBuf], dest: &Path, o: &PackOpts, p: &Progress) -> io::Result<()> {
    let written = pack(sources, dest, o, p)?;
    let pw = (!o.password.is_empty()).then_some(o.password.as_str());
    // Of split volumes only the first opens; it reads all of them.
    for a in written.iter().filter(|a| is_archive(a)) {
        extract(a, "", &[], None, pw, p).map_err(|e| io::Error::other(trf("err_pack_test", &[&a.to_string_lossy(), &e.to_string()])))?;
    }
    crate::ops::remove_all(sources)
}

pub fn modify(arc: &Path, delete: &[String], sources: &[PathBuf], dir: &str, password: Option<&str>, p: &Progress) -> io::Result<()> {
    archiver(arc)?.modify(arc, delete, sources, dir, password, p)
}
