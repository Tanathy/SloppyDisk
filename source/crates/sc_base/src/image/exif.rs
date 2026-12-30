//! The orientation in Exif data, which is laid out as a TIFF file.

use super::tiff::Tags;

/// 1 when it is not told.
pub fn orientation(d: &[u8]) -> u8 {
    let d = d.strip_prefix(b"Exif\0\0").unwrap_or(d);
    let v = Tags::first(d).ok().and_then(|t| t.number(274));
    v.filter(|v| (1..=8).contains(v)).unwrap_or(1) as u8
}
