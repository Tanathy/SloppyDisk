//! The ciphers of archives: zip's old one, WinZip's AES, and 7z's AES.

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256, Block};
use hmac::{Hmac, Mac};
use sc_base::{sevenz, zip};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::io::{self, Read};

type HmacSha1 = Hmac<Sha1>;

fn refused() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged encrypted data")
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0; N];
    getrandom::getrandom(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(b)
}

// ---- zip ----

/// The packed bytes of an encrypted zip entry of `packed` bytes. A wrong password is
/// `PermissionDenied` when it can be told at once.
pub fn open_zip<'a>(password: Option<&str>, cipher: zip::Cipher, packed: u64, mut from: Box<dyn Read + 'a>) -> io::Result<Box<dyn Read + 'a>> {
    let password = password.ok_or_else(refused)?;
    match cipher {
        zip::Cipher::Legacy { check } => {
            let mut head = [0; 12];
            from.read_exact(&mut head)?;
            let fits = |p: Vec<u8>| {
                let mut keys = Legacy::new(&p);
                let last = head.iter().fold(0, |_, b| keys.open(*b));
                (last == check).then_some(keys)
            };
            let keys = spellings(password).into_iter().find_map(fits).ok_or_else(refused)?;
            Ok(Box::new(LegacyReader { from, keys }))
        }
        zip::Cipher::Aes { bits } => {
            let mut salt = vec![0; bits as usize / 16];
            let mut check = [0; 2];
            from.read_exact(&mut salt)?;
            from.read_exact(&mut check)?;
            let left = packed.checked_sub(salt.len() as u64 + 12).ok_or_else(bad)?;
            for p in spellings(password) {
                let (stream, mac, told) = winzip_keys(&p, &salt, bits)?;
                if told == check {
                    return Ok(Box::new(WinZipReader { from, stream, mac: Some(mac), left }));
                }
            }
            Err(refused())
        }
    }
}

/// The format does not say how a password is written: here in UTF-8, by others in the code pages
/// of the machine.
fn spellings(password: &str) -> Vec<Vec<u8>> {
    let own = std::iter::once(password.as_bytes().to_vec());
    #[cfg(windows)]
    if !password.is_ascii() {
        #[link(name = "kernel32")]
        extern "system" {
            fn WideCharToMultiByte(page: u32, flags: u32, from: *const u16, len: i32, to: *mut u8, room: i32, other: *const u8, used: *mut i32) -> i32;
        }
        let wide: Vec<u16> = password.encode_utf16().collect();
        // Of DOS programs, and of Windows'.
        return own.chain([1, 0].map(|page| {
            let mut b = vec![0; wide.len() * 4];
            // SAFETY: both lengths are those of the buffers, and the last two may be null.
            let n = unsafe { WideCharToMultiByte(page, 0, wide.as_ptr(), wide.len() as i32, b.as_mut_ptr(), b.len() as i32, std::ptr::null(), std::ptr::null_mut()) };
            b.truncate(n.max(0) as usize);
            b
        })).collect();
    }
    own.collect()
}

struct Legacy([u32; 3]);

impl Legacy {
    fn new(password: &[u8]) -> Legacy {
        let mut k = Legacy([0x1234_5678, 0x2345_6789, 0x3456_7890]);
        password.iter().for_each(|b| k.add(*b));
        k
    }

    fn add(&mut self, b: u8) {
        const TABLE: [u32; 256] = {
            let mut t = [0; 256];
            let mut i = 0;
            while i < 256 {
                let (mut v, mut k) = (i as u32, 0);
                while k < 8 {
                    v = if v & 1 != 0 { v >> 1 ^ 0xedb8_8320 } else { v >> 1 };
                    k += 1;
                }
                t[i] = v;
                i += 1;
            }
            t
        };
        let crc = |c: u32, b: u8| TABLE[(c as u8 ^ b) as usize] ^ c >> 8;
        let k = &mut self.0;
        k[0] = crc(k[0], b);
        k[1] = k[1].wrapping_add(k[0] & 0xff).wrapping_mul(0x0808_8405).wrapping_add(1);
        k[2] = crc(k[2], (k[1] >> 24) as u8);
    }

    fn open(&mut self, b: u8) -> u8 {
        let t = (self.0[2] | 2) as u16;
        let b = b ^ (t.wrapping_mul(t ^ 1) >> 8) as u8;
        self.add(b);
        b
    }
}

struct LegacyReader<R> {
    from: R,
    keys: Legacy,
}

