/// App icon (src/icon.png, scaled to src/icons/): straight RGBA, width, height.
pub fn icon_32() -> (Vec<u8>, u32, u32) {
    (include_bytes!("icons/icon32.rgba").to_vec(), 32, 32)
}

pub fn icon_64() -> (Vec<u8>, u32, u32) {
    (include_bytes!("icons/icon64.rgba").to_vec(), 64, 64)
}
