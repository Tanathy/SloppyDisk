//! The system's cryptography: CNG and SChannel on Windows, OpenSSL 3 or 1.1.1 on Linux. Nothing is
//! computed here. Where the system has no such library, every call is an error.

#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(not(windows), path = "linux.rs")]
mod sys;
pub mod tls;

use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Kind {
    /// Bytes of the result.
    pub fn size(self) -> usize {
        match self {
            Kind::Md5 => 16,
            Kind::Sha1 => 20,
            Kind::Sha256 => 32,
            Kind::Sha384 => 48,
            Kind::Sha512 => 64,
        }
    }
}

/// A hash or an HMAC of what comes in parts.
pub struct Hash {
    state: sys::Hash,
    kind: Kind,
    /// The first error; `finish` tells it.
    failed: Option<io::Error>,
}

impl Hash {
    pub fn new(kind: Kind) -> io::Result<Hash> {
        Ok(Hash { state: sys::Hash::new(kind, None)?, kind, failed: None })
    }

    pub fn hmac(kind: Kind, key: &[u8]) -> io::Result<Hash> {
        Ok(Hash { state: sys::Hash::new(kind, Some(key))?, kind, failed: None })
    }

    pub fn update(&mut self, b: &[u8]) {
        if self.failed.is_none() {
            // The systems count in 32 bits.
            self.failed = b.chunks(1 << 30).find_map(|b| self.state.update(b).err());
        }
    }

    pub fn finish(mut self) -> io::Result<Vec<u8>> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        let mut out = vec![0; self.kind.size()];
        self.state.finish(&mut out)?;
        Ok(out)
    }
}

pub fn hash(kind: Kind, b: &[u8]) -> io::Result<Vec<u8>> {
    let mut h = Hash::new(kind)?;
    h.update(b);
    h.finish()
}

pub fn hmac(kind: Kind, key: &[u8], b: &[u8]) -> io::Result<Vec<u8>> {
    let mut h = Hash::hmac(kind, key)?;
    h.update(b);
    h.finish()
}

pub fn pbkdf2(kind: Kind, password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) -> io::Result<()> {
    sys::pbkdf2(kind, password, salt, rounds, out)
}

/// Fills `b` from the system's generator.
pub fn random(b: &mut [u8]) -> io::Result<()> {
    b.chunks_mut(1 << 30).try_for_each(sys::random)
}

pub fn random_array<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0; N];
    random(&mut b).map(|_| b)
}

/// AES in one direction, without padding; the key has 16, 24 or 32 bytes.
pub struct Aes(sys::Aes);

impl Aes {
    /// Block by block (ECB).
    pub fn blocks(key: &[u8], encrypt: bool) -> io::Result<Aes> {
        check_key(key)?;
        sys::Aes::new(key, None, encrypt).map(Aes)
    }

    /// Every block mixed with the encrypted one before (CBC).
    pub fn chained(key: &[u8], iv: &[u8; 16], encrypt: bool) -> io::Result<Aes> {
        check_key(key)?;
        sys::Aes::new(key, Some(iv), encrypt).map(Aes)
    }

    /// Whole blocks, in place; goes on where the call before ended.
    pub fn run(&mut self, b: &mut [u8]) -> io::Result<()> {
        if !b.len().is_multiple_of(16) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        b.chunks_mut(1 << 30).try_for_each(|b| self.0.run(b))
    }
}

fn check_key(key: &[u8]) -> io::Result<()> {
    if matches!(key.len(), 16 | 24 | 32) { Ok(()) } else { Err(io::ErrorKind::InvalidInput.into()) }
}

/// AES-GCM: encrypts `b` in place and returns the tag. A nonce is used once with a key.
pub fn gcm_seal(key: &[u8], nonce: &[u8; 12], more: &[u8], b: &mut [u8]) -> io::Result<[u8; 16]> {
    check_key(key)?;
    let mut tag = [0; 16];
    sys::gcm(key, nonce, more, b, &mut tag, true)?;
    Ok(tag)
}

