//! NTFS: the MFT read record by record. A record's name attribute gives its
//! folder (a parent record number), its data attribute the clusters it had; a
//! deleted file keeps both until the record is reused. Folders are hung into the
//! tree as their records arrive, so the result shows while the MFT is read.

use crate::disk::ReadAt;
use crate::store::{Data, Entry, Run, State, Store, NONE};
use std::collections::HashMap;
use std::io;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Records below this are the file system's own ($MFT, $Bitmap...), except the root.
const FIRST_USER: u64 = 16;
const ROOT: u64 = 5;
const LOGFILE: u64 = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    /// Volume start and size on the disk.
    pub base: u64,
    pub size: u64,
    pub bps: u64,
    pub cluster: u64,
    pub rec: u64,
    /// The MFT's first record, and its mirror, on the disk.
    pub mft: u64,
    pub mirror: u64,
}

/// The volume described by an NTFS boot sector at `base`.
pub fn geo(base: u64, b: &[u8]) -> Option<Geo> {
    let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
    let le64 = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let bps = le16(0x0B);
    let spc = b[0x0D];
    let spc = if spc > 0x80 { 1u64 << (256 - spc as u32).min(20) } else { spc as u64 };
    if !matches!(bps, 512 | 1024 | 2048 | 4096) || spc == 0 || !spc.is_power_of_two() {
        return None;
    }
    let cluster = bps * spc;
    let c = b[0x40] as i8;
    let rec = if c > 0 { c as u64 * cluster } else { 1u64 << (-(c as i32)).clamp(9, 16) };
    let size = (le64(0x28) + 1) * bps;
    let (mft, mirror) = (le64(0x30).checked_mul(cluster)?, le64(0x38).checked_mul(cluster)?);
    (rec >= 512 && mft < size && mirror < size).then_some(Geo { base, size, bps, cluster, rec, mft: base + mft, mirror: base + mirror })
}

/// Undoes the update sequence: the last two bytes of each sector were swapped
/// for a check value when the record was written. False: a torn record.
pub fn fixup(b: &mut [u8], bps: usize) -> bool {
    if b.len() < 48 || &b[..4] != b"FILE" {
        return false;
    }
    let off = u16::from_le_bytes([b[4], b[5]]) as usize;
    let cnt = u16::from_le_bytes([b[6], b[7]]) as usize;
    if cnt == 0 || off + cnt * 2 > b.len() || (cnt - 1) * bps > b.len() {
        return false;
    }
    let check = [b[off], b[off + 1]];
    for i in 1..cnt {
        let end = i * bps - 2;
        if b[end..end + 2] != check {
            return false;
        }
        b[end] = b[off + i * 2];
        b[end + 1] = b[off + i * 2 + 1];
    }
    true
}

/// An alternate data stream: name, size, resident bytes or runs.
pub type Stream = (String, u64, Option<Box<[u8]>>, Vec<Run>);

#[derive(Debug, Default)]
pub struct Rec {
    pub no: u64,
    pub seq: u16,
    pub in_use: bool,
    pub dir: bool,
    /// Base record of an extension record (0: this is a base record).
    pub base: u64,
    /// (name, parent record, parent sequence).
    pub name: Option<(String, u64, u16)>,
    pub modified: Option<SystemTime>,
    pub size: u64,
    pub resident: Option<Box<[u8]>>,
    pub runs: Vec<Run>,
    /// Compressed: clusters per compression unit (0: not compressed).
    pub unit: u64,
    /// Alternate data streams (named $DATA): name, size, resident bytes or runs.
    pub streams: Vec<Stream>,
    /// More of it is in extension records (an attribute list).
    pub listed: bool,
    /// An earlier file's $DATA left after the record's end (MFT slack): its name if that survived too, size, runs.
    pub slack: Vec<(Option<String>, u64, Vec<Run>)>,
}

fn filetime(t: u64) -> Option<SystemTime> {
    let s = (t / 10_000_000).checked_sub(11_644_473_600)?;
    Some(UNIX_EPOCH + Duration::from_secs(s))
}

/// A data run list: clusters at offsets relative to the previous run.
fn runs(b: &[u8], mut vcn: u64, g: &Geo) -> Option<Vec<Run>> {
    let clusters = g.size / g.cluster;
    let mut v = Vec::new();
    let (mut i, mut lcn) = (0usize, 0i64);
    while let Some(&h) = b.get(i) {
        if h == 0 {
            break;
        }
        let (ls, os) = ((h & 0xF) as usize, (h >> 4) as usize);
        if ls == 0 || ls > 8 || os > 8 {
            return None;
        }
        let num = |o: usize, n: usize, signed: bool| -> Option<i64> {
            let s = b.get(o..o + n)?;
            let mut x = 0i64;
            for (k, &byte) in s.iter().enumerate() {
                x |= (byte as i64) << (8 * k);
            }
            if signed && n < 8 && s[n - 1] & 0x80 != 0 {
                x -= 1i64 << (8 * n);
            }
            Some(x)
        };
        let len = num(i + 1, ls, false)? as u64;
        let at = if os == 0 {
            None
        } else {
            lcn += num(i + 1 + ls, os, true)?;
            if lcn < 0 || lcn as u64 + len > clusters {
                return None;
            }
            Some(g.base + lcn as u64 * g.cluster)
        };
        v.push(Run { pos: vcn * g.cluster, at, len: len * g.cluster });
        vcn += len;
        i += 1 + ls + os;
    }
    Some(v)
}

