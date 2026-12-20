//! LVM2 physical volumes: the label (one of the first four sectors) points at
//! the metadata area, whose text describes the volume group. A logical volume
//! is a row of linear segments on this physical volume: one segment is a
//! plain stretch of the disk, read in place; more are read through a `View`
//! that maps the volume's offsets onto the disk. Striped volumes and ones
//! reaching onto other disks are not mapped.

use crate::disk::ReadAt;
use crate::store::Run;
use std::collections::HashMap;
use std::io;

fn le32(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()) as u64)
}

fn le64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map_or(0, |x| u64::from_le_bytes(x.try_into().unwrap()))
}

/// The metadata text read at most.
const MAX_TEXT: u64 = 1 << 20;

/// The physical volume's label and metadata text, and its UUID (32 characters).
fn read_meta(src: &mut dyn ReadAt, start: u64) -> io::Result<Option<(String, String)>> {
    let mut h = vec![0u8; 2048];
    src.read_at(start, &mut h)?;
    let Some(l) = (0..4).map(|i| i * 512).find(|&o| &h[o..o + 8] == b"LABELONE" && &h[o + 24..o + 32] == b"LVM2 001") else { return Ok(None) };
    let pv = l + le32(&h, l + 20) as usize;
    let Some(uuid) = h.get(pv..pv + 32).map(|u| String::from_utf8_lossy(u).into_owned()) else { return Ok(None) };
    // Data areas, then metadata areas: (offset, size) lists ended by a zero pair.
    let mut at = pv + 40;
    while at + 16 <= h.len() && le64(&h, at) != 0 {
        at += 16;
    }
    at += 16;
    let mda = le64(&h, at);
    if mda == 0 {
        return Ok(None);
    }
    let mut m = vec![0u8; 512];
    src.read_at(start + mda, &mut m)?;
    if &m[4..20] != b" LVM2 x[5A%r0N*>" {
        return Ok(None);
    }
    let (off, size) = (le64(&m, 40), le64(&m, 48).min(MAX_TEXT));
    if size == 0 {
        return Ok(None);
    }
    let mut t = vec![0u8; size as usize];
    src.read_at(start + mda + off, &mut t)?;
    let text = String::from_utf8_lossy(&t).trim_end_matches('\0').to_string();
    Ok(Some((text, uuid)))
}

/// The metadata as `path = value` pairs, the path its sections joined by '/'.
fn values(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut path: Vec<String> = Vec::new();
    // A list may run over lines: [ ... ]
    let mut open: Option<(String, String)> = None;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some((k, mut v)) = open.take() {
            v.push_str(line);
            if line.contains(']') {
                out.insert(k, v);
            } else {
                open = Some((k, v));
            }
        } else if let Some(name) = line.strip_suffix('{') {
            path.push(name.trim().to_string());
        } else if line == "}" {
            path.pop();
        } else if let Some((k, v)) = line.split_once('=') {
            let mut p = path.clone();
            p.push(k.trim().to_string());
            let v = v.trim();
            if v.starts_with('[') && !v.contains(']') {
                open = Some((p.join("/"), v.to_string()));
            } else {
                out.insert(p.join("/"), v.trim_matches('"').to_string());
            }
        }
    }
    out
}

/// A logical volume's pieces: (offset in the volume, length, offset on the disk), in order.
#[derive(Clone, Debug, PartialEq)]
pub struct Map(pub Vec<(u64, u64, u64)>);

impl Map {
    pub fn len(&self) -> u64 {
        self.0.last().map_or(0, |p| p.0 + p.1)
    }

