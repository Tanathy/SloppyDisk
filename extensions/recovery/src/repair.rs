//! Saved finds made usable when they are damaged: a cut-short JPEG is closed,
//! a ZIP family file gets a new central directory from its whole entries, a
//! SQLite database is cut to its whole pages and its rows are written out as text.

use std::io::{self, Read, Seek, Write};
use std::path::Path;

/// A cut-short JPEG gets its end marker: viewers then show the part that is
/// there instead of refusing the file.
pub fn close_jpeg(to: &Path, w: &mut io::BufWriter<std::fs::File>) -> io::Result<()> {
    let ext = to.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    if ext != "jpg" && ext != "jpeg" {
        return Ok(());
    }
    w.flush()?;
    let mut f = std::fs::File::open(to)?;
    let len = f.metadata()?.len();
    let mut end = [0u8; 2];
    if len >= 2 {
        f.seek(io::SeekFrom::End(-2))?;
        f.read_exact(&mut end)?;
    }
    if end != [0xFF, 0xD9] {
        w.write_all(&[0xFF, 0xD9])?;
    }
    Ok(())
}

/// A damaged SQLite database. One whose tail is missing is cut to whole pages, and the
/// header's page count made to match. SQLite trusts that count only while the
/// "version valid for" field equals the change counter, so both are set; then
/// the tables on the pages kept open, only those that reached the lost tail fail.
pub fn fix_sqlite(to: &Path) -> io::Result<()> {
    let ext = to.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    if !matches!(ext.as_str(), "sqlite" | "sqlite3" | "db" | "db3") {
        return Ok(());
    }
    let mut f = std::fs::File::options().read(true).write(true).open(to)?;
    let len = f.metadata()?.len();
    let mut h = [0u8; 100];
    if len < 100 || f.read_exact(&mut h).is_err() || &h[..16] != b"SQLite format 3\0" {
        return Ok(());
    }
    let ps = match u16::from_be_bytes([h[16], h[17]]) as u64 {
        1 => 65536,
        n if n.is_power_of_two() && n >= 512 => n,
        _ => return Ok(()),
    };
    let pages = len / ps;
    if pages == 0 {
        return Ok(());
    }
    if len % ps != 0 || u32::from_be_bytes(h[28..32].try_into().unwrap()) as u64 != pages {
        f.set_len(pages * ps)?;
        h[28..32].copy_from_slice(&(pages as u32).to_be_bytes());
        h.copy_within(24..28, 92);
        f.seek(io::SeekFrom::Start(0))?;
        f.write_all(&h)?;
    }
    // A table whose inner pages are lost is unreadable to SQLite, while its
    // leaf pages with the rows may all be here: they go to a text file.
    if pages * ps <= 1 << 30 {
        let mut db = vec![0u8; (pages * ps) as usize];
        f.seek(io::SeekFrom::Start(0))?;
        f.read_exact(&mut db)?;
        let usable = ps as usize - h[20] as usize;
        let mut name = to.as_os_str().to_owned();
        name.push(".rows.txt");
        std::fs::write(name, sqlite_rows(&db, ps as usize, usable))?;
    }
    Ok(())
}

