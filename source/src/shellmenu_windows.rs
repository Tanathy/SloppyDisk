//! Windows Explorer context menu for files and drives (Shift+F10, right button held):
//! IShellFolder::GetUIObjectOf → IContextMenu, raw COM, no dependency. The menu is
//! read out and drawn by the app; the chosen entry goes back to the shell.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const IID_ISHELLFOLDER: Guid = Guid(0x000214E6, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_ICONTEXTMENU: Guid = Guid(0x000214E4, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_ICONTEXTMENU2: Guid = Guid(0x000214F4, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);

#[repr(C)]
struct InvokeInfo {
    size: u32,
    mask: u32,
    hwnd: isize,
    verb: *const u8,
    params: *const u8,
    dir: *const u8,
    show: i32,
    hotkey: u32,
    icon: isize,
}

#[repr(C)]
struct MenuItemInfo {
    size: u32,
    mask: u32,
    ftype: u32,
    state: u32,
    id: u32,
    sub: isize,
    checked: isize,
    unchecked: isize,
    data: usize,
    text: *mut u16,
    cch: u32,
    bmp: isize,
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, flags: u32) -> i32;
    fn CoTaskMemFree(p: *mut c_void);
}
#[link(name = "shell32")]
extern "system" {
    fn SHParseDisplayName(name: *const u16, ctx: *mut c_void, pidl: *mut *mut c_void, sfgao_in: u32, sfgao_out: *mut u32) -> i32;
    fn SHBindToParent(pidl: *const c_void, riid: *const Guid, ppv: *mut *mut c_void, last: *mut *const c_void) -> i32;
}
#[link(name = "user32")]
extern "system" {
    fn CreatePopupMenu() -> isize;
    fn DestroyMenu(menu: isize) -> i32;
    fn GetMenuItemCount(menu: isize) -> i32;
    fn GetMenuItemInfoW(menu: isize, item: u32, by_pos: i32, info: *mut MenuItemInfo) -> i32;
}

/// Method `i` of a COM object's vtable.
unsafe fn method(obj: *mut c_void, i: usize) -> *const c_void {
    let vtbl = *(obj as *const *const *const c_void);
    *vtbl.add(i)
}

unsafe fn release(obj: *mut c_void) {
    if !obj.is_null() {
        let f: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(method(obj, 2));
        f(obj);
    }
}

/// One entry of the shell's menu; an empty label is a separator.
pub struct Item {
    pub label: String,
    pub id: u32,
    pub disabled: bool,
    pub sub: Vec<Item>,
}

const FIRST: u32 = 1;

/// The shell's menu for some items, alive until dropped (the entries' commands
/// belong to it).
pub struct ShellMenu {
    cm: *mut c_void,
    menu: isize,
    folder: *mut c_void,
    pidls: Vec<*mut c_void>,
    hwnd: isize,
    pub items: Vec<Item>,
}

impl ShellMenu {
    /// `extended`: Shift held, the shell adds its extended entries as in Explorer.
    pub fn new(hwnd: isize, paths: &[PathBuf], extended: bool) -> Result<ShellMenu, String> {
        // SAFETY: COM calls follow the documented signatures; what is obtained here
        // is released in Drop.
        unsafe {
            // The UI thread already has OLE (drag & drop) or gets an STA here; both are fine.
            CoInitializeEx(std::ptr::null_mut(), 0x2);
            let mut m = ShellMenu { cm: std::ptr::null_mut(), menu: 0, folder: std::ptr::null_mut(), pidls: Vec::new(), hwnd, items: Vec::new() };
            let mut lasts: Vec<*const c_void> = Vec::new();
            for p in paths {
                let w: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
                let mut pidl = std::ptr::null_mut();
                let mut out = 0;
                if SHParseDisplayName(w.as_ptr(), std::ptr::null_mut(), &mut pidl, 0, &mut out) < 0 {
                    return Err(p.display().to_string());
                }
                m.pidls.push(pidl);
                let mut f = std::ptr::null_mut();
                let mut last = std::ptr::null();
                if SHBindToParent(pidl, &IID_ISHELLFOLDER, &mut f, &mut last) < 0 {
                    return Err(p.display().to_string());
                }
                // All items share the panel's folder: keep the first one's IShellFolder.
                if m.folder.is_null() {
                    m.folder = f;
                } else {
                    release(f);
                }
                lasts.push(last);
            }
            if m.folder.is_null() {
                return Err("IShellFolder".into());
            }
            type GetUi = extern "system" fn(*mut c_void, isize, u32, *const *const c_void, *const Guid, *mut u32, *mut *mut c_void) -> i32;
            let get_ui: GetUi = std::mem::transmute(method(m.folder, 10));
            if get_ui(m.folder, hwnd, lasts.len() as u32, lasts.as_ptr(), &IID_ICONTEXTMENU, std::ptr::null_mut(), &mut m.cm) < 0 || m.cm.is_null() {
                return Err("IContextMenu".into());
            }
            m.menu = CreatePopupMenu();
            const CMF_EXPLORE: u32 = 4;
            const CMF_EXTENDEDVERBS: u32 = 0x100;
            type Query = extern "system" fn(*mut c_void, isize, u32, u32, u32, u32) -> i32;
            let query: Query = std::mem::transmute(method(m.cm, 3));
            let flags = CMF_EXPLORE | if extended { CMF_EXTENDEDVERBS } else { 0 };
            if m.menu == 0 || query(m.cm, m.menu, 0, FIRST, 0x7FFF, flags) < 0 {
                return Err("QueryContextMenu".into());
            }
            // Submenus such as "Open with" fill themselves when told they open.
            let mut cm2 = std::ptr::null_mut();
            type Qi = extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
            let qi: Qi = std::mem::transmute(method(m.cm, 0));
            if qi(m.cm, &IID_ICONTEXTMENU2, &mut cm2) < 0 {
                cm2 = std::ptr::null_mut();
            }
            m.items = read(m.menu, cm2);
            release(cm2);
            Ok(m)
        }
    }