    /// Runs of the volume as runs of the disk, split where the pieces part.
    pub fn runs(&self, runs: &[Run]) -> Vec<Run> {
        let mut out = Vec::new();
        for r in runs {
            let Some(at) = r.at else {
                out.push(*r);
                continue;
            };
            let mut done = 0;
            while done < r.len {
                let here = at + done;
                let Some(&(o, l, d)) = self.0.iter().find(|p| p.0 <= here && here < p.0 + p.1) else {
                    out.push(Run { pos: r.pos + done, at: None, len: r.len - done });
                    break;
                };
                let n = (o + l - here).min(r.len - done);
                out.push(Run { pos: r.pos + done, at: Some(d + here - o), len: n });
                done += n;
            }
        }
        out
    }
}

/// A logical volume read as a disk of its own.
pub struct View<'a> {
    pub src: &'a mut dyn ReadAt,
    pub map: &'a Map,
}

impl ReadAt for View<'_> {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        for r in self.map.runs(&[Run { pos: 0, at: Some(at), len: buf.len() as u64 }]) {
            let part = &mut buf[r.pos as usize..(r.pos + r.len) as usize];
            match r.at {
                Some(d) => self.src.read_at(d, part)?,
                None => part.fill(0),
            }
        }
        Ok(())
    }
}

