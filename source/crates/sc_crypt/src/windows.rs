//! CNG (bcrypt.dll).

use crate::Kind;
use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};

type Handle = *mut c_void;

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptCreateHash(algorithm: Handle, hash: *mut Handle, room: *mut u8, room_len: u32, key: *const u8, key_len: u32, flags: u32) -> i32;
    fn BCryptHashData(hash: Handle, b: *const u8, len: u32, flags: u32) -> i32;
    fn BCryptFinishHash(hash: Handle, out: *mut u8, len: u32, flags: u32) -> i32;
    fn BCryptDestroyHash(hash: Handle) -> i32;
    fn BCryptDeriveKeyPBKDF2(algorithm: Handle, password: *const u8, password_len: u32, salt: *const u8, salt_len: u32, rounds: u64, out: *mut u8, out_len: u32, flags: u32) -> i32;
    fn BCryptGenerateSymmetricKey(algorithm: Handle, key: *mut Handle, room: *mut u8, room_len: u32, secret: *const u8, secret_len: u32, flags: u32) -> i32;
    fn BCryptEncrypt(key: Handle, from: *const u8, len: u32, info: *const c_void, iv: *mut u8, iv_len: u32, to: *mut u8, room: u32, done: *mut u32, flags: u32) -> i32;
    fn BCryptDecrypt(key: Handle, from: *const u8, len: u32, info: *const c_void, iv: *mut u8, iv_len: u32, to: *mut u8, room: u32, done: *mut u32, flags: u32) -> i32;
    fn BCryptDestroyKey(key: Handle) -> i32;
    fn BCryptGenRandom(algorithm: Handle, to: *mut u8, len: u32, flags: u32) -> i32;
}

// The algorithms' constant handles (Windows 10).
const AES_CBC: usize = 0x1a1;
const AES_ECB: usize = 0x1b1;
const AES_GCM: usize = 0x1e1;

fn algorithm(kind: Kind, hmac: bool) -> Handle {
    let plain = match kind {
        Kind::Md5 => 0x21,
        Kind::Sha1 => 0x31,
        Kind::Sha256 => 0x41,
        Kind::Sha384 => 0x51,
        Kind::Sha512 => 0x61,
    };
    (if hmac { plain + 0x70 } else { plain }) as usize as Handle
}

fn check(status: i32) -> io::Result<()> {
    if status >= 0 { Ok(()) } else { Err(io::Error::other(format!("CNG {status:#010x}"))) }
}

pub struct Hash(Handle);

// SAFETY: a hash object is bound to no thread; it is used by one at a time.
unsafe impl Send for Hash {}

impl Hash {
    pub fn new(kind: Kind, key: Option<&[u8]>) -> io::Result<Hash> {
        let mut h = null_mut();
        // Without a key the pointer has to be null.
        let (at, len) = key.map_or((null(), 0), |k| (k.as_ptr(), k.len() as u32));
        // SAFETY: the length is the key's; the system finds room for the object itself.
        check(unsafe { BCryptCreateHash(algorithm(kind, key.is_some()), &mut h, null_mut(), 0, at, len, 0) })?;
        Ok(Hash(h))
    }

    pub fn update(&mut self, b: &[u8]) -> io::Result<()> {
        // SAFETY: the length is the slice's.
        check(unsafe { BCryptHashData(self.0, b.as_ptr(), b.len() as u32, 0) })
    }

    pub fn finish(&mut self, out: &mut [u8]) -> io::Result<()> {
        // SAFETY: the length is the slice's.
        check(unsafe { BCryptFinishHash(self.0, out.as_mut_ptr(), out.len() as u32, 0) })
    }
}

impl Drop for Hash {
    fn drop(&mut self) {
        // SAFETY: made in `new`, freed once.
        unsafe { BCryptDestroyHash(self.0) };
    }
}

pub fn pbkdf2(kind: Kind, password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) -> io::Result<()> {
    // SAFETY: every length is that of its slice.
    check(unsafe {
        BCryptDeriveKeyPBKDF2(algorithm(kind, true), password.as_ptr(), password.len() as u32, salt.as_ptr(), salt.len() as u32, rounds.into(), out.as_mut_ptr(), out.len() as u32, 0)
    })
}

pub fn random(b: &mut [u8]) -> io::Result<()> {
    const SYSTEM_PREFERRED: u32 = 2;
    // SAFETY: the length is the slice's; this flag goes with no algorithm.
    check(unsafe { BCryptGenRandom(null_mut(), b.as_mut_ptr(), b.len() as u32, SYSTEM_PREFERRED) })
}

struct Key(Handle);

// SAFETY: as for `Hash`.
unsafe impl Send for Key {}

impl Key {
    fn new(algorithm: usize, secret: &[u8]) -> io::Result<Key> {
        let mut k = null_mut();
        // SAFETY: the length is the secret's; the system finds room for the object itself.
        check(unsafe { BCryptGenerateSymmetricKey(algorithm as Handle, &mut k, null_mut(), 0, secret.as_ptr(), secret.len() as u32, 0) })?;
        Ok(Key(k))
    }

    fn run(&self, b: &mut [u8], info: *const c_void, iv: &mut [u8], encrypt: bool) -> io::Result<()> {
        let turn = if encrypt { BCryptEncrypt } else { BCryptDecrypt };
        let (at, len, mut done) = (b.as_mut_ptr(), b.len() as u32, 0);
        let iv_at = if iv.is_empty() { null_mut() } else { iv.as_mut_ptr() };
        // SAFETY: in place is allowed, the lengths are the slices', and `info` is null or lives in the caller.
        check(unsafe { turn(self.0, at, len, info, iv_at, iv.len() as u32, at, len, &mut done, 0) })
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: made in `new`, freed once.
        unsafe { BCryptDestroyKey(self.0) };
    }
}

pub struct Aes {
    key: Key,
    /// CBC: the last encrypted block, which the system keeps up to date.
    iv: Option<[u8; 16]>,
    encrypt: bool,
}

impl Aes {
    pub fn new(key: &[u8], iv: Option<&[u8; 16]>, encrypt: bool) -> io::Result<Aes> {
        Ok(Aes { key: Key::new(if iv.is_some() { AES_CBC } else { AES_ECB }, key)?, iv: iv.copied(), encrypt })
    }

    pub fn run(&mut self, b: &mut [u8]) -> io::Result<()> {
        self.key.run(b, null(), self.iv.as_mut().map_or(&mut [], |iv| iv), self.encrypt)
    }
}

/// BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO.
#[repr(C)]
struct ModeInfo {
    size: u32,
    version: u32,
    nonce: *const u8,
    nonce_len: u32,
    more: *const u8,
    more_len: u32,
    tag: *mut u8,
    tag_len: u32,
    mac: *mut u8,
    mac_len: u32,
    more_done: u32,
    data_done: u64,
    flags: u32,
}

pub fn gcm(key: &[u8], nonce: &[u8; 12], more: &[u8], b: &mut [u8], tag: &mut [u8; 16], encrypt: bool) -> io::Result<()> {
    let info = ModeInfo {
        size: size_of::<ModeInfo>() as u32,
        version: 1,
        nonce: nonce.as_ptr(),
        nonce_len: 12,
        more: more.as_ptr(),
        more_len: more.len() as u32,
        tag: tag.as_mut_ptr(),
        tag_len: 16,
        mac: null_mut(),
        mac_len: 0,
        more_done: 0,
        data_done: 0,
        flags: 0,
    };
    if b.len() > 1 << 30 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Key::new(AES_GCM, key)?.run(b, (&raw const info).cast(), &mut [], encrypt)
}
