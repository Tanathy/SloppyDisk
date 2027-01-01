//! Names chosen by pattern.

/// File mask: "*.txt *.doc|*.bak" (include|exclude, space or ; separated).
/// A leading '<' makes the rest a regular expression (case-insensitive).
pub struct Mask {
    inc: Vec<String>,
    exc: Vec<String>,
    re: Option<crate::regex::Regex>,
    bad: bool,
}

impl Mask {
    pub fn new(s: &str) -> Self {
        let s = s.trim();
        if let Some(r) = s.strip_prefix('<') {
            let re = crate::regex::Regex::new(&format!("(?i){r}")).ok();
            return Mask { inc: Vec::new(), exc: Vec::new(), bad: re.is_none(), re };
        }
        let (inc, exc) = s.split_once('|').unwrap_or((s, ""));
        let pats = |s: &str| s.split([' ', ';']).filter(|p| !p.is_empty()).map(str::to_lowercase).collect::<Vec<_>>();
        Mask { inc: pats(inc), exc: pats(exc), re: None, bad: false }
    }

    /// An invalid regular expression (it matches nothing).
    pub fn is_bad(&self) -> bool {
        self.bad
    }

    /// `lname`: the lower-case file name.
    pub fn matches(&self, lname: &str) -> bool {
        if self.bad {
            return false;
        }
        if let Some(re) = &self.re {
            return re.is_match(lname);
        }
        let hit = |ps: &[String]| ps.iter().any(|p| wild_match(p, lname));
        (self.inc.is_empty() || hit(&self.inc)) && !hit(&self.exc)
    }

    /// `lname` is one of those after the `|`.
    pub fn excludes(&self, lname: &str) -> bool {
        self.exc.iter().any(|p| wild_match(p, lname))
    }
}

/// DOS-style wildcard match (`*`, `?`) on lowercase names; `*.*` matches every name.
pub fn wild_match(pat: &str, name: &str) -> bool {
    if pat == "*.*" || pat == "*" {
        return true;
    }
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_choose_names() {
        let m = Mask::new("*.rs; *.toml | old* .git");
        for (name, hit, out) in [("a.rs", true, false), ("cargo.toml", true, false), ("old.rs", false, true), (".git", false, true), ("a.txt", false, false)] {
            assert_eq!((m.matches(name), m.excludes(name)), (hit, out), "{name}");
        }
        assert!(Mask::new("").matches("x") && Mask::new("*.*").matches("x") && Mask::new("<^a.*b$").matches("axb"));
        assert!(Mask::new("<(").is_bad() && !Mask::new("<(").matches("("));
    }
}
