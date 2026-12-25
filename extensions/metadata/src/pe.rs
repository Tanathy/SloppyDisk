//! Windows programs: what the PE header and the manifest say. Offsets are those of
//! Microsoft's "PE Format".

use crate::{Fields, R};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HANDLE};
use windows::Win32::System::LibraryLoader::{FindResourceW, LoadLibraryExW, LoadResource, LockResource, SizeofResource, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE};

pub const FIELDS: [&str; 4] = ["md_arch", "md_subsystem", "md_guards", "md_level"];

pub fn read(file: &Path, h: &mut File, f: &mut Fields) -> R<()> {
    let mut dos = [0u8; 64];
    h.read_exact(&mut dos)?;
    if &dos[..2] != b"MZ" {
        return Ok(());
    }
    h.seek(SeekFrom::Start(u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]) as u64))?;
    // Signature, COFF header, the optional header's fixed part and its directories.
    let mut b = Vec::new();
    h.take(4 + 20 + 240).read_to_end(&mut b)?;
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
    if let Some(m) = manifest(file) {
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

fn manifest(file: &Path) -> Option<String> {
    const RT_MANIFEST: PCWSTR = PCWSTR(24 as *const u16);
    // SAFETY: mapped as data only, no code of the file runs; read before it is freed.
    unsafe {
        let m = LoadLibraryExW(&HSTRING::from(file), HANDLE::default(), LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE).ok()?;
        // 1: a program's own manifest, 2: a library's.
        let r = [1usize, 2].into_iter().map(|id| FindResourceW(m, PCWSTR(id as *const u16), RT_MANIFEST)).find(|r| !r.is_invalid());
        let text = r.and_then(|r| {
            let (n, p) = (SizeofResource(m, r) as usize, LockResource(LoadResource(m, r).ok()?));
            (!p.is_null()).then(|| String::from_utf8_lossy(std::slice::from_raw_parts(p.cast::<u8>(), n)).into_owned())
        });
        let _ = FreeLibrary(m);
        text
    }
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
}
