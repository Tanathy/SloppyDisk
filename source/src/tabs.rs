//! The folder tabs of one panel: which are open, locked and closed lately.

use std::path::{Path, PathBuf};

const CLOSED_MAX: usize = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Lock {
    #[default]
    Free,
    /// Another folder opens in a new tab.
    Fixed,
    /// Folders may change; selecting the tab goes back to its own.
    Home,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tab {
    pub path: PathBuf,
    /// Given by the user; empty: the folder's.
    pub name: String,
    pub lock: Lock,
    /// The folder a `Home` tab goes back to.
    home: PathBuf,
}

impl Tab {
    fn of(path: &Path) -> Tab {
        Tab { path: path.into(), ..Default::default() }
    }

    pub fn label(&self) -> String {
        let of = || self.path.file_name().map_or_else(|| self.path.to_string_lossy(), |n| n.to_string_lossy()).into_owned();
        let name = if self.name.is_empty() { of() } else { self.name.clone() };
        if self.lock == Lock::Free { name } else { format!("*{name}") }
    }

    /// Where selecting the tab leads.
    fn target(&self) -> &Path {
        if self.lock == Lock::Home { &self.home } else { &self.path }
    }
}

/// Never empty.
pub struct Tabs {
    list: Vec<Tab>,
    at: usize,
    /// The newest first.
    closed: Vec<Tab>,
}

impl Default for Tabs {
    fn default() -> Self {
        Tabs { list: vec![Tab::default()], at: 0, closed: Vec::new() }
    }
}

impl Tabs {
    pub fn list(&self) -> &[Tab] {
        &self.list
    }
    pub fn at(&self) -> usize {
        self.at
    }
    pub fn closed(&self) -> &[Tab] {
        &self.closed
    }

    /// The panel shows `path` now.
    pub fn went(&mut self, path: &Path) {
        let t = &self.list[self.at];
        if t.lock == Lock::Fixed && t.path != path {
            self.open(path, true);
        } else {
            self.list[self.at].path = path.into();
        }
    }

    /// A new tab after the current one.
    pub fn open(&mut self, path: &Path, activate: bool) {
        self.insert(Tab::of(path), activate);
    }

    fn insert(&mut self, t: Tab, activate: bool) {
        self.list.insert(self.at + 1, t);
        self.at += usize::from(activate);
    }

    /// The folder to show after it.
    pub fn select(&mut self, i: usize) -> PathBuf {
        self.at = i.min(self.list.len() - 1);
        let t = &mut self.list[self.at];
        t.path = t.target().into();
        t.path.clone()
    }

    /// The last one and the locked ones stay. True: another tab is the current one.
    pub fn close(&mut self, i: usize) -> bool {
        self.keep(|k, _| k != i)
    }

    pub fn close_others(&mut self) {
        let at = self.at;
        self.keep(|k, _| k == at);
    }

    /// Of the tabs of one folder one stays: the current, else the first.
    pub fn close_same(&mut self) {
        let (at, all) = (self.at, self.list.clone());
        self.keep(|k, t| k == at || (t.path != all[at].path && all[..k].iter().all(|o| o.path != t.path)));
    }

    fn keep(&mut self, stays: impl Fn(usize, &Tab) -> bool) -> bool {
        let (mut left, mut at, mut lost) = (Vec::new(), 0, false);
        let n = self.list.len();
        for (k, t) in std::mem::take(&mut self.list).into_iter().enumerate() {
            if k == self.at {
                at = left.len();
            }
            if t.lock != Lock::Free || stays(k, &t) || (left.is_empty() && k + 1 == n) {
                left.push(t);
            } else {
                lost |= k == self.at;
                self.closed.insert(0, t);
            }
        }
        self.closed.truncate(CLOSED_MAX);
        // The one before a closed tab becomes the current one.
        self.at = if lost { at.saturating_sub(1) } else { at };
        self.list = left;
        lost
    }

    /// The `k`th of `closed` again, as it was; the folder to show.
    pub fn reopen(&mut self, k: usize) -> Option<PathBuf> {
        let t = (k < self.closed.len()).then(|| self.closed.remove(k))?;
        self.insert(t, true);
        Some(self.select(self.at))
    }

    /// A dragged tab takes the place of another.
    pub fn shift(&mut self, from: usize, to: usize) {
        let t = self.list.remove(from);
        self.list.insert(to, t);
        self.at = match self.at {
            a if a == from => to,
            a if from < a && a <= to => a - 1,
            a if to <= a && a < from => a + 1,
            a => a,
        };
    }

    pub fn lock(&mut self, i: usize, l: Lock) {
        if let Some(t) = self.list.get_mut(i) {
            t.lock = l;
            t.home = t.path.clone();
        }
    }

    pub fn rename(&mut self, i: usize, name: &str) {
        if let Some(t) = self.list.get_mut(i) {
            t.name = name.trim().replace('|', " ");
        }
    }

    /// One line each for the settings: current, lock, name, folder.
    pub fn lines(&self) -> Vec<String> {
        self.list.iter().enumerate().map(|(i, t)| format!("{}|{}|{}|{}", u8::from(i == self.at), t.lock as u8, t.name, t.target().display())).collect()
    }

    /// The tabs of `lines`, with `path` shown in the current one.
    pub fn restore(lines: &[String], path: &Path) -> Tabs {
        let (mut list, mut at) = (Vec::new(), 0);
        for l in lines {
            let mut v = l.splitn(4, '|');
            let (Some(on), Some(lock), Some(name), Some(dir)) = (v.next(), v.next(), v.next(), v.next()) else { continue };
            if on == "1" {
                at = list.len();
            }
            let lock = [Lock::Free, Lock::Fixed, Lock::Home].into_iter().find(|l| (*l as u8).to_string() == lock).unwrap_or_default();
            list.push(Tab { path: dir.into(), name: name.into(), lock, home: dir.into() });
        }
        let mut t = if list.is_empty() { Tabs::default() } else { Tabs { list, at, closed: Vec::new() } };
        t.went(path);
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(names: &str, at: usize) -> Tabs {
        Tabs { list: names.chars().map(|c| Tab::of(Path::new(&c.to_string()))).collect(), at, closed: Vec::new() }
    }

    /// The labels, the current one in brackets.
    fn told(t: &Tabs) -> String {
        t.list.iter().enumerate().map(|(i, x)| if i == t.at { format!("[{}]", x.label()) } else { x.label() }).collect()
    }

    #[test]
    fn closing() {
        let mut t = tabs("abcd", 2);
        assert!(!t.close(0) && told(&t) == "b[c]d");
        assert!(t.close(1) && told(&t) == "[b]d");
        assert!(t.close(0) && told(&t) == "[d]");
        assert!(!t.close(0) && told(&t) == "[d]", "the last one stays");
        assert_eq!(t.reopen(0), Some("b".into()));
        assert_eq!((told(&t).as_str(), t.closed.len()), ("d[b]", 2));
        assert_eq!(t.reopen(7), None);
        let mut t = tabs("abacab", 2);
        t.close_same();
        assert_eq!(told(&t), "b[a]c");
        t.lock(0, Lock::Fixed);
        t.close_others();
        assert_eq!(told(&t), "*b[a]");
        assert!(!t.close(0) && told(&t) == "*b[a]", "a locked one stays");
    }

    #[test]
    fn locks() {
        let mut t = tabs("ab", 0);
        t.lock(0, Lock::Fixed);
        t.went(Path::new("a"));
        assert_eq!(told(&t), "[*a]b");
        t.went(Path::new("x"));
        assert_eq!(told(&t), "*a[x]b", "another folder in a new tab");
        t.lock(1, Lock::Home);
        t.went(Path::new("y"));
        assert_eq!(told(&t), "*a[*y]b");
        assert_eq!(t.select(1), Path::new("x"));
        t.lock(1, Lock::Free);
        t.went(Path::new("z"));
        assert_eq!(told(&t), "*a[z]b");
    }

    #[test]
    fn dragging() {
        for (from, to, want) in [(0, 2, "b[c]ad"), (3, 0, "dab[c]"), (2, 0, "[c]abd"), (2, 3, "abd[c]"), (0, 1, "ba[c]d")] {
            let mut t = tabs("abcd", 2);
            t.shift(from, to);
            assert_eq!(told(&t), want, "{from} {to}");
        }
    }

    #[test]
    fn kept_between_runs() {
        let mut t = tabs("abc", 1);
        t.rename(0, " my|own ");
        t.lock(1, Lock::Home);
        t.lock(2, Lock::Fixed);
        t.went(Path::new("deep"));
        let back = Tabs::restore(&t.lines(), Path::new("b"));
        assert_eq!(told(&back), "my own[*b]*c");
        assert_eq!(told(&Tabs::restore(&[], Path::new("q"))), "[q]");
        // The current one's folder is gone: what is shown instead does not replace a locked tab.
        t.select(2);
        assert_eq!(told(&Tabs::restore(&t.lines(), Path::new("q"))), "my own*b*c[q]");
    }
}
