//! A page for the HTML view: what came from a file with everything dropped that is not
//! plain layout, and its pictures, which the view decodes on a thread.

use sc_base::image::{self, Filter, Limits};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

/// Where a picture of a page is.
#[derive(Clone, Debug, PartialEq)]
pub enum Picture {
    Bytes(Vec<u8>),
    File(PathBuf),
}

#[derive(Default)]
pub struct Page {
    pub html: String,
    /// Of the `<img>` tags, in their order.
    pub pictures: Vec<Picture>,
}

/// Deeper tags are dropped: the view walks the page by recursion.
const DEPTH: usize = 80;

const KEEP: &str = " a b blockquote br caption center code dd del details div dl dt em figcaption figure h1 h2 h3 h4 h5 h6 hr i img input ins kbd li mark ol p pre s samp small span strike strong sub summary sup table tbody td tfoot th thead tr tt u ul var ";
/// With everything in them.
const DROP: &str = " script style title template iframe object svg math noscript select textarea head ";
const EMPTY: &str = " br hr img input ";

/// `html` with known tags only, each of them closed. `find`: the picture behind an address.
pub fn clean(html: &str, find: &mut dyn FnMut(&str) -> Option<Picture>) -> Page {
    let mut page = Page::default();
    let out = &mut page.html;
    let mut open: Vec<String> = Vec::new();
    let mut left = html;
    while let Some(i) = left.find('<') {
        text(&left[..i], out);
        left = &left[i..];
        let Some((tag, used)) = tag(left) else {
            // A comment, a declaration, or just the sign.
            let n = crate::markdown::tag_length(left);
            if n.is_none() {
                out.push_str("&lt;");
            }
            left = &left[n.unwrap_or(1)..];
            continue;
        };
        left = &left[used..];
        let known = |list: &str| list.contains(&format!(" {} ", tag.name));
        if tag.close {
            if let Some(at) = open.iter().rposition(|t| *t == tag.name) {
                open.drain(at..).rev().for_each(|t| out.push_str(&format!("</{t}>")));
            }
            continue;
        }
        if known(DROP) {
            if !tag.empty {
                left = behind(left, &tag.name);
            }
            continue;
        }
        if !known(KEEP) {
            continue;
        }
        // Tags whose end may be left out.
        if matches!(&tag.name[..], "p" | "li" | "td" | "th" | "tr" | "dt" | "dd") && open.last() == Some(&tag.name) {
            open.pop();
            out.push_str(&format!("</{}>", tag.name));
        }
        if open.len() >= DEPTH {
            continue;
        }
        match &tag.name[..] {
            "img" => {
                let alt = tag.get("alt").unwrap_or_default();
                match tag.get("src").and_then(|s| picture(&s, find)) {
                    Some(p) => {
                        page.pictures.push(p);
                        out.push_str("<img");
                        tag.size(out);
                        attr(out, "alt", &alt);
                        out.push('>');
                    }
                    None => text(&alt, out),
                }
            }
            "input" => {
                if tag.get("type").as_deref() == Some("checkbox") {
                    out.push_str(if tag.get("checked").is_some() { "<input type=\"checkbox\" disabled checked>" } else { "<input type=\"checkbox\" disabled>" });
                }
            }
            name => {
                out.push('<');
                out.push_str(name);
                tag.keep(out);
                out.push('>');
                if !known(EMPTY) && !tag.empty {
                    open.push(tag.name.clone());
                } else if tag.empty && !known(EMPTY) {
                    out.push_str(&format!("</{name}>"));
                }
            }
        }
    }
    text(left, out);
    open.iter().rev().for_each(|t| out.push_str(&format!("</{t}>")));
    page
}

/// Text whose entities may be any of HTML.
fn text(s: &str, out: &mut String) {
    if s.contains('&') {
        crate::markdown::escape(&entities(s), out);
    } else {
        crate::markdown::escape(s, out);
    }
}

fn attr(out: &mut String, name: &str, value: &str) {
    out.push_str(&format!(" {name}=\""));
    crate::markdown::escape(value, out);
    out.push('"');
}

