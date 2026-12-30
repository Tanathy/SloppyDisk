//! The system's libssl, loaded at the first connection.

use super::{Found, Host, Info, RECORD};
use crate::sys::library;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_long, c_uint, c_void, CStr, CString};
use std::io;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};

type Any = *mut c_void;

// Those of libcrypto are found through libssl, which needs it.
library! { ["libssl.so.3", "libssl.so.1.1"];
    TLS_client_method: fn() -> *const c_void;
    SSL_CTX_new: fn(*const c_void) -> Any;
    SSL_CTX_free: fn(Any);
    SSL_CTX_ctrl: fn(Any, c_int, c_long, Any) -> c_long;
    SSL_CTX_set_options: fn(Any, u64) -> u64;
    SSL_CTX_set_verify: fn(Any, c_int, *const c_void);
    SSL_CTX_set_default_verify_paths: fn(Any) -> c_int;
    SSL_CTX_set_alpn_protos: fn(Any, *const u8, c_uint) -> c_int;
    SSL_new: fn(Any) -> Any;
    SSL_free: fn(Any);
    SSL_ctrl: fn(Any, c_int, c_long, *const c_char) -> c_long;
    SSL_set_hostflags: fn(Any, c_uint);
    SSL_set1_host: fn(Any, *const c_char) -> c_int;
    SSL_get0_param: fn(Any) -> Any;
    X509_VERIFY_PARAM_set1_ip_asc: fn(Any, *const c_char) -> c_int;
    SSL_set_bio: fn(Any, Any, Any);
    SSL_set_connect_state: fn(Any);
    SSL_do_handshake: fn(Any) -> c_int;
    SSL_read: fn(Any, *mut u8, c_int) -> c_int;
    SSL_write: fn(Any, *const u8, c_int) -> c_int;
    SSL_shutdown: fn(Any) -> c_int;
    SSL_set_shutdown: fn(Any, c_int);
    SSL_get_error: fn(Any, c_int) -> c_int;
    SSL_get_verify_result: fn(Any) -> c_long;
    SSL_get_version: fn(Any) -> *const c_char;
    SSL_get_current_cipher: fn(Any) -> *const c_void;
    SSL_CIPHER_standard_name: fn(*const c_void) -> *const c_char;
    SSL_get0_alpn_selected: fn(Any, *mut *const u8, *mut c_uint);
    SSL_get_peer_cert_chain: fn(Any) -> *const c_void;
    SSL_get_session: fn(Any) -> Any;
    SSL_get1_session: fn(Any) -> Any;
    SSL_set_session: fn(Any, Any) -> c_int;
    SSL_SESSION_is_resumable: fn(Any) -> c_int;
    SSL_SESSION_free: fn(Any);
    OPENSSL_sk_num: fn(*const c_void) -> c_int;
    OPENSSL_sk_value: fn(*const c_void, c_int) -> Any;
    i2d_X509: fn(Any, *mut *mut u8) -> c_int;
    X509_verify_cert_error_string: fn(c_long) -> *const c_char;
    BIO_s_mem: fn() -> *const c_void;
    BIO_new: fn(*const c_void) -> Any;
    BIO_free: fn(Any) -> c_int;
    BIO_write: fn(Any, *const u8, c_int) -> c_int;
    BIO_read: fn(Any, *mut u8, c_int) -> c_int;
    BIO_ctrl_pending: fn(Any) -> usize;
    ERR_clear_error: fn();
    ERR_get_error: fn() -> u64;
    ERR_error_string_n: fn(u64, *mut c_char, usize);
}

/// The last session of each server, to be resumed.
#[derive(Default)]
struct Sessions(HashMap<String, Any>);

impl Sessions {
    const MOST: usize = 64;

    fn put(&mut self, api: &Api, host: &str, s: Any) {
        if self.0.len() >= Self::MOST && !self.0.contains_key(host) {
            self.clear(api);
        }
        if let Some(old) = self.0.insert(host.into(), s) {
            // SAFETY: the map owned a reference.
            unsafe { (api.SSL_SESSION_free)(old) };
        }
    }

