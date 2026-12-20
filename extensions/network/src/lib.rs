//! Extension: network browser. A "Net" button in the drive bar opens a virtual
//! folder with the mapped drives, the network locations (Explorer's "Network
//! Shortcuts") and the computers seen on the network; a computer opens to its
//! shares. Windows only for now (WNet API of mpr.dll, no extra dependency).

use sc_api::{tr, Command, Ctx, Outcome, Plugin, VEntry};
use std::path::{Path, PathBuf};

/// The virtual root folder.
pub const ROOT: &str = "net:";

pub struct Network;

sc_api::export!(Network);

impl Plugin for Network {
    fn id(&self) -> &'static str {
        "network"
    }
    fn name(&self) -> String {
        tr("net_name").into()
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command { id: "open", label: "net_open", keys: "" }]
    }
    fn run(&self, _cmd: &str, _ctx: &Ctx) -> Outcome {
        Outcome::Navigate(PathBuf::from(ROOT))
    }
    fn description(&self) -> String {
        tr("net_desc").into()
    }
    fn roots(&self) -> Vec<(String, PathBuf)> {
        vec![(tr("net_root_label").into(), PathBuf::from(ROOT))]
    }
    fn list(&self, path: &Path) -> Option<std::io::Result<Vec<VEntry>>> {
        let s = path.to_string_lossy();
        if s == ROOT {
            return Some(Ok(root_entries()));
        }
        let server = server_only(&s)?;
        Some(imp::shares(&server).map(|v| {
            v.into_iter()
                .map(|share| VEntry::folder(share.clone(), PathBuf::from(format!(r"{server}\{share}")), "<SHARE>"))
                .collect()
        }))
    }
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        let s = path.to_string_lossy();
        if server_only(&s).is_some() {
            return Some(PathBuf::from(ROOT));
        }
        // Share root (\\server\share) → the server.
        let rest = s.strip_prefix(r"\\")?.trim_end_matches('\\');
        let (server, share) = rest.split_once('\\')?;
        (!share.contains('\\')).then(|| PathBuf::from(format!(r"\\{server}")))
    }
}

/// `\\server` (no share part) → "\\server".
fn server_only(s: &str) -> Option<String> {
    let rest = s.strip_prefix(r"\\")?.trim_end_matches('\\');
    (!rest.is_empty() && !rest.contains('\\') && !rest.starts_with('?') && !rest.starts_with('.')).then(|| format!(r"\\{rest}"))
}

