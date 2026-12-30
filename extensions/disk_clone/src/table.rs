//! Partition tables: MBR with its logical partitions, and GPT with its backup. Places and
//! lengths are in bytes here; on the disk they are in its logical sectors.

use crate::block::Disk;
use std::io;

/// Partitions start on whole multiples of this; it is also the room kept before a logical one.
pub const ALIGN: u64 = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// The type byte.
    Mbr { kind: u8, active: bool, logical: bool },
    /// Type and own GUID as stored, and the attributes.
    Gpt { kind: [u8; 16], id: [u8; 16], attrs: u64 },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Part {
    pub start: u64,
    pub len: u64,
    pub kind: Kind,
    /// Its entry in the table: the systems number partitions by it, not by place. Logical ones
    /// come after the four of the first sector, in the order of their chain.
    pub slot: u32,
    /// GPT only.
    pub name: [u16; 36],
}

impl Part {
    pub fn end(&self) -> u64 {
        self.start + self.len
    }
    pub fn logical(&self) -> bool {
        matches!(self.kind, Kind::Mbr { logical: true, .. })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scheme {
    /// The disk's signature.
    Mbr { id: [u8; 4] },
    /// The disk's GUID; entries in the array and bytes in each.
    Gpt { id: [u8; 16], entries: u32, entry: u32 },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Table {
    pub scheme: Scheme,
    /// The boot code of the first sector; GPT disks started by a BIOS have it, too.
    pub boot: Vec<u8>,
    /// By place.
    pub parts: Vec<Part>,
    /// Read from the backup GPT: the main one is damaged.
    pub from_backup: bool,
}

const BOOT: usize = 440;
const EXTENDED: [u8; 3] = [0x05, 0x0F, 0x85];

fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn put(b: &mut [u8], o: usize, v: &[u8]) {
    b[o..o + v.len()].copy_from_slice(v);
}

fn sector(d: &mut dyn Disk, n: u64) -> io::Result<Vec<u8>> {
    let s = d.sector() as u64;
    let mut b = vec![0; s as usize];
    let at = n.checked_mul(s).ok_or_else(|| bad("sector number"))?;
    d.read(at, &mut b)?;
    Ok(b)
}

/// The table of a disk; None: it has none (empty, or one file system from its first sector).
/// A table that contradicts itself is an error, never a guess.
pub fn read(d: &mut dyn Disk) -> io::Result<Option<Table>> {
    let (s, size, mbr) = (d.sector() as u64, d.size(), sector(d, 0)?);
    let signed = mbr[510..512] == [0x55, 0xAA];
    let entry = |i: usize| &mbr[446 + i * 16..][..16];
    let guarded = signed && (0..4).any(|i| entry(i)[4] == 0xEE);
    let found = match gpt(d, 1)? {
        Some(t) => Some((t, false)),
        None => gpt(d, size / s - 1)?.map(|t| (t, true)),
    };
    // Without the protective MBR an old GPT may be left under a newer MBR table.
    if let Some(((scheme, parts), from_backup)) = found.filter(|_| guarded || !signed) {
        return sorted(Table { scheme, boot: mbr[..BOOT].to_vec(), parts, from_backup }, d.size()).map(Some);
    }
    if guarded {
        return Err(bad("damaged GPT"));
    }
    let plausible = |e: &[u8]| matches!(e[0], 0 | 0x80) && (e[4] == 0) == (u32le(e, 12) == 0);
    if !signed || !(0..4).all(|i| plausible(entry(i))) || (0..4).all(|i| entry(i)[4] == 0) {
        return Ok(None);
    }
    let mut parts = Vec::new();
    for (slot, e) in (0..4).map(|i| (i as u32, entry(i))).filter(|(_, e)| e[4] != 0) {
        let start = u32le(e, 8) as u64 * s;
        if EXTENDED.contains(&e[4]) {
            logicals(d, start, &mut parts)?;
        } else {
            parts.push(Part { start, len: u32le(e, 12) as u64 * s, kind: Kind::Mbr { kind: e[4], active: e[0] == 0x80, logical: false }, slot, name: [0; 36] });
        }
    }
    sorted(Table { scheme: Scheme::Mbr { id: mbr[440..444].try_into().unwrap() }, boot: mbr[..BOOT].to_vec(), parts, from_backup: false }, d.size()).map(Some)
}

fn sorted(mut t: Table, size: u64) -> io::Result<Table> {
    t.parts.sort_by_key(|p| p.start);
    if t.parts.windows(2).any(|w| w[0].end() > w[1].start) {
        return Err(bad("partitions overlap"));
    }
    if t.parts.iter().any(|p| p.start == 0 || p.len == 0 || p.end() > size) {
        return Err(bad("a partition reaches past the disk"));
    }
    Ok(t)
}

/// The chain of extended boot records: each holds one logical partition and the way to the next.
fn logicals(d: &mut dyn Disk, extended: u64, parts: &mut Vec<Part>) -> io::Result<()> {
    let s = d.sector() as u64;
    let mut at = extended;
    for _ in 0..256 {
        let b = sector(d, at / s)?;
        if b[510..512] != [0x55, 0xAA] {
            return Err(bad("damaged extended partition"));
        }
        let (own, next) = (&b[446..462], &b[462..478]);
        if own[4] != 0 && u32le(own, 12) > 0 {
            let slot = 4 + parts.iter().filter(|p| p.logical()).count() as u32;
            parts.push(Part { start: at + u32le(own, 8) as u64 * s, len: u32le(own, 12) as u64 * s, kind: Kind::Mbr { kind: own[4], active: own[0] == 0x80, logical: true }, slot, name: [0; 36] });
        }
        if next[4] == 0 {
            return Ok(());
        }
        let to = extended + u32le(next, 8) as u64 * s;
        // The chain only goes forward, or it could go round.
        if to <= at {
            break;
        }
        at = to;
    }
    Err(bad("damaged extended partition"))
}

/// The GPT whose header is in sector `at`; None when it is not there or its checksums are wrong.
#[allow(clippy::type_complexity)]
fn gpt(d: &mut dyn Disk, at: u64) -> io::Result<Option<(Scheme, Vec<Part>)>> {
    let s = d.sector() as u64;
    let h = sector(d, at)?;
    let len = u32le(&h, 12) as usize;
    if &h[..8] != b"EFI PART" || !(92..=h.len()).contains(&len) || u64le(&h, 24) != at {
        return Ok(None);
    }
    let mut own = h[..len].to_vec();
    put(&mut own, 16, &[0; 4]);
    if sc_base::crc::hash(&own) != u32le(&h, 16) {
        return Ok(None);
    }
    let (entries, entry) = (u32le(&h, 80), u32le(&h, 84));
    if !(1..=1024).contains(&entries) || !(128..=4096).contains(&entry) || !entry.is_power_of_two() {
        return Ok(None);
    }
    let bytes = (entries * entry) as usize;
    let mut e = vec![0; bytes.next_multiple_of(s as usize)];
    let Some(place) = u64le(&h, 72).checked_mul(s) else { return Ok(None) };
    if d.read(place, &mut e).is_err() || sc_base::crc::hash(&e[..bytes]) != u32le(&h, 88) {
        return Ok(None);
    }
    let mut parts = Vec::new();
    for (slot, e) in e[..bytes].chunks(entry as usize).enumerate().filter(|(_, e)| e[..16] != [0; 16]) {
        let (first, last) = (u64le(e, 32), u64le(e, 40));
        let (Some(len), Some(start)) = (last.checked_sub(first).and_then(|n| (n + 1).checked_mul(s)), first.checked_mul(s)) else { return Err(bad("damaged GPT entry")) };
        let name = std::array::from_fn(|i| u16::from_le_bytes([e[56 + i * 2], e[57 + i * 2]]));
        parts.push(Part { start, len, kind: Kind::Gpt { kind: e[..16].try_into().unwrap(), id: e[16..32].try_into().unwrap(), attrs: u64le(e, 48) }, slot: slot as u32, name });
    }
    Ok(Some((Scheme::Gpt { id: h[56..72].try_into().unwrap(), entries, entry }, parts)))
}

impl Table {
    /// The first and the end of the bytes partitions may take on a disk of this size.
    pub fn room(&self, size: u64, sector: u32) -> (u64, u64) {
        let s = sector as u64;
        match self.scheme {
            Scheme::Mbr { .. } => (s, size.min((u32::MAX as u64) * s)),
            Scheme::Gpt { entries, entry, .. } => {
                let array = (entries as u64 * entry as u64).next_multiple_of(s);
                (2 * s + array, size.saturating_sub(s + array) / s * s)
            }
        }
    }

    /// Checked before anything is written.
    pub fn check(&self, size: u64, sector: u32) -> io::Result<()> {
        let (s, (first, end)) = (sector as u64, self.room(size, sector));
        let mut free = first;
        for p in &self.parts {
            let ebr = if p.logical() { s } else { 0 };
            if !p.start.is_multiple_of(s) || !p.len.is_multiple_of(s) || p.len == 0 {
                return Err(bad("a partition is not on whole sectors"));
            }
            if p.start < free + ebr || p.end() > end {
                return Err(bad("the partitions do not fit"));
            }
            free = p.end();
        }
        let most = match self.scheme {
            Scheme::Mbr { .. } => 4,
            Scheme::Gpt { entries, .. } => entries as usize,
        };
        let logical = self.parts.iter().any(Part::logical) as usize;
        let same = self.parts.iter().all(|p| matches!(p.kind, Kind::Gpt { .. }) == matches!(self.scheme, Scheme::Gpt { .. }));
        let slots: Vec<usize> = self.parts.iter().filter(|p| !p.logical()).map(|p| p.slot as usize).collect();
        let own = slots.iter().enumerate().all(|(i, s)| *s < most && !slots[..i].contains(s));
        if !same || !own || slots.len() + logical > most {
            return Err(bad("the partitions do not fit the table"));
        }
        // One extended partition holds every logical one, and nothing else.
        let row: Vec<bool> = self.parts.iter().map(Part::logical).collect();
        if row.windows(2).filter(|w| !w[0] && w[1]).count() + (row.first() == Some(&true)) as usize > 1 {
            return Err(bad("a partition stands between logical ones"));
        }
        Ok(())
    }

    /// Writes the table; the first sector comes last, so a write cut short leaves no table that
    /// points at half a disk.
    pub fn write(&self, d: &mut dyn Disk) -> io::Result<()> {
        let (s, size) = (d.sector() as usize, d.size());
        self.check(size, d.sector())?;
        let mut mbr = vec![0; s];
        put(&mut mbr, 0, &self.boot[..self.boot.len().min(BOOT)]);
        put(&mut mbr, 510, &[0x55, 0xAA]);
        match self.scheme {
            Scheme::Mbr { id } => {
                put(&mut mbr, 440, &id);
                self.write_mbr(d, &mut mbr)?;
                // An older GPT would be found again.
                for at in [s as u64, size - s as u64] {
                    if self.parts.iter().all(|p| at + s as u64 <= p.start || at >= p.end()) {
                        let mut b = vec![0; s];
                        d.read(at, &mut b)?;
                        if &b[..8] == b"EFI PART" {
                            d.write(at, &vec![0; s])?;
                        }
                    }
                }
            }
            Scheme::Gpt { id, entries, entry } => {
                self.write_gpt(d, id, entries, entry)?;
                let last = (size / s as u64 - 1).min(u32::MAX as u64) as u32;
                put(&mut mbr, 446, &record(0, 0xEE, 1, last));
            }
        }
        d.flush()?;
        d.write(0, &mbr)?;
        d.flush()
    }

    fn write_gpt(&self, d: &mut dyn Disk, id: [u8; 16], entries: u32, entry: u32) -> io::Result<()> {
        let (s, size) = (d.sector() as u64, d.size());
        let (first, end) = self.room(size, d.sector());
        let bytes = (entries * entry) as usize;
        let mut array = vec![0; bytes.next_multiple_of(s as usize)];
        for p in &self.parts {
            let e = &mut array[(p.slot * entry) as usize..][..entry as usize];
            let Kind::Gpt { kind, id, attrs } = p.kind else { return Err(bad("not a GPT partition")) };
            put(e, 0, &kind);
            put(e, 16, &id);
            put(e, 32, &(p.start / s).to_le_bytes());
            put(e, 40, &(p.end() / s - 1).to_le_bytes());
            put(e, 48, &attrs.to_le_bytes());
            for (i, c) in p.name.iter().enumerate() {
                put(e, 56 + i * 2, &c.to_le_bytes());
            }
        }
        let last = size / s - 1;
        for (own, other, place) in [(last, 1, end / s), (1, last, 2)] {
            let mut h = vec![0; s as usize];
            put(&mut h, 0, b"EFI PART");
            put(&mut h, 8, &0x0001_0000u32.to_le_bytes());
            put(&mut h, 12, &92u32.to_le_bytes());
            for (at, v) in [(24, own), (32, other), (40, first / s), (48, end / s - 1), (72, place)] {
                put(&mut h, at, &v.to_le_bytes());
            }
            put(&mut h, 56, &id);
            put(&mut h, 80, &entries.to_le_bytes());
            put(&mut h, 84, &entry.to_le_bytes());
            put(&mut h, 88, &sc_base::crc::hash(&array[..bytes]).to_le_bytes());
            let sum = sc_base::crc::hash(&h[..92]);
            put(&mut h, 16, &sum.to_le_bytes());
            d.write(place * s, &array)?;
            d.write(own * s, &h)?;
        }
        Ok(())
    }

    fn write_mbr(&self, d: &mut dyn Disk, mbr: &mut [u8]) -> io::Result<()> {
        let s = d.sector() as u64;
        let n = |v: u64| u32::try_from(v / s).map_err(|_| bad("past what an MBR can address"));
        // Each logical partition's own record, in the free room before it.
        let mut before = s;
        let mut logical = Vec::new();
        for p in &self.parts {
            if p.logical() {
                logical.push((before.max(p.start.saturating_sub(ALIGN)), p));
            }
            before = p.end();
        }
        for (i, p) in self.parts.iter().enumerate() {
            let Kind::Mbr { kind, active, logical: inside } = p.kind else { return Err(bad("not an MBR partition")) };
            if !inside {
                put(mbr, 446 + p.slot as usize * 16, &record(if active { 0x80 } else { 0 }, kind, n(p.start)?, n(p.len)?));
            } else if i == 0 || !self.parts[i - 1].logical() {
                // The extended one has no number of its own: any entry left free will do.
                let free = (0..4).find(|s| !self.parts.iter().any(|p| !p.logical() && p.slot == *s)).ok_or_else(|| bad("the partitions do not fit the table"))?;
                let (from, to) = (logical[0].0, logical[logical.len() - 1].1.end());
                put(mbr, 446 + free as usize * 16, &record(0, 0x0F, n(from)?, n(to - from)?));
            }
        }
        for (i, (at, p)) in logical.iter().enumerate() {
            let Kind::Mbr { kind, active, .. } = p.kind else { continue };
            let mut b = vec![0; s as usize];
            put(&mut b, 446, &record(if active { 0x80 } else { 0 }, kind, n(p.start - at)?, n(p.len)?));
            if let Some((next, q)) = logical.get(i + 1) {
                put(&mut b, 462, &record(0, 0x05, n(next - logical[0].0)?, n(q.end() - next)?));
            }
            put(&mut b, 510, &[0x55, 0xAA]);
            d.write(*at, &b)?;
        }
        Ok(())
    }
}

/// An MBR entry; its cylinder, head and sector say "see the sector number".
fn record(status: u8, kind: u8, start: u32, len: u32) -> [u8; 16] {
    let mut r = [status, 0xFE, 0xFF, 0xFF, kind, 0xFE, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0];
    put(&mut r, 8, &start.to_le_bytes());
    put(&mut r, 12, &len.to_le_bytes());
    r
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::block::Mem;

    pub const MB: u64 = 1 << 20;

    pub fn gpt_table(parts: &[(u64, u64)]) -> Table {
        let part = |(i, &(start, len)): (usize, &(u64, u64))| {
            let mut name = [0; 36];
            name[0] = b'a' as u16 + i as u16;
            Part { start, len, kind: Kind::Gpt { kind: [7; 16], id: [i as u8 + 1; 16], attrs: 1 << 63 }, slot: i as u32, name }
        };
        Table { scheme: Scheme::Gpt { id: [9; 16], entries: 128, entry: 128 }, boot: vec![0x90; BOOT], parts: parts.iter().enumerate().map(part).collect(), from_backup: false }
    }

    pub fn mbr_table(parts: &[(u64, u64, bool)]) -> Table {
        let mut next = [0, 4];
        let mut part = |&(start, len, logical): &(u64, u64, bool)| {
            next[logical as usize] += 1;
            Part { start, len, kind: Kind::Mbr { kind: 7, active: start == MB, logical }, slot: next[logical as usize] - 1, name: [0; 36] }
        };
        Table { scheme: Scheme::Mbr { id: [1, 2, 3, 4] }, boot: vec![0x90; BOOT], parts: parts.iter().map(&mut part).collect(), from_backup: false }
    }

    #[test]
    fn gpt_there_and_back() {
        for sector in [512, 4096] {
            let (t, mut d) = (gpt_table(&[(MB, 3 * MB), (5 * MB, 2 * MB)]), Mem::new(16 * MB, sector));
            t.write(&mut d).unwrap();
            assert_eq!(read(&mut d).unwrap().unwrap(), t);
            // The main header or its entries gone: the backup has all.
            for at in [sector as usize + 60, 2 * sector as usize + 3] {
                let mut hurt = Mem { data: d.data.clone(), sector };
                hurt.data[at] ^= 1;
                let b = read(&mut hurt).unwrap().unwrap();
                assert!(b.from_backup && b.parts == t.parts);
            }
            let n = d.data.len();
            d.data[sector as usize + 60] ^= 1;
            d.data[n - sector as usize + 60] ^= 1;
            assert!(read(&mut d).is_err(), "both damaged");
        }
    }

    #[test]
    fn mbr_with_logical_partitions() {
        let t = mbr_table(&[(MB, 2 * MB, false), (4 * MB, MB, true), (6 * MB, MB, true), (8 * MB, 2 * MB, true), (11 * MB, MB, false)]);
        let mut d = Mem::new(16 * MB, 512);
        gpt_table(&[(MB, MB)]).write(&mut d).unwrap();
        t.write(&mut d).unwrap();
        assert_eq!(read(&mut d).unwrap().unwrap(), t);
        assert_ne!(&d.data[512..520], b"EFI PART", "the old GPT is gone");
        // A chain that goes back is an error, not an endless walk.
        put(&mut d.data[4 * MB as usize - MB as usize..], 462 + 8, &[0; 4]);
        assert!(read(&mut d).is_err());
    }

    #[test]
    fn numbers_stay() {
        // The last one on the disk is the first in the table, and there are holes between the entries.
        let mut t = gpt_table(&[(MB, MB), (2 * MB, MB), (3 * MB, 4 * MB)]);
        for (p, slot) in t.parts.iter_mut().zip([13, 15, 0]) {
            p.slot = slot;
        }
        let mut d = Mem::new(16 * MB, 512);
        t.write(&mut d).unwrap();
        assert_eq!(read(&mut d).unwrap().unwrap(), t);
        assert_eq!(u64le(&d.data, 2 * 512 + 32), 3 * MB / 512);
        assert_eq!(d.data[2 * 512 + 128..2 * 512 + 144], [0; 16]);

        let mut t = mbr_table(&[(MB, MB, false), (3 * MB, MB, true), (5 * MB, MB, false)]);
        (t.parts[0].slot, t.parts[2].slot) = (3, 1);
        let mut d = Mem::new(16 * MB, 512);
        t.write(&mut d).unwrap();
        assert_eq!(read(&mut d).unwrap().unwrap(), t);
        assert_eq!([0, 1, 2, 3].map(|i| d.data[446 + i * 16 + 4]), [0x0F, 7, 0, 7]);

        t.parts[2].slot = 3;
        assert!(t.write(&mut d).is_err(), "two in one entry");
    }

    #[test]
    fn what_is_no_table() {
        let mut d = Mem::new(MB, 512);
        assert_eq!(read(&mut d).unwrap(), None);
        // A FAT boot sector: signed, but its code stands where the entries would be.
        d.data[..512].fill(0x33);
        put(&mut d.data, 510, &[0x55, 0xAA]);
        assert_eq!(read(&mut d).unwrap(), None);
    }

    #[test]
    fn refuses_what_does_not_fit() {
        let mut d = Mem::new(8 * MB, 512);
        let before = d.data.clone();
        for t in [
            gpt_table(&[(MB, 7 * MB)]),
            gpt_table(&[(MB, 2 * MB), (2 * MB, MB)]),
            gpt_table(&[(MB + 1, MB)]),
            mbr_table(&[(MB, MB, false), (2 * MB, MB, true)]),
            mbr_table(&[(MB, MB, true), (3 * MB, MB, false), (5 * MB, MB, true)]),
            mbr_table(&[(MB, MB, false), (2 * MB, MB, false), (3 * MB, MB, false), (4 * MB, MB, false), (5 * MB, MB, false)]),
        ] {
            assert!(t.write(&mut d).is_err(), "{:?}", t.parts);
        }
        assert!(d.data == before, "nothing was written");
    }
}