/// This physical volume's logical volumes: (name, pieces).
pub fn volumes(src: &mut dyn ReadAt, start: u64) -> io::Result<Vec<(String, Map)>> {
    let Some((text, uuid)) = read_meta(src, start)? else { return Ok(Vec::new()) };
    let v = values(&text);
    let Some(vg) = v.keys().find_map(|k| k.strip_suffix("/extent_size")).filter(|k| !k.contains('/')).map(str::to_string) else { return Ok(Vec::new()) };
    let num = |k: &str| v.get(k).and_then(|x| x.parse::<u64>().ok());
    let Some(extent) = num(&format!("{vg}/extent_size")).map(|e| e * 512) else { return Ok(Vec::new()) };
    // This disk's name in the group: the physical volume whose id is its UUID.
    let Some(pv) = v.iter().find(|(k, x)| k.starts_with(&format!("{vg}/physical_volumes/")) && k.ends_with("/id") && x.replace('-', "") == uuid).map(|(k, _)| k.rsplit('/').nth(1).unwrap_or("").to_string()) else { return Ok(Vec::new()) };
    let Some(pe_start) = num(&format!("{vg}/physical_volumes/{pv}/pe_start")).map(|p| p * 512) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    let prefix = format!("{vg}/logical_volumes/");
    let mut names: Vec<&str> = v.keys().filter_map(|k| k.strip_prefix(&prefix)?.strip_suffix("/segment_count")).collect();
    names.sort_unstable();
    'lv: for lv in names {
        let mut pieces = Vec::new();
        for i in 1..=num(&format!("{prefix}{lv}/segment_count")).unwrap_or(0).min(1024) {
            let s = format!("{prefix}{lv}/segment{i}");
            let linear = num(&format!("{s}/stripe_count")) == Some(1) && v.get(&format!("{s}/type")).is_some_and(|t| t == "striped");
            let stripe = v.get(&format!("{s}/stripes")).map(|x| x.trim_matches(['[', ']', ' ']).split(',').map(|p| p.trim().trim_matches('"').to_string()).collect::<Vec<_>>());
            let (Some(at), Some(n), Some(stripe)) = (num(&format!("{s}/start_extent")), num(&format!("{s}/extent_count")), stripe) else { continue 'lv };
            let first = stripe.get(1).and_then(|f| f.parse::<u64>().ok());
            match first {
                Some(first) if linear && stripe.len() == 2 && stripe[0] == pv => pieces.push((at * extent, n * extent, start + pe_start + first * extent)),
                _ => continue 'lv,
            }
        }
        pieces.sort_unstable();
        // The pieces must follow each other from the volume's start.
        if !pieces.is_empty() && pieces.iter().scan(0, |end, p| Some(std::mem::replace(end, p.0 + p.1) == p.0)).all(|x| x) {
            out.push((lv.to_string(), Map(pieces)));
        }
    }
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::disk::Src;

    /// The volumes found, and a run and a read across the place where "more"
    /// goes on from its first piece to its second, earlier on the disk.
    #[test]
    fn pieces_mapped() {
        let mut d = pv();
        d.resize(9 << 20, 0);
        let ext = |n: u64| (1 << 20) + n * (512 << 10);
        let mut src = Src::new(io::Cursor::new(d.clone()));
        let v = volumes(&mut src, 0).unwrap();
        assert_eq!(v, [("data".to_string(), Map(vec![(0, 3 << 19, ext(2))])), ("more".to_string(), Map(vec![(0, 1 << 19, ext(10)), (1 << 19, 2 << 19, ext(6))]))]);
        let m = &v[1].1;
        assert_eq!(m.runs(&[Run { pos: 0, at: Some((1 << 19) - 2), len: 4 }]), [Run { pos: 0, at: Some(ext(11) - 2), len: 2 }, Run { pos: 2, at: Some(ext(6)), len: 2 }]);
        // Past the volume's end: no place on the disk.
        assert_eq!(m.runs(&[Run { pos: 0, at: Some(3 << 19), len: 5 }]), [Run { pos: 0, at: None, len: 5 }]);
        d[ext(11) as usize - 2..ext(11) as usize].copy_from_slice(b"ab");
        d[ext(6) as usize..ext(6) as usize + 2].copy_from_slice(b"cd");
        let mut src = Src::new(io::Cursor::new(d));
        let mut b = [0u8; 4];
        View { src: &mut src, map: m }.read_at((1 << 19) - 2, &mut b).unwrap();
        assert_eq!(&b, b"abcd");
    }

    /// A physical volume (UUID of 32 'A's) whose metadata at 4 KiB describes
    /// group vg0 with 512 KiB extents, data from 1 MiB, the logical volume
    /// "data" of 3 extents starting at extent 2, and "more" in two segments:
    /// its first extent at extent 10, its next two at extent 6.
    pub fn pv() -> Vec<u8> {
        let mut d = vec![0u8; 1 << 20];
        d[512..520].copy_from_slice(b"LABELONE");
        d[512 + 20..512 + 24].copy_from_slice(&32u32.to_le_bytes());
        d[512 + 24..512 + 32].copy_from_slice(b"LVM2 001");
        let pv = 512 + 32;
        d[pv..pv + 32].copy_from_slice(&[b'A'; 32]);
        // Data area (1 MiB on), end; metadata area at 4 KiB, end.
        d[pv + 40..pv + 48].copy_from_slice(&(1u64 << 20).to_le_bytes());
        d[pv + 72..pv + 80].copy_from_slice(&4096u64.to_le_bytes());
        d[pv + 80..pv + 88].copy_from_slice(&(1u64 << 20).to_le_bytes());
        let text = "vg0 {\nid = \"x\"\nextent_size = 1024\nphysical_volumes {\npv0 {\nid = \"AAAAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAAAA\"\npe_start = 2048\n}\n}\nlogical_volumes {\ndata {\nsegment_count = 1\nsegment1 {\nstart_extent = 0\nextent_count = 3\ntype = \"striped\"\nstripe_count = 1\nstripes = [\n\"pv0\", 2\n]\n}\n}\nmore {\nsegment_count = 2\nsegment1 {\nstart_extent = 0\nextent_count = 1\ntype = \"striped\"\nstripe_count = 1\nstripes = [\"pv0\", 10]\n}\nsegment2 {\nstart_extent = 1\nextent_count = 2\ntype = \"striped\"\nstripe_count = 1\nstripes = [\"pv0\", 6]\n}\n}\n}\n}\n";
        let m = 4096;
        d[m + 4..m + 20].copy_from_slice(b" LVM2 x[5A%r0N*>");
        d[m + 40..m + 48].copy_from_slice(&512u64.to_le_bytes());
        d[m + 48..m + 56].copy_from_slice(&(text.len() as u64).to_le_bytes());
        d[m + 512..m + 512 + text.len()].copy_from_slice(text.as_bytes());
        d
    }
}
