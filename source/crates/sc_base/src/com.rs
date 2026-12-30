//! What it takes to call COM objects and to be one: references that count themselves, calls
//! by the place in the object's table, strings and values the system hands over.

use std::ffi::c_void;
use std::ptr::{null, null_mut, NonNull};
use std::sync::atomic::{fence, AtomicU32, Ordering};

pub type Raw = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Guid(u32, u16, u16, [u8; 8]);

impl Guid {
    /// From its digits as they are written.
    pub const fn new(v: u128) -> Guid {
        Guid((v >> 96) as u32, (v >> 80) as u16, (v >> 64) as u16, (v as u64).to_be_bytes())
    }
}

/// PROPERTYKEY.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Key {
    pub set: Guid,
    pub id: u32,
}

/// An HRESULT that tells of a failure.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Error(pub i32);

pub type Result<T> = std::result::Result<T, Error>;

pub const E_NOTIMPL: Error = Error(0x8000_4001_u32 as i32);
pub const E_NOINTERFACE: Error = Error(0x8000_4002_u32 as i32);
pub const E_FAIL: Error = Error(0x8000_4005_u32 as i32);

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *const c_void, model: u32) -> i32;
    fn CoCreateInstance(class: *const Guid, outer: Raw, context: u32, id: *const Guid, out: *mut Raw) -> i32;
    fn CoTaskMemFree(p: *const c_void);
    fn PropVariantClear(v: *mut Variant) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn FormatMessageW(flags: u32, source: *const c_void, id: u32, lang: u32, buf: *mut u16, n: u32, args: *const c_void) -> u32;
}

impl std::fmt::Display for Error {
    /// In the words of Windows.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const FROM_SYSTEM: u32 = 0x1000;
        const IGNORE_INSERTS: u32 = 0x200;
        let mut b = [0u16; 512];
        // SAFETY: the buffer carries its length.
        let n = unsafe { FormatMessageW(FROM_SYSTEM | IGNORE_INSERTS, null(), self.0 as u32, 0, b.as_mut_ptr(), b.len() as u32, null()) };
        match String::from_utf16_lossy(&b[..n as usize]).trim_end() {
            "" => write!(f, "0x{:08X}", self.0),
            s => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

pub fn check(result: i32) -> Result<()> {
    if result < 0 { Err(Error(result)) } else { Ok(()) }
}

/// NUL at the end.
pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    crate::wide(s.as_ref())
}

/// COM for this thread, in the apartment without a message loop. "Already there" is fine.
pub fn start() -> Result<()> {
    // SAFETY: plain initialisation of the thread.
    check(unsafe { CoInitializeEx(null(), 0) })
}

/// A reference of our own to an object.
#[repr(transparent)]
#[derive(PartialEq, Eq, Debug)]
pub struct Object(NonNull<c_void>);

/// Calls the method at a place of the object's table: `com!(object, 5, (x => u32) -> i32)`.
/// The place, the types and what is passed have to be those of the interface held.
#[macro_export]
macro_rules! com {
    ($o:expr, $at:literal, ($($a:expr => $t:ty),*) -> $r:ty) => {{
        // Held to the end of the call.
        let held = &$o;
        let o: $crate::com::Raw = $crate::com::Object::raw(held);
        let table = *o.cast::<*const *const ()>();
        let f: unsafe extern "system" fn($crate::com::Raw $(, $t)*) -> $r = std::mem::transmute(*table.add($at));
        f(o $(, $a)*)
    }};
}

impl Object {
    pub fn raw(&self) -> Raw {
        self.0.as_ptr()
    }