/// Reads one record (fixups already undone).
pub fn parse(b: &[u8], g: &Geo) -> Option<Rec> {
    let le16 = |o: usize| b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]));
    let le32 = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    let le64 = |o: usize| b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap()));
    let flags = le16(0x16)?;
    let mut r = Rec { no: le32(0x2C)? as u64, seq: le16(0x10)?, in_use: flags & 1 != 0, dir: flags & 2 != 0, base: le64(0x20)? & 0xFFFF_FFFF_FFFF, ..Rec::default() };
    let mut name_ns = u8::MAX;
    let mut at = le16(0x14)? as usize;
    let mut size_fn = 0;
    while at + 16 <= b.len() {
        let ty = le32(at)?;
        let len = le32(at + 4)? as usize;
        if ty == 0xFFFF_FFFF || len < 16 || at + len > b.len() {
            break;
        }
        let a = &b[at..at + len];
        let nonres = a[8] != 0;
        let named = a[9] != 0;
        let content = || -> Option<&[u8]> {
            let (n, o) = (u32::from_le_bytes(a[0x10..0x14].try_into().ok()?) as usize, u16::from_le_bytes([a[0x14], a[0x15]]) as usize);
            a.get(o..o + n)
        };
        match ty {
            0x10 if !nonres => r.modified = content().and_then(|c| c.get(8..16)).and_then(|t| filetime(u64::from_le_bytes(t.try_into().unwrap()))),
            0x20 => r.listed = true,
            0x30 if !nonres => {
                if let Some(c) = content().filter(|c| c.len() >= 0x42) {
                    let n = c[0x40] as usize;
                    let ns = c[0x41];
                    // Win32 names over DOS 8.3 ones.
                    let rank = |ns: u8| match ns {
                        1 | 3 => 0,
                        0 => 1,
                        _ => 2,
                    };
                    if let Some(u) = c.get(0x42..0x42 + n * 2).filter(|_| name_ns == u8::MAX || rank(ns) < rank(name_ns)) {
                        let w: Vec<u16> = u.chunks(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect();
                        let p = u64::from_le_bytes(c[0..8].try_into().unwrap());
                        r.name = Some((String::from_utf16_lossy(&w), p & 0xFFFF_FFFF_FFFF, (p >> 48) as u16));
                        size_fn = u64::from_le_bytes(c[0x30..0x38].try_into().unwrap());
                        name_ns = ns;
                    }
                }
            }
            0x80 if !named => {
                if nonres {
                    let vcn = u64::from_le_bytes(a.get(0x10..0x18)?.try_into().unwrap());
                    if vcn == 0 {
                        r.size = u64::from_le_bytes(a.get(0x30..0x38)?.try_into().unwrap());
                    }
                    if u16::from_le_bytes([a[0x0C], a[0x0D]]) & 0x00FF != 0 {
                        r.unit = 1 << a.get(0x22).copied().unwrap_or(4).min(16);
                    }
                    let ro = u16::from_le_bytes([a[0x20], a[0x21]]) as usize;
                    r.runs = runs(a.get(ro..)?, vcn, g)?;
                } else if let Some(c) = content() {
                    r.size = c.len() as u64;
                    r.resident = Some(c.into());
                }
            }
            0x80 => {
                let (n, o) = (a[9] as usize, u16::from_le_bytes([a[0x0A], a[0x0B]]) as usize);
                let w: Vec<u16> = a.get(o..o + n * 2)?.chunks(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect();
                let name = String::from_utf16_lossy(&w);
                if nonres {
                    let vcn = u64::from_le_bytes(a.get(0x10..0x18)?.try_into().unwrap());
                    let ro = u16::from_le_bytes([a[0x20], a[0x21]]) as usize;
                    if let (0, Some(v)) = (vcn, runs(a.get(ro..)?, vcn, g)) {
                        r.streams.push((name, u64::from_le_bytes(a.get(0x30..0x38)?.try_into().unwrap()), None, v));
                    }
                } else if let Some(c) = content() {
                    r.streams.push((name, c.len() as u64, Some(c.into()), Vec::new()));
                }
            }
            _ => {}
        }
        at += len;
    }
    if r.size == 0 && r.resident.is_none() && r.runs.is_empty() {
        r.size = size_fn;
    }
    r.slack = slack(b, at + 8, g, &r.runs);
    Some(r)
}

/// Attributes of an earlier, longer use of the record past its end marker: a
/// reused record still holds the tail of the file before. Only an unnamed,
/// non-resident $DATA from its first cluster is kept (it says where the file
/// was); a $FILE_NAME before it names it.
fn slack(b: &[u8], from: usize, g: &Geo, live: &[Run]) -> Vec<(Option<String>, u64, Vec<Run>)> {
    let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    let le64 = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let (mut out, mut name) = (Vec::new(), None);
    let mut at = from.next_multiple_of(8);
    while at + 0x48 <= b.len() {
        let (ty, len) = (le32(at), le32(at + 4));
        if !matches!(ty, 0x30 | 0x80) || len < 0x48 || len % 8 != 0 || at + len > b.len() || b[at + 8] > 1 {
            at += 8;
            continue;
        }
        let a = &b[at..at + len];
        match (ty, a[8], a[9]) {
            (0x30, 0, 0) => {
                let (n, o) = (u32::from_le_bytes(a[0x10..0x14].try_into().unwrap()) as usize, u16::from_le_bytes([a[0x14], a[0x15]]) as usize);
                if let Some(c) = a.get(o..o + n).filter(|c| c.len() >= 0x42) {
                    let w: Vec<u16> = c.get(0x42..0x42 + c[0x40] as usize * 2).unwrap_or(&[]).chunks(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect();
                    let s = String::from_utf16(&w).ok().filter(|s| !s.is_empty() && !s.chars().any(|ch| ch < ' ' || "\\/:*?\"<>|".contains(ch)));
                    if c[0x41] != 2 && s.is_some() {
                        name = s;
                    }
                }
            }
            (0x80, 1, 0) => {
                let (vcn, ro, size) = (le64(at + 0x10), le16(at + 0x20), le64(at + 0x30));
                let alloc = le64(at + 0x28);
                if let Some(v) = (vcn == 0 && ro >= 0x40 && ro < len && size > 0 && size <= alloc).then(|| runs(&a[ro..], 0, g)).flatten() {
                    let total: u64 = v.iter().map(|r| r.len).sum();
                    let first = v.iter().find_map(|r| r.at);
                    if total >= size && first.is_some() && !live.iter().any(|r| r.at == first) {
                        out.push((name.take(), size, v));
                    }
                }
            }
            _ => {
                at += 8;
                continue;
            }
        }
        at += len;
    }
    out
}

/// Builds the tree from records, in any order.
pub struct Builder {
    g: Geo,
    /// The volume's folder in the store.
    node: u32,
    /// Record → (entry, sequence, is folder): folders, and files with extension records.
    map: HashMap<u64, (u32, u16, bool)>,
    /// Folders named by a child before their own record came: record → (entry, sequence).
    held: HashMap<u64, (u32, u16)>,
    /// Extension records' runs whose base record has not come yet.
    stash: HashMap<u64, Vec<Run>>,
    /// The volume's cluster bitmap ($Bitmap): a deleted file's clusters in use again?
    pub bitmap: Option<Vec<u8>>,
    /// The bitmap's cluster size: the current file system's, not always the records'.
    pub bm_cluster: u64,
    /// Records the current MFT does not hold: their in-use flag is from before a format.
    pub stale: bool,
    /// Earlier files from records' slack, by their first cluster: (record, name, size, runs).
    slack: HashMap<u64, (u64, Option<String>, u64, Vec<Run>)>,
}

impl Builder {
    pub fn new(g: Geo, node: u32) -> Builder {
        Builder { g, node, map: HashMap::new(), held: HashMap::new(), stash: HashMap::new(), bitmap: None, bm_cluster: g.cluster, stale: false, slack: HashMap::new() }
    }

    fn state(&self, runs: &[Run]) -> State {
        let Some(bm) = &self.bitmap else { return State::Good };
        let (mut used, mut all) = (0u64, 0u64);
        let size = self.bm_cluster;
        for r in runs {
            let Some(rel) = r.at.and_then(|a| a.checked_sub(self.g.base)).filter(|_| r.len > 0) else { continue };
            for c in rel / size..=(rel + r.len - 1) / size {
                all += 1;
                used += bm.get((c / 8) as usize).is_some_and(|b| b & (1 << (c % 8)) != 0) as u64;
            }
        }
        match used {
            0 => State::Good,
            u if u == all => State::Overwritten,
            _ => State::Partial,
        }
    }

    fn parent(&mut self, p: u64, ps: u16, s: &mut Store) -> u32 {
        if p == ROOT {
            return self.node;
        }
        match self.map.get(&p) {
            // A folder deleted after its children were made has its sequence one up.
            Some(&(i, seq, true)) if seq == ps || seq == ps.wrapping_add(1) => i,
            _ => self.held.entry(p).or_insert_with(|| (s.add(Entry::folder(String::new())), ps)).0,
        }
    }

    pub fn add(&mut self, mut r: Rec, s: &mut Store) {
        r.in_use &= !self.stale;
        for (name, size, runs) in std::mem::take(&mut r.slack) {
            if let Some(at) = runs.iter().find_map(|r| r.at) {
                self.slack.entry(at).or_insert((r.no, name, size, runs));
            }
        }
        if r.base != 0 {
            if r.runs.is_empty() {
                return;
            }
            match self.map.get(&r.base) {
                Some(&(i, _, false)) => {
                    if let Data::Runs(v) | Data::Lznt1 { runs: v, .. } = &mut s.e[i as usize].data {
                        v.extend(r.runs);
                        v.sort_by_key(|r| r.pos);
                    }
                }
                _ => self.stash.entry(r.base).or_default().extend(r.runs),
            }
            return;
        }
        if r.no == ROOT {
            self.map.insert(ROOT, (self.node, r.seq, true));
            return;
        }
        let Some((name, p, ps)) = r.name.clone() else { return };
        if r.no < FIRST_USER || (p < FIRST_USER && p != ROOT) {
            return;
        }
        let parent = self.parent(p, ps, s);
        let mut runs = r.runs;
        if let Some(more) = self.stash.remove(&r.no) {
            runs.extend(more);
            runs.sort_by_key(|r| r.pos);
        }
        let state = match () {
            _ if r.in_use => State::Live,
            _ if r.dir || r.resident.is_some() => State::Good,
            _ => self.state(&runs),
        };
        // Alternate streams beside the file, as "name:stream". Zone marks are no content of the user's.
        if !r.dir {
            for (sn, size, res, runs) in r.streams.into_iter().filter(|x| x.0 != "Zone.Identifier" && x.0 != "SmartScreen") {
                let state = match () {
                    _ if r.in_use => State::Live,
                    _ if res.is_some() => State::Good,
                    _ => self.state(&runs),
                };
                let data = res.map_or(Data::Runs(runs), Data::Bytes);
                s.add(Entry { name: format!("{name}:{sn}"), parent, dir: false, deleted: !r.in_use, size, modified: r.modified, state, data });
            }
        }
        let data = match (r.dir, r.resident) {
            (true, _) => Data::None,
            (false, Some(b)) => Data::Bytes(b),
            (false, None) if r.unit > 0 => Data::Lznt1 { runs, unit: r.unit * self.g.cluster },
            (false, None) => Data::Runs(runs),
        };
        let e = Entry { name, parent, dir: r.dir, deleted: !r.in_use, size: if r.dir { 0 } else { r.size }, modified: r.modified, state: if r.in_use { State::Live } else { state }, data };
        if r.dir {
            if let Some(&(i, ps)) = self.held.get(&r.no) {
                if r.seq == ps || (!r.in_use && r.seq == ps.wrapping_add(1)) {
                    self.held.remove(&r.no);
                    s.e[i as usize] = Entry { parent: NONE, ..e };
                    s.attach(i, parent);
                    self.map.insert(r.no, (i, r.seq, true));
                    return;
                }
            }
        }
        let i = s.add(e);
        if r.dir || r.listed {
            self.map.insert(r.no, (i, r.seq, r.dir));
        }
    }

    /// Folders that never got their record go under "Lost files", by number;
    /// returned (record, sequence its children named, entry).
    /// Earlier files from records' slack go there too, by their old name or record.
    pub fn finish(self, s: &mut Store, lost_name: &str) -> Vec<(u64, u16, u32)> {
        let mut slack: Vec<_> = self.slack.values().filter(|x| !s.known(x.3.iter().find_map(|r| r.at).unwrap_or(0))).collect();
        if self.held.is_empty() && slack.is_empty() {
            return Vec::new();
        }
        let lost = s.folder(self.node, lost_name);
        slack.sort_by_key(|x| x.0);
        for (no, name, size, runs) in slack {
            let state = self.state(runs);
            let name = name.clone().unwrap_or_else(|| format!("#{no}-old"));
            s.add(Entry { name, parent: lost, dir: false, deleted: true, size: *size, modified: None, state, data: Data::Runs(runs.clone()) });
        }
        let mut held: Vec<_> = self.held.into_iter().map(|(no, (i, seq))| (no, seq, i)).collect();
        held.sort();
        for &(no, _, i) in &held {
            s.e[i as usize].name = format!("#{no}");
            s.attach(i, lost);
        }
        held
    }

    pub fn node(&self) -> u32 {
        self.node
    }
}

/// One record of `g`'s MFT, read and checked.
fn record(src: &mut dyn ReadAt, g: &Geo, at: u64) -> io::Result<Option<Rec>> {
    let mut b = vec![0u8; g.rec as usize];
    src.read_at(at, &mut b)?;
    Ok(if fixup(&mut b, g.bps as usize) { parse(&b, g) } else { None })
}

/// Disk offset of record `no`, through the MFT's runs.
fn offset(runs: &[Run], rec: u64, no: u64) -> Option<u64> {
    let pos = no * rec;
    runs.iter().find(|r| r.pos <= pos && pos < r.pos + r.len).and_then(|r| Some(r.at? + pos - r.pos))
}

/// What reading an MFT reports.
pub trait Progress {
    /// Records done of all; true stops.
    fn step(&mut self, done: u64, total: u64) -> bool;
    /// Store access for a batch of records.
    fn store(&mut self) -> std::sync::MutexGuard<'_, Store>;
}

/// Names from index blocks or the change journal: (record, sequence) → (parent, name).
pub type Names = HashMap<(u64, u16), (u64, String)>;

/// Folders left without their record (`held`: record, sequence, entry) get the
/// name and parent `names` gives them; the sequence must match, as a format
/// reuses record numbers. A folder named already, or a parent that would put
/// it under itself, is left as it is.
pub fn name_held(s: &mut Store, node: u32, held: &[(u64, u16, u32)], names: &Names) {
    let by_rec: HashMap<u64, u32> = held.iter().map(|x| (x.0, x.2)).collect();
    for &(rec, seq, i) in held {
        let Some((parent, name)) = names.get(&(rec, seq)).filter(|_| s.e[i as usize].name.starts_with('#')) else { continue };
        s.e[i as usize].name = name.clone();
        let to = if *parent == ROOT { Some(node) } else { by_rec.get(parent).copied() };
        if let Some(to) = to.filter(|&t| !s.within(t, i)) {
            s.reparent(i, to);
        }
    }
}

/// The change journal ($UsnJrnl:$J): each record names a file or folder (record,
/// sequence) with its parent at that moment; the latest wins. Pages are 4 KiB,
/// no record crosses one; a sparse (cleared) part has no runs.
pub fn journal(src: &mut dyn ReadAt, runs: &[Run], names: &mut Names) -> io::Result<()> {
    const PAGE: usize = 4096;
    let mut buf = vec![0u8; 1 << 20];
    let mut left = 512u64 << 20;
    for r in runs {
        let Some(at) = r.at else { continue };
        let mut off = 0;
        while off < r.len && left > 0 {
            let n = (r.len - off).min(buf.len() as u64) as usize;
            src.read_at(at + off, &mut buf[..n])?;
            for page in buf[..n].chunks(PAGE) {
                let mut i = 0;
                while i + 60 <= page.len() {
                    let len = u32::from_le_bytes(page[i..i + 4].try_into().unwrap()) as usize;
                    if len == 0 || !len.is_multiple_of(8) || i + len > page.len() {
                        break;
                    }
                    if let Some((rec, seq, parent, name)) = usn(&page[i..i + len]) {
                        names.insert((rec, seq), (parent, name));
                    }
                    i += len;
                }
            }
            off += n as u64;
            left = left.saturating_sub(n as u64);
        }
    }
    Ok(())
}

/// A USN record (version 2, or 3 with 128-bit references): (record, sequence, parent, name).
fn usn(b: &[u8]) -> Option<(u64, u16, u64, String)> {
    let major = u16::from_le_bytes([b[4], b[5]]);
    let (file, parent, at) = match major {
        2 => (u64::from_le_bytes(b[8..16].try_into().ok()?), u64::from_le_bytes(b[16..24].try_into().ok()?), 56),
        3 => (u64::from_le_bytes(b[8..16].try_into().ok()?), u64::from_le_bytes(b.get(24..32)?.try_into().ok()?), 72),
        _ => return None,
    };
    let (n, o) = (u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]) as usize, u16::from_le_bytes([*b.get(at + 2)?, *b.get(at + 3)?]) as usize);
    let w: Vec<u16> = b.get(o..o + n)?.chunks(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect();
    let rec = file & 0xFFFF_FFFF_FFFF;
    (n > 0 && n % 2 == 0 && rec >= FIRST_USER).then(|| (rec, (file >> 48) as u16, parent & 0xFFFF_FFFF_FFFF, String::from_utf16_lossy(&w)))
}

/// What reading an MFT leaves: where it lies on the disk, the volume's cluster
/// bitmap, and the folders put under "Lost files" (record, sequence, entry).
pub struct Mft {
    pub extents: Vec<(u64, u64)>,
    pub bitmap: Option<Vec<u8>>,
    pub held: Vec<(u64, u16, u32)>,
}

/// Runs read in clusters (parsed with a cluster of 1 at base 0) put on a volume.
/// A run past the volume's end: the runs are dropped, the cluster size is wrong.
pub fn place(r: &mut Rec, g: &Geo) {
    let end = g.base + g.size;
    for v in std::iter::once(&mut r.runs).chain(r.streams.iter_mut().map(|s| &mut s.3)) {
        for x in v.iter_mut() {
            x.pos *= g.cluster;
            x.len *= g.cluster;
            x.at = x.at.map(|l| g.base + l * g.cluster);
        }
        if v.iter().any(|x| x.at.is_some_and(|a| a + x.len > end)) {
            v.clear();
        }
    }
}

/// Reads the whole MFT of a volume into the store under `node`. Returns where
/// the MFT lies on the disk (records there are not lost ones) and the cluster bitmap.
pub fn scan(src: &mut dyn ReadAt, g: &Geo, node: u32, lost_name: &str, p: &mut dyn Progress) -> io::Result<Mft> {
    // $MFT describes the MFT itself; when its record is damaged, the mirror's copy.
    let mut me = record(src, g, g.mft)?.filter(|r| !r.runs.is_empty());
    if me.is_none() {
        me = record(src, g, g.mirror)?.filter(|r| !r.runs.is_empty());
    }
    let (runs, count) = match me {
        Some(r) => {
            let n = if r.size > 0 { r.size } else { r.runs.iter().map(|x| x.len).sum() };
            (r.runs, n / g.rec)
        }
        // No usable $MFT record: the MFT is assumed to be one stretch, read until records stop.
        None => (vec![Run { pos: 0, at: Some(g.mft), len: (g.base + g.size).saturating_sub(g.mft) }], u64::MAX),
    };
    let mut b = Builder::new(*g, node);
    if let Some(bm) = offset(&runs, g.rec, 6).map(|at| record(src, g, at)).transpose()?.flatten() {
        let len = bm.size.min(512 << 20);
        let mut v = vec![0u8; len as usize];
        let data = match bm.resident {
            Some(x) => Data::Bytes(x),
            None => Data::Runs(bm.runs),
        };
        crate::store::read_data(src, &data, len, 0, &mut v)?;
        b.bitmap = Some(v);
    }
    let rec = g.rec as usize;
    let mut buf = vec![0u8; (1 << 20) / rec * rec];
    let mut no = 0u64;
    let mut empty = 0u32;
    let mut extents = Vec::new();
    let mut jrnl = None;
    let mut logf = Vec::new();
    'runs: for r in &runs {
        let Some(at) = r.at else {
            no += r.len / g.rec;
            continue;
        };
        extents.push((at, r.len));
        let mut off = 0u64;
        while off < r.len && no < count {
            let n = (buf.len() as u64).min(r.len - off) as usize / rec * rec;
            if n == 0 {
                break;
            }
            src.read_at(at + off, &mut buf[..n])?;
            let mut s = p.store();
            for c in buf[..n].chunks_mut(rec) {
                if no >= count {
                    break;
                }
                if fixup(c, g.bps as usize) {
                    if let Some(mut x) = parse(c, g) {
                        empty = 0;
                        x.no = no;
                        // $Extend\$UsnJrnl: its $J stream is read once the tree is built.
                        if x.name.as_ref().is_some_and(|n| n.0 == "$UsnJrnl" && n.1 == 11) {
                            jrnl = x.streams.iter().find(|s| s.0 == "$J").map(|s| s.3.clone());
                        }
                        if no == LOGFILE {
                            logf = x.runs.clone();
                        }
                        b.add(x, &mut s);
                    }
                } else if count == u64::MAX {
                    empty += 1;
                    if empty > 4096 {
                        break 'runs;
                    }
                }
                no += 1;
            }
            drop(s);
            off += n as u64;
            if p.step(no, if count == u64::MAX { no.max(1) } else { count }) {
                break 'runs;
            }
        }
    }
    let bitmap = b.bitmap.take();
    let held = b.finish(&mut p.store(), lost_name);
    if !held.is_empty() {
        let mut names = Names::new();
        if let Some(runs) = jrnl {
            journal(src, &runs, &mut names)?;
        }
        logfile(src, &logf, &mut names)?;
        name_held(&mut p.store(), node, &held, &names);
    }
    Ok(Mft { extents, bitmap, held })
}