    fn clear(&mut self, api: &Api) {
        for (_, s) in self.0.drain() {
            // SAFETY: as above.
            unsafe { (api.SSL_SESSION_free)(s) };
        }
    }
}

pub struct Config {
    ctx: Any,
    sessions: Mutex<Sessions>,
    api: &'static Api,
}

// SAFETY: a context that is no longer changed may be used from every thread, and sessions are
// counted atomically.
unsafe impl Send for Config {}
unsafe impl Sync for Config {}

impl Config {
    pub fn new(verify: bool, alpn: &[&[u8]]) -> io::Result<Config> {
        const SET_MIN_PROTO_VERSION: c_int = 123;
        const TLS1_2: c_long = 0x303;
        const NO_RENEGOTIATION: u64 = 1 << 30;
        const VERIFY_PEER: c_int = 1;
        let api = api()?;
        // SAFETY: the context is a new one; the names' length is that of their list.
        unsafe {
            (api.ERR_clear_error)();
            let ctx = (api.SSL_CTX_new)((api.TLS_client_method)());
            if ctx.is_null() {
                return Err(error(api));
            }
            let c = Config { ctx, sessions: Mutex::default(), api };
            (api.SSL_CTX_set_options)(ctx, NO_RENEGOTIATION);
            if (api.SSL_CTX_ctrl)(ctx, SET_MIN_PROTO_VERSION, TLS1_2, null_mut()) != 1 {
                return Err(error(api));
            }
            if verify {
                (api.SSL_CTX_set_verify)(ctx, VERIFY_PEER, null());
                if (api.SSL_CTX_set_default_verify_paths)(ctx) != 1 {
                    return Err(error(api));
                }
            }
            let list: Vec<u8> = alpn.iter().flat_map(|n| [&[n.len() as u8], *n].concat()).collect();
            // This one returns 0 when it is done.
            if !list.is_empty() && (api.SSL_CTX_set_alpn_protos)(ctx, list.as_ptr(), list.len() as c_uint) != 0 {
                return Err(error(api));
            }
            Ok(c)
        }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        self.sessions().clear(self.api);
        // SAFETY: made in `new`, freed once.
        unsafe { (self.api.SSL_CTX_free)(self.ctx) };
    }
}

/// The oldest error of this thread's queue.
fn error(api: &Api) -> io::Error {
    let mut b = [0; 256];
    // SAFETY: the text ends in 0 within the length given.
    let text = unsafe {
        let code = (api.ERR_get_error)();
        if code == 0 {
            return io::Error::other("OpenSSL refused the call");
        }
        (api.ERR_error_string_n)(code, b.as_mut_ptr(), b.len());
        CStr::from_ptr(b.as_ptr()).to_string_lossy().into_owned()
    };
    // "error:code:library:function:reason"
    io::Error::new(io::ErrorKind::InvalidData, format!("TLS: {}", text.rsplit(':').next().unwrap_or(&text)))
}

pub struct Engine {
    ssl: Any,
    /// To and from OpenSSL; the connection owns them.
    from_server: Any,
    to_server: Any,
    host: String,
    /// The session that was kept last.
    kept: Any,
    cfg: Arc<super::Config>,
    api: &'static Api,
}

// SAFETY: a connection is bound to no thread; it is used by one at a time.
unsafe impl Send for Engine {}

