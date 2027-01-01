//! Comments on files, kept in the `descript.ion` of their folder: a line each, the name
//! (in quotes if it has a space), then the comment.

use sc_base::encoding::{detect, Encoding};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const FILE: &str = "descript.ion";
/// The key of the column.
pub const FIELD: &str = "comment";
/// What programs keep for themselves follows it.
const OWN: char = '\u{4}';

struct Entry {
    name: String,
    /// The comment and what follows `OWN`, as in the file.
    rest: String,
}

struct Comments {
    file: PathBuf,
    encoding: Option<Encoding>,
    mark: bool,
    all: Vec<Entry>,
}

fn parse(line: &str) -> Option<Entry> {
    let (name, rest) = match line.strip_prefix('"') {
        Some(l) => l.split_once('"')?,
        None => line.split_once([' ', '\t'])?,
    };
    (!name.is_empty()).then(|| Entry { name: name.into(), rest: rest.trim_start().into() })
}

fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.to_lowercase() == b.to_lowercase() } else { a == b }
}

impl Comments {
    fn read(dir: &Path) -> Comments {
        let file = dir.join(FILE);
        let b = std::fs::read(&file).unwrap_or_default();
        // That mark is a control character, which no text has.
        let encoding = detect(&b.iter().map(|b| if *b == OWN as u8 { b' ' } else { *b }).collect::<Vec<_>>()).filter(|_| !b.is_empty());
        let text = encoding.map(|e| e.read(&b)).unwrap_or_default();
        let mark = encoding.and_then(|e| e.write("", true)).is_some_and(|m| !m.is_empty() && b.starts_with(&m));
        Comments { file, encoding, mark, all: text.lines().filter_map(parse).collect() }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.all.iter().find(|e| same(&e.name, name)).map(|e| e.rest.as_str())
    }

    /// An empty one takes it away.
    fn put(&mut self, name: &str, rest: &str) {
        let at = self.all.iter().position(|e| same(&e.name, name));
        match at {
            Some(i) if rest.is_empty() => drop(self.all.remove(i)),
            Some(i) => self.all[i].rest = rest.into(),
            None if rest.is_empty() => {}
            None => self.all.push(Entry { name: name.into(), rest: rest.into() }),
        }
    }

