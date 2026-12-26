//! The app icon (src/icon.png) in the sizes in use: a resource of the exe (Explorer,
//! taskbar pinning) and the pixels src/appicon.rs embeds.

use image::{imageops::FilterType, ImageFormat, RgbaImage};
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=src/icon.png");
    println!("cargo:rerun-if-changed=build.rs");
    let png = image::load_from_memory(include_bytes!("src/icon.png")).unwrap().into_rgba8();
    let icon = |s: u32| image::imageops::resize(&png, s, s, FilterType::Lanczos3);
    let dir = std::env::var("OUT_DIR").unwrap();
    let dir = Path::new(&dir);
    for s in [32, 64] {
        std::fs::write(dir.join(format!("icon{s}.rgba")), icon(s).as_raw()).unwrap();
    }
    // The menu icon of the Linux package.
    icon(256).save(dir.join("icon256.png")).unwrap();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    embed(&ico(&[16, 24, 32, 48, 64, 256].map(icon)), &dir.join("app.res"));
}

/// Writes the compiled resource file (.res) itself; the linker takes it as it is.
fn embed(ico: &[u8], out: &Path) {
    // The empty entry marks a 32-bit resource file.
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, 0, &[]);
    entry(&mut res, RT_VERSION, 1, 0x30, 0x409, &version_info());
    icon_group(&mut res, ico);
    std::fs::write(out, res).unwrap();
    println!("cargo:rustc-link-arg={}", out.display());
}

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;

fn pad(v: &mut Vec<u8>) {
    v.resize(v.len().next_multiple_of(4), 0);
}

fn words(v: &mut Vec<u8>, w: &[u16]) {
    v.extend(w.iter().flat_map(|w| w.to_le_bytes()));
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// One resource: RESOURCEHEADER with numeric type and name, then the data.
fn entry(res: &mut Vec<u8>, kind: u16, id: u16, flags: u16, lang: u16, data: &[u8]) {
    res.extend((data.len() as u32).to_le_bytes());
    res.extend(32u32.to_le_bytes());
    words(res, &[0xffff, kind, 0xffff, id, 0, 0, flags, lang, 0, 0, 0, 0]);
    res.extend(data);
    pad(res);
}

/// Every picture of the .ico as its own resource, and the group that lists them.
fn icon_group(res: &mut Vec<u8>, ico: &[u8]) {
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut group = ico[..6].to_vec();
    for (dir, id) in ico[6..].chunks(16).take(count).zip(1..) {
        let u32_at = |p: usize| u32::from_le_bytes(dir[p..p + 4].try_into().unwrap()) as usize;
        let (len, start) = (u32_at(8), u32_at(12));
        entry(res, RT_ICON, id, 0x1010, 0x409, &ico[start..start + len]);
        // The group has the picture's id where the file has its offset.
        group.extend(&dir[..12]);
        words(&mut group, &[id]);
    }
    entry(res, RT_GROUP_ICON, 1, 0x1030, 0x409, &group);
}

/// VS_VERSIONINFO: the version numbers, the texts (Explorer: Properties -> Details), and their language.
fn version_info() -> Vec<u8> {
    let env = |k: &str| std::env::var(k).unwrap();
    let part = |k: &str| env(k).parse::<u16>().unwrap();
    let ms = [part("CARGO_PKG_VERSION_MINOR"), part("CARGO_PKG_VERSION_MAJOR")];
    let ls = [0, part("CARGO_PKG_VERSION_PATCH")];
    // VS_FIXEDFILEINFO: signature, structure version, file and product version,
    // flag mask, flags, VOS_NT_WINDOWS32, VFT_APP, subtype, date.
    let mut fixed = vec![0x04bd, 0xfeef, 0, 1];
    for w in [ms, ls, ms, ls, [0x3f, 0], [0, 0], [4, 4], [1, 0], [0, 0], [0, 0], [0, 0]] {
        fixed.extend(w);
    }
    let texts = [
        ("CompanyName", "Tanathy"),
        ("FileDescription", "Sloppy Disk"),
        ("FileVersion", &env("CARGO_PKG_VERSION")),
        ("LegalCopyright", "© 2026 Tanathy"),
        ("ProductName", "Sloppy Disk"),
        ("ProductVersion", "0.92a"),
    ]
    .map(|(k, v)| block(k, true, &wide(v), &[]));
    // 0 = no language, 0x4b0 = UTF-16.
    let strings = block("StringFileInfo", true, &[], &[block("000004b0", true, &[], &texts)]);
    let language = block("VarFileInfo", true, &[], &[block("Translation", false, &[0, 0x4b0], &[])]);
    block("VS_VERSION_INFO", false, &fixed, &[strings, language])
}

/// A node of the version resource. The value's length counts characters for text, bytes otherwise.
fn block(key: &str, text: bool, value: &[u16], children: &[Vec<u8>]) -> Vec<u8> {
    let mut v = Vec::new();
    words(&mut v, &[0, (value.len() * if text { 1 } else { 2 }) as u16, text as u16]);
    words(&mut v, &wide(key));
    if !value.is_empty() {
        pad(&mut v);
        words(&mut v, value);
    }
    for c in children {
        pad(&mut v);
        v.extend(c);
    }
    let len = v.len() as u16;
    v[..2].copy_from_slice(&len.to_le_bytes());
    v
}

/// ICO file: the 256 px image as PNG, smaller ones as 32-bit DIBs.
fn ico(icons: &[RgbaImage]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = icons.iter().map(|i| if i.width() >= 256 { png(i) } else { dib(i) }).collect();
    let mut v = Vec::new();
    v.extend_from_slice(&[0, 0, 1, 0]);
    v.extend_from_slice(&(icons.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * icons.len() as u32;
    for (icon, img) in icons.iter().zip(&images) {
        // 0 stands for 256.
        let b = icon.width() as u8;
        v.extend_from_slice(&[b, b, 0, 0, 1, 0, 32, 0]);
        v.extend_from_slice(&(img.len() as u32).to_le_bytes());
        v.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        v.extend_from_slice(&img);
    }
    v
}

fn png(icon: &RgbaImage) -> Vec<u8> {
    let mut v = std::io::Cursor::new(Vec::new());
    icon.write_to(&mut v, ImageFormat::Png).unwrap();
    v.into_inner()
}

/// Bottom-up BGRA rows, then the AND mask.
fn dib(icon: &RgbaImage) -> Vec<u8> {
    let (px, w, h) = (icon.as_raw(), icon.width(), icon.height());
    let mut v = Vec::new();
    // BITMAPINFOHEADER: height counts the colour rows and the mask rows.
    for x in [40u32, w, h * 2] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&[0u8; 24]);
    for y in (0..h).rev() {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            v.extend_from_slice(&[px[i + 2], px[i + 1], px[i], px[i + 3]]);
        }
    }
    // AND mask: all zero (alpha decides), rows padded to 32 bits.
    let row = w.div_ceil(32) * 4;
    v.resize(v.len() + (row * h) as usize, 0);
    v
}