/// $LogFile: index entries added and deleted (redo and undo data) name files and
/// folders, also ones whose record and index are gone; only what the names map
/// does not hold yet. Pages are 4 KB with 512-byte update sequences.
pub fn logfile(src: &mut dyn ReadAt, runs: &[Run], names: &mut Names) -> io::Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    let mut left = 256u64 << 20;
    for r in runs {
        let Some(at) = r.at else { continue };
        let mut off = 0;
        while off < r.len && left > 0 {
            let n = (r.len - off).min(buf.len() as u64) as usize;
            src.read_at(at + off, &mut buf[..n])?;
            for page in buf[..n].chunks_mut(4096) {
                for (rec, seq, parent, name) in log_page(page) {
                    names.entry((rec, seq)).or_insert((parent, name));
                }
            }
            off += n as u64;
            left = left.saturating_sub(n as u64);
        }
    }
    Ok(())
}

/// The names in one RCRD page's log records that lie whole in it.
fn log_page(p: &mut [u8]) -> Vec<(u64, u16, u64, String)> {
    let mut out = Vec::new();
    if p.len() < 4096 || &p[..4] != b"RCRD" || !fixup_as(p, 512) {
        return out;
    }
    let le16 = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let end = le16(p, 0x18).min(p.len());
    let mut at = 0x40;
    while at + 0x30 + 0x20 <= end {
        let len = u32::from_le_bytes(p[at + 0x18..at + 0x1C].try_into().unwrap()) as usize;
        let ty = u32::from_le_bytes(p[at + 0x20..at + 0x24].try_into().unwrap());
        if !(1..=2).contains(&ty) || len < 0x20 || at + 0x30 + len > p.len() {
            break;
        }
        let cd = &p[at + 0x30..at + 0x30 + len];
        // Redo, then undo: (operation, offset, length); 0x0C-0x0F add or delete an index entry.
        for (op, o, n) in [(le16(cd, 0), le16(cd, 4), le16(cd, 6)), (le16(cd, 2), le16(cd, 8), le16(cd, 0x0A))] {
            if (0x0C..=0x0F).contains(&op) && n >= 0x52 {
                if let Some(e) = cd.get(o..o + n).and_then(name_entry) {
                    out.push(e);
                }
            }
        }
        at += (0x30 + len).next_multiple_of(8);
    }
    out
}

