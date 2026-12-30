//! SChannel over SSPI, the certificate's check by CryptoAPI.

use super::{Found, Host, Info, RECORD};
use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};
use std::sync::Arc;

/// CredHandle and CtxtHandle.
#[repr(C)]
#[derive(Clone, Copy)]
struct Handle([usize; 2]);

#[repr(C)]
struct SecBuffer {
    len: u32,
    kind: u32,
    at: *mut u8,
}

#[repr(C)]
struct SecBufferDesc {
    version: u32,
    count: u32,
    buffers: *mut SecBuffer,
}

#[repr(C)]
struct TlsParameters {
    alpn_ids: u32,
    alpn: *const c_void,
    disabled_protocols: u32,
    disabled_crypto: u32,
    crypto: *const c_void,
    flags: u32,
}

/// SCH_CREDENTIALS (Windows 10 1809).
#[repr(C)]
struct Credentials {
    version: u32,
    format: u32,
    certs: u32,
    cert: *const c_void,
    root_store: *const c_void,
    mappers: u32,
    mapper: *const c_void,
    lifespan: u32,
    flags: u32,
    parameters_count: u32,
    parameters: *const TlsParameters,
}

#[repr(C)]
#[derive(Default)]
struct StreamSizes {
    header: u32,
    trailer: u32,
    message: u32,
    buffers: u32,
    block: u32,
}

#[repr(C)]
struct CipherInfo {
    version: u32,
    protocol: u32,
    suite: u32,
    base_suite: u32,
    suite_name: [u16; 64],
    cipher: [u16; 64],
    cipher_len: u32,
    block_len: u32,
    hash: [u16; 64],
    hash_len: u32,
    exchange: [u16; 64],
    min_exchange: u32,
    max_exchange: u32,
    certificate: [u16; 64],
    key_type: u32,
}

#[repr(C)]
struct AppProtocol {
    status: u32,
    extension: u32,
    len: u8,
    id: [u8; 255],
}

#[repr(C)]
struct CertContext {
    encoding: u32,
    der: *const u8,
    len: u32,
    info: *const c_void,
    store: *mut c_void,
}

#[repr(C)]
struct Usages {
    count: u32,
    ids: *const *const u8,
}

#[repr(C)]
struct UsageMatch {
    kind: u32,
    usages: Usages,
}

#[repr(C)]
struct ChainPara {
    size: u32,
    usage: UsageMatch,
    issuance: UsageMatch,
    /// Milliseconds.
    url_timeout: u32,
    check_freshness: i32,
    freshness: u32,
    resync: *const c_void,
    strong: *const c_void,
    strong_flags: u32,
}

#[repr(C)]
struct SslPara {
    size: u32,
    auth_type: u32,
    checks: u32,
    name: *const u16,
}

#[repr(C)]
struct PolicyPara {
    size: u32,
    flags: u32,
    extra: *const SslPara,
}

#[repr(C)]
struct PolicyStatus {
    size: u32,
    error: i32,
    chain: i32,
    element: i32,
    extra: *const c_void,
}

#[link(name = "secur32")]
extern "system" {
    fn AcquireCredentialsHandleW(principal: *const u16, package: *const u16, usage: u32, logon: *const c_void, data: *const Credentials, key_fn: *const c_void, key_arg: *const c_void, cred: *mut Handle, expiry: *mut i64) -> i32;
    fn FreeCredentialsHandle(cred: *mut Handle) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn InitializeSecurityContextW(cred: *const Handle, ctx: *const Handle, target: *const u16, req: u32, zero: u32, rep: u32, input: *mut SecBufferDesc, zero2: u32, new: *mut Handle, output: *mut SecBufferDesc, attr: *mut u32, expiry: *mut i64) -> i32;
    fn DeleteSecurityContext(ctx: *mut Handle) -> i32;
    fn ApplyControlToken(ctx: *const Handle, input: *mut SecBufferDesc) -> i32;
    fn QueryContextAttributesW(ctx: *const Handle, attr: u32, out: *mut c_void) -> i32;
    fn EncryptMessage(ctx: *const Handle, qop: u32, m: *mut SecBufferDesc, seq: u32) -> i32;
    fn DecryptMessage(ctx: *const Handle, m: *mut SecBufferDesc, seq: u32, qop: *mut u32) -> i32;
    fn FreeContextBuffer(p: *mut c_void) -> i32;
}

