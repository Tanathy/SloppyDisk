//! XML as a stream of tags (large meshes) or as a tree.

use std::borrow::Cow;

pub const BAD: &str = "damaged XML document";

pub enum Tag<'a> {
    /// Name without its namespace.
    Open(&'a str, &'a Attrs<'a>),
    Text(&'a str),
    Close(&'a str),
}

/// What stands in a tag behind its name.
pub struct Attrs<'a>(&'a [u8]);

impl<'a> Attrs<'a> {
    /// Names without their namespaces, and the values as they are written.
    fn each(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])> {
        let mut left = self.0;
        std::iter::from_fn(move || {
            let eq = left.iter().position(|b| *b == b'=')?;
            let name = left[..eq].trim_ascii();
            // A word without a value may stand before it.
            let name = name.rsplit(u8::is_ascii_whitespace).next().unwrap_or(name);
            let value = left[eq + 1..].trim_ascii_start();
            let (quote, value) = value.split_first().filter(|q| matches!(q.0, b'"' | b'\''))?;
            let end = find(value, *quote)?;
            left = &value[end + 1..];
            Some((local(name), &value[..end]))
        })
    }
    /// By the name without its namespace.
    pub fn get(&self, name: &str) -> Option<String> {
        self.each().find(|a| a.0 == name.as_bytes()).map(|a| plain(a.1).into_owned())
    }
    pub fn num<T: std::str::FromStr>(&self, name: &str) -> Option<T> {
        let a = self.each().find(|a| a.0 == name.as_bytes())?;
        std::str::from_utf8(a.1).ok()?.trim().parse().ok()
    }
}

fn find(b: &[u8], what: u8) -> Option<usize> {
    b.iter().position(|c| *c == what)
}

fn find_text(b: &[u8], what: &[u8]) -> Option<usize> {
    b.windows(what.len()).position(|w| w == what)
}

fn local(name: &[u8]) -> &[u8] {
    find(name, b':').map_or(name, |i| &name[i + 1..])
}

/// Text with its entities put in. Unknown ones stay as they are.
fn plain(b: &[u8]) -> Cow<'_, str> {
    let s = String::from_utf8_lossy(b);
    if !s.contains('&') {
        return s;
    }
    let (mut out, mut left) = (String::with_capacity(s.len()), &s[..]);
    while let Some(i) = left.find('&') {
        out.push_str(&left[..i]);
        left = &left[i..];
        let end = left.find(';');
        let c = end.and_then(|end| match &left[1..end] {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n => {
                let n = n.strip_prefix('#')?;
                char::from_u32(n.strip_prefix('x').map_or_else(|| n.parse(), |x| u32::from_str_radix(x, 16)).ok()?)
            }
        });
        let used = if let (Some(c), Some(end)) = (c, end) {
            out.push(c);
            end + 1
        } else {
            out.push('&');
            1
        };
        left = &left[used..];
    }
    out.push_str(left);
    out.into()
}

/// The end of a tag: a '>' that is not in a value.
fn tag_end(b: &[u8]) -> Option<usize> {
    let mut quote = None;
    b.iter().position(|c| {
        match quote {
            Some(q) if q == *c => quote = None,
            None if matches!(c, b'"' | b'\'') => quote = Some(*c),
            None => return *c == b'>',
            _ => {}
        }
        false
    })
}

/// The end of a document type, whose own declarations are tags too.
fn doctype_end(b: &[u8]) -> Option<usize> {
    let (mut at, mut depth) = (0, 0);
    while at < b.len() {
        at += match b[at] {
            b'<' if b[at..].starts_with(b"<!--") => find_text(&b[at + 4..], b"-->")? + 7,
            b'<' => {
                depth += 1;
                1
            }
            b'>' if depth == 0 => return Some(at),
            b'>' => {
                depth -= 1;
                1
            }
            q @ (b'"' | b'\'') => find(&b[at + 1..], q)? + 2,
            _ => 1,
        };
    }
    None
}

