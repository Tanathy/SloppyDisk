//! Markdown to HTML: CommonMark, with GitHub's tables, strikethrough, task lists, bare
//! links, footnotes and alerts, and front matter. HTML in the text goes through as it is:
//! the page is cleaned before it is shown (`page.rs`).

mod block;
mod inline;

use block::{Kind, Node};
use std::collections::HashMap;

/// Colours the code of a block: (language, code) to HTML; None: no such language.
pub type Paint<'a> = &'a dyn Fn(&str, &str) -> Option<String>;

/// Where `[label]: target "title"` points.
struct Target {
    url: String,
    title: Option<String>,
}

#[derive(Default)]
struct Refs {
    links: HashMap<String, Target>,
    /// Label to the number of the footnote, in the order they are first used.
    notes: HashMap<String, Option<usize>>,
    used: Vec<String>,
}

pub fn to_html(text: &str, paint: Paint) -> String {
    let mut out = String::with_capacity(text.len() * 5 / 4);
    let mut text = text;
    if let Some((head, rest)) = front_matter(text) {
        code(&mut out, "yaml", head, paint);
        text = rest;
    }
    let (nodes, mut refs) = block::parse(text);
    let mut w = Writer { nodes: &nodes, refs: &mut refs, paint, out, ids: HashMap::new() };
    w.kids(0, false);
    w.notes();
    w.out
}

/// The lines between two `---` at the very start.
fn front_matter(s: &str) -> Option<(&str, &str)> {
    let body = s.strip_prefix("---\n")?;
    // Otherwise it is a rule, and a heading may follow.
    if !body.lines().next().is_some_and(|l| l.contains(':') || l.starts_with('#')) {
        return None;
    }
    let mut at = 0;
    for l in body.split_inclusive('\n') {
        if matches!(l.trim_end(), "---" | "...") {
            return Some((&body[..at], &body[at + l.len()..]));
        }
        at += l.len();
    }
    None
}

/// Length of the tag, comment or declaration at the start of `s`.
pub fn tag_length(s: &str) -> Option<usize> {
    inline::html(s)
}

pub fn escape(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

fn code(out: &mut String, lang: &str, text: &str, paint: Paint) {
    out.push_str("<pre><code");
    if !lang.is_empty() {
        out.push_str(" class=\"language-");
        escape(lang, out);
        out.push('"');
    }
    out.push('>');
    match paint(lang, text) {
        Some(s) => out.push_str(&s),
        None => escape(text, out),
    }
    out.push_str("</code></pre>\n");
}

struct Writer<'a> {
    nodes: &'a [Node],
    refs: &'a mut Refs,
    paint: Paint<'a>,
    out: String,
    /// Anchors of headings, and how often each was there.
    ids: HashMap<String, usize>,
}

