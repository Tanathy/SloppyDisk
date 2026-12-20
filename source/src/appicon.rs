// Compiled into the app and into build.rs: crate paths are not available here.

/// App icon (src/icon.png) scaled to `s`×`s` RGBA.
pub fn app_icon(s: u32) -> (Vec<u8>, u32, u32) {
    let png = image::load_from_memory_with_format(include_bytes!("icon.png"), image::ImageFormat::Png)
        .expect("src/icon.png")
        .into_rgba8();
    let px = image::imageops::resize(&png, s, s, image::imageops::FilterType::Lanczos3);
    (px.into_raw(), s, s)
}