//! Authenticode: who signed a program, checked by Windows itself (WinVerifyTrust).
//! Windows' own files carry no signature inside; theirs is in the system's catalogs.
//! Nothing is asked over the network.

use crate::Fields;
use sc_api::tr;
use sc_base::com::{wide, Guid};
use std::ffi::{c_char, c_void, CStr};
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};

type Handle = *mut c_void;

/// WINTRUST_FILE_INFO.
#[repr(C)]
struct FileInfo {
    size: u32,
    path: *const u16,
    file: Handle,
    known: *const Guid,
}

/// WINTRUST_CATALOG_INFO.
#[repr(C)]
struct CatalogInfo {
    size: u32,
    version: u32,
    catalog: *const u16,
    tag: *const u16,
    path: *const u16,
    file: Handle,
    hash: *const u8,
    hash_len: u32,
    context: *const c_void,
    admin: isize,
}

/// WINTRUST_DATA.
#[repr(C)]
struct Data {
    size: u32,
    policy: *const c_void,
    sip: *const c_void,
    ui: u32,
    revocation: u32,
    choice: u32,
    /// By `choice`.
    what: *const c_void,
    action: u32,
    state: Handle,
    url: *const u16,
    flags: u32,
    context: u32,
    settings: *const c_void,
}

/// CRYPT_PROVIDER_SGNR, as far as it is read.
#[repr(C)]
struct Signer {
    size: u32,
    as_of: [u32; 2],
    certs: u32,
    chain: *const c_void,
    kind: u32,
    info: *const SignerInfo,
    error: u32,
    counter_signers: u32,
}

/// CRYPT_INTEGER_BLOB.
#[repr(C)]
struct Blob {
    len: u32,
    data: *const u8,
}

/// CMSG_SIGNER_INFO, as far as it is read.
#[repr(C)]
struct SignerInfo {
    version: u32,
    issuer: Blob,
    serial: Blob,
    hash: *const c_char,
}

/// CRYPT_PROVIDER_CERT, as far as it is read.
#[repr(C)]
struct Cert {
    size: u32,
    cert: *const c_void,
}

/// CATALOG_INFO.
#[repr(C)]
struct CatalogFile {
    size: u32,
    path: [u16; 260],
}

/// SYSTEMTIME: year, month, day of the week, day, hour, minute, second, millisecond.
type Time = [u16; 8];

#[link(name = "wintrust")]
extern "system" {
    fn WinVerifyTrust(window: Handle, action: *const Guid, data: *mut Data) -> i32;
    fn WTHelperProvDataFromStateData(state: Handle) -> *mut c_void;
    fn WTHelperGetProvSignerFromChain(data: *mut c_void, i: u32, counter: i32, k: u32) -> *const Signer;
    fn WTHelperGetProvCertFromChain(signer: *const Signer, i: u32) -> *const Cert;
    fn CryptCATAdminAcquireContext2(admin: *mut isize, subsystem: *const Guid, hash: *const u16, policy: *const c_void, flags: u32) -> i32;
    fn CryptCATAdminCalcHashFromFileHandle2(admin: isize, file: Handle, n: *mut u32, hash: *mut u8, flags: u32) -> i32;
    fn CryptCATAdminEnumCatalogFromHash(admin: isize, hash: *const u8, n: u32, flags: u32, before: *mut isize) -> isize;
    fn CryptCATCatalogInfoFromContext(catalog: isize, info: *mut CatalogFile, flags: u32) -> i32;
    fn CryptCATAdminReleaseCatalogContext(admin: isize, catalog: isize, flags: u32) -> i32;
    fn CryptCATAdminReleaseContext(admin: isize, flags: u32) -> i32;
}

#[link(name = "crypt32")]
extern "system" {
    fn CertGetNameStringW(cert: *const c_void, kind: u32, flags: u32, param: *const c_void, name: *mut u16, n: u32) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn FileTimeToSystemTime(t: *const [u32; 2], out: *mut Time) -> i32;
    fn SystemTimeToTzSpecificLocalTime(zone: *const c_void, utc: *const Time, local: *mut Time) -> i32;
}

/// WTD_CHOICE_...
const FILE: u32 = 1;
const CATALOG: u32 = 2;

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
    let name = wide(file);
    let info = FileInfo { size: size_of::<FileInfo>() as u32, path: name.as_ptr(), file: null_mut(), known: null() };
    let mut s = verify(FILE, (&raw const info).cast());
    // TRUST_E_NOSIGNATURE, _SUBJECT_FORM_UNKNOWN, _PROVIDER_UNKNOWN
    let none = [0x800B_0100, 0x800B_0003, 0x800B_0001].contains(&(s.result as u32));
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

