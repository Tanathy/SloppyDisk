//! What the disk and its volumes say about themselves: identifiers, labels and
//! dates, read from the partition table, boot sectors and superblocks. Keys are
//! translation keys.

use crate::disk::{local_time, ReadAt};
use std::io;
use std::time::{Duration, UNIX_EPOCH};

pub type Facts = Vec<(&'static str, String)>;

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn guid(b: &[u8]) -> String {
    format!("{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{}", le32(b, 0), le16(b, 4), le16(b, 6), b[8], b[9], b[10..16].iter().map(|x| format!("{x:02X}")).collect::<String>())
}

/// Cluster and block sizes: "512 B", "4 KiB", "64 KiB".
fn binary(n: u64) -> String {
    match n {
        n if n >= 1 << 20 && n % (1 << 20) == 0 => format!("{} MiB", n >> 20),
        n if n >= 1 << 10 && n % (1 << 10) == 0 => format!("{} KiB", n >> 10),
        n => format!("{n} B"),
    }
}

fn serial(x: u64) -> String {
    format!("{:04X}-{:04X}", (x >> 16) & 0xFFFF, x & 0xFFFF)
}

/// Text of a space or zero padded label field; None when empty.
fn uuid(b: &[u8]) -> String {
    b.iter().enumerate().map(|(i, x)| format!("{}{x:02x}", if [4, 6, 8, 10].contains(&i) { "-" } else { "" })).collect()
}

fn label(b: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(b).trim_end_matches(['\0', ' ']).to_string();
    (!s.is_empty() && s != "NO NAME").then_some(s)
}

fn unix(t: u64) -> Option<String> {
    (t > 0).then(|| local_time(UNIX_EPOCH + Duration::from_secs(t)))
}

fn filetime(t: u64) -> Option<String> {
    let s = (t / 10_000_000).checked_sub(11_644_473_600)?;
    (s > 0).then(|| local_time(UNIX_EPOCH + Duration::from_secs(s)))
}

/// The disk's own identifier: the GPT disk GUID or the MBR signature.
pub fn disk(src: &mut dyn ReadAt) -> io::Result<Facts> {
    let mut b = vec![0u8; 8192];
    src.read_at(0, &mut b)?;
    for sec in [512usize, 4096] {
        if &b[sec..sec + 8] == b"EFI PART" {
            return Ok(vec![("rec_f_disk_guid", guid(&b[sec + 0x38..]))]);
        }
    }
    if b[510..512] == [0x55, 0xAA] && le32(&b, 0x1B8) != 0 {
        return Ok(vec![("rec_f_disk_sig", format!("{:08X}", le32(&b, 0x1B8)))]);
    }
    Ok(Facts::new())
}

/// Facts about the volume of file system `fs` at `start`.
pub fn volume(src: &mut dyn ReadAt, start: u64, fs: &str) -> io::Result<Facts> {
    let mut b = vec![0u8; 4096];
    src.read_at(start, &mut b)?;
    let mut v = Facts::new();
    let mut put = |k: &'static str, x: Option<String>| {
        if let Some(x) = x {
            v.push((k, x));
        }
    };
    match fs {
        "NTFS" => {
            put("rec_f_serial", Some(serial(le64(&b, 0x48))));
            if let Some(g) = crate::ntfs::geo(start, &b) {
                put("rec_f_cluster", Some(binary(g.cluster)));
                // $MFT is made when the volume is formatted; $Volume holds the label.
                let mut r = vec![0u8; g.rec as usize];
                src.read_at(g.mft, &mut r)?;
                if crate::ntfs::fixup(&mut r, g.bps as usize) {
                    put("rec_f_formatted", attr(&r, 0x10).and_then(|a| a.get(0..8)).and_then(|t| filetime(le64(t, 0))));
                }
                src.read_at(g.mft + 3 * g.rec, &mut r)?;
                if crate::ntfs::fixup(&mut r, g.bps as usize) {
                    put("rec_f_label", attr(&r, 0x60).map(|a| String::from_utf16_lossy(&a.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())).filter(|s| !s.is_empty()));
                    put("rec_f_changed", attr(&r, 0x10).and_then(|a| a.get(8..16)).and_then(|t| filetime(le64(t, 0))));
                }
            }
        }
        "FAT32" | "FAT16" | "FAT12" => {
            let o = if fs == "FAT32" { 0x43 } else { 0x27 };
            put("rec_f_serial", Some(serial(le32(&b, o))));
            // The label Windows shows is the root folder's volume entry; the boot
            // sector's copy is often left at "NO NAME".
            let (root, made) = fat_root(src, start, &b, fs == "FAT32")?;
            put("rec_f_label", root.or_else(|| label(&b[o + 4..o + 15])));
            put("rec_f_formatted", made);
            put("rec_f_cluster", Some(binary(le16(&b, 0x0B) * b[0x0D] as u64)));
        }
        "exFAT" => {
            put("rec_f_formatted", exfat_made(src, start, &b)?);
            put("rec_f_serial", Some(serial(le32(&b, 0x64))));
            put("rec_f_cluster", Some(binary(1u64 << (b[0x6C] as u32 + b[0x6D] as u32).min(40))));
        }
        "LUKS" => {
            let text = |r: std::ops::Range<usize>| label(&b[r]);
            put("rec_f_version", Some(u16::from_be_bytes([b[6], b[7]]).to_string()));
            put("rec_f_uuid", text(168..208));
            // LUKS2 keeps the cipher in its JSON area; LUKS1 in the header.
            if b[7] == 1 {
                put("rec_f_cipher", text(8..40).zip(text(40..72)).map(|(c, m)| format!("{c}-{m}")));
            }
        }
        "squashfs" => {
            let comp = match le16(&b, 20) {
                1 => "gzip",
                2 => "lzma",
                3 => "lzo",
                4 => "xz",
                5 => "lz4",
                6 => "zstd",
                _ => "?",
            };
            put("rec_f_compression", Some(comp.into()));
            put("rec_f_block", Some(binary(le32(&b, 12))));
            put("rec_f_formatted", unix(le32(&b, 8)));
            put("rec_f_used", Some(sc_api::fmt_size(le64(&b, 40))));
        }
        "EROFS" => {
            let s = &b[1024..1024 + 128];
            put("rec_f_label", label(&s[64..80]));
            put("rec_f_uuid", Some(uuid(&s[48..64])));
            put("rec_f_block", Some(binary(1 << s[12].min(30))));
            put("rec_f_formatted", unix(le64(s, 24)));
        }
        "XFS" => {
            let be32 = |o: usize| u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) as u64;
            put("rec_f_label", label(&b[108..120]));
            put("rec_f_uuid", Some(uuid(&b[32..48])));
            put("rec_f_block", Some(binary(be32(4))));
        }
        "Btrfs" => {
            let mut s = vec![0u8; 4096];
            src.read_at(start + 0x10000, &mut s)?;
            if crate::disk::btrfs_header(&s).is_some() {
                put("rec_f_label", label(&s[0x12B..0x22B]));
                put("rec_f_uuid", Some(uuid(&s[0x20..0x30])));
                put("rec_f_block", Some(binary(le32(&s, 0x90))));
                put("rec_f_used", Some(sc_api::fmt_size(le64(&s, 0x78))));
            }
        }
        _ if fs.starts_with("ext") => {
            let s = &b[1024..2048];
            put("rec_f_label", label(&s[0x78..0x88]));
            put("rec_f_uuid", Some(uuid(&s[0x68..0x78])));
            put("rec_f_block", Some(binary(1024 << le32(s, 0x18).min(6))));
            put("rec_f_formatted", unix(le32(s, 0x108)));
            put("rec_f_mounted", unix(le32(s, 0x2C)));
            put("rec_f_written", unix(le32(s, 0x30)));
            put("rec_f_mount_at", label(&s[0x88..0xC8]));
        }
        _ => {}
    }
    Ok(v)
}

