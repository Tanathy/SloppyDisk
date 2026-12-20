//! A scan's results as a read-only folder in the panels (`recovery:<n>/...`):
//! browsed and copied out (F5) like any folder, while the scan still runs.

use crate::disk::{self, ReadAt, Src};
use crate::scan::{lock, Job};
use crate::store::{read_data, Data};
use sc_api::{tr, RCaps, RStat, RemoteFs, RemoteWriter, VEntry};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub const ROOT: &str = "recovery:";

/// Open scans: (number, job, physical disk).
static SESSIONS: Mutex<Vec<(u32, Arc<Job>, u32)>> = Mutex::new(Vec::new());
/// Never reused: a panel left on a closed scan's folder does not show a newer one.
static NEXT: AtomicU32 = AtomicU32::new(1);

pub fn add(job: Arc<Job>, disk: u32) -> u32 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    lock(&SESSIONS).push((id, job, disk));
    id
}

pub fn remove(id: u32) {
    lock(&SESSIONS).retain(|x| x.0 != id);
    (sc_api::host().notify)();
}

pub fn path_of(id: u32, names: &[String]) -> PathBuf {
    PathBuf::from(format!("{ROOT}{id}/{}", names.join("/")))
}

/// (session, job, disk, names below the session's root).
fn parse(p: &Path) -> Option<(u32, Arc<Job>, u32, Vec<String>)> {
    let s = p.to_str()?.strip_prefix(ROOT)?.replace('\\', "/");
    let mut parts = s.split('/').filter(|x| !x.is_empty());
    let id: u32 = parts.next()?.parse().ok()?;
    let (_, job, disk) = lock(&SESSIONS).iter().find(|x| x.0 == id).cloned()?;
    Some((id, job, disk, parts.map(String::from).collect()))
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, tr("rec_gone"))
}

pub fn list(p: &Path) -> Option<io::Result<Vec<VEntry>>> {
    let (id, job, _, names) = parse(p)?;
    let s = lock(&job.store);
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let Some(at) = s.find(0, &refs) else { return Some(Err(gone())) };
    Some(Ok(s
        .names(at)
        .into_iter()
        .map(|(i, n)| {
            let e = &s.e[i as usize];
            let mut path = names.clone();
            path.push(n.clone());
            VEntry { name: n, path: path_of(id, &path), is_dir: e.dir, note: String::new(), size: e.size, modified: e.modified }
        })
        .collect()))
}

pub fn parent(p: &Path) -> Option<PathBuf> {
    let (id, _, _, mut names) = parse(p)?;
    names.pop()?;
    Some(path_of(id, &names))
}

pub fn fs(p: &Path) -> Option<Arc<dyn RemoteFs>> {
    parse(p)?;
    Some(Arc::new(Fs))
}

struct Fs;

/// A find's bytes, read from the disk.
struct Reader {
    src: Src<disk::Reopen<'static>>,
    data: Data,
    size: u64,
    pos: u64,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let k = read_data(&mut self.src as &mut dyn ReadAt, &self.data, self.size, self.pos, buf)?;
        self.pos += k as u64;
        Ok(k)
    }
}

fn read_only() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, tr("rec_read_only"))
}

impl RemoteFs for Fs {
    fn caps(&self) -> RCaps {
        RCaps { resume: false, atomic: false }
    }
    fn stat(&self, path: &Path) -> io::Result<Option<RStat>> {
        let Some((_, job, _, names)) = parse(path) else { return Ok(None) };
        let s = lock(&job.store);
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        Ok(s.find(0, &refs).map(|i| {
            let e = &s.e[i as usize];
            RStat { is_dir: e.dir, size: e.size, modified: e.modified }
        }))
    }
    fn list(&self, path: &Path) -> io::Result<Vec<VEntry>> {
        list(path).unwrap_or_else(|| Err(gone()))
    }
    fn open(&self, path: &Path, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        let (_, job, n, names) = parse(path).ok_or_else(gone)?;
        let (data, size) = {
            let s = lock(&job.store);
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let i = s.find(0, &refs).ok_or_else(gone)?;
            (s.e[i as usize].data.clone(), s.e[i as usize].size)
        };
        let j = job.clone();
        let r = disk::Reopen::disk(n, Box::new(move || j.stop.load(std::sync::atomic::Ordering::Relaxed)), Box::new(|_| {})).map_err(|e| io::Error::new(e.kind(), crate::denied(&e)))?;
        Ok(Box::new(Reader { src: Src::new(r), data, size, pos: offset }))
    }
    fn create(&self, _: &Path, _: u64, _: u64) -> io::Result<Box<dyn RemoteWriter>> {
        Err(read_only())
    }
    fn mkdir(&self, _: &Path) -> io::Result<()> {
        Err(read_only())
    }
    fn remove(&self, _: &Path, _: bool) -> io::Result<()> {
        Err(read_only())
    }
    fn rename(&self, _: &Path, _: &Path) -> io::Result<()> {
        Err(read_only())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Entry, State};

    #[test]
    fn folders_in_the_panel() {
        sc_net::testing::host();
        let job = Arc::new(Job::new(false, 0, 1));
        {
            let mut s = lock(&job.store);
            let v = s.folder(0, "Vol");
            s.add(Entry { name: "a.txt".into(), parent: v, dir: false, deleted: true, size: 5, modified: None, state: State::Good, data: Data::Bytes(b"hello".to_vec().into()) });
        }
        let id = add(job, 0);
        let root = PathBuf::from(format!("{ROOT}{id}/"));
        let l = list(&root).unwrap().unwrap();
        assert_eq!((l[0].name.as_str(), l[0].is_dir), ("Vol", true));
        let f = list(&l[0].path).unwrap().unwrap();
        assert_eq!((f[0].name.as_str(), f[0].size), ("a.txt", 5));
        assert_eq!(parent(&f[0].path), Some(l[0].path.clone()));
        assert_eq!(parent(&l[0].path).as_deref(), Some(Path::new(&format!("{ROOT}{id}/"))));
        assert!(Fs.stat(&f[0].path).unwrap().is_some_and(|s| !s.is_dir && s.size == 5));
        assert!(Fs.mkdir(&root).is_err());
        assert!(list(Path::new("C:\\")).is_none());
        remove(id);
        assert!(list(&root).is_none());
    }
}
