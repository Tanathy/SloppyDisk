//! The part of the C interface that is used. GLib keeps it stable within 2.x.

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr};
use std::io;
use std::sync::OnceLock;

type P = *mut c_void;
type S = *const c_char;
type E = *mut *mut GError;
pub type Ready = unsafe extern "C" fn(P, P, P);

#[repr(C)]
pub struct GError {
    domain: u32,
    code: c_int,
    message: *mut c_char,
}

#[repr(C)]
pub struct GList {
    pub data: P,
    pub next: *mut GList,
    prev: *mut GList,
}

/// GFileType
pub const TYPE_DIRECTORY: c_int = 2;
pub const TYPE_MOUNTABLE: c_int = 6;
/// GFileCopyFlags
pub const OVERWRITE: c_int = 1;
/// GMountOperationResult
pub const HANDLED: c_int = 0;
pub const ABORTED: c_int = 1;
/// GAskPasswordFlags
pub const ANONYMOUS_SUPPORTED: c_int = 16;
/// GPasswordSave
pub const SAVE_FOR_SESSION: c_int = 1;
pub const SAVE_PERMANENTLY: c_int = 2;

/// Places in `libs`.
const GIO: usize = 0;
const GOBJECT: usize = 1;
const GLIB: usize = 2;

/// Loads each function by its C name; a missing library or function is an error once.
macro_rules! table {
    ($($field:ident = $sym:literal in $lib:ident : fn($($a:ty),*) $(-> $r:ty)?;)*) => {
        pub struct Gio {
            $(pub $field: unsafe extern "C" fn($($a),*) $(-> $r)?,)*
        }
        fn load() -> Result<Gio, libloading::Error> {
            // SAFETY: GLib may be loaded at any time; the types are those of its headers,
            // and the libraries are never unloaded.
            unsafe {
                let libs: &'static [libloading::Library; 3] = Box::leak(Box::new([
                    libloading::Library::new("libgio-2.0.so.0")?,
                    libloading::Library::new("libgobject-2.0.so.0")?,
                    libloading::Library::new("libglib-2.0.so.0")?,
                ]));
                Ok(Gio { $($field: *libs[$lib].get(concat!($sym, "\0").as_bytes())?,)* })
            }
        }
    };
}

