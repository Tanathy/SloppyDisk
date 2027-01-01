//! File icons from `data/styles/<style>/icons/*.png`, falling back to `styles/.default/icons/`.
//! Lookup for a file: `<ext>.png` → `<category>.png` (filetypes.ini) → `file.png`.
//! Folders: `folder.png`, the ".." entry: `parent.png` → `folder.png`.
//! Images and misses are cached, so the per-frame cost is a hash lookup.

use crate::theme::BASE_STYLE;
use crate::util::{data_dir, ext_dir};
use guirust::geom::Color;
use guirust::image::Image;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

type Icon = Option<Arc<Image>>;

pub struct Icons {
    dirs: [PathBuf; 2],
    cache: HashMap<String, Icon>,
    /// White UI icons recolored, keyed by (name, rgba).
    tinted: HashMap<(String, u32), Icon>,
    /// Lowercase extension -> category name.
    types: HashMap<String, String>,
    /// Lowercase extension -> resolved icon, so rows never re-run the fallback chain.
    by_ext: HashMap<String, Icon>,
}

impl Icons {
    pub fn new(style: &str) -> Self {
        let root = data_dir("styles");
        let mut types = HashMap::new();
        // Base first, so the style's own filetypes.ini can override lines.
        for dir in [BASE_STYLE, style] {
            let Ok(text) = std::fs::read_to_string(root.join(dir).join("filetypes.ini")) else { continue };
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('#') {
                    continue;
                }
                if let Some((cat, exts)) = line.split_once('=') {
                    for e in exts.split_whitespace() {
                        types.insert(e.to_lowercase(), cat.trim().to_string());
                    }
                }
            }
        }
        Icons {
            dirs: [root.join(style).join("icons"), root.join(BASE_STYLE).join("icons")],
            cache: HashMap::new(),
            tinted: HashMap::new(),
            types,
            by_ext: HashMap::new(),
        }
    }

    fn load(&self, name: &str) -> Option<Image> {
        // "tb_<extension>.<command>": the extension brings its own, a style may replace it.
        let own = name.strip_prefix("tb_").and_then(|n| n.split_once('.')).map(|(ext, cmd)| ext_dir().join(ext).join("icons").join(format!("{cmd}.png")));
        self.dirs.iter().map(|d| d.join(format!("{name}.png"))).chain(own).find_map(|f| Image::from_png(&std::fs::read(f).ok()?).ok())
    }

    fn get(&mut self, name: &str) -> Icon {
        if let Some(t) = self.cache.get(name) {
            return t.clone();
        }
        let img = self.load(name).map(Arc::new);
        self.cache.insert(name.to_string(), img.clone());
        img
    }

    /// UI icon by file stem (e.g. "tb_copy", "drive"), same style → .default fallback.
    pub fn named(&mut self, name: &str) -> Icon {
        self.get(name)
    }

    /// A white UI icon multiplied by `tint` (toolbar, drive buttons).
    pub fn tinted(&mut self, name: &str, tint: Color) -> Icon {
        let key = (name.to_string(), u32::from_be_bytes([tint.r, tint.g, tint.b, tint.a]));
        if let Some(t) = self.tinted.get(&key) {
            return t.clone();
        }
        let img = self.load(name).map(|mut i| {
            // Premultiplied: the colours take the tint's alpha too.
            let m = |v: u8, t: u8| ((v as u32 * t as u32 * tint.a as u32 + 32512) / 65025) as u8;
            for px in &mut i.px {
                *px = [m(px[0], tint.r), m(px[1], tint.g), m(px[2], tint.b), m(px[3], 255)];
            }
            Arc::new(i)
        });
        self.tinted.insert(key, img.clone());
        img
    }

    /// `ext` must be lowercase.
    pub fn for_entry(&mut self, is_dir: bool, is_parent: bool, ext: &str) -> Icon {
        if is_parent {
            return self.get("parent").or_else(|| self.get("folder"));
        }
        if is_dir {
            return self.get("folder");
        }
        if let Some(t) = self.by_ext.get(ext) {
            return t.clone();
        }
        let mut t = if ext.is_empty() { None } else { self.get(ext) };
        if t.is_none() {
            if let Some(cat) = self.types.get(ext).cloned() {
                t = self.get(&cat);
            }
        }
        let t = t.or_else(|| self.get("file"));
        self.by_ext.insert(ext.to_string(), t.clone());
        t
    }
}