fn root_entries() -> Vec<VEntry> {
    let mut v = Vec::new();
    let mut servers: Vec<String> = Vec::new();
    let add_server = |unc: &str, servers: &mut Vec<String>| {
        if let Some(sv) = unc.strip_prefix(r"\\").and_then(|r| r.split('\\').next()) {
            let sv = format!(r"\\{sv}");
            if !servers.iter().any(|x| x.eq_ignore_ascii_case(&sv)) {
                servers.push(sv);
            }
        }
    };
    for (letter, remote) in (sc_api::host().mapped_drives)() {
        add_server(&remote, &mut servers);
        v.push(VEntry::folder(format!("{letter}:  {remote}"), PathBuf::from(format!(r"{letter}:\")), &format!("{letter}:")));
    }
    for (name, target) in imp::locations() {
        add_server(&target, &mut servers);
        v.push(VEntry::folder(name, PathBuf::from(&target), "<LINK>"));
    }
    for sv in computers() {
        add_server(&sv, &mut servers);
    }
    for sv in servers {
        v.push(VEntry::folder(sv.trim_start_matches('\\').to_string(), PathBuf::from(&sv), "<HOST>"));
    }
    v
}

/// Computers seen on the network, last scan. The scan (WNet browse) can take
/// tens of seconds, so it runs on a thread and the folder re-lists when it ends.
struct Scan {
    found: Vec<String>,
    at: Option<std::time::Instant>,
    running: bool,
}

static SCAN: std::sync::Mutex<Scan> = std::sync::Mutex::new(Scan { found: Vec::new(), at: None, running: false });

/// Rescan when opened again after this long.
const SCAN_TTL: std::time::Duration = std::time::Duration::from_secs(60);

fn computers() -> Vec<String> {
    let mut s = SCAN.lock().unwrap_or_else(|e| e.into_inner());
    let stale = s.at.is_none_or(|t| t.elapsed() > SCAN_TTL);
    if stale && !s.running {
        s.running = true;
        std::thread::spawn(|| {
            let found = imp::computers();
            let mut s = SCAN.lock().unwrap_or_else(|e| e.into_inner());
            let changed = found != s.found;
            *s = Scan { found, at: Some(std::time::Instant::now()), running: false };
            drop(s);
            if changed {
                (sc_api::host().notify)();
            }
        });
    }
    s.found.clone()
}

mod imp {
    use std::ffi::c_void;

    #[repr(C)]
    struct NetResource {
        scope: u32,
        typ: u32,
        display_type: u32,
        usage: u32,
        local_name: *mut u16,
        remote_name: *mut u16,
        comment: *mut u16,
        provider: *mut u16,
    }

    #[link(name = "mpr")]
    extern "system" {
        fn WNetOpenEnumW(scope: u32, typ: u32, usage: u32, res: *const NetResource, handle: *mut isize) -> u32;
        fn WNetEnumResourceW(handle: isize, count: *mut u32, buf: *mut c_void, size: *mut u32) -> u32;
        fn WNetCloseEnum(handle: isize) -> u32;
    }

    const RESOURCE_GLOBALNET: u32 = 2;
    const RESOURCE_CONTEXT: u32 = 5;
    const RESOURCETYPE_ANY: u32 = 0;
    const RESOURCETYPE_DISK: u32 = 1;
    const RESOURCEDISPLAYTYPE_SERVER: u32 = 2;
    const ERROR_NO_MORE_ITEMS: u32 = 259;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// SAFETY: `p` is null or a NUL-terminated UTF-16 string from the WNet buffer.
    unsafe fn from_wide(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        while unsafe { *p.add(n) } != 0 {
            n += 1;
        }
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
    }

    /// Every resource of an enumeration as (display type, remote name).
    fn enumerate(scope: u32, typ: u32, under: Option<&str>) -> std::io::Result<Vec<(u32, String)>> {
        let mut remote = under.map(wide);
        let res = remote.as_mut().map(|r| NetResource {
            scope: 0,
            typ: RESOURCETYPE_DISK,
            display_type: 0,
            usage: 0,
            local_name: std::ptr::null_mut(),
            remote_name: r.as_mut_ptr(),
            comment: std::ptr::null_mut(),
            provider: std::ptr::null_mut(),
        });
        let mut h: isize = 0;
        let rp = res.as_ref().map_or(std::ptr::null(), |r| r as *const NetResource);
        // SAFETY: `rp` is null or points to a NetResource whose strings outlive the call.
        let rc = unsafe { WNetOpenEnumW(scope, typ, 0, rp, &mut h) };
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc as i32));
        }
        let mut out = Vec::new();
        // u64 storage: the buffer must be aligned for NetResource.
        let mut buf = vec![0u64; 16 * 1024 / 8];
        loop {
            let mut count = u32::MAX;
            let mut size = (buf.len() * 8) as u32;
            // SAFETY: `buf` holds `size` bytes; the API writes `count` NetResource records.
            let rc = unsafe { WNetEnumResourceW(h, &mut count, buf.as_mut_ptr().cast(), &mut size) };
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc != 0 {
                // SAFETY: `h` came from WNetOpenEnumW.
                unsafe { WNetCloseEnum(h) };
                return Err(std::io::Error::from_raw_os_error(rc as i32));
            }
            let recs = buf.as_ptr().cast::<NetResource>();
            for i in 0..count as usize {
                // SAFETY: the API filled `count` records at the start of `buf`.
                let r = unsafe { &*recs.add(i) };
                out.push((r.display_type, unsafe { from_wide(r.remote_name) }));
            }
        }
        // SAFETY: `h` came from WNetOpenEnumW.
        unsafe { WNetCloseEnum(h) };
        Ok(out)
    }

    /// Share names of `\\server`.
    pub fn shares(server: &str) -> std::io::Result<Vec<String>> {
        let mut v: Vec<String> = enumerate(RESOURCE_GLOBALNET, RESOURCETYPE_DISK, Some(server))?
            .into_iter()
            .filter_map(|(_, r)| r.rsplit('\\').next().map(str::to_string))
            .filter(|s| !s.is_empty())
            .collect();
        v.sort_by_key(|s| s.to_lowercase());
        Ok(v)
    }

    /// Computers of the local network neighbourhood (may be empty: needs network
    /// discovery switched on in Windows).
    pub fn computers() -> Vec<String> {
        enumerate(RESOURCE_CONTEXT, RESOURCETYPE_ANY, None)
            .map(|v| v.into_iter().filter(|(t, _)| *t == RESOURCEDISPLAYTYPE_SERVER).map(|(_, r)| r).collect())
            .unwrap_or_default()
    }

    /// Explorer's network locations: (name, `\\server\share...`). Each is a folder with
    /// a `target.lnk`; the UNC target is read straight from the link's bytes.
    pub fn locations() -> Vec<(String, String)> {
        let Some(app) = std::env::var_os("APPDATA") else { return Vec::new() };
        let dir = std::path::PathBuf::from(app).join(r"Microsoft\Windows\Network Shortcuts");
        let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
        let mut v = Vec::new();
        for e in rd.flatten() {
            let Ok(bytes) = std::fs::read(e.path().join("target.lnk")) else { continue };
            if let Some(t) = unc_in(&bytes) {
                v.push((e.file_name().to_string_lossy().into_owned(), t));
            }
        }
        v
    }

    /// First `\\host\share...` string in a .lnk (ANSI or UTF-16).
    fn unc_in(b: &[u8]) -> Option<String> {
        let ok = |c: u8| c.is_ascii_graphic() || c == b' ';
        // ANSI
        for i in 0..b.len().saturating_sub(3) {
            if b[i] == b'\\' && b[i + 1] == b'\\' && ok(b[i + 2]) && b[i + 2] != b'\\' {
                let end = b[i..].iter().position(|&c| !ok(c)).map_or(b.len(), |p| i + p);
                let s = String::from_utf8_lossy(&b[i..end]).into_owned();
                if s[2..].contains('\\') {
                    return Some(s);
                }
            }
        }
        // UTF-16 LE
        let w: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        for i in 0..w.len().saturating_sub(3) {
            if w[i] == 0x5C && w[i + 1] == 0x5C && w[i + 2] != 0x5C && w[i + 2] > 0x20 {
                let end = w[i..].iter().position(|&c| c < 0x20).map_or(w.len(), |p| i + p);
                let s = String::from_utf16_lossy(&w[i..end]);
                if s[2..].contains('\\') {
                    return Some(s);
                }
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn unc_from_link_bytes() {
            let mut b = vec![0u8, 1, 2];
            b.extend_from_slice(b"\\\\10.0.0.150\\DEV\0rest");
            assert_eq!(super::unc_in(&b).as_deref(), Some(r"\\10.0.0.150\DEV"));
        }
    }
}

