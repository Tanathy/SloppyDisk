//! The passes over the disk's surface, ddrescue's way: a quick sampled look, a
//! full first pass that jumps over damage, then the rescue: the jumped-over
//! stretches read backwards, failed blocks trimmed from their edges sector by
//! sector, the rest scraped one sector at a time, and bad sectors retried.
//! Every step works off the map, so a stopped pass goes on where it was.

use crate::map::{Map, St};
use crate::scan::lock;
use sc_api::{tr, trf};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

const SECTOR: u64 = 512;
const BLOCK: u64 = 64 << 10;
const SAMPLES: u64 = 4096;
/// Passes over the bad sectors at the end.
const RETRIES: u32 = 2;

/// What is known of the disk's surface, and the pass running over it.
pub struct Surface {
    pub size: u64,
    pub map: Mutex<Map>,
    pub phase: Mutex<String>,
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub stop: AtomicBool,
    pub finished: AtomicBool,
    /// The drive stopped answering; the pass waits for it.
    pub waiting: AtomicBool,
    pub error: Mutex<Option<String>>,
}

impl Surface {
    pub fn new(size: u64) -> Surface {
        let size = size / SECTOR * SECTOR;
        Surface { size, map: Mutex::new(Map::new(size)), phase: Mutex::default(), done: AtomicU64::new(0), total: AtomicU64::new(0), stop: AtomicBool::new(false), finished: AtomicBool::new(true), waiting: AtomicBool::new(false), error: Mutex::new(None) }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn progress(&self, done: u64, total: u64) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    fn phase(&self, p: String) {
        *lock(&self.phase) = p;
        self.progress(0, 0);
    }

    /// Stretches in a state, and their total.
    fn todo(&self, want: impl Fn(St) -> bool) -> (Vec<(u64, u64)>, u64) {
        let r = lock(&self.map).ranges(want);
        let n = r.iter().map(|x| x.1 - x.0).sum();
        (r, n)
    }
}

/// One read. Ok(false): a media error on a drive that answers; Err: stopped.
fn piece(r: &mut (impl Read + Seek), at: u64, buf: &mut [u8]) -> io::Result<bool> {
    let res = r.seek(SeekFrom::Start(at)).and_then(|_| r.read_exact(buf));
    match res {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(e),
        Err(_) => Ok(false),
    }
}

/// i-th of 2^bits in bit-reversed order: the samples spread over the whole
/// disk first and fill in between, so a stopped sampling still covers it all.
fn spread(i: u64, bits: u32) -> u64 {
    i.reverse_bits() >> (64 - bits)
}

/// Spread samples: where the damage is, roughly, in little time.
pub fn sampled(s: &Surface, r: &mut (impl Read + Seek)) -> io::Result<()> {
    s.phase(tr("rec_pass_sample").into());
    let gap = (s.size / SAMPLES).max(BLOCK);
    let n = s.size / gap;
    let bits = n.next_power_of_two().trailing_zeros().max(1);
    let mut buf = vec![0u8; BLOCK as usize];
    let mut done = 0;
    for i in 0..1u64 << bits {
        let k = spread(i, bits);
        if k >= n {
            continue;
        }
        if s.stopped() {
            return Ok(());
        }
        s.progress(done, n);
        done += 1;
        let at = k * gap;
        let len = BLOCK.min(s.size - at);
        if lock(&s.map).at(at) != St::Untried {
            continue;
        }
        let ok = piece(r, at, &mut buf[..len as usize])?;
        lock(&s.map).set(at, at + len, if ok { St::Good } else { St::NonTrimmed });
    }
    Ok(())
}

/// Every untried stretch once, in order; after an error the stretch ahead is
/// left for the rescue, further after each error in a row.
pub fn full(s: &Surface, r: &mut (impl Read + Seek)) -> io::Result<()> {
    s.phase(tr("rec_pass_full").into());
    let mut buf = vec![0u8; BLOCK as usize];
    // ddrescue's limit: 1% of the disk, at most 1 GiB.
    let max = (s.size / 100).clamp(16 << 20, 1 << 30);
    let mut skip = 0;
    loop {
        let todo = lock(&s.map).ranges(|x| x == St::Untried);
        let Some(&(a, end)) = todo.first() else { break };
        let left: u64 = todo.iter().map(|r| r.1 - r.0).sum();
        s.progress(s.size - left, s.size);
        if s.stopped() {
            return Ok(());
        }
        // Up to the next block boundary, so the map's stretches line up with blocks.
        let b = end.min((a / BLOCK + 1) * BLOCK);
        if piece(r, a, &mut buf[..(b - a) as usize])? {
            lock(&s.map).set(a, b, St::Good);
            skip = 0;
        } else {
            skip = if skip == 0 { 1 << 20 } else { (skip * 2).min(max) };
            let mut m = lock(&s.map);
            m.set(a, b, St::NonTrimmed);
            m.set_where(b, (b + skip).min(s.size), St::Deferred, |x| x == St::Untried);
        }
    }
    s.progress(s.size, s.size);
    Ok(())
}

/// The jumped-over stretches block by block, from the end backwards (a damaged
/// zone is approached from its other side).
fn retry(s: &Surface, r: &mut (impl Read + Seek)) -> io::Result<()> {
    let (ranges, total) = s.todo(|x| x == St::Deferred || x == St::Untried);
    if total == 0 {
        return Ok(());
    }
    s.phase(trf("rec_pass_back", &[&sc_api::fmt_size(total)]));
    let mut buf = vec![0u8; BLOCK as usize];
    let mut done = 0;
    for &(a, b) in ranges.iter().rev() {
        let mut q = b;
        while q > a {
            if s.stopped() {
                return Ok(());
            }
            s.progress(done, total);
            let p = if q % BLOCK == 0 { q - BLOCK } else { q / BLOCK * BLOCK }.max(a);
            let ok = piece(r, p, &mut buf[..(q - p) as usize])?;
            lock(&s.map).set(p, q, if ok { St::Good } else { St::NonTrimmed });
            done += q - p;
            q = p;
        }
    }
    Ok(())
}

/// Failed blocks read sector by sector from both edges until a sector fails;
/// what lies between is left for scraping.
fn trim(s: &Surface, r: &mut (impl Read + Seek)) -> io::Result<()> {
    let (ranges, total) = s.todo(|x| x == St::NonTrimmed);
    if total == 0 {
        return Ok(());
    }
    s.phase(trf("rec_pass_trim", &[&sc_api::fmt_size(total)]));
    let mut buf = [0u8; SECTOR as usize];
    let mut done = 0;
    for &(a, b) in &ranges {
        let mut lo = a;
        while lo < b {
            if s.stopped() {
                return Ok(());
            }
            let ok = piece(r, lo, &mut buf)?;
            lock(&s.map).set(lo, lo + SECTOR, if ok { St::Good } else { St::Bad });
            lo += SECTOR;
            if !ok {
                break;
            }
        }
        let mut hi = b;
        while hi > lo {
            if s.stopped() {
                return Ok(());
            }
            let ok = piece(r, hi - SECTOR, &mut buf)?;
            lock(&s.map).set(hi - SECTOR, hi, if ok { St::Good } else { St::Bad });
            hi -= SECTOR;
            if !ok {
                break;
            }
        }
        lock(&s.map).set_where(lo, hi, St::NonScraped, |x| x == St::NonTrimmed);
        done += b - a;
        s.progress(done, total);
    }
    Ok(())
}

/// Every sector of the stretches in `want`, on its own; what fails is bad.
fn sectors(s: &Surface, r: &mut (impl Read + Seek), want: impl Fn(St) -> bool, backwards: bool) -> io::Result<()> {
    let (ranges, total) = s.todo(&want);
    let mut buf = [0u8; SECTOR as usize];
    let mut done = 0;
    let order: Vec<(u64, u64)> = if backwards { ranges.into_iter().rev().collect() } else { ranges };
    for (a, b) in order {
        for i in 0..(b - a) / SECTOR {
            if s.stopped() {
                return Ok(());
            }
            let p = if backwards { b - (i + 1) * SECTOR } else { a + i * SECTOR };
            let ok = piece(r, p, &mut buf)?;
            lock(&s.map).set(p, p + SECTOR, if ok { St::Good } else { St::Bad });
            done += SECTOR;
            s.progress(done, total);
        }
    }
    Ok(())
}

fn scrape(s: &Surface, r: &mut (impl Read + Seek)) -> io::Result<()> {
    let (_, total) = s.todo(|x| x == St::NonScraped);
    if total == 0 {
        return Ok(());
    }
    s.phase(trf("rec_pass_scrape", &[&sc_api::fmt_size(total)]));
    sectors(s, r, |x| x == St::NonScraped, false)
}

fn retry_bad(s: &Surface, r: &mut (impl Read + Seek)) -> io::Result<()> {
    for i in 0..RETRIES {
        let (_, total) = s.todo(|x| x == St::Bad);
        if total == 0 || s.stopped() {
            return Ok(());
        }
        s.phase(trf("rec_pass_retry", &[&(i + 1).to_string(), &RETRIES.to_string(), &sc_api::fmt_size(total)]));
        sectors(s, r, |x| x == St::Bad, i % 2 == 0)?;
    }
    Ok(())
}

/// The rescue: jumped-over stretches, trimming, scraping, retries, in order.
pub fn rescue(s: &Surface, r: &mut (impl Read + Seek)) -> io::Result<()> {
    retry(s, r)?;
    for pass in [trim, scrape, retry_bad] {
        if s.stopped() {
            return Ok(());
        }
        pass(s, r)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disk whose sectors in `bad` fail every time.
    struct Bad {
        d: io::Cursor<Vec<u8>>,
        bad: Vec<u64>,
    }
    impl Read for Bad {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let p = self.d.position();
            if self.bad.iter().any(|&s| s < p + b.len() as u64 && s + SECTOR > p) {
                return Err(io::Error::other("crc"));
            }
            self.d.read(b)
        }
    }
    impl Seek for Bad {
        fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
            self.d.seek(p)
        }
    }

