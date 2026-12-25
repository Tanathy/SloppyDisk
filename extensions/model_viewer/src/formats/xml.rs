//! XML as a stream of tags (large meshes) or as a tree.

use super::BAD;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

pub enum Tag<'a> {
    /// Name without its namespace.
    Open(&'a str, &'a Attrs<'a>),
    Text(&'a str),
    Close(&'a str),
}

pub struct Attrs<'a>(&'a BytesStart<'a>);

impl Attrs<'_> {
    /// By the name without its namespace.
    pub fn get(&self, name: &str) -> Option<String> {
        self.0.attributes().with_checks(false).flatten().find(|a| a.key.local_name().as_ref() == name.as_bytes()).map(|a| String::from_utf8_lossy(&a.value).into_owned())
    }
    pub fn num<T: std::str::FromStr>(&self, name: &str) -> Option<T> {
        let a = self.0.attributes().with_checks(false).flatten().find(|a| a.key.local_name().as_ref() == name.as_bytes())?;
        std::str::from_utf8(&a.value).ok()?.trim().parse().ok()
    }
}

pub fn walk(b: &[u8], mut f: impl FnMut(Tag) -> Result<(), &'static str>) -> Result<(), &'static str> {
    let mut r = Reader::from_reader(b);
    loop {
        match r.read_event().map_err(|_| BAD)? {
            Event::Eof => return Ok(()),
            Event::Start(e) => f(Tag::Open(&String::from_utf8_lossy(e.local_name().as_ref()), &Attrs(&e)))?,
            Event::Empty(e) => {
                let n = e.local_name();
                let n = String::from_utf8_lossy(n.as_ref());
                f(Tag::Open(&n, &Attrs(&e)))?;
                f(Tag::Close(&n))?;
            }
            Event::End(e) => f(Tag::Close(&String::from_utf8_lossy(e.local_name().as_ref())))?,
            Event::Text(t) => f(Tag::Text(&String::from_utf8_lossy(&t)))?,
            Event::CData(t) => f(Tag::Text(&String::from_utf8_lossy(&t)))?,
            _ => {}
        }
    }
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
                let attrs = a.0.attributes().with_checks(false).flatten().map(|a| (String::from_utf8_lossy(a.key.local_name().as_ref()).into_owned(), String::from_utf8_lossy(&a.value).into_owned())).collect();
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
