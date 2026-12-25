//! The part of GStreamer's C interface that is used, loaded at run time. It is stable within 1.x.

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::sync::OnceLock;

pub type P = *mut c_void;
pub type S = *const c_char;
pub type OnMessage = unsafe extern "C" fn(P, *mut Message, P) -> c_int;

#[repr(C)]
struct MiniObject {
    kind: usize,
    refcount: c_int,
    lockstate: c_int,
    flags: c_uint,
    functions: [P; 3],
    priv_uint: c_uint,
    priv_pointer: P,
}

/// GstMessage, as far as it is read.
#[repr(C)]
pub struct Message {
    object: MiniObject,
    pub kind: c_uint,
}

/// GstMessageType
pub const EOS: c_int = 1;
pub const ERROR: c_int = 1 << 1;
pub const CLOCK_LOST: c_int = 1 << 10;
pub const DURATION_CHANGED: c_int = 1 << 18;
pub const ASYNC_DONE: c_int = 1 << 21;
/// GstBusSyncReply
pub const DROP: c_int = 0;
/// GstState
pub const NULL: c_int = 1;
pub const PAUSED: c_int = 3;
pub const PLAYING: c_int = 4;
/// GstFormat
pub const TIME: c_int = 3;
/// GstSeekFlags
pub const FLUSH: c_int = 1;
pub const ACCURATE: c_int = 1 << 1;

/// Places in `libs`.
const GST: usize = 0;
const APP: usize = 1;
const GOBJECT: usize = 2;
const GLIB: usize = 3;

/// Loads each function by its C name; None when a library or a function is missing.
macro_rules! table {
    ($($field:ident = $sym:literal in $lib:ident : $f:ty;)*) => {
        pub struct Gst {
            $(pub $field: $f,)*
        }
        fn load() -> Result<Gst, libloading::Error> {
            // SAFETY: the types are those of the headers, and the libraries are never unloaded.
            unsafe {
                let libs: &'static [libloading::Library; 4] = Box::leak(Box::new([
                    libloading::Library::new("libgstreamer-1.0.so.0")?,
                    libloading::Library::new("libgstapp-1.0.so.0")?,
                    libloading::Library::new("libgobject-2.0.so.0")?,
                    libloading::Library::new("libglib-2.0.so.0")?,
                ]));
                Ok(Gst { $($field: *libs[$lib].get(concat!($sym, "\0").as_bytes())?,)* })
            }
        }
    };
}

table! {
    init_check = "gst_init_check" in GST: unsafe extern "C" fn(P, P, P) -> c_int;
    filename_to_uri = "gst_filename_to_uri" in GST: unsafe extern "C" fn(S, P) -> *mut c_char;
    factory_find = "gst_element_factory_find" in GST: unsafe extern "C" fn(S) -> P;
    factory_make = "gst_element_factory_make" in GST: unsafe extern "C" fn(S, S) -> P;
    parse_bin = "gst_parse_bin_from_description" in GST: unsafe extern "C" fn(S, c_int, P) -> P;
    by_name = "gst_bin_get_by_name" in GST: unsafe extern "C" fn(P, S) -> P;
    set_arg = "gst_util_set_object_arg" in GST: unsafe extern "C" fn(P, S, S);
    set_state = "gst_element_set_state" in GST: unsafe extern "C" fn(P, c_int) -> c_int;
    seek = "gst_element_seek_simple" in GST: unsafe extern "C" fn(P, c_int, c_int, i64) -> c_int;
    position = "gst_element_query_position" in GST: unsafe extern "C" fn(P, c_int, *mut i64) -> c_int;
    duration = "gst_element_query_duration" in GST: unsafe extern "C" fn(P, c_int, *mut i64) -> c_int;
    bus = "gst_element_get_bus" in GST: unsafe extern "C" fn(P) -> P;
    on_message = "gst_bus_set_sync_handler" in GST: unsafe extern "C" fn(P, OnMessage, P, unsafe extern "C" fn(P));
    unref = "gst_object_unref" in GST: unsafe extern "C" fn(P);
    mini_unref = "gst_mini_object_unref" in GST: unsafe extern "C" fn(P);
    sample_caps = "gst_sample_get_caps" in GST: unsafe extern "C" fn(P) -> P;
    sample_buffer = "gst_sample_get_buffer" in GST: unsafe extern "C" fn(P) -> P;
    caps_structure = "gst_caps_get_structure" in GST: unsafe extern "C" fn(P, c_uint) -> P;
    structure_int = "gst_structure_get_int" in GST: unsafe extern "C" fn(P, S, *mut c_int) -> c_int;
    buffer_extract = "gst_buffer_extract" in GST: unsafe extern "C" fn(P, usize, P, usize) -> usize;
    try_sample = "gst_app_sink_try_pull_sample" in APP: unsafe extern "C" fn(P, u64) -> P;
    try_preroll = "gst_app_sink_try_pull_preroll" in APP: unsafe extern "C" fn(P, u64) -> P;
    object_set = "g_object_set" in GOBJECT: unsafe extern "C" fn(P, S, ...);
    object_get = "g_object_get" in GOBJECT: unsafe extern "C" fn(P, S, ...);
    free = "g_free" in GLIB: unsafe extern "C" fn(P);
}

/// Loaded and initialised once; the first call may take long (it reads every plugin).
pub fn gst() -> Option<&'static Gst> {
    static G: OnceLock<Option<Gst>> = OnceLock::new();
    G.get_or_init(|| {
        let g = load().ok()?;
        // SAFETY: no arguments and no error wanted: all may be null.
        (unsafe { (g.init_check)(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) } != 0).then_some(g)
    })
    .as_ref()
}

/// One reference to a GstObject.
pub struct Obj(pub &'static Gst, pub P);

impl Drop for Obj {
    fn drop(&mut self) {
        // SAFETY: never null, and the reference is ours.
        unsafe { (self.0.unref)(self.1) };
    }
}