    /// The object behind another of its interfaces.
    pub fn query(&self, id: &Guid) -> Result<Object> {
        // SAFETY: every object starts with this method.
        out(|o| unsafe { com!(self, 0, (id => *const Guid, o => *mut Raw) -> i32) })
    }
}

impl Clone for Object {
    fn clone(&self) -> Self {
        // SAFETY: every object has it there.
        unsafe { com!(self, 1, () -> u32) };
        Object(self.0)
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: gives back the one reference that is ours.
        unsafe { com!(self, 2, () -> u32) };
    }
}

/// The object a call hands over, with its reference.
pub fn out(f: impl FnOnce(*mut Raw) -> i32) -> Result<Object> {
    let mut p = null_mut();
    check(f(&mut p))?;
    NonNull::new(p).map(Object).ok_or(E_FAIL)
}

/// The string a call hands over.
pub fn out_text(f: impl FnOnce(*mut *mut u16) -> i32) -> Result<String> {
    let mut p = null_mut();
    check(f(&mut p))?;
    // SAFETY: as COM has it, the string is the caller's to free.
    Ok(unsafe { take_text(p) })
}

/// Reads a string and frees it.
///
/// # Safety
/// `p` is null or a string that ends with NUL and came from COM's allocator.
pub unsafe fn take_text(p: *mut u16) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: by the caller.
    unsafe {
        let n = (0..).take_while(|i| *p.add(*i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        CoTaskMemFree(p.cast());
        s
    }
}

/// An object of a class that lives in this process.
pub fn create(class: &Guid, id: &Guid) -> Result<Object> {
    const IN_PROCESS: u32 = 1;
    // SAFETY: both ids live through the call.
    out(|o| unsafe { CoCreateInstance(class, null_mut(), IN_PROCESS, id, o) })
}

/// PROPVARIANT: a value of any type, freed with what it holds.
#[repr(C)]
pub struct Variant {
    kind: u16,
    reserved: [u16; 3],
    value: [usize; 16 / size_of::<usize>()],
}

impl Default for Variant {
    fn default() -> Self {
        Variant { kind: 0, reserved: [0; 3], value: [0; 16 / size_of::<usize>()] }
    }
}

impl Variant {
    pub fn is_empty(&self) -> bool {
        self.kind == 0
    }

    /// A single number, yes/no or date; a date as seconds since 1970.
    pub fn number(&self) -> Option<f64> {
        let b = self.value[0] as u64;
        Some(match self.kind {
            2 => b as i16 as f64,
            3 | 22 => b as i32 as f64,
            4 => f32::from_bits(b as u32) as f64,
            5 => f64::from_bits(b),
            // True is -1.
            11 => f64::from(b as u16 != 0),
            16 => b as i8 as f64,
            17 => b as u8 as f64,
            18 => b as u16 as f64,
            19 | 23 => b as u32 as f64,
            20 => b as i64 as f64,
            21 => b as f64,
            // FILETIME: 100 ns since 1601.
            64 => b as f64 / 1e7 - 11_644_473_600.0,
            _ => return None,
        })
    }

    /// A string (VT_LPWSTR) that stays the caller's; `f` gets to see it.
    pub fn with_text<R>(s: &str, f: impl FnOnce(&Variant) -> R) -> R {
        let text = wide(s);
        let mut v = std::mem::ManuallyDrop::new(Variant { kind: 31, ..Variant::default() });
        v.value[0] = text.as_ptr() as usize;
        f(&v)
    }
}

impl Drop for Variant {
    fn drop(&mut self) {
        // SAFETY: what it holds came from the system.
        unsafe { PropVariantClear(self) };
    }
}

/// Something of ours that others call as a COM object, from any thread.
pub trait Serve: Send + Sync + Sized + 'static {
    /// Its interfaces besides IUnknown.
    const IDS: &'static [Guid];
    /// All its methods in their order; the first three are those of `Served<Self>`.
    const TABLE: &'static [*const ()];
}

#[repr(C)]
pub struct Served<T> {
    table: *const *const (),
    refs: AtomicU32,
    this: T,
}

const IUNKNOWN: Guid = Guid::new(0x00000000_0000_0000_c000_000000000046);
/// Says that the object may be called from everywhere.
const IAGILE: Guid = Guid::new(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);

impl<T: Serve> Served<T> {
    pub fn object(this: T) -> Object {
        let p = Box::into_raw(Box::new(Served { table: T::TABLE.as_ptr(), refs: AtomicU32::new(1), this }));
        // SAFETY: a box is never null.
        Object(unsafe { NonNull::new_unchecked(p.cast()) })
    }

    /// Ours, inside a method.
    ///
    /// # Safety
    /// `o` is what a method of `T::TABLE` was called on.
    pub unsafe fn of<'a>(o: Raw) -> &'a T {
        // SAFETY: by the caller; it holds a reference while it calls.
        unsafe { &(*o.cast::<Self>()).this }
    }

