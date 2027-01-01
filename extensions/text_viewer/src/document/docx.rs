//! Word documents (Office Open XML): text, headings, lists, tables, links, pictures, footnotes.

use super::{beside, Fault, Package, Writer, BAD};
use crate::page::Page;
use sc_base::xml::{tree, walk, Attrs, Node, Tag};
use std::collections::HashMap;

const MAIN: &str = "word/document.xml";

#[derive(Clone, Default)]
struct Style {
    based: Option<String>,
    /// 1..=6
    heading: Option<u8>,
    list: Option<(u32, usize)>,
    look: Look,
}

#[derive(Clone, Copy, Default)]
struct Look {
    bold: Option<bool>,
    italic: Option<bool>,
    strike: Option<bool>,
    under: Option<bool>,
    hidden: bool,
    /// Above the line, below it.
    shift: Option<&'static str>,
}

impl Look {
    fn read(&mut self, n: &str, a: &Attrs) {
        let on = !matches!(a.get("val").as_deref(), Some("0" | "false" | "none" | "off"));
        match n {
            "b" => self.bold = Some(on),
            "i" => self.italic = Some(on),
            "strike" | "dstrike" => self.strike = Some(on),
            "u" => self.under = Some(on),
            "vanish" => self.hidden = on,
            "vertAlign" => {
                self.shift = match a.get("val").as_deref() {
                    Some("superscript") => Some("sup"),
                    Some("subscript") => Some("sub"),
                    _ => None,
                }
            }
            _ => {}
        }
    }

    /// What it leaves open is taken from `o`.
    fn over(self, o: Look) -> Look {
        Look { bold: self.bold.or(o.bold), italic: self.italic.or(o.italic), strike: self.strike.or(o.strike), under: self.under.or(o.under), hidden: self.hidden, shift: self.shift }
    }

    fn tags(&self, heading: bool) -> Vec<&'static str> {
        let on = [(self.bold == Some(true) && !heading, "b"), (self.italic == Some(true), "i"), (self.under == Some(true), "u"), (self.strike == Some(true), "s")];
        on.iter().filter(|x| x.0).map(|x| x.1).chain(self.shift).collect()
    }
}

/// Relationship ids to their targets in the package, or on the web.
fn links(z: &mut Package, of: &str) -> HashMap<String, String> {
    let (dir, name) = of.rsplit_once('/').unwrap_or(("", of));
    let mut out = HashMap::new();
    let Some(b) = z.part(&format!("{dir}/_rels/{name}.rels")) else { return out };
    let _ = walk(&b, |t| {
        if let Tag::Open("Relationship", a) = t {
            if let (Some(id), Some(to)) = (a.get("Id"), a.get("Target")) {
                let outside = a.get("TargetMode").is_some_and(|m| m == "External");
                out.insert(id, if outside { to } else { beside(of, &to) });
            }
        }
        Ok(())
    });
    out
}

fn styles(b: &[u8]) -> HashMap<String, Style> {
    let mut all = HashMap::new();
    let (mut id, mut s) = (String::new(), Style::default());
    let _ = walk(b, |t| {
        match t {
            Tag::Open("style", a) => (id, s) = (a.get("styleId").unwrap_or_default(), Style::default()),
            Tag::Close("style") => drop(all.insert(std::mem::take(&mut id), std::mem::take(&mut s))),
            Tag::Open("name", a) => {
                let name = a.get("val").unwrap_or_default().to_lowercase();
                s.heading = if name == "title" { Some(1) } else { name.strip_prefix("heading ").and_then(|n| n.parse().ok()).map(|n: u8| n.clamp(1, 6)) };
            }
            Tag::Open("outlineLvl", a) => s.heading = s.heading.or(a.num::<u8>("val").filter(|n| *n < 9).map(|n| (n + 1).min(6))),
            Tag::Open("basedOn", a) => s.based = a.get("val"),
            Tag::Open("numId", a) => s.list = Some((a.num("val").unwrap_or(0), s.list.map_or(0, |l| l.1))),
            Tag::Open("ilvl", a) => s.list = Some((s.list.map_or(0, |l| l.0), a.num("val").unwrap_or(0))),
            Tag::Open(n, a) => s.look.read(n, a),
            _ => {}
        }
        Ok(())
    });
    // What a style leaves open comes from the one it is based on.
    let ids: Vec<String> = all.keys().cloned().collect();
    for id in ids {
        let (mut s, mut steps) = (all[&id].clone(), 0);
        while let Some(b) = s.based.take().and_then(|b| all.get(&b)).filter(|_| steps < 20) {
            s = Style { based: b.based.clone(), heading: s.heading.or(b.heading), list: s.list.or(b.list), look: s.look.over(b.look) };
            steps += 1;
        }
        all.insert(id, s);
    }
    all
}