impl Writer<'_> {
    fn line(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn kids(&mut self, n: usize, tight: bool) {
        for i in 0..self.nodes[n].kids.len() {
            self.node(self.nodes[n].kids[i], tight);
        }
    }

    fn inline(&mut self, text: &str) {
        inline::write(text, self.refs, &mut self.out);
    }

    /// `tight`: paragraphs of a list without blank lines have no tags.
    fn node(&mut self, n: usize, tight: bool) {
        let node = &self.nodes[n];
        match &node.kind {
            Kind::Document => self.kids(n, false),
            Kind::Quote => {
                self.line();
                let alert = self.alert(n);
                if alert.is_none() {
                    self.out.push_str("<blockquote>\n");
                    self.kids(n, false);
                }
                self.line();
                self.out.push_str("</blockquote>\n");
            }
            Kind::List { ordered, start, tight, .. } => {
                self.line();
                let tag = if *ordered { "ol" } else { "ul" };
                self.out.push_str(&format!("<{tag}"));
                if *ordered && *start != 1 {
                    self.out.push_str(&format!(" start=\"{start}\""));
                }
                self.out.push_str(">\n");
                self.kids(n, *tight);
                self.out.push_str(&format!("</{tag}>\n"));
            }
            Kind::Item { task, .. } => {
                self.out.push_str(if task.is_some() { "<li class=\"ct\">" } else { "<li>" });
                if let Some(done) = task {
                    self.out.push_str(if *done { "<input type=\"checkbox\" disabled checked> " } else { "<input type=\"checkbox\" disabled> " });
                }
                self.kids(n, tight);
                self.out.push_str("</li>\n");
            }
            Kind::Paragraph => {
                if tight {
                    self.inline(&node.text);
                    // Something follows it in the item.
                    let of = &self.nodes[node.parent].kids;
                    if of.last() != Some(&n) {
                        self.out.push('\n');
                    }
                } else {
                    self.line();
                    self.out.push_str("<p>");
                    self.inline(&node.text);
                    self.out.push_str("</p>\n");
                }
            }
            Kind::Heading(level) => {
                self.line();
                let at = self.out.len();
                self.inline(&node.text);
                let inner = self.out.split_off(at);
                let id = self.anchor(&inner);
                self.out.push_str(&format!("<h{level} id=\"{id}\">{inner}</h{level}>\n"));
            }
            Kind::Code { info, .. } => {
                self.line();
                let info = inline::unescape(info);
                let lang = info.split_whitespace().next().unwrap_or("");
                code(&mut self.out, lang, &node.text, self.paint);
            }
            Kind::Html(_) => {
                self.line();
                self.out.push_str(node.text.trim_end_matches('\n'));
                self.out.push('\n');
            }
            Kind::Rule => {
                self.line();
                self.out.push_str("<hr />\n");
            }
            Kind::Table(aligns) => {
                self.line();
                self.table(&node.text, aligns);
            }
            Kind::Note(_) => {}
        }
    }

    fn table(&mut self, text: &str, aligns: &[Option<&'static str>]) {
        self.out.push_str("<table>\n");
        for (i, line) in text.lines().enumerate() {
            let tag = if i == 0 { "th" } else { "td" };
            self.out.push_str(["<thead>\n<tr>\n", "<tbody>\n<tr>\n", "<tr>\n"][i.min(2)]);
            let cells = block::cells(line);
            for (j, a) in aligns.iter().enumerate() {
                match a {
                    Some(a) => self.out.push_str(&format!("<{tag} align=\"{a}\">")),
                    None => self.out.push_str(&format!("<{tag}>")),
                }
                if let Some(c) = cells.get(j) {
                    self.inline(c);
                }
                self.out.push_str(&format!("</{tag}>\n"));
            }
            self.out.push_str(if i == 0 { "</tr>\n</thead>\n" } else { "</tr>\n" });
        }
        self.out.push_str(if text.lines().nth(1).is_some() { "</tbody>\n</table>\n" } else { "</table>\n" });
    }

    /// `> [!NOTE]`: a quote with a title. None: an ordinary quote, nothing written.
    fn alert(&mut self, n: usize) -> Option<()> {
        let first = *self.nodes[n].kids.first()?;
        let node = &self.nodes[first];
        let (head, rest) = node.text.split_once('\n').unwrap_or((&node.text, ""));
        let name = head.trim().strip_prefix("[!")?.strip_suffix(']')?;
        let title = ["Note", "Tip", "Important", "Warning", "Caution"].into_iter().find(|t| t.eq_ignore_ascii_case(name))?;
        if !matches!(node.kind, Kind::Paragraph) {
            return None;
        }
        self.out.push_str(&format!("<blockquote>\n<p><strong>{title}</strong></p>\n"));
        if !rest.trim().is_empty() {
            self.out.push_str("<p>");
            self.inline(rest);
            self.out.push_str("</p>\n");
        }
        for i in 1..self.nodes[n].kids.len() {
            self.node(self.nodes[n].kids[i], false);
        }
        Some(())
    }

    /// As GitHub names them: small letters, '-' for spaces, no punctuation, "-1" for a second one.
    fn anchor(&mut self, html: &str) -> String {
        let mut id = String::new();
        for c in inline::plain(html).chars() {
            match c {
                ' ' | '-' => id.push('-'),
                '_' => id.push('_'),
                c if c.is_alphanumeric() => id.extend(c.to_lowercase()),
                _ => {}
            }
        }
        let n = self.ids.entry(id.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            id.push_str(&format!("-{}", *n - 1));
        }
        id
    }

    /// The footnotes that were used. One may use another.
    fn notes(&mut self) {
        let mut i = 0;
        while let Some(label) = self.refs.used.get(i).cloned() {
            if i == 0 {
                self.line();
                self.out.push_str("<hr />\n<ol>\n");
            }
            i += 1;
            let found = self.nodes.iter().position(|n| matches!(&n.kind, Kind::Note(l) if *l == label));
            self.out.push_str(&format!("<li id=\"fn-{i}\">"));
            if let Some(n) = found {
                self.kids(n, true);
            }
            self.out.push_str(&format!(" <a href=\"#fnref-{i}\">↑</a></li>\n"));
        }
        if i > 0 {
            self.out.push_str("</ol>\n");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(s: &str) -> String {
        to_html(s, &|_, _| None)
    }

    #[test]
    fn blocks() {
        assert_eq!(html("# A *b*\n\ntext  \nmore\n"), "<h1 id=\"a-b\">A <em>b</em></h1>\n<p>text<br />\nmore</p>\n");
        assert_eq!(html("- a\n- b\n  1. c\n"), "<ul>\n<li>a</li>\n<li>b\n<ol>\n<li>c</li>\n</ol>\n</li>\n</ul>\n");
        assert_eq!(html("> a\nb\n\n***"), "<blockquote>\n<p>a\nb</p>\n</blockquote>\n<hr />\n");
        assert_eq!(html("```rs x\n<a>\n```"), "<pre><code class=\"language-rs\">&lt;a&gt;\n</code></pre>\n");
        assert_eq!(html("# A\n# A\n"), "<h1 id=\"a\">A</h1>\n<h1 id=\"a-1\">A</h1>\n");
    }

    #[test]
    fn github() {
        assert_eq!(
            html("|a|b|\n|:-|-:|\n|`x\\|y`|**2**|\n|1|\nend\n\nz"),
            "<table>\n<thead>\n<tr>\n<th align=\"left\">a</th>\n<th align=\"right\">b</th>\n</tr>\n</thead>\n<tbody>\n<tr>\n<td align=\"left\"><code>x|y</code></td>\n<td align=\"right\"><strong>2</strong></td>\n</tr>\n<tr>\n<td align=\"left\">1</td>\n<td align=\"right\"></td>\n</tr>\n<tr>\n<td align=\"left\">end</td>\n<td align=\"right\"></td>\n</tr>\n</tbody>\n</table>\n<p>z</p>\n"
        );
        assert_eq!(html("~~a~~ b~c"), "<p><del>a</del> b~c</p>\n");
        assert_eq!(html("- [x] a\n- [ ] b"), "<ul>\n<li class=\"ct\"><input type=\"checkbox\" disabled checked> a</li>\n<li class=\"ct\"><input type=\"checkbox\" disabled> b</li>\n</ul>\n");
        assert_eq!(html("see (https://x.org/a_(b)). www.y.org!"), "<p>see (<a href=\"https://x.org/a_(b)\">https://x.org/a_(b)</a>). <a href=\"http://www.y.org\">www.y.org</a>!</p>\n");
        assert_eq!(html("> [!TIP]\n> x"), "<blockquote>\n<p><strong>Tip</strong></p>\n<p>x</p>\n</blockquote>\n");
        assert_eq!(html("a[^1]\n\n[^1]: note\n"), "<p>a<sup><a href=\"#fn-1\" id=\"fnref-1\">1</a></sup></p>\n<hr />\n<ol>\n<li id=\"fn-1\">note <a href=\"#fnref-1\">↑</a></li>\n</ol>\n");
        assert_eq!(html("---\ntitle: x\n---\na"), "<pre><code class=\"language-yaml\">title: x\n</code></pre>\n<p>a</p>\n");
    }

    /// Nothing of this may take long, or overflow the stack.
    #[test]
    fn hostile() {
        for s in ["> ", "- ", "[", "![", "*a ", "**a*_", "<", "`", "](", "a*", "1. ", "|", "~", "&", "[a](", "\\", "<!--", "[^a]: ", "**x* "] {
            html(&s.repeat(20_000));
            html(&(s.repeat(3_000) + "\n").repeat(3));
        }
        let ticks: String = (1..400).map(|n| "`".repeat(n) + " ").collect();
        html(&ticks);
    }

    /// `SC_SPEC=<spec.json of CommonMark>`: every example, and which ones differ.
    #[test]
    #[ignore]
    fn commonmark() {
        let all = sc_base::json::parse(&std::fs::read_to_string(std::env::var("SC_SPEC").unwrap()).unwrap()).unwrap();
        // Ours alone: anchors.
        let plain = |s: &str| {
            let mut out = String::new();
            let mut left = s;
            while let Some(i) = left.find(" id=\"") {
                out.push_str(&left[..i]);
                left = &left[i + 5..];
                left = &left[left.find('"').map_or(0, |i| i + 1)..];
            }
            out + left
        };
        let mut bad = 0;
        for e in all.list() {
            let (md, want) = (e.get("markdown").unwrap().text(), e.get("html").unwrap().text());
            let got = html(md);
            if plain(&got) != want {
                bad += 1;
                println!("{} {}\n{md:?}\nwant {want:?}\ngot  {got:?}\n", e.get("example").unwrap().as_u64().unwrap(), e.get("section").unwrap().text());
            }
        }
        println!("{bad} of {} differ", all.list().len());
    }
}
