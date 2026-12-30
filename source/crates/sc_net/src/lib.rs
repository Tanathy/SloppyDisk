//! Shared parts of the network extensions: an HTTP client, TLS client setup (system
//! verification, or none for testing against self-signed servers), byte formats (escapes, hex), a message log view and the page around it.

pub mod bytes;
pub mod http;
pub mod log;
pub mod page;
pub mod testing;
pub use sc_crypt::tls;

pub use log::{Dir, Log};

/// Local wall-clock time for log lines: "14:03:07.123".
pub fn now() -> String {
    sc_base::time::Local::now().format("%H:%M:%S%.3f")
}

/// Opens a web page in the default browser; anything but http and https is refused.
pub fn open_url(url: &str) -> std::io::Result<()> {
    if !http::Url::parse(url)?.scheme.starts_with("http") {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, url));
    }
    browse(url.trim())
}

#[cfg(windows)]
fn browse(url: &str) -> std::io::Result<()> {
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(hwnd: isize, op: *const u16, file: *const u16, args: *const u16, dir: *const u16, show: i32) -> isize;
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (op, file) = (wide("open"), wide(url));
    // SAFETY: NUL-terminated strings that outlive the call; 1 = SW_SHOWNORMAL.
    let r = unsafe { ShellExecuteW(0, op.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
    // Above 32 is success.
    if r > 32 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(not(windows))]
fn browse(url: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let mut c = Command::new("xdg-open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    std::thread::spawn(move || c.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_web_pages_are_opened() {
        for u in ["calc.exe", "file:///C:/Windows/notepad.exe", "C:\\a.exe", "ws://x/", ""] {
            assert!(super::open_url(u).is_err(), "{u}");
        }
    }
}
