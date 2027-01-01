//! Checksum files: `name CRC` lines of .sfv, `sum *name` and `SHA256 (name) = sum` of the others.

use crate::sums::Kind;
use sc_base::encoding::detect;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub name: String,
    /// Lowercase hex.
    pub sum: String,
    pub kind: Kind,
}

/// The kind a list's name tells: "a.sha256", "SHA256SUMS".
pub fn kind_of(file: &Path) -> Option<Kind> {
    let name = file.file_name()?.to_string_lossy().to_lowercase();
    let ext = name.rsplit_once('.').map_or("", |e| e.1);
    Kind::ALL.into_iter().find(|k| ext == k.ext() || name.trim_end_matches(".txt").ends_with(&format!("{}sums", k.ext())))
}

fn hex(s: &str) -> Option<Kind> {
    Kind::ALL.into_iter().find(|k| s.len() == k.digits()).filter(|_| s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// How names with a backslash or a line end are written in the `sum *name` form.
fn unescaped(s: &str) -> String {
    let (mut out, mut it) = (String::new(), s.chars());
    while let Some(c) = it.next() {
        out.push(match c {
            '\\' => match it.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some(c) => c,
                None => '\\',
            },
            c => c,
        });
    }
    out
}

fn line(l: &str) -> Option<Line> {
    let l = l.trim_end();
    if l.is_empty() || l.starts_with([';', '#']) {
        return None;
    }
    let made = |name: &str, sum: &str, kind| Some(Line { name: name.into(), sum: sum.to_lowercase(), kind });
    if let Some((head, sum)) = l.rsplit_once(") = ") {
        if let (Some((_, name)), Some(k)) = (head.split_once(" ("), hex(sum)) {
            return made(name, sum, k);
        }
    }
    let (escaped, body) = l.strip_prefix('\\').map_or((false, l), |b| (true, b));
    if let Some((sum, name)) = body.split_once([' ', '\t']) {
        if let Some(k) = hex(sum).filter(|k| *k != Kind::Crc32) {
            let name = name.trim_start().trim_start_matches('*');
            return made(&if escaped { unescaped(name) } else { name.into() }, sum, k);
        }
    }
    let (name, sum) = l.rsplit_once([' ', '\t'])?;
    hex(sum).filter(|k| *k == Kind::Crc32).and_then(|k| made(name.trim_end(), sum, k))
}

pub fn read(b: &[u8]) -> Vec<Line> {
    detect(b).map(|e| e.read(b)).unwrap_or_default().lines().filter_map(line).collect()
}

pub fn write(lines: &[Line]) -> String {
    let end = if cfg!(windows) { "\r\n" } else { "\n" };
    lines
        .iter()
        .map(|l| match l.kind {
            Kind::Crc32 => format!("{} {}{end}", l.name, l.sum.to_uppercase()),
            _ if l.name.contains(['\\', '\n', '\r']) => format!("\\{} *{}{end}", l.sum, l.name.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r")),
            _ => format!("{} *{}{end}", l.sum, l.name),
        })
        .collect()
}

/// Where a list in folder `dir` says its file is.
pub fn place(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    // Written on Windows, read elsewhere.
    if !cfg!(windows) && name.contains('\\') && !p.exists() { dir.join(name.replace('\\', "/")) } else { p }
}

/// The lists among `files`, and for other files the one made for each alone.
pub fn lists_for(files: &[PathBuf]) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for f in files.iter().filter(|f| f.is_file()) {
        let found = if kind_of(f).is_some() { Some(f.clone()) } else { Kind::ALL.into_iter().map(|k| PathBuf::from(format!("{}.{}", f.display(), k.ext()))).find(|p| p.is_file()) };
        v.extend(found.filter(|f| !v.contains(f)));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_is_read() {
        let md5 = "d41d8cd98f00b204e9800998ecf8427e";
        let text = format!("; made by hand\r\nmy file.txt  0A1b2C3d\r\n{md5} *sub/a b.bin\r\n{md5}  plain\r\nMD5 (odd) name) = {}\r\n\\{md5}  a\\\\b\\nc\r\nno sum here\r\n\r\n", md5.to_uppercase());
        let l = read(text.as_bytes());
        let got: Vec<(&str, &str)> = l.iter().map(|l| (l.name.as_str(), l.sum.as_str())).collect();
        assert_eq!(got, [("my file.txt", "0a1b2c3d"), ("sub/a b.bin", md5), ("plain", md5), ("odd) name", md5), ("a\\b\nc", md5)]);
        assert_eq!(read(write(&l).as_bytes()), l);
    }

    #[test]
    fn lists_by_name() {
        let k = |s: &str| kind_of(Path::new(s));
        assert_eq!([k("a.zip.SFV"), k("a.sha1"), k("SHA256SUMS"), k("sha512sums.txt"), k("a.txt"), k("md5")], [Some(Kind::Crc32), Some(Kind::Sha1), Some(Kind::Sha256), Some(Kind::Sha512), None, None]);
    }
}