    /// The full pass jumps over the damage; the rescue then narrows it down to
    /// exactly the bad sectors, the rest read.
    #[test]
    fn passes_narrow_damage_to_bad_sectors() {
        sc_net::testing::host();
        let size = 64u64 << 20;
        let bad = vec![(5 << 20) + 3 * SECTOR, (5 << 20) + 4 * SECTOR, (40 << 20) + 7 * SECTOR];
        let mut r = Bad { d: io::Cursor::new(vec![0u8; size as usize]), bad: bad.clone() };
        let s = Surface::new(size);
        full(&s, &mut r).unwrap();
        assert!(lock(&s.map).ranges(|x| x == St::Deferred).iter().map(|x| x.1 - x.0).sum::<u64>() >= 1 << 20, "jumped over");
        rescue(&s, &mut r).unwrap();
        let want: Vec<(u64, u64)> = vec![((5 << 20) + 3 * SECTOR, 2 * SECTOR), ((40 << 20) + 7 * SECTOR, SECTOR)];
        assert_eq!(lock(&s.map).ranges(St::failed).into_iter().map(|(a, b)| (a, b - a)).collect::<Vec<_>>(), want);
        assert_eq!(lock(&s.map).totals()[St::Good as usize], size - 3 * SECTOR);
    }

    /// Samples spread over the disk; the one on damage is a failed block.
    #[test]
    fn samples_find_the_damage() {
        sc_net::testing::host();
        let size = 64u64 << 20;
        let mut r = Bad { d: io::Cursor::new(vec![0u8; size as usize]), bad: vec![(5 << 20) + 3 * SECTOR] };
        let s = Surface::new(size);
        sampled(&s, &mut r).unwrap();
        let m = lock(&s.map);
        assert_eq!(m.ranges(|x| x == St::NonTrimmed), [(5 << 20, (5 << 20) + BLOCK)]);
        assert_eq!(m.totals()[St::Good as usize], size - BLOCK);
    }

    #[test]
    fn a_stopped_pass_ends_quietly() {
        sc_net::testing::host();
        let s = Surface::new(8 << 20);
        s.stop.store(true, Ordering::Relaxed);
        let mut r = io::Cursor::new(vec![0u8; 8 << 20]);
        full(&s, &mut r).unwrap();
        assert_eq!(lock(&s.map).totals()[St::Untried as usize], 8 << 20);
    }
}
