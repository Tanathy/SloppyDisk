//! Rich Text Format.

use super::{Fault, Writer, BAD};
use crate::encoding::Encoding;
use crate::page::{Page, Picture};
use std::collections::HashMap;

#[derive(Clone, PartialEq)]
enum To {
    Text,
    Fonts,
    /// A picture's data, in hex.
    Picture,
    /// Of a field: what it does, as `HYPERLINK "..."`.
    Field,
    Nowhere,
}

#[derive(Clone)]
struct State {
    to: To,
    bold: bool,
    italic: bool,
    under: bool,
    strike: bool,
    hidden: bool,
    shift: Option<&'static str>,
    font: i32,
    /// Characters that stand for one of Unicode, to be skipped behind it.
    skip: usize,
}

struct Reader {
    w: Writer,
    s: State,
    stack: Vec<State>,
    page: Encoding,
    fonts: HashMap<i32, Encoding>,
    /// Bytes of text in the encoding of their font.
    bytes: Vec<u8>,
    left: usize,
    high: Option<u16>,
    /// Hex of the picture, its size, and whether we can read its kind.
    data: Vec<u8>,
    size: (f32, f32),
    known: bool,
    field: String,
    /// The end tag of a link, and how deep its field is.
    link: Option<usize>,
    /// Where the open paragraph starts.
    from: usize,
    align: Option<&'static str>,
    heading: Option<u8>,
    in_table: bool,
    table: bool,
    /// Where the text of the open cell starts.
    mark: usize,
    cells: Vec<String>,
}

fn named(n: u32) -> Option<Encoding> {
    Encoding::named(&format!("windows-{n}")).or_else(|| Encoding::named(&format!("CP{n}")))
}

/// Code page of a font's character set.
fn charset(n: i32) -> Option<Encoding> {
    named(match n {
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        254 | 255 => 437,
        77 => return Encoding::named("Mac OS Roman"),
        _ => return None,
    })
}

pub fn read(b: &[u8]) -> Result<Page, Fault> {
    let plain = State { to: To::Text, bold: false, italic: false, under: false, strike: false, hidden: false, shift: None, font: -1, skip: 1 };
    let mut r = Reader {
        w: Writer::default(),
        s: plain,
        stack: Vec::new(),
        page: named(1252).ok_or(BAD)?,
        fonts: HashMap::new(),
        bytes: Vec::new(),
        left: 0,
        high: None,
        data: Vec::new(),
        size: (0.0, 0.0),
        known: false,
        field: String::new(),
        link: None,
        from: 0,
        align: None,
        heading: None,
        in_table: false,
        table: false,
        mark: 0,
        cells: Vec::new(),
    };
    r.run(b);
    Ok(r.end())
}

impl Reader {
    fn run(&mut self, b: &[u8]) {
        let mut i = 0;
        // `\*` in front of a word: to be skipped as a whole if the word is unknown.
        let mut optional = false;
        while i < b.len() {
            match b[i] {
                b'{' => {
                    self.flush();
                    if self.stack.len() < 10_000 {
                        self.stack.push(self.s.clone());
                    }
                    self.left = 0;
                    i += 1;
                }
                b'}' => {
                    self.flush();
                    self.close();
                    if self.stack.is_empty() {
                        break;
                    }
                    self.left = 0;
                    i += 1;
                }
                b'\\' => {
                    i += 1;
                    let Some(&c) = b.get(i) else { break };
                    if c.is_ascii_alphabetic() {
                        let n = b[i..].iter().take_while(|c| c.is_ascii_alphabetic()).count().min(40);
                        let word = std::str::from_utf8(&b[i..i + n]).unwrap_or("");
                        i += n;
                        let digits = i + (b.get(i) == Some(&b'-')) as usize;
                        let end = digits + b[digits.min(b.len())..].iter().take_while(|c| c.is_ascii_digit()).count();
                        let value = (end > digits).then(|| std::str::from_utf8(&b[i..end]).ok()?.parse::<i32>().ok()).flatten();
                        if end > digits {
                            i = end;
                        }
                        i += (b.get(i) == Some(&b' ')) as usize;
                        if word == "bin" {
                            i = i.saturating_add(value.unwrap_or(0).max(0) as usize);
                            continue;
                        }
                        self.word(word, value, std::mem::take(&mut optional));
                        continue;
                    }
                    i += 1;
                    match c {
                        b'\'' => {
                            let hex = b.get(i..i + 2).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                            i += 2;
                            if let Some(c) = hex {
                                self.byte(c);
                            }
                        }
                        b'*' => optional = true,
                        b'~' => self.chars("\u{a0}"),
                        b'_' => self.chars("\u{2011}"),
                        b'-' => {}
                        b'\n' | b'\r' => self.word("par", None, false),
                        c => self.byte(c),
                    }
                }
                b'\r' | b'\n' => i += 1,
                c => {
                    self.byte(c);
                    i += 1;
                }
            }
        }
        self.flush();
    }

