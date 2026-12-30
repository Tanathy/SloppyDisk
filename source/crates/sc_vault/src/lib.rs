//! Encrypted files for extensions that keep secrets (connections, API keys, tokens).
//! Nothing of the content is stored readable. Two ways:
//! - DPAPI (Windows): only this Windows user can decrypt; no password to type.
//! - a master password: Argon2id → AES-256-GCM; a fresh salt and nonce on every
//!   write, so the file never stays the same. The header line is authenticated too.
//!
//! File: one header line (`SCVAULT 1 dpapi` or `SCVAULT 1 master<salt hex>`), then the
//! data in hex. Writes go to a temp file first, then replace the old one.

use std::io;
use std::path::Path;

const MAGIC: &str = "SCVAULT 1";

/// DPAPI exists here (Windows); elsewhere a master password is needed to write.
pub const DPAPI: bool = cfg!(windows);

pub enum Opened {
    Missing,
    Plain(String),
    /// Encrypted with a master password: `unlock` it.
    Locked,
}

/// What went wrong, for the caller's own (translated) message.
#[derive(Debug, PartialEq, Eq)]
pub enum Fail {
    WrongPassword,
    NeedMaster,
    Damaged,
}

impl Fail {
    fn io(self) -> io::Error {
        let kind = match self {
            Fail::WrongPassword | Fail::NeedMaster => io::ErrorKind::PermissionDenied,
            Fail::Damaged => io::ErrorKind::InvalidData,
        };
        io::Error::new(kind, VaultError(self))
    }
}

#[derive(Debug)]
pub struct VaultError(pub Fail);

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl std::error::Error for VaultError {}

/// The vault reason inside an io::Error made here.
pub fn fail_of(e: &io::Error) -> Option<&Fail> {
    e.get_ref().and_then(|x| x.downcast_ref::<VaultError>()).map(|v| &v.0)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    sc_crypt::random_array()
}

fn split(text: &str) -> (&str, &str) {
    let (h, b) = text.split_once('\n').unwrap_or((text, ""));
    (h.trim(), b)
}

/// Reads a vault: DPAPI content comes back plain at once, a master one as `Locked`.
pub fn read(path: &Path) -> io::Result<Opened> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Opened::Missing),
        Err(e) => return Err(e),
    };
    let (head, body) = split(&text);
    match head.strip_prefix(MAGIC).map(str::trim) {
        Some("dpapi") => {
            let plain = dpapi::unprotect(&unhex(body).ok_or_else(|| Fail::Damaged.io())?)?;
            Ok(Opened::Plain(String::from_utf8(plain).map_err(|_| Fail::Damaged.io())?))
        }
        Some(m) if m.starts_with("master") => Ok(Opened::Locked),
        _ => Err(Fail::Damaged.io()),
    }
}

/// Opens a master-password vault.
pub fn unlock(path: &Path, pw: &str) -> io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    let (head, body) = split(&text);
    let salt = head.strip_prefix(MAGIC).and_then(|m| m.trim().strip_prefix("master")).and_then(unhex).ok_or_else(|| Fail::Damaged.io())?;
    let data = unhex(body).ok_or_else(|| Fail::Damaged.io())?;
    let plain = master::open(pw, &salt, head.as_bytes(), &data)?;
    String::from_utf8(plain).map_err(|_| Fail::Damaged.io())
}

