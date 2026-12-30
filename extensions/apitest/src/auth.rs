//! Auth schemes applied to a prepared request. Digest needs the server's challenge
//! first, so the sender calls `digest` after a 401.

use crate::http::Prepared;
use crate::model::{Auth, AuthKind};
use crate::util::*;
use crate::vars::{random_bytes, sc_api_time, Vars};
use sc_base::json;

/// Field value with variables applied.
fn f(a: &Auth, v: &Vars, k: &str) -> String {
    v.apply(a.get(k))
}

pub fn apply(a: &Auth, v: &Vars, p: &mut Prepared) -> Result<(), String> {
    match a.kind {
        AuthKind::Inherit | AuthKind::None | AuthKind::Digest => {}
        AuthKind::Basic => p.set_header("Authorization", &format!("Basic {}", base64(format!("{}:{}", f(a, v, "username"), f(a, v, "password")).as_bytes()))),
        AuthKind::Bearer => p.set_header("Authorization", &format!("Bearer {}", f(a, v, "token"))),
        AuthKind::ApiKey => {
            let (k, val) = (f(a, v, "key"), f(a, v, "value"));
            if f(a, v, "in").trim().eq_ignore_ascii_case("query") {
                p.add_query(&k, &val);
            } else {
                p.set_header(&k, &val);
            }
        }
        AuthKind::OAuth1 => {
            let h = oauth1(a, v, p)?;
            p.set_header("Authorization", &h);
        }
        AuthKind::OAuth2 => {
            let t = f(a, v, "accessToken");
            if t.is_empty() {
                return Err("OAuth 2.0: no access token yet (Get new access token)".into());
            }
            let pre = f(a, v, "prefix");
            p.set_header("Authorization", if pre.is_empty() { t } else { format!("{pre} {t}") }.as_str());
        }
        AuthKind::AwsV4 => sigv4(a, v, p)?,
        AuthKind::Hawk => {
            let h = hawk(a, v, p, sc_api_time().0, &sc_vault::hex(&random_bytes::<6>()))?;
            p.set_header("Authorization", &h);
        }
        AuthKind::Jwt => {
            let t = jwt(&f(a, v, "algorithm"), f(a, v, "secret").as_bytes(), &f(a, v, "header"), &f(a, v, "payload"))?;
            let pre = f(a, v, "prefix");
            p.set_header("Authorization", if pre.is_empty() { t } else { format!("{pre} {t}") }.as_str());
        }
    }
    Ok(())
}

// ---- OAuth 1.0 (RFC 5849) ----

fn oauth1(a: &Auth, v: &Vars, p: &Prepared) -> Result<String, String> {
    oauth1_at(a, v, p, &sc_api_time().0.to_string(), &sc_vault::hex(&random_bytes::<16>()))
}

pub fn oauth1_at(a: &Auth, v: &Vars, p: &Prepared, ts: &str, nonce: &str) -> Result<String, String> {
    let method = f(a, v, "signatureMethod").to_ascii_uppercase();
    let mut o: Vec<(String, String)> = vec![
        ("oauth_consumer_key".into(), f(a, v, "consumerKey")),
        ("oauth_nonce".into(), nonce.into()),
        ("oauth_signature_method".into(), method.clone()),
        ("oauth_timestamp".into(), ts.into()),
        ("oauth_version".into(), "1.0".into()),
    ];
    let tok = f(a, v, "token");
    if !tok.is_empty() {
        o.push(("oauth_token".into(), tok));
    }
    let key = format!("{}&{}", pct(&f(a, v, "consumerSecret")), pct(&f(a, v, "tokenSecret")));
    let sig = if method == "PLAINTEXT" {
        key
    } else {
        let (scheme, host, path, q) = split_url(&p.url);
        let (h, port) = host_port(&scheme, &host);
        let def = (scheme == "https" && port == 443) || (scheme == "http" && port == 80);
        let base_url = if def { format!("{scheme}://{}{path}", h.to_ascii_lowercase()) } else { format!("{scheme}://{}:{port}{path}", h.to_ascii_lowercase()) };
        let mut params: Vec<(String, String)> = query_pairs(&q);
        params.extend(o.iter().cloned());
        if p.form_body {
            params.extend(query_pairs(&String::from_utf8_lossy(&p.body)));
        }
        let mut enc: Vec<(String, String)> = params.iter().map(|(k, v)| (pct(k), pct(v))).collect();
        enc.sort();
        let norm = enc.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
        let base = format!("{}&{}&{}", p.method.to_ascii_uppercase(), pct(&base_url), pct(&norm));
        match method.as_str() {
            "HMAC-SHA1" => base64(&hmac(Kind::Sha1, key.as_bytes(), base.as_bytes())?),
            "HMAC-SHA256" => base64(&hmac(Kind::Sha256, key.as_bytes(), base.as_bytes())?),
            m => return Err(format!("OAuth 1.0: unsupported signature method {m}")),
        }
    };
    o.push(("oauth_signature".into(), sig));
    let realm = f(a, v, "realm");
    let mut parts: Vec<String> = Vec::new();
    if !realm.is_empty() {
        parts.push(format!("realm=\"{realm}\""));
    }
    parts.extend(o.iter().map(|(k, v)| format!("{k}=\"{}\"", pct(v))));
    Ok(format!("OAuth {}", parts.join(", ")))
}

