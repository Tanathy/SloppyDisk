//! One text and its edits; saved with the encoding and the line ends it came with.

use sc_base::encoding::{detect, Encoding};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Clone, PartialEq, Debug)]
pub struct Line {
    pub text: String,
    /// "\n", "\r\n", "\r", or none at the end of the text.
    pub end: &'static str,
}

pub struct Text {
    pub path: PathBuf,
    /// Shared with the thread that compares them.
    pub lines: Arc<Vec<Line>>,
    pub encoding: Encoding,
    mark: bool,
    stamp: (u64, Option<SystemTime>),
    /// Saving would not give back the same bytes.
    pub fixed: bool,
    /// Goes up with every edit and back with its undoing.
    pub state: usize,
    saved: usize,
}

fn stamp(p: &Path) -> io::Result<(u64, Option<SystemTime>)> {
    let m = std::fs::metadata(p)?;
    Ok((m.len(), m.modified().ok()))
}

fn split(s: &str) -> Vec<Line> {
    let (mut out, mut rest) = (Vec::new(), s);
    while let Some(i) = rest.find(['\n', '\r']) {
        let end = if rest[i..].starts_with("\r\n") { "\r\n" } else if rest[i..].starts_with('\n') { "\n" } else { "\r" };
        out.push(Line { text: rest[..i].into(), end });
        rest = &rest[i + end.len()..];
    }
    if !rest.is_empty() {
        out.push(Line { text: rest.into(), end: "" });
    }
    out
}

impl Text {
    /// None: not a text.
    pub fn load(path: &Path) -> io::Result<Option<Text>> {
        let stamp = stamp(path)?;
        let b = std::fs::read(path)?;
        let Some(encoding) = detect(&b) else { return Ok(None) };
        let s = encoding.read(&b);
        let mark = encoding.write("", true).is_some_and(|m| !m.is_empty() && b.starts_with(&m));
        let fixed = encoding.write(&s, mark).as_deref() != Some(&b[..]);
        Ok(Some(Text { path: path.into(), lines: Arc::new(split(&s)), encoding, mark, stamp, fixed, state: 0, saved: 0 }))
    }

    pub fn changed(&self) -> bool {
        self.state != self.saved
    }

    pub fn len(&self) -> u64 {
        self.stamp.0
    }

    /// The line end this text has most.
    pub fn end(&self) -> &'static str {
        let n = |e: &str| self.lines.iter().filter(|l| l.end == e).count();
        let own = if cfg!(windows) { "\r\n" } else { "\n" };
        ["\r\n", "\n", "\r"].into_iter().filter(|e| n(e) > 0).max_by_key(|e| n(e)).unwrap_or(own)
    }

    /// Puts `new` in place of `n` lines from `at`; what was there.
    pub fn replace(&mut self, at: usize, n: usize, new: Vec<Line>) -> Vec<Line> {
        Arc::make_mut(&mut self.lines).splice(at..at + n, new).collect()
    }

    /// Lines of another text with this one's ends; only the very last may have none.
    pub fn adopt(&self, lines: &[Line], at: usize, n: usize) -> Vec<Line> {
        let end = self.end();
        let last = at + n == self.lines.len();
        let k = lines.len();
        lines.iter().enumerate().map(|(i, l)| Line { text: l.text.clone(), end: if l.end.is_empty() && last && i + 1 == k { "" } else { end } }).collect()
    }

    /// Whether the file is still what was loaded.
    pub fn fresh(&self) -> bool {
        stamp(&self.path).is_ok_and(|s| s == self.stamp)
    }

    pub fn save(&mut self) -> io::Result<()> {
        let n = self.lines.len();
        // A line that got another behind it needs an end.
        let end = self.end();
        let s: String = self.lines.iter().enumerate().flat_map(|(i, l)| [l.text.as_str(), if l.end.is_empty() && i + 1 < n { end } else { l.end }]).collect();
        let b = self.encoding.write(&s, self.mark).ok_or_else(|| io::Error::other(sc_api::trf("fc_not_in", &[self.encoding.name()])))?;
        // First under another name: a full disk must not cost the file. Then into the file itself, which keeps its rights and streams.
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let part = self.path.with_file_name(format!("{name}.sc-part"));
        let put = |p: &Path| std::fs::File::create(p).and_then(|mut f| f.write_all(&b).and_then(|()| f.sync_all()));
        let first = put(&part);
        if first.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        first?;
        // A failure here leaves the whole new text in the other one.
        put(&self.path)?;
        let _ = std::fs::remove_file(&part);
        self.stamp = stamp(&self.path)?;
        self.saved = self.state;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, b: &[u8]) -> PathBuf {
        let p = std::env::temp_dir().join(format!("sc_cmp_{name}_{}", std::process::id()));
        std::fs::write(&p, b).unwrap();
        p
    }

    #[test]
    fn bytes_come_back() {
        for (k, b) in [&b"a\r\nb\nc\rd"[..], b"\xef\xbb\xbfx\n", b"\xff\xfea\0\r\0\n\0", b"", b"caf\xe9 t\xe9l\r\n", b"\n\n"].iter().enumerate() {
            let p = file(&format!("back{k}"), b);
            let mut t = Text::load(&p).unwrap().unwrap();
            assert!(!t.fixed);
            t.save().unwrap();
            assert_eq!(std::fs::read(&p).unwrap(), *b, "{k}");
            std::fs::remove_file(&p).unwrap();
        }
    }

    #[test]
    fn edits_keep_ends_and_encoding() {
        let p = file("edit", b"one\r\ntwo\r\nlast");
        let mut t = Text::load(&p).unwrap().unwrap();
        let new = t.adopt(&[Line { text: "new".into(), end: "\n" }, Line { text: "end".into(), end: "" }], 2, 1);
        assert_eq!(t.replace(2, 1, new), [Line { text: "last".into(), end: "" }]);
        let new = t.adopt(&[Line { text: "zero".into(), end: "" }], 0, 0);
        t.replace(0, 0, new);
        t.state = 2;
        assert!(t.changed() && t.fresh());
        t.save().unwrap();
        assert!(!t.changed() && t.fresh());
        assert_eq!(std::fs::read(&p).unwrap(), b"zero\r\none\r\ntwo\r\nnew\r\nend");
        std::fs::write(&p, b"other").unwrap();
        assert!(!t.fresh());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn what_cannot_be_written_back() {
        // Said to be UTF-8 by its mark, and is not.
        let p = file("lossy", b"\xef\xbb\xbfa\xffb");
        assert!(Text::load(&p).unwrap().unwrap().fixed);
        std::fs::write(&p, b"MZ\0\0\x01\x02\0\0\xff\xff").unwrap();
        assert!(Text::load(&p).unwrap().is_none());
        sc_net::testing::host();
        std::fs::write(&p, b"caf\xe9 t\xe9l\r\n").unwrap();
        let mut t = Text::load(&p).unwrap().unwrap();
        t.replace(0, 1, vec![Line { text: "漢".into(), end: "" }]);
        assert!(t.save().is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"caf\xe9 t\xe9l\r\n");
        std::fs::remove_file(&p).unwrap();
    }
}