/// Which levels of which lists are numbered.
fn lists(b: &[u8]) -> HashMap<(u32, usize), bool> {
    let Ok(root) = tree(b) else { return HashMap::new() };
    let num = |n: &Node, a: &str| n.attr(a).and_then(|v| v.parse::<u32>().ok());
    let mut out = HashMap::new();
    for n in root.all("num") {
        let Some(of) = n.kid("abstractNumId").and_then(|k| num(k, "val")) else { continue };
        for a in root.all("abstractNum").filter(|a| num(a, "abstractNumId") == Some(of)) {
            for l in a.all("lvl") {
                let kind = l.kid("numFmt").and_then(|k| k.attr("val")).unwrap_or("");
                out.insert((num(n, "numId").unwrap_or(0), num(l, "ilvl").unwrap_or(0) as usize), !matches!(kind, "bullet" | "none"));
            }
        }
    }
    out
}

#[derive(Default)]
struct Paragraph {
    style: Style,
    list: Option<(u32, usize)>,
    align: Option<&'static str>,
    /// Its tag was written.
    open: bool,
}

struct Reader<'z, 'b> {
    z: &'z mut Package<'b>,
    styles: HashMap<String, Style>,
    lists: HashMap<(u32, usize), bool>,
    links: HashMap<String, String>,
    w: Writer,
    /// More than one: text boxes stand in a paragraph.
    at: Vec<Paragraph>,
    run: Look,
    /// Tables around the text: a list does not go on into a cell.
    tables: Vec<Vec<&'static str>>,
    size: Option<(f32, f32)>,
    notes: Vec<String>,
}

pub fn read(z: &mut Package) -> Result<Page, Fault> {
    let b = z.part(MAIN).ok_or(BAD)?;
    let part = |z: &mut Package, n: &str| z.part(n).unwrap_or_default();
    let (styles, lists, links) = (styles(&part(z, "word/styles.xml")), lists(&part(z, "word/numbering.xml")), links(z, MAIN));
    let mut r = Reader { z, styles, lists, links, w: Writer::default(), at: Vec::new(), run: Look::default(), tables: Vec::new(), size: None, notes: Vec::new() };
    r.walk(&b, None)?;
    r.w.item(0, "ul");
    r.foot()?;
    Ok(r.w.end())
}