#[link(name = "crypt32")]
extern "system" {
    fn CertFreeCertificateContext(cert: *const CertContext) -> i32;
    fn CertEnumCertificatesInStore(store: *mut c_void, prev: *const CertContext) -> *const CertContext;
    fn CertGetCertificateChain(engine: *mut c_void, cert: *const CertContext, time: *const c_void, more: *mut c_void, para: *const ChainPara, flags: u32, zero: *const c_void, chain: *mut *mut c_void) -> i32;
    fn CertFreeCertificateChain(chain: *mut c_void);
    fn CertVerifyCertificateChainPolicy(policy: usize, chain: *const c_void, para: *const PolicyPara, status: *mut PolicyStatus) -> i32;
}

const SECBUFFER_EMPTY: u32 = 0;
const SECBUFFER_DATA: u32 = 1;
const SECBUFFER_TOKEN: u32 = 2;
const SECBUFFER_EXTRA: u32 = 5;
const SECBUFFER_STREAM_TRAILER: u32 = 6;
const SECBUFFER_STREAM_HEADER: u32 = 7;
const SECBUFFER_ALERT: u32 = 17;
const SECBUFFER_APPLICATION_PROTOCOLS: u32 = 18;

const SEC_E_OK: i32 = 0;
const SEC_I_CONTINUE_NEEDED: i32 = 0x0009_0312;
const SEC_I_CONTEXT_EXPIRED: i32 = 0x0009_0317;
const SEC_I_RENEGOTIATE: i32 = 0x0009_0321;
const SEC_E_INCOMPLETE_MESSAGE: i32 = 0x8009_0318_u32 as i32;

const TLS1_2: u32 = 0x800;
const TLS1_3: u32 = 0x2000;

impl SecBuffer {
    fn new(kind: u32, b: &mut [u8]) -> SecBuffer {
        SecBuffer { len: b.len() as u32, kind, at: b.as_mut_ptr() }
    }

    fn empty(kind: u32) -> SecBuffer {
        SecBuffer { len: 0, kind, at: null_mut() }
    }
}

fn desc(b: &mut [SecBuffer]) -> SecBufferDesc {
    SecBufferDesc { version: 0, count: b.len() as u32, buffers: b.as_mut_ptr() }
}

/// The system has a text for every status of these libraries.
fn error(status: i32) -> io::Error {
    let text = io::Error::from_raw_os_error(status).to_string();
    let (text, _) = text.rsplit_once(" (os error").unwrap_or((&text, ""));
    io::Error::new(io::ErrorKind::InvalidData, format!("TLS: {text}"))
}

