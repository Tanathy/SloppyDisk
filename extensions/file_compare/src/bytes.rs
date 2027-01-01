//! Two files byte by byte, however large: only the places that differ are kept.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// Differences closer than this are one place.
const NEAR: u64 = 16;
/// Places kept; of more, the last one goes on to the end.
const MOST: usize = 200_000;

#[derive(Default)]
pub struct Scan {
    pub cancel: AtomicBool,
    pub done: AtomicU64,
    pub places: Mutex<Vec<Range<u64>>>,
    pub error: Mutex<Option<String>>,
    pub finished: AtomicBool,
}

fn add(v: &mut Vec<Range<u64>>, r: Range<u64>) {
    let full = v.len() >= MOST;
    match v.last_mut() {
        Some(l) if r.start < l.end + NEAR || full => l.end = r.end,
        _ => v.push(r),
    }
}

pub fn scan(a: &Path, b: &Path, s: &Scan) -> io::Result<()> {
    const BLOCK: usize = 1 << 20;
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (la, lb) = (a.metadata()?.len(), b.metadata()?.len());
    let (mut x, mut y, mut at) = (Vec::with_capacity(BLOCK), Vec::with_capacity(BLOCK), 0u64);
    let mut found = Vec::new();
    while !s.cancel.load(Relaxed) {
        x.clear();
        y.clear();
        (&mut a).take(BLOCK as u64).read_to_end(&mut x)?;
        (&mut b).take(BLOCK as u64).read_to_end(&mut y)?;
        let n = x.len().min(y.len());
        if x[..n] != y[..n] {
            for (i, _) in x.iter().zip(&y).enumerate().filter(|(_, (p, q))| p != q) {
                add(&mut found, at + i as u64..at + i as u64 + 1);
            }
            s.places.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&found);
        }
        at += n as u64;
        s.done.store(at, Relaxed);
        if x.len() != y.len() || n < BLOCK {
            if la != lb {
                add(&mut found, at..la.max(lb));
            }
            break;
        }
    }
    *s.places.lock().unwrap_or_else(|e| e.into_inner()) = found;
    Ok(())
}

/// Up to `n` bytes from `at`; fewer at the end.
pub fn piece(f: &mut File, at: u64, n: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(n);
    if f.seek(SeekFrom::Start(at)).is_ok() {
        // What cannot be read shows as missing.
        let _ = f.take(n as u64).read_to_end(&mut v);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_that_differ() {
        let dir = std::env::temp_dir();
        let (p, q) = (dir.join(format!("sc_bytes_a_{}", std::process::id())), dir.join(format!("sc_bytes_b_{}", std::process::id())));
        let a = vec![7u8; 3 << 20];
        let run = |b: &[u8]| {
            std::fs::write(&p, &a).unwrap();
            std::fs::write(&q, b).unwrap();
            let s = Scan::default();
            scan(&p, &q, &s).unwrap();
            s.places.into_inner().unwrap()
        };
        assert!(run(&a).is_empty());
        let mut b = a.clone();
        for i in [5, 10, 100, (1 << 20) - 1, 1 << 20] {
            b[i] = 0;
        }
        let m = 1u64 << 20;
        assert_eq!(run(&b), [5..11, 100..101, m - 1..m + 1]);
        b.truncate(200);
        assert_eq!(run(&b), [5..11, 100..101, 200..3 * m]);
        assert_eq!(piece(&mut File::open(&q).unwrap(), 190, 99).len(), 10);
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&q).unwrap();
    }
}
