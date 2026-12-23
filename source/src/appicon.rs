/// App icon (src/icon.png, scaled by build.rs): straight RGBA, width, height.
pub fn icon_32() -> (Vec<u8>, u32, u32) {
    (include_bytes!(concat!(env!("OUT_DIR"), "/icon32.rgba")).to_vec(), 32, 32)
}

pub fn icon_64() -> (Vec<u8>, u32, u32) {
    (include_bytes!(concat!(env!("OUT_DIR"), "/icon64.rgba")).to_vec(), 64, 64)
}