fn check(status: i32) -> io::Result<()> {
    if status == SEC_E_OK { Ok(()) } else { Err(error(status)) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub struct Config {
    cred: Handle,
    /// SEC_APPLICATION_PROTOCOLS, or nothing.
    alpn: Vec<u8>,
    /// Null: the system's default, with the system's roots.
    chains: *mut c_void,
}

// SAFETY: SSPI's credentials and CryptoAPI's chain engines may be used from every thread.
unsafe impl Send for Config {}
unsafe impl Sync for Config {}

impl Config {
    pub fn new(_verify: bool, alpn: &[&[u8]]) -> io::Result<Config> {
        const OUTBOUND: u32 = 2;
        const VERSION: u32 = 5;
        // The check is ours to ask for, no client certificate is picked, and weak ciphers are out.
        const MANUAL_VALIDATION: u32 = 8;
        const NO_DEFAULT_CREDS: u32 = 0x10;
        const STRONG_CRYPTO: u32 = 0x40_0000;
        let tls = TlsParameters { alpn_ids: 0, alpn: null(), disabled_protocols: !(TLS1_2 | TLS1_3), disabled_crypto: 0, crypto: null(), flags: 0 };
        let data = Credentials {
            version: VERSION,
            format: 0,
            certs: 0,
            cert: null(),
            root_store: null(),
            mappers: 0,
            mapper: null(),
            lifespan: 0,
            flags: MANUAL_VALIDATION | NO_DEFAULT_CREDS | STRONG_CRYPTO,
            parameters_count: 1,
            parameters: &tls,
        };
        let mut cred = Handle([0; 2]);
        // SAFETY: the structures are those of schannel.h, and live through the call.
        check(unsafe { AcquireCredentialsHandleW(null(), wide("Microsoft Unified Security Protocol Provider").as_ptr(), OUTBOUND, null(), &data, null(), null(), &mut cred, null_mut()) })?;
        Ok(Config { cred, alpn: protocols(alpn), chains: null_mut() })
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        // SAFETY: acquired in `new`; every engine holds the config, so no context is left.
        unsafe { FreeCredentialsHandle(&mut self.cred) };
        #[cfg(test)]
        tests::free(self.chains);
    }
}

pub struct Engine {
    cfg: Arc<super::Config>,
    ctx: Option<Handle>,
    host: Vec<u16>,
    sizes: StreamSizes,
    tls13: bool,
    /// A message of the handshake came after it, and is not worked off yet.
    shaking: bool,
}

// SAFETY: a context is bound to no thread; it is used by one at a time.
unsafe impl Send for Engine {}

impl Engine {
    pub fn new(cfg: Arc<super::Config>, host: Host) -> io::Result<Engine> {
        Ok(Engine { cfg, ctx: None, host: wide(&host.name), sizes: StreamSizes::default(), tls13: false, shaking: false })
    }

    fn call(&mut self, input: Option<&mut [SecBuffer]>, out: &mut Vec<u8>) -> i32 {
        // REPLAY_DETECT, SEQUENCE_DETECT, CONFIDENTIALITY, USE_SUPPLIED_CREDS, ALLOCATE_MEMORY,
        // EXTENDED_ERROR, STREAM, MANUAL_CRED_VALIDATION
        const REQ: u32 = 0x4 | 0x8 | 0x10 | 0x80 | 0x100 | 0x4000 | 0x8000 | 0x8_0000;
        const NATIVE: u32 = 0x10;
        let mut outs = [SecBuffer::empty(SECBUFFER_TOKEN), SecBuffer::empty(SECBUFFER_ALERT)];
        let mut out_desc = desc(&mut outs);
        let mut in_desc = input.map(desc);
        let (mut new, mut attr) = (self.ctx.unwrap_or(Handle([0; 2])), 0);
        // SAFETY: the buffers live through the call; what the system allocated is copied and freed.
        unsafe {
            let status = InitializeSecurityContextW(
                &self.cfg.sys.cred,
                self.ctx.as_ref().map_or(null(), |c| c),
                self.host.as_ptr(),
                REQ,
                0,
                NATIVE,
                in_desc.as_mut().map_or(null_mut(), |d| d),
                0,
                &mut new,
                &mut out_desc,
                &mut attr,
                null_mut(),
            );
            if self.ctx.is_none() && status >= 0 {
                self.ctx = Some(new);
            }
            for b in outs.iter().filter(|b| !b.at.is_null()) {
                out.extend_from_slice(std::slice::from_raw_parts(b.at, b.len as usize));
                FreeContextBuffer(b.at.cast());
            }
            status
        }
    }

    /// Goes on with the handshake while there is something to go on with; true when it is done.
    fn step(&mut self, input: &mut Vec<u8>, out: &mut Vec<u8>) -> io::Result<bool> {
        loop {
            let first = self.ctx.is_none();
            let mut alpn = if first { self.cfg.sys.alpn.clone() } else { Vec::new() };
            let status = if first && alpn.is_empty() {
                self.call(None, out)
            } else {
                let mut ins = [if first { SecBuffer::new(SECBUFFER_APPLICATION_PROTOCOLS, &mut alpn) } else { SecBuffer::new(SECBUFFER_TOKEN, input) }, SecBuffer::empty(SECBUFFER_EMPTY)];
                let status = self.call(Some(&mut ins), out);
                if !first && matches!(status, SEC_E_OK | SEC_I_CONTINUE_NEEDED) {
                    let extra = if ins[1].kind == SECBUFFER_EXTRA { ins[1].len as usize } else { 0 };
                    input.drain(..input.len().saturating_sub(extra));
                }
                status
            };
            match status {
                SEC_E_OK => return Ok(true),
                SEC_E_INCOMPLETE_MESSAGE => return Ok(false),
                SEC_I_CONTINUE_NEEDED if input.is_empty() => return Ok(false),
                SEC_I_CONTINUE_NEEDED => {}
                s => return Err(error(s)),
            }
        }
    }

    fn ctx(&self) -> io::Result<&Handle> {
        self.ctx.as_ref().ok_or_else(|| io::ErrorKind::NotConnected.into())
    }

    pub fn handshake(&mut self, input: &mut Vec<u8>, out: &mut Vec<u8>) -> io::Result<Option<Info>> {
        if self.step(input, out)? { self.negotiated().map(Some) } else { Ok(None) }
    }

    fn negotiated(&mut self) -> io::Result<Info> {
        const STREAM_SIZES: u32 = 4;
        const APPLICATION_PROTOCOL: u32 = 35;
        const REMOTE_CERT_CONTEXT: u32 = 0x53;
        const CIPHER_INFO: u32 = 0x64;
        const CIPHER_INFO_V1: u32 = 1;
        const TLS1_3_VERSION: u32 = 0x304;
        const NEGOTIATED: u32 = 1;
        let ctx = *self.ctx()?;
        // SAFETY: each attribute is asked for with its own structure, all of them plain numbers
        // and pointers; the certificate is freed by its guard.
        unsafe {
            check(QueryContextAttributesW(&ctx, STREAM_SIZES, (&raw mut self.sizes).cast()))?;
            let mut c: CipherInfo = std::mem::zeroed();
            c.version = CIPHER_INFO_V1;
            check(QueryContextAttributesW(&ctx, CIPHER_INFO, (&raw mut c).cast()))?;
            self.tls13 = c.protocol == TLS1_3_VERSION;
            let mut a: AppProtocol = std::mem::zeroed();
            let _ = QueryContextAttributesW(&ctx, APPLICATION_PROTOCOL, (&raw mut a).cast());
            let alpn = if a.status == NEGOTIATED { a.id[..a.len as usize].to_vec() } else { Vec::new() };
            let mut cert: *const CertContext = null();
            check(QueryContextAttributesW(&ctx, REMOTE_CERT_CONTEXT, (&raw mut cert).cast()))?;
            let cert = Cert(cert);
            if self.cfg.verify {
                cert.check(self.cfg.sys.chains, &self.host)?;
            }
            let version = if self.tls13 { "TLSv1.3" } else { "TLSv1.2" };
            let name = c.suite_name.split(|c| *c == 0).next().unwrap_or_default();
            let der = std::slice::from_raw_parts((*cert.0).der, (*cert.0).len as usize).to_vec();
            Ok(Info { version: version.into(), cipher: String::from_utf16_lossy(name), alpn, certs: cert.came(), cert: der })
        }
    }

    /// Decrypts the next record that has data.
    pub fn open(&mut self, input: &mut Vec<u8>, plain: &mut Vec<u8>, out: &mut Vec<u8>) -> io::Result<Found> {
        loop {
            if self.shaking {
                if !self.step(input, out)? {
                    return Ok(Found::Nothing);
                }
                self.shaking = false;
            }
            if input.is_empty() {
                return Ok(Found::Nothing);
            }
            let mut b = [SecBuffer::new(SECBUFFER_DATA, input), SecBuffer::empty(SECBUFFER_EMPTY), SecBuffer::empty(SECBUFFER_EMPTY), SecBuffer::empty(SECBUFFER_EMPTY)];
            // SAFETY: works in place, inside `input`; the parts it tells of lie there.
            let status = unsafe { DecryptMessage(self.ctx()?, &mut desc(&mut b), 0, null_mut()) };
            match status {
                SEC_E_INCOMPLETE_MESSAGE => return Ok(Found::Nothing),
                SEC_I_CONTEXT_EXPIRED => {
                    input.clear();
                    return Ok(Found::End);
                }
                SEC_E_OK | SEC_I_RENEGOTIATE => {}
                s => return Err(error(s)),
            }
            let mut extra = 0;
            for p in &b {
                match p.kind {
                    // Otherwise the buffer may still be the encrypted one. SAFETY: as above.
                    SECBUFFER_DATA if status == SEC_E_OK && p.len > 0 => plain.extend_from_slice(unsafe { std::slice::from_raw_parts(p.at, p.len as usize) }),
                    SECBUFFER_EXTRA => extra = p.len as usize,
                    _ => {}
                }
            }
            input.drain(..input.len().saturating_sub(extra));
            if status == SEC_I_RENEGOTIATE {
                // Session tickets and new keys in 1.3. In 1.2 a second handshake, maybe with another
                // certificate: refused.
                if !self.tls13 {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "the server asked for a TLS renegotiation"));
                }
                self.shaking = true;
            }
            if !plain.is_empty() {
                return Ok(Found::Data);
            }
        }
    }

    /// Encrypts at most `RECORD` bytes.
    pub fn seal(&mut self, b: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
        let (head, tail) = (self.sizes.header as usize, self.sizes.trailer as usize);
        for b in b.chunks((self.sizes.message as usize).clamp(1, RECORD)) {
            let from = out.len();
            out.resize(from + head, 0);
            out.extend_from_slice(b);
            out.resize(from + head + b.len() + tail, 0);
            let (h, rest) = out[from..].split_at_mut(head);
            let (d, t) = rest.split_at_mut(b.len());
            let mut parts = [SecBuffer::new(SECBUFFER_STREAM_HEADER, h), SecBuffer::new(SECBUFFER_DATA, d), SecBuffer::new(SECBUFFER_STREAM_TRAILER, t), SecBuffer::empty(SECBUFFER_EMPTY)];
            // SAFETY: the three parts have the sizes the system asked for.
            check(unsafe { EncryptMessage(self.ctx()?, 0, &mut desc(&mut parts), 0) })?;
            // The trailer may turn out shorter.
            let len = parts[..3].iter().map(|p| p.len as usize).sum::<usize>();
            out.truncate(from + len);
        }
        Ok(())
    }

    pub fn close(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
        const SHUTDOWN: u32 = 1;
        let mut token = SHUTDOWN.to_ne_bytes();
        let mut b = [SecBuffer::new(SECBUFFER_TOKEN, &mut token)];
        // SAFETY: the token lives through the call.
        check(unsafe { ApplyControlToken(self.ctx()?, &mut desc(&mut b)) })?;
        match self.call(None, out) {
            s if s < 0 => Err(error(s)),
            _ => Ok(()),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(c) = &mut self.ctx {
            // SAFETY: made by `call`, deleted once.
            unsafe { DeleteSecurityContext(c) };
        }
    }
}

/// SEC_APPLICATION_PROTOCOLS with one list, of ALPN names.
fn protocols(names: &[&[u8]]) -> Vec<u8> {
    const ALPN: u32 = 2;
    if names.is_empty() {
        return Vec::new();
    }
    let list: Vec<u8> = names.iter().flat_map(|n| [&[n.len() as u8], *n].concat()).collect();
    let mut b = (list.len() as u32 + 6).to_ne_bytes().to_vec();
    b.extend_from_slice(&ALPN.to_ne_bytes());
    b.extend_from_slice(&(list.len() as u16).to_ne_bytes());
    b.extend_from_slice(&list);
    b
}

/// The server's certificate; its store holds all that came with it.
struct Cert(*const CertContext);

impl Cert {
    fn came(&self) -> usize {
        let (mut n, mut at) = (0, null());
        // SAFETY: each call frees the certificate it is given; the last one returns null.
        unsafe {
            loop {
                at = CertEnumCertificatesInStore((*self.0).store, at);
                if at.is_null() {
                    return n;
                }
                n += 1;
            }
        }
    }

    /// Issued by a trusted authority to `host` as a server, and valid now.
    fn check(&self, chains: *mut c_void, host: &[u16]) -> io::Result<()> {
        const USAGE_OR: u32 = 1;
        const SERVER_AUTH: *const u8 = c"1.3.6.1.5.5.7.3.1".as_ptr().cast();
        // Whether the server's own certificate was revoked, asked with one time limit for all of it.
        const REVOCATION_END_CERT: u32 = 0x1000_0000;
        const ACCUMULATIVE_TIMEOUT: u32 = 0x0800_0000;
        const TIMEOUT_MS: u32 = 5000;
        const POLICY_SSL: usize = 4;
        // An answer that cannot be had is no refusal: many authorities no longer give one.
        const IGNORE_REVOCATION_UNKNOWN: u32 = 0xf00;
        const AUTHTYPE_SERVER: u32 = 2;
        let ids = [SERVER_AUTH];
        let any = UsageMatch { kind: 0, usages: Usages { count: 0, ids: null() } };
        let para = ChainPara {
            size: size_of::<ChainPara>() as u32,
            usage: UsageMatch { kind: USAGE_OR, usages: Usages { count: 1, ids: ids.as_ptr() } },
            issuance: any,
            url_timeout: TIMEOUT_MS,
            check_freshness: 0,
            freshness: 0,
            resync: null(),
            strong: null(),
            strong_flags: 0,
        };
        let ssl = SslPara { size: size_of::<SslPara>() as u32, auth_type: AUTHTYPE_SERVER, checks: 0, name: host.as_ptr() };
        let policy = PolicyPara { size: size_of::<PolicyPara>() as u32, flags: IGNORE_REVOCATION_UNKNOWN, extra: &ssl };
        let mut status = PolicyStatus { size: size_of::<PolicyStatus>() as u32, error: 0, chain: 0, element: 0, extra: null() };
        let mut chain = null_mut();
        // SAFETY: the structures are those of wincrypt.h and live through the calls; the name ends in 0.
        unsafe {
            if CertGetCertificateChain(chains, self.0, null(), (*self.0).store, &para, REVOCATION_END_CERT | ACCUMULATIVE_TIMEOUT, null(), &mut chain) == 0 {
                return Err(io::Error::last_os_error());
            }
            let asked = CertVerifyCertificateChainPolicy(POLICY_SSL, chain, &policy, &mut status);
            let e = io::Error::last_os_error();
            CertFreeCertificateChain(chain);
            if asked == 0 { Err(e) } else { check(status.error) }
        }
    }
}

impl Drop for Cert {
    fn drop(&mut self) {
        // SAFETY: given to us by the context, freed once.
        unsafe { CertFreeCertificateContext(self.0) };
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[repr(C)]
    struct EngineConfig {
        size: u32,
        restricted: [*mut c_void; 3],
        more: u32,
        stores: *const c_void,
        flags: u32,
        timeout: u32,
        cached: u32,
        cycles: u32,
        only_root: *mut c_void,
        only_people: *mut c_void,
        only_flags: u32,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CertOpenStore(provider: usize, encoding: u32, zero: usize, flags: u32, para: *const c_void) -> *mut c_void;
        fn CertAddEncodedCertificateToStore(store: *mut c_void, encoding: u32, der: *const u8, len: u32, how: u32, out: *mut *const CertContext) -> i32;
        fn CertCloseStore(store: *mut c_void, flags: u32) -> i32;
        fn CertCreateCertificateChainEngine(cfg: *const EngineConfig, engine: *mut *mut c_void) -> i32;
        fn CertFreeCertificateChainEngine(engine: *mut c_void);
    }

    pub fn free(chains: *mut c_void) {
        if !chains.is_null() {
            // SAFETY: made in `trust`.
            unsafe { CertFreeCertificateChainEngine(chains) };
        }
    }

    /// Only this authority is trusted.
    pub fn trust(cfg: &mut super::super::Config, der: &[u8], _pem: &std::path::Path) {
        // SAFETY: the engine keeps its own reference to the store.
        unsafe {
            let store = CertOpenStore(2, 0, 0, 0, null());
            assert_ne!(CertAddEncodedCertificateToStore(store, 1, der.as_ptr(), der.len() as u32, 4, null_mut()), 0);
            let mut e: EngineConfig = std::mem::zeroed();
            (e.size, e.only_root) = (size_of::<EngineConfig>() as u32, store);
            assert_ne!(CertCreateCertificateChainEngine(&e, &mut cfg.sys.chains), 0, "{}", io::Error::last_os_error());
            CertCloseStore(store, 0);
        }
    }
}
