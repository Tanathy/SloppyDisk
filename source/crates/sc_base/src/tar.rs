//! Tar as a stream: ustar, GNU (long names, large numbers, sparse files) and pax for
//! reading; ustar with the GNU extras for writing.

use std::io::{self, Read, Write};
use std::time::SystemTime;

const BLOCK: usize = 512;
/// Names and pax records longer than this are damage.
const EXTRA_MAX: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    /// To an earlier entry.
    HardLink,
    /// Devices and the like.
    Other,
}

pub struct Entry {
    pub name: Vec<u8>,
    pub link: Vec<u8>,
    pub kind: Kind,
    /// Of the unpacked file.
    pub size: u64,
    /// Seconds since 1970.
    pub mtime: i64,
    /// The header blocks as stored, long name and pax records included.
    raw: Vec<u8>,
    /// Bytes stored, padding not included.
    stored: u64,
}

pub struct Reader<R> {
    from: R,
    /// Stored bytes of the current entry not read yet, and the padding after them.
    left: u64,
    pad: u64,
    /// Place in the unpacked file.
    at: u64,
    size: u64,
    /// Sparse: where data lies (place, length); between them are zeros.
    map: Option<Vec<(u64, u64)>>,
    globals: Vec<u8>,
    global: Extra,
}

/// What comes ahead of a header.
#[derive(Clone, Default)]
struct Extra {
    name: Option<Vec<u8>>,
    link: Option<Vec<u8>>,
    size: Option<u64>,
    mtime: Option<i64>,
}

fn bad(e: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

/// The text up to the first zero.
fn text(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]
}

/// An octal number, or a big-endian one when the top bit is set.
fn number(b: &[u8]) -> io::Result<i64> {
    if b[0] & 0x80 != 0 {
        // Sign extended: 0x80 starts a positive one, 0xff a negative one.
        let mut v: i128 = if b[0] & 0x40 != 0 { -1 } else { 0 };
        for (i, c) in b.iter().enumerate() {
            v = v << 8 | (if i == 0 && v == 0 { c & 0x7f } else { *c }) as i128;
            if i64::try_from(v).is_err() {
                return Err(bad("bad number in a tar header"));
            }
        }
        return Ok(v as i64);
    }
    let digits = text(b).trim_ascii();
    digits.iter().try_fold(0i64, |v, c| match c {
        b'0'..=b'7' => v.checked_mul(8)?.checked_add((c - b'0') as i64),
        _ => None,
    }).ok_or_else(|| bad("bad number in a tar header"))
}

fn size(b: &[u8]) -> io::Result<u64> {
    u64::try_from(number(b)?).map_err(|_| bad("bad number in a tar header"))
}

fn padding(n: u64) -> u64 {
    n.wrapping_neg() % BLOCK as u64
}