impl<R: Read> Read for LegacyReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.from.read(buf)?;
        buf[..n].iter_mut().for_each(|b| *b = self.keys.open(*b));
        Ok(n)
    }
}

enum Aes {
    A128(Aes128),
    A192(Aes192),
    A256(Aes256),
}

/// The key stream: a counter from 1 on, with its low byte first.
struct Stream {
    aes: Aes,
    count: u128,
    blocks: Vec<Block>,
    /// Bytes of `blocks` that are used.
    at: usize,
}

const AT_ONCE: usize = 256;

impl Stream {
    fn cover(&mut self, b: &mut [u8]) {
        for b in b {
            if self.at == self.blocks.len() * 16 {
                self.blocks.clear();
                for _ in 0..AT_ONCE {
                    self.count += 1;
                    self.blocks.push(self.count.to_le_bytes().into());
                }
                match &self.aes {
                    Aes::A128(a) => a.encrypt_blocks(&mut self.blocks),
                    Aes::A192(a) => a.encrypt_blocks(&mut self.blocks),
                    Aes::A256(a) => a.encrypt_blocks(&mut self.blocks),
                }
                self.at = 0;
            }
            *b ^= self.blocks[self.at / 16][self.at % 16];
            self.at += 1;
        }
    }
}

/// The key stream, the checksum of the encrypted data, and two bytes to tell a wrong password.
fn winzip_keys(password: &[u8], salt: &[u8], bits: u16) -> io::Result<(Stream, HmacSha1, [u8; 2])> {
    let n = bits as usize / 8;
    // PBKDF2 with 1000 rounds.
    let mac = <HmacSha1 as Mac>::new_from_slice(password).map_err(io::Error::other)?;
    let mut keys = Vec::new();
    for i in 1u32.. {
        if keys.len() >= n * 2 + 2 {
            break;
        }
        let mut u = mac.clone().chain_update(salt).chain_update(i.to_be_bytes()).finalize().into_bytes();
        let mut sum = u;
        for _ in 1..1000 {
            u = mac.clone().chain_update(u).finalize().into_bytes();
            sum.iter_mut().zip(u).for_each(|(s, u)| *s ^= u);
        }
        keys.extend(sum);
    }
    let key = &keys[..n];
    let aes = match bits {
        128 => Aes::A128(Aes128::new(GenericArray::from_slice(key))),
        192 => Aes::A192(Aes192::new(GenericArray::from_slice(key))),
        256 => Aes::A256(Aes256::new(GenericArray::from_slice(key))),
        _ => return Err(bad()),
    };
    let mac = <HmacSha1 as Mac>::new_from_slice(&keys[n..n * 2]).map_err(io::Error::other)?;
    Ok((Stream { aes, count: 0, blocks: Vec::new(), at: 0 }, mac, [keys[n * 2], keys[n * 2 + 1]]))
}

struct WinZipReader<R> {
    from: R,
    stream: Stream,
    /// None once it is checked.
    mac: Option<HmacSha1>,
    left: u64,
}

impl<R: Read> Read for WinZipReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            if let Some(m) = self.mac.take() {
                let mut told = [0; 10];
                self.from.read_exact(&mut told)?;
                m.verify_truncated_left(&told).map_err(|_| bad())?;
            }
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.left) as usize;
        let n = self.from.read(&mut buf[..n])?;
        if n == 0 && !buf.is_empty() {
            return Err(bad());
        }
        if let Some(m) = &mut self.mac {
            m.update(&buf[..n]);
        }
        self.stream.cover(&mut buf[..n]);
        self.left -= n as u64;
        Ok(n)
    }
}

/// AES-256 for one entry of a new zip.
pub struct WinZip {
    salt: [u8; 16],
    check: [u8; 2],
    stream: Stream,
    mac: HmacSha1,
}

impl WinZip {
    pub fn new(password: &str) -> io::Result<WinZip> {
        let salt = random()?;
        let (stream, mac, check) = winzip_keys(password.as_bytes(), &salt, 256)?;
        Ok(WinZip { salt, check, stream, mac })
    }
}

impl zip::Seal for WinZip {
    fn head(&mut self) -> Vec<u8> {
        [&self.salt[..], &self.check].concat()
    }
    fn cover(&mut self, b: &mut [u8]) {
        self.stream.cover(b);
        self.mac.update(b);
    }
    fn tail(&mut self) -> Vec<u8> {
        self.mac.clone().finalize().into_bytes()[..10].to_vec()
    }
}

// ---- 7z ----