/// "2019-04-02 13:05" from a DOS date and time (local time, as stored).
fn dos(date: u64, time: u64) -> Option<String> {
    let (m, d) = ((date >> 5) & 15, date & 31);
    ((1..=12).contains(&m) && d >= 1).then(|| format!("{}-{m:02}-{d:02} {:02}:{:02}", 1980 + (date >> 9), time >> 11, (time >> 5) & 63))
}

/// A FAT root folder's volume entry, and when it was formatted: the earliest
/// time among the root's entries (a format makes the label, and Windows its
/// System Volume Information, then).
fn fat_root(src: &mut dyn ReadAt, start: u64, b: &[u8], fat32: bool) -> io::Result<(Option<String>, Option<String>)> {
    let bps = le16(b, 0x0B);
    let (reserved, fats, entries) = (le16(b, 0x0E), b[0x10] as u64, le16(b, 0x11));
    let per_fat = if fat32 { le32(b, 0x24) } else { le16(b, 0x16) };
    if bps == 0 || reserved == 0 || (!fat32 && entries == 0) {
        return Ok((None, None));
    }
    let mut at = start + (reserved + fats * per_fat) * bps;
    let len = if fat32 {
        // The root's first cluster: clusters count from 2 at the data area's start.
        let cs = bps * b[0x0D] as u64;
        at += le32(b, 0x2C).saturating_sub(2) * cs;
        cs
    } else {
        entries * 32
    };
    let mut d = vec![0u8; len.clamp(32, 64 << 10) as usize];
    src.read_at(at, &mut d)?;
    let (mut name, mut made) = (None, None::<String>);
    for e in d.as_chunks::<32>().0 {
        if e[0] == 0 {
            break;
        }
        // Deleted entries and long-name parts tell nothing of the volume.
        if e[0] == 0xE5 || e[11] & 0x0F == 0x0F {
            continue;
        }
        let when = if e[11] & 0x08 != 0 {
            name = name.or_else(|| label(&e[..11]));
            dos(le16(e, 24), le16(e, 22))
        } else {
            dos(le16(e, 16), le16(e, 14))
        };
        if when.is_some() && (made.is_none() || when < made) {
            made = when;
        }
    }
    Ok((name, made))
}

