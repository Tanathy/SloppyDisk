//! Data extensions (`extensions/<id>/extension.ini`) behind the same `Plugin`
//! interface as the built-in modules: one way into menus, keys, the third column
//! and the drive bar, whether an extension is Rust code or an external program.
//!
//! Tools run a command; with `output = pane` its output opens in the third column.
//! Sources list a virtual folder from a command's output, one entry a line:
//! `name<TAB>d|f<TAB>note` (only the name is required).

use crate::extensions::{expand, Extension, Kind};
use crate::plugin::{Command, Ctx, Outcome, Pane, Plugin, VEntry};
use guirust::text::Family;
use guirust::ui::{ScrollArea, Ui};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct IniExt {
    id: &'static str,
    name: String,
    description: String,
    kind: Kind,
    label: &'static str,
    keys: &'static str,
    /// Toolbar icon (style icon name); empty: no button.
    button: &'static str,
    /// Extension folder: commands run there unless they say otherwise.
    dir: PathBuf,
}

/// Leaked once at start: the plugin interface hands out `&'static str`.
fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

impl IniExt {
    /// Tools and sources become plugins; viewers stay with the app's F3 logic.
    pub fn from(x: Extension) -> Option<IniExt> {
        let (label, keys, button) = match &x.kind {
            Kind::Tool { label, keys, button, .. } => (leak(label), leak(keys), leak(button)),
            Kind::Source { root, .. } => (leak(root), "", ""),
            Kind::Preview { .. } => (leak(&x.name), "", ""),
            Kind::Column { label, .. } => (leak(label), "", ""),
            Kind::Native { .. } => return None,
        };
        Some(IniExt { id: leak(&x.id), name: x.name, description: x.description, kind: x.kind, label, keys, button, dir: x.dir })
    }

    /// `<id>:` followed by the source's own path ("/", "/a/b").
    fn prefix(&self) -> String {
        format!("{}:", self.id)
    }

    fn inner(&self, path: &Path) -> Option<String> {
        let s = path.to_string_lossy().replace('\\', "/");
        let rest = s.strip_prefix(&self.prefix())?;
        Some(if rest.is_empty() { "/".into() } else { rest.to_string() })
    }
}

