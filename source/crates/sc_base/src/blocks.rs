//! A stream cut into blocks that are packed on threads of their own.

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Shared with whoever waits: how far it is, and the wish to end it.
#[derive(Clone, Default)]
pub struct Pace {
    pub coded: Arc<AtomicU64>,
    pub stop: Arc<AtomicBool>,
}

impl Pace {
    /// Adds to `coded`. False: stop.
    pub fn tell(&self, n: usize) -> bool {
        self.coded.fetch_add(n as u64, Ordering::Relaxed);
        !self.stop.load(Ordering::Relaxed)
    }
}

type Job<T> = JoinHandle<io::Result<T>>;
type Work<T> = dyn Fn(&[u8]) -> io::Result<T> + Send + Sync;

pub struct Blocks<T> {
    size: usize,
    threads: usize,
    now: Vec<u8>,
    jobs: VecDeque<Job<T>>,
    work: Arc<Work<T>>,
    pace: Pace,
}

impl<T: Send + 'static> Blocks<T> {
    pub fn new(size: usize, threads: usize, pace: Pace, work: impl Fn(&[u8]) -> io::Result<T> + Send + Sync + 'static) -> Self {
        Blocks { size, threads, now: Vec::new(), jobs: VecDeque::new(), work: Arc::new(work), pace }
    }

    /// Takes what fits in the current block. Finished ones go to `put`, in order.
    pub fn add(&mut self, buf: &[u8], put: &mut dyn FnMut(T) -> io::Result<()>) -> io::Result<usize> {
        if self.now.len() == self.size {
            self.start(put)?;
        }
        let n = buf.len().min(self.size - self.now.len());
        self.now.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn start(&mut self, put: &mut dyn FnMut(T) -> io::Result<()>) -> io::Result<()> {
        if self.threads < 2 {
            put((self.work)(&self.now)?)?;
            self.now.clear();
            return Ok(());
        }
        while self.jobs.len() >= self.threads {
            self.next(put)?;
        }
        let (data, work) = (std::mem::take(&mut self.now), self.work.clone());
        self.jobs.push_back(std::thread::Builder::new().spawn(move || work(&data))?);
        Ok(())
    }

    fn next(&mut self, put: &mut dyn FnMut(T) -> io::Result<()>) -> io::Result<()> {
        match self.jobs.pop_front().map(|j| j.join()) {
            Some(Ok(r)) => put(r?),
            Some(Err(_)) => Err(io::Error::other("a packing thread ended")),
            None => Ok(()),
        }
    }

    /// Packs the last block; it may be shorter, but is never empty.
    pub fn finish(mut self, put: &mut dyn FnMut(T) -> io::Result<()>) -> io::Result<()> {
        if self.jobs.is_empty() {
            self.threads = 1;
        }
        if !self.now.is_empty() {
            self.start(put)?;
        }
        while !self.jobs.is_empty() {
            self.next(put)?;
        }
        Ok(())
    }
}

/// No thread outlives it.
impl<T> Drop for Blocks<T> {
    fn drop(&mut self) {
        if !self.jobs.is_empty() {
            self.pace.stop.store(true, Ordering::Relaxed);
            self.jobs.drain(..).for_each(|j| drop(j.join()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_order_and_stopped() {
        for threads in [1, 3] {
            let mut b = Blocks::new(10, threads, Pace::default(), |d| {
                std::thread::sleep(std::time::Duration::from_millis(d[0] as u64 % 7));
                Ok(d.to_vec())
            });
            let mut out = Vec::new();
            let all: Vec<u8> = (0..255).collect();
            let mut rest = &all[..];
            while !rest.is_empty() {
                let n = b.add(rest, &mut |v| { out.push(v); Ok(()) }).unwrap();
                rest = &rest[n..];
            }
            b.finish(&mut |v| { out.push(v); Ok(()) }).unwrap();
            assert_eq!(out.len(), 26);
            assert_eq!(out.concat(), all);
        }
        let pace = Pace::default();
        let p = pace.clone();
        let mut b = Blocks::new(1, 4, pace, move |_| {
            while p.tell(1) {
                std::thread::yield_now();
            }
            Err::<(), _>(io::Error::other("stopped"))
        });
        for v in 0..3 {
            b.add(&[v], &mut |_| Ok(())).unwrap();
        }
        drop(b);
    }
}