fn verify(choice: u32, what: *const c_void) -> Signature {
    /// WINTRUST_ACTION_GENERIC_VERIFY_V2.
    const ACTION: Guid = Guid::new(0x00aac56b_cd44_11d0_8cc2_00c04fc295ee);
    const NO_UI: u32 = 2;
    const VERIFY: u32 = 1;
    const CLOSE: u32 = 2;
    const CACHE_ONLY: u32 = 0x1000;
    const ISSUER: u32 = 1;
    let mut data = Data {
        size: size_of::<Data>() as u32,
        policy: null(),
        sip: null(),
        ui: NO_UI,
        revocation: 0,
        choice,
        what,
        action: VERIFY,
        state: null_mut(),
        url: null(),
        flags: CACHE_ONLY,
        context: 0,
        settings: null(),
    };
    let mut s = Signature { result: 0, signer: String::new(), issuer: String::new(), signed: String::new(), hash: String::new() };
    // SAFETY: the structures live through both calls; what the state data points to is
    // read before it is closed.
    unsafe {
        s.result = WinVerifyTrust(null_mut(), &ACTION, &mut data);
        let state = WTHelperProvDataFromStateData(data.state);
        let signer = if state.is_null() { null() } else { WTHelperGetProvSignerFromChain(state, 0, 0, 0) };
        if let Some(sg) = signer.as_ref() {
            if let Some(c) = WTHelperGetProvCertFromChain(signer, 0).as_ref() {
                (s.signer, s.issuer) = (cert_name(c.cert, 0), cert_name(c.cert, ISSUER));
            }
            if sg.counter_signers > 0 {
                s.signed = local_time(&sg.as_of);
            }
            if let Some(i) = sg.info.as_ref().filter(|i| !i.hash.is_null()) {
                s.hash = hash_name(CStr::from_ptr(i.hash).to_string_lossy().into_owned());
            }
        }
        data.action = CLOSE;
        WinVerifyTrust(null_mut(), &ACTION, &mut data);
    }
    s
}

unsafe fn cert_name(c: *const c_void, flags: u32) -> String {
    const SIMPLE_DISPLAY: u32 = 4;
    let mut b = [0u16; 512];
    // SAFETY: the caller's live certificate; the buffer carries its length.
    let n = unsafe { CertGetNameStringW(c, SIMPLE_DISPLAY, flags, null(), b.as_mut_ptr(), b.len() as u32) };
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

fn local_time(t: &[u32; 2]) -> String {
    let (mut utc, mut local) = (Time::default(), Time::default());
    // SAFETY: plain conversions between locals.
    let ok = unsafe { FileTimeToSystemTime(t, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) != 0 };
    let [y, mo, _, d, h, mi, ..] = local;
    if ok { format!("{y}-{mo:02}-{d:02} {h:02}:{mi:02}") } else { String::new() }
}

/// The file's hash looked up in the system's catalogs.
fn catalog(file: &Path, name: &[u16]) -> Option<Signature> {
    let h = File::open(file).ok()?;
    let raw = h.as_raw_handle();
    // SAFETY: contexts are released below, buffers carry their lengths, the file stays open.
    unsafe {
        let mut admin = 0;
        if CryptCATAdminAcquireContext2(&mut admin, null(), wide("SHA256").as_ptr(), null(), 0) == 0 {
            return None;
        }
        let mut hash = [0u8; 64];
        let mut n = hash.len() as u32;
        let mut out = None;
        if CryptCATAdminCalcHashFromFileHandle2(admin, raw, &mut n, hash.as_mut_ptr(), 0) != 0 {
            let hash = &hash[..n as usize];
            let found = CryptCATAdminEnumCatalogFromHash(admin, hash.as_ptr(), n, 0, null_mut());
            if found != 0 {
                let mut at = CatalogFile { size: size_of::<CatalogFile>() as u32, path: [0; 260] };
                if CryptCATCatalogInfoFromContext(found, &mut at, 0) != 0 {
                    let tag = wide(hash.iter().map(|b| format!("{b:02X}")).collect::<String>());
                    let info = CatalogInfo {
                        size: size_of::<CatalogInfo>() as u32,
                        version: 0,
                        catalog: at.path.as_ptr(),
                        tag: tag.as_ptr(),
                        path: name.as_ptr(),
                        file: raw,
                        hash: hash.as_ptr(),
                        hash_len: n,
                        context: null(),
                        admin,
                    };
                    out = Some(verify(CATALOG, (&raw const info).cast()));
                }
                CryptCATAdminReleaseCatalogContext(admin, found, 0);
            }
        }
        CryptCATAdminReleaseContext(admin, 0);
        out
    }
}