// ---- AWS Signature v4 (any service) ----

fn sigv4(a: &Auth, v: &Vars, p: &mut Prepared) -> Result<(), String> {
    let (_, iso) = sc_api_time();
    // 2024-01-02T03:04:05.678Z → 20240102T030405Z
    let amz: String = iso.chars().filter(|c| c.is_ascii_digit() || *c == 'T').take(15).collect::<String>() + "Z";
    sigv4_at(a, v, p, &amz)
}

pub fn sigv4_at(a: &Auth, v: &Vars, p: &mut Prepared, amz: &str) -> Result<(), String> {
    let (region, service, secret, key) = (f(a, v, "region"), f(a, v, "service"), f(a, v, "secretKey"), f(a, v, "accessKey"));
    let date = &amz[..8];
    let (_, host, path, q) = split_url(&p.url);
    let payload = hex(&hash(Kind::Sha256, &p.body)?);
    p.set_header("x-amz-date", amz);
    p.set_header("x-amz-content-sha256", &payload);
    let token = f(a, v, "sessionToken");
    if !token.is_empty() {
        p.set_header("x-amz-security-token", &token);
    }
    let mut hs: Vec<(String, String)> = p.headers.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string())).collect();
    hs.push(("host".into(), host));
    hs.sort();
    hs.dedup_by(|x, y| x.0 == y.0);
    let signed = hs.iter().map(|h| h.0.as_str()).collect::<Vec<_>>().join(";");
    let canon_h: String = hs.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let mut qp: Vec<(String, String)> = query_pairs(&q).iter().map(|(k, v)| (pct(k), pct(v))).collect();
    qp.sort();
    let canon_q = qp.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
    // Path segments are encoded once more (S3 excepted, which uses them as given).
    let canon_path = if service == "s3" { path.clone() } else { path.split('/').map(|s| pct(&unpct(s))).collect::<Vec<_>>().join("/") };
    let creq = format!("{}\n{canon_path}\n{canon_q}\n{canon_h}\n{signed}\n{payload}", p.method.to_ascii_uppercase());
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let sts = format!("AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}", hex(&hash(Kind::Sha256, creq.as_bytes())?));
    let mut k = hmac(Kind::Sha256, format!("AWS4{secret}").as_bytes(), date.as_bytes())?;
    for part in [region.as_str(), service.as_str(), "aws4_request"] {
        k = hmac(Kind::Sha256, &k, part.as_bytes())?;
    }
    let sig = hex(&hmac(Kind::Sha256, &k, sts.as_bytes())?);
    p.set_header("Authorization", &format!("AWS4-HMAC-SHA256 Credential={key}/{scope}, SignedHeaders={signed}, Signature={sig}"));
    Ok(())
}

// ---- Hawk ----

pub fn hawk(a: &Auth, v: &Vars, p: &Prepared, ts: u64, nonce: &str) -> Result<String, String> {
    let (scheme, host, path, q) = split_url(&p.url);
    let (h, port) = host_port(&scheme, &host);
    let res = if q.is_empty() { path } else { format!("{path}?{q}") };
    let ext = f(a, v, "ext");
    let norm = format!("hawk.1.header\n{ts}\n{nonce}\n{}\n{res}\n{}\n{port}\n\n{ext}\n", p.method.to_ascii_uppercase(), h.to_ascii_lowercase());
    let key = f(a, v, "key");
    let kind = if f(a, v, "algorithm").eq_ignore_ascii_case("sha1") { Kind::Sha1 } else { Kind::Sha256 };
    let mac = hmac(kind, key.as_bytes(), norm.as_bytes())?;
    let mut s = format!("Hawk id=\"{}\", ts=\"{ts}\", nonce=\"{nonce}\", mac=\"{}\"", f(a, v, "id"), base64(&mac));
    if !ext.is_empty() {
        s.push_str(&format!(", ext=\"{ext}\""));
    }
    Ok(s)
}

// ---- JWT (HMAC) ----

pub fn jwt(alg: &str, secret: &[u8], extra_header: &str, payload: &str) -> Result<String, String> {
    let alg = alg.trim().to_ascii_uppercase();
    let mut h = sc_base::json_object! {"alg": alg, "typ": "JWT"};
    if let Ok(json::Value::Object(m)) = json::parse(if extra_header.trim().is_empty() { "{}" } else { extra_header }) {
        for (k, v) in m {
            h[k.as_str()] = v;
        }
    }
    let body = json::parse(payload).map_err(|e| format!("JWT payload: {e}"))?;
    let input = format!("{}.{}", b64url(h.to_string().as_bytes()), b64url(body.to_string().as_bytes()));
    let kind = match alg.as_str() {
        "HS256" => Kind::Sha256,
        "HS384" => Kind::Sha384,
        "HS512" => Kind::Sha512,
        a => return Err(format!("JWT: unsupported algorithm {a} (HS256, HS384, HS512)")),
    };
    Ok(format!("{input}.{}", b64url(&hmac(kind, secret, input.as_bytes())?)))
}

// ---- Digest (RFC 7616) ----

/// `name="value", name2=value2` → pairs.
pub fn params(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let k = rest[..eq].trim().trim_start_matches(',').trim().to_ascii_lowercase();
        rest = rest[eq + 1..].trim_start();
        let v;
        if let Some(r) = rest.strip_prefix('"') {
            let end = r.find('"').unwrap_or(r.len());
            v = r[..end].to_string();
            rest = r.get(end + 1..).unwrap_or("");
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            v = rest[..end].trim().to_string();
            rest = &rest[end..];
        }
        rest = rest.trim_start().trim_start_matches(',').trim_start();
        out.push((k, v));
    }
    out
}

