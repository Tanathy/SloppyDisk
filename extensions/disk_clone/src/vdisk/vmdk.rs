//! VMDK: a text, the descriptor, names the parts the disk is made of. A part is flat (plain data) or sparse:
//! a directory of tables, each entry the place of 64 KiB, everything kept twice. A disk of a single sparse
//! part has its descriptor inside. Little-endian, counted in sectors of 512 bytes.

use super::raw::{le16, le32, le64, set, Raw};
use super::sparse::{push, Map, Sparse, Table};
use super::Why;
use crate::block::{check, Disk};
use std::io;
use std::ops::Range;
use std::path::Path;

const GRAIN: u64 = 128;
/// Entries of a table.
const ENTRIES: u64 = 512;
const DESCRIPTOR: Range<u64> = 1..21;
const MAGIC: &[u8] = b"# Disk DescriptorFile";
/// Longer than any descriptor.
const MAX_TEXT: u64 = 1 << 20;

pub(super) fn is_descriptor(head: &[u8]) -> bool {
    head.get(..MAGIC.len()).is_some_and(|h| h.eq_ignore_ascii_case(MAGIC))
}

/// A disk that is one sparse file.
pub(super) fn open_sparse(f: Raw) -> io::Result<Box<dyn Disk>> {
    Ok(Box::new(sparse(f)?))
}

fn sparse(mut f: Raw) -> io::Result<Sparse<Grains>> {
    let h = f.read_vec(0, 512)?;
    let (version, flags) = (le32(&h, 4), le32(&h, 8));
    let (capacity, grain, desc, desc_len, per) = (le64(&h, 12), le64(&h, 20), le64(&h, 28), le64(&h, 36), le32(&h, 44) as u64);
    let (copy, dir) = (le64(&h, 48), le64(&h, 56));
    // Compressed grains, and the directory at the end of a stream.
    if !(1..=3).contains(&version) || flags & 3 << 16 != 0 || le16(&h, 77) != 0 || dir == u64::MAX {
        return Err(Why::Variant.into());
    }
    if capacity == 0 || capacity > 1 << 40 || !grain.is_power_of_two() || !(8..=1 << 16).contains(&grain) || per == 0 || per > 1 << 16 {
        return Err(Why::Damaged.into());
    }
    let mut cid = None;
    if desc != 0 && desc_len != 0 {
        let at = desc.checked_mul(512).ok_or(Why::Damaged)?;
        let text = f.read_vec(at, desc_len.saturating_mul(512).min(MAX_TEXT) as usize)?;
        let d = Descriptor::parse(&text)?;
        if d.extents.len() > 1 {
            return Err(Why::Variant.into());
        }
        cid = d.cid.map(|c| at + c);
    }
    let grains = capacity.div_ceil(grain);
    let tables = grains.div_ceil(per);
    let read_dir = |f: &mut Raw, at: u64| -> io::Result<Vec<u32>> {
        let b = f.read_vec(at.checked_mul(512).ok_or(Why::Damaged)?, tables as usize * 4)?;
        Ok(b.as_chunks::<4>().0.iter().map(|e| u32::from_le_bytes(*e)).collect())
    };
    let dir = read_dir(&mut f, dir)?;
    let copy = if flags & 2 != 0 && copy != 0 { Some(read_dir(&mut f, copy)?) } else { None };
    // Without its table a part of the disk has no place for new data.
    if f.write && dir.iter().chain(copy.iter().flatten()).any(|&t| t == 0) {
        return Err(Why::Variant.into());
    }
    let zeroed = flags & 4 != 0;
    let mut at = Vec::with_capacity(grains as usize);
    for &t in &dir {
        let n = per.min(grains - at.len() as u64) as usize;
        if t == 0 {
            at.resize(at.len() + n, 0);
            continue;
        }
        let b = f.read_vec(t as u64 * 512, n * 4)?;
        // 1: written as zeros, where the header allows it.
        at.extend(b.as_chunks::<4>().0.iter().map(|e| u32::from_le_bytes(*e)).map(|v| if v == 1 && zeroed { 0 } else { v }));
    }
    if at.contains(&1) {
        return Err(Why::Damaged.into());
    }
    let end = f.len().next_multiple_of(512);
    let map = Map { size: capacity * 512, sector: 512, physical: 512, block: grain * 512, at, unit: 512, lead: 0, end };
    Sparse::new(f, map, Grains { dir, copy, per, cid })
}

