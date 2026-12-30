//! The system's libcrypto, loaded at the first call.

use crate::Kind;
use std::ffi::{c_int, c_uint, c_void};
use std::io;
use std::ptr::{null, null_mut};

type Any = *mut c_void;

/// The functions of a library of OpenSSL, under the first of its file names that the system has,
/// and `api()`, which loads it once.
macro_rules! library {
    ([$($file:literal),*]; $($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            _lib: sc_base::dylib::Library,
        }

        impl Api {
            fn load() -> Result<Api, String> {
                // SAFETY: the types are those of OpenSSL's headers, the same in 1.1.1 and
                // 3, and the library stays loaded with them.
                unsafe {
                    let mut lib = Err(String::new());
                    $(lib = lib.or_else(|_| sc_base::dylib::Library::open($file));)*
                    let lib = lib?;
                    Ok(Api { $($name: lib.get(stringify!($name))?,)* _lib: lib })
                }
            }
        }

        fn api() -> std::io::Result<&'static Api> {
            static API: std::sync::OnceLock<Result<Api, String>> = std::sync::OnceLock::new();
            API.get_or_init(Api::load).as_ref().map_err(|e| std::io::Error::new(std::io::ErrorKind::Unsupported, e.clone()))
        }
    };
}
pub(crate) use library;

library! { ["libcrypto.so.3", "libcrypto.so.1.1"];
    EVP_md5: fn() -> *const c_void;
    EVP_sha1: fn() -> *const c_void;
    EVP_sha256: fn() -> *const c_void;
    EVP_sha384: fn() -> *const c_void;
    EVP_sha512: fn() -> *const c_void;
    EVP_MD_CTX_new: fn() -> Any;
    EVP_MD_CTX_free: fn(Any);
    EVP_DigestInit_ex: fn(Any, *const c_void, Any) -> c_int;
    EVP_DigestUpdate: fn(Any, *const u8, usize) -> c_int;
    EVP_DigestFinal_ex: fn(Any, *mut u8, *mut c_uint) -> c_int;
    HMAC_CTX_new: fn() -> Any;
    HMAC_CTX_free: fn(Any);
    HMAC_Init_ex: fn(Any, *const u8, c_int, *const c_void, Any) -> c_int;
    HMAC_Update: fn(Any, *const u8, usize) -> c_int;
    HMAC_Final: fn(Any, *mut u8, *mut c_uint) -> c_int;
    PKCS5_PBKDF2_HMAC: fn(*const u8, c_int, *const u8, c_int, c_int, *const c_void, c_int, *mut u8) -> c_int;
    RAND_bytes: fn(*mut u8, c_int) -> c_int;
    EVP_aes_128_ecb: fn() -> *const c_void;
    EVP_aes_192_ecb: fn() -> *const c_void;
    EVP_aes_256_ecb: fn() -> *const c_void;
    EVP_aes_128_cbc: fn() -> *const c_void;
    EVP_aes_192_cbc: fn() -> *const c_void;
    EVP_aes_256_cbc: fn() -> *const c_void;
    EVP_aes_128_gcm: fn() -> *const c_void;
    EVP_aes_192_gcm: fn() -> *const c_void;
    EVP_aes_256_gcm: fn() -> *const c_void;
    EVP_CIPHER_CTX_new: fn() -> Any;
    EVP_CIPHER_CTX_free: fn(Any);
    EVP_CIPHER_CTX_ctrl: fn(Any, c_int, c_int, *mut u8) -> c_int;
    EVP_CIPHER_CTX_set_padding: fn(Any, c_int) -> c_int;
    EVP_CipherInit_ex: fn(Any, *const c_void, Any, *const u8, *const u8, c_int) -> c_int;
    EVP_CipherUpdate: fn(Any, *mut u8, *mut c_int, *const u8, c_int) -> c_int;
    EVP_CipherFinal_ex: fn(Any, *mut u8, *mut c_int) -> c_int;
}

/// OpenSSL's functions return 1 when they are done.
fn check(done: c_int) -> io::Result<()> {
    if done == 1 { Ok(()) } else { Err(io::Error::other("OpenSSL refused the call")) }
}

fn made(p: Any) -> io::Result<Any> {
    if p.is_null() { Err(io::ErrorKind::OutOfMemory.into()) } else { Ok(p) }
}

fn algorithm(a: &Api, kind: Kind) -> *const c_void {
    let get = match kind {
        Kind::Md5 => a.EVP_md5,
        Kind::Sha1 => a.EVP_sha1,
        Kind::Sha256 => a.EVP_sha256,
        Kind::Sha384 => a.EVP_sha384,
        Kind::Sha512 => a.EVP_sha512,
    };
    // SAFETY: takes nothing, returns a constant.
    unsafe { get() }
}

pub struct Hash {
    state: Any,
    hmac: bool,
    api: &'static Api,
}

// SAFETY: a context is bound to no thread; it is used by one at a time.
unsafe impl Send for Hash {}

impl Hash {
    pub fn new(kind: Kind, key: Option<&[u8]>) -> io::Result<Hash> {
        let a = api()?;
        let md = algorithm(a, kind);
        // SAFETY: the context is a new one, and the length is the key's.
        unsafe {
            let h = Hash { state: made(if key.is_some() { (a.HMAC_CTX_new)() } else { (a.EVP_MD_CTX_new)() })?, hmac: key.is_some(), api: a };
            check(match key {
                Some(k) => (a.HMAC_Init_ex)(h.state, k.as_ptr(), k.len() as c_int, md, null_mut()),
                None => (a.EVP_DigestInit_ex)(h.state, md, null_mut()),
            })?;
            Ok(h)
        }
    }