/// When an exFAT volume was formatted: the earliest creation time in its root.
fn exfat_made(src: &mut dyn ReadAt, start: u64, b: &[u8]) -> io::Result<Option<String>> {
    let (shift, cshift) = (b[0x6C].min(12) as u64, b[0x6D].min(25) as u64);
    let at = start + (le32(b, 0x58) << shift) + (le32(b, 0x60).saturating_sub(2) << (shift + cshift));
    let mut d = vec![0u8; (1usize << (shift + cshift)).min(64 << 10)];
    src.read_at(at, &mut d)?;
    let mut made: Option<String> = None;
    for e in d.as_chunks::<32>().0 {
        if e[0] == 0 {
            break;
        }
        if e[0] == 0x85 {
            let t = le32(e, 8);
            let when = dos(t >> 16, t & 0xFFFF);
            if when.is_some() && (made.is_none() || when < made) {
                made = when;
            }
        }
    }
    Ok(made)
}

/// The content of a record's first resident attribute of type `ty`.
fn attr(r: &[u8], ty: u64) -> Option<&[u8]> {
    let mut at = le16(r, 0x14) as usize;
    while at + 24 <= r.len() {
        let (t, len) = (le32(r, at), le32(r, at + 4) as usize);
        if t == 0xFFFF_FFFF || len < 24 || at + len > r.len() {
            return None;
        }
        if t == ty && r[at + 8] == 0 {
            let (n, o) = (le32(r, at + 0x10) as usize, le16(r, at + 0x14) as usize);
            return r.get(at + o..at + o + n);
        }
        at += len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_and_volume_facts() {
        let mut d = vec![0u8; 8192];
        let s = &mut d[1024..2048];
        s[0x18] = 2;
        s[0x78..0x7C].copy_from_slice(b"data");
        s[0x108..0x10C].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        let f = volume(&mut crate::disk::sectors(d), 0, "ext4").unwrap();
        assert!(f.contains(&("rec_f_label", "data".into())));
        assert!(f.contains(&("rec_f_block", "4 KiB".into())));
        assert!(f.iter().any(|x| x.0 == "rec_f_formatted" && x.1.contains("2023")));
        assert!(!f.iter().any(|x| x.0 == "rec_f_mounted"), "never mounted: no date");

        let mut d = vec![0u8; 8192];
        d[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        d[0x0D] = 8;
        d[0x43..0x47].copy_from_slice(&0x1234_ABCDu32.to_le_bytes());
        d[0x47..0x52].copy_from_slice(b"USB STICK  ");
        let f = volume(&mut crate::disk::sectors(d.clone()), 0, "FAT32").unwrap();
        assert_eq!(f, [("rec_f_serial", "1234-ABCD".into()), ("rec_f_label", "USB STICK".into()), ("rec_f_cluster", "4 KiB".into())]);

        d[0x1B8..0x1BC].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        d[510..512].copy_from_slice(&[0x55, 0xAA]);
        assert_eq!(disk(&mut crate::disk::sectors(d.clone())).unwrap(), [("rec_f_disk_sig", "DEADBEEF".into())]);
        d[512..520].copy_from_slice(b"EFI PART");
        d[512 + 0x38..512 + 0x48].copy_from_slice(&[0x78, 0x56, 0x34, 0x12, 0xBC, 0x9A, 0xF0, 0xDE, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(disk(&mut crate::disk::sectors(d)).unwrap(), [("rec_f_disk_guid", "12345678-9ABC-DEF0-0102-030405060708".into())]);
    }

    /// The earliest time in the root (the label's, a folder's), deleted entries aside.
    #[test]
    fn fat_and_exfat_formatted_dates() {
        let (date, time) = ((39u16 << 9) | (4 << 5) | 2, (13u16 << 11) | (5 << 5));
        let mut d = vec![0u8; 8192];
        d[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        d[0x0D] = 1;
        d[0x0E] = 1;
        d[0x10] = 2;
        d[0x11] = 16;
        d[0x16] = 1;
        let root = 3 * 512;
        let e = |d: &mut Vec<u8>, i: usize, name: &[u8; 11], attr: u8, at: usize, dt: (u16, u16)| {
            let o = root + i * 32;
            d[o..o + 11].copy_from_slice(name);
            d[o + 11] = attr;
            d[o + at..o + at + 2].copy_from_slice(&dt.1.to_le_bytes());
            d[o + at + 2..o + at + 4].copy_from_slice(&dt.0.to_le_bytes());
        };
        e(&mut d, 0, b"\xE5LDER   TXT", 0x20, 14, (date - 512, time));
        e(&mut d, 1, b"OLD DISK   ", 0x08, 22, (date, time));
        e(&mut d, 2, b"PHOTOS     ", 0x10, 14, (date + 512, time));
        let f = volume(&mut crate::disk::sectors(d), 0, "FAT16").unwrap();
        assert!(f.contains(&("rec_f_label", "OLD DISK".into())));
        assert!(f.contains(&("rec_f_formatted", "2019-04-02 13:05".into())));
        let mut d = vec![0u8; 8192];
        d[0x58] = 4;
        d[0x60] = 2;
        d[0x6C] = 9;
        d[4 * 512] = 0x85;
        d[4 * 512 + 8..4 * 512 + 12].copy_from_slice(&(((date as u32) << 16) | time as u32).to_le_bytes());
        let f = volume(&mut crate::disk::sectors(d), 0, "exFAT").unwrap();
        assert!(f.contains(&("rec_f_formatted", "2019-04-02 13:05".into())));
    }
}
