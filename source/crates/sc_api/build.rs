// The extension ABI is Rust's own, so host and extension must come from the same
// compiler: its version goes into `ABI`, checked when a library is loaded.
fn main() {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let v = std::process::Command::new(rustc)
        .arg("-V")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default();
    println!("cargo:rustc-env=SC_RUSTC={}", v.trim());
    println!("cargo:rerun-if-changed=build.rs");
}
