//! OpenDocument text: packed (.odt, .ott) and as a single XML file (.fodt).

use super::{beside, Fault, Package, Writer, BAD};
use crate::page::{base64, Page, Picture};
use sc_base::xml::{walk, Attrs, Tag};
use std::collections::HashMap;

#[derive(Clone, Default)]
struct Style {
    parent: Option<String>,
    look: [Option<bool>; 4],
    shift: Option<&'static str>,
    align: Option<&'static str>,
}

const LOOK: [&str; 4] = ["b", "i", "u", "s"];

#[derive(Default)]
struct Styles {
    all: HashMap<String, Style>,
    /// Numbered levels of the list styles.
    numbered: HashMap<(String, usize), bool>,
}

impl Styles {
    fn read(&mut self, b: &[u8]) {
        let (mut name, mut s, mut list) = (String::new(), Style::default(), String::new());
        let _ = walk(b, |t| {
            match t {
                // The text itself has no styles in it.
                Tag::Open("style", a) => (name, s) = (a.get("name").unwrap_or_default(), Style { parent: a.get("parent-style-name"), ..Style::default() }),
                Tag::Close("style") => drop(self.all.insert(std::mem::take(&mut name), std::mem::take(&mut s))),
                Tag::Open("text-properties", a) => {
                    let on = |v: Option<String>, no: &str| v.map(|v| v != no);
                    s.look = [on(a.get("font-weight"), "normal"), on(a.get("font-style"), "normal"), on(a.get("text-underline-style"), "none"), on(a.get("text-line-through-style"), "none")];
                    s.shift = a.get("text-position").and_then(|p| match p.split(' ').next()? {
                        "super" => Some("sup"),
                        "sub" => Some("sub"),
                        n => n.trim_end_matches('%').parse::<f32>().ok().filter(|n| *n != 0.0).map(|n| if n > 0.0 { "sup" } else { "sub" }),
                    });
                }
                Tag::Open("paragraph-properties", a) => {
                    s.align = match a.get("text-align").as_deref() {
                        Some("center") => Some("center"),
                        Some("end" | "right") => Some("right"),
                        _ => None,
                    }
                }
                Tag::Open("list-style", a) => list = a.get("name").unwrap_or_default(),
                Tag::Open(n @ ("list-level-style-number" | "list-level-style-bullet"), a) => {
                    self.numbered.insert((list.clone(), a.num("level").unwrap_or(1)), n.ends_with("number"));
                }
                _ => {}
            }
            Ok(())
        });
    }

    /// With what its parents say.
    fn of(&self, name: Option<String>) -> Style {
        let Some(mut s) = name.and_then(|n| self.all.get(&n).cloned()) else { return Style::default() };
        for _ in 0..20 {
            let Some(p) = s.parent.take().and_then(|p| self.all.get(&p)) else { break };
            for (a, b) in s.look.iter_mut().zip(p.look) {
                *a = a.or(b);
            }
            (s.align, s.parent) = (s.align.or(p.align), p.parent.clone());
        }
        s
    }
}

pub fn read(z: &mut Package) -> Result<Page, Fault> {
    if z.part("META-INF/manifest.xml").is_some_and(|m| sc_base::memfind::Finder::new(b"encryption-data").find_from(&m, 0).is_some()) {
        return Err(super::LOCKED);
    }
    let b = z.part("content.xml").ok_or(BAD)?;
    let mut s = Styles::default();
    s.read(&z.part("styles.xml").unwrap_or_default());
    s.read(&b);
    text(&b, &s, &mut |n| z.picture(&beside("content.xml", n)))
}

pub fn flat(b: &[u8]) -> Result<Page, Fault> {
    let mut s = Styles::default();
    s.read(b);
    text(b, &s, &mut |_| None)
}

/// "2.5cm" in pixels.
fn length(a: &Attrs, n: &str) -> Option<f32> {
    let v = a.get(n)?;
    let at = v.find(|c: char| c.is_ascii_alphabetic())?;
    let k = match &v[at..] {
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "in" => 96.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "px" => 1.0,
        _ => return None,
    };
    v[..at].parse::<f32>().ok().map(|v| v * k)
}

