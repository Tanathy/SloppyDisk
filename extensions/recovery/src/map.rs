//! What is known about every byte of the source: a sorted list of stretches that
//! covers it end to end, each in one state. Reads consult it (a known bad stretch
//! is not touched again until the rescue), passes move stretches between states.
//! The states follow ddrescue's: untried, then good or failed; a failed block is
//! trimmed from its edges, then scraped sector by sector, and what still fails is bad.

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum St {
    Untried = 0,
    /// Jumped over after a read error nearby: not tried yet, left for the rescue.
    Deferred = 1,
    Good = 2,
    /// Read, but far slower than the rest: a weak area.
    Slow = 3,
    /// A block read that failed: its edges are tried sector by sector.
    NonTrimmed = 4,
    /// Between failed edge sectors: each sector is tried on its own.
    NonScraped = 5,
    /// A sector that failed on its own.
    Bad = 6,
}

impl St {
    pub const ALL: [St; 7] = [St::Untried, St::Deferred, St::Good, St::Slow, St::NonTrimmed, St::NonScraped, St::Bad];

    pub fn from_u8(b: u8) -> Option<St> {
        St::ALL.get(b as usize).copied()
    }

    /// Read without error.
    pub fn read(self) -> bool {
        matches!(self, St::Good | St::Slow)
    }

    /// Known or assumed unreadable for now: reads give zeros, the rescue comes back.
    pub fn failed(self) -> bool {
        matches!(self, St::Deferred | St::NonTrimmed | St::NonScraped | St::Bad)
    }

