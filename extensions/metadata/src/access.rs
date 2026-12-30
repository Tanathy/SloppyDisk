//! Rights on a file, in the short forms of `icacls`: F full, M modify, RX read and
//! run, R read, W write; others as their mask. And where a download came from.

use crate::Fields;
use sc_base::com::wide;
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

type Handle = *mut c_void;

/// GENERIC_MAPPING: read, write, execute, all.
type Mapping = [u32; 4];

/// ACL.
#[repr(C)]
struct List {
    revision: [u8; 2],
    bytes: u16,
    count: u16,
    reserved: u16,
}

/// ACCESS_ALLOWED_ACE and ACCESS_DENIED_ACE; the SID starts at `sid`.
#[repr(C)]
struct Entry {
    kind: u8,
    flags: u8,
    bytes: u16,
    mask: u32,
    sid: u32,
}

#[link(name = "advapi32")]
extern "system" {
    fn GetNamedSecurityInfoW(name: *const u16, kind: u32, what: u32, owner: *mut Handle, group: *mut Handle, dacl: *mut *mut List, sacl: *mut *mut List, descriptor: *mut Handle) -> u32;
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn DuplicateToken(token: Handle, level: u32, twin: *mut Handle) -> i32;
    fn AccessCheck(descriptor: Handle, token: Handle, wanted: u32, map: *const Mapping, set: *mut [u32; 5], len: *mut u32, granted: *mut u32, ok: *mut i32) -> i32;
    fn GetAce(list: *const List, i: u32, entry: *mut *const Entry) -> i32;
    fn MapGenericMask(mask: *mut u32, map: *const Mapping);
    fn ConvertSidToStringSidW(sid: *const u32, out: *mut *mut u16) -> i32;
    fn LookupAccountSidW(system: *const u16, sid: *const u32, name: *mut u16, n: *mut u32, domain: *mut u16, d: *mut u32, kind: *mut u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(p: *mut c_void) -> *mut c_void;
    fn GetCurrentProcess() -> Handle;
    fn CloseHandle(h: Handle) -> i32;
}

const READ: u32 = 0x0012_0089;
const WRITE: u32 = 0x0012_0116;
const RUN: u32 = 0x0012_00A0;
const ALL: u32 = 0x001F_01FF;
const MODIFY: u32 = 0x0013_01BF;
/// SYNCHRONIZE goes with every right.
const SYNC: u32 = 0x0010_0000;
const MAP: Mapping = [READ, WRITE, RUN, ALL];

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
    const FILE_OBJECT: u32 = 1;
    const OWNER_GROUP_DACL: u32 = 1 | 2 | 4;
    let (mut dacl, mut sd) = (null_mut(), null_mut());
    // SAFETY: the descriptor is ours to free; the list points into it.
    unsafe {
        if GetNamedSecurityInfoW(wide(file).as_ptr(), FILE_OBJECT, OWNER_GROUP_DACL, null_mut(), null_mut(), &mut dacl, null_mut(), &mut sd) != 0 {
            return;
        }
        if wants("md_rights") {
            f.put("md_rights", own(sd).map(short).unwrap_or_default());
        }
        if wants("md_acl") {
            f.put("md_acl", if dacl.is_null() { "*:F".into() } else { list(dacl) });
        }
        LocalFree(sd);
    }
}

/// What this process may do.
unsafe fn own(sd: Handle) -> Option<u32> {
    const DUPLICATE_AND_QUERY: u32 = 2 | 8;
    const IDENTIFICATION: u32 = 1;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    // SAFETY: handles are closed here; the descriptor is the caller's.
    unsafe {
        let (mut token, mut twin) = (null_mut(), null_mut());
        if OpenProcessToken(GetCurrentProcess(), DUPLICATE_AND_QUERY, &mut token) == 0 {
            return None;
        }
        let dup = DuplicateToken(token, IDENTIFICATION, &mut twin);
        CloseHandle(token);
        if dup == 0 {
            return None;
        }
        // PRIVILEGE_SET, with room for one.
        let mut set = [0u32; 5];
        let (mut n, mut granted, mut ok) = (size_of_val(&set) as u32, 0, 0);
        let r = AccessCheck(sd, twin, MAXIMUM_ALLOWED, &MAP, &mut set, &mut n, &mut granted, &mut ok);
        CloseHandle(twin);
        (r != 0 && ok != 0).then_some(granted)
    }
}

unsafe fn list(dacl: *const List) -> String {
    let mut out: Vec<String> = Vec::new();
    // SAFETY: a valid list; every entry starts with its header, and both kinds read here
    // have the mask and the SID at the same place.
    unsafe {
        for i in 0..(*dacl).count as u32 {
            let mut e = null();
            if GetAce(dacl, i, &mut e) == 0 {
                break;
            }
            const INHERIT_ONLY: u8 = 8;
            if (*e).kind > 1 || (*e).flags & INHERIT_ONLY != 0 {
                continue;
            }
            let mut mask = (*e).mask;
            MapGenericMask(&mut mask, &MAP);
            let text = format!("{}{}:{}", if (*e).kind == 1 { "!" } else { "" }, account(&raw const (*e).sid), short(mask));
            if !out.contains(&text) {
                out.push(text);
            }
        }
    }
    out.join("; ")
}

/// The account's name; its SID where nobody knows it.
///
/// # Safety
/// `sid` is a whole SID.
unsafe fn account(sid: *const u32) -> String {
    use std::cell::RefCell;
    use std::collections::HashMap;
    // Asked once per account: the lookup may go to a domain controller.
    thread_local!(static KNOWN: RefCell<HashMap<String, String>> = RefCell::default());
    // SAFETY: a SID inside a live list; the string is ours to free.
    let id = unsafe {
        let mut id = null_mut();
        if ConvertSidToStringSidW(sid, &mut id) == 0 {
            return "?".into();
        }
        let n = (0..).take_while(|i| *id.add(*i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(id, n));
        LocalFree(id.cast());
        s
    };
    if let Some(n) = KNOWN.with(|k| k.borrow().get(&id).cloned()) {
        return n;
    }
    let (mut name, mut dom, mut kind) = ([0u16; 256], [0u16; 256], 0);
    let (mut n, mut d) = (name.len() as u32, dom.len() as u32);
    // SAFETY: buffers carry their lengths.
    let ok = unsafe { LookupAccountSidW(null(), sid, name.as_mut_ptr(), &mut n, dom.as_mut_ptr(), &mut d, &mut kind) } != 0;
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