pub fn walk(b: &[u8], mut f: impl FnMut(Tag) -> Result<(), &'static str>) -> Result<(), &'static str> {
    let mut left = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b);
    // Names of the open tags, with their namespaces.
    let mut open: Vec<&[u8]> = Vec::new();
    while !left.is_empty() {
        let n = find(left, b'<').unwrap_or(left.len());
        if n > 0 {
            f(Tag::Text(&plain(&left[..n])))?;
            left = &left[n..];
            continue;
        }
        let used = if left.starts_with(b"<!--") {
            find_text(&left[4..], b"-->").ok_or(BAD)? + 7
        } else if left.starts_with(b"<![CDATA[") {
            let n = find_text(&left[9..], b"]]>").ok_or(BAD)?;
            f(Tag::Text(&String::from_utf8_lossy(&left[9..][..n])))?;
            n + 12
        } else if left.starts_with(b"<?") {
            find_text(&left[2..], b"?>").ok_or(BAD)? + 4
        } else if left.starts_with(b"<!") {
            doctype_end(&left[2..]).ok_or(BAD)? + 3
        } else if left.starts_with(b"</") {
            let n = find(left, b'>').ok_or(BAD)?;
            let name = left[2..n].trim_ascii_end();
            if open.pop() != Some(name) {
                return Err(BAD);
            }
            f(Tag::Close(&String::from_utf8_lossy(local(name))))?;
            n + 1
        } else {
            let n = tag_end(&left[1..]).ok_or(BAD)?;
            let tag = &left[1..=n];
            let (tag, empty) = tag.strip_suffix(b"/").map_or((tag, false), |t| (t, true));
            let (name, attrs) = tag.split_at(tag.iter().position(u8::is_ascii_whitespace).unwrap_or(tag.len()));
            let own = String::from_utf8_lossy(local(name));
            f(Tag::Open(&own, &Attrs(attrs)))?;
            if empty {
                f(Tag::Close(&own))?;
            } else {
                open.push(name);
            }
            n + 2
        };
        left = &left[used..];
    }
    Ok(())
}

#[derive(Default)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub kids: Vec<Node>,
}

/// Deeper trees are refused: they are walked by recursion.
pub const DEPTH: usize = 200;

pub fn tree(b: &[u8]) -> Result<Node, &'static str> {
    let mut stack = vec![Node::default()];
    walk(b, |t| {
        match t {
            Tag::Open(n, a) => {
                if stack.len() > DEPTH {
                    return Err(BAD);
                }
                let attrs = a.each().map(|(n, v)| (String::from_utf8_lossy(n).into_owned(), plain(v).into_owned())).collect();
                stack.push(Node { name: n.into(), attrs, ..Node::default() });
            }
            Tag::Text(t) => {
                if let Some(n) = stack.last_mut() {
                    n.text.push_str(t);
                }
            }
            Tag::Close(_) => {
                let n = stack.pop().ok_or(BAD)?;
                stack.last_mut().ok_or(BAD)?.kids.push(n);
            }
        }
        Ok(())
    })?;
    if stack.len() != 1 {
        return Err(BAD);
    }
    stack.pop().ok_or(BAD)?.kids.into_iter().next().ok_or(BAD)
}

impl Node {
    pub fn attr(&self, n: &str) -> Option<&str> {
        self.attrs.iter().find(|a| a.0 == n).map(|a| a.1.as_str())
    }
    pub fn kid(&self, n: &str) -> Option<&Node> {
        self.kids.iter().find(|k| k.name == n)
    }
    pub fn all<'a>(&'a self, n: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.kids.iter().filter(move |k| k.name == n)
    }
    /// This node and all under it.
    pub fn each<'a>(&'a self, f: &mut dyn FnMut(&'a Node)) {
        f(self);
        for k in &self.kids {
            k.each(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(s: &str) -> Result<String, &'static str> {
        let mut out = String::new();
        walk(s.as_bytes(), |t| {
            match t {
                Tag::Open(n, a) => {
                    out += &format!("<{n}");
                    a.each().for_each(|(k, v)| out += &format!(" {}={}", String::from_utf8_lossy(k), plain(v)));
                    out += ">";
                }
                Tag::Text(t) => out += t,
                Tag::Close(n) => out += &format!("</{n}>"),
            }
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn everything_in_a_document() {
        let s = "\u{feff}<?xml version='1.0'?><!DOCTYPE a [<!ENTITY b \"]>\"> <!-- ' > -->]>\
            <m:a x = '1>2' n:y=\"it's\"\n><b/><c z='&quot;&#65;&#x42;&amp;amp;&no;'/>1 &lt; 2<!-- <d> --><![CDATA[<&amp;>]]></m:a >";
        assert_eq!(told(s).unwrap(), "<a x=1>2 y=it's><b></b><c z=\"AB&amp;&no;></c>1 < 2<&amp;></a>");
        for n in (1..s.len()).filter(|n| s.is_char_boundary(*n)) {
            let _ = told(&s[..n]);
        }
    }

    #[test]
    fn damaged_documents() {
        for s in ["<a", "<a></b>", "</a>", "<a b='>", "<!-- <a/>", "<![CDATA[ ]>", "<?x", "<m:a></a>"] {
            assert!(told(s).is_err(), "{s}");
        }
        assert!(tree(b"<a><b></b>").is_err());
        assert!(tree("<a>".repeat(DEPTH + 1).as_bytes()).is_err());
        let t = tree(b"<a k='1'> t<b/>u</a>").unwrap_or_default();
        assert_eq!((t.attr("k"), &t.text[..], t.kids.len()), (Some("1"), " tu", 1));
    }
}
