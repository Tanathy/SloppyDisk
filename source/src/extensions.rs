//! Extensions: every `extensions/<id>/extension.ini` next to the exe is loaded at start.
//! An extension is either data (a menu command, preview, column or folder source run
//! through external programs) or a native library (`type = native`, see sc_api).
//! External tools keep crashes out of the app; native libraries run at full speed
//! inside it.
//!
//! extension.ini keys:
//!   name, description
//!   type = tool | source | preview | column | native
//!   library = hex                    (native: hex.dll in the folder; see sc_api)
//!   formats = png jpg ...            (preview; `*` = every file)
//!   command = program "%F"          (preview: stdout in the third column as the cursor moves)
//!   label = Menu text                (tool)
//!   command = program "%F" ...       (tool; see `expand`)
//!   key = Ctrl+Shift+G               (tool: default shortcut, rebindable later)
//!   output = pane                    (tool: stdout in the third column)
//!   button = exec                    (tool: toolbar button with this style icon)
//!   label = Header text              (column; command prints `name<TAB>value` per entry)
//!   root = Drive bar label           (source)
//!   list = program "%P"              (source: prints `name<TAB>d|f<TAB>note` lines)
//!
//!
//! Tools and sources run through the `Plugin` interface (plugins/ini.rs).

use std::path::{Path, PathBuf};

pub enum Kind {
    Tool { label: String, command: String, keys: String, pane: bool, button: String },
    Source { root: String, list: String },
    Preview { formats: Vec<String>, command: String },
    Column { label: String, command: String },
    /// A Rust library implementing `sc_api::Plugin` (plugin.rs loads it).
    Native { library: String },
}

pub struct Extension {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Where its commands are in the Tools menu: one of `GROUPS`, or a name of its own.
    pub group: String,
    pub kind: Kind,
    pub dir: PathBuf,
}

pub fn load_all() -> Vec<Extension> {
    let Ok(rd) = std::fs::read_dir(crate::util::ext_dir()) else { return Vec::new() };
    let mut v: Vec<Extension> = rd.flatten().filter_map(|e| load_dir(&e.path())).collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

/// The id an extension had before (`replaces`), with its present one, of everything installed.
pub fn replaced() -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(crate::util::ext_dir()) else { return Vec::new() };
    let old = |e: &std::fs::DirEntry| {
        let text = std::fs::read_to_string(e.path().join("extension.ini")).ok()?;
        text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "replaces").map(|(_, v)| v.trim().to_string())
    };
    rd.flatten().filter_map(|e| Some((old(&e)?, e.file_name().to_string_lossy().into_owned()))).collect()
}

/// One extension folder (`<id>/extension.ini`).
pub fn load_dir(dir: &Path) -> Option<Extension> {
    let text = std::fs::read_to_string(dir.join("extension.ini")).ok()?;
    let id = dir.file_name()?.to_string_lossy().into_owned();
    let dir = dir.to_path_buf();
    {
        let (mut name, mut description, mut typ, mut formats, mut label, mut command) =
            (id.clone(), String::new(), String::new(), Vec::new(), String::new(), String::new());
        let (mut keys, mut pane, mut root, mut list, mut button) = (String::new(), false, String::new(), String::new(), String::new());
        let (mut library, mut group) = (String::new(), String::new());
        for line in text.lines() {
            let line = line.trim_start_matches('\u{feff}').trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((k, val)) = line.split_once('=') else { continue };
            let val = val.trim().to_string();
            let k = k.trim();
            match k {
                "name" => name = val,
                "description" => description = val,
                "type" => typ = val,
                "formats" => formats = val.split_whitespace().map(str::to_lowercase).collect(),
                "label" => label = val,
                "command" => command = val,
                "key" => keys = val,
                "output" => pane = val == "pane",
                "root" => root = val,
                "list" => list = val,
                "button" => button = val,
                "library" => library = val,
                "group" => group = val,
                _ => {}
            }
        }
        let kind = match typ.as_str() {
            "tool" if !command.is_empty() => Kind::Tool { label: if label.is_empty() { name.clone() } else { label }, command, keys, pane, button },
            "preview" if !command.is_empty() => Kind::Preview { formats, command },
            "column" if !command.is_empty() => Kind::Column { label: if label.is_empty() { name.clone() } else { label }, command },
            "source" if !list.is_empty() => Kind::Source { root: if root.is_empty() { name.clone() } else { root }, list },
            "native" => Kind::Native { library: if library.is_empty() { id.clone() } else { library } },
            _ => return None,
        };
        Some(Extension { id, name, description, group, kind, dir })
    }
}

/// Splits a command line at spaces; double quotes group.
pub fn split_args(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let (mut cur, mut quoted, mut any) = (String::new(), false, false);
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Splits a command template into program + args (double quotes group), then fills
/// placeholders per token: %F file, %N file name, %P active folder, %T other folder,
/// %S marked files (each as its own argument).
pub fn expand(template: &str, file: &Path, dir: &Path, other: &Path, selected: &[PathBuf]) -> Vec<String> {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out = Vec::new();
    for t in split_args(template) {
        if t == "%S" {
            out.extend(selected.iter().map(|p| p.to_string_lossy().into_owned()));
            continue;
        }
        out.push(
            t.replace("%F", &file.to_string_lossy())
                .replace("%N", &name)
                .replace("%P", &dir.to_string_lossy())
                .replace("%T", &other.to_string_lossy()),
        );
    }
    out
}

/// Runs an expanded command line (program + args) detached, in `dir`.
pub fn spawn(args: &[String], dir: &Path) -> std::io::Result<()> {
    let Some((prog, rest)) = args.split_first() else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty command"));
    };
    crate::util::detach(std::process::Command::new(prog).args(rest).current_dir(dir))
}

/// Runs `path` with an argument template (see `expand`) for `file`.
pub fn run_program(path: &str, args: &str, file: &Path, dir: &Path, other: &Path, selected: &[PathBuf]) -> std::io::Result<()> {
    let mut v = vec![path.trim().trim_matches('"').to_string()];
    v.extend(expand(args, file, dir, other, selected));
    spawn(&v, dir)
}

pub type Preset = (&'static str, &'static str, &'static str);

fn existing(candidates: &[Preset]) -> Vec<Preset> {
    let mut v: Vec<Preset> = Vec::new();
    for c in candidates {
        // Bare names (notepad.exe) are found on PATH, so they always count.
        let found = !c.1.contains(['/', '\\']) || Path::new(c.1).exists();
        if found && !v.iter().any(|x| x.0 == c.0) {
            v.push(*c);
        }
    }
    v
}

/// External viewers that exist on this machine: (label, path, args). Elsewhere the catalogue finds them.
pub fn viewer_presets() -> Vec<Preset> {
    if !cfg!(windows) {
        return Vec::new();
    }
    existing(
    &[
        ("IrfanView", r"C:\Program Files\IrfanView\i_view64.exe", "\"%F\""),
        ("IrfanView", r"C:\Program Files (x86)\IrfanView\i_view32.exe", "\"%F\""),
    ]
    )
}

/// External editors that exist on this machine: (label, path, args).
pub fn editor_presets() -> Vec<Preset> {
    if !cfg!(windows) {
        return Vec::new();
    }
    existing(
    &[
        ("Notepad", "notepad.exe", "\"%F\""),
        ("Notepad++", r"C:\Program Files\Notepad++\notepad++.exe", "\"%F\""),
        ("VS Code", "code.cmd", "\"%F\""),
    ]
    )
}