/// What is behind the end tag of `name`; nothing if there is none.
fn behind<'a>(s: &'a str, name: &str) -> &'a str {
    let mut left = s;
    while let Some(i) = left.find("</") {
        left = &left[i + 2..];
        if left.get(..name.len()).is_some_and(|n| n.eq_ignore_ascii_case(name)) {
            return left.find('>').map_or("", |i| &left[i + 1..]);
        }
    }
    ""
}

struct Tag {
    name: String,
    close: bool,
    empty: bool,
    attrs: Vec<(String, String)>,
}

/// More forgiving than markdown about what stands in a tag.
fn tag(s: &str) -> Option<(Tag, usize)> {
    let b = s.as_bytes();
    let close = b.get(1) == Some(&b'/');
    let from = 1 + close as usize;
    if !b.get(from)?.is_ascii_alphabetic() {
        return None;
    }
    let mut i = from + b[from..].iter().take_while(|c| !c.is_ascii_whitespace() && !matches!(c, b'>' | b'/')).count();
    let name = s[from..i].to_ascii_lowercase();
    // The namespace of XHTML.
    let name = name.rsplit(':').next().unwrap_or("").to_string();
    let mut t = Tag { name, close, empty: false, attrs: Vec::new() };
    loop {
        while b.get(i).is_some_and(|c| c.is_ascii_whitespace() || *c == b'/') {
            t.empty = b[i] == b'/';
            i += 1;
        }
        if *b.get(i)? == b'>' {
            return Some((t, i + 1));
        }
        t.empty = false;
        let start = i;
        i += 1;
        while b.get(i).is_some_and(|c| !c.is_ascii_whitespace() && !matches!(c, b'=' | b'>' | b'/')) {
            i += 1;
        }
        let name = s.get(start..i)?.to_ascii_lowercase();
        let j = i + b[i..].iter().take_while(|c| c.is_ascii_whitespace()).count();
        let mut value = "";
        if b.get(j) == Some(&b'=') {
            i = j + 1 + b[j + 1..].iter().take_while(|c| c.is_ascii_whitespace()).count();
            match *b.get(i)? {
                q @ (b'"' | b'\'') => {
                    let n = b[i + 1..].iter().position(|c| *c == q)?;
                    value = &s[i + 1..i + 1 + n];
                    i += n + 2;
                }
                _ => {
                    let n = b[i..].iter().take_while(|c| !c.is_ascii_whitespace() && **c != b'>').count();
                    value = &s[i..i + n];
                    i += n;
                }
            }
        }
        t.attrs.push((name, entities(value)));
    }
}

impl Tag {
    fn get(&self, name: &str) -> Option<String> {
        self.attrs.iter().find(|a| a.0 == name).map(|a| a.1.clone())
    }

    /// Attributes that are only layout.
    fn keep(&self, out: &mut String) {
        for (n, v) in &self.attrs {
            match &n[..] {
                "href" if self.name == "a" => attr(out, n, v),
                "id" => attr(out, n, v),
                "name" if self.name == "a" => attr(out, "id", v),
                "start" | "colspan" if v.len() < 6 && v.parse::<u32>().is_ok() => attr(out, n, v),
                "align" if matches!(&v.to_ascii_lowercase()[..], "left" | "right" | "center") => attr(out, "style", &format!("text-align:{}", v.to_ascii_lowercase())),
                // Ours: colours of code, kinds of a list.
                "class" if v.len() == 2 && v.starts_with('c') => attr(out, n, v),
                _ => {}
            }
        }
    }

    fn size(&self, out: &mut String) {
        let mut style = String::new();
        for (n, v) in self.attrs.iter().filter(|a| a.0 == "width" || a.0 == "height") {
            let (v, unit) = match v.strip_suffix('%') {
                Some(v) => (v, "%"),
                None => (v.strip_suffix("px").unwrap_or(v), "px"),
            };
            // Only the width scales with the page.
            if let Ok(v) = v.trim().parse::<f32>() {
                if v > 0.0 && v < 10_000.0 && (unit == "px" || n == "width") {
                    style.push_str(&format!("{n}:{v}{unit};"));
                }
            }
        }
        if !style.is_empty() {
            attr(out, "style", &style);
        }
    }
}

