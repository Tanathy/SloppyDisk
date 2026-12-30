//! Copies stretches from one disk to another. What cannot be read is tried in smaller pieces
//! a limited number of times, then left as zeros and reported. Every block written has a
//! checksum, taken from what was read, and is read back against it at the end.

use crate::block::Disk;
use std::io;
use std::ops::Range;
use std::sync::mpsc::{channel, sync_channel};

/// Read and written at once.
const BLOCK: usize = 1 << 20;
/// A block that fails is read again in pieces of this size, and those that fail by physical sector.
const PIECE: usize = 64 << 10;
/// Times one sector is tried again: a dying drive is not worn out for it.
const RETRIES: u32 = 2;
/// Blocks read ahead of the writing.
const AHEAD: usize = 4;

/// One partition, or a whole disk: the parts `used` (offsets inside it) go from `from` to `to`.
pub struct Stretch {
    pub from: u64,
    pub to: u64,
    pub len: u64,
    pub used: Vec<Range<u64>>,
}

/// So many bytes from one place of the source to one of the target.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Run {
    pub from: u64,
    pub to: u64,
    pub len: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Copy,
    Verify,
}

/// What a cloning is at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Shrink,
    Prepare,
    Copy,
    Finish,
    /// The target's files put in one piece each.
    Tidy,
}

/// Told how far it is, asked whether to go on.
pub trait Watch: Sync {
    fn step(&self, _: Step) {}
    fn at(&self, phase: Phase, done: u64, total: u64);
    /// All that will be copied, in this order, before the first of it is.
    fn laid(&self, _: Vec<Run>) {}
    /// `len` bytes from `at`, counted as `done` is, are lost.
    fn fault(&self, _: Phase, _at: u64, _len: u64) {}
    /// Comes back when the work may go on.
    fn rest(&self) {}
    fn stopped(&self) -> bool;
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    pub copied: u64,
    /// Unreadable on the source; zeros stand in their place on the target.
    pub unread: Vec<Range<u64>>,
    /// On the target, not what was read from the source, even written again.
    pub differs: Vec<Range<u64>>,
    /// Read back; else nobody knows what the target holds.
    pub verified: bool,
}

impl Report {
    /// Everything is there, as far as it was looked at.
    pub fn whole(&self) -> bool {
        self.unread.is_empty() && self.differs.is_empty()
    }
}

struct Block {
    from: u64,
    to: u64,
    len: u32,
    sum: u32,
}

fn stop() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "stopped")
}

/// The disk is no longer there: nothing more to try.
fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotConnected
}

fn add(v: &mut Vec<Range<u64>>, r: Range<u64>) {
    match v.last_mut() {
        Some(l) if l.end == r.start => l.end = r.end,
        _ => v.push(r),
    }
}

/// Reads whatever can be read; the rest is zeros and goes into `unread`.
fn read(d: &mut dyn Disk, at: u64, buf: &mut [u8], unread: &mut Vec<Range<u64>>, watch: &dyn Watch) -> io::Result<()> {
    match d.read(at, buf) {
        Ok(()) => return Ok(()),
        Err(e) if gone(&e) => return Err(e),
        Err(_) => {}
    }
    let least = (d.physical().max(d.sector()) as usize).min(PIECE);
    for (i, piece) in buf.chunks_mut(PIECE).enumerate() {
        let at = at + (i * PIECE) as u64;
        match d.read(at, piece) {
            Ok(()) => continue,
            Err(e) if gone(&e) => return Err(e),
            Err(_) => {}
        }
        for (j, part) in piece.chunks_mut(least).enumerate() {
            let at = at + (j * least) as u64;
            let mut left = RETRIES;
            while let Err(e) = d.read(at, part) {
                if watch.stopped() {
                    return Err(stop());
                }
                if gone(&e) {
                    return Err(e);
                }
                if left == 0 {
                    part.fill(0);
                    add(unread, at..at + part.len() as u64);
                    break;
                }
                left -= 1;
            }
        }
    }
    Ok(())
}

/// The blocks of `s`, on sectors both disks can do.
fn blocks(stretches: &[Stretch], unit: u64) -> Vec<Block> {
    let mut v = Vec::new();
    for s in stretches {
        let mut free = 0;
        for r in &s.used {
            let end = r.end.next_multiple_of(unit).min(s.len);
            let mut at = (r.start / unit * unit).max(free);
            while at < end {
                let len = (end - at).min(BLOCK as u64);
                v.push(Block { from: s.from + at, to: s.to + at, len: len as u32, sum: 0 });
                at += len;
            }
            free = free.max(end);
        }
    }
    v
}

/// `blocks` with those in one that follow each other on both disks.
fn runs(blocks: &[Block]) -> Vec<Run> {
    let mut v: Vec<Run> = Vec::new();
    for b in blocks {
        match v.last_mut() {
            Some(r) if r.from + r.len == b.from && r.to + r.len == b.to => r.len += b.len as u64,
            _ => v.push(Run { from: b.from, to: b.to, len: b.len as u64 }),
        }
    }
    v
}

