//! The app icon (src/icon.png) in the sizes in use: a resource of the exe (Explorer,
//! taskbar pinning) and the pixels src/appicon.rs embeds.

use image::{imageops::FilterType, ImageFormat, RgbaImage};
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=src/icon.png");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let png = image::load_from_memory(include_bytes!("src/icon.png")).unwrap().into_rgba8();
    let icon = |s: u32| image::imageops::resize(&png, s, s, FilterType::Lanczos3);
    let dir = std::env::var("OUT_DIR").unwrap();
    let dir = Path::new(&dir);
    for s in [32, 64] {
        std::fs::write(dir.join(format!("icon{s}.rgba")), icon(s).as_raw()).unwrap();
    }
    let out = dir.join("app.ico");
    std::fs::write(&out, ico(&[16, 24, 32, 48, 64, 256].map(icon))).unwrap();
    embed(&out);
}

#[cfg(windows)]
fn embed(ico: &std::path::Path) {
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico.to_str().unwrap());
    // Explorer: Properties -> Details.
    res.set("ProductName", "Sloppy Disk");
    res.set("FileDescription", "Sloppy Disk");
    res.set("ProductVersion", "0.89d");
    res.set("CompanyName", "Tanathy");
    res.set("LegalCopyright", "© 2026 Tanathy");
    res.compile().unwrap();
}

#[cfg(not(windows))]
fn embed(_ico: &std::path::Path) {}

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
