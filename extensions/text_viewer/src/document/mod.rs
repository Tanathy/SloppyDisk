//! Documents as pages: what a file is, is told by its content.

mod docx;
pub mod epub;
mod odt;
mod pdf;
mod rtf;

use crate::page::{Page, Picture};
use sc_base::zip::Archive;
use std::io::{Cursor, Read};

pub enum Document {
    Page(Page),
    Text(String),
}

/// What is said of a file that cannot be shown: a language key.
pub type Fault = &'static str;
pub const BAD: Fault = "text_bad";
pub const LOCKED: Fault = "text_locked";

/// Larger parts of a package are not read.
const MAX_PART: u64 = 128 << 20;
/// Pictures of a document, together.
const MAX_PICTURES: usize = 512 << 20;

/// Worth a closer look by `read`; the start of the file is enough.
pub fn looks(b: &[u8]) -> bool {
    b.starts_with(b"PK\x03\x04") || b.starts_with(b"{\\rtf") || b.starts_with(b"<?xml") || b[..b.len().min(1024)].windows(5).any(|w| w == b"%PDF-")
}

/// None: no document.
pub fn read(b: &[u8]) -> Option<Result<Document, Fault>> {
    if b.starts_with(b"{\\rtf") {
        return Some(rtf::read(b).map(Document::Page));
    }
    // Some programs write a few bytes in front of it.
    if sc_base::memfind::Finder::new(b"%PDF-").find_from(&b[..b.len().min(1024)], 0).is_some() {
        return Some(pdf::read(b).map(Document::Text));
    }
    if b.starts_with(b"<?xml") && b[..b.len().min(4096)].windows(23).any(|w| w == b"<office:document xmlns:" || w == b"office:document-content") {
        return Some(odt::flat(b).map(Document::Page));
    }
    if !b.starts_with(b"PK\x03\x04") {
        return None;
    }
    let mut z = Package::open(b)?;
    if z.has("word/document.xml") {
        return Some(docx::read(&mut z).map(Document::Page));
    }
    if z.has("META-INF/container.xml") {
        return Some(epub::read(&mut z).map(Document::Page));
    }
    let text = z.part("mimetype").is_some_and(|m| m.starts_with(b"application/vnd.oasis.opendocument.text"));
    text.then(|| odt::read(&mut z).map(Document::Page))
}

/// A zip file as the formats use it.
pub struct Package<'a> {
    zip: Archive<Cursor<&'a [u8]>>,
    /// Bytes of pictures taken out so far.
    taken: usize,
}

impl<'a> Package<'a> {
    fn open(b: &'a [u8]) -> Option<Self> {
        Some(Package { zip: Archive::new(Cursor::new(b)).ok()?, taken: 0 })
    }

    fn find(&self, name: &str) -> Option<usize> {
        let all = &self.zip.entries;
        all.iter().position(|e| e.name == name).or_else(|| all.iter().position(|e| e.name.eq_ignore_ascii_case(name)))
    }

    fn has(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    fn part(&mut self, name: &str) -> Option<Vec<u8>> {
        let i = self.find(name)?;
        let mut out = Vec::new();
        let none = |_, _, _: Box<dyn Read + '_>| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        self.zip.data(i, none).ok()?.take(MAX_PART).read_to_end(&mut out).ok()?;
        Some(out)
    }

    fn picture(&mut self, name: &str) -> Option<Picture> {
        if self.taken > MAX_PICTURES {
            return None;
        }
        let b = self.part(name)?;
        self.taken += b.len();
        Some(Picture::Bytes(b))
    }
}

/// `to` seen from the folder of `from`, both inside a package.
fn beside(from: &str, to: &str) -> String {
    let to = String::from_utf8_lossy(&crate::page::percent(to)).into_owned();
    if let Some(t) = to.strip_prefix('/') {
        return t.into();
    }
    let mut at: Vec<&str> = from.split('/').collect();
    at.pop();
    for p in to.split('/') {
        match p {
            ".." => drop(at.pop()),
            "." | "" => {}
            p => at.push(p),
        }
    }
    at.join("/")
}

/// A page being written: text with its look, paragraphs, lists.
#[derive(Default)]
struct Writer {
    page: Page,
    /// Tags open around the text.
    look: Vec<&'static str>,
    /// Lists open at each level.
    lists: Vec<&'static str>,
}

impl Writer {
    fn raw(&mut self, s: &str) {
        self.page.html.push_str(s);
    }