/// Decrypts in place. An error means that the key, the tag or the data is not the right one, and
/// `b` is of no use then.
pub fn gcm_open(key: &[u8], nonce: &[u8; 12], more: &[u8], b: &mut [u8], tag: &[u8; 16]) -> io::Result<()> {
    check_key(key)?;
    sys::gcm(key, nonce, more, b, &mut { *tag }, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }

    /// The examples of RFC 1321 and FIPS 180.
    #[test]
    fn hashes() {
        for (kind, hex) in [
            (Kind::Md5, "900150983cd24fb0d6963f7d28e17f72"),
            (Kind::Sha1, "a9993e364706816aba3e25717850c26c9cd0d89d"),
            (Kind::Sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            (Kind::Sha384, "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"),
            (Kind::Sha512, "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"),
        ] {
            assert_eq!(hash(kind, b"abc").unwrap(), bytes(hex));
            let mut h = Hash::new(kind).unwrap();
            [&b"a"[..], b"", b"bc"].iter().for_each(|b| h.update(b));
            assert_eq!(h.finish().unwrap(), bytes(hex));
        }
        assert_eq!(hash(Kind::Sha256, b"").unwrap(), bytes("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));
    }

    /// Cases 2 and 6 of RFC 4231, an empty key, and RFC 6070.
    #[test]
    fn macs() {
        assert_eq!(hmac(Kind::Sha256, b"Jefe", b"what do ya want for nothing?").unwrap(), bytes("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"));
        assert_eq!(hmac(Kind::Sha256, &[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First").unwrap(), bytes("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"));
        assert_eq!(hmac(Kind::Sha256, b"", b"").unwrap(), bytes("b613679a0814d9ec772f95d778c35fc5ff1697c493715653c6c712144292c5ad"));
        let mut key = [0; 25];
        pbkdf2(Kind::Sha1, b"passwordPASSWORDpassword", b"saltSALTsaltSALTsaltSALTsaltSALTsalt", 4096, &mut key).unwrap();
        assert_eq!(key.to_vec(), bytes("3d2eec4fe41c849b80c8d83662c0e44a8b291a964cf2f07038"));
        pbkdf2(Kind::Sha1, b"", b"salt", 1, &mut key).unwrap();
    }

    /// The first blocks of SP 800-38A, F.1 and F.2.
    #[test]
    fn aes() {
        let text = bytes("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let iv = std::array::from_fn(|i| i as u8);
        let long = bytes("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4");
        for (key, hex) in [
            (bytes("2b7e151628aed2a6abf7158809cf4f3c"), "3ad77bb40d7a3660a89ecaf32466ef97f5d3d58503b9699de785895a96fdbaaf"),
            (bytes("8e73b0f7da0e6452c810f32b809079e562f8ead2522c6b7b"), "bd334f1d6e45f25ff712a214571fa5cc974104846d0ad3ad7734ecb3ecee4eef"),
            (long.clone(), "f3eed1bdb5d2a03c064b5a7e3db181f8591ccb10d410ed26dc5ba74a31362870"),
        ] {
            let mut b = text.clone();
            Aes::blocks(&key, true).unwrap().run(&mut b).unwrap();
            assert_eq!(b, bytes(hex));
            Aes::blocks(&key, false).unwrap().run(&mut b).unwrap();
            assert_eq!(b, text);
        }
        let sealed = bytes("f58c4c04d6e5f1ba779eabfb5f7bfbd69cfc4e967edb808d679f777bc6702c7d");
        for (from, to, encrypt) in [(&text, &sealed, true), (&sealed, &text, false)] {
            let mut b = from.clone();
            let mut a = Aes::chained(&long, &iv, encrypt).unwrap();
            b.chunks_mut(16).for_each(|b| a.run(b).unwrap());
            assert_eq!(&b, to);
        }
        assert!(Aes::blocks(&long, true).unwrap().run(&mut [0; 15]).is_err());
        assert!(Aes::blocks(&long[..31], true).is_err());
    }

    /// Case 14 of the GCM paper, and damage of every part.
    #[test]
    fn gcm() {
        let mut b = [0; 16];
        let tag = gcm_seal(&[0; 32], &[0; 12], b"", &mut b).unwrap();
        assert_eq!((b.to_vec(), tag.to_vec()), (bytes("cea7403d4d606b6e074ec5d3baf39d18"), bytes("d0d1c8a799996bf0265b98b5d48ab919")));

        let (key, nonce) = ([7; 32], [9; 12]);
        for n in [0, 1, 40] {
            let mut b = vec![5; n];
            let tag = gcm_seal(&key, &nonce, b"head", &mut b).unwrap();
            let open = |key: &[u8], more: &[u8], b: &[u8], tag: &[u8; 16]| {
                let mut b = b.to_vec();
                gcm_open(key, &nonce, more, &mut b, tag).map(|_| b)
            };
            assert_eq!(open(&key, b"head", &b, &tag).unwrap(), vec![5; n]);
            assert!(open(&[8; 32], b"head", &b, &tag).is_err());
            assert!(open(&key, b"heaD", &b, &tag).is_err());
            assert!(open(&key, b"head", &b, &[0; 16]).is_err());
            if n > 0 {
                b[n - 1] ^= 1;
                assert!(open(&key, b"head", &b, &tag).is_err());
            }
        }
    }

    #[test]
    fn random_differs() {
        assert_ne!(random_array::<32>().unwrap(), random_array::<32>().unwrap());
    }
}