    fn write(&self) -> io::Result<()> {
        if self.all.is_empty() {
            return match std::fs::remove_file(&self.file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let line = |e: &Entry| if e.name.contains([' ', '\t']) { format!("\"{}\" {}\r\n", e.name, e.rest) } else { format!("{} {}\r\n", e.name, e.rest) };
        let text: String = self.all.iter().map(line).collect();
        // What the old encoding does not know needs another one.
        let b = self.encoding.and_then(|e| e.write(&text, self.mark)).or_else(|| Encoding::named("UTF-8")?.write(&text, true)).ok_or(io::ErrorKind::InvalidData)?;
        let new = !self.file.exists();
        // Not created anew: a hidden file refuses that.
        std::fs::OpenOptions::new().write(true).create(new).truncate(true).open(&self.file)?.write_all(&b)?;
        if new {
            crate::attrs::mark_hidden(&self.file);
        }
        Ok(())
    }
}

fn split(path: &Path) -> Option<(&Path, String)> {
    Some((path.parent()?, path.file_name()?.to_string_lossy().into_owned()))
}

fn shown(rest: &str) -> &str {
    rest.split(OWN).next().unwrap_or("")
}

pub fn get(path: &Path) -> String {
    split(path).and_then(|(dir, name)| Comments::read(dir).get(&name).map(|r| shown(r).to_string())).unwrap_or_default()
}

/// Lowercase name → comment, as one line.
pub fn of_folder(dir: &Path) -> HashMap<String, String> {
    Comments::read(dir).all.into_iter().map(|e| (e.name.to_lowercase(), shown(&e.rest).replace("\\n", " "))).collect()
}

pub fn set(path: &Path, text: &str) -> io::Result<()> {
    let (dir, name) = split(path).ok_or(io::ErrorKind::InvalidInput)?;
    let mut c = Comments::read(dir);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let own = c.get(&name).and_then(|r| r.split_once(OWN)).map(|r| r.1.to_string()).filter(|_| !text.is_empty());
    c.put(&name, &own.map_or(text.clone(), |o| format!("{text}{OWN}{o}")));
    c.write()
}

/// Comments go after their files: to where each of `pairs` arrived, and away from what is
/// gone. A comment that cannot be written does not make the operation fail.
pub fn follow(pairs: &[(PathBuf, Option<PathBuf>)]) {
    let mut open: HashMap<PathBuf, (Comments, bool)> = HashMap::new();
    let mut known: HashMap<PathBuf, bool> = HashMap::new();
    for (from, to) in pairs {
        let Some((dir, name)) = split(from) else { continue };
        if !*known.entry(dir.into()).or_insert_with(|| dir.join(FILE).is_file()) || same(&name, FILE) {
            continue;
        }
        let here = open.entry(dir.into()).or_insert_with(|| (Comments::read(dir), false));
        let Some(rest) = here.0.get(&name).map(str::to_string) else { continue };
        let there = std::fs::symlink_metadata(from).ok();
        if let Some((d, n)) = to.as_deref().and_then(split) {
            let arrived = std::fs::symlink_metadata(to.as_deref().unwrap_or(d)).is_ok_and(|m| there.as_ref().is_none_or(|t| m.is_dir() && t.is_dir() || m.len() == t.len() && m.modified().ok() == t.modified().ok()));
            if arrived {
                if there.is_none() {
                    here.0.put(&name, "");
                    here.1 = true;
                }
                let target = open.entry(d.into()).or_insert_with(|| (Comments::read(d), false));
                target.0.put(&n, &rest);
                target.1 = true;
            }
        } else if there.is_none() {
            here.0.put(&name, "");
            here.1 = true;
        }
    }
    for (c, _) in open.into_values().filter(|c| c.1) {
        let _ = c.write();
    }
}

/// Renamed within their folders, maybe onto each other's old names.
pub fn renamed(pairs: &[(PathBuf, PathBuf)]) {
    let mut dirs: Vec<&Path> = pairs.iter().filter_map(|p| p.0.parent()).collect();
    dirs.sort();
    dirs.dedup();
    for dir in dirs.into_iter().filter(|d| d.join(FILE).is_file()) {
        let mut c = Comments::read(dir);
        let names = pairs.iter().filter(|p| p.0.parent() == Some(dir)).filter_map(|(a, b)| Some((split(a)?.1, b.as_path(), split(b)?.1)));
        let taken: Vec<_> = names.filter_map(|(a, b, n)| Some((c.get(&a)?.to_string(), a, b, n))).collect();
        taken.iter().for_each(|t| c.put(&t.1, ""));
        for (rest, _, to, name) in &taken {
            if to.parent() == Some(dir) {
                c.put(name, rest);
            } else if let Some(d) = to.parent() {
                let mut there = Comments::read(d);
                there.put(name, rest);
                let _ = there.write();
            }
        }
        if !taken.is_empty() {
            let _ = c.write();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc_comments_{name}_{}", std::process::id()));
        fs::create_dir_all(d.join("to")).unwrap();
        d
    }

    #[test]
    fn written_read_and_taken_away() {
        let d = folder("set");
        set(&d.join("a b.txt"), "első  megjegyzés").unwrap();
        set(&d.join("c.txt"), "second").unwrap();
        // The second write goes into a hidden file.
        assert_eq!(fs::read_to_string(d.join(FILE)).unwrap(), "\u{feff}\"a b.txt\" első megjegyzés\r\nc.txt second\r\n");
        #[cfg(windows)]
        assert!(std::os::windows::fs::MetadataExt::file_attributes(&fs::metadata(d.join(FILE)).unwrap()) & 2 != 0);
        assert_eq!(get(&d.join("a b.txt")), "első megjegyzés");
        set(&d.join("a b.txt"), "").unwrap();
        assert_eq!(of_folder(&d), HashMap::from([("c.txt".into(), "second".into())]));
        set(&d.join("c.txt"), " ").unwrap();
        assert!(!d.join(FILE).exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn what_others_wrote_stays() {
        let d = folder("own");
        // Latin-2, and a program's own data.
        fs::write(d.join(FILE), b"x.txt one\\ntwo\x04\xc2\r\ny.txt \xe1rv\xedz\r\n").unwrap();
        assert_eq!(of_folder(&d)["x.txt"], "one two");
        set(&d.join("x.txt"), "new").unwrap();
        let b = fs::read(d.join(FILE)).unwrap();
        assert!(b.starts_with(b"x.txt new\x04\xc2\r\n") && b.ends_with(b"y.txt \xe1rv\xedz\r\n"), "{b:?}");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn names_are_swapped() {
        let d = folder("swap");
        set(&d.join("a"), "one").unwrap();
        set(&d.join("b"), "two").unwrap();
        renamed(&[(d.join("a"), d.join("b")), (d.join("b"), d.join("a")), (d.join("x"), d.join("y"))]);
        assert_eq!(of_folder(&d), HashMap::from([("a".into(), "two".into()), ("b".into(), "one".into())]));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn they_go_with_their_files() {
        let d = folder("follow");
        for f in ["copied", "moved", "deleted", "stays"] {
            fs::write(d.join(f), f).unwrap();
            set(&d.join(f), f).unwrap();
        }
        fs::copy(d.join("copied"), d.join("to/copied")).unwrap();
        let t = fs::metadata(d.join("copied")).unwrap().modified().unwrap();
        fs::File::options().write(true).open(d.join("to/copied")).unwrap().set_modified(t).unwrap();
        fs::rename(d.join("moved"), d.join("to/moved")).unwrap();
        fs::remove_file(d.join("deleted")).unwrap();
        // Another file of the name was there, and was left alone.
        fs::write(d.join("to/stays"), "something else").unwrap();
        let to = |f: &str| (d.join(f), Some(d.join("to").join(f)));
        follow(&[to("copied"), to("moved"), to("stays"), (d.join("deleted"), None)]);
        let names = |d: &Path| {
            let mut v: Vec<String> = of_folder(d).into_keys().collect();
            v.sort();
            v
        };
        assert_eq!(names(&d), ["copied", "stays"]);
        assert_eq!(names(&d.join("to")), ["copied", "moved"]);
        fs::remove_dir_all(d).unwrap();
    }
}
