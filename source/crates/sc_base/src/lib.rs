//! Small basics shared by the app and its extensions, on std and the system's own calls.

pub mod blocks;
pub mod branch;
pub mod bzip2;
#[cfg(windows)]
pub mod com;
pub mod crc;
pub mod deflate;
pub mod dylib;
pub mod encoding;
pub mod image;
pub mod json;
pub mod lzma;
pub mod mask;
pub mod memfind;
#[cfg_attr(windows, path = "pick_windows.rs")]
#[cfg_attr(not(windows), path = "pick_linux.rs")]
pub mod pick;
pub mod ppmd;
pub mod regex;
pub mod sevenz;
pub mod space;
#[cfg(not(windows))]
pub mod sys;
pub mod tar;
pub mod time;
pub mod xml;
pub mod xz;
pub mod zip;
pub mod zstd;

#[cfg(windows)]
pub(crate) fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain([0]).collect()
}

#[cfg(not(windows))]
pub(crate) fn c_path(s: &std::ffi::OsStr) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::CString::new(s.as_bytes())?)
}