    /// The encoding of the text here.
    fn encoding(&self) -> Encoding {
        self.fonts.get(&self.s.font).copied().unwrap_or(self.page)
    }

    fn byte(&mut self, c: u8) {
        if self.left > 0 {
            self.left -= 1;
            return;
        }
        match self.s.to {
            To::Text | To::Field => self.bytes.push(c),
            To::Picture => self.data.push(c),
            _ => {}
        }
    }

    fn flush(&mut self) {
        if !self.bytes.is_empty() {
            let b = std::mem::take(&mut self.bytes);
            let s = self.encoding().decode(&b);
            self.chars(&s);
        }
    }

    fn chars(&mut self, s: &str) {
        if !self.bytes.is_empty() {
            self.flush();
        }
        match self.s.to {
            To::Field => self.field.push_str(s),
            To::Text if !self.s.hidden => {
                let on = [(self.s.bold && self.heading.is_none(), "b"), (self.s.italic, "i"), (self.s.under, "u"), (self.s.strike, "s")];
                let tags: Vec<&str> = on.iter().filter(|x| x.0).map(|x| x.1).chain(self.s.shift).collect();
                self.w.text(s, &tags);
            }
            _ => {}
        }
    }

    fn word(&mut self, w: &str, v: Option<i32>, optional: bool) {
        self.flush();
        // A symbol by name counts as the character it stands for.
        if self.left > 0 && w != "u" {
            self.left = 0;
        }
        let on = v != Some(0);
        let text = self.s.to == To::Text;
        match w {
            "ansicpg" => self.page = v.and_then(|v| named(v as u32)).unwrap_or(self.page),
            "mac" => self.page = Encoding::named("Mac OS Roman").unwrap_or(self.page),
            "pc" => self.page = named(437).unwrap_or(self.page),
            "pca" => self.page = named(850).unwrap_or(self.page),
            "fonttbl" => self.s.to = To::Fonts,
            "colortbl" | "stylesheet" | "info" | "header" | "headerl" | "headerr" | "headerf" | "footer" | "footerl" | "footerr" | "footerf" | "nonshppict" | "listtable" | "listoverridetable" | "generator" | "rsidtbl"
            | "themedata" | "colorschememapping" | "latentstyles" | "datastore" | "xmlnstbl" | "fldtype" | "object" | "filetbl" | "revtbl" | "annotation" | "atnid" | "atnauthor" | "bkmkstart" | "bkmkend" | "pntext" | "sp" | "tc" | "xe" => {
                self.s.to = To::Nowhere
            }
            "shppict" | "pict" if self.s.to == To::Nowhere => {}
            "shppict" => {}
            "pict" => {
                self.s.to = To::Picture;
                self.data.clear();
                (self.size, self.known) = ((0.0, 0.0), false);
            }
            "pngblip" | "jpegblip" => self.known = true,
            "picwgoal" => self.size.0 = v.unwrap_or(0) as f32 / 15.0,
            "pichgoal" => self.size.1 = v.unwrap_or(0) as f32 / 15.0,
            "fldinst" => {
                self.s.to = To::Field;
                self.field.clear();
            }
            "fldrslt" => {
                let f = self.field.trim();
                let to = f.strip_prefix("HYPERLINK").map(str::trim).and_then(|f| {
                    let (local, f) = f.strip_prefix("\\l").map_or((false, f), |f| (true, f.trim()));
                    Some((local, f.strip_prefix('"')?.split('"').next()?))
                });
                if let (Some((local, to)), None, true) = (to, self.link, text) {
                    self.w.plain();
                    let mut h = format!("<a href=\"{}", if local { "#" } else { "" });
                    crate::markdown::escape(to, &mut h);
                    self.w.raw(&(h + "\">"));
                    self.link = Some(self.stack.len());
                }
                self.field.clear();
            }
            "listtext" | "footnote" | "chftn" | "field" | "rtlch" | "ltrch" => {}
            _ if optional => self.s.to = To::Nowhere,
            "f" => self.s.font = v.unwrap_or(0),
            "fcharset" if self.s.to == To::Fonts => {
                if let Some(e) = v.and_then(charset) {
                    self.fonts.insert(self.s.font, e);
                }
            }
            "u" => {
                let c = v.unwrap_or(0) as u16;
                self.left = self.s.skip;
                let s = match self.high.take() {
                    Some(h) => String::from_utf16_lossy(&[h, c]),
                    None if (0xd800..0xdc00).contains(&c) => {
                        self.high = Some(c);
                        return;
                    }
                    None => String::from_utf16_lossy(&[c]),
                };
                self.chars(&s);
            }
            "uc" => self.s.skip = v.unwrap_or(1).clamp(0, 16) as usize,
            _ if !text => {}
            "b" => self.s.bold = on,
            "i" => self.s.italic = on,
            "ul" | "uld" | "uldb" | "ulw" | "uldash" | "ulth" | "ulwave" => self.s.under = on,
            "ulnone" => self.s.under = false,
            "strike" | "striked" => self.s.strike = on,
            "super" => self.s.shift = on.then_some("sup"),
            "sub" => self.s.shift = on.then_some("sub"),
            "nosupersub" => self.s.shift = None,
            "v" | "deleted" => self.s.hidden = on,
            "plain" => (self.s.bold, self.s.italic, self.s.under, self.s.strike, self.s.hidden, self.s.shift) = (false, false, false, false, false, None),
            "pard" => (self.align, self.heading, self.in_table) = (None, None, false),
            "ql" | "qj" => self.align = None,
            "qc" => self.align = Some("center"),
            "qr" => self.align = Some("right"),
            "outlinelevel" => self.heading = v.filter(|v| (0..9).contains(v)).map(|v| (v as u8 + 1).min(6)),
            "intbl" => self.in_table = true,
            "par" | "sect" | "page" => self.paragraph(),
            "line" => {
                self.w.plain();
                self.w.raw("<br>");
            }
            "tab" => self.chars("\u{2003}"),
            "emdash" => self.chars("—"),
            "endash" => self.chars("–"),
            "bullet" => self.chars("•"),
            "lquote" => self.chars("‘"),
            "rquote" => self.chars("’"),
            "ldblquote" => self.chars("“"),
            "rdblquote" => self.chars("”"),
            "emspace" | "enspace" | "qmspace" => self.chars(" "),
            "cell" | "nestcell" => {
                self.in_table = true;
                if self.w.page.html.len() > self.from {
                    self.paragraph();
                }
                self.w.plain();
                self.cells.push(self.w.page.html.split_off(self.mark));
                self.from = self.mark;
            }
            "row" | "nestrow" => {
                let cells = std::mem::take(&mut self.cells);
                let row: String = cells.iter().map(|c| format!("<td>{c}</td>")).collect();
                if !self.table {
                    self.w.raw("<table>");
                    self.table = true;
                }
                self.w.raw(&format!("<tr>{row}</tr>"));
                (self.mark, self.from) = (self.w.page.html.len(), self.w.page.html.len());
            }
            _ => {}
        }
    }