fn text(b: &[u8], styles: &Styles, picture: &mut dyn FnMut(&str) -> Option<Picture>) -> Result<Page, Fault> {
    let mut w = Writer::default();
    let (mut body, mut skip) = (false, 0);
    // Looks around the text: of the paragraph, then of each span.
    let mut look: Vec<Style> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    // (its style, its tag) of the lists around the text.
    let mut lists: Vec<(String, &str)> = Vec::new();
    let (mut size, mut binary): (_, Option<String>) = (None, None);
    let (mut notes, mut kept): (Vec<String>, Vec<Writer>) = (Vec::new(), Vec::new());
    walk(b, |t| {
        match t {
            Tag::Open("text", _) if !body => body = true,
            _ if !body => {}
            Tag::Open("tracked-changes" | "annotation" | "note-citation" | "desc" | "title" | "forms", _) => skip += 1,
            Tag::Close("tracked-changes" | "annotation" | "note-citation" | "desc" | "title" | "forms") => skip -= 1,
            _ if skip > 0 => {}
            Tag::Open(n, a) => match n {
                "p" | "h" => {
                    let s = styles.of(a.get("style-name"));
                    let tag = if n == "h" { format!("h{}", a.num::<u8>("outline-level").unwrap_or(1).clamp(1, 6)) } else { "p".into() };
                    w.raw(&match s.align {
                        Some(al) => format!("<{tag} align=\"{al}\">"),
                        None => format!("<{tag}>"),
                    });
                    look.push(Style { look: if n == "h" { [None, s.look[1], s.look[2], s.look[3]] } else { s.look }, ..s });
                    blocks.push(tag);
                }
                "span" => {
                    let (mut s, of) = (styles.of(a.get("style-name")), look.last().cloned().unwrap_or_default());
                    for (a, b) in s.look.iter_mut().zip(of.look) {
                        *a = a.or(b);
                    }
                    s.shift = s.shift.or(of.shift);
                    look.push(s);
                }
                "a" => {
                    w.plain();
                    w.raw("<a href=\"");
                    crate::markdown::escape(&a.get("href").unwrap_or_default(), &mut w.page.html);
                    w.raw("\">");
                }
                "bookmark" | "bookmark-start" => {
                    w.plain();
                    w.raw("<a id=\"");
                    crate::markdown::escape(&a.get("name").unwrap_or_default(), &mut w.page.html);
                    w.raw("\"></a>");
                }
                "s" => w.raw(&"\u{a0}".repeat(a.num::<usize>("c").unwrap_or(1).min(200))),
                "tab" => w.raw("\u{2003}"),
                "line-break" => w.raw("<br>"),
                "list" => {
                    let name = a.get("style-name").or_else(|| lists.last().map(|l| l.0.clone())).unwrap_or_default();
                    let numbered = styles.numbered.get(&(name.clone(), lists.len() + 1)).copied().unwrap_or(false);
                    lists.push((name, if numbered { "ol" } else { "ul" }));
                    w.raw(&format!("<{}>", lists[lists.len() - 1].1));
                }
                "list-item" | "list-header" => w.raw("<li>"),
                "table" => w.raw("<table>"),
                "table-row" => w.raw("<tr>"),
                "table-cell" => match a.num::<u16>("number-columns-spanned").filter(|n| *n > 1) {
                    Some(n) => w.raw(&format!("<td colspan=\"{n}\">")),
                    None => w.raw("<td>"),
                },
                "frame" => size = length(a, "width").zip(length(a, "height")),
                "image" => {
                    if let Some(p) = a.get("href").and_then(|h| picture(&h)) {
                        w.picture(Some(p), size.take());
                    }
                }
                "binary-data" => binary = Some(String::new()),
                "note" => {
                    let i = notes.len() + 1;
                    w.plain();
                    w.raw(&format!("<sup><a href=\"#fn-{i}\" id=\"fnref-{i}\">{i}</a></sup>"));
                    notes.push(String::new());
                }
                // Its text goes to the end of the page.
                "note-body" => kept.push(std::mem::take(&mut w)),
                _ => {}
            },
            Tag::Text(s) => match &mut binary {
                Some(b) => b.push_str(s),
                None if !blocks.is_empty() => {
                    let st = look.last().cloned().unwrap_or_default();
                    let tags: Vec<&str> = LOOK.iter().zip(st.look).filter(|x| x.1 == Some(true)).map(|x| *x.0).chain(st.shift).collect();
                    w.text(s, &tags);
                }
                None => {}
            },
            Tag::Close(n) => match n {
                "p" | "h" => {
                    w.plain();
                    look.pop();
                    w.raw(&format!("</{}>\n", blocks.pop().unwrap_or_default()));
                }
                "span" => drop(look.pop()),
                "a" => {
                    w.plain();
                    w.raw("</a>");
                }
                "list" => w.raw(&format!("</{}>", lists.pop().map_or("ul", |l| l.1))),
                "list-item" | "list-header" => w.raw("</li>"),
                "table" => w.raw("</table>"),
                "table-row" => w.raw("</tr>"),
                "table-cell" => w.raw("</td>"),
                "binary-data" => {
                    if let Some(b) = binary.take() {
                        w.picture(Some(Picture::Bytes(base64(b.as_bytes()))), size.take());
                    }
                }
                "note-body" => {
                    if let Some(mut outer) = kept.pop() {
                        w.plain();
                        // Pictures go by their order in the page: those of a note are left out.
                        let note = std::mem::take(&mut w).page;
                        if let Some(n) = notes.last_mut().filter(|_| note.pictures.is_empty()) {
                            *n = note.html;
                        }
                        std::mem::swap(&mut w, &mut outer);
                    }
                }
                _ => {}
            },
        }
        Ok(())
    })
    .map_err(|_| BAD)?;
    for (i, n) in notes.iter().enumerate() {
        if i == 0 {
            w.raw("<hr>");
        }
        w.raw(&format!("<div id=\"fn-{0}\"><a href=\"#fnref-{0}\">{0}.</a>{n}</div>", i + 1));
    }
    Ok(w.end())
}