/// Encrypts `plain` into `path`: with `master` when given, else DPAPI.
pub fn write(path: &Path, plain: &str, master: Option<&str>) -> io::Result<()> {
    let text = match master {
        Some(pw) => {
            let salt = random::<16>()?;
            let head = format!("{MAGIC} master{}", hex(&salt));
            let data = master::seal(pw, &salt, head.as_bytes(), plain.as_bytes())?;
            format!("{head}\n{}\n", hex(&data))
        }
        None if DPAPI => format!("{MAGIC} dpapi\n{}\n", hex(&dpapi::protect(plain.as_bytes())?)),
        None => return Err(Fail::NeedMaster.io()),
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

mod master {
    use std::io;

    fn key(pw: &str, salt: &[u8]) -> io::Result<[u8; 32]> {
        let mut k = [0u8; 32];
        // Argon2id with the crate's defaults (19 MiB, 2 passes): slow to guess, quick to open.
        argon2::Argon2::default().hash_password_into(pw.as_bytes(), salt, &mut k).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(k)
    }

    /// nonce (12) ‖ ciphertext ‖ tag (16); `aad` (the header line) is authenticated too.
    pub fn seal(pw: &str, salt: &[u8], aad: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
        let nonce = super::random::<12>()?;
        let mut b = plain.to_vec();
        let tag = sc_crypt::gcm_seal(&key(pw, salt)?, &nonce, aad, &mut b)?;
        Ok([&nonce[..], &b, &tag].concat())
    }

    pub fn open(pw: &str, salt: &[u8], aad: &[u8], data: &[u8]) -> io::Result<Vec<u8>> {
        let damaged = || super::Fail::Damaged.io();
        let (nonce, rest) = data.split_first_chunk().ok_or_else(damaged)?;
        let (sealed, tag) = rest.split_last_chunk().ok_or_else(damaged)?;
        let mut b = sealed.to_vec();
        sc_crypt::gcm_open(&key(pw, salt)?, nonce, aad, &mut b, tag).map_err(|e| if e.kind() == io::ErrorKind::Unsupported { e } else { super::Fail::WrongPassword.io() })?;
        Ok(b)
    }
}

#[cfg(windows)]
mod dpapi {
    use std::io;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    /// CRYPT_INTEGER_BLOB.
    #[repr(C)]
    struct Blob {
        len: u32,
        data: *mut u8,
    }

    /// Both calls have the same form.
    type Turn = unsafe extern "system" fn(*const Blob, *mut c_void, *const Blob, *const c_void, *const c_void, u32, *mut Blob) -> i32;

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(data: *const Blob, name: *mut c_void, entropy: *const Blob, reserved: *const c_void, prompt: *const c_void, flags: u32, out: *mut Blob) -> i32;
        fn CryptUnprotectData(data: *const Blob, name: *mut c_void, entropy: *const Blob, reserved: *const c_void, prompt: *const c_void, flags: u32, out: *mut Blob) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(p: *mut c_void) -> *mut c_void;
    }

    fn run(data: &[u8], turn: Turn) -> io::Result<Vec<u8>> {
        const NO_UI: u32 = 1;
        let input = Blob { len: data.len() as u32, data: data.as_ptr() as *mut u8 };
        let mut out = Blob { len: 0, data: null_mut() };
        // SAFETY: `input` points to `data` for the call; `out` is filled by the API and freed below.
        let ok = unsafe { turn(&input, null_mut(), null(), null(), null(), NO_UI, &mut out) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the API returned `len` bytes at `data`, allocated with LocalAlloc.
        let v = unsafe { std::slice::from_raw_parts(out.data, out.len as usize).to_vec() };
        unsafe { LocalFree(out.data.cast()) };
        Ok(v)
    }

    pub fn protect(data: &[u8]) -> io::Result<Vec<u8>> {
        run(data, CryptProtectData)
    }

    pub fn unprotect(data: &[u8]) -> io::Result<Vec<u8>> {
        run(data, CryptUnprotectData)
    }
}

/// Never written here (`DPAPI`); a file from Windows cannot be opened.
#[cfg(not(windows))]
mod dpapi {
    use std::io;

    pub fn protect(_: &[u8]) -> io::Result<Vec<u8>> {
        Err(super::Fail::NeedMaster.io())
    }

    pub fn unprotect(_: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "SCVAULT 1 master1022bb0576e2da6c2b5853b875dfcfd0\n93f5bf80a7e3d020438f0f33f30cc36b0b237dac958d61e81813f6878a7b69972b4374e192d8\n";

    /// Written with the cipher crates of 0.95a.
    #[test]
    fn an_old_vault_opens() {
        let p = std::env::temp_dir().join(format!("sc-vault-old-{}.vault", std::process::id()));
        std::fs::write(&p, OLD).unwrap();
        let text = unlock(&p, "jelszó");
        let _ = std::fs::remove_file(&p);
        assert_eq!(text.unwrap(), "titok = 1\n");
    }

    #[test]
    fn master_and_dpapi_round_trip() {
        let dir = std::env::temp_dir().join(format!("sc-vault-test-{}", std::process::id()));
        let p = dir.join("v.vault");
        write(&p, "secret text", Some("pw")).unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(!raw.contains("secret"));
        assert!(matches!(read(&p).unwrap(), Opened::Locked));
        assert_eq!(unlock(&p, "pw").unwrap(), "secret text");
        let e = unlock(&p, "bad").unwrap_err();
        assert_eq!(fail_of(&e), Some(&Fail::WrongPassword));
        // A changed header fails authentication.
        std::fs::write(&p, raw.replacen("master", "master0", 1)).unwrap();
        assert!(unlock(&p, "pw").is_err());
        if DPAPI {
            write(&p, "dp", None).unwrap();
            assert!(matches!(read(&p).unwrap(), Opened::Plain(s) if s == "dp"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