/// Of `data:` addresses, too. Nothing is fetched from the network.
fn picture(src: &str, find: &mut dyn FnMut(&str) -> Option<Picture>) -> Option<Picture> {
    let src = src.trim();
    if src.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) {
        let (head, data) = src[5..].split_once(',')?;
        let b = if head.to_ascii_lowercase().ends_with(";base64") { base64(data.as_bytes()) } else { percent(data) };
        return (!b.is_empty()).then_some(Picture::Bytes(b));
    }
    find(src)
}

/// The file `src` names, seen from the folder `base`. None: on another machine.
pub fn local(src: &str, base: &Path) -> Option<PathBuf> {
    let src = match src.get(..8) {
        Some(s) if s.eq_ignore_ascii_case("file:///") => &src[if cfg!(windows) { 8 } else { 7 }..],
        _ => src,
    };
    let src = src.split(['?', '#']).next()?;
    let src = String::from_utf8_lossy(&percent(src)).replace('\\', "/");
    let scheme = src.find(':').is_some_and(|i| i > 1);
    if src.is_empty() || scheme || src.starts_with("//") {
        return None;
    }
    let mut p = base.to_path_buf();
    for c in Path::new(&src).components() {
        match c {
            Component::ParentDir => {
                p.pop();
            }
            Component::CurDir => {}
            c => p.push(c),
        }
    }
    Some(p)
}

pub fn percent(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = s.get(i + 1..i + 3).filter(|_| b[i] == b'%').and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    out
}

/// Either alphabet; what belongs to none (line ends) is skipped.
pub fn base64(b: &[u8]) -> Vec<u8> {
    let (mut out, mut bits, mut n) = (Vec::with_capacity(b.len() / 4 * 3), 0u32, 0);
    for c in b {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    out
}

/// `&name;` and `&#1;` as characters; unknown ones stay.
pub fn entities(s: &str) -> String {
    static NAMES: OnceLock<HashMap<&str, String>> = OnceLock::new();
    let names = || {
        NAMES.get_or_init(|| {
            let char = |h: &str| u32::from_str_radix(h, 16).ok().and_then(char::from_u32);
            include_str!("entities.txt").lines().filter_map(|l| l.split_once(' ')).map(|(n, c)| (n, c.split(' ').filter_map(char).collect())).collect()
        })
    };
    let mut out = String::with_capacity(s.len());
    let mut left = s;
    while let Some(i) = left.find('&') {
        out.push_str(&left[..i]);
        left = &left[i..];
        let end = left.bytes().take(40).position(|b| b == b';');
        let found = end.and_then(|end| {
            let name = &left[1..end];
            match name.strip_prefix('#') {
                Some(n) => {
                    let n = n.strip_prefix(['x', 'X']).map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok())?;
                    Some(char::from_u32(n).filter(|c| *c != '\0').unwrap_or(char::REPLACEMENT_CHARACTER).to_string())
                }
                None => names().get(name).cloned(),
            }
        });
        match (found, end) {
            (Some(c), Some(end)) => {
                out.push_str(&c);
                left = &left[end + 1..];
            }
            _ => {
                out.push('&');
                left = &left[1..];
            }
        }
    }
    out + left
}

/// Wider pictures are made smaller: no view shows more.
const SIDE: u32 = 2400;
const MAX_FILE: u64 = 64 << 20;