/// Err: it was stopped, a disk went away or the target could not be written; the target is
/// then of no use.
pub fn copy(src: &mut dyn Disk, dst: &mut dyn Disk, stretches: &[Stretch], verify: bool, watch: &dyn Watch) -> io::Result<Report> {
    let mut blocks = blocks(stretches, src.sector().max(dst.sector()) as u64);
    let total: u64 = blocks.iter().map(|b| b.len as u64).sum();
    let mut report = Report { verified: verify, ..Default::default() };
    watch.laid(runs(&blocks));
    watch.at(Phase::Copy, 0, total);

    std::thread::scope(|scope| -> io::Result<()> {
        let (full, filled) = sync_channel::<io::Result<Vec<u8>>>(AHEAD);
        let (back, empty) = channel::<Vec<u8>>();
        let (src, unread) = (&mut *src, &mut report.unread);
        let list: Vec<(u64, usize)> = blocks.iter().map(|b| (b.from, b.len as usize)).collect();
        scope.spawn(move || {
            let mut done = 0;
            for (at, len) in list {
                let mut buf = empty.try_recv().unwrap_or_default();
                buf.resize(len, 0);
                let mut bad = Vec::new();
                let r = read(src, at, &mut buf, &mut bad, watch).map(|()| buf);
                for b in bad {
                    watch.fault(Phase::Copy, done + b.start - at, b.end - b.start);
                    add(unread, b);
                }
                done += len as u64;
                let last = r.is_err();
                // Nobody takes it: the writing has ended.
                if full.send(r).is_err() || last {
                    return;
                }
            }
        });
        for b in &mut blocks {
            watch.rest();
            if watch.stopped() {
                return Err(stop());
            }
            let buf = filled.recv().map_err(|_| io::Error::other("the reading ended"))??;
            b.sum = sc_base::crc::hash(&buf);
            dst.write(b.to, &buf)?;
            report.copied += b.len as u64;
            watch.at(Phase::Copy, report.copied, total);
            let _ = back.send(buf);
        }
        Ok(())
    })?;
    dst.flush()?;
    if !verify {
        return Ok(report);
    }

    let (mut done, mut buf) = (0, Vec::new());
    for b in &blocks {
        watch.rest();
        if watch.stopped() {
            return Err(stop());
        }
        buf.resize(b.len as usize, 0);
        if !same(dst, b, &mut buf)? {
            // Once more, if the source still gives what it gave.
            read(src, b.from, &mut buf, &mut Vec::new(), watch)?;
            let again = sc_base::crc::hash(&buf) == b.sum && dst.write(b.to, &buf).and_then(|()| dst.flush()).is_ok() && same(dst, b, &mut buf)?;
            if !again {
                add(&mut report.differs, b.to..b.to + b.len as u64);
                watch.fault(Phase::Verify, done, b.len as u64);
            }
        }
        done += b.len as u64;
        watch.at(Phase::Verify, done, total);
    }
    Ok(report)
}