impl Engine {
    pub fn new(cfg: Arc<super::Config>, host: Host) -> io::Result<Engine> {
        const SET_TLSEXT_HOSTNAME: c_int = 55;
        // The name has to be among the certificate's names, and a wildcard is a whole label.
        const NEVER_CHECK_SUBJECT: c_uint = 0x20;
        const NO_PARTIAL_WILDCARDS: c_uint = 4;
        let api = cfg.sys.api;
        let name = CString::new(host.name.as_str())?;
        // SAFETY: the connection takes over both BIOs; the name lives through the calls, which copy it.
        unsafe {
            (api.ERR_clear_error)();
            let ssl = (api.SSL_new)(cfg.sys.ctx);
            if ssl.is_null() {
                return Err(error(api));
            }
            let mut e = Engine { ssl, from_server: null_mut(), to_server: null_mut(), host: host.name, kept: null_mut(), cfg, api };
            let (r, w) = ((api.BIO_new)((api.BIO_s_mem)()), (api.BIO_new)((api.BIO_s_mem)()));
            if r.is_null() || w.is_null() {
                (api.BIO_free)(r);
                (api.BIO_free)(w);
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            (api.SSL_set_bio)(ssl, r, w);
            (e.from_server, e.to_server) = (r, w);
            let named = if host.ip {
                (api.X509_VERIFY_PARAM_set1_ip_asc)((api.SSL_get0_param)(ssl), name.as_ptr()) == 1
            } else {
                (api.SSL_set_hostflags)(ssl, NEVER_CHECK_SUBJECT | NO_PARTIAL_WILDCARDS);
                (api.SSL_ctrl)(ssl, SET_TLSEXT_HOSTNAME, 0, name.as_ptr()) == 1 && (api.SSL_set1_host)(ssl, name.as_ptr()) == 1
            };
            if !named {
                return Err(error(api));
            }
            let sessions = e.cfg.sys.sessions();
            if let Some(s) = sessions.0.get(&e.host).filter(|s| (api.SSL_SESSION_is_resumable)(**s) == 1) {
                (api.SSL_set_session)(ssl, *s);
            }
            drop(sessions);
            (api.SSL_set_connect_state)(ssl);
            Ok(e)
        }
    }

    fn feed(&mut self, input: &mut Vec<u8>) -> io::Result<()> {
        // SAFETY: the length is the slice's; a memory BIO takes all of it.
        if !input.is_empty() && unsafe { (self.api.BIO_write)(self.from_server, input.as_ptr(), input.len() as c_int) } != input.len() as c_int {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        input.clear();
        Ok(())
    }

    fn take(&mut self, out: &mut Vec<u8>) {
        // SAFETY: there is room for all that waits.
        unsafe {
            let (had, n) = (out.len(), (self.api.BIO_ctrl_pending)(self.to_server));
            if n > 0 {
                out.resize(had + n, 0);
                let got = (self.api.BIO_read)(self.to_server, out[had..].as_mut_ptr(), n as c_int);
                out.truncate(had + got.max(0) as usize);
            }
        }
    }

    /// Runs one of OpenSSL's calls: its positive result, or what stopped it.
    fn run(&mut self, out: &mut Vec<u8>, f: impl FnOnce(&Api, Any) -> c_int) -> io::Result<Result<usize, Found>> {
        const WANT_READ: c_int = 2;
        const ZERO_RETURN: c_int = 6;
        // SAFETY: the connection is alive; the error belongs to the call before it.
        let (r, why) = unsafe {
            (self.api.ERR_clear_error)();
            let r = f(self.api, self.ssl);
            (r, if r > 0 { 0 } else { (self.api.SSL_get_error)(self.ssl, r) })
        };
        self.take(out);
        match why {
            0 => Ok(Ok(r as usize)),
            WANT_READ => Ok(Err(Found::Nothing)),
            ZERO_RETURN => Ok(Err(Found::End)),
            _ => Err(error(self.api)),
        }
    }

    pub fn handshake(&mut self, input: &mut Vec<u8>, out: &mut Vec<u8>) -> io::Result<Option<Info>> {
        self.feed(input)?;
        // SAFETY: the connection is alive.
        match self.run(out, |a, ssl| unsafe { (a.SSL_do_handshake)(ssl) }) {
            Ok(Ok(_)) => {
                self.keep();
                Ok(Some(self.negotiated()))
            }
            Ok(Err(Found::End)) => Err(io::ErrorKind::ConnectionAborted.into()),
            Ok(Err(_)) => Ok(None),
            Err(e) => {
                // SAFETY: the text is a constant of the library.
                let (code, why) = unsafe {
                    let code = (self.api.SSL_get_verify_result)(self.ssl);
                    (code, CStr::from_ptr((self.api.X509_verify_cert_error_string)(code)).to_string_lossy())
                };
                Err(if self.cfg.verify && code != 0 { io::Error::new(io::ErrorKind::InvalidData, format!("certificate: {why}")) } else { e })
            }
        }
    }

    fn negotiated(&self) -> Info {
        let a = self.api;
        // SAFETY: all of it belongs to the connection, and is copied here.
        unsafe {
            let text = |p: *const c_char| if p.is_null() { "?".into() } else { CStr::from_ptr(p).to_string_lossy().into_owned() };
            let (mut at, mut len) = (null(), 0);
            (a.SSL_get0_alpn_selected)(self.ssl, &mut at, &mut len);
            let alpn = if at.is_null() { Vec::new() } else { std::slice::from_raw_parts(at, len as usize).to_vec() };
            let chain = (a.SSL_get_peer_cert_chain)(self.ssl);
            let certs = if chain.is_null() { 0 } else { (a.OPENSSL_sk_num)(chain).max(0) as usize };
            let mut cert = Vec::new();
            if certs > 0 {
                let x = (a.OPENSSL_sk_value)(chain, 0);
                cert = vec![0; (a.i2d_X509)(x, null_mut()).max(0) as usize];
                let mut p = cert.as_mut_ptr();
                (a.i2d_X509)(x, &mut p);
            }
            Info { version: text((a.SSL_get_version)(self.ssl)), cipher: text((a.SSL_CIPHER_standard_name)((a.SSL_get_current_cipher)(self.ssl))), alpn, certs, cert }
        }
    }

    /// Keeps a new session for the next connection; in TLS 1.3 they come after the handshake.
    fn keep(&mut self) {
        let a = self.api;
        // SAFETY: the pointer is only compared; the one that is kept has its own reference.
        unsafe {
            let s = (a.SSL_get_session)(self.ssl);
            if s != self.kept && !s.is_null() && (a.SSL_SESSION_is_resumable)(s) == 1 {
                self.kept = s;
                self.cfg.sys.sessions().put(a, &self.host, (a.SSL_get1_session)(self.ssl));
            }
        }
    }

    pub fn open(&mut self, input: &mut Vec<u8>, plain: &mut Vec<u8>, out: &mut Vec<u8>) -> io::Result<Found> {
        self.feed(input)?;
        plain.resize(RECORD, 0);
        let b = plain.as_mut_ptr();
        // SAFETY: `plain` has this much room.
        let r = self.run(out, |a, ssl| unsafe { (a.SSL_read)(ssl, b, RECORD as c_int) });
        plain.truncate(if let Ok(Ok(n)) = r { n } else { 0 });
        self.keep();
        Ok(match r? {
            Ok(_) => Found::Data,
            Err(f) => f,
        })
    }

    /// Encrypts at most `RECORD` bytes.
    pub fn seal(&mut self, b: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
        // SAFETY: the length is the slice's.
        match self.run(out, |a, ssl| unsafe { (a.SSL_write)(ssl, b.as_ptr(), b.len() as c_int) })? {
            Ok(n) if n == b.len() => Ok(()),
            _ => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    pub fn close(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
        // SAFETY: the connection is alive. 0 only says that the server's goodbye has not come yet.
        unsafe { (self.api.SSL_shutdown)(self.ssl) };
        self.take(out);
        Ok(())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        const SENT_AND_RECEIVED: c_int = 3;
        // SAFETY: made in `new`, freed once. Without both goodbyes the session could not be resumed.
        unsafe {
            (self.api.SSL_set_shutdown)(self.ssl, SENT_AND_RECEIVED);
            (self.api.SSL_free)(self.ssl);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    /// Only this authority is trusted.
    pub fn trust(cfg: &mut super::super::Config, _der: &[u8], pem: &std::path::Path) {
        type Load = unsafe extern "C" fn(Any, *const c_char, *const c_char) -> c_int;
        let c = CString::new(pem.as_os_str().as_bytes()).unwrap();
        // SAFETY: the function's own type.
        unsafe {
            let load: Load = cfg.sys.api._lib.get("SSL_CTX_load_verify_locations").unwrap();
            assert_eq!(load(cfg.sys.ctx, c.as_ptr(), null()), 1);
        }
    }
}