pub(super) fn create_sparse(mut f: Raw, path: &Path, size: u64) -> io::Result<Box<dyn Disk>> {
    let sectors = size / 512;
    let tables = sectors.div_ceil(GRAIN).div_ceil(ENTRIES);
    let table = ENTRIES * 4 / 512;
    let dir_len = (tables * 4).div_ceil(512);
    let copy = DESCRIPTOR.end;
    let dir = copy + dir_len + tables * table;
    let data = (dir + dir_len + tables * table).next_multiple_of(GRAIN);
    let mut h = vec![0; 512];
    set(&mut h, 0, b"KDMV");
    set(&mut h, 4, &1u32.to_le_bytes());
    // The line end check below is there, and so is the second directory.
    set(&mut h, 8, &3u32.to_le_bytes());
    for (o, v) in [(12, sectors), (20, GRAIN), (28, DESCRIPTOR.start), (36, DESCRIPTOR.end - DESCRIPTOR.start), (48, copy), (56, dir), (64, data)] {
        set(&mut h, o, &v.to_le_bytes());
    }
    set(&mut h, 44, &(ENTRIES as u32).to_le_bytes());
    // Told apart: a copy that went through a text conversion.
    set(&mut h, 73, b"\n \r\n");
    let text = describe("monolithicSparse", sectors, &format!("SPARSE \"{}\"", file_name(path)?));
    if text.len() as u64 > (DESCRIPTOR.end - DESCRIPTOR.start) * 512 {
        return Err(Why::Size.into());
    }
    f.set_len(data * 512)?;
    f.put(0, &h)?;
    f.put(DESCRIPTOR.start * 512, text.as_bytes())?;
    let list = |at: u64| (0..tables).map(|i| (at + dir_len + i * table) as u32).collect::<Vec<_>>();
    let (dirs, copies) = (list(dir), list(copy));
    for (at, l) in [(dir, &dirs), (copy, &copies)] {
        f.put(at * 512, &l.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>())?;
    }
    f.sync()?;
    let cid = Descriptor::parse(text.as_bytes())?.cid.map(|c| DESCRIPTOR.start * 512 + c);
    let map = Map { size, sector: 512, physical: 512, block: GRAIN * 512, at: vec![0; sectors.div_ceil(GRAIN) as usize], unit: 512, lead: 0, end: data * 512 };
    Ok(Box::new(Sparse::new(f, map, Grains { dir: dirs, copy: Some(copies), per: ENTRIES, cid })?))
}