/// Rounds, salt, key.
type Known = (u8, Vec<u8>, [u8; 32]);

/// The password of a 7z archive.
pub struct SevenZ {
    /// UTF-16; None: not given.
    password: Option<Vec<u8>>,
    /// Making a key takes long on purpose.
    known: RefCell<Vec<Known>>,
    /// Of what is packed with it.
    salt: [u8; 16],
}

/// 2^19 rounds.
const ROUNDS: u8 = 19;

impl SevenZ {
    pub fn new(password: Option<&str>) -> io::Result<SevenZ> {
        let password = password.map(|p| p.encode_utf16().flat_map(u16::to_le_bytes).collect());
        Ok(SevenZ { password, known: RefCell::default(), salt: random()? })
    }

    fn key(&self, rounds: u8, salt: &[u8]) -> io::Result<[u8; 32]> {
        let password = self.password.as_ref().ok_or_else(refused)?;
        let mut known = self.known.borrow_mut();
        if let Some(k) = known.iter().find(|k| k.0 == rounds && k.1 == salt) {
            return Ok(k.2);
        }
        let key = match rounds {
            0x3f => {
                let mut k = [0; 32];
                k.iter_mut().zip(salt.iter().chain(password)).for_each(|(k, b)| *k = *b);
                k
            }
            // More would only keep the machine busy.
            0..=24 => {
                let mut h = Sha256::new();
                let mut b = [salt, password, &[0; 8]].concat();
                let at = b.len() - 8;
                for i in 0..1u64 << rounds {
                    b[at..].copy_from_slice(&i.to_le_bytes());
                    h.update(&b);
                }
                h.finalize().into()
            }
            _ => return Err(bad()),
        };
        known.push((rounds, salt.to_vec(), key));
        Ok(key)
    }

    /// For one new stream.
    pub fn seal(&self) -> io::Result<SevenZSeal> {
        let key = self.key(ROUNDS, &self.salt)?;
        let iv = random()?;
        let mut props = vec![0xc0 | ROUNDS, 0xff];
        props.extend(self.salt);
        props.extend(iv);
        Ok(SevenZSeal { aes: Aes256::new(&key.into()), last: iv.into(), props })
    }
}

impl sevenz::Opener for SevenZ {
    fn open<'a>(&self, props: &[u8], packed: Box<dyn Read + 'a>) -> io::Result<Box<dyn Read + 'a>> {
        let first = *props.first().ok_or_else(bad)?;
        let second = props.get(1).copied().unwrap_or(0);
        let salt = (first >> 7) as usize + (second >> 4) as usize;
        let iv = (first >> 6 & 1) as usize + (second & 15) as usize;
        let rest = props.get(2..2 + salt + iv).or(if salt + iv == 0 { Some(&[]) } else { None }).ok_or_else(bad)?;
        let mut last = Block::default();
        last[..iv].copy_from_slice(&rest[salt..]);
        let aes = Aes256::new(&self.key(first & 0x3f, &rest[..salt])?.into());
        Ok(Box::new(SevenZReader { from: packed, aes, last, blocks: Vec::new(), at: 0 }))
    }
}

/// AES-256 where every block is mixed with the encrypted one before.
struct SevenZReader<R> {
    from: R,
    aes: Aes256,
    last: Block,
    blocks: Vec<Block>,
    /// Bytes of `blocks` that are handed over.
    at: usize,
}

impl<R: Read> Read for SevenZReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.blocks.len() * 16 {
            let mut b = Vec::with_capacity(1 << 16);
            (&mut self.from).take(1 << 16).read_to_end(&mut b)?;
            if b.len() % 16 != 0 {
                return Err(bad());
            }
            let sealed: Vec<Block> = b.as_chunks::<16>().0.iter().map(|b| (*b).into()).collect();
            self.blocks.clone_from(&sealed);
            self.aes.decrypt_blocks(&mut self.blocks);
            for (b, c) in self.blocks.iter_mut().zip(sealed) {
                b.iter_mut().zip(self.last).for_each(|(b, l)| *b ^= l);
                self.last = c;
            }
            self.at = 0;
        }
        let mut n = 0;
        while n < buf.len() && self.at < self.blocks.len() * 16 {
            let from = &self.blocks[self.at / 16][self.at % 16..];
            let k = from.len().min(buf.len() - n);
            buf[n..n + k].copy_from_slice(&from[..k]);
            n += k;
            self.at += k;
        }
        Ok(n)
    }
}

