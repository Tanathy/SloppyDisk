//! Reading a failing drive the way ddrescue and HDDSuperClone do: while jumping is
//! on, an error or a slow read leaves the stretch after it for later (further
//! after each one in a row), and errors at a steady period, a failing head's,
//! leave the stretches it would read next for later before they are touched.
//! The stretches left are read at the end, with jumping off.

use crate::disk::{ReadAt, Skipped};
use std::io::{self, Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

const SECTOR: u64 = 512;

pub struct Guard<R> {
    r: R,
    size: u64,
    jumping: bool,
    /// Stretches left for later, sorted, not overlapping.
    later: Vec<(u64, u64)>,
    /// What is new since the last `take_skipped`.
    news: Skipped,
    bad: Vec<(u64, u64)>,
    /// The current jump; 0 after a good read.
    skip: u64,
    /// Usual seconds per MiB (a moving average of the fast reads).
    pace: f64,
    /// Error stretches: (first failed byte, first good byte after), and the open one.
    events: Vec<(u64, u64)>,
    open: Option<u64>,
    /// Where predicted bad-head stretches are marked up to.
    head_to: u64,
}

/// A failing head shows as errors at a steady period: each head reads its own
/// band of tracks in turn. From the last 5 error stretches: (period, width) when
/// the gaps are within a quarter of their median and the stretches are narrow.
pub fn head_pattern(events: &[(u64, u64)]) -> Option<(u64, u64)> {
    let last = events.get(events.len().checked_sub(5)?..)?;
    let mut gaps: Vec<u64> = last.windows(2).map(|w| w[1].0 - w[0].0).collect();
    gaps.sort_unstable();
    let period = gaps[gaps.len() / 2];
    let regular = gaps.iter().all(|&g| g.abs_diff(period) * 4 <= period);
    let width = last.iter().map(|e| e.1 - e.0).max()?;
    (regular && period > 0 && width * 2 <= period).then_some((period, width))
}

impl<R: Read + Seek> Guard<R> {
    pub fn new(r: R, size: u64) -> Self {
        Guard { r, size, jumping: false, later: Vec::new(), news: Skipped::default(), bad: Vec::new(), skip: 0, pace: 0.0, events: Vec::new(), open: None, head_to: 0 }
    }

    /// One read: Ok(None) on a media error, Ok(Some(slow)) when read.
    fn fill(&mut self, at: u64, buf: &mut [u8]) -> io::Result<Option<bool>> {
        let t0 = Instant::now();
        self.r.seek(SeekFrom::Start(at))?;
        let mut n = 0;
        while n < buf.len() {
            match self.r.read(&mut buf[n..]) {
                Ok(0) => {
                    buf[n..].fill(0);
                    break;
                }
                Ok(k) => n += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(e),
                Err(_) => return Ok(None),
            }
        }
        // Slow: far slower than this drive usually reads, or under about 1 MB/s
        // before that is known. Relative, so a drive slow everywhere is not skipped whole.
        let el = t0.elapsed();
        let per = el.as_secs_f64() / (buf.len() as f64 / (1 << 20) as f64).max(1.0 / 256.0);
        let slow = el > Duration::from_millis(300) && if self.pace > 0.0 { per > self.pace * 8.0 } else { el > Duration::from_millis(300) + Duration::from_micros(buf.len() as u64) };
        if !slow {
            self.pace = if self.pace == 0.0 { per } else { self.pace * 0.95 + per * 0.05 };
        }
        Ok(Some(slow))
    }

    fn leave(&mut self, a: u64, b: u64) {
        let b = b.min(self.size);
        if a >= b {
            return;
        }
        self.news.ranges.push((a, b));
        self.later.push((a, b));
        self.later.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::new();
        for r in self.later.drain(..) {
            match out.last_mut() {
                Some(l) if r.0 <= l.1 => l.1 = l.1.max(r.1),
                _ => out.push(r),
            }
        }
        self.later = out;
    }

    /// After an error or a slow read: the next stretch is left for later, longer
    /// after each in a row, at most ddrescue's 1% of the source (16 MiB..1 GiB).
    fn jump(&mut self, from: u64) {
        let max = (self.size / 100).clamp(16 << 20, 1 << 30);
        self.skip = if self.skip == 0 { 1 << 20 } else { (self.skip * 2).min(max) };
        self.leave(from, from + self.skip);
    }

    /// Errors repeating like a failing head's: the 16 stretches it reads next are
    /// left for the end, each with a margin (the period drifts across zones).
    fn bad_head(&mut self, at: u64) {
        let Some((period, width)) = head_pattern(&self.events) else { return };
        let last = self.events[self.events.len() - 1].0;
        let margin = width / 2 + period / 16;
        let mut any = false;
        for k in 1..=16 {
            let a = (last + k * period).saturating_sub(margin).max(at).max(self.head_to);
            let b = (last + k * period + width + margin).min(self.size);
            if a < b {
                self.leave(a, b);
                self.head_to = b;
                any = true;
            }
        }
        if any {
            self.news.head = Some(period);
        }
    }

    /// The part of `at..end` not left for later, from `at` on: (start, end).
    fn next_part(&self, at: u64, end: u64) -> Option<(u64, u64)> {
        let mut p = at;
        for &(a, b) in &self.later {
            if b <= p {
                continue;
            }
            if a <= p {
                p = b;
                continue;
            }
            break;
        }
        if p >= end {
            return None;
        }
        let stop = self.later.iter().find(|r| r.0 > p).map_or(end, |r| r.0.min(end));
        Some((p, stop))
    }

    fn salvage(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        for (i, s) in buf.chunks_mut(SECTOR as usize).enumerate() {
            let o = at + i as u64 * SECTOR;
            if self.fill(o, s)?.is_none() {
                s.fill(0);
                match self.bad.last_mut() {
                    Some(l) if l.0 + l.1 == o => l.1 += s.len() as u64,
                    _ => self.bad.push((o, s.len() as u64)),
                }
            }
        }
        Ok(())
    }
}

impl<R: Read + Seek> ReadAt for Guard<R> {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        crate::disk::aligned(at, buf, &mut |at, buf| self.read_sectors(at, buf))
    }

    fn take_bad(&mut self) -> Vec<(u64, u64)> {
        std::mem::take(&mut self.bad)
    }

    fn jumping(&mut self, on: bool) {
        self.jumping = on;
    }

    fn take_skipped(&mut self) -> Skipped {
        std::mem::take(&mut self.news)
    }
}

