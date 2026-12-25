//! Rights on a file, in the short forms of `icacls`: F full, M modify, RX read and
//! run, R read, W write; others as their mask. And where a download came from.

use crate::Fields;
use std::ffi::c_void;
use std::path::Path;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, BOOL, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const READ: u32 = 0x0012_0089;
const WRITE: u32 = 0x0012_0116;
const RUN: u32 = 0x0012_00A0;
const ALL: u32 = 0x001F_01FF;
const MODIFY: u32 = 0x0013_01BF;
/// SYNCHRONIZE goes with every right.
const SYNC: u32 = 0x0010_0000;
const MAP: GENERIC_MAPPING = GENERIC_MAPPING { GenericRead: READ, GenericWrite: WRITE, GenericExecute: RUN, GenericAll: ALL };

fn short(mask: u32) -> String {
    let has = |m: u32| mask & m == m;
    if has(ALL) {
        return "F".into();
    }
    if has(MODIFY) {
        return "M".into();
    }
    let s = [(READ | RUN, "RX"), (READ, "R"), (WRITE & !0x0002_0000, "W")];
    let mut out: Vec<&str> = Vec::new();
    for (m, n) in s {
        if has(m | SYNC) && !(n == "R" && out.contains(&"RX")) {
            out.push(n);
        }
    }
    if out.is_empty() && mask & !SYNC != 0 { format!("{mask:X}") } else { out.join(",") }
}

pub fn read(file: &Path, wants: impl Fn(&str) -> bool, f: &mut Fields) {
    if wants("md_source") {
        // The mark of the web, written by browsers into a stream of the file.
        let mut zone = file.as_os_str().to_os_string();
        zone.push(":Zone.Identifier");
        if let Ok(b) = std::fs::read(zone) {
            let t = String::from_utf8_lossy(&b).into_owned();
            let get = |k: &str| t.lines().find_map(|l| l.strip_prefix(k)).map(str::trim).filter(|v| !v.is_empty() && *v != "about:internet");
            f.put("md_source", get("HostUrl=").or(get("ReferrerUrl=")).unwrap_or_default());
        }
    }
    if !wants("md_rights") && !wants("md_acl") {
        return;
    }
    let (mut dacl, mut sd) = (std::ptr::null_mut::<ACL>(), PSECURITY_DESCRIPTOR::default());
    let what = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    // SAFETY: the descriptor is ours to free; the list points into it.
    unsafe {
        if GetNamedSecurityInfoW(&HSTRING::from(file), SE_FILE_OBJECT, what, None, None, Some(&mut dacl), None, &mut sd).is_err() {
            return;
        }
        if wants("md_rights") {
            f.put("md_rights", own(sd).map(short).unwrap_or_default());
        }
        if wants("md_acl") {
            f.put("md_acl", if dacl.is_null() { "*:F".into() } else { list(dacl) });
        }
        LocalFree(HLOCAL(sd.0));
    }
}

/// What this process may do.
unsafe fn own(sd: PSECURITY_DESCRIPTOR) -> Option<u32> {
    // SAFETY: handles are closed here; the descriptor is the caller's.
    unsafe {
        let (mut token, mut twin) = (HANDLE::default(), HANDLE::default());
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut token).ok()?;
        let dup = DuplicateToken(token, SecurityIdentification, &mut twin);
        let _ = CloseHandle(token);
        dup.ok()?;
        let (mut set, mut n) = (PRIVILEGE_SET::default(), size_of::<PRIVILEGE_SET>() as u32);
        let (mut granted, mut ok) = (0u32, BOOL(0));
        const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
        let r = AccessCheck(sd, twin, MAXIMUM_ALLOWED, &MAP, Some(&mut set), &mut n, &mut granted, &mut ok);
        let _ = CloseHandle(twin);
        (r.is_ok() && ok.as_bool()).then_some(granted)
    }
}

unsafe fn list(dacl: *const ACL) -> String {
    let mut out: Vec<String> = Vec::new();
    // SAFETY: a valid list; every entry starts with its header, and both kinds read here
    // have the mask and the SID at the same place.
    unsafe {
        for i in 0..(*dacl).AceCount as u32 {
            let mut ace = std::ptr::null_mut::<c_void>();
            if GetAce(dacl, i, &mut ace).is_err() {
                break;
            }
            let a = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            const INHERIT_ONLY: u8 = 8;
            if a.Header.AceType > 1 || a.Header.AceFlags & INHERIT_ONLY != 0 {
                continue;
            }
            let mut mask = a.Mask;
            MapGenericMask(&mut mask, &MAP);
            let text = format!("{}{}:{}", if a.Header.AceType == 1 { "!" } else { "" }, account(PSID((&raw const a.SidStart) as *mut c_void)), short(mask));
            if !out.contains(&text) {
                out.push(text);
            }
        }
    }
    out.join("; ")
}

/// The account's name; its SID where nobody knows it.
fn account(sid: PSID) -> String {
    use std::cell::RefCell;
    use std::collections::HashMap;
    // Asked once per account: the lookup may go to a domain controller.
    thread_local!(static KNOWN: RefCell<HashMap<String, String>> = RefCell::default());
    let mut id = PWSTR::null();
    // SAFETY: a SID inside a live list; the string is ours to free.
    let id = unsafe {
        if windows::Win32::Security::Authorization::ConvertSidToStringSidW(sid, &mut id).is_err() {
            return "?".into();
        }
        let s = id.to_string().unwrap_or_default();
        LocalFree(HLOCAL(id.0.cast()));
        s
    };
    if let Some(n) = KNOWN.with(|k| k.borrow().get(&id).cloned()) {
        return n;
    }
    let (mut name, mut dom, mut kind) = ([0u16; 256], [0u16; 256], SID_NAME_USE::default());
    let (mut n, mut d) = (name.len() as u32, dom.len() as u32);
    // SAFETY: buffers carry their lengths.
    let ok = unsafe { LookupAccountSidW(PCWSTR::null(), sid, PWSTR(name.as_mut_ptr()), &mut n, PWSTR(dom.as_mut_ptr()), &mut d, &mut kind).is_ok() };
    let text = if ok { String::from_utf16_lossy(&name[..n as usize]) } else { id.clone() };
    KNOWN.with(|k| k.borrow_mut().insert(id, text.clone()));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_forms() {
        assert_eq!(short(ALL), "F");
        assert_eq!(short(MODIFY), "M");
        assert_eq!(short(READ | RUN), "RX");
        assert_eq!(short(READ | WRITE), "R,W");
        assert_eq!(short(READ), "R");
        assert_eq!(short(0x0010_0001), "100001");
    }
}