impl Plugin for IniExt {
    fn id(&self) -> &'static str {
        self.id
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn description(&self) -> String {
        self.description.clone()
    }
    fn commands(&self) -> Vec<Command> {
        match self.kind {
            Kind::Tool { .. } => vec![Command { id: "run", label: self.label, keys: self.keys }],
            _ => Vec::new(),
        }
    }
    fn run(&self, _cmd: &str, ctx: &Ctx) -> Outcome {
        let Kind::Tool { command, pane, .. } = &self.kind else { return Outcome::None };
        let file = ctx.file.unwrap_or(ctx.dir);
        let args = expand(command, file, ctx.dir, ctx.other, ctx.selected);
        if !*pane {
            return match crate::extensions::spawn(&args, ctx.dir) {
                Ok(()) => Outcome::None,
                Err(e) => Outcome::Message(e.to_string()),
            };
        }
        // Output pane: the command runs on a thread, the pane fills when it ends.
        let out: Arc<Mutex<Option<String>>> = Default::default();
        let (slot, rp, dir) = (out.clone(), ctx.repaint.clone(), ctx.dir.to_path_buf());
        std::thread::spawn(move || {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(capture(&args, &dir));
            rp.request();
        });
        Outcome::Pane(Box::new(TextPane::new(self.label.to_string(), out)))
    }
    fn preview(&self, file: &Path, dir: &Path) -> Option<crate::plugin::PreviewJob> {
        let Kind::Preview { formats, command } = &self.kind else { return None };
        let ext = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !formats.iter().any(|f| f == "*" || *f == ext) {
            return None;
        }
        let args = expand(command, file, dir, dir, &[file.to_path_buf()]);
        let dir = dir.to_path_buf();
        Some(Box::new(move || capture(&args, &dir)))
    }
    fn column(&self) -> Option<&'static str> {
        matches!(self.kind, Kind::Column { .. }).then_some(self.label)
    }
    fn column_job(&self, dir: &Path) -> Option<crate::plugin::ColumnJob> {
        let Kind::Column { command, .. } = &self.kind else { return None };
        let args = expand(command, dir, dir, dir, &[]);
        let dir = dir.to_path_buf();
        Some(Box::new(move || {
            let text = run_out(&args, &dir).unwrap_or_default();
            text.lines().filter_map(|l| l.split_once('\t')).map(|(n, v)| (n.trim().to_lowercase(), v.trim().to_string())).collect()
        }))
    }
    fn toolbar(&self) -> Vec<(usize, &'static str)> {
        if self.button.is_empty() { Vec::new() } else { vec![(0, self.button)] }
    }
    fn roots(&self) -> Vec<(String, PathBuf)> {
        match self.kind {
            Kind::Source { .. } => vec![(self.label.to_string(), PathBuf::from(format!("{}/", self.prefix())))],
            _ => Vec::new(),
        }
    }
    fn list(&self, path: &Path) -> Option<std::io::Result<Vec<VEntry>>> {
        let Kind::Source { list, .. } = &self.kind else { return None };
        let inner = self.inner(path)?;
        let args = expand(list, Path::new(&inner), Path::new(&inner), Path::new(&inner), &[]);
        let text = run_out(&args, &self.dir).map_err(std::io::Error::other);
        Some(text.map(|t| {
            t.lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| {
                    let mut f = l.split('\t');
                    let name = f.next().unwrap_or("").trim().to_string();
                    let is_dir = f.next().is_some_and(|k| k.trim() == "d");
                    let note = f.next().unwrap_or("").trim().to_string();
                    let sub = format!("{}/{name}", inner.trim_end_matches('/'));
                    VEntry { path: PathBuf::from(format!("{}{sub}", self.prefix())), name, is_dir, note, size: 0, modified: None }
                })
                .collect()
        }))
    }
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        let inner = self.inner(path)?;
        let t = inner.trim_end_matches('/');
        let up = &t[..t.rfind('/')?];
        Some(PathBuf::from(format!("{}{}", self.prefix(), if up.is_empty() { "/" } else { up })))
    }
}

/// Stdout (or the error) of a command, for a pane.
fn capture(args: &[String], dir: &Path) -> String {
    match run_out(args, dir) {
        Ok(s) => s,
        Err(e) => e,
    }
}

fn run_out(args: &[String], dir: &Path) -> Result<String, String> {
    let (prog, rest) = args.split_first().ok_or("empty command")?;
    let mut c = std::process::Command::new(prog);
    c.args(rest).current_dir(dir).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        // No console window flashing up for a captured command.
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let o = c.output().map_err(|e| format!("{prog}: {e}"))?;
    let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
    if !o.status.success() {
        s.push_str(&String::from_utf8_lossy(&o.stderr));
    }
    Ok(s)
}

/// Hard wrap at `cols` characters (output text: no word boundaries to keep).
fn wrap(line: &str, cols: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= cols {
        return vec![line.to_string()];
    }
    chars.chunks(cols).map(|c| c.iter().collect()).collect()
}

/// A command's output in the third column (monospace, virtualized). New text put
/// into `out` replaces the shown lines (the automatic preview reuses one pane).
pub struct TextPane {
    title: String,
    out: Arc<Mutex<Option<String>>>,
    raw: Vec<String>,
    /// `raw` wrapped to the column, rebuilt when the width (in characters) changes.
    lines: Vec<String>,
    wrap_at: usize,
}

impl TextPane {
    pub fn new(title: String, out: Arc<Mutex<Option<String>>>) -> TextPane {
        TextPane { title, out, raw: Vec::new(), lines: Vec::new(), wrap_at: 0 }
    }
}

