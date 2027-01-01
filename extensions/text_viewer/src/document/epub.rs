//! Electronic books: the chapters in reading order, as one page.

use super::{beside, Fault, Package, BAD, LOCKED};
use crate::encoding;
use crate::page::{clean, Page};
use sc_base::xml::{tree, Node};
use std::collections::HashMap;

/// The address of the top of a chapter; `name`: its file, without the folder.
pub fn chapter(name: &str) -> String {
    format!("file:{}", name.rsplit('/').next().unwrap_or(""))
}

pub fn read(z: &mut Package) -> Result<Page, Fault> {
    let root = tree(&z.part("META-INF/container.xml").ok_or(BAD)?).map_err(|_| BAD)?;
    let mut opf = None;
    root.each(&mut |n| {
        if n.name == "rootfile" && opf.is_none() {
            opf = n.attr("full-path").map(str::to_string);
        }
    });
    let opf = opf.ok_or(BAD)?;
    let book = tree(&z.part(&opf).ok_or(BAD)?).map_err(|_| BAD)?;
    let items: HashMap<&str, &Node> = book.kid("manifest").into_iter().flat_map(|m| m.all("item")).filter_map(|i| Some((i.attr("id")?, i))).collect();
    let chapters: Vec<String> = book.kid("spine").into_iter().flat_map(|s| s.all("itemref")).filter_map(|r| items.get(r.attr("idref")?)?.attr("href")).map(|h| beside(&opf, h)).collect();
    // Bought books have their chapters encrypted; fonts alone may be, too.
    let sealed = z.part("META-INF/encryption.xml").map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    if chapters.iter().any(|c| sealed.contains(&format!("\"{c}\""))) {
        return Err(LOCKED);
    }
    let mut out = Page::default();
    for c in &chapters {
        let Some(b) = z.part(c) else { continue };
        let text = encoding::detect(&b).unwrap_or(encoding::Encoding::Utf8).decode(&b);
        // `<title/>` is the end of it in XML, but not in HTML.
        let body = text.find("<body").map_or(&text[..], |i| &text[i..]);
        let p = clean(body, &mut |src| z.picture(&beside(c, src.split('#').next().unwrap_or(""))));
        out.html.push_str("<div id=\"");
        crate::markdown::escape(&chapter(c), &mut out.html);
        out.html.push_str(&format!("\">{}</div>\n", p.html));
        out.pictures.extend(p.pictures);
    }
    if out.html.is_empty() { Err(BAD) } else { Ok(out) }
}

#[cfg(test)]
mod tests {
    use crate::document::tests::{package, page};
    use crate::document::{read, LOCKED};
    use crate::page::Picture;

    #[test]
    fn a_book() {
        let mut files: Vec<(&str, &[u8])> = vec![
            ("mimetype", b"application/epub+zip"),
            ("META-INF/container.xml", b"<container><rootfiles><rootfile full-path=\"O/b.opf\"/></rootfiles></container>"),
            ("O/b.opf", b"<package><manifest><item id='b' href='t/2.xhtml'/><item id='a' href='t/1.xhtml'/></manifest><spine><itemref idref='a'/><itemref idref='b'/></spine></package>"),
            ("O/t/1.xhtml", "<?xml version='1.0'?><html><head><title/></head><body><h1>Egy</h1><img src='../i/a.png'/></body></html>".as_bytes()),
            ("O/t/2.xhtml", "<html><body class='x'><p>K\u{e9}t&nbsp;</p></body></html>".as_bytes()),
            ("O/i/a.png", b"PIC"),
        ];
        let p = page(&package(&files));
        assert_eq!(p.html, "<div id=\"file:1.xhtml\"><h1>Egy</h1><img alt=\"\"></div>\n<div id=\"file:2.xhtml\"><p>K\u{e9}t\u{a0}</p></div>\n");
        assert_eq!(p.pictures, [Picture::Bytes(b"PIC".to_vec())]);
        files.push(("META-INF/encryption.xml", b"<encryption><CipherReference URI=\"O/t/1.xhtml\"/></encryption>"));
        assert!(matches!(read(&package(&files)), Some(Err(LOCKED))));
    }
}