/// Names an index block gives: (record, its sequence, parent record, name), the
/// live entries first, then what is left in its slack (deleted or moved names).
pub fn indx(b: &mut [u8], bps: usize) -> Vec<(u64, u16, u64, String)> {
    if b.len() < 0x40 || &b[..4] != b"INDX" || !fixup_as(b, bps) {
        return Vec::new();
    }
    let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    let (first, used, alloc) = (0x18 + le32(0x18), (0x18 + le32(0x1C)).min(b.len()), (0x18 + le32(0x20)).min(b.len()));
    let mut out = Vec::new();
    let mut at = first;
    while at + 0x52 <= used {
        let len = u16::from_le_bytes([b[at + 8], b[at + 9]]) as usize;
        if len < 0x10 || b[at + 12] & 2 != 0 {
            break;
        }
        out.extend(name_entry(&b[at..]));
        at += len;
    }
    // Slack: entries at any 8-byte boundary, kept only when they read whole.
    let mut at = used.div_ceil(8) * 8;
    while at + 0x52 <= alloc {
        match name_entry(&b[at..alloc]) {
            Some(e) => {
                out.push(e);
                at += u16::from_le_bytes([b[at + 8], b[at + 9]]).max(8) as usize;
            }
            None => at += 8,
        }
    }
    out
}