fn same(d: &mut dyn Disk, b: &Block, buf: &mut [u8]) -> io::Result<bool> {
    match d.read(b.to, buf) {
        Ok(()) => Ok(sc_base::crc::hash(buf) == b.sum),
        Err(e) if gone(&e) => Err(e),
        Err(_) => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::Mem;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[derive(Default)]
    struct Quiet {
        done: AtomicU64,
        /// Stops once so much is copied.
        until: Option<u64>,
        laid: std::sync::Mutex<Vec<Run>>,
        faults: std::sync::Mutex<Vec<(Phase, u64, u64)>>,
    }

    impl Watch for Quiet {
        fn at(&self, _: Phase, done: u64, total: u64) {
            assert!(done <= total);
            self.done.store(done, Relaxed);
        }
        fn laid(&self, r: Vec<Run>) {
            *self.laid.lock().unwrap() = r;
        }
        fn fault(&self, p: Phase, at: u64, len: u64) {
            self.faults.lock().unwrap().push((p, at, len));
        }
        fn stopped(&self) -> bool {
            self.until.is_some_and(|u| self.done.load(Relaxed) >= u)
        }
    }

    /// A disk with faults.
    struct Hurt {
        disk: Mem,
        /// Sectors that cannot be read, and how often each was tried.
        bad: Vec<u64>,
        tries: Vec<u32>,
        /// Writes to this place go wrong so many times.
        spoils: (u64, u32),
        gone_after: Option<u64>,
    }

    impl Hurt {
        fn new(disk: Mem) -> Hurt {
            Hurt { disk, bad: Vec::new(), tries: Vec::new(), spoils: (u64::MAX, 0), gone_after: None }
        }
    }

    impl Disk for Hurt {
        fn size(&self) -> u64 {
            self.disk.size()
        }
        fn sector(&self) -> u32 {
            self.disk.sector()
        }
        fn read(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
            let end = at + buf.len() as u64;
            if self.gone_after.is_some_and(|g| end > g) {
                return Err(io::ErrorKind::NotConnected.into());
            }
            self.tries.resize(self.bad.len(), 0);
            let mut hit = false;
            for (b, t) in self.bad.iter().zip(&mut self.tries) {
                if (at..end).contains(&(b * 512)) {
                    (*t, hit) = (*t + 1, true);
                }
            }
            if hit { Err(io::Error::other("bad sector")) } else { self.disk.read(at, buf) }
        }
        fn write(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
            self.disk.write(at, buf)?;
            if self.spoils.1 > 0 && (at..at + buf.len() as u64).contains(&self.spoils.0) {
                self.spoils.1 -= 1;
                self.disk.data[self.spoils.0 as usize] ^= 1;
            }
            Ok(())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    const MB: u64 = 1 << 20;

    fn noise(size: u64) -> Mem {
        let mut x = 1u32;
        let mut m = Mem::new(size, 512);
        m.data.iter_mut().for_each(|b| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (x >> 24) as u8 | 1;
        });
        m
    }

    fn whole(len: u64) -> Vec<Stretch> {
        vec![Stretch { from: 0, to: 0, len, used: std::iter::once(0..len).collect() }]
    }

    #[test]
    fn only_what_is_used() {
        let (mut a, mut b) = (noise(8 * MB), Mem::new(8 * MB, 4096));
        // The parts touch once they are on the target's sectors: nothing goes twice.
        let s = [Stretch { from: MB, to: 2 * MB, len: 5 * MB, used: vec![0..1000, 5000..9000, 3 * MB..5 * MB] }];
        let w = Quiet::default();
        let r = copy(&mut a, &mut b, &s, true, &w).unwrap();
        assert_eq!(*w.laid.lock().unwrap(), [Run { from: MB, to: 2 * MB, len: 12288 }, Run { from: 4 * MB, to: 5 * MB, len: 2 * MB }]);
        assert_eq!((r.copied, r.whole(), r.verified), (12288 + 2 * MB, true, true));
        let (at, n) = (2 * MB as usize, MB as usize);
        assert_eq!(b.data[at..at + 12288], a.data[n..n + 12288]);
        assert_eq!(b.data[5 * n..7 * n], a.data[4 * n..6 * n]);
        assert!(b.data[at + 12288..5 * n].iter().chain(&b.data[7 * n..]).chain(&b.data[..at]).all(|x| *x == 0));
    }

    #[test]
    fn bad_sectors_cost_only_themselves() {
        let mut a = Hurt::new(noise(3 * MB));
        a.bad = vec![5, 6, 3000];
        let mut b = Mem::new(3 * MB, 512);
        // Told where they are among what is copied, not on the disk.
        let s = vec![Stretch { from: 0, to: 0, len: 3 * MB, used: vec![0..MB / 2, MB..3 * MB] }];
        let w = Quiet::default();
        copy(&mut a, &mut Mem::new(3 * MB, 512), &s, false, &w).unwrap();
        assert_eq!(*w.faults.lock().unwrap(), [(Phase::Copy, 5 * 512, 1024), (Phase::Copy, 3000 * 512 - MB / 2, 512)]);
        a.tries.clear();
        let r = copy(&mut a, &mut b, &whole(3 * MB), true, &Quiet::default()).unwrap();
        assert_eq!(r.unread, [5 * 512..7 * 512, 3000 * 512..3001 * 512]);
        assert!(!r.whole() && r.differs.is_empty());
        // The block, the piece, the sector and its retries; no more.
        assert!(a.tries.iter().all(|t| *t == 3 + RETRIES), "{:?}", a.tries);
        for (i, (x, y)) in a.disk.data.chunks(512).zip(b.data.chunks(512)).enumerate() {
            assert_eq!(if a.bad.contains(&(i as u64)) { &[0; 512][..] } else { x }, y, "sector {i}");
        }
    }

    #[test]
    fn reading_back_finds_and_mends() {
        let mut a = noise(3 * MB);
        for (times, differs) in [(1, vec![]), (9, std::iter::once(MB..2 * MB).collect())] {
            let mut b = Hurt::new(Mem::new(3 * MB, 512));
            b.spoils = (MB + 77, times);
            let w = Quiet::default();
            let r = copy(&mut a, &mut b, &whole(3 * MB), true, &w).unwrap();
            assert_eq!(r.differs, differs);
            assert_eq!(*w.faults.lock().unwrap(), differs.iter().map(|d| (Phase::Verify, d.start, d.end - d.start)).collect::<Vec<_>>());
            assert_eq!(b.disk.data == a.data, differs.is_empty());
        }
    }

    #[test]
    fn stops_and_ends_with_the_disk() {
        let (mut a, mut b) = (noise(8 * MB), Mem::new(8 * MB, 512));
        let e = copy(&mut a, &mut b, &whole(8 * MB), true, &Quiet { until: Some(2 * MB), ..Default::default() }).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        let mut a = Hurt::new(a);
        a.gone_after = Some(5 * MB);
        assert_eq!(copy(&mut a, &mut b, &whole(8 * MB), true, &Quiet::default()).unwrap_err().kind(), io::ErrorKind::NotConnected);
        // The target smaller than thought: an error, no silence.
        assert!(copy(&mut a.disk, &mut Mem::new(4 * MB, 512), &whole(8 * MB), true, &Quiet::default()).is_err());
    }
}