    /// Ends the open paragraph: its tag is put in front of it.
    fn paragraph(&mut self) {
        self.w.plain();
        let text = self.w.page.html.split_off(self.from);
        if self.table && !self.in_table {
            self.w.raw("</table>");
            self.table = false;
        }
        let tag = self.heading.map_or("p".to_string(), |h| format!("h{h}"));
        if !text.is_empty() {
            let align = self.align.map_or(String::new(), |a| format!(" align=\"{a}\""));
            self.w.raw(&format!("<{tag}{align}>{text}</{tag}>\n"));
        }
        self.from = self.w.page.html.len();
        if !self.in_table {
            self.mark = self.from;
        }
    }

    fn close(&mut self) {
        let Some(outer) = self.stack.pop() else { return };
        if self.s.to == To::Picture && outer.to != To::Picture {
            let data = std::mem::take(&mut self.data);
            if self.known {
                let digits: Vec<u8> = data.iter().filter_map(|c| (*c as char).to_digit(16)).map(|d| d as u8).collect();
                let size = (self.size.0 > 0.0 && self.size.1 > 0.0).then_some(self.size);
                self.w.picture(Some(Picture::Bytes(digits.as_chunks::<2>().0.iter().map(|d| d[0] << 4 | d[1]).collect())), size);
            }
        }
        self.s = outer;
        if self.link.is_some_and(|l| self.stack.len() < l) {
            self.link = None;
            self.w.plain();
            self.w.raw("</a>");
        }
    }