    /// Which state a map cell shows when its slice holds several: the worst wins.
    pub fn rank(self) -> u8 {
        match self {
            St::Untried => 0,
            St::Good => 1,
            St::Slow => 2,
            St::Deferred => 3,
            St::NonTrimmed => 4,
            St::NonScraped => 5,
            St::Bad => 6,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Map {
    pub size: u64,
    /// (start, end, state), sorted, touching, no two neighbours in the same state.
    v: Vec<(u64, u64, St)>,
    /// Bumped on every change: views redraw when it moves.
    pub gen: u64,
}

impl Map {
    pub fn new(size: u64) -> Map {
        Map { size, v: if size > 0 { vec![(0, size, St::Untried)] } else { Vec::new() }, gen: 0 }
    }

    pub fn from_parts(size: u64, v: Vec<(u64, u64, St)>) -> Option<Map> {
        let mut at = 0;
        for &(s, e, _) in &v {
            if s != at || e <= s {
                return None;
            }
            at = e;
        }
        (at == size).then(|| {
            let mut m = Map { size, v, gen: 0 };
            m.merge(0, m.v.len());
            m
        })
    }

    pub fn parts(&self) -> &[(u64, u64, St)] {
        &self.v
    }

    /// Index of the stretch holding `at`.
    fn index(&self, at: u64) -> usize {
        self.v.partition_point(|s| s.1 <= at)
    }

    pub fn at(&self, at: u64) -> St {
        self.v.get(self.index(at)).map_or(St::Bad, |s| s.2)
    }

    /// Stretches overlapping [from, to), clipped to it.
    pub fn segments(&self, from: u64, to: u64) -> impl Iterator<Item = (u64, u64, St)> + '_ {
        let to = to.min(self.size);
        self.v[self.index(from)..].iter().take_while(move |s| s.0 < to).map(move |&(s, e, st)| (s.max(from), e.min(to), st))
    }

    /// Sets [from, to) to `st` where `only` says yes to the state found there.
    pub fn set_where(&mut self, from: u64, to: u64, st: St, only: impl Fn(St) -> bool) {
        let to = to.min(self.size);
        if from >= to {
            return;
        }
        let i = self.index(from);
        let mut j = i;
        let mut out: Vec<(u64, u64, St)> = Vec::new();
        while j < self.v.len() && self.v[j].0 < to {
            let (s, e, old) = self.v[j];
            let new = if only(old) { st } else { old };
            if s < from {
                out.push((s, from, old));
            }
            out.push((s.max(from), e.min(to), new));
            if e > to {
                out.push((to, e, old));
            }
            j += 1;
        }
        if out.iter().zip(&self.v[i..j]).all(|(a, b)| a == b) && out.len() == j - i {
            return;
        }
        let n = out.len();
        self.v.splice(i..j, out);
        self.merge(i.saturating_sub(1), i + n + 1);
        self.gen += 1;
    }

    pub fn set(&mut self, from: u64, to: u64, st: St) {
        self.set_where(from, to, st, |_| true);
    }

    /// Joins neighbours in the same state within [a, b).
    fn merge(&mut self, a: usize, b: usize) {
        let b = b.min(self.v.len());
        let mut k = a;
        let mut i = a + 1;
        while i < b.min(self.v.len()) {
            if self.v[k].2 == self.v[i].2 {
                self.v[k].1 = self.v[i].1;
                self.v.remove(i);
            } else {
                k = i;
                i += 1;
            }
        }
        // The stretch after the window may now match the last one in it.
        if k + 1 < self.v.len() && self.v[k].2 == self.v[k + 1].2 {
            self.v[k].1 = self.v[k + 1].1;
            self.v.remove(k + 1);
        }
    }

    /// Bytes in each state, indexed by `St as usize`.
    pub fn totals(&self) -> [u64; 7] {
        let mut t = [0u64; 7];
        for &(s, e, st) in &self.v {
            t[st as usize] += e - s;
        }
        t
    }

    /// Stretches in a state that `want` accepts, in order.
    pub fn ranges(&self, want: impl Fn(St) -> bool) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        for &(s, e, st) in &self.v {
            if want(st) {
                match out.last_mut() {
                    Some(l) if l.1 == s => l.1 = e,
                    _ => out.push((s, e)),
                }
            }
        }
        out
    }

    /// Bytes of [from, to) that are failed (unreadable for now).
    pub fn failed_in(&self, from: u64, to: u64) -> u64 {
        self.segments(from, to).filter(|s| s.2.failed()).map(|s| s.1 - s.0).sum()
    }

    /// The worst state of each of `n` equal slices of [from, to).
    pub fn cells(&self, from: u64, to: u64, n: usize) -> Vec<St> {
        let mut out = vec![St::Untried; n];
        let span = to.saturating_sub(from).max(1);
        if n == 0 {
            return out;
        }
        for (s, e, st) in self.segments(from, to) {
            if st == St::Untried {
                continue;
            }
            let a = ((s - from) as u128 * n as u128 / span as u128) as usize;
            let b = (((e - from) as u128 * n as u128).div_ceil(span as u128) as usize).clamp(a + 1, n);
            for c in &mut out[a.min(n - 1)..b] {
                if st.rank() > c.rank() {
                    *c = st;
                }
            }
        }
        out
    }

    /// ddrescue's mapfile: each stretch as "0xPOS 0xSIZE STATUS".
    pub fn ddrescue(&self) -> String {
        let mut s = String::from("# Mapfile. Created by SillyRecovery\n0x00000000 ?\n");
        for &(a, b, st) in &self.v {
            let c = match st {
                St::Untried | St::Deferred => '?',
                St::Good | St::Slow => '+',
                St::NonTrimmed => '*',
                St::NonScraped => '/',
                St::Bad => '-',
            };
            s.push_str(&format!("0x{a:010X} 0x{:010X} {c}\n", b - a));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(m: &Map) {
        let mut at = 0;
        for w in m.v.windows(2) {
            assert_ne!(w[0].2, w[1].2, "{:?}", m.v);
        }
        for &(s, e, _) in &m.v {
            assert_eq!(s, at);
            assert!(e > s);
            at = e;
        }
        assert_eq!(at, m.size);
    }

    #[test]
    fn set_splits_and_merges() {
        let mut m = Map::new(100);
        m.set(10, 20, St::Good);
        m.set(30, 40, St::Good);
        check(&m);
        assert_eq!(m.parts().len(), 5);
        m.set(20, 30, St::Good);
        check(&m);
        assert_eq!(m.parts(), [(0, 10, St::Untried), (10, 40, St::Good), (40, 100, St::Untried)]);
        m.set(0, 100, St::Bad);
        check(&m);
        assert_eq!(m.parts(), [(0, 100, St::Bad)]);
        m.set(99, 200, St::Good);
        check(&m);
        assert_eq!(m.at(99), St::Good);
        assert_eq!(m.at(98), St::Bad);
    }

    #[test]
    fn set_where_only_touches_matching() {
        let mut m = Map::new(100);
        m.set(40, 60, St::Bad);
        m.set_where(0, 100, St::Deferred, |s| s == St::Untried);
        check(&m);
        assert_eq!(m.parts(), [(0, 40, St::Deferred), (40, 60, St::Bad), (60, 100, St::Deferred)]);
        let g = m.gen;
        m.set_where(0, 100, St::Good, |s| s == St::Untried);
        assert_eq!(m.gen, g, "nothing changed");
        assert_eq!(m.failed_in(30, 70), 40);
        assert_eq!(m.ranges(|s| s == St::Deferred), [(0, 40), (60, 100)]);
    }

    #[test]
    fn many_random_sets_stay_consistent() {
        let mut m = Map::new(10_000);
        let mut x = 12345u64;
        let mut shadow = vec![St::Untried; 10_000];
        for _ in 0..2000 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let a = (x >> 33) % 10_000;
            let len = (x >> 20) % 300 + 1;
            let st = St::ALL[((x >> 10) % 7) as usize];
            m.set(a, a + len, st);
            for s in &mut shadow[a as usize..((a + len) as usize).min(10_000)] {
                *s = st;
            }
            check(&m);
        }
        for (i, s) in shadow.iter().enumerate() {
            assert_eq!(m.at(i as u64), *s);
        }
    }

    #[test]
    fn cells_show_the_worst() {
        let mut m = Map::new(1000);
        m.set(0, 1000, St::Good);
        m.set(150, 151, St::Bad);
        m.set(500, 600, St::Slow);
        let c = m.cells(0, 1000, 10);
        assert_eq!(c[1], St::Bad);
        assert_eq!(c[5], St::Slow);
        assert_eq!(c[0], St::Good);
        assert!(m.ddrescue().contains("0x0000000096 0x0000000001 -"));
    }
}