    pub fn update(&mut self, b: &[u8]) -> io::Result<()> {
        let f = if self.hmac { self.api.HMAC_Update } else { self.api.EVP_DigestUpdate };
        // SAFETY: the length is the slice's.
        check(unsafe { f(self.state, b.as_ptr(), b.len()) })
    }

    pub fn finish(&mut self, out: &mut [u8]) -> io::Result<()> {
        let f = if self.hmac { self.api.HMAC_Final } else { self.api.EVP_DigestFinal_ex };
        // SAFETY: `out` has the size of the kind.
        check(unsafe { f(self.state, out.as_mut_ptr(), null_mut()) })
    }
}

impl Drop for Hash {
    fn drop(&mut self) {
        let f = if self.hmac { self.api.HMAC_CTX_free } else { self.api.EVP_MD_CTX_free };
        // SAFETY: made in `new`, freed once.
        unsafe { f(self.state) }
    }
}

pub fn pbkdf2(kind: Kind, password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) -> io::Result<()> {
    let a = api()?;
    // SAFETY: every length is that of its slice.
    check(unsafe {
        (a.PKCS5_PBKDF2_HMAC)(password.as_ptr(), password.len() as c_int, salt.as_ptr(), salt.len() as c_int, rounds as c_int, algorithm(a, kind), out.len() as c_int, out.as_mut_ptr())
    })
}

pub fn random(b: &mut [u8]) -> io::Result<()> {
    // SAFETY: the length is the slice's.
    check(unsafe { (api()?.RAND_bytes)(b.as_mut_ptr(), b.len() as c_int) })
}

struct Cipher {
    state: Any,
    api: &'static Api,
}

// SAFETY: as for `Hash`.
unsafe impl Send for Cipher {}

impl Cipher {
    /// `of`: the algorithm with a key of 16, 24 and 32 bytes.
    fn new(of: impl Fn(&Api) -> [unsafe extern "C" fn() -> *const c_void; 3], key: &[u8], iv: Option<&[u8]>, encrypt: bool) -> io::Result<Cipher> {
        let a = api()?;
        // SAFETY: the context is a new one; the key has the length of its algorithm, and the IV too.
        unsafe {
            let c = Cipher { state: made((a.EVP_CIPHER_CTX_new)())?, api: a };
            check((a.EVP_CipherInit_ex)(c.state, of(a)[key.len() / 8 - 2](), null_mut(), key.as_ptr(), iv.map_or(null(), |v| v.as_ptr()), encrypt.into()))?;
            check((a.EVP_CIPHER_CTX_set_padding)(c.state, 0))?;
            Ok(c)
        }
    }

    fn run(&self, b: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        // SAFETY: in place is allowed; without padding as much comes out as goes in.
        check(unsafe { (self.api.EVP_CipherUpdate)(self.state, b.as_mut_ptr(), &mut done, b.as_ptr(), b.len() as c_int) })
    }
}

impl Drop for Cipher {
    fn drop(&mut self) {
        // SAFETY: made in `new`, freed once.
        unsafe { (self.api.EVP_CIPHER_CTX_free)(self.state) }
    }
}

pub struct Aes(Cipher);

impl Aes {
    pub fn new(key: &[u8], iv: Option<&[u8; 16]>, encrypt: bool) -> io::Result<Aes> {
        let of = |a: &Api| if iv.is_some() { [a.EVP_aes_128_cbc, a.EVP_aes_192_cbc, a.EVP_aes_256_cbc] } else { [a.EVP_aes_128_ecb, a.EVP_aes_192_ecb, a.EVP_aes_256_ecb] };
        Cipher::new(of, key, iv.map(|v| &v[..]), encrypt).map(Aes)
    }

    pub fn run(&mut self, b: &mut [u8]) -> io::Result<()> {
        self.0.run(b)
    }
}

pub fn gcm(key: &[u8], nonce: &[u8; 12], more: &[u8], b: &mut [u8], tag: &mut [u8; 16], encrypt: bool) -> io::Result<()> {
    const GET_TAG: c_int = 0x10;
    const SET_TAG: c_int = 0x11;
    if b.len() > 1 << 30 || more.len() > 1 << 30 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // 12 bytes is the length of the nonce unless told otherwise.
    let c = Cipher::new(|a| [a.EVP_aes_128_gcm, a.EVP_aes_192_gcm, a.EVP_aes_256_gcm], key, Some(nonce), encrypt)?;
    let (a, mut done) = (c.api, 0);
    // SAFETY: without an output the bytes are only authenticated; the tag has 16 bytes, and the
    // final call writes nothing in this mode.
    unsafe {
        check((a.EVP_CipherUpdate)(c.state, null_mut(), &mut done, more.as_ptr(), more.len() as c_int))?;
        c.run(b)?;
        if !encrypt {
            check((a.EVP_CIPHER_CTX_ctrl)(c.state, SET_TAG, 16, tag.as_mut_ptr()))?;
        }
        check((a.EVP_CipherFinal_ex)(c.state, [0; 16].as_mut_ptr(), &mut done))?;
        if encrypt {
            check((a.EVP_CIPHER_CTX_ctrl)(c.state, GET_TAG, 16, tag.as_mut_ptr()))?;
        }
    }
    Ok(())
}