impl<R: Read + Seek> Guard<R> {
    fn read_sectors(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        if !self.jumping {
            if self.fill(at, buf)?.is_none() {
                // One bad sector fails the whole read: only the bad ones are lost.
                self.salvage(at, buf)?;
            }
            return Ok(());
        }
        buf.fill(0);
        let end = at + buf.len() as u64;
        let mut p = at;
        while let Some((a, b)) = self.next_part(p, end) {
            let piece = &mut buf[(a - at) as usize..(b - at) as usize];
            match self.fill(a, piece)? {
                Some(slow) => {
                    if let Some(start) = self.open.take() {
                        self.events.push((start, a));
                        self.bad_head(a);
                    }
                    if slow {
                        self.news.slow += 1;
                        self.jump(b);
                    } else {
                        self.skip = 0;
                    }
                }
                None => {
                    piece.fill(0);
                    self.open.get_or_insert(a);
                    self.leave(a, b);
                    self.jump(b);
                }
            }
            p = b;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn ev(starts: &[u64]) -> Vec<(u64, u64)> {
        starts.iter().map(|&s| (s << 20, (s + 2) << 20)).collect()
    }

    #[test]
    fn head_pattern_needs_regular_errors() {
        assert_eq!(head_pattern(&ev(&[10, 110, 205, 310, 410])), Some((100 << 20, 2 << 20)));
        assert_eq!(head_pattern(&ev(&[10, 110, 210, 310])), None, "too few");
        assert_eq!(head_pattern(&ev(&[10, 30, 205, 220, 410])), None, "irregular");
    }

    /// Fails reads that touch `bad`; logs every read.
    struct Disk {
        c: io::Cursor<Vec<u8>>,
        bad: Vec<(u64, u64)>,
        reads: Arc<Mutex<Vec<u64>>>,
    }
    impl Read for Disk {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let p = self.c.position();
            self.reads.lock().unwrap().push(p);
            if self.bad.iter().any(|&(a, b)| p < b && a < p + buf.len() as u64) {
                return Err(io::Error::other("media"));
            }
            self.c.read(buf)
        }
    }
    impl Seek for Disk {
        fn seek(&mut self, s: SeekFrom) -> io::Result<u64> {
            self.c.seek(s)
        }
    }

    #[test]
    fn errors_leave_the_next_stretch_for_later() {
        let reads = Arc::new(Mutex::new(Vec::new()));
        let size = 64u64 << 20;
        let d = Disk { c: io::Cursor::new(vec![7u8; size as usize]), bad: vec![(10 << 20, (10 << 20) + 512)], reads: reads.clone() };
        let mut g = Guard::new(d, size);
        g.jumping(true);
        let mut b = vec![0u8; 1 << 20];
        for i in 0..20u64 {
            g.read_at(i << 20, &mut b).unwrap();
            if i == 11 {
                assert!(b.iter().all(|&x| x == 0), "the stretch after the error is not read");
            }
        }
        assert!(!reads.lock().unwrap().contains(&(11 << 20)));
        assert_eq!(g.take_skipped().ranges, [(10 << 20, 11 << 20), (11 << 20, 12 << 20)]);
        assert_eq!(g.later, [(10 << 20, 12 << 20)]);
        // Later, without jumping: read, only the bad sector lost.
        g.jumping(false);
        g.read_at(10 << 20, &mut b).unwrap();
        assert_eq!(g.take_bad(), [(10 << 20, 512)]);
        assert!(b[512..].iter().all(|&x| x == 7));
    }

    #[test]
    fn a_failing_heads_stretches_are_left_ahead() {
        let size = 2u64 << 30;
        let bad: Vec<(u64, u64)> = (0..5u64).map(|k| ((10 + k * 100) << 20, (11 + k * 100) << 20)).collect();
        let d = Disk { c: io::Cursor::new(vec![0u8; 8]), bad, reads: Arc::default() };
        let mut g = Guard::new(d, size);
        g.jumping(true);
        let mut b = vec![0u8; 1 << 20];
        for k in 0..5u64 {
            g.read_at((10 + k * 100) << 20, &mut b).unwrap();
            g.read_at((40 + k * 100) << 20, &mut b).unwrap();
        }
        assert_eq!(g.take_skipped().head, Some(100 << 20));
        let next = 510u64 << 20;
        assert!(g.later.iter().any(|&(a, b)| a <= next && next + (1 << 20) <= b), "the head's next stretch is left for later");
    }
}
