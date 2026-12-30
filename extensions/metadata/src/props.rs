//! The Windows property system: every column Explorer offers (EXIF, sound, video,
//! document, version fields...), read by the format handlers Windows has.

use sc_base::com;
use sc_base::com::{out, out_text, wide, Guid, Key, Object, Raw, Variant};
use std::path::Path;
use std::sync::OnceLock;

const I_LIST: Guid = Guid::new(0x1f9fc1d0_c39b_4b26_817f_011967d3440e);
const I_DESCRIPTION: Guid = Guid::new(0x6f79d558_3e96_4549_a1d1_7d75d2288814);
const I_STORE: Guid = Guid::new(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);

#[link(name = "propsys")]
extern "system" {
    fn PSEnumeratePropertyDescriptions(filter: u32, id: *const Guid, out: *mut Raw) -> i32;
    fn PSGetPropertyDescriptionByName(name: *const u16, id: *const Guid, out: *mut Raw) -> i32;
    fn PSFormatForDisplayAlloc(key: *const Key, v: *const Variant, flags: u32, out: *mut *mut u16) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn SHGetPropertyStoreFromParsingName(path: *const u16, context: Raw, flags: u32, id: *const Guid, out: *mut Raw) -> i32;
}

pub struct Prop {
    pub key: Key,
    /// "System.Photo.FNumber"
    pub name: String,
    /// As Windows calls it, in the language of Windows.
    pub label: String,
}

/// COM for this thread; it stays, the readers' threads end with their folder.
fn com() {
    thread_local!(static ON: () = {
        let _ = com::start();
    });
    ON.with(|()| ());
}

/// Shown nowhere as a column by Windows, but worth one.
const MORE: &[&str] = &[
    "System.FileDescription", "System.FileVersion", "System.Software.ProductName", "System.Trademarks", "System.InternalName", "System.FileAllocationSize",
    "System.Photo.LensManufacturer", "System.Photo.LensModel", "System.Photo.Contrast", "System.Photo.Saturation", "System.Photo.Sharpness", "System.Photo.ExposureIndex",
    "System.Photo.FlashEnergy", "System.Photo.FlashManufacturer", "System.Photo.FlashModel", "System.Photo.GainControl", "System.Photo.Brightness", "System.Photo.CameraSerialNumber",
    "System.Photo.EXIFVersion", "System.Photo.PhotometricInterpretation", "System.Photo.ProgramMode", "System.Photo.MakerNote", "System.Photo.TranscodedForSync",
    "System.GPS.Altitude", "System.GPS.Date", "System.GPS.DOP", "System.GPS.ImgDirection", "System.GPS.Speed", "System.GPS.Satellites", "System.GPS.MapDatum",
    "System.Image.ColorSpace", "System.Image.CompressedBitsPerPixel", "System.Audio.IsVariableBitRate", "System.Audio.PeakValue", "System.Audio.StreamName",
    "System.Media.AuthorUrl", "System.Media.PromotionUrl", "System.Music.Lyrics", "System.Document.Template", "System.Document.Security", "System.Document.NoteCount",
];
/// About the list itself or the shell's own items: nothing a file could tell.
const NEVER: &[&str] = &["System.FileOperation.", "System.Tile.", "System.AppUserModel.", "System.Search.", "System.Item", "System.Size", "System.FileName", "System.FileExtension", "System.DateModified", "System.ComputerName", "System.Status", "System.Media.Thumbnail"];

/// The properties to choose from. The first call takes some 100 ms.
pub fn all() -> &'static [Prop] {
    static ALL: OnceLock<Vec<Prop>> = OnceLock::new();
    ALL.get_or_init(|| {
        com();
        const COLUMNS: u32 = 6;
        // Of an IPropertyDescription.
        let make = |d: Object| {
            let mut key = Key::default();
            // SAFETY: calls on a description we hold.
            let (name, label) = unsafe {
                com::check(com!(d, 3, (&mut key => *mut Key) -> i32)).ok()?;
                (out_text(|o| com!(d, 4, (o => *mut *mut u16) -> i32)).ok()?, out_text(|o| com!(d, 6, (o => *mut *mut u16) -> i32)).ok()?)
            };
            (!label.is_empty() && !NEVER.iter().any(|n| name.starts_with(n))).then_some(Prop { key, name, label })
        };
        let mut all: Vec<Prop> = Vec::new();
        // SAFETY: calls on a list we hold.
        unsafe {
            if let Ok(list) = out(|o| PSEnumeratePropertyDescriptions(COLUMNS, &I_LIST, o)) {
                let mut n = 0;
                com!(list, 3, (&mut n => *mut u32) -> i32);
                all.extend((0..n).filter_map(|i| out(|o| com!(list, 4, (i => u32, &I_DESCRIPTION => *const Guid, o => *mut Raw) -> i32)).ok()).filter_map(make));
            }
        }
        for n in MORE {
            // SAFETY: the name lives through the call.
            if let Ok(d) = out(|o| unsafe { PSGetPropertyDescriptionByName(wide(n).as_ptr(), &I_DESCRIPTION, o) }) {
                all.extend(make(d).filter(|p| !all.iter().any(|x| x.name == p.name)));
            }
        }
        all
    })
}