/// An index entry holding a $FILE_NAME: (record, sequence, parent, name); DOS 8.3 names left out.
fn name_entry(e: &[u8]) -> Option<(u64, u16, u64, String)> {
    let (len, clen) = (u16::from_le_bytes([e[8], e[9]]) as usize, u16::from_le_bytes([e[10], e[11]]) as usize);
    let c = e.get(0x10..0x10 + clen)?;
    if clen < 0x42 || len < 0x10 + clen || len > e.len() || c.len() < 0x42 {
        return None;
    }
    let (n, ns) = (c[0x40] as usize, c[0x41]);
    let w: Vec<u16> = c.get(0x42..0x42 + n * 2)?.chunks(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect();
    let full = u64::from_le_bytes(e[..8].try_into().unwrap());
    let rec = full & 0xFFFF_FFFF_FFFF;
    let parent = u64::from_le_bytes(c[..8].try_into().unwrap()) & 0xFFFF_FFFF_FFFF;
    let ok = n > 0 && ns <= 3 && ns != 2 && rec >= FIRST_USER && (parent == ROOT || parent >= FIRST_USER) && 0x42 + n * 2 <= clen && w.iter().all(|&ch| ch >= 0x20);
    ok.then(|| (rec, (full >> 48) as u16, parent, String::from_utf16_lossy(&w)))
}

/// `fixup` for a record of any signature.
fn fixup_as(b: &mut [u8], bps: usize) -> bool {
    let sig = [b[0], b[1], b[2], b[3]];
    b[..4].copy_from_slice(b"FILE");
    let ok = fixup(b, bps);
    b[..4].copy_from_slice(&sig);
    ok
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const GEO: Geo = Geo { base: 0, size: 64 << 20, bps: 512, cluster: 4096, rec: 1024, mft: 4 << 20, mirror: 8 << 20 };

    /// A 1 KiB record: name in `parent`, data at `lcn` (`clusters` long) or resident.
    pub fn rec(no: u32, seq: u16, flags: u16, name: &str, (parent, pseq): (u64, u16), data: Option<(u64, u64, u64)>, resident: Option<&[u8]>) -> Vec<u8> {
        let mut b = vec![0u8; 1024];
        b[..4].copy_from_slice(b"FILE");
        b[4..6].copy_from_slice(&48u16.to_le_bytes());
        b[6..8].copy_from_slice(&3u16.to_le_bytes());
        b[0x10..0x12].copy_from_slice(&seq.to_le_bytes());
        b[0x14..0x16].copy_from_slice(&56u16.to_le_bytes());
        b[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        b[0x1C..0x20].copy_from_slice(&1024u32.to_le_bytes());
        b[0x2C..0x30].copy_from_slice(&no.to_le_bytes());
        let mut at = 56;
        // $FILE_NAME.
        let w: Vec<u8> = name.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let clen = 0x42 + w.len();
        let len = (24 + clen).div_ceil(8) * 8;
        b[at..at + 4].copy_from_slice(&0x30u32.to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&(len as u32).to_le_bytes());
        b[at + 0x10..at + 0x14].copy_from_slice(&(clen as u32).to_le_bytes());
        b[at + 0x14..at + 0x16].copy_from_slice(&24u16.to_le_bytes());
        let c = at + 24;
        b[c..c + 8].copy_from_slice(&(parent | (pseq as u64) << 48).to_le_bytes());
        b[c + 0x40] = name.encode_utf16().count() as u8;
        b[c + 0x41] = 1;
        b[c + 0x42..c + 0x42 + w.len()].copy_from_slice(&w);
        at += len;
        if let Some((lcn, n, size)) = data {
            let len = 0x48;
            b[at..at + 4].copy_from_slice(&0x80u32.to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&(len as u32).to_le_bytes());
            b[at + 8] = 1;
            b[at + 0x20..at + 0x22].copy_from_slice(&0x40u16.to_le_bytes());
            b[at + 0x28..at + 0x30].copy_from_slice(&size.to_le_bytes());
            b[at + 0x30..at + 0x38].copy_from_slice(&size.to_le_bytes());
            b[at + 0x40] = 0x31;
            b[at + 0x41] = n as u8;
            b[at + 0x42..at + 0x45].copy_from_slice(&(lcn as u32).to_le_bytes()[..3]);
            at += len;
        }
        if let Some(d) = resident {
            let len = (24 + d.len()).div_ceil(8) * 8;
            b[at..at + 4].copy_from_slice(&0x80u32.to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&(len as u32).to_le_bytes());
            b[at + 0x10..at + 0x14].copy_from_slice(&(d.len() as u32).to_le_bytes());
            b[at + 0x14..at + 0x16].copy_from_slice(&24u16.to_le_bytes());
            b[at + 24..at + 24 + d.len()].copy_from_slice(d);
            at += len;
        }
        b[at..at + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        // Update sequence: check value at each sector's end, originals in the array.
        b[48..50].copy_from_slice(&[0xAB, 0xCD]);
        for i in 1..3 {
            let end = i * 512 - 2;
            b[48 + i * 2] = b[end];
            b[48 + i * 2 + 1] = b[end + 1];
            b[end..end + 2].copy_from_slice(&[0xAB, 0xCD]);
        }
        b
    }

    fn parsed(mut b: Vec<u8>) -> Rec {
        assert!(fixup(&mut b, 512));
        parse(&b, &GEO).unwrap()
    }

    #[test]
    fn records_parse() {
        let r = parsed(rec(40, 3, 0, "photo.jpg", (30, 2), Some((100, 2, 5000)), None));
        assert_eq!(r.name, Some(("photo.jpg".into(), 30, 2)));
        assert!(!r.in_use);
        assert_eq!(r.size, 5000);
        assert_eq!(r.runs, [Run { pos: 0, at: Some(100 * 4096), len: 8192 }]);
        let r = parsed(rec(41, 1, 1, "a.txt", (5, 5), None, Some(b"hello")));
        assert_eq!(r.resident.as_deref(), Some(&b"hello"[..]));
        // A named resident $DATA: an alternate stream, a file of its own beside the file.
        let mut b = rec(42, 1, 0, "a.txt", (5, 5), None, Some(b"main"));
        let end = (0..1024).step_by(8).find(|&o| b[o..o + 4] == [0xFF; 4]).unwrap();
        let mut a = vec![0u8; 0x30];
        a[0] = 0x80;
        a[4] = 0x30;
        a[9] = 3;
        a[0x0A] = 0x18;
        a[0x10] = 6;
        a[0x14] = 0x20;
        for (i, c) in "ads".encode_utf16().enumerate() {
            a[0x18 + i * 2..0x1A + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        a[0x20..0x26].copy_from_slice(b"secret");
        b[end..end + 0x30].copy_from_slice(&a);
        b[end + 0x30..end + 0x34].copy_from_slice(&[0xFF; 4]);
        let r = parsed(b);
        assert_eq!(r.resident.as_deref(), Some(&b"main"[..]));
        assert_eq!(r.streams, [("ads".to_string(), 6, Some(b"secret".to_vec().into_boxed_slice()), Vec::new())]);
        let mut s = Store::default();
        let vol = s.folder(0, "Vol");
        Builder::new(GEO, vol).add(r, &mut s);
        let e = &s.e[s.find(0, &["Vol", "a.txt_ads"]).unwrap() as usize];
        assert_eq!((e.deleted, &e.data), (true, &Data::Bytes(b"secret".to_vec().into())));
        let mut torn = rec(41, 1, 1, "a.txt", (5, 5), None, None);
        torn[510] = 0;
        assert!(!fixup(&mut torn, 512));
    }

    /// A reused record still holds the earlier file's attributes past its end:
    /// that file comes back under "Lost files", by its old name when that survived.
    #[test]
    fn earlier_files_from_record_slack() {
        let mut s = Store::default();
        let vol = s.folder(0, "Vol");
        let mut b = Builder::new(GEO, vol);
        let old = rec(0, 1, 0, "Annual report.pdf", (5, 5), Some((300, 3, 9000)), None);
        let used = |r: &[u8]| 56 + (0..).map(|k| 56 + k * 8).take_while(|&o| r[o..o + 4] != [0xFF; 4]).count() * 8;
        let end = used(&old);
        // The new, shorter file over it: the old $FILE_NAME and $DATA after its end marker.
        let mut new = rec(0, 2, 1, "x", (5, 5), None, None);
        let at = used(&new) + 8;
        new[at..at + end - 56].copy_from_slice(&old[56..end]);
        let mut r = parsed(new.clone());
        r.no = 40;
        assert_eq!(r.slack.len(), 1);
        b.add(r, &mut s);
        // Only the $DATA survived: named by its record.
        let mut tail = rec(0, 2, 1, "x", (5, 5), None, None);
        let d = end - 0x48;
        tail[at..at + 0x48].copy_from_slice(&old[d..end]);
        let mut r = parsed(tail);
        r.no = 41;
        b.add(r, &mut s);
        // The same record read twice (MFT mirror) gives it once.
        let mut r = parsed(new);
        r.no = 40;
        b.add(r, &mut s);
        b.finish(&mut s, "Lost files");
        let f = |p: &[&str]| s.find(0, p).map(|i| (s.e[i as usize].size, s.e[i as usize].state));
        assert_eq!(f(&["Vol", "Lost files", "Annual report.pdf"]), Some((9000, State::Good)));
        assert_eq!(f(&["Vol", "Lost files", "#41-old"]), None, "same clusters as the named one: once");
        let lost = s.find(0, &["Vol", "Lost files"]).unwrap();
        assert_eq!(s.kids[lost as usize].len(), 1);
    }

    #[test]
    fn tree_from_records_in_any_order() {
        let mut s = Store::default();
        let vol = s.folder(0, "Vol");
        let mut b = Builder::new(GEO, vol);
        let mut bm = vec![0u8; 2048];
        bm[100 / 8] |= 1 << (100 % 8);
        b.bitmap = Some(bm);
        let add = |b: &mut Builder, s: &mut Store, v: Vec<u8>, no: u64| {
            let mut r = parsed(v);
            r.no = no;
            b.add(r, s);
        };
        // A file before its (deleted) folder; a folder with a reused record.
        add(&mut b, &mut s, rec(0, 1, 0, "photo.jpg", (30, 2), Some((100, 2, 5000)), None), 40);
        add(&mut b, &mut s, rec(0, 1, 0, "free.bin", (30, 2), Some((200, 1, 10)), None), 41);
        add(&mut b, &mut s, rec(0, 3, 0, "lost.txt", (31, 1), None, Some(b"x")), 42);
        add(&mut b, &mut s, rec(0, 3, 2, "Photos", (5, 5), None, None), 30);
        add(&mut b, &mut s, rec(0, 9, 3, "Other", (5, 5), None, None), 31);
        add(&mut b, &mut s, rec(0, 1, 1, "$Secret", (11, 11), None, None), 43);
        b.finish(&mut s, "Lost files");
        let path = |s: &Store, p: &[&str]| s.find(0, p).map(|i| (s.e[i as usize].state, s.e[i as usize].deleted));
        assert_eq!(path(&s, &["Vol", "Photos", "photo.jpg"]), Some((State::Partial, true)));
        assert_eq!(path(&s, &["Vol", "Photos", "free.bin"]), Some((State::Good, true)));
        assert_eq!(path(&s, &["Vol", "Other"]), Some((State::Live, false)));
        assert_eq!(path(&s, &["Vol", "Lost files", "#31", "lost.txt"]), Some((State::Good, true)), "record 31 was reused");
        assert_eq!(s.files, 3, "system files are left out");
    }

    /// An index entry for `name` (record `rec`, sequence `seq`) under folder `parent`.
    pub fn ientry(rec: u64, seq: u16, parent: u64, name: &str) -> Vec<u8> {
        let w: Vec<u8> = name.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let clen = 0x42 + w.len();
        let len = (0x10 + clen).div_ceil(8) * 8;
        let mut e = vec![0u8; len];
        e[..8].copy_from_slice(&(rec | (seq as u64) << 48).to_le_bytes());
        e[8..10].copy_from_slice(&(len as u16).to_le_bytes());
        e[10..12].copy_from_slice(&(clen as u16).to_le_bytes());
        let c = &mut e[0x10..];
        c[..8].copy_from_slice(&(parent | 1 << 48).to_le_bytes());
        c[0x40] = name.encode_utf16().count() as u8;
        c[0x41] = 1;
        c[0x42..0x42 + w.len()].copy_from_slice(&w);
        e
    }

    /// A 4 KiB index block: `live` entries, then the end entry, then `slack` after the used part.
    pub fn indx_block(live: &[Vec<u8>], slack: &[Vec<u8>]) -> Vec<u8> {
        let mut b = vec![0u8; 4096];
        b[..4].copy_from_slice(b"INDX");
        b[4..6].copy_from_slice(&0x28u16.to_le_bytes());
        b[6..8].copy_from_slice(&9u16.to_le_bytes());
        let mut at = 0x40;
        for e in live {
            b[at..at + e.len()].copy_from_slice(e);
            at += e.len();
        }
        b[at + 8..at + 10].copy_from_slice(&16u16.to_le_bytes());
        b[at + 12] = 2;
        at += 16;
        b[0x18..0x1C].copy_from_slice(&0x28u32.to_le_bytes());
        b[0x1C..0x20].copy_from_slice(&((at - 0x18) as u32).to_le_bytes());
        b[0x20..0x24].copy_from_slice(&(4096u32 - 0x18).to_le_bytes());
        for e in slack {
            b[at..at + e.len()].copy_from_slice(e);
            at += e.len();
        }
        for i in 1..9 {
            let end = i * 512 - 2;
            b[0x28 + i * 2] = b[end];
            b[0x28 + i * 2 + 1] = b[end + 1];
            b[end..end + 2].copy_from_slice(&[0x12, 0x34]);
        }
        b[0x28..0x2A].copy_from_slice(&[0x12, 0x34]);
        b
    }

    /// A log record adding an index entry (redo) and one deleting it (undo) name files.
    #[test]
    fn log_records_name_files() {
        let mut p = vec![0u8; 4096];
        p[..4].copy_from_slice(b"RCRD");
        p[4..6].copy_from_slice(&0x28u16.to_le_bytes());
        p[6..8].copy_from_slice(&9u16.to_le_bytes());
        let mut at = 0x40;
        for (redo, undo, e) in [(0x0E, 0x0F, ientry(40, 3, 5, "Docs")), (0x0F, 0x0E, ientry(41, 1, 40, "plan.txt"))] {
            let mut cd = vec![0u8; 0x28];
            cd[0..2].copy_from_slice(&(redo as u16).to_le_bytes());
            cd[2..4].copy_from_slice(&(undo as u16).to_le_bytes());
            let o = if redo == 0x0E { 4 } else { 8 };
            cd[o..o + 2].copy_from_slice(&0x28u16.to_le_bytes());
            cd[o + 2..o + 4].copy_from_slice(&(e.len() as u16).to_le_bytes());
            cd.extend_from_slice(&e);
            p[at + 0x18..at + 0x1C].copy_from_slice(&(cd.len() as u32).to_le_bytes());
            p[at + 0x20] = 1;
            p[at + 0x30..at + 0x30 + cd.len()].copy_from_slice(&cd);
            at += (0x30 + cd.len()).next_multiple_of(8);
        }
        p[0x18..0x1A].copy_from_slice(&(at as u16).to_le_bytes());
        // Update sequence: each 512-byte sector's last two bytes in the array.
        p[0x28..0x2A].copy_from_slice(&[0x12, 0x34]);
        for i in 1..=8 {
            let end = i * 512 - 2;
            p[0x28 + i * 2] = p[end];
            p[0x28 + i * 2 + 1] = p[end + 1];
            p[end..end + 2].copy_from_slice(&[0x12, 0x34]);
        }
        let mut names: Vec<_> = log_page(&mut p).into_iter().map(|x| (x.0, x.3)).collect();
        names.sort();
        assert_eq!(names, [(40, "Docs".to_string()), (41, "plan.txt".to_string())]);
    }

    #[test]
    fn index_block_names_live_and_in_slack() {
        let mut b = indx_block(&[ientry(30, 2, 5, "Photos")], &[ientry(31, 4, 30, "2019")]);
        assert_eq!(indx(&mut b, 512), [(30, 2, 5, "Photos".into()), (31, 4, 30, "2019".into())]);
    }
}