/// SQLite varint: big-endian 7-bit groups, the 9th byte whole.
fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..9 {
        let x = *b.get(*at)?;
        *at += 1;
        if i == 8 {
            return Some(v << 8 | x as u64);
        }
        v = v << 7 | (x & 0x7F) as u64;
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// Every row on the table leaf pages, one per line: page, rowid, then the
/// values tab-separated. A value that runs on an overflow page is left out.
fn sqlite_rows(db: &[u8], ps: usize, usable: usize) -> String {
    let mut out = String::new();
    let (max_local, min_local) = (usable - 35, (usable - 12) * 32 / 255 - 23);
    for (n, page) in db.chunks_exact(ps).enumerate() {
        let hd = if n == 0 { 100 } else { 0 };
        if page[hd] != 0x0D {
            continue;
        }
        let cells = u16::from_be_bytes([page[hd + 3], page[hd + 4]]) as usize;
        for c in 0..cells.min((ps - hd - 8) / 2) {
            let p = hd + 8 + c * 2;
            let mut at = u16::from_be_bytes([page[p], page[p + 1]]) as usize;
            let (Some(len), Some(rowid)) = (varint(page, &mut at), varint(page, &mut at)) else { continue };
            let len = len as usize;
            let local = if len <= max_local {
                len
            } else {
                let k = min_local + (len - min_local) % (usable - 4);
                if k <= max_local { k } else { min_local }
            };
            let Some(rec) = page.get(at..(at + local).min(page.len())) else { continue };
            let mut hp = 0;
            let Some(hlen) = varint(rec, &mut hp) else { continue };
            let mut body = hlen as usize;
            let mut line = format!("{}\t{}", n + 1, rowid as i64);
            while hp < (hlen as usize).min(rec.len()) {
                let Some(t) = varint(rec, &mut hp) else { break };
                let size = match t {
                    0 | 8 | 9 => 0,
                    1..=4 => t as usize,
                    5 => 6,
                    6 | 7 => 8,
                    12.. => (t as usize - 12) / 2,
                    _ => break,
                };
                let Some(v) = rec.get(body..body + size) else { break };
                body += size;
                line.push('\t');
                match t {
                    0 => line.push_str("NULL"),
                    8 | 9 => line.push_str(if t == 8 { "0" } else { "1" }),
                    7 => line.push_str(&f64::from_be_bytes(v.try_into().unwrap()).to_string()),
                    1..=6 => {
                        let x = v.iter().fold(if v[0] & 0x80 != 0 { -1i64 } else { 0 }, |a, &b| a << 8 | b as i64);
                        line.push_str(&x.to_string());
                    }
                    _ if t % 2 == 1 => line.extend(String::from_utf8_lossy(v).chars().map(|ch| if ch == '\t' || ch == '\n' || ch == '\r' { ' ' } else { ch })),
                    _ => line.extend(v.iter().map(|b| format!("{b:02x}"))),
                }
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn u16le(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn u32le(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}

/// A damaged ZIP (and so DOCX, XLSX, ODT, EPUB, JAR...) without a usable
/// central directory gets a new one, built from the local headers that are
/// whole: the cut-off tail is dropped, every entry before it opens again.
/// Entries with a data descriptor end at the descriptor's signature.
pub fn fix_zip(to: &Path) -> io::Result<()> {
    let mut b = Vec::new();
    {
        let mut f = std::fs::File::open(to)?;
        if f.metadata()?.len() > 1 << 30 {
            return Ok(());
        }
        f.read_to_end(&mut b)?;
    }
    if !b.starts_with(b"PK\x03\x04") {
        return Ok(());
    }
    let (mut at, mut cd, mut n) = (0usize, Vec::new(), 0u64);
    while b.get(at..at + 4) == Some(b"PK\x03\x04") && at + 30 <= b.len() {
        let h = &b[at..at + 30];
        let (flags, nlen, elen) = (u16le(h, 6), u16le(h, 26) as usize, u16le(h, 28) as usize);
        let data = at + 30 + nlen + elen;
        if data > b.len() {
            break;
        }
        let (mut crc, mut csize, mut usize_) = (u32le(h, 14), u32le(h, 18), u32le(h, 22));
        let end = if flags & 8 != 0 {
            let Some(d) = b[data..].windows(4).position(|w| w == b"PK\x07\x08").map(|d| data + d) else { break };
            if d + 16 > b.len() {
                break;
            }
            (crc, csize, usize_) = (u32le(&b, d + 4), u32le(&b, d + 8), u32le(&b, d + 12));
            if d - data != csize as usize {
                break;
            }
            d + 16
        } else {
            data + csize as usize
        };
        if end > b.len() || csize == 0xFFFF_FFFF {
            break;
        }
        let mut e = b"PK\x01\x02\x14\x00".to_vec();
        e.extend_from_slice(&h[4..14]);
        e.extend_from_slice(&(crc as u32).to_le_bytes());
        e.extend_from_slice(&(csize as u32).to_le_bytes());
        e.extend_from_slice(&(usize_ as u32).to_le_bytes());
        e.extend_from_slice(&(nlen as u16).to_le_bytes());
        e.extend_from_slice(&[0; 12]);
        e.extend_from_slice(&(at as u32).to_le_bytes());
        e.extend_from_slice(&b[at + 30..at + 30 + nlen]);
        cd.extend_from_slice(&e);
        n += 1;
        at = end;
    }
    // A whole archive keeps its own directory.
    if n == 0 || (b.get(at..at + 4) == Some(b"PK\x01\x02") && b.windows(4).any(|w| w == b"PK\x05\x06")) || at > u32::MAX as usize {
        return Ok(());
    }
    b.truncate(at);
    let mut end = b"PK\x05\x06\x00\x00\x00\x00".to_vec();
    end.extend_from_slice(&(n as u16).to_le_bytes());
    end.extend_from_slice(&(n as u16).to_le_bytes());
    end.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    end.extend_from_slice(&(at as u32).to_le_bytes());
    end.extend_from_slice(&[0, 0]);
    b.extend_from_slice(&cd);
    b.extend_from_slice(&end);
    std::fs::write(to, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG without its end gets one (once); a ZIP cut inside its second entry
    /// keeps the first, with a directory that names it.
    #[test]
    fn cut_files_closed_and_zips_get_a_directory() {
        let dir = std::env::temp_dir().join(format!("sc_rec_repair_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jpg = dir.join("a.jpg");
        for (body, want) in [(&b"\xFF\xD8\xFF\xE0abc"[..], &b"\xFF\xD8\xFF\xE0abc\xFF\xD9"[..]), (b"\xFF\xD8\xFF\xD9", b"\xFF\xD8\xFF\xD9")] {
            let mut w = io::BufWriter::new(std::fs::File::create(&jpg).unwrap());
            w.write_all(body).unwrap();
            close_jpeg(&jpg, &mut w).unwrap();
            drop(w);
            assert_eq!(std::fs::read(&jpg).unwrap(), want);
        }
        let local = |name: &[u8], data: &[u8]| [&b"PK\x03\x04\x14\x00\x00\x00\x00\x00"[..], &[0; 4], &(data.len() as u32).to_le_bytes(), &(data.len() as u32).to_le_bytes(), &(data.len() as u32).to_le_bytes(), &(name.len() as u16).to_le_bytes(), &[0, 0], name, data].concat();
        let whole = local(b"one.txt", b"hello");
        let cut = [whole.clone(), local(b"two.txt", &[7; 100])[..60].to_vec()].concat();
        let zip = dir.join("b.zip");
        std::fs::write(&zip, &cut).unwrap();
        fix_zip(&zip).unwrap();
        let b = std::fs::read(&zip).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(b.starts_with(&whole));
        let cd = &b[whole.len()..];
        assert!(cd.starts_with(b"PK\x01\x02") && cd.windows(7).any(|w| w == b"one.txt") && !cd.windows(7).any(|w| w == b"two.txt"));
        let end = &b[b.len() - 22..];
        assert_eq!((&end[..4], end[10]), (&b"PK\x05\x06"[..], 1), "one entry");
    }

    #[test]
    fn cut_sqlite_trimmed_to_whole_pages() {
        let dir = std::env::temp_dir().join(format!("sc_rec_sqlite_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("a.db");
        let mut b = vec![0u8; 512 * 3 + 100];
        b[..16].copy_from_slice(b"SQLite format 3\0");
        b[16..18].copy_from_slice(&512u16.to_be_bytes());
        b[24..28].copy_from_slice(&9u32.to_be_bytes());
        b[28..32].copy_from_slice(&5u32.to_be_bytes());
        std::fs::write(&db, &b).unwrap();
        fix_sqlite(&db).unwrap();
        let r = std::fs::read(&db).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(r.len(), 512 * 3);
        assert_eq!((&r[28..32], &r[92..96]), (&3u32.to_be_bytes()[..], &9u32.to_be_bytes()[..]));
    }

    #[test]
    fn sqlite_rows_written_out() {
        let dir = std::env::temp_dir().join(format!("sc_rec_rows_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("app.db");
        let mut b = vec![0u8; 1024];
        b[..16].copy_from_slice(b"SQLite format 3\0");
        b[16..18].copy_from_slice(&512u16.to_be_bytes());
        b[28..32].copy_from_slice(&2u32.to_be_bytes());
        // Page 2: a table leaf, one cell (rowid 5: 'hi', 42) at its end.
        let cell = [6u8, 5, 3, 17, 1, b'h', b'i', 42];
        let p = 512;
        b[p] = 0x0D;
        b[p + 3..p + 5].copy_from_slice(&1u16.to_be_bytes());
        let at = 1024 - cell.len();
        b[p + 8..p + 10].copy_from_slice(&((at - p) as u16).to_be_bytes());
        b[at..].copy_from_slice(&cell);
        std::fs::write(&db, &b).unwrap();
        fix_sqlite(&db).unwrap();
        let rows = std::fs::read_to_string(dir.join("app.db.rows.txt")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(rows, "2\t5\thi\t42\n");
    }
}
