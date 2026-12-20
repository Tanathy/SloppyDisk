// The vendored OpenSSL objects name PDB files that its build never writes: MSVC
// would warn (LNK4099) once per object.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/IGNORE:4099");
    }
}
