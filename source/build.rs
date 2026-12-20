//! Windows: the exe gets the app icon as a resource (Explorer, taskbar pinning).
//! The pixels come from src/appicon.rs (src/icon.png), the same code the window icon uses.

include!("src/appicon.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/appicon.rs");
    println!("cargo:rerun-if-changed=src/icon.png");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.ico");
    std::fs::write(&out, ico(&[16, 24, 32, 48, 64, 256])).unwrap();
    embed(&out);
}

#[cfg(windows)]
fn embed(ico: &std::path::Path) {
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico.to_str().unwrap());
    // Explorer: Properties -> Details.
    res.set("ProductName", "Sloppy Disk");
    res.set("FileDescription", "Sloppy Disk");
    res.set("ProductVersion", "0.89b");
    res.set("CompanyName", "Tanathy");
    res.set("LegalCopyright", "© 2026 Tanathy");
    res.compile().unwrap();
}

#[cfg(not(windows))]
fn embed(_ico: &std::path::Path) {}

/// ICO file with uncompressed 32-bit BGRA images (bottom-up DIB + AND mask).
fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&s| dib(s)).collect();
    let mut v = Vec::new();
    v.extend_from_slice(&[0, 0, 1, 0]);
    v.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&s, img) in sizes.iter().zip(&images) {
        let b = if s >= 256 { 0 } else { s as u8 };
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

fn dib(s: u32) -> Vec<u8> {
    let (px, w, h) = app_icon(s);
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