/// The Authorization header answering a `WWW-Authenticate: Digest …` challenge.
pub fn digest(challenge: &str, user: &str, pass: &str, method: &str, uri: &str, cnonce: &str) -> Option<String> {
    let c = challenge.trim().strip_prefix("Digest").or_else(|| challenge.trim().strip_prefix("digest"))?;
    let ps = params(c);
    let get = |k: &str| ps.iter().find(|p| p.0 == k).map(|p| p.1.as_str()).unwrap_or("");
    let (realm, nonce, opaque) = (get("realm"), get("nonce"), get("opaque"));
    let alg = if get("algorithm").is_empty() { "MD5".to_string() } else { get("algorithm").to_ascii_uppercase() };
    let kind = if alg.starts_with("SHA-256") { Kind::Sha256 } else { Kind::Md5 };
    let h = |s: &str| hash(kind, s.as_bytes()).ok().map(|b| hex(&b));
    let qop = get("qop").split(',').map(str::trim).find(|q| *q == "auth").map(str::to_string);
    let mut ha1 = h(&format!("{user}:{realm}:{pass}"))?;
    if alg.ends_with("-SESS") {
        ha1 = h(&format!("{ha1}:{nonce}:{cnonce}"))?;
    }
    let ha2 = h(&format!("{method}:{uri}"))?;
    let nc = "00000001";
    let resp = match &qop {
        Some(q) => h(&format!("{ha1}:{nonce}:{nc}:{cnonce}:{q}:{ha2}"))?,
        None => h(&format!("{ha1}:{nonce}:{ha2}"))?,
    };
    let mut s = format!("Digest username=\"{user}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", algorithm={alg}, response=\"{resp}\"");
    if let Some(q) = qop {
        s.push_str(&format!(", qop={q}, nc={nc}, cnonce=\"{cnonce}\""));
    }
    if !opaque.is_empty() {
        s.push_str(&format!(", opaque=\"{opaque}\""));
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kv;

    fn auth(kind: AuthKind, f: &[(&str, &str)]) -> Auth {
        Auth { kind, f: f.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    #[test]
    fn digest_rfc2617_example() {
        // RFC 2617 section 3.5.
        let ch = r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#;
        let h = digest(ch, "Mufasa", "Circle Of Life", "GET", "/dir/index.html", "0a4f113b").unwrap();
        assert!(h.contains("response=\"6629fae49393a05397450978507c4ef1\""), "{h}");
        assert!(h.contains("opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""));
    }

    #[test]
    fn jwt_known_vector() {
        // jwt.io's HS256 example, secret "your-256-bit-secret".
        let t = jwt("HS256", b"your-256-bit-secret", "", r#"{"sub":"1234567890","name":"John Doe","iat":1516239022}"#).unwrap();
        assert_eq!(t, "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c");
    }

    #[test]
    fn oauth1_twitter_example() {
        // The worked example in Twitter's "Creating a signature" documentation.
        let a = auth(
            AuthKind::OAuth1,
            &[
                ("consumerKey", "xvz1evFS4wEEPTGEFPHBog"),
                ("consumerSecret", "kAcSOqF21Fu85e7zjz7ZN2U4ZRhfV3WpwPAoE3Z7kBw"),
                ("token", "370773112-GmHxMAgYyLbNEtIKZeRNFsMKPR9EyMZeS9weJAEb"),
                ("tokenSecret", "LswwdoUaIvS8ltyTt5jkRh4J50vUPVVHtR2YPi5kE"),
            ],
        );
        let mut p = Prepared { method: "POST".into(), url: "https://api.twitter.com/1.1/statuses/update.json?include_entities=true".into(), ..Default::default() };
        p.body = b"status=Hello%20Ladies%20%2B%20Gentlemen%2C%20a%20signed%20OAuth%20request%21".to_vec();
        p.form_body = true;
        let h = oauth1_at(&a, &Vars::default(), &p, "1318622958", "kYjzVBB8Y0ZFabxSWbWovY3uYSQ2pTgmZeNu2VS4cg").unwrap();
        assert!(h.contains("oauth_signature=\"hCtSmYh%2BiHYCEqBWrE7C7hYmtUk%3D\""), "{h}");
    }

    #[test]
    fn sigv4_aws_example() {
        // AWS SigV4 test suite "get-vanilla".
        let a = auth(AuthKind::AwsV4, &[("accessKey", "AKIDEXAMPLE"), ("secretKey", "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"), ("region", "us-east-1"), ("service", "service")]);
        let mut p = Prepared { method: "GET".into(), url: "https://example.amazonaws.com/".into(), ..Default::default() };
        sigv4_at(&a, &Vars::default(), &mut p, "20150830T123600Z").unwrap();
        let h = p.header("Authorization").unwrap();
        // The suite signs without x-amz-content-sha256; with it the signature differs,
        // so check the parts that do not depend on the signed header set.
        assert!(h.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="), "{h}");
        assert_eq!(h.rsplit('=').next().unwrap().len(), 64);
    }

    #[test]
    fn simple_schemes() {
        let v = Vars::new(&[&[Kv::new("u", "user")]]);
        let mut p = Prepared { method: "GET".into(), url: "http://x/a".into(), ..Default::default() };
        apply(&auth(AuthKind::Basic, &[("username", "{{u}}"), ("password", "pass")]), &v, &mut p).unwrap();
        assert_eq!(p.header("authorization"), Some("Basic dXNlcjpwYXNz"));
        apply(&auth(AuthKind::ApiKey, &[("key", "k"), ("value", "a b"), ("in", "query")]), &v, &mut p).unwrap();
        assert_eq!(p.url, "http://x/a?k=a%20b");
        assert!(apply(&auth(AuthKind::OAuth2, &[]), &v, &mut p).is_err());
        let hk = hawk(&auth(AuthKind::Hawk, &[("id", "dh37fgj492je"), ("key", "werxhqb98rpaxn39848xrunpaw3489ruxnpa98w4rxn"), ("algorithm", "sha256"), ("ext", "some-app-ext-data")]), &v, &Prepared { method: "GET".into(), url: "http://example.com:8000/resource/1?b=1&a=2".into(), ..Default::default() }, 1353832234, "j4h3g2").unwrap();
        // The Hawk README example: mac for this request.
        assert!(hk.contains("mac=\"6R4rV5iE+NPoym+WwjeHzjAGXUtLNIxmo1vpMofpLAE=\""), "{hk}");
    }
}
