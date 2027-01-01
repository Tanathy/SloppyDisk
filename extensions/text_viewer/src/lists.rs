//! Which files are texts, markdown and documents: the lists from `formats.ini`, or the user's own.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    Markdown,
    Document,
}

pub const KINDS: [(Kind, &str); 3] = [(Kind::Text, "text"), (Kind::Markdown, "markdown"), (Kind::Document, "document")];

/// As they are edited: names with spaces between them.
#[derive(Clone, PartialEq, Debug)]
pub struct Lists(pub [String; 3]);

struct Names([HashSet<String>; 3]);

/// The list as it comes with the extension.
pub fn default(kind: Kind) -> &'static str {
    static D: OnceLock<[String; 3]> = OnceLock::new();
    &D.get_or_init(|| {
        let of = |key: &str| value(include_str!("formats.ini"), key).unwrap_or_default();
        KINDS.map(|(kind, key)| {
            let mut all: Vec<String> = of(key).split_whitespace().map(name).collect();
            if kind == Kind::Text {
                let taken: HashSet<String> = [of("markdown"), of("document")].iter().flat_map(|l| l.split_whitespace()).map(name).collect();
                all.extend(crate::syntax::files().map(name).filter(|n| !taken.contains(n)));
            }
            all.sort();
            all.dedup();
            all.join(" ")
        })
    })[kind as usize]
}

fn value<'a>(ini: &'a str, key: &str) -> Option<&'a str> {
    ini.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim())
}

/// "*.TXT" and ".txt" are "txt".
fn name(s: &str) -> String {
    s.trim_start_matches(['*', '.']).to_lowercase()
}

fn names(list: &str) -> HashSet<String> {
    list.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')).map(name).filter(|n| !n.is_empty()).collect()
}

impl Lists {
    /// A list that is not in the file is the default one, so that it grows with new versions.
    fn parse(ini: &str) -> Lists {
        Lists(KINDS.map(|(kind, key)| value(ini, key).unwrap_or(default(kind)).to_string()))
    }

    fn ini(&self) -> String {
        KINDS.iter().filter(|(k, _)| names(&self.0[*k as usize]) != names(default(*k))).map(|(k, key)| format!("{key} = {}\n", self.0[*k as usize].split_whitespace().collect::<Vec<_>>().join(" "))).collect()
    }
}

impl Names {
    fn kind(&self, file: &str) -> Option<Kind> {
        let file = file.to_lowercase();
        let (whole, ext) = (name(&file), file.rsplit_once('.').map_or("", |x| x.1));
        // The whole name first: "cmakelists.txt" may be on another list than "txt".
        [&whole[..], ext].iter().find_map(|n| [Kind::Markdown, Kind::Document, Kind::Text].into_iter().find(|k| self.0[*k as usize].contains(*n)))
    }
}

type State = (Lists, Arc<Names>);

fn state() -> &'static RwLock<State> {
    static S: OnceLock<RwLock<State>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(with(Lists::parse(&std::fs::read_to_string(file()).unwrap_or_default()))))
}

fn with(l: Lists) -> State {
    let names = Names([0, 1, 2].map(|i| names(&l.0[i])));
    (l, Arc::new(names))
}

fn file() -> PathBuf {
    (sc_api::host().config_file)("text_viewer.ini")
}

pub fn get() -> Lists {
    state().read().unwrap_or_else(|e| e.into_inner()).0.clone()
}

pub fn set(l: Lists) {
    let _ = std::fs::write(file(), l.ini());
    *state().write().unwrap_or_else(|e| e.into_inner()) = with(l);
}

/// By the name of the file; None: on no list.
pub fn kind(file: &str) -> Option<Kind> {
    let names = state().read().unwrap_or_else(|e| e.into_inner()).1.clone();
    names.kind(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_own_lists() {
        let l = Lists::parse("");
        assert_eq!(l.ini(), "", "only what differs is kept");
        let n = with(l.clone()).1;
        for (file, kind) in [
            ("a.txt", Some(Kind::Text)),
            ("RUN.BAT", Some(Kind::Text)),
            ("x.cmd", Some(Kind::Text)),
            ("main.rs", Some(Kind::Text)),
            ("Makefile", Some(Kind::Text)),
            (".gitignore", Some(Kind::Text)),
            ("README", Some(Kind::Text)),
            ("README.md", Some(Kind::Markdown)),
            ("a.b.docx", Some(Kind::Document)),
            ("a.pdf", Some(Kind::Document)),
            ("a.exe", None),
            ("noname", None),
            ("", None),
        ] {
            assert_eq!(n.kind(file), kind, "{file}");
        }
        let mut own = l;
        own.0[0] = "*.TXT, .foo;bar\n  readme.md".into();
        let again = Lists::parse(&own.ini());
        assert_eq!(names(&again.0[0]), names(&own.0[0]));
        let n = with(again).1;
        assert_eq!([n.kind("a.foo"), n.kind("b.BAR"), n.kind("a.rs"), n.kind("readme.md"), n.kind("x.md")], [Some(Kind::Text), Some(Kind::Text), None, Some(Kind::Text), Some(Kind::Markdown)]);
        // An emptied list stays empty.
        own.0[1].clear();
        assert_eq!(Lists::parse(&own.ini()).0[1], "");
    }
}