/// The picture as the view draws it, and the size it has in the page.
pub fn decode(p: &Picture) -> Option<(guirust::image::Image, (f32, f32))> {
    let bytes = match p {
        Picture::Bytes(b) => b.clone(),
        Picture::File(f) => {
            if std::fs::metadata(f).ok().filter(|m| m.is_file())?.len() > MAX_FILE {
                return None;
            }
            std::fs::read(f).ok()?
        }
    };
    // A decoder's bug on a crafted picture costs the picture, not the app.
    std::panic::catch_unwind(|| {
        if let Ok(info) = image::info(&bytes, None) {
            let img = image::decode(&bytes, None, &Limits { side: 30_000, bytes: 256 << 20 }).ok()?.upright(info.orientation);
            let size = (img.width() as f32, img.height() as f32);
            let img = if img.width() > SIDE || img.height() > SIDE { img.fitted(SIDE, SIDE, Filter::Triangle) } else { img }.to_rgba();
            return Some((guirust::image::Image::from_rgba(img.width() as usize, img.height() as usize, img.data()), size));
        }
        let (w, h) = guirust::image::Image::svg_size(&bytes).ok()?;
        // Twice its size: sharp on a fine screen, too.
        let k = (SIDE as f32 / w.max(h)).min(2.0);
        let px = |v: f32| (v * k).ceil().max(1.0) as u32;
        Some((guirust::image::Image::from_svg(&bytes, px(w), px(h)).ok()?, (w, h)))
    })
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(s: &str) -> String {
        clean(s, &mut |_| None).html
    }

    #[test]
    fn only_layout_stays() {
        assert_eq!(html("<p onclick='x()' ID=a>a<script>alert(1)</script>b<br/>&nbsp;&lt;c>"), "<p id=\"a\">ab<br>\u{a0}&lt;c&gt;</p>");
        assert_eq!(html("<b><i>x</b>y</i></div>"), "<b><i>x</i></b>y");
        assert_eq!(html("<ul><li>a<li>b</ul>"), "<ul><li>a</li><li>b</li></ul>");
        assert_eq!(html("<!-- x --><?php ?><form><textarea>t</textarea>1 < 2"), "1 &lt; 2");
        assert_eq!(html("<style>a{}</STYLE >x<iframe src=a>"), "x");
        assert_eq!(html("<a class=\"c1\" href='x&amp;y' target=_blank>q"), "<a class=\"c1\" href=\"x&amp;y\">q</a>");
        assert_eq!(html("<td align=CENTER colspan=2 rowspan=x>"), "<td style=\"text-align:center\" colspan=\"2\"></td>");
        assert_eq!(html(&"<div>".repeat(5000)).matches("<div>").count(), DEPTH);
        assert_eq!(html("<svg><a/></svg><a"), "&lt;a");
    }

    #[test]
    fn pictures() {
        let mut asked = Vec::new();
        let p = clean("<img src='data:image/png;base64,AAEC\n Aw=='><img src=a%20b.png width=50% height=20 alt='\"'><img src=http://x/y.png alt=gone>", &mut |s| {
            asked.push(s.to_string());
            local(s, Path::new("dir")).map(Picture::File)
        });
        assert_eq!(p.pictures, [Picture::Bytes(vec![0, 1, 2, 3]), Picture::File(Path::new("dir").join("a b.png"))]);
        assert_eq!(p.html, "<img alt=\"\"><img style=\"width:50%;height:20px;\" alt=\"&quot;\">gone");
        assert_eq!(asked, ["a%20b.png", "http://x/y.png"]);
    }

    /// An address must not make the system talk to another machine.
    #[test]
    fn files_of_this_machine_only() {
        let base = Path::new("/a/b");
        for s in ["//srv/share/x.png", "\\\\srv\\share\\x.png", "http://x/y", "%2F%2Fsrv/x", "%5c%5csrv\\x", "file://srv/x", "", "?x"] {
            assert_eq!(local(s, base), None, "{s}");
        }
        assert_eq!(local("./../c.png?raw=true", base), Some(Path::new("/a").join("c.png")));
        #[cfg(windows)]
        assert_eq!(local("file:///C:/x/y.png", base), Some("C:/x/y.png".into()));
        #[cfg(not(windows))]
        assert_eq!(local("file:///x/y.png", base), Some("/x/y.png".into()));
    }

    #[test]
    fn names() {
        assert_eq!(entities("&aacute;&#225;&#xE1;&no;&amp;&"), "ááá&no;&&");
        assert_eq!(base64(b"YWI-_w"), [b'a', b'b', b'>', 0xff]);
    }

    #[test]
    fn decoding() {
        let svg = Picture::Bytes(b"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='20'><rect width='10' height='20' fill='red'/></svg>".to_vec());
        assert_eq!(decode(&svg).map(|d| (d.0.w, d.0.h, d.1)), Some((20, 40, (10.0, 20.0))));
        assert!(decode(&Picture::Bytes(b"no picture".to_vec())).is_none());
        assert!(decode(&Picture::File("no/such.png".into())).is_none());
    }
}
