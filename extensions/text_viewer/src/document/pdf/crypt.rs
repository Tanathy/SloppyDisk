//! Encrypted PDF files that open without a password: they only forbid things.

use super::object::{Dict, File, Object};
use crate::document::{Fault, BAD, LOCKED};
use sc_crypt::{hash, Aes, Kind};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Plain,
    Rc4,
    /// With a key of its own for each object.
    Aes,
    Aes256,
}

pub struct Crypt {
    key: Vec<u8>,
    texts: Way,
    streams: Way,
    /// The object that says all this is not encrypted.
    own: Option<u32>,
}

const PAD: [u8; 32] = [
    0x28, 0xbf, 0x4e, 0x5e, 0x4e, 0x75, 0x8a, 0x41, 0x64, 0x00, 0x4e, 0x56, 0xff, 0xfa, 0x01, 0x08, 0x2e, 0x2e, 0x00, 0xb6, 0xd0, 0x68, 0x3e, 0x80, 0x2f, 0x0c, 0xa9, 0xfe, 0x64, 0x53, 0x69, 0x7a,
];

/// No system library has it on both systems.
fn rc4(key: &[u8], b: &[u8]) -> Vec<u8> {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    b.iter()
        .map(|c| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            c ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect()
}

fn aes(key: &[u8], iv: &[u8], b: &[u8]) -> Option<Vec<u8>> {
    let mut b = b[..b.len() / 16 * 16].to_vec();
    Aes::chained(key, iv.try_into().ok()?, false).ok()?.run(&mut b).ok()?;
    Some(b)
}

/// The vector stands in front of the data, the padding behind it.
fn aes_data(key: &[u8], b: &[u8]) -> Vec<u8> {
    let Some((iv, rest)) = b.split_at_checked(16) else { return Vec::new() };
    let mut out = aes(key, iv, rest).unwrap_or_default();
    if let Some(n) = out.last().map(|n| *n as usize).filter(|n| (1..=16).contains(n)) {
        out.truncate(out.len() - n);
    }
    out
}

/// The hash of revision 6, of an empty password.
fn hash6(salt: &[u8]) -> Option<Vec<u8>> {
    let mut k = hash(Kind::Sha256, salt).ok()?;
    let mut i = 0;
    loop {
        let mut e = k.repeat(64);
        Aes::chained(&k[..16], k[16..32].try_into().ok()?, true).ok()?.run(&mut e).ok()?;
        let kind = [Kind::Sha256, Kind::Sha384, Kind::Sha512][e[..16].iter().map(|b| *b as usize).sum::<usize>() % 3];
        k = hash(kind, &e).ok()?;
        i += 1;
        if i >= 64 && *e.last()? as usize <= i - 32 {
            k.truncate(32);
            return Some(k);
        }
    }
}

impl Crypt {
    pub fn new(f: &File, d: &Dict, id: &[u8], own: Option<u32>) -> Result<Crypt, Fault> {
        let num = |k: &str| f.get(d, k).num();
        let text = |k: &str| if let Object::Text(t) = f.get(d, k) { t } else { Vec::new() };
        if f.get(d, "Filter").name() != Some("Standard") {
            return Err(LOCKED);
        }
        let (v, r) = (num("V").unwrap_or(0.0) as u32, num("R").unwrap_or(0.0) as u32);
        let way = |k: &str| {
            let filters = f.get(d, "CF");
            let name = f.get(d, k);
            let of = filters.dict().zip(name.name()).map(|(c, n)| f.get(c, n));
            match of.as_ref().and_then(Object::dict).map(|c| f.get(c, "CFM")).as_ref().and_then(Object::name) {
                Some("V2") => Way::Rc4,
                Some("AESV2") => Way::Aes,
                Some("AESV3") => Way::Aes256,
                _ => Way::Plain,
            }
        };
        let (texts, streams) = match v {
            1 | 2 => (Way::Rc4, Way::Rc4),
            4 | 5 => (way("StrF"), way("StmF")),
            _ => return Err(LOCKED),
        };
        let (o, u) = (text("O"), text("U"));
        if v == 5 {
            let (check, salt, more) = (u.get(..32).ok_or(BAD)?, u.get(32..40).ok_or(BAD)?, u.get(40..48).ok_or(BAD)?);
            let h = |s: &[u8]| if r == 5 { hash(Kind::Sha256, s).ok() } else { hash6(s) };
            if h(salt).ok_or(BAD)? != check {
                return Err(LOCKED);
            }
            let key = aes(&h(more).ok_or(BAD)?, &[0; 16], text("UE").get(..32).ok_or(BAD)?).ok_or(BAD)?;
            return Ok(Crypt { key, texts, streams, own });
        }
        let n = if v == 1 { 5 } else { (num("Length").unwrap_or(if v == 4 { 128.0 } else { 40.0 }) as usize / 8).clamp(5, 16) };
        let md5 = |b: &[u8]| hash(Kind::Md5, b).map_err(|_| BAD);
        let mut all = PAD.to_vec();
        all.extend(o.get(..32).ok_or(BAD)?);
        all.extend((num("P").unwrap_or(0.0) as i64 as u32).to_le_bytes());
        all.extend(id);
        if r >= 4 && f.get(d, "EncryptMetadata") == Object::Bool(false) {
            all.extend([0xff; 4]);
        }
        let mut key = md5(&all)?;
        if r >= 3 {
            for _ in 0..50 {
                key = md5(&key[..n])?;
            }
        }
        key.truncate(n);
        let (check, len) = if r == 2 {
            (rc4(&key, &PAD), 32)
        } else {
            let h = md5(&[&PAD[..], id].concat())?;
            ((0..20u8).fold(h, |h, i| rc4(&key.iter().map(|k| k ^ i).collect::<Vec<_>>(), &h)), 16)
        };
        if u.get(..len) != check.get(..len) {
            return Err(LOCKED);
        }
        Ok(Crypt { key, texts, streams, own })
    }

    fn open(&self, way: Way, b: &[u8], n: u32, g: u32) -> Vec<u8> {
        if way == Way::Plain || self.own == Some(n) {
            return b.to_vec();
        }
        if way == Way::Aes256 {
            return aes_data(&self.key, b);
        }
        let mut k = self.key.clone();
        k.extend(&n.to_le_bytes()[..3]);
        k.extend(&g.to_le_bytes()[..2]);
        if way == Way::Aes {
            k.extend(b"sAlT");
        }
        let Ok(mut h) = hash(Kind::Md5, &k) else { return Vec::new() };
        h.truncate((self.key.len() + 5).min(16));
        if way == Way::Aes { aes_data(&h, b) } else { rc4(&h, b) }
    }

    /// An object with its texts readable.
    pub fn texts(&self, o: Object, n: u32, g: u32) -> Object {
        match o {
            Object::Text(t) => Object::Text(self.open(self.texts, &t, n, g)),
            Object::List(l) => Object::List(l.into_iter().map(|o| self.texts(o, n, g)).collect()),
            Object::Dict(d) => Object::Dict(Rc::new(d.iter().map(|(k, v)| (k.clone(), self.texts(v.clone(), n, g))).collect())),
            o => o,
        }
    }

    pub fn stream(&self, d: &Dict, b: &[u8], n: u32, g: u32) -> Vec<u8> {
        // The tables of a file are never encrypted.
        if d.get("Type").and_then(Object::name) == Some("XRef") {
            return b.to_vec();
        }
        self.open(self.streams, b, n, g)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rc4_as_published() {
        assert_eq!(super::rc4(b"Key", b"Plaintext"), [0xbb, 0xf3, 0x16, 0xe8, 0xd9, 0x40, 0xaf, 0x0a, 0xd3]);
    }
}