    /// Runs an entry. Ok(true): a command ran (the panels should be reread).
    pub fn invoke(&self, id: u32) -> Result<bool, String> {
        if id < FIRST {
            return Ok(false);
        }
        let info = InvokeInfo {
            size: std::mem::size_of::<InvokeInfo>() as u32,
            mask: 0,
            hwnd: self.hwnd,
            // MAKEINTRESOURCE: the command offset in place of a verb string.
            verb: (id - FIRST) as usize as *const u8,
            params: std::ptr::null(),
            dir: std::ptr::null(),
            show: 1,
            hotkey: 0,
            icon: 0,
        };
        // SAFETY: `cm` lives as long as self.
        unsafe {
            type Invoke = extern "system" fn(*mut c_void, *const InvokeInfo) -> i32;
            let invoke: Invoke = std::mem::transmute(method(self.cm, 4));
            let hr = invoke(self.cm, &info);
            if hr >= 0 { Ok(true) } else { Err(format!("0x{:08X}", hr as u32)) }
        }
    }
}

impl Drop for ShellMenu {
    fn drop(&mut self) {
        // SAFETY: each pointer was obtained in `new` and is released once.
        unsafe {
            if self.menu != 0 {
                DestroyMenu(self.menu);
            }
            release(self.cm);
            release(self.folder);
            for p in &self.pidls {
                CoTaskMemFree(*p);
            }
        }
    }
}

/// "&Open\tCtrl+O" → "Open".
fn clean(s: &str) -> String {
    let s = s.split('\t').next().unwrap_or("");
    let mut out = String::with_capacity(s.len());
    let mut amp = false;
    for c in s.chars() {
        if c == '&' && !amp {
            amp = true;
            continue;
        }
        amp = false;
        out.push(c);
    }
    out.trim().to_string()
}

unsafe fn read(menu: isize, cm2: *mut c_void) -> Vec<Item> {
    const MIIM_STATE: u32 = 1;
    const MIIM_ID: u32 = 2;
    const MIIM_SUBMENU: u32 = 4;
    const MIIM_STRING: u32 = 0x40;
    const MIIM_FTYPE: u32 = 0x100;
    const MFT_SEPARATOR: u32 = 0x800;
    const MFS_DISABLED: u32 = 3;
    const WM_INITMENUPOPUP: u32 = 0x117;
    let mut v: Vec<Item> = Vec::new();
    for i in 0..GetMenuItemCount(menu).max(0) as u32 {
        let mut buf = [0u16; 260];
        let mut mi: MenuItemInfo = std::mem::zeroed();
        mi.size = std::mem::size_of::<MenuItemInfo>() as u32;
        mi.mask = MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_FTYPE;
        mi.text = buf.as_mut_ptr();
        mi.cch = buf.len() as u32 - 1;
        if GetMenuItemInfoW(menu, i, 1, &mut mi) == 0 {
            continue;
        }
        if mi.ftype & MFT_SEPARATOR != 0 {
            if v.last().is_some_and(|l| !l.label.is_empty()) {
                v.push(Item { label: String::new(), id: 0, disabled: false, sub: Vec::new() });
            }
            continue;
        }
        let label = clean(&String::from_utf16_lossy(&buf[..mi.cch as usize]));
        // Owner-drawn entries without text cannot be shown.
        if label.is_empty() {
            continue;
        }
        let mut sub = Vec::new();
        if mi.sub != 0 {
            if !cm2.is_null() {
                type Handle = extern "system" fn(*mut c_void, u32, usize, isize) -> i32;
                let handle: Handle = std::mem::transmute(method(cm2, 6));
                handle(cm2, WM_INITMENUPOPUP, mi.sub as usize, i as isize);
            }
            sub = read(mi.sub, cm2);
            if sub.is_empty() {
                continue;
            }
        }
        v.push(Item { label, id: mi.id, disabled: mi.state & MFS_DISABLED != 0, sub });
    }
    while v.last().is_some_and(|l| l.label.is_empty()) {
        v.pop();
    }
    v
}
