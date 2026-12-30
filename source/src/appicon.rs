/// App icon (src/icon.png, scaled to src/icons/): straight RGBA, width, height.
pub fn icon_32() -> (Vec<u8>, u32, u32) {
    (include_bytes!("icons/icon32.rgba").to_vec(), 32, 32)
}

pub fn icon_64() -> (Vec<u8>, u32, u32) {
    (include_bytes!("icons/icon64.rgba").to_vec(), 64, 64)
}

/// The Ko-fi cup, on the About page.
fn kofi() -> &'static Arc<guirust::image::Image> {
    static CUP: std::sync::OnceLock<Arc<guirust::image::Image>> = std::sync::OnceLock::new();
    CUP.get_or_init(|| Arc::new(guirust::image::Image::from_png(include_bytes!("icons/kofi.png")).expect("embedded png")))
}
