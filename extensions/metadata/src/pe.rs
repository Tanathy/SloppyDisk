//! Windows programs: what the PE header and the manifest say. Offsets are those of
//! Microsoft's "PE Format".

use crate::{Fields, R};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub const FIELDS: [&str; 4] = ["md_arch", "md_subsystem", "md_guards", "md_level"];

pub fn read(h: &mut File, f: &mut Fields) -> R<()> {
    let mut dos = [0u8; 64];
    h.read_exact(&mut dos)?;
    if &dos[..2] != b"MZ" {
        return Ok(());
    }
    let start = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]) as u64;
    h.seek(SeekFrom::Start(start))?;
    // Signature, COFF header, the optional header's fixed part and its directories.
    let mut b = Vec::new();
    h.by_ref().take(4 + 20 + 240).read_to_end(&mut b)?;
    let u16_at = |i: usize| b.get(i..i + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]));
    if b.get(..4) != Some(b"PE\0\0") {
        return Ok(());
    }
    let opt = 24;
    let plus = u16_at(opt) == 0x20B;
    // The CLR header is data directory 14.
    let net = b.get(opt + if plus { 112 } else { 96 } + 14 * 8..).is_some_and(|d| d.len() >= 4 && d[..4] != [0; 4]);
    let arch = match u16_at(4) {
        0x014C => "x86",
        0x8664 => "x64",
        0xAA64 => "ARM64",
        0x01C0 | 0x01C4 => "ARM",
        _ => "",
    };
    f.put("md_arch", if net { format!("{arch} .NET") } else { arch.to_string() });
    f.put(
        "md_subsystem",
        match u16_at(opt + 68) {
            1 => "Driver",
            2 => "GUI",
            3 => "Console",
            10..=13 => "EFI",
            _ => "",
        },
    );
    let flags = u16_at(opt + 70);
    let guards = [(0x0040, "ASLR"), (0x0020, "HEVA"), (0x0100, "DEP"), (0x4000, "CFG")];
    f.put("md_guards", guards.iter().filter(|g| flags & g.0 != 0).map(|g| g.1).collect::<Vec<_>>().join(" "));
    // The resources are data directory 2, the section table follows the optional header.
    let u32_at = |i: usize| b.get(i..i + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    let sections = part(h, start + 24 + u16_at(20) as u64, u16_at(6) as usize * 40)?;
    if let Some(m) = manifest(h, &sections, u32_at(opt + if plus { 112 } else { 96 } + 2 * 8)) {
        f.put("md_level", level(&m));
    }
    Ok(())
}

/// The value of requestedExecutionLevel's `level`.
fn level(manifest: &str) -> &str {
    let at = manifest.find("requestedExecutionLevel").map_or("", |i| &manifest[i..]);
    let tag = &at[..at.find('>').unwrap_or(at.len())];
    let v = tag.find("level=").map_or("", |i| &tag[i + 6..]);
    v.get(1..).and_then(|s| s.split(['"', '\'']).next()).unwrap_or("")
}

fn part(h: &mut File, at: u64, len: usize) -> R<Vec<u8>> {
    let mut b = Vec::new();
    h.seek(SeekFrom::Start(at))?;
    h.take(len as u64).read_to_end(&mut b)?;
    Ok(b)
}

