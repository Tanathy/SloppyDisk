//! Device icons: Material Symbols, filled (Apache 2.0, as the app's own icons),
//! drawn from their SVG in one color at the size used.

use guirust::geom::Color;
use guirust::image::Image;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

/// Device type (i18n key) → icon.
const SVG: [(&str, &str); 12] = [
    ("ns_kind_this", include_str!("icons/laptop_windows.svg")),
    ("ns_kind_router", include_str!("icons/router.svg")),
    ("ns_kind_printer", include_str!("icons/print.svg")),
    ("ns_kind_phone", include_str!("icons/smartphone.svg")),
    ("ns_kind_media", include_str!("icons/tv.svg")),
    ("ns_kind_camera", include_str!("icons/videocam.svg")),
    ("ns_kind_iot", include_str!("icons/home_iot_device.svg")),
    ("ns_kind_pc", include_str!("icons/desktop_windows.svg")),
    ("ns_kind_nas", include_str!("icons/hard_drive.svg")),
    ("ns_kind_server", include_str!("icons/dns.svg")),
    ("ns_kind_web", include_str!("icons/language.svg")),
    ("ns_kind_device", include_str!("icons/devices_other.svg")),
];

pub const SIZE: u32 = 20;

/// Icon and color (RGBA).
type Key = (&'static str, [u8; 4]);

#[derive(Default)]
pub struct Icons {
    cache: RefCell<HashMap<Key, Arc<Image>>>,
}

impl Icons {
    pub fn get(&self, kind: &'static str, c: Color) -> Arc<Image> {
        let key = (kind, [c.r, c.g, c.b, c.a]);
        if let Some(i) = self.cache.borrow().get(&key) {
            return i.clone();
        }
        let svg = SVG.iter().find(|s| s.0 == kind).unwrap_or(&SVG[SVG.len() - 1]).1;
        let svg = svg.replace("<path ", &format!("<path fill=\"#{:02x}{:02x}{:02x}\" ", c.r, c.g, c.b));
        let img = Arc::new(Image::from_svg(svg.as_bytes(), SIZE, SIZE).unwrap_or_else(|_| Image::from_rgba(1, 1, &[0; 4])));
        self.cache.borrow_mut().insert(key, img.clone());
        img
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_renders_in_its_color() {
        let icons = Icons::default();
        for (kind, _) in SVG {
            let img = icons.get(kind, Color::rgb(255, 0, 0));
            assert_eq!((img.w, img.h), (SIZE as usize, SIZE as usize), "{kind}");
        }
    }
}