    /// Text in the tags of `look`.
    fn text(&mut self, s: &str, look: &[&'static str]) {
        if s.is_empty() {
            return;
        }
        if self.look != look {
            self.plain();
            look.iter().for_each(|t| self.page.html.push_str(&format!("<{t}>")));
            self.look = look.to_vec();
        }
        crate::markdown::escape(s, &mut self.page.html);
    }

    /// Ends the tags around the text.
    fn plain(&mut self) {
        while let Some(t) = self.look.pop() {
            self.page.html.push_str(&format!("</{t}>"));
        }
    }

    fn picture(&mut self, p: Option<Picture>, size: Option<(f32, f32)>) {
        let Some(p) = p else { return };
        self.plain();
        self.page.pictures.push(p);
        match size {
            Some((w, h)) => self.page.html.push_str(&format!("<img style=\"width:{w:.0}px;height:{h:.0}px\">")),
            None => self.page.html.push_str("<img>"),
        }
    }

    /// Goes to a list `depth` deep (0: none), and starts an item.
    fn item(&mut self, depth: usize, tag: &'static str) {
        while self.lists.len() > depth || self.lists.len() == depth && depth > 0 && self.lists[depth - 1] != tag {
            let t = self.lists.pop().unwrap_or("ul");
            self.raw(&format!("</li></{t}>"));
        }
        if depth == 0 {
            return;
        }
        if self.lists.len() == depth {
            self.raw("</li><li>");
        }
        while self.lists.len() < depth {
            self.raw(&format!("<{tag}><li>"));
            self.lists.push(tag);
        }
    }

    fn end(mut self) -> Page {
        self.plain();
        self.item(0, "ul");
        self.page
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_base::zip::{Meta, Writer as Zip};

    /// A zip of these files.
    pub fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = Zip::new(Cursor::new(Vec::new()));
        for (n, b) in files {
            z.add(&Meta { name: n, is_dir: false, modified: None, mode: 0o644, size: b.len() as u64 }, 5, &mut &b[..], None).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    pub fn page(b: &[u8]) -> Page {
        match read(b) {
            Some(Ok(Document::Page(p))) => p,
            Some(Ok(Document::Text(t))) => panic!("{t}"),
            Some(Err(e)) => panic!("{e}"),
            None => panic!("no document"),
        }
    }

    #[test]
    fn paths() {
        assert_eq!(beside("word/document.xml", "media/a%20b.png"), "word/media/a b.png");
        assert_eq!(beside("OEBPS/text/1.xhtml", "../img/./x.png"), "OEBPS/img/x.png");
        assert_eq!(beside("a/b", "/c/d"), "c/d");
    }

    #[test]
    fn other_files() {
        assert!(read(b"text").is_none());
        assert!(read(b"PK\x03\x04broken").is_none());
        assert!(read(&package(&[("a.txt", b"x")])).is_none());
    }

    /// `SC_DOCS=<list of files> SC_OUT=<folder>`: the text of each, for comparison.
    #[test]
    #[ignore]
    fn of_files() {
        let out = std::path::PathBuf::from(std::env::var("SC_OUT").unwrap());
        for (i, l) in std::fs::read_to_string(std::env::var("SC_DOCS").unwrap()).unwrap().lines().enumerate() {
            let Ok(b) = std::fs::read(l) else { continue };
            let t = std::time::Instant::now();
            let (text, pictures) = match read(&b) {
                Some(Ok(Document::Page(p))) => (p.html, p.pictures.len()),
                Some(Ok(Document::Text(t))) => (t, 0),
                Some(Err(e)) => (e.to_string(), 0),
                None => ("none".into(), 0),
            };
            println!("{i}\t{}\t{}\t{}\t{pictures}", t.elapsed().as_millis(), text.len(), b.len());
            std::fs::write(out.join(format!("{i}.txt")), text).unwrap();
        }
    }
}
