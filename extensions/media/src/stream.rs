//! A file as a COM stream. Media Foundation's own file streams keep others from
//! deleting or renaming the file; `std` opens it shared.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::sync::{Mutex, MutexGuard};
use windows::core::{implement, Result, HRESULT};
use windows::Win32::Foundation::{E_NOTIMPL, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_INVALIDPOINTER, STG_E_READFAULT, S_FALSE, S_OK};
use windows::Win32::System::Com::{ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET};

/// Read-only.
#[implement(IStream)]
pub struct FileStream {
    file: File,
    at: Mutex<u64>,
}

impl FileStream {
    pub fn open(file: File) -> IStream {
        FileStream { file, at: Mutex::new(0) }.into()
    }

    fn at(&self) -> MutexGuard<'_, u64> {
        self.at.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ISequentialStream_Impl for FileStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        let mut at = self.at();
        // SAFETY: the caller gives `cb` writable bytes.
        let buf = unsafe { std::slice::from_raw_parts_mut(pv.cast::<u8>(), cb as usize) };
        let mut n = 0;
        while n < buf.len() {
            match self.file.seek_read(&mut buf[n..], *at) {
                Ok(0) => break,
                Ok(k) => (n, *at) = (n + k, *at + k as u64),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return STG_E_READFAULT,
            }
        }
        if !pcbread.is_null() {
            // SAFETY: optional out pointer, checked.
            unsafe { *pcbread = n as u32 };
        }
        if n < buf.len() { S_FALSE } else { S_OK }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for FileStream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, new: *mut u64) -> Result<()> {
        let mut at = self.at();
        let base = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => self.file.metadata()?.len(),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = base.checked_add_signed(by).ok_or(STG_E_INVALIDFUNCTION)?;
        if !new.is_null() {
            // SAFETY: optional out pointer, checked.
            unsafe { *new = *at };
        }
        Ok(())
    }

    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if out.is_null() {
            return Err(STG_E_INVALIDPOINTER.into());
        }
        let size = self.file.metadata()?.len();
        // SAFETY: checked; no name is given, so the caller has nothing to free.
        unsafe { *out = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: size, ..Default::default() } };
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn CopyTo(&self, _: Option<&IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Ok(())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn Clone(&self) -> Result<IStream> {
        Ok(FileStream { file: self.file.try_clone()?, at: Mutex::new(*self.at()) }.into())
    }
}
