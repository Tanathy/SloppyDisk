//! Authenticode: who signed a program, checked by Windows itself (WinVerifyTrust).
//! Windows' own files carry no signature inside; theirs is in the system's catalogs.
//! Nothing is asked over the network.

use crate::Fields;
use sc_api::tr;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, SYSTEMTIME, TRUST_E_NOSIGNATURE, TRUST_E_PROVIDER_UNKNOWN, TRUST_E_SUBJECT_FORM_UNKNOWN};
use windows::Win32::Security::Cryptography::Catalog::*;
use windows::Win32::Security::Cryptography::{CertGetNameStringW, CERT_CONTEXT, CERT_NAME_ISSUER_FLAG, CERT_NAME_SIMPLE_DISPLAY_TYPE};
use windows::Win32::Security::WinTrust::*;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

pub const FIELDS: [&str; 5] = ["md_sig", "md_signer", "md_issuer", "md_signed", "md_sig_hash"];

struct Signature {
    /// 0: Windows trusts it.
    result: i32,
    signer: String,
    issuer: String,
    /// From the time stamp; without one nobody vouches for the time.
    signed: String,
    hash: String,
}

pub fn read(file: &Path, f: &mut Fields) {
    let name = HSTRING::from(file);
    let mut info = WINTRUST_FILE_INFO { cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: PCWSTR(name.as_ptr()), ..Default::default() };
    let mut s = verify(WTD_CHOICE_FILE, WINTRUST_DATA_0 { pFile: &mut info });
    let none = [TRUST_E_NOSIGNATURE, TRUST_E_SUBJECT_FORM_UNKNOWN, TRUST_E_PROVIDER_UNKNOWN].iter().any(|e| e.0 == s.result);
    if none {
        match catalog(file, &name) {
            Some(c) => s = c,
            None => return f.put("md_sig", tr("md_sig_none")),
        }
    }
    f.put("md_sig", tr(if s.result == 0 { "md_sig_ok" } else { "md_sig_bad" }));
    f.put("md_signer", s.signer);
    f.put("md_issuer", s.issuer);
    f.put("md_signed", s.signed);
    f.put("md_sig_hash", s.hash);
}

fn verify(choice: WINTRUST_DATA_UNION_CHOICE, what: WINTRUST_DATA_0) -> Signature {
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: choice,
        Anonymous: what,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let mut s = Signature { result: 0, signer: String::new(), issuer: String::new(), signed: String::new(), hash: String::new() };
    // SAFETY: the structures live through both calls; what the state data points to is
    // read before it is closed.
    unsafe {
        s.result = WinVerifyTrust(HWND::default(), &mut action, (&mut data as *mut WINTRUST_DATA).cast());
        let signer = WTHelperProvDataFromStateData(data.hWVTStateData);
        let signer = if signer.is_null() { std::ptr::null_mut() } else { WTHelperGetProvSignerFromChain(signer, 0, false, 0) };
        if let Some(sg) = signer.as_ref() {
            if let Some(cert) = WTHelperGetProvCertFromChain(signer, 0).as_ref() {
                (s.signer, s.issuer) = (cert_name(cert.pCert, 0), cert_name(cert.pCert, CERT_NAME_ISSUER_FLAG));
            }
            if sg.csCounterSigners > 0 {
                s.signed = local_time(&sg.sftVerifyAsOf);
            }
            if let Some(i) = sg.psSigner.as_ref() {
                s.hash = hash_name(i.HashAlgorithm.pszObjId.to_string().unwrap_or_default());
            }
        }
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(HWND::default(), &mut action, (&mut data as *mut WINTRUST_DATA).cast());
    }
    s
}

unsafe fn cert_name(c: *const CERT_CONTEXT, flags: u32) -> String {
    let mut b = [0u16; 512];
    // SAFETY: the caller's live certificate; the buffer carries its length.
    let n = unsafe { CertGetNameStringW(c, CERT_NAME_SIMPLE_DISPLAY_TYPE, flags, None, Some(&mut b)) };
    String::from_utf16_lossy(&b[..(n as usize).saturating_sub(1)])
}

fn hash_name(oid: String) -> String {
    match oid.as_str() {
        "1.2.840.113549.2.5" => "MD5".into(),
        "1.3.14.3.2.26" => "SHA-1".into(),
        "2.16.840.1.101.3.4.2.1" => "SHA-256".into(),
        "2.16.840.1.101.3.4.2.2" => "SHA-384".into(),
        "2.16.840.1.101.3.4.2.3" => "SHA-512".into(),
        _ => oid,
    }
}

fn local_time(t: &FILETIME) -> String {
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: plain conversions between locals.
    let ok = unsafe { FileTimeToSystemTime(t, &mut utc).is_ok() && SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_ok() };
    if ok { format!("{}-{:02}-{:02} {:02}:{:02}", local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute) } else { String::new() }
}

/// The file's hash looked up in the system's catalogs.
fn catalog(file: &Path, name: &HSTRING) -> Option<Signature> {
    let h = File::open(file).ok()?;
    let raw = HANDLE(h.as_raw_handle());
    // SAFETY: contexts are released below, buffers carry their lengths, the file stays open.
    unsafe {
        let mut admin = 0isize;
        CryptCATAdminAcquireContext2(&mut admin, None, windows::core::w!("SHA256"), None, 0).ok()?;
        let mut hash = [0u8; 64];
        let mut n = hash.len() as u32;
        let mut out = None;
        if CryptCATAdminCalcHashFromFileHandle2(admin, raw, &mut n, Some(hash.as_mut_ptr()), 0).is_ok() {
            let hash = &mut hash[..n as usize];
            let ctx = CryptCATAdminEnumCatalogFromHash(admin, hash, 0, None);
            if ctx != 0 {
                let mut ci = CATALOG_INFO { cbStruct: size_of::<CATALOG_INFO>() as u32, ..Default::default() };
                if CryptCATCatalogInfoFromContext(ctx, &mut ci, 0).is_ok() {
                    let mut tag: Vec<u16> = hash.iter().flat_map(|b| format!("{b:02X}").encode_utf16().collect::<Vec<_>>()).chain([0]).collect();
                    let path = ci.wszCatalogFile;
                    let mut info = WINTRUST_CATALOG_INFO {
                        cbStruct: size_of::<WINTRUST_CATALOG_INFO>() as u32,
                        pcwszCatalogFilePath: PCWSTR(path.as_ptr()),
                        pcwszMemberTag: PCWSTR(PWSTR(tag.as_mut_ptr()).0),
                        pcwszMemberFilePath: PCWSTR(name.as_ptr()),
                        hMemberFile: raw,
                        pbCalculatedFileHash: hash.as_mut_ptr(),
                        cbCalculatedFileHash: n,
                        hCatAdmin: admin,
                        ..Default::default()
                    };
                    out = Some(verify(WTD_CHOICE_CATALOG, WINTRUST_DATA_0 { pCatalog: &mut info }));
                }
                let _ = CryptCATAdminReleaseCatalogContext(admin, ctx, 0);
            }
        }
        let _ = CryptCATAdminReleaseContext(admin, 0);
        out
    }
}