/// The manifest among the resources at the address `rsrc`.
fn manifest(h: &mut File, sections: &[u8], rsrc: u32) -> Option<String> {
    const MANIFEST: u32 = 24;
    const MAX: usize = 1 << 20;
    let num = |b: &[u8], i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    // Address → place in the file.
    let place = |rva: u32| {
        sections.as_chunks::<40>().0.iter().find_map(|s| {
            let (size, at, raw) = (num(s, 8)?.max(num(s, 16)?), num(s, 12)?, num(s, 20)?);
            (rva != 0 && (at..at.saturating_add(size)).contains(&rva)).then(|| (rva - at) as u64 + raw as u64)
        })
    };
    let root = place(rsrc)?;
    // A folder of resources: (id, where it leads).
    let mut dir = |at: u32| {
        let d = part(h, root + (at & 0x7FFF_FFFF) as u64, 16)?;
        let n = num(&d, 12).map_or(0, |c| (c & 0xFFFF) + (c >> 16)) as usize;
        let e = part(h, root + (at & 0x7FFF_FFFF) as u64 + 16, n * 8)?;
        R::Ok(e.as_chunks::<8>().0.iter().filter_map(|c| Some((num(c, 0)?, num(c, 4)?))).collect::<Vec<_>>())
    };
    let kind = dir(0).ok()?.into_iter().find(|e| e.0 == MANIFEST)?.1;
    let ids = dir(kind).ok()?;
    // 1: a program's own manifest, 2: a library's.
    let id = [1, 2].into_iter().find_map(|n| ids.iter().find(|e| e.0 == n))?.1;
    let lang = dir(id).ok()?.first()?.1;
    let data = part(h, root + lang as u64, 8).ok()?;
    let text = part(h, place(num(&data, 0)?)?, (num(&data, 4)? as usize).min(MAX)).ok()?;
    Some(String::from_utf8_lossy(&text).into_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn level_of_a_manifest() {
        assert_eq!(super::level("<requestedExecutionLevel\n level='requireAdministrator' uiAccess='false'/>"), "requireAdministrator");
        assert_eq!(super::level("<requestedExecutionLevel uiAccess=\"false\" level=\"asInvoker\"></x>"), "asInvoker");
        assert_eq!(super::level("<assembly/>"), "");
        assert_eq!(super::level("requestedExecutionLevel level="), "");
    }

    /// A made-up x64 console program: one section at 0x1000 with a manifest in it.
    #[test]
    fn header_and_manifest_of_a_file() {
        let mut b = vec![0u8; 0x400];
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(0, b"MZ");
        put(60, &0x40u32.to_le_bytes());
        put(0x40, b"PE\0\0");
        put(0x44, &0x8664u16.to_le_bytes());
        put(0x46, &1u16.to_le_bytes());
        put(0x54, &240u16.to_le_bytes());
        put(0x58, &0x20Bu16.to_le_bytes());
        put(0x58 + 68, &3u16.to_le_bytes());
        put(0x58 + 70, &0x0140u16.to_le_bytes());
        put(0x58 + 112 + 16, &0x1000u32.to_le_bytes());
        // Section: size, address, size and place in the file.
        for (i, v) in [0x200u32, 0x1000, 0x200, 0x200].into_iter().enumerate() {
            put(0x58 + 240 + 8 + i * 4, &v.to_le_bytes());
        }
        // Type 24 → id 1 → language → the data's address and size.
        let text = b"<requestedExecutionLevel level='highestAvailable'/>";
        for (at, id, to) in [(0u32, 24u32, 0x8000_0020u32), (0x20, 1, 0x8000_0040), (0x40, 1033, 0x60)] {
            put(0x200 + at as usize + 14, &1u16.to_le_bytes());
            put(0x200 + at as usize + 16, &id.to_le_bytes());
            put(0x200 + at as usize + 20, &to.to_le_bytes());
        }
        put(0x260, &0x1080u32.to_le_bytes());
        put(0x264, &(text.len() as u32).to_le_bytes());
        put(0x280, text);
        let file = std::env::temp_dir().join(format!("sc_pe_{}.exe", std::process::id()));
        std::fs::write(&file, &b).unwrap();
        let mut f = crate::Fields::default();
        super::read(&mut std::fs::File::open(&file).unwrap(), &mut f).unwrap();
        // Cut short anywhere, it is refused or read in part, never a panic.
        for n in 0..b.len() {
            std::fs::write(&file, &b[..n]).unwrap();
            let _ = super::read(&mut std::fs::File::open(&file).unwrap(), &mut crate::Fields::default());
        }
        std::fs::remove_file(&file).unwrap();
        let v: Vec<_> = f.0.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(v, ["x64", "Console", "ASLR DEP", "highestAvailable"]);
    }
}