impl Reader<'_, '_> {
    /// `only`: the footnote whose text is wanted.
    fn walk(&mut self, b: &[u8], only: Option<&str>) -> Result<(), Fault> {
        let (mut text, mut props, mut run_props, mut skip) = (false, false, false, 0);
        let mut inside = only.is_none();
        walk(b, |t| {
            match t {
                Tag::Open("footnote", a) => inside = a.get("id").as_deref() == only,
                _ if !inside => {}
                // The same again, for older programs; and what was changed away.
                Tag::Open("Fallback" | "pPrChange" | "rPrChange" | "moveFrom", _) => skip += 1,
                Tag::Close("Fallback" | "pPrChange" | "rPrChange" | "moveFrom") => skip -= 1,
                _ if skip > 0 => {}
                Tag::Open(n, a) => match n {
                    "p" => {
                        self.close();
                        self.at.push(Paragraph::default());
                    }
                    "pPr" => props = true,
                    "rPr" => run_props = true,
                    "r" => self.run = Look::default(),
                    "t" => text = true,
                    "pStyle" => {
                        if let (Some(p), Some(s)) = (self.at.last_mut(), a.get("val").and_then(|s| self.styles.get(&s))) {
                            p.style = s.clone();
                            p.list = p.list.or(s.list);
                        }
                    }
                    "ilvl" | "numId" if props => {
                        if let Some(p) = self.at.last_mut() {
                            let (id, level) = p.list.unwrap_or_default();
                            p.list = Some(if n == "numId" { (a.num("val").unwrap_or(0), level) } else { (id, a.num("val").unwrap_or(0)) });
                        }
                    }
                    "outlineLvl" if props => {
                        if let Some(p) = self.at.last_mut() {
                            p.style.heading = a.num::<u8>("val").filter(|n| *n < 9).map(|n| (n + 1).min(6));
                        }
                    }
                    "jc" if props => {
                        if let Some(p) = self.at.last_mut() {
                            p.align = match a.get("val").as_deref() {
                                Some("center") => Some("center"),
                                Some("right" | "end") => Some("right"),
                                _ => None,
                            };
                        }
                    }
                    "rStyle" => {
                        if let Some(s) = a.get("val").and_then(|s| self.styles.get(&s)) {
                            self.run = self.run.over(s.look);
                        }
                    }
                    // Those of the paragraph mark (in `pPr`) are not for the text.
                    _ if run_props && !props => self.run.read(n, a),
                    "tab" if !props => self.text("\u{2003}"),
                    "br" | "cr" => {
                        self.open();
                        self.w.raw("<br>");
                    }
                    "noBreakHyphen" => self.text("\u{2011}"),
                    "sym" => {
                        // Symbol fonts have their characters in the private area.
                        let c = a.get("char").and_then(|c| u32::from_str_radix(&c, 16).ok()).and_then(char::from_u32);
                        self.text(&c.filter(|c| !('\u{e000}'..='\u{f8ff}').contains(c)).unwrap_or('•').to_string());
                    }
                    "hyperlink" => {
                        let to = a.get("id").and_then(|i| self.links.get(&i).cloned()).or_else(|| a.get("anchor").map(|a| format!("#{a}")));
                        self.open();
                        self.w.plain();
                        self.w.raw("<a href=\"");
                        crate::markdown::escape(&to.unwrap_or_default(), &mut self.w.page.html);
                        self.w.raw("\">");
                    }
                    "bookmarkStart" => {
                        if let Some(n) = a.get("name").filter(|n| n != "_GoBack") {
                            self.open();
                            self.w.plain();
                            self.w.raw("<a id=\"");
                            crate::markdown::escape(&n, &mut self.w.page.html);
                            self.w.raw("\"></a>");
                        }
                    }
                    "extent" => self.size = a.num::<f32>("cx").zip(a.num::<f32>("cy")).map(|(w, h)| (w / 9525.0, h / 9525.0)),
                    "blip" | "imagedata" => {
                        let name = a.get("embed").or_else(|| a.get("id")).and_then(|i| self.links.get(&i).cloned());
                        let p = name.and_then(|n| self.z.picture(&n));
                        self.open();
                        let size = self.size.take();
                        self.w.picture(p, size);
                    }
                    "footnoteReference" => {
                        self.notes.push(a.get("id").unwrap_or_default());
                        let n = self.notes.len();
                        self.open();
                        self.w.plain();
                        self.w.raw(&format!("<sup><a href=\"#fn-{n}\" id=\"fnref-{n}\">{n}</a></sup>"));
                    }
                    "tbl" => {
                        self.close();
                        self.w.plain();
                        self.tables.push(std::mem::take(&mut self.w.lists));
                        self.w.raw("<table>");
                    }
                    "tr" => self.w.raw("<tr>"),
                    "tc" => self.w.raw("<td>"),
                    "gridSpan" => {
                        if let Some(n) = a.num::<u16>("val").filter(|_| self.w.page.html.ends_with("<td>")) {
                            let end = self.w.page.html.len() - 1;
                            self.w.page.html.truncate(end);
                            self.w.raw(&format!(" colspan=\"{n}\">"));
                        }
                    }
                    _ => {}
                },
                Tag::Text(s) if text => self.text(s),
                Tag::Text(_) => {}
                Tag::Close(n) => match n {
                    "footnote" => inside = false,
                    "p" => {
                        self.close();
                        self.at.pop();
                    }
                    "pPr" => props = false,
                    "rPr" => run_props = false,
                    "t" => text = false,
                    "hyperlink" => {
                        self.w.plain();
                        self.w.raw("</a>");
                    }
                    "tc" => {
                        self.w.item(0, "ul");
                        self.w.raw("</td>");
                    }
                    "tr" => self.w.raw("</tr>"),
                    "tbl" => {
                        self.w.raw("</table>");
                        self.w.lists = self.tables.pop().unwrap_or_default();
                    }
                    _ => {}
                },
            }
            Ok(())
        })
        .map_err(|_| BAD)
    }

    fn heading(&self) -> Option<u8> {
        self.at.last().and_then(|p| p.style.heading)
    }

    fn text(&mut self, s: &str) {
        if self.run.hidden {
            return;
        }
        self.open();
        let of = self.at.last().map(|p| p.style.look).unwrap_or_default();
        let tags = self.run.over(of).tags(self.heading().is_some());
        self.w.text(s, &tags);
    }