/// Fills `b`; false when the stream ends before its first byte.
fn fill(r: &mut impl Read, b: &mut [u8]) -> io::Result<bool> {
    let mut n = 0;
    while n < b.len() {
        match r.read(&mut b[n..]) {
            Ok(0) if n == 0 => return Ok(false),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

impl Extra {
    /// "12 path=a/b\n" records.
    fn pax(&mut self, mut b: &[u8]) -> io::Result<()> {
        while !text(b).is_empty() {
            let gap = b.iter().position(|c| *c == b' ').ok_or_else(|| bad("bad pax record"))?;
            let len = std::str::from_utf8(&b[..gap]).ok().and_then(|s| s.parse::<usize>().ok()).ok_or_else(|| bad("bad pax record"))?;
            let rec = b.get(gap + 1..len).and_then(|r| r.strip_suffix(b"\n")).ok_or_else(|| bad("bad pax record"))?;
            let eq = rec.iter().position(|c| *c == b'=').ok_or_else(|| bad("bad pax record"))?;
            let (key, value) = (&rec[..eq], &rec[eq + 1..]);
            let digits = || std::str::from_utf8(value).ok();
            match key {
                b"path" => self.name = Some(value.to_vec()),
                b"linkpath" => self.link = Some(value.to_vec()),
                b"size" => self.size = Some(digits().and_then(|s| s.parse().ok()).ok_or_else(|| bad("bad pax record"))?),
                // Seconds with a fraction.
                b"mtime" => self.mtime = digits().and_then(|s| s.split('.').next()?.parse().ok()),
                _ => {}
            }
            b = &b[len..];
        }
        Ok(())
    }
}

impl<R: Read> Reader<R> {
    pub fn new(from: R) -> Self {
        Reader { from, left: 0, pad: 0, at: 0, size: 0, map: None, globals: Vec::new(), global: Extra::default() }
    }

    /// The next entry, whatever is unread of the one before; None at the end.
    pub fn next_entry(&mut self) -> io::Result<Option<Entry>> {
        self.skip(self.left + self.pad)?;
        (self.left, self.pad) = (0, 0);
        let mut raw = Vec::new();
        let mut own = Extra::default();
        loop {
            let mut h = [0u8; BLOCK];
            if !fill(&mut self.from, &mut h)? || h == [0; BLOCK] {
                return if raw.is_empty() { Ok(None) } else { Err(io::ErrorKind::UnexpectedEof.into()) };
            }
            let sum = number(&h[148..156])?;
            let blank = |f: fn(u8) -> i64| h.iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { f(*b) }).sum::<i64>();
            // Some old writers summed signed bytes.
            if sum != blank(|b| b as i64) && sum != blank(|b| b as i8 as i64) {
                return Err(bad("bad checksum in a tar header"));
            }
            let stored = size(&h[124..136])?;
            let flag = h[156];
            if let b'L' | b'K' | b'x' | b'g' = flag {
                if stored > EXTRA_MAX {
                    return Err(bad("a tar header is too long"));
                }
                let mut data = vec![0; (stored + padding(stored)) as usize];
                if !data.is_empty() && !fill(&mut self.from, &mut data)? {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                let body = &data[..stored as usize];
                match flag {
                    b'L' => own.name = Some(text(body).to_vec()),
                    b'K' => own.link = Some(text(body).to_vec()),
                    b'x' => own.pax(body)?,
                    _ => self.global.pax(body)?,
                }
                let to = if flag == b'g' { &mut self.globals } else { &mut raw };
                to.extend(h);
                to.extend(data);
                continue;
            }
            raw.extend(h);
            return self.entry(&h, own, raw).map(Some);
        }
    }

    fn entry(&mut self, h: &[u8; BLOCK], own: Extra, mut raw: Vec<u8>) -> io::Result<Entry> {
        let g = &self.global;
        let gnu = h[257..265] == *b"ustar  \0";
        let name = own.name.or_else(|| g.name.clone()).unwrap_or_else(|| {
            let (name, prefix) = (text(&h[..100]), text(&h[345..500]));
            // GNU keeps other things there.
            if h[257..262] == *b"ustar" && !gnu && !prefix.is_empty() { [prefix, b"/", name].concat() } else { name.to_vec() }
        });
        let link = own.link.or_else(|| g.link.clone()).unwrap_or_else(|| text(&h[157..257]).to_vec());
        let mtime = own.mtime.or(g.mtime).map_or_else(|| number(&h[136..148]), Ok)?;
        let mut stored = own.size.or(g.size).map_or_else(|| size(&h[124..136]), Ok)?;
        let kind = match h[156] {
            // Before ustar a folder was a file with a slash at its end.
            0 | b'0' if name.ends_with(b"/") => Kind::Dir,
            0 | b'0' | b'7' | b'S' => Kind::File,
            b'1' => Kind::HardLink,
            b'2' => Kind::Symlink,
            b'5' => Kind::Dir,
            _ => Kind::Other,
        };
        // Links and devices have no data, whatever their size says; pax lets a hard link have some.
        if matches!(h[156], b'2'..=b'6') {
            stored = 0;
        }
        let mut full = stored;
        let map = if h[156] == b'S' {
            full = size(&h[483..495])?;
            Some(self.sparse(h, full, stored, &mut raw)?)
        } else {
            None
        };
        (self.left, self.pad, self.at, self.size, self.map) = (stored, padding(stored), 0, full, map);
        Ok(Entry { name, link, kind, size: full, mtime, raw, stored })
    }

    /// The old GNU map: 4 pieces in the header, 21 in each block after it.
    fn sparse(&mut self, h: &[u8; BLOCK], full: u64, stored: u64, raw: &mut Vec<u8>) -> io::Result<Vec<(u64, u64)>> {
        let mut map = Vec::new();
        let (mut end, mut sum) = (0u64, 0u64);
        let mut add = |b: &[u8]| -> io::Result<()> {
            for p in b.as_chunks::<24>().0.iter().take_while(|p| p[0] != 0) {
                let (at, n) = (size(&p[..12])?, size(&p[12..])?);
                let to = at.checked_add(n).filter(|to| at >= end && *to <= full).ok_or_else(|| bad("bad map of a sparse file"))?;
                end = to;
                sum += n;
                map.push((at, n));
            }
            Ok(())
        };
        add(&h[386..482])?;
        let mut more = h[482] != 0;
        while more {
            let mut b = [0u8; BLOCK];
            if !fill(&mut self.from, &mut b)? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            add(&b[..504])?;
            more = b[504] != 0;
            raw.extend(b);
        }
        if sum != stored {
            return Err(bad("bad map of a sparse file"));
        }
        Ok(map)
    }

    fn skip(&mut self, n: u64) -> io::Result<()> {
        if io::copy(&mut (&mut self.from).take(n), &mut io::sink())? < n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    /// Writes the entry `next_entry` gave as it is stored. Nothing of it may have been read.
    pub fn copy_to<W: Write>(&mut self, e: &Entry, to: &mut Writer<W>) -> io::Result<()> {
        to.to.write_all(&e.raw)?;
        let n = e.stored + self.pad;
        if io::copy(&mut (&mut self.from).take(n), &mut to.to)? < n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        (self.left, self.pad) = (0, 0);
        Ok(())
    }

    /// The pax records for the whole archive met since the last call.
    pub fn take_globals(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.globals)
    }

    /// Reads on to the end of the stream, for what packs it to check its sums.
    pub fn drain(mut self) -> io::Result<()> {
        io::copy(&mut self.from, &mut io::sink()).map(|_| ())
    }
}

/// The data of the current entry.
impl<R: Read> Read for Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut want = (buf.len() as u64).min(self.size - self.at);
        if want == 0 {
            return Ok(0);
        }
        if let Some(map) = &self.map {
            let i = map.partition_point(|(at, n)| at + n <= self.at);
            let next = map.get(i).map_or(self.size, |p| p.0);
            if self.at < next {
                want = want.min(next - self.at);
                buf[..want as usize].fill(0);
                self.at += want;
                return Ok(want as usize);
            }
            want = want.min(map[i].0 + map[i].1 - self.at);
        }
        let n = self.from.read(&mut buf[..want as usize])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.at += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}

/// What a new entry's header says besides its name.
pub struct Meta {
    pub is_dir: bool,
    pub size: u64,
    pub mtime: SystemTime,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

impl Meta {
    pub fn of(md: &std::fs::Metadata) -> Meta {
        let is_dir = md.is_dir();
        #[cfg(unix)]
        let (mode, uid, gid) = {
            use std::os::unix::fs::MetadataExt;
            (md.mode() & 0o7777, md.uid(), md.gid())
        };
        #[cfg(not(unix))]
        let (mode, uid, gid) = {
            let write = if md.permissions().readonly() { 0 } else { 0o200 };
            (if is_dir { 0o555 } else { 0o444 } | write, 0, 0)
        };
        Meta { is_dir, size: if is_dir { 0 } else { md.len() }, mtime: md.modified().unwrap_or(SystemTime::UNIX_EPOCH), mode, uid, gid }
    }
}

pub struct Writer<W> {
    to: W,
}

/// `v` in octal with a zero after it, or big-endian when it is too large for that.
fn put(b: &mut [u8], v: i64) {
    let n = b.len() - 1;
    if v >= 0 && (n * 3 >= 63 || v >> (n * 3) == 0) {
        b[..n].copy_from_slice(format!("{v:0n$o}").as_bytes());
    } else {
        for (i, c) in b.iter_mut().rev().enumerate() {
            *c = if i < 8 { (v >> (i * 8)) as u8 } else if v < 0 { 0xff } else { 0 };
        }
        b[0] |= 0x80;
    }
}

fn header(name: &[u8], flag: u8, m: &Meta) -> [u8; BLOCK] {
    let mut h = [0u8; BLOCK];
    let n = name.len().min(100);
    h[..n].copy_from_slice(&name[..n]);
    put(&mut h[100..108], m.mode as i64);
    put(&mut h[108..116], m.uid as i64);
    put(&mut h[116..124], m.gid as i64);
    put(&mut h[124..136], m.size as i64);
    let secs = match m.mtime.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs_f64().ceil() as i64),
    };
    put(&mut h[136..148], secs);
    h[156] = flag;
    h[257..265].copy_from_slice(b"ustar  \0");
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|b| *b as u32).sum();
    h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    h
}

