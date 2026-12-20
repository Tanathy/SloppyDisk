//! TLS clients over rustls (ring). Verification by the system's verifier, or switched
//! off: a test bench must reach self-signed and expired servers too, so that is a
//! choice the user makes per request (and the UI warns about it).

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::io;
use std::sync::Arc;

/// ring, as for the rest of the project.
#[allow(deprecated)] // only post-quantum key exchange is missing from ring
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts any certificate (testing only): signatures of the handshake are still checked.
#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// A client config; `alpn` e.g. `[b"http/1.1"]`.
pub fn client_config(verify: bool, alpn: &[&[u8]]) -> io::Result<Arc<ClientConfig>> {
    let b = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().map_err(io::Error::other)?;
    let mut c = if verify {
        use rustls_platform_verifier::BuilderVerifierExt;
        b.with_platform_verifier().map_err(io::Error::other)?.with_no_client_auth()
    } else {
        b.dangerous().with_custom_certificate_verifier(Arc::new(NoVerify(provider()))).with_no_client_auth()
    };
    c.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
    Ok(Arc::new(c))
}

pub fn server_name(host: &str) -> io::Result<ServerName<'static>> {
    ServerName::try_from(host.trim_start_matches('[').trim_end_matches(']').to_string()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

/// "AB:CD:…" SHA-256 of a certificate.
pub fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// What was negotiated, for the log: version, cipher, ALPN, certificate chain.
pub fn describe(c: &ClientConnection) -> String {
    let mut s = format!(
        "{:?}, {:?}",
        c.protocol_version().map_or("?".into(), |v| format!("{v:?}")),
        c.negotiated_cipher_suite().map_or("?".into(), |s| format!("{:?}", s.suite()))
    );
    if let Some(a) = c.alpn_protocol() {
        s.push_str(&format!(", ALPN {}", String::from_utf8_lossy(a)));
    }
    if let Some(chain) = c.peer_certificates() {
        s.push_str(&format!(", {} cert(s), SHA-256 {}", chain.len(), chain.first().map_or(String::new(), |c| fingerprint(c))));
    }
    s.replace('"', "")
}