pub struct SevenZSeal {
    aes: Aes256,
    last: Block,
    props: Vec<u8>,
}

impl sevenz::Seal for SevenZSeal {
    fn props(&self) -> Vec<u8> {
        self.props.clone()
    }
    fn cover(&mut self, b: &mut [u8]) {
        for b in b.as_chunks_mut::<16>().0 {
            self.last.iter_mut().zip(&*b).for_each(|(l, b)| *l ^= b);
            self.aes.encrypt_block(&mut self.last);
            b.copy_from_slice(&self.last);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_base::sevenz::{Opener, Seal};

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }

    fn all(mut r: impl Read) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        r.read_to_end(&mut v).map(|_| v)
    }

    #[test]
    fn winzip() {
        for n in [0, 1, 15, 16, 5000] {
            let d: Vec<u8> = (0..n).map(|i| i as u8).collect();
            let mut s = WinZip::new("pässword").unwrap();
            let mut z = zip::Seal::head(&mut s);
            let mut b = d.clone();
            b.chunks_mut(700).for_each(|b| zip::Seal::cover(&mut s, b));
            z.extend(b);
            z.extend(zip::Seal::tail(&mut s));
            let read = |z: &[u8], p| open_zip(p, zip::Cipher::Aes { bits: 256 }, z.len() as u64, Box::new(z)).and_then(all);
            assert!(read(&z, Some("pässword")).unwrap() == d);
            assert_eq!(read(&z, Some("password")).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(read(&z, None).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            let at = z.len() - 1 - n / 2;
            z[at] ^= 1;
            assert_eq!(read(&z, Some("pässword")).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    /// Made with hashlib and openssl.
    #[test]
    fn winzip_key() {
        let (mut s, _, check) = winzip_keys(b"password", b"saltsalt", 128).unwrap();
        let mut b = [0; 16];
        s.cover(&mut b);
        assert_eq!((check.to_vec(), b.to_vec()), (bytes("ef61"), bytes("aa1e7bf52bbe03546126b3d7d69e52e4")));
    }

    #[test]
    fn seven_z() {
        let key = SevenZ::new(Some("jelszó")).unwrap();
        let mut s = key.seal().unwrap();
        let d: Vec<u8> = (0..70_000u32).map(|i| (i / 3) as u8).collect();
        let mut z = d.clone();
        let (a, b) = z.split_at_mut(4096);
        s.cover(a);
        s.cover(b);
        assert!(z != d);
        let read = |k: &SevenZ| all(k.open(&s.props(), Box::new(&z[..])).unwrap()).unwrap();
        assert!(read(&key) == d);
        assert!(read(&SevenZ::new(Some("jelszo")).unwrap()) != d);
        assert!(all(key.open(&s.props(), Box::new(&z[..17])).unwrap()).is_err());
        let e = SevenZ::new(None).unwrap().open(&s.props(), Box::new(&z[..])).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(key.open(&[], Box::new(&z[..])).is_err());
        assert!(key.open(&[0xc0 | 30, 0], Box::new(&z[..])).is_err());
    }

    #[test]
    fn legacy() {
        let mut k = Legacy::new(b"password");
        // What the other side does: the same stream, fed with the plain bytes.
        let d = b"some text that is long enough";
        let z: Vec<u8> = d.iter().map(|b| {
            let mut now = Legacy(k.0);
            let c = b ^ now.open(0);
            k.add(*b);
            c
        }).collect();
        let mut k = Legacy::new(b"password");
        assert_eq!(z.iter().map(|b| k.open(*b)).collect::<Vec<_>>(), d);
    }

    /// Made with the bytes of code page 1252 and of 437, in both of which "ö" is one byte.
    #[cfg(windows)]
    #[test]
    fn passwords_in_a_code_page() {
        let v = spellings("titök");
        assert_eq!(v[0], "titök".as_bytes());
        assert_eq!(spellings("plain").len(), 1);
        for p in &v {
            let salt = [7; 16];
            let (mut stream, mut mac, check) = winzip_keys(p, &salt, 256).unwrap();
            let mut data = b"text".to_vec();
            stream.cover(&mut data);
            mac.update(&data);
            let mut z = salt.to_vec();
            z.extend(check);
            z.extend(data);
            z.extend(&mac.finalize().into_bytes()[..10]);
            let r = open_zip(Some("titök"), zip::Cipher::Aes { bits: 256 }, z.len() as u64, Box::new(&z[..])).and_then(all);
            assert_eq!(r.unwrap(), b"text");
        }
    }
}