    /// Writes the start of the paragraph: known only behind its properties.
    fn open(&mut self) {
        let Some(p) = self.at.last_mut().filter(|p| !p.open) else { return };
        p.open = true;
        let list = p.list.filter(|l| l.0 != 0 && p.style.heading.is_none());
        let style = p.align.map_or(String::new(), |a| format!(" align=\"{a}\""));
        let tag = p.style.heading.map_or(format!("<p{style}>"), |h| format!("<h{h}{style}>"));
        match list {
            Some((id, level)) => {
                let numbered = self.lists.get(&(id, level)).copied().unwrap_or(false);
                self.w.item(level.min(8) + 1, if numbered { "ol" } else { "ul" });
            }
            None => {
                self.w.item(0, "ul");
                self.w.raw(&tag);
            }
        }
    }

    fn close(&mut self) {
        self.w.plain();
        let Some(p) = self.at.last_mut().filter(|p| p.open) else { return };
        p.open = false;
        if p.list.is_some_and(|l| l.0 != 0) && p.style.heading.is_none() {
            return;
        }
        let tag = p.style.heading.map_or("</p>\n".to_string(), |h| format!("</h{h}>\n"));
        self.w.raw(&tag);
    }

    fn foot(&mut self) -> Result<(), Fault> {
        let Some(b) = self.z.part("word/footnotes.xml").filter(|_| !self.notes.is_empty()) else { return Ok(()) };
        self.links = links(self.z, "word/footnotes.xml");
        self.w.raw("<hr>");
        for (i, id) in std::mem::take(&mut self.notes).iter().enumerate().take(2000) {
            self.w.raw(&format!("<div id=\"fn-{0}\"><a href=\"#fnref-{0}\">{0}.</a>", i + 1));
            self.walk(&b, Some(id))?;
            self.w.item(0, "ul");
            self.w.raw("</div>");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::document::tests::{package, page};
    use crate::page::Picture;

    #[test]
    fn a_document() {
        let doc = r#"<?xml version="1.0"?><w:document xmlns:w="w" xmlns:r="r"><w:body>
<w:p><w:pPr><w:pStyle w:val="H"/><w:rPr><w:b/></w:rPr></w:pPr><w:r><w:t>Title</w:t></w:r></w:p>
<w:p><w:r><w:rPr><w:b/><w:i w:val="0"/></w:rPr><w:t>bold</w:t></w:r><w:r><w:t xml:space="preserve"> &lt;plain&gt;</w:t></w:r><w:del><w:r><w:delText>gone</w:delText></w:r></w:del></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>one</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>deep</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>two</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
<w:p><w:hyperlink r:id="r1"><w:r><w:t>link</w:t></w:r></w:hyperlink><w:r><w:drawing><wp:extent cx="952500" cy="476250"/><a:blip r:embed="r2"/></w:drawing></w:r><w:r><w:footnoteReference w:id="3"/></w:r></w:p>
</w:body></w:document>"#;
        let b = package(&[
            ("word/document.xml", doc.as_bytes()),
            ("word/styles.xml", br#"<w:styles xmlns:w="w"><w:style w:styleId="B"><w:name w:val="heading 2"/></w:style><w:style w:styleId="H"><w:name w:val="mine"/><w:basedOn w:val="B"/></w:style></w:styles>"#),
            ("word/numbering.xml", br#"<w:numbering xmlns:w="w"><w:abstractNum w:abstractNumId="7"><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/></w:lvl><w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/></w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="7"/></w:num></w:numbering>"#),
            ("word/_rels/document.xml.rels", br#"<Relationships><Relationship Id="r1" Target="https://x.org" TargetMode="External"/><Relationship Id="r2" Target="media/a.png"/></Relationships>"#),
            ("word/footnotes.xml", br#"<w:footnotes xmlns:w="w"><w:footnote w:id="0"><w:p><w:r><w:t>no</w:t></w:r></w:p></w:footnote><w:footnote w:id="3"><w:p><w:r><w:t>note</w:t></w:r></w:p></w:footnote></w:footnotes>"#),
            ("word/media/a.png", b"PIC"),
        ]);
        let p = page(&b);
        assert_eq!(
            p.html,
            "<h2>Title</h2>\n<p><b>bold</b> &lt;plain&gt;</p>\n<ol><li>one<ul><li>deep</li></ul></li><li>two<table><tr><td colspan=\"2\"><p>cell</p>\n</td></tr></table></li></ol>\
             <p><a href=\"https://x.org\">link</a><img style=\"width:100px;height:50px\"><sup><a href=\"#fn-1\" id=\"fnref-1\">1</a></sup></p>\n\
             <hr><div id=\"fn-1\"><a href=\"#fnref-1\">1.</a><p>note</p>\n</div>"
        );
        assert_eq!(p.pictures, [Picture::Bytes(b"PIC".to_vec())]);
    }
}