/// The heading a property stands under.
pub fn group(name: &str) -> &'static str {
    match name.split('.').nth(1).unwrap_or("") {
        "Photo" | "GPS" => "md_g_photo",
        "Image" => "md_g_image",
        "Music" => "md_g_music",
        "Audio" => "md_g_audio",
        "Video" => "md_g_video",
        "Media" | "DRM" => "md_g_media",
        "RecordedTV" => "md_g_tv",
        "Document" => "md_g_document",
        "Contact" => "md_g_contact",
        "Message" | "Communication" => "md_g_message",
        "Calendar" | "Task" => "md_g_calendar",
        "Software" | "FileVersion" | "Company" | "Trademarks" | "InternalName" | "OriginalFileName" => "md_g_program",
        "FileOwner" | "FileAttributes" | "FileAllocationSize" | "DateAccessed" | "DateCreated" | "Security" => "md_g_file",
        _ => "md_g_general",
    }
}

/// Said by some files only: a discovery offers it. The rest every file has.
pub fn telling(name: &str) -> bool {
    const EVERY: &[&str] = &["System.Document.DateCreated", "System.Document.DateSaved", "System.DRM.IsProtected", "System.Video.IsSpherical", "System.Video.IsStereo"];
    group(name) != "md_g_general" && group(name) != "md_g_file" && !EVERY.contains(&name) || ["System.Subject", "System.Keywords", "System.Language", "System.Rating", "System.Category"].contains(&name)
}

/// The values of `file` as Windows shows them, by the property's name, and what they sort by.
pub fn read(file: &Path, want: &[&'static Prop]) -> Vec<(&'static str, String, Option<f64>)> {
    com();
    const BEST_EFFORT_AND_SLOW: u32 = 0x40 | 0x10;
    // SAFETY: the name lives through the call.
    let Ok(store) = out(|o| unsafe { SHGetPropertyStoreFromParsingName(wide(file).as_ptr(), std::ptr::null_mut(), BEST_EFFORT_AND_SLOW, &I_STORE, o) }) else { return Vec::new() };
    let text = |p: &Prop| {
        let mut v = Variant::default();
        // SAFETY: a call on the store we hold; the value frees itself.
        let got = unsafe { com!(store, 5, (&p.key => *const Key, &mut v => *mut Variant) -> i32) };
        if got < 0 || v.is_empty() {
            return None;
        }
        // SAFETY: reads the value.
        let s = clean(&out_text(|o| unsafe { PSFormatForDisplayAlloc(&p.key, &v, 0, o) }).ok()?);
        let s = if matches!(p.name.as_str(), "System.Video.Compression" | "System.Audio.Format") { codec(&s) } else { s };
        (!s.is_empty()).then(|| (s, v.number()))
    };
    want.iter().filter_map(|p| text(p).map(|(s, n)| (p.name.as_str(), s, n))).collect()
}

/// Windows gives a codec as "{34363248-0000-0010-8000-00AA00389B71}": the first part is
/// its four letters, or a wave format tag (mmreg.h).
fn codec(guid: &str) -> String {
    let Some(n) = guid.get(1..9).and_then(|h| u32::from_str_radix(h, 16).ok()) else { return guid.into() };
    let known = match n {
        0x0001 => "PCM",
        0x0003 => "PCM float",
        0x0050 => "MPEG",
        0x0055 => "MP3",
        0x00FF | 0x1600 | 0x1610 => "AAC",
        0x0160..=0x0162 => "WMA",
        0x0163 => "WMA Lossless",
        0x2000 => "AC-3",
        0x2001 => "DTS",
        0x674F..=0x6771 => "Vorbis",
        0x704F => "Opus",
        0x6C61 => "ALAC",
        0xF1AC => "FLAC",
        _ => "",
    };
    let letters = n.to_le_bytes();
    if !known.is_empty() {
        known.into()
    } else if letters.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        String::from_utf8_lossy(&letters).trim().to_string()
    } else {
        guid.into()
    }
}

/// Without the marks Windows puts around dates and numbers for right-to-left text.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}')).collect::<String>().trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_have_names() {
        assert_eq!(codec("{34363248-0000-0010-8000-00AA00389B71}"), "H264");
        assert_eq!(codec("{00000055-0000-0010-8000-00AA00389B71}"), "MP3");
        assert_eq!(codec("{E06D8026-DB46-11CF-B4D1-00805F6CBBEA}"), "{E06D8026-DB46-11CF-B4D1-00805F6CBBEA}");
        assert_eq!(codec("x"), "x");
    }
}
