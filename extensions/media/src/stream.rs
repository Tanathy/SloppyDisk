//! A file as a COM stream. Media Foundation's own file streams keep others from
//! deleting or renaming the file; `std` opens it shared.

use sc_base::com::{Error, Guid, Object, Raw, Serve, Served, E_NOTIMPL};
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::sync::{Mutex, MutexGuard};

const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const ACCESS_DENIED: Error = Error(0x8003_0005_u32 as i32);
const INVALID_FUNCTION: Error = Error(0x8003_0001_u32 as i32);
const INVALID_POINTER: Error = Error(0x8003_0009_u32 as i32);
const READ_FAULT: Error = Error(0x8003_001E_u32 as i32);

/// STATSTG.
#[repr(C)]
#[derive(Default)]
struct Stat {
    name: usize,
    kind: u32,
    size: u64,
    times: [[u32; 2]; 3],
    mode: u32,
    locks: u32,
    class: Guid,
    state: u32,
    reserved: u32,
}

/// Read-only.
pub struct FileStream {
    file: File,
    at: Mutex<u64>,
}

impl FileStream {
    /// An IStream.
    pub fn open(file: File) -> Object {
        Served::object(FileStream { file, at: Mutex::new(0) })
    }

    fn at(&self) -> MutexGuard<'_, u64> {
        self.at.lock().unwrap_or_else(|e| e.into_inner())
    }

    unsafe extern "system" fn read(o: Raw, to: *mut u8, len: u32, done: *mut u32) -> i32 {
        if to.is_null() {
            return INVALID_POINTER.0;
        }
        // SAFETY: called on ours; the caller gives `len` writable bytes.
        let (this, buf) = unsafe { (Served::<Self>::of(o), std::slice::from_raw_parts_mut(to, len as usize)) };
        let mut at = this.at();
        let mut n = 0;
        while n < buf.len() {
            match this.file.seek_read(&mut buf[n..], *at) {
                Ok(0) => break,
                Ok(k) => (n, *at) = (n + k, *at + k as u64),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return READ_FAULT.0,
            }
        }
        if !done.is_null() {
            // SAFETY: optional out pointer, checked.
            unsafe { *done = n as u32 };
        }
        if n < buf.len() { S_FALSE } else { S_OK }
    }

    unsafe extern "system" fn write(_: Raw, _: *const u8, _: u32, _: *mut u32) -> i32 {
        ACCESS_DENIED.0
    }

    unsafe extern "system" fn seek(o: Raw, by: i64, from: u32, new: *mut u64) -> i32 {
        // SAFETY: called on ours.
        let this = unsafe { Served::<Self>::of(o) };
        let mut at = this.at();
        let base = match from {
            0 => 0,
            1 => *at,
            2 => match this.file.metadata() {
                Ok(m) => m.len(),
                Err(_) => return READ_FAULT.0,
            },
            _ => return INVALID_FUNCTION.0,
        };
        let Some(to) = base.checked_add_signed(by) else { return INVALID_FUNCTION.0 };
        *at = to;
        if !new.is_null() {
            // SAFETY: optional out pointer, checked.
            unsafe { *new = to };
        }
        S_OK
    }

    unsafe extern "system" fn set_size(_: Raw, _: u64) -> i32 {
        ACCESS_DENIED.0
    }

    unsafe extern "system" fn copy_to(_: Raw, _: Raw, _: u64, _: *mut u64, _: *mut u64) -> i32 {
        E_NOTIMPL.0
    }

    unsafe extern "system" fn commit(_: Raw, _: u32) -> i32 {
        S_OK
    }

    unsafe extern "system" fn revert(_: Raw) -> i32 {
        S_OK
    }

    /// Locking and unlocking a region.
    unsafe extern "system" fn lock(_: Raw, _: u64, _: u64, _: u32) -> i32 {
        INVALID_FUNCTION.0
    }

    unsafe extern "system" fn stat(o: Raw, out: *mut Stat, _: u32) -> i32 {
        const STREAM: u32 = 2;
        if out.is_null() {
            return INVALID_POINTER.0;
        }
        // SAFETY: called on ours; the pointer is checked. No name is given, so the caller has
        // nothing to free.
        unsafe {
            let Ok(m) = Served::<Self>::of(o).file.metadata() else { return READ_FAULT.0 };
            out.write(Stat { kind: STREAM, size: m.len(), ..Stat::default() });
        }
        S_OK
    }

    unsafe extern "system" fn twin(o: Raw, out: *mut Raw) -> i32 {
        if out.is_null() {
            return INVALID_POINTER.0;
        }
        // SAFETY: called on ours; the pointer is checked, and the reference goes to the caller.
        unsafe {
            let this = Served::<Self>::of(o);
            let Ok(file) = this.file.try_clone() else { return READ_FAULT.0 };
            let new = std::mem::ManuallyDrop::new(Served::object(FileStream { file, at: Mutex::new(*this.at()) }));
            *out = new.raw();
        }
        S_OK
    }
}

impl Serve for FileStream {
    /// ISequentialStream, IStream.
    const IDS: &'static [Guid] = &[Guid::new(0x0c733a30_2a1c_11ce_ade5_00aa0044773d), Guid::new(0x0000000c_0000_0000_c000_000000000046)];
    const TABLE: &'static [*const ()] = &[
        Served::<Self>::query as *const (),
        Served::<Self>::add as *const (),
        Served::<Self>::release as *const (),
        Self::read as *const (),
        Self::write as *const (),
        Self::seek as *const (),
        Self::set_size as *const (),
        Self::copy_to as *const (),
        Self::commit as *const (),
        Self::revert as *const (),
        Self::lock as *const (),
        Self::lock as *const (),
        Self::stat as *const (),
        Self::twin as *const (),
    ];
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_base::com;

    #[test]
    fn a_file_read_as_a_stream() {
        let p = std::env::temp_dir().join(format!("sc_media_stream_{}", std::process::id()));
        std::fs::write(&p, b"0123456789").unwrap();
        let s = FileStream::open(File::open(&p).unwrap());
        let read = |s: &Object, n: u32| {
            let (mut b, mut got) = (vec![0u8; n as usize], 0);
            // SAFETY: Read of a stream, into a buffer with its length.
            let r = unsafe { com!(s, 3, (b.as_mut_ptr() => *mut u8, n => u32, &mut got => *mut u32) -> i32) };
            b.truncate(got as usize);
            (r, String::from_utf8(b).unwrap())
        };
        // SAFETY: Seek of a stream.
        let seek = |by: i64, from: u32| {
            let mut at = 0;
            (unsafe { com!(s, 5, (by => i64, from => u32, &mut at => *mut u64) -> i32) }, at)
        };
        assert_eq!(read(&s, 4), (S_OK, "0123".into()));
        assert_eq!(seek(-3, 2), (S_OK, 7));
        // SAFETY: Clone of a stream.
        let twin = com::out(|o| unsafe { com!(s, 13, (o => *mut Raw) -> i32) }).unwrap();
        assert_eq!(read(&s, 9), (S_FALSE, "789".into()));
        assert_eq!(read(&twin, 2), (S_OK, "78".into()));
        assert_eq!(seek(-20, 1).0, INVALID_FUNCTION.0);
        let mut stat = Stat::default();
        // SAFETY: Stat of a stream.
        assert_eq!(unsafe { com!(s, 12, (&mut stat => *mut Stat, 1 => u32) -> i32) }, S_OK);
        assert_eq!((stat.size, stat.kind, stat.name), (10, 2, 0));
        // Open, and yet others may delete it.
        std::fs::remove_file(&p).unwrap();
    }
}