table! {
    vfs_default = "g_vfs_get_default" in GIO: fn() -> P;
    vfs_schemes = "g_vfs_get_supported_uri_schemes" in GIO: fn(P) -> *const S;
    file_new_for_uri = "g_file_new_for_uri" in GIO: fn(S) -> P;
    file_new_for_path = "g_file_new_for_path" in GIO: fn(S) -> P;
    file_child = "g_file_get_child" in GIO: fn(P, S) -> P;
    file_uri = "g_file_get_uri" in GIO: fn(P) -> *mut c_char;
    file_path = "g_file_get_path" in GIO: fn(P) -> *mut c_char;
    enumerate = "g_file_enumerate_children" in GIO: fn(P, S, c_int, P, E) -> P;
    next_file = "g_file_enumerator_next_file" in GIO: fn(P, P, E) -> P;
    query_info = "g_file_query_info" in GIO: fn(P, S, c_int, P, E) -> P;
    info_name = "g_file_info_get_name" in GIO: fn(P) -> S;
    info_display = "g_file_info_get_display_name" in GIO: fn(P) -> S;
    info_type = "g_file_info_get_file_type" in GIO: fn(P) -> c_int;
    info_u64 = "g_file_info_get_attribute_uint64" in GIO: fn(P, S) -> u64;
    info_string = "g_file_info_get_attribute_string" in GIO: fn(P, S) -> S;
    read = "g_file_read" in GIO: fn(P, P, E) -> P;
    replace = "g_file_replace" in GIO: fn(P, S, c_int, c_int, P, E) -> P;
    copy = "g_file_copy" in GIO: fn(P, P, c_int, P, *const c_void, P, E) -> c_int;
    make_directory = "g_file_make_directory" in GIO: fn(P, P, E) -> c_int;
    delete = "g_file_delete" in GIO: fn(P, P, E) -> c_int;
    set_display_name = "g_file_set_display_name" in GIO: fn(P, S, P, E) -> P;
    stream_read = "g_input_stream_read" in GIO: fn(P, P, usize, P, E) -> isize;
    write_all = "g_output_stream_write_all" in GIO: fn(P, *const c_void, usize, *mut usize, P, E) -> c_int;
    close = "g_output_stream_close" in GIO: fn(P, P, E) -> c_int;
    mount = "g_file_mount_enclosing_volume" in GIO: fn(P, c_int, P, P, Option<Ready>, P);
    mount_finish = "g_file_mount_enclosing_volume_finish" in GIO: fn(P, P, E) -> c_int;
    mount_op_new = "g_mount_operation_new" in GIO: fn() -> P;
    op_reply = "g_mount_operation_reply" in GIO: fn(P, c_int);
    op_anonymous = "g_mount_operation_set_anonymous" in GIO: fn(P, c_int);
    op_user = "g_mount_operation_set_username" in GIO: fn(P, S);
    op_domain = "g_mount_operation_set_domain" in GIO: fn(P, S);
    op_password = "g_mount_operation_set_password" in GIO: fn(P, S);
    op_save = "g_mount_operation_set_password_save" in GIO: fn(P, c_int);
    monitor_get = "g_volume_monitor_get" in GIO: fn() -> P;
    monitor_volumes = "g_volume_monitor_get_volumes" in GIO: fn(P) -> *mut GList;
    monitor_mounts = "g_volume_monitor_get_mounts" in GIO: fn(P) -> *mut GList;
    volume_name = "g_volume_get_name" in GIO: fn(P) -> *mut c_char;
    volume_root = "g_volume_get_activation_root" in GIO: fn(P) -> P;
    mount_name = "g_mount_get_name" in GIO: fn(P) -> *mut c_char;
    mount_root = "g_mount_get_root" in GIO: fn(P) -> P;
    io_error_domain = "g_io_error_quark" in GIO: fn() -> u32;
    unref = "g_object_unref" in GOBJECT: fn(P);
    connect = "g_signal_connect_data" in GOBJECT: fn(P, S, *const c_void, P, *const c_void, c_uint) -> c_ulong;
    free = "g_free" in GLIB: fn(P);
    list_free = "g_list_free" in GLIB: fn(*mut GList);
    error_free = "g_error_free" in GLIB: fn(*mut GError);
    context_new = "g_main_context_new" in GLIB: fn() -> P;
    context_unref = "g_main_context_unref" in GLIB: fn(P);
    context_push = "g_main_context_push_thread_default" in GLIB: fn(P);
    context_pop = "g_main_context_pop_thread_default" in GLIB: fn(P);
    context_iteration = "g_main_context_iteration" in GLIB: fn(P, c_int) -> c_int;
}

pub fn gio() -> io::Result<&'static Gio> {
    static G: OnceLock<Result<Gio, String>> = OnceLock::new();
    G.get_or_init(|| load().map_err(|e| e.to_string())).as_ref().map_err(|e| io::Error::new(io::ErrorKind::Unsupported, e.clone()))
}

impl Gio {
    /// Takes the error over: frees it, keeps its text and what kind it is.
    ///
    /// SAFETY: `e` is null or a GError nobody else frees.
    pub unsafe fn check(&self, e: *mut GError) -> io::Result<()> {
        use io::ErrorKind::*;
        if e.is_null() {
            return Ok(());
        }
        let kind = match (*e).code {
            _ if (*e).domain != (self.io_error_domain)() => Other,
            1 => NotFound,
            2 | 17 => AlreadyExists,
            5 => DirectoryNotEmpty,
            12 => StorageFull,
            14 => PermissionDenied,
            15 => Unsupported,
            16 => NotConnected,
            21 => ReadOnlyFilesystem,
            24 => TimedOut,
            28 => HostUnreachable,
            _ => Other,
        };
        let text = CStr::from_ptr((*e).message).to_string_lossy().into_owned();
        (self.error_free)(e);
        Err(io::Error::new(kind, text))
    }
}

/// One reference to a GObject.
pub struct Obj(pub &'static Gio, pub P);

// SAFETY: reference counts are atomic; each object is used by one thread at a time.
unsafe impl Send for Obj {}

impl Drop for Obj {
    fn drop(&mut self) {
        if !self.1.is_null() {
            // SAFETY: the reference is ours.
            unsafe { (self.0.unref)(self.1) };
        }
    }
}