impl Pane for TextPane {
    fn title(&self) -> String {
        self.title.clone()
    }
    fn ui(&mut self, ui: &mut Ui) {
        let fs = crate::theme::l().font_size;
        if let Some(t) = self.out.lock().unwrap_or_else(|e| e.into_inner()).take() {
            self.raw = t.lines().map(|l| l.replace('\t', "    ")).collect();
            self.wrap_at = 0;
        }
        if self.raw.is_empty() {
            ui.label_dim(crate::i18n::tr("running"));
            return;
        }
        let cw = ui.painter().text_width(&"0".repeat(50), fs, Family::Monospace) / 50.0;
        let cols = ((ui.available_width() - 12.0) / cw.max(1.0)).floor().max(10.0) as usize;
        if cols != self.wrap_at {
            self.wrap_at = cols;
            self.lines = self.raw.iter().flat_map(|l| wrap(l, cols)).collect();
        }
        let lh = ui.painter().line_height(fs, Family::Monospace).ceil() + 2.0;
        let c = crate::theme::p();
        let h = ui.available_height();
        ScrollArea::vertical().id("ext_text").max_height(h).show_rows(ui, lh, self.lines.len(), |ui, range| {
            for i in range {
                let w = ui.available_width();
                let r = ui.allocate(guirust::geom::vec2(w, lh));
                ui.painter().with_clip(r).text(r.min, &self.lines[i], fs, Family::Monospace, c.text);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(list: &str) -> IniExt {
        let x = Extension {
            id: "demo".into(),
            name: "Demo".into(),
            description: String::new(),
            group: String::new(),
            kind: Kind::Source { root: "Demo".into(), list: list.into() },
            dir: std::env::temp_dir(),
        };
        IniExt::from(x).unwrap()
    }

    #[test]
    fn preview_matches_formats() {
        let cmd = if cfg!(windows) { "cmd /c echo hello" } else { "echo hello" };
        let x = Extension { id: "pv".into(), name: "Pv".into(), description: String::new(), group: String::new(), kind: Kind::Preview { formats: vec!["txt".into()], command: cmd.into() }, dir: std::env::temp_dir() };
        let p = IniExt::from(x).unwrap();
        let dir = std::env::temp_dir();
        assert!(p.preview(&dir.join("a.png"), &dir).is_none());
        let job = p.preview(&dir.join("a.TXT"), &dir).unwrap();
        assert_eq!(job().trim(), "hello");
    }

    #[test]
    fn column_values_by_name() {
        let cmd = if cfg!(windows) { "cmd /c \"echo Readme.MD\tnew& echo bad line\"" } else { "printf \"Readme.MD\tnew\nbad line\"" };
        let x = Extension { id: "col".into(), name: "Col".into(), description: String::new(), group: String::new(), kind: Kind::Column { label: "Git".into(), command: cmd.into() }, dir: std::env::temp_dir() };
        let p = IniExt::from(x).unwrap();
        assert_eq!(p.column(), Some("Git"));
        let map = p.column_job(&std::env::temp_dir()).unwrap()();
        assert_eq!(map.get("readme.md").map(String::as_str), Some("new"));
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn source_paths() {
        let s = source("x");
        assert_eq!(s.roots()[0].1, PathBuf::from("demo:/"));
        assert_eq!(s.parent(Path::new("demo:/a/b")), Some(PathBuf::from("demo:/a")));
        assert_eq!(s.parent(Path::new("demo:/a")), Some(PathBuf::from("demo:/")));
        assert_eq!(s.parent(Path::new("demo:/")), None);
        assert!(s.list(Path::new("C:/other")).is_none());
    }

    #[test]
    fn source_lists_command_output() {
        // One entry per output line; "d" marks a folder.
        let cmd = if cfg!(windows) { "cmd /c \"echo sub\td\tnote& echo file.txt\"" } else { "printf \"sub\td\tnote\nfile.txt\"" };
        let s = source(cmd);
        let v = s.list(Path::new("demo:/")).unwrap().unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "sub");
        assert!(v[0].is_dir);
        assert_eq!(v[0].note, "note");
        assert_eq!(v[0].path, PathBuf::from("demo:/sub"));
        assert!(!v[1].is_dir);
    }
}