/// A descriptor and one flat part, which `path` must not have yet either.
pub(super) fn create_flat(path: &Path, size: u64) -> io::Result<Box<dyn Disk>> {
    let name = file_name(path)?;
    let part = format!("{}-flat.vmdk", name.strip_suffix(".vmdk").unwrap_or(name));
    let part_path = path.with_file_name(&part);
    let text = describe("monolithicFlat", size / 512, &format!("FLAT \"{part}\" 0"));
    let write = |path: &Path, len: u64, content: &[u8]| -> io::Result<Raw> {
        let mut f = Raw::create(path)?;
        let done = f.set_len(len).and_then(|_| f.put(0, content)).and_then(|_| f.sync());
        if let Err(e) = done {
            // Closed first: an open file cannot be removed everywhere.
            drop(f);
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
        Ok(f)
    };
    let desc = write(path, 0, text.as_bytes())?;
    let f = match write(&part_path, size, &[]) {
        Ok(f) => f,
        Err(e) => {
            drop(desc);
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
    };
    let cid = Descriptor::parse(text.as_bytes())?.cid;
    Ok(Box::new(Parts { parts: vec![Part { start: 0, size, kind: Kind::Flat(f, 0) }], size, desc, cid }))
}

/// A disk of parts named by a descriptor file.
pub(super) fn open_descriptor(mut f: Raw, path: &Path) -> io::Result<Box<dyn Disk>> {
    if f.len() > MAX_TEXT {
        return Err(Why::Damaged.into());
    }
    let text = f.read_up_to(0, MAX_TEXT)?;
    let d = Descriptor::parse(&text)?;
    let (mut parts, mut size) = (Vec::new(), 0u64);
    for e in d.extents {
        let len = e.sectors.checked_mul(512).filter(|&l| l > 0 && l <= 1 << 50).ok_or(Why::Damaged)?;
        let part = |f: &Raw| {
            // Only beside the descriptor: the text could name any file or device.
            if e.file.is_empty() || e.file.contains(['/', '\\', ':']) || e.file == ".." {
                return Err(io::Error::from(Why::Outside));
            }
            Raw::open(&path.with_file_name(&e.file), f.write)
        };
        if e.access != "RW" && (f.write || e.access != "RDONLY") {
            return Err(Why::Variant.into());
        }
        let kind = match e.kind.as_str() {
            "FLAT" | "VMFS" => {
                let (p, at) = (part(&f)?, e.offset.checked_mul(512).ok_or(Why::Damaged)?);
                if at.checked_add(len).is_none_or(|end| end > p.len()) {
                    return Err(Why::Damaged.into());
                }
                Kind::Flat(p, at)
            }
            "SPARSE" => {
                let mut p = part(&f)?;
                if !p.read_up_to(0, 4)?.starts_with(b"KDMV") {
                    return Err(Why::Damaged.into());
                }
                let s = sparse(p)?;
                if s.size() < len {
                    return Err(Why::Damaged.into());
                }
                Kind::Sparse(Box::new(s))
            }
            "ZERO" if !f.write => Kind::Zero,
            _ => return Err(Why::Variant.into()),
        };
        parts.push(Part { start: size, size: len, kind });
        size += len;
    }
    if parts.is_empty() {
        return Err(Why::Damaged.into());
    }
    Ok(Box::new(Parts { parts, size, desc: f, cid: d.cid }))
}

struct Grains {
    dir: Vec<u32>,
    copy: Option<Vec<u32>>,
    per: u64,
    cid: Option<u64>,
}

impl Table for Grains {
    fn places(&self, i: usize) -> [Option<u64>; 2] {
        let (t, e) = (i / self.per as usize, i as u64 % self.per);
        [Some(self.dir[t] as u64 * 512 + e * 4), self.copy.as_ref().map(|c| c[t] as u64 * 512 + e * 4)]
    }
    fn entry(&self, v: u32, out: &mut Vec<u8>) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn touch(&mut self, f: &mut Raw) -> io::Result<()> {
        new_cid(f, self.cid)
    }
}

enum Kind {
    /// From this offset of the file.
    Flat(Raw, u64),
    Sparse(Box<Sparse<Grains>>),
    Zero,
}

struct Part {
    start: u64,
    size: u64,
    kind: Kind,
}

struct Parts {
    parts: Vec<Part>,
    size: u64,
    desc: Raw,
    /// Taken at the first write.
    cid: Option<u64>,
}

impl Parts {
    /// Calls `each` with every part `at..at + len` is in, the offset in the part, and which bytes of it.
    fn split(&mut self, at: u64, len: usize, mut each: impl FnMut(&mut Kind, u64, Range<usize>) -> io::Result<()>) -> io::Result<()> {
        let mut done = 0;
        let first = self.parts.partition_point(|p| p.start + p.size <= at);
        for p in &mut self.parts[first..] {
            if done == len {
                break;
            }
            let off = at + done as u64 - p.start;
            let n = (p.size - off).min((len - done) as u64) as usize;
            each(&mut p.kind, off, done..done + n)?;
            done += n;
        }
        Ok(())
    }
}

impl Disk for Parts {
    fn size(&self) -> u64 {
        self.size
    }
    fn sector(&self) -> u32 {
        512
    }
    fn read(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        self.split(at, buf.len(), |k, off, r| match k {
            Kind::Flat(f, base) => f.read(*base + off, &mut buf[r]),
            Kind::Sparse(s) => s.get(off, &mut buf[r]),
            Kind::Zero => {
                buf[r].fill(0);
                Ok(())
            }
        })
    }
    fn write(&mut self, at: u64, buf: &[u8]) -> io::Result<()> {
        check(self, at, buf.len())?;
        if !self.desc.write {
            return Err(Why::ReadOnly.into());
        }
        if self.cid.is_some() {
            new_cid(&mut self.desc, self.cid)?;
            self.cid = None;
        }
        self.split(at, buf.len(), |k, off, r| match k {
            Kind::Flat(f, base) => f.put(*base + off, &buf[r]),
            Kind::Sparse(s) => s.put(off, &buf[r]),
            Kind::Zero => Err(Why::ReadOnly.into()),
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        if !self.desc.write {
            return Ok(());
        }
        for p in &mut self.parts {
            match &mut p.kind {
                Kind::Flat(f, _) => f.sync()?,
                Kind::Sparse(s) => s.save()?,
                Kind::Zero => {}
            }
        }
        self.desc.sync()
    }
    fn stored(&self) -> Option<Vec<Range<u64>>> {
        if self.parts.iter().all(|p| matches!(p.kind, Kind::Flat(..))) {
            return None;
        }
        let mut out = Vec::new();
        for p in &self.parts {
            match &p.kind {
                Kind::Flat(..) => push(&mut out, p.start..p.start + p.size),
                Kind::Sparse(s) => {
                    let mut own = Vec::new();
                    s.held(p.start, &mut own);
                    // Its file can hold more than the descriptor takes of it.
                    let end = p.start + p.size;
                    own.into_iter().filter(|r| r.start < end).for_each(|r| push(&mut out, r.start..r.end.min(end)));
                }
                Kind::Zero => {}
            }
        }
        Some(out)
    }
}

struct Extent {
    access: String,
    sectors: u64,
    kind: String,
    file: String,
    offset: u64,
}

struct Descriptor {
    extents: Vec<Extent>,
    /// Where the 8 digits are that change with the content.
    cid: Option<u64>,
}

impl Descriptor {
    /// Refuses one that is a snapshot of another disk.
    fn parse(text: &[u8]) -> io::Result<Descriptor> {
        let text = &text[..text.iter().position(|&b| b == 0).unwrap_or(text.len())];
        let mut d = Descriptor { extents: Vec::new(), cid: None };
        let mut at = 0;
        for raw in text.split(|&b| b == b'\n') {
            let start = at;
            at += raw.len() as u64 + 1;
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            if raw.len() == 12 && raw.starts_with(b"CID=") {
                d.cid = Some(start + 4);
            }
            let line = String::from_utf8_lossy(raw);
            let line = line.trim();
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case("parentCID") && !v.trim().eq_ignore_ascii_case("ffffffff") {
                    return Err(Why::Parent.into());
                }
            }
            if ["RW ", "RDONLY ", "NOACCESS "].iter().any(|a| line.starts_with(a)) {
                d.extents.push(extent(line).ok_or(Why::Damaged)?);
            }
        }
        Ok(d)
    }
}

/// `RW 4192256 SPARSE "disk-s001.vmdk"`, `RW 1048576 FLAT "disk-f001.vmdk" 0`, `RW 63 ZERO`.
fn extent(line: &str) -> Option<Extent> {
    let mut quoted = line.splitn(3, '"');
    let mut words = quoted.next()?.split_whitespace();
    let (access, sectors, kind) = (words.next()?.to_string(), words.next()?.parse().ok()?, words.next()?.to_string());
    let file = quoted.next().unwrap_or_default().to_string();
    let offset = match quoted.next().unwrap_or_default().split_whitespace().next() {
        Some(o) => o.parse().ok()?,
        None => 0,
    };
    Some(Extent { access, sectors, kind, file, offset })
}

fn describe(kind: &str, sectors: u64, extent: &str) -> String {
    // The adapter decides how the disk is counted out: up to 8 GB as IDE.
    let (adapter, heads) = if sectors <= 1024 * 255 * 63 { ("ide", 16) } else { ("lsilogic", 255) };
    format!(
        "# Disk DescriptorFile\nversion=1\nencoding=\"UTF-8\"\nCID={:08x}\nparentCID=ffffffff\ncreateType=\"{kind}\"\n\n\
         # Extent description\nRW {sectors} {extent}\n\n\
         # The Disk Data Base\n#DDB\n\nddb.virtualHWVersion = \"4\"\nddb.geometry.cylinders = \"{}\"\nddb.geometry.heads = \"{heads}\"\nddb.geometry.sectors = \"63\"\nddb.adapterType = \"{adapter}\"\n",
        cid(),
        sectors / (63 * heads)
    )
}

/// Any but the two that mean none.
fn cid() -> u32 {
    (super::random() as u32).clamp(1, u32::MAX - 1)
}

/// The content is about to change: what was made on top of it can tell.
fn new_cid(f: &mut Raw, at: Option<u64>) -> io::Result<()> {
    at.map_or(Ok(()), |at| f.put(at, format!("{:08x}", cid()).as_bytes()))
}

/// Fit to stand between quotes in the descriptor.
fn file_name(path: &Path) -> io::Result<&str> {
    path.file_name().and_then(|n| n.to_str()).filter(|n| !n.contains(['"', '\n', '\r'])).ok_or_else(|| io::ErrorKind::InvalidFilename.into())
}