impl<W: Write> Writer<W> {
    pub fn new(to: W) -> Self {
        Writer { to }
    }

    /// Adds a file or folder; `data` has to give `m.size` bytes.
    pub fn add(&mut self, name: &str, m: &Meta, data: &mut dyn Read) -> io::Result<()> {
        let name = if m.is_dir { format!("{}/", name.trim_end_matches('/')) } else { name.into() };
        if name.len() > 100 {
            let long = [name.as_bytes(), b"\0"].concat();
            let n = long.len() as u64;
            self.to.write_all(&header(b"././@LongLink", b'L', &Meta { is_dir: false, size: n, mtime: SystemTime::UNIX_EPOCH, mode: 0o644, uid: 0, gid: 0 }))?;
            self.to.write_all(&long)?;
            self.pad(n)?;
        }
        self.to.write_all(&header(name.as_bytes(), if m.is_dir { b'5' } else { b'0' }, m))?;
        let n = io::copy(&mut data.take(m.size), &mut self.to)?;
        if n < m.size {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("{name} became shorter while it was read")));
        }
        self.pad(n)
    }

    fn pad(&mut self, n: u64) -> io::Result<()> {
        self.to.write_all(&[0; BLOCK][..padding(n) as usize])
    }

    /// Header blocks from `Reader::take_globals`.
    pub fn raw(&mut self, blocks: &[u8]) -> io::Result<()> {
        self.to.write_all(blocks)
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.to.write_all(&[0; BLOCK * 2])?;
        Ok(self.to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn meta(is_dir: bool, size: u64) -> Meta {
        Meta { is_dir, size, mtime: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000), mode: 0o644, uid: 0, gid: 0 }
    }

    fn entries(b: &[u8]) -> io::Result<Vec<(String, Kind, Vec<u8>)>> {
        let (mut r, mut v) = (Reader::new(b), Vec::new());
        while let Some(e) = r.next_entry()? {
            let mut d = Vec::new();
            r.read_to_end(&mut d)?;
            assert_eq!(d.len() as u64, e.size);
            v.push((String::from_utf8_lossy(&e.name).into_owned(), e.kind, d));
        }
        Ok(v)
    }

    /// A header with its checksum, `edit` applied.
    fn made(name: &str, flag: u8, size: u64, edit: impl Fn(&mut [u8; BLOCK])) -> Vec<u8> {
        let mut h = header(name.as_bytes(), flag, &meta(false, size));
        edit(&mut h);
        h[148..156].fill(b' ');
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        h.to_vec()
    }

    fn padded(b: &[u8]) -> Vec<u8> {
        [b, &vec![0; padding(b.len() as u64) as usize]].concat()
    }

    fn pax(records: &[(&str, &str)]) -> Vec<u8> {
        let body: String = records.iter().map(|(k, v)| {
            let n = k.len() + v.len() + 3;
            let len = (n + 1..).find(|len| len.to_string().len() + n == *len).unwrap();
            format!("{len} {k}={v}\n")
        }).collect();
        [made("pax", b'x', body.len() as u64, |_| ()), padded(body.as_bytes())].concat()
    }

    #[test]
    fn round_trip_and_copy() {
        let long = "long/".repeat(60) + "náme";
        let files = [("a", 0), ("dir/b", 1), (long.as_str(), 512), ("c", 1300)];
        let mut w = Writer::new(Vec::new());
        w.add("dir", &meta(true, 0), &mut io::empty()).unwrap();
        for (name, n) in files {
            w.add(name, &meta(false, n), &mut io::repeat(5)).unwrap();
        }
        let tar = w.finish().unwrap();
        assert_eq!(tar.len() % BLOCK, 0);
        let mut want = vec![("dir/".to_string(), Kind::Dir, vec![])];
        want.extend(files.map(|(name, n)| (name.to_string(), Kind::File, vec![5; n as usize])));
        assert_eq!(entries(&tar).unwrap(), want);

        let (mut r, mut w) = (Reader::new(&tar[..]), Writer::new(Vec::new()));
        while let Some(e) = r.next_entry().unwrap() {
            assert_eq!(e.mtime, 1_700_000_000);
            if e.name != b"a" {
                r.copy_to(&e, &mut w).unwrap();
            }
        }
        want.remove(1);
        assert_eq!(entries(&w.finish().unwrap()).unwrap(), want);

        assert_eq!(Writer::new(Vec::new()).add("short", &meta(false, 9), &mut &b"1234"[..]).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        for cut in [1, 600, BLOCK * 4 + 3] {
            assert!(entries(&tar[..cut]).is_err(), "{cut}");
        }
        let mut damaged = tar.clone();
        damaged[3] ^= 1;
        assert!(entries(&damaged).is_err());
    }

    #[test]
    fn numbers() {
        for v in [0, 1, 0o7777777, 1 << 33, 1 << 40, i64::MAX, -1, -1_000_000, i64::MIN] {
            let mut b = [0; 12];
            put(&mut b, v);
            assert_eq!(number(&b).unwrap(), v);
        }
        assert_eq!(number(b"  17 \0\0\0").unwrap(), 15);
        assert_eq!(number(&[0; 8]).unwrap(), 0);
        assert!(number(b"129\0").is_err());
        assert!(number(&[0xbf; 12]).is_err());
    }

    #[test]
    fn pax_and_ustar_names() {
        let mut t = [made("glob", b'g', 0, |_| ()), pax(&[("path", "pax/ő"), ("size", "3"), ("mtime", "12.75")]), made("x", b'0', 0, |_| ()), padded(b"abc")].concat();
        t.extend(made("name", b'0', 0, |h| {
            h[257..265].copy_from_slice(b"ustar\x0000");
            h[345..351].copy_from_slice(b"prefix");
        }));
        t.extend(pax(&[("linkpath", "to")]));
        t.extend(made("ln", b'2', 77, |_| ()));
        t.extend(made("old/", 0, 0, |h| h[257..265].fill(0)));
        let mut r = Reader::new(&t[..]);
        let e = r.next_entry().unwrap().unwrap();
        assert_eq!((e.name.as_slice(), e.size, e.mtime), ("pax/ő".as_bytes(), 3, 12));
        assert_eq!(r.take_globals().len(), BLOCK);
        assert_eq!(r.next_entry().unwrap().unwrap().name, b"prefix/name");
        let e = r.next_entry().unwrap().unwrap();
        assert_eq!((e.kind, e.link.as_slice(), e.size), (Kind::Symlink, &b"to"[..], 0));
        assert_eq!(r.next_entry().unwrap().unwrap().kind, Kind::Dir);
        assert!(r.next_entry().unwrap().is_none());
        for damaged in ["9999 a=b\n", "x", "5 a\n", "0 =\n"] {
            let t = [made("p", b'x', damaged.len() as u64, |_| ()), padded(damaged.as_bytes()), made("x", b'0', 0, |_| ())].concat();
            assert!(entries(&t).is_err(), "{damaged}");
        }
    }

    #[test]
    fn sparse_files() {
        let part = |b: &mut [u8], at: i64, n: i64| {
            put(&mut b[..12], at);
            put(&mut b[12..24], n);
        };
        let whole = |full: i64, second: i64| {
            let mut more = [0u8; BLOCK];
            part(&mut more, 5000, 4);
            part(&mut more[24..], full, 0);
            let head = made("s", b'S', 7, |h| {
                part(&mut h[386..], second, 2);
                part(&mut h[410..], second + 2, 1);
                put(&mut h[483..495], full);
                h[482] = 1;
            });
            [&head[..], &more, &padded(b"ab-wxyz"), &made("next", b'0', 0, |_| ())].concat()
        };
        let v = entries(&whole(6000, 1000)).unwrap();
        let mut want = vec![0; 6000];
        want[1000..1003].copy_from_slice(b"ab-");
        want[5000..5004].copy_from_slice(b"wxyz");
        assert_eq!(v[0].2, want);
        assert_eq!(v[1].0, "next");
        assert!(entries(&whole(6000, 4999)).is_err());
        assert!(entries(&whole(5003, 1000)).is_err());
        let t = whole(6000, 1000);
        let (mut r, mut w) = (Reader::new(&t[..]), Writer::new(Vec::new()));
        while let Some(e) = r.next_entry().unwrap() {
            r.copy_to(&e, &mut w).unwrap();
        }
        assert_eq!(w.finish().unwrap()[..t.len()], t);
    }

    #[test]
    fn damage_does_not_panic() {
        let mut seed = 5u32;
        let mut rnd = |n: usize| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize % n
        };
        for _ in 0..20_000 {
            // Behind the checksum, where it matters.
            let (at, v, flag, size) = (rnd(BLOCK), rnd(256) as u8, *b"0125LKxgS7".get(rnd(10)).unwrap(), rnd(700));
            let t = [made("n", flag, size as u64, |h| h[at] = v), (0..BLOCK * 3).map(|_| rnd(256) as u8).collect()].concat();
            let _ = Reader::new(&t[..]).next_entry().and_then(|_| entries(&t));
        }
    }
}
