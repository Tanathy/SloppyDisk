//! Encodings and hashes used by the request builder and the auth schemes.

use hmac::{Hmac, Mac};

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64(b: &[u8]) -> String {
    let mut o = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                o.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                o.push('=');
            }
        }
    }
    o
}

/// URL-safe, no padding (JWT).
pub fn b64url(b: &[u8]) -> String {
    b64(b).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

/// RFC 3986: everything but unreserved characters is escaped (OAuth 1.0, SigV4).
pub fn pct(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Query/form value: like `pct`, but keeps characters that are safe in a query and
/// leaves an existing %XX alone, so a pasted encoded value is not encoded twice.
pub fn pct_query(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let escaped = c == b'%' && b.get(i + 1).is_some_and(u8::is_ascii_hexdigit) && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
        if c.is_ascii_alphanumeric() || b"-._~!$'()*,;:@/?".contains(&c) || escaped {
            o.push(c as char);
        } else {
            o.push_str(&format!("%{c:02X}"));
        }
        i += 1;
    }
    o
}

pub fn unpct(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let digit = |j: usize| b.get(j).and_then(|c| (*c as char).to_digit(16));
        if b[i] == b'%' {
            if let (Some(h), Some(l)) = (digit(i + 1), digit(i + 2)) {
                o.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        o.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}

/// application/x-www-form-urlencoded.
pub fn form(pairs: &[(String, String)]) -> String {
    let enc = |s: &str| pct(s).replace("%20", "+");
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

pub fn hex(b: &[u8]) -> String {
    sc_vault::hex(b)
}

pub fn sha256(b: &[u8]) -> Vec<u8> {
    use sha2::Digest;
    sha2::Sha256::digest(b).to_vec()
}

pub fn md5(b: &[u8]) -> Vec<u8> {
    use md5::Digest;
    md5::Md5::digest(b).to_vec()
}

pub fn hmac_sha1(k: &[u8], d: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(k).expect("HMAC takes any key length");
    m.update(d);
    m.finalize().into_bytes().to_vec()
}

pub fn hmac_sha256(k: &[u8], d: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<sha2::Sha256> as Mac>::new_from_slice(k).expect("HMAC takes any key length");
    m.update(d);
    m.finalize().into_bytes().to_vec()
}

pub fn hmac_sha384(k: &[u8], d: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<sha2::Sha384> as Mac>::new_from_slice(k).expect("HMAC takes any key length");
    m.update(d);
    m.finalize().into_bytes().to_vec()
}

pub fn hmac_sha512(k: &[u8], d: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<sha2::Sha512> as Mac>::new_from_slice(k).expect("HMAC takes any key length");
    m.update(d);
    m.finalize().into_bytes().to_vec()
}

/// Splits "scheme://host:port/path?query" → (scheme, host[:port], path, query).
pub fn split_url(u: &str) -> (String, String, String, String) {
    let (scheme, rest) = u.split_once("://").unwrap_or(("http", u));
    let rest = rest.split('#').next().unwrap_or(rest);
    let (auth, pq) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let (path, q) = pq.split_once('?').unwrap_or((pq, ""));
    let path = if path.is_empty() { "/" } else { path };
    // user:pass@ is not part of the host.
    let host = auth.rsplit('@').next().unwrap_or(auth);
    (scheme.to_ascii_lowercase(), host.to_string(), path.to_string(), q.to_string())
}

/// Host without port, and the port (default by scheme).
pub fn host_port(scheme: &str, host: &str) -> (String, u16) {
    let def = if scheme == "https" { 443 } else { 80 };
    if let Some(r) = host.strip_prefix('[') {
        let (h, p) = r.split_once(']').unwrap_or((r, ""));
        return (h.to_string(), p.trim_start_matches(':').parse().unwrap_or(def));
    }
    match host.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h.to_string(), p.parse().unwrap_or(def)),
        _ => (host.to_string(), def),
    }
}

pub fn query_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&').filter(|s| !s.is_empty()).map(|p| p.split_once('=').map(|(k, v)| (unpct(k), unpct(v))).unwrap_or_else(|| (unpct(p), String::new()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(b64(b"Man"), "TWFu");
        assert_eq!(b64(b"Ma"), "TWE=");
        assert_eq!(b64(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
        assert_eq!(pct("a b/ő"), "a%20b%2F%C5%91");
        assert_eq!(pct_query("a b&c=%41"), "a%20b%26c%3D%41");
        assert_eq!(unpct("a+b%26"), "a b&");
        assert_eq!(unpct("%ő%4"), "%ő%4");
        assert_eq!(split_url("https://u:p@h.io:8443/x/y?a=1#f"), ("https".into(), "h.io:8443".into(), "/x/y".into(), "a=1".into()));
        assert_eq!(host_port("https", "[::1]:99"), ("::1".into(), 99));
        assert_eq!(host_port("http", "h.io"), ("h.io".into(), 80));
    }
}
