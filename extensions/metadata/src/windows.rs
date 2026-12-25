//! What Windows itself says of a file: its rights, its signature, its property system.

use crate::{access, props, sign, Fields, OWN, PROGRAMS, R};
use sc_api::{tr, Field};
use std::fs::File;
use std::path::Path;

pub const DESCRIPTION: &str = "md_desc";

/// Every field of ours can be told here.
pub fn has(_: &str) -> bool {
    true
}

/// Formats left to the property system.
pub fn content(_: &str, _: &mut File, _: &mut Fields) -> R<()> {
    Ok(())
}

pub fn fields() -> Vec<Field> {
    // What Windows calls the same is one field with ours.
    let theirs = props::all().iter().filter(|p| !OWN.iter().any(|o| o.2.contains(&p.name.as_str())));
    theirs.map(|p| Field { key: p.name.clone(), label: p.label.clone(), group: tr(props::group(&p.name)).into() }).collect()
}

pub fn access(file: &Path, wants: &dyn Fn(&str) -> bool, f: &mut Fields) {
    access::read(file, wants, f);
}

/// Its content is not on this PC: reading it would download it.
pub fn in_cloud(file: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN};
    let far = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    std::fs::symlink_metadata(file).is_ok_and(|m| m.file_attributes() & far.0 != 0)
}

/// Others that can be signed.
const SIGNED: &[&str] = &["msi", "msix", "appx", "msixbundle", "appxbundle", "cab", "cat", "msu", "msp", "ps1", "psm1", "psd1", "vbs", "js"];

/// The signature, then the property system.
pub fn values(file: &Path, ext: &str, want: &[String], f: &mut Fields) {
    let wants = |k: &str| want.is_empty() || want.iter().any(|w| w == k);
    if (PROGRAMS.contains(&ext) || SIGNED.contains(&ext)) && sign::FIELDS.iter().any(|k| wants(k)) {
        sign::read(file, f);
    }
    properties(file, want, f);
}

/// The properties of Windows: those asked for, and those that fill in for a field of
/// ours the file's own reader did not find.
fn properties(file: &Path, want: &[String], f: &mut Fields) {
    let missing: Vec<_> = OWN.iter().filter(|o| !o.2.is_empty() && (want.is_empty() || want.iter().any(|w| w == o.0)) && !f.0.iter().any(|v| v.0 == o.0)).collect();
    let used = |p: &props::Prop| missing.iter().any(|o| o.2.contains(&p.name.as_str()));
    let pick: Vec<&props::Prop> = props::all().iter().filter(|p| used(p) || if want.is_empty() { props::telling(&p.name) } else { want.contains(&p.name) }).collect();
    if pick.is_empty() {
        return;
    }
    let vals = props::read(file, &pick);
    let get = |k: &str| vals.iter().find(|v| v.0 == k).map(|v| v.1.as_str());
    for o in &missing {
        match o.0 {
            "md_dimensions" => {
                let video = get("System.Video.FrameWidth").zip(get("System.Video.FrameHeight")).map(|(w, h)| format!("{w} × {h}"));
                f.put(o.0, video.or(get("System.Image.Dimensions").map(|d| d.replace(" x ", " × "))).unwrap_or_default());
            }
            _ => f.put(o.0, o.2.first().and_then(|k| get(k)).unwrap_or_default()),
        }
    }
    let ours = |k: &str| OWN.iter().any(|o| o.2.contains(&k));
    f.0.extend(vals.into_iter().filter(|v| !ours(v.0)).map(|(k, v)| (k.to_string(), v)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{get, test_host};
    use crate::Metadata;
    use sc_api::Plugin;
    use std::path::PathBuf;

    /// Windows' own program, a signed library with a byte changed, and this test (not signed).
    /// Virus scanners take a changed system program, or one with a download address, for malware.
    #[test]
    fn signature_header_and_rights_of_programs() {
        test_host();
        let own = std::env::current_exe().unwrap();
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("explorer.exe");
        let changed = std::env::temp_dir().join(format!("sc_md_{}.dll", std::process::id()));
        let mut b = std::fs::read(system.with_file_name("System32").join("vcruntime140.dll")).unwrap();
        b[0x1000] ^= 1;
        std::fs::write(&changed, b).unwrap();
        let read = |file: &Path, want: &[&str]| Fields(Metadata.metadata(file, &want.iter().map(|w| w.to_string()).collect::<Vec<_>>()));
        let f = read(&system, &["md_sig", "md_signer", "md_arch", "md_rights"]);
        assert_eq!((get(&f, "md_sig"), get(&f, "md_signer")), ("md_sig_ok", "Microsoft Windows"));
        assert!(!get(&f, "md_arch").is_empty() && !get(&f, "md_rights").is_empty());
        assert_eq!(f.0.len(), 4, "only what was asked for");
        assert_eq!(get(&read(&system, &["md_level"]), "md_level"), "asInvoker");
        let f = read(&changed, &["md_sig"]);
        std::fs::remove_file(&changed).unwrap();
        assert!(!["", "md_sig_ok", "md_sig_none"].contains(&get(&f, "md_sig")), "{:?}", f.0);
        assert_eq!(get(&read(&own, &["md_sig"]), "md_sig"), "md_sig_none");
    }

    #[test]
    fn where_a_download_came_from() {
        test_host();
        let file = std::env::temp_dir().join(format!("sc_md_{}.txt", std::process::id()));
        std::fs::write(&file, "text").unwrap();
        std::fs::write(format!("{}:Zone.Identifier", file.display()), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/a.txt\r\n").unwrap();
        let f = Fields(Metadata.metadata(&file, &["md_source".to_string()]));
        std::fs::remove_file(&file).unwrap();
        assert!(get(&f, "md_source").contains("example.com"), "{:?}", f.0);
    }

    /// The columns Windows offers: cargo test columns_here -- --ignored --nocapture
    #[test]
    #[ignore]
    fn columns_here() {
        for p in props::all() {
            println!("{} | {}", p.name, p.label);
        }
        for f in std::env::var("SC_FILES").unwrap_or_default().split(';').filter(|f| !f.is_empty()) {
            let t = std::time::Instant::now();
            let v = Metadata.metadata(Path::new(f), &[]);
            let ms = t.elapsed().as_millis();
            println!("== {f} {ms} ms\n{v:?}\n{:?}", Metadata.metadata(Path::new(f), &["md_rights".into(), "md_acl".into()]));
        }
    }
}