#[cfg(test)]
mod tests {
    use crate::document::tests::{package, page};
    use crate::page::Picture;

    const BODY: &str = r##"<office:automatic-styles><style:style style:name="T1" style:family="text"><style:text-properties fo:font-weight="bold"/></style:style>
<style:style style:name="T2" style:parent-style-name="T1"><style:text-properties fo:font-style="italic" style:text-position="super 58%"/></style:style>
<text:list-style style:name="L1"><text:list-level-style-number text:level="1"/><text:list-level-style-bullet text:level="2"/></text:list-style></office:automatic-styles>
<office:body><office:text><text:tracked-changes><text:p>old</text:p></text:tracked-changes>
<text:h text:outline-level="2">Head</text:h><text:p>a<text:span text:style-name="T1">b<text:span text:style-name="T2">c</text:span></text:span><text:s text:c="2"/>&amp;<text:note><text:note-citation>1</text:note-citation><text:note-body><text:p>note</text:p></text:note-body></text:note></text:p>
<text:list text:style-name="L1"><text:list-item><text:p>x</text:p><text:list><text:list-item><text:p>y</text:p></text:list-item></text:list></text:list-item></text:list>
<table:table><table:table-row><table:table-cell table:number-columns-spanned="2"><text:p>c</text:p></table:table-cell><table:covered-table-cell/></table:table-row></table:table>
<text:p><draw:frame svg:width="1in" svg:height="0.5in">IMAGE</draw:frame></text:p></office:text></office:body>"##;
    const WANT: &str = "<h2>Head</h2>\n<p>a<b>b</b><b><i><sup>c\u{a0}\u{a0}</sup></i></b>&amp;<sup><a href=\"#fn-1\" id=\"fnref-1\">1</a></sup></p>\n\
        <ol><li><p>x</p>\n<ul><li><p>y</p>\n</li></ul></li></ol><table><tr><td colspan=\"2\"><p>c</p>\n</td></tr></table>\
        <p><img style=\"width:96px;height:48px\"></p>\n<hr><div id=\"fn-1\"><a href=\"#fnref-1\">1.</a><p>note</p>\n</div>";

    #[test]
    fn packed_and_flat() {
        let doc = format!("<?xml version=\"1.0\"?><office:document-content>{}</office:document-content>", BODY.replace("IMAGE", "<draw:image xlink:href=\"Pictures/a.png\"/>"));
        let p = page(&package(&[("mimetype", b"application/vnd.oasis.opendocument.text"), ("content.xml", doc.as_bytes()), ("Pictures/a.png", b"PIC")]));
        assert_eq!(p.html, WANT);
        assert_eq!(p.pictures, [Picture::Bytes(b"PIC".to_vec())]);
        let doc = format!("<?xml version=\"1.0\"?><office:document xmlns:office=\"o\">{}</office:document>", BODY.replace("IMAGE", "<draw:image><office:binary-data>UE\nlD</office:binary-data></draw:image>"));
        let p = page(doc.as_bytes());
        assert_eq!(p.html, WANT);
        assert_eq!(p.pictures, [Picture::Bytes(b"PIC".to_vec())]);
    }
}
