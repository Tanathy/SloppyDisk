//! The last settings and the saved ones, in sections of `key = value` lines.

use crate::compare::Opts;

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Pair {
    pub left: String,
    pub right: String,
    pub opts: Opts,
}

#[derive(Default, PartialEq, Debug)]
pub struct Settings {
    pub last: Opts,
    pub saved: Vec<(String, Pair)>,
}

impl Settings {
    pub fn read(text: &str) -> Settings {
        let mut s = Settings::default();
        // Before the first section: the last options.
        let mut now = Pair::default();
        let mut name: Option<String> = None;
        let close = |s: &mut Settings, name: Option<String>, p: Pair| match name {
            Some(n) => s.saved.push((n, p)),
            None => s.last = p.opts,
        };
        for l in text.lines().map(str::trim) {
            if let Some(n) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                close(&mut s, name.replace(n.into()), std::mem::take(&mut now));
            } else if let Some((k, v)) = l.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                let on = v == "1";
                match k {
                    "left" => now.left = v.into(),
                    "right" => now.right = v.into(),
                    "mask" => now.opts.mask = v.into(),
                    "subfolders" => now.opts.subfolders = on,
                    "content" => now.opts.content = on,
                    "ignore_date" => now.opts.ignore_date = on,
                    "mirror" => now.opts.mirror = on,
                    _ => {}
                }
            }
        }
        close(&mut s, name, now);
        s
    }

    pub fn write(&self) -> String {
        let opts = |o: &Opts| {
            let flags = [("subfolders", o.subfolders), ("content", o.content), ("ignore_date", o.ignore_date), ("mirror", o.mirror)];
            format!("mask = {}\n", o.mask) + &flags.iter().map(|(k, on)| format!("{k} = {}\n", u8::from(*on))).collect::<String>()
        };
        let mut out = opts(&self.last);
        for (n, p) in &self.saved {
            out += &format!("\n[{n}]\nleft = {}\nright = {}\n{}", p.left, p.right, opts(&p.opts));
        }
        out
    }

    /// In place of the one of this name.
    pub fn save(&mut self, name: &str, p: Pair) {
        let name = name.trim().to_string();
        match self.saved.iter_mut().find(|s| s.0 == name) {
            Some(s) => s.1 = p,
            None => self.saved.push((name, p)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_back() {
        let mut s = Settings { last: Opts { content: true, subfolders: false, ..Default::default() }, saved: Vec::new() };
        s.save("Photos = [all]", Pair { left: "D:/a = b".into(), right: "E:/".into(), opts: Opts { mask: "*.jpg | old".into(), mirror: true, ..Default::default() } });
        s.save("x", Pair::default());
        s.save(" x ", Pair { left: "l".into(), ..Default::default() });
        assert_eq!(s.saved.len(), 2);
        assert_eq!(Settings::read(&s.write()), s);
        assert_eq!(Settings::read(""), Settings::default());
    }
}