    /// # Safety
    /// These three are for `T::TABLE` alone.
    pub unsafe extern "system" fn query(o: Raw, id: *const Guid, to: *mut Raw) -> i32 {
        // SAFETY: as COM calls it, with an id and a place for the answer.
        unsafe {
            let known = *id == IUNKNOWN || *id == IAGILE || T::IDS.contains(&*id);
            *to = if known { o } else { null_mut() };
            if !known {
                return E_NOINTERFACE.0;
            }
            Self::add(o);
        }
        0
    }

    /// # Safety
    /// As `query`.
    pub unsafe extern "system" fn add(o: Raw) -> u32 {
        // SAFETY: the caller has a reference.
        unsafe { (*o.cast::<Self>()).refs.fetch_add(1, Ordering::Relaxed) + 1 }
    }

    /// # Safety
    /// As `query`.
    pub unsafe extern "system" fn release(o: Raw) -> u32 {
        // SAFETY: the caller gives its reference back; the last one ends the box.
        unsafe {
            let left = (*o.cast::<Self>()).refs.fetch_sub(1, Ordering::Release) - 1;
            if left == 0 {
                fence(Ordering::Acquire);
                drop(Box::from_raw(o.cast::<Self>()));
            }
            left
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const ID: Guid = Guid::new(0x6f79d558_3e96_4549_a1d1_7d75d2288814);

    struct Adder(u32, #[allow(dead_code)] Arc<()>);

    unsafe extern "system" fn add_to(o: Raw, n: u32, to: *mut u32) -> i32 {
        // SAFETY: only called below.
        unsafe { *to = Served::<Adder>::of(o).0 + n };
        0
    }

    impl Serve for Adder {
        const IDS: &'static [Guid] = &[ID];
        const TABLE: &'static [*const ()] = &[Served::<Self>::query as *const (), Served::<Self>::add as *const (), Served::<Self>::release as *const (), add_to as *const ()];
    }

    #[test]
    fn an_object_is_called_and_goes_with_its_last_reference() {
        let alive = Arc::new(());
        let o = Served::object(Adder(5, alive.clone()));
        let p = o.query(&ID).unwrap();
        assert_eq!(o.query(&Guid::new(7)), Err(E_NOINTERFACE));
        let q = p.clone();
        drop(o);
        drop(p);
        let mut n = 0;
        // SAFETY: the method above.
        assert_eq!(unsafe { com!(q, 3, (4 => u32, &mut n => *mut u32) -> i32) }, 0);
        assert_eq!((n, Arc::strong_count(&alive)), (9, 2));
        drop(q);
        assert_eq!(Arc::strong_count(&alive), 1);
    }

    #[test]
    fn a_class_of_windows() {
        start().unwrap();
        // The free-threaded property store, and a class nobody has.
        let class = Guid::new(0x9a02e012_6303_4e1e_b9a1_630f802592c5);
        let store = Guid::new(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);
        let o = create(&class, &store);
        assert!(o.is_ok(), "{o:?}");
        let e = create(&Guid::new(1), &store).unwrap_err();
        assert!(!e.to_string().is_empty() && !e.to_string().contains('\n'), "{e}");
    }

    #[test]
    fn guids_lie_as_windows_has_them() {
        // SAFETY: plain bytes.
        let b: [u8; 16] = unsafe { std::mem::transmute(ID) };
        assert_eq!(b, [0x58, 0xd5, 0x79, 0x6f, 0x96, 0x3e, 0x49, 0x45, 0xa1, 0xd1, 0x7d, 0x75, 0xd2, 0x28, 0x88, 0x14]);
        for (kind, bits, n) in [(2, 0xFFFF, Some(-1.0)), (19, 0xFFFF_FFFF, Some(4_294_967_295.0)), (5, 1.5f64.to_bits(), Some(1.5)), (11, 0xFFFF, Some(1.0)), (64, 116_444_736_010_000_000, Some(1.0)), (0x1013, 1, None)] {
            let mut v = std::mem::ManuallyDrop::new(Variant { kind, ..Variant::default() });
            v.value[0] = bits as usize;
            assert_eq!(v.number(), n, "{kind}");
        }
        assert_eq!((size_of::<Key>(), size_of::<Variant>()), (20, 8 + 2 * size_of::<usize>().max(8)));
    }
}