    fn end(mut self) -> Page {
        if self.link.take().is_some() {
            self.w.plain();
            self.w.raw("</a>");
        }
        // A last row that was not ended.
        if !self.cells.is_empty() {
            self.word("row", None, false);
        }
        self.in_table = false;
        self.paragraph();
        self.w.end()
    }
}

#[cfg(test)]
mod tests {
    use crate::document::tests::page;
    use crate::page::Picture;

    fn html(s: &str) -> String {
        page(s.as_bytes()).html
    }

    #[test]
    fn text_and_looks() {
        assert_eq!(
            html("{\\rtf1\\ansi\\ansicpg1250{\\fonttbl{\\f0\\fcharset238 Arial;}{\\f1\\fcharset204 Cyr;}}{\\colortbl;\\red0;}{\\*\\generator x;}\r\n\\pard\\qc\\b \\'e1rv\\'edz\\b0  <x>\\par\\pard t\\u369?k\\u-10179?\\u-8704? {\\i\\f1 \\'ef}\\line\\{a\\}}"),
            "<p align=\"center\"><b>árvíz</b> &lt;x&gt;</p>\n<p>tűk😀 <i>п</i><br>{a}</p>\n"
        );
        assert_eq!(html("{\\rtf1 {\\field{\\*\\fldinst{ HYPERLINK \"http://x.y\" }}{\\fldrslt{\\ul z}}} q}"), "<p><a href=\"http://x.y\"><u>z</u></a> q</p>\n");
        assert_eq!(html("{\\rtf1\\outlinelevel1\\b H\\par\\pard\\plain x}"), "<h2>H</h2>\n<p>x</p>\n");
    }

    #[test]
    fn tables_and_pictures() {
        assert_eq!(
            html("{\\rtf1 a\\par\\trowd\\pard\\intbl 1\\cell 2\\par 3\\cell\\row\\intbl 4\\cell\\cell\\row\\pard b\\par}"),
            "<p>a</p>\n<table><tr><td><p>1</p>\n</td><td><p>2</p>\n<p>3</p>\n</td></tr><tr><td><p>4</p>\n</td><td></td></tr></table><p>b</p>\n"
        );
        let p = page(b"{\\rtf1{\\*\\shppict{\\pict\\pngblip\\picwgoal1500\\pichgoal750\n50\n4943}}{\\nonshppict{\\pict\\wmetafile8 00}}}");
        assert_eq!((&p.html[..], &p.pictures[..]), ("<p><img style=\"width:100px;height:50px\"></p>\n", &[Picture::Bytes(b"PIC".to_vec())][..]));
    }

    #[test]
    fn damaged() {
        let s = "{\\rtf1{\\field{\\*\\fldinst HYPERLINK \"x\"}{\\fldrslt a}}\\intbl b\\cell{\\pict\\pngblip 5}\\u55357?\\bin99999 \\'e}";
        for n in 5..s.len() {
            html(&s[..n]);
        }
        html(&("{\\rtf1".to_string() + &"{".repeat(50_000) + "x"));
    }
}
