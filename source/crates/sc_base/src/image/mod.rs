//! Pictures: read from the usual formats into 8 bits a channel, turned, cut and resized.
//! A file may be untrusted: damage gives an error, and nothing is made that is larger than
//! the caller's limits.

#[cfg(target_arch = "x86_64")]
mod avx2;
mod bmp;
mod exif;
mod fax;
mod gif;
mod ico;
pub mod jpeg;
mod lzw;
pub mod png;
mod resize;
mod tga;
mod tiff;
mod vp8;
mod vp8_tables;
mod vp8l;
mod webp;

pub use resize::Filter;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Gif,
    Bmp,
    WebP,
    Ico,
    Tga,
    Tiff,
}

impl Format {
    /// By the content; Targa has no signature, so only `path` tells it.
    pub fn of(d: &[u8], path: Option<&Path>) -> Option<Format> {
        Some(match d {
            [0x89, b'P', b'N', b'G', 13, 10, 26, 10, ..] => Format::Png,
            [0xff, 0xd8, 0xff, ..] => Format::Jpeg,
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Format::Gif,
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Format::WebP,
            [b'M', b'M', 0, b'*' | b'+', ..] | [b'I', b'I', b'*' | b'+', 0, ..] => Format::Tiff,
            [b'B', b'M', ..] => Format::Bmp,
            [0, 0, 1 | 2, 0, n, ..] if *n > 0 && ico::looks_like(d) => Format::Ico,
            _ => return path?.extension()?.eq_ignore_ascii_case("tga").then_some(Format::Tga),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
            Format::Gif => "GIF",
            Format::Bmp => "BMP",
            Format::WebP => "WebP",
            Format::Ico => "ICO",
            Format::Tga => "TGA",
            Format::Tiff => "TIFF",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Damaged(&'static str),
    Unsupported(&'static str),
    /// Larger than the limits.
    TooLarge,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Damaged(e) => write!(f, "damaged file: {e}"),
            Error::Unsupported(e) => write!(f, "not supported: {e}"),
            Error::TooLarge => f.write_str("too large"),
        }
    }
}

impl std::error::Error for Error {}

type Res<T> = Result<T, Error>;

const CUT: Error = Error::Damaged("it ends too early");

fn damaged<T>(what: &'static str) -> Res<T> {
    Err(Error::Damaged(what))
}

fn unsupported<T>(what: &'static str) -> Res<T> {
    Err(Error::Unsupported(what))
}

/// The width and the height at most, and the bytes of the picture.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub side: u32,
    pub bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { side: u32::MAX, bytes: 512 << 20 }
    }
}

impl Limits {
    /// The bytes of such a picture, if it may be made.
    fn bytes(&self, w: u32, h: u32, channels: usize) -> Res<usize> {
        if w == 0 || h == 0 {
            return damaged("no size");
        }
        let n = u64::from(w).checked_mul(u64::from(h)).and_then(|n| n.checked_mul(channels as u64)).filter(|n| *n <= self.bytes && *n <= isize::MAX as u64);
        n.filter(|_| w <= self.side && h <= self.side).map(|n| n as usize).ok_or(Error::TooLarge)
    }
}

/// What can be said of a picture without decoding it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub format: Format,
    pub width: u32,
    pub height: u32,
    /// How to turn it to stand upright, as Exif counts: 1 is as it is.
    pub orientation: u8,
}

pub fn info(d: &[u8], path: Option<&Path>) -> Res<Info> {
    let format = Format::of(d, path).ok_or(Error::Unsupported("unknown format"))?;
    let ((width, height), orientation) = match format {
        Format::Png => (png::size(d)?, png::exif(d).map_or(1, exif::orientation)),
        Format::Jpeg => (jpeg::size(d)?, jpeg::exif(d).map_or(1, exif::orientation)),
        Format::Gif => (gif::size(d)?, 1),
        Format::Bmp => (bmp::size(d)?, 1),
        Format::WebP => (webp::size(d)?, webp::exif(d).map_or(1, exif::orientation)),
        Format::Ico => (ico::size(d)?, 1),
        Format::Tga => (tga::size(d)?, 1),
        Format::Tiff => (tiff::size(d)?, exif::orientation(d)),
    };
    Ok(Info { format, width, height, orientation })
}

/// The first picture of a file, as it lies there: `Info::orientation` is not applied.
pub fn decode(d: &[u8], path: Option<&Path>, limits: &Limits) -> Res<Picture> {
    match Format::of(d, path).ok_or(Error::Unsupported("unknown format"))? {
        Format::Png => png::decode(d, limits),
        Format::Jpeg => jpeg::decode(d, limits),
        Format::Gif => gif::decode(d, limits),
        Format::Bmp => bmp::decode(d, limits),
        Format::WebP => webp::decode(d, limits),
        Format::Ico => ico::decode(d, limits),
        Format::Tga => tga::decode(d, limits),
        Format::Tiff => tiff::decode(d, limits),
    }
}

/// Grey (1), grey and alpha (2), RGB (3) or RGBA (4), 8 bits each, row by row from the top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    width: u32,
    height: u32,
    channels: usize,
    data: Vec<u8>,
}

impl Picture {
    /// Panics when `data` has another length.
    pub fn new(width: u32, height: u32, channels: usize, data: Vec<u8>) -> Self {
        assert!((1..=4).contains(&channels) && data.len() == width as usize * height as usize * channels);
        Picture { width, height, channels, data }
    }

    pub fn from_fn<const N: usize>(width: u32, height: u32, mut f: impl FnMut(u32, u32) -> [u8; N]) -> Self {
        let mut data = Vec::with_capacity(width as usize * height as usize * N);
        (0..height).for_each(|y| (0..width).for_each(|x| data.extend(f(x, y))));
        Picture::new(width, height, N, data)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    /// A pixel. `N` is the picture's number of channels.
    #[inline]
    pub fn get<const N: usize>(&self, x: u32, y: u32) -> [u8; N] {
        assert!(x < self.width && N == self.channels);
        let at = (y as usize * self.width as usize + x as usize) * N;
        *self.data[at..].first_chunk().expect("inside the picture")
    }

    pub fn put<const N: usize>(&mut self, x: u32, y: u32, p: [u8; N]) {
        assert!(x < self.width && N == self.channels);
        let at = (y as usize * self.width as usize + x as usize) * N;
        self.data[at..at + N].copy_from_slice(&p);
    }

    fn map<const A: usize, const B: usize>(&self, f: impl Fn([u8; A]) -> [u8; B]) -> Picture {
        let mut data = vec![0; self.data.len() / A * B];
        data.as_chunks_mut::<B>().0.iter_mut().zip(self.data.as_chunks::<A>().0).for_each(|(b, a)| *b = f(*a));
        Picture { channels: B, data, ..*self }
    }

    pub fn to_rgb(&self) -> Picture {
        match self.channels {
            1 => self.map(|[v]| [v; 3]),
            2 => self.map(|[v, _]| [v; 3]),
            3 => self.clone(),
            _ => self.map(|[r, g, b, _]| [r, g, b]),
        }
    }

    pub fn to_rgba(&self) -> Picture {
        match self.channels {
            1 => self.map(|[v]| [v, v, v, 255]),
            2 => self.map(|[v, a]| [v, v, v, a]),
            3 => self.map(|[r, g, b]| [r, g, b, 255]),
            _ => self.clone(),
        }
    }

    /// Grey, by the shares of BT.709, to 23 bits.
    pub fn to_grey(&self) -> Picture {
        let grey = |r: u8, g: u8, b: u8| [((1_783_819 * u32::from(r) + 5_999_358 * u32::from(g) + 605_431 * u32::from(b) + (1 << 22)) >> 23) as u8];
        match self.channels {
            1 => self.clone(),
            2 => self.map(|[v, _]| [v]),
            3 => self.map(|[r, g, b]| grey(r, g, b)),
            _ => self.map(|[r, g, b, _]| grey(r, g, b)),
        }
    }

    /// The part of the picture there; panics when it is not inside.
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Picture {
        assert!(x + w <= self.width && y + h <= self.height);
        let (n, row) = (self.channels, self.width as usize * self.channels);
        let data = (y..y + h).flat_map(|y| &self.data[y as usize * row + x as usize * n..][..w as usize * n]).copied().collect();
        Picture { width: w, height: h, channels: n, data }
    }

    /// Each pixel from the place `from` tells.
    fn rearranged(&self, width: u32, height: u32, from: impl Fn(usize, usize) -> (usize, usize)) -> Picture {
        fn run<const N: usize>(p: &Picture, w: usize, h: usize, from: impl Fn(usize, usize) -> (usize, usize)) -> Vec<u8> {
            let (src, stride) = (p.data.as_chunks::<N>().0, p.width as usize);
            let mut out = vec![0; p.data.len()];
            let to = out.as_chunks_mut::<N>().0;
            // In squares, so that turning by 90° does not jump about in memory.
            for top in (0..h).step_by(32) {
                for left in (0..w).step_by(32) {
                    for y in top..h.min(top + 32) {
                        for x in left..w.min(left + 32) {
                            let (sx, sy) = from(x, y);
                            to[y * w + x] = src[sy * stride + sx];
                        }
                    }
                }
            }
            out
        }
        let (w, h) = (width as usize, height as usize);
        let data = match self.channels {
            1 => run::<1>(self, w, h, from),
            2 => run::<2>(self, w, h, from),
            3 => run::<3>(self, w, h, from),
            _ => run::<4>(self, w, h, from),
        };
        Picture { width, height, channels: self.channels, data }
    }

    /// Left and right swapped.
    pub fn mirrored(&self) -> Picture {
        let w = self.width as usize;
        self.rearranged(self.width, self.height, |x, y| (w - 1 - x, y))
    }

    /// Turned right by as many times 90°.
    pub fn turned(&self, quarters: u8) -> Picture {
        let (w, h) = (self.width as usize, self.height as usize);
        match quarters & 3 {
            0 => self.clone(),
            1 => self.rearranged(self.height, self.width, |x, y| (y, h - 1 - x)),
            2 => self.rearranged(self.width, self.height, |x, y| (w - 1 - x, h - 1 - y)),
            _ => self.rearranged(self.height, self.width, |x, y| (w - 1 - y, x)),
        }
    }

    /// Stood upright, by `Info::orientation`.
    pub fn upright(self, orientation: u8) -> Picture {
        match orientation {
            2 => self.mirrored(),
            3 => self.turned(2),
            4 => self.mirrored().turned(2),
            5 => self.mirrored().turned(3),
            6 => self.turned(1),
            7 => self.mirrored().turned(1),
            8 => self.turned(3),
            _ => self,
        }
    }

    /// Resized to fill exactly this size.
    pub fn resized(&self, width: u32, height: u32, filter: Filter) -> Picture {
        resize::resize(self, width, height, filter)
    }

    /// Resized to fit into this size, its shape kept.
    pub fn fitted(&self, width: u32, height: u32, filter: Filter) -> Picture {
        let (w, h) = self.fit(width, height);
        self.resized(w, h, filter)
    }

    /// `fitted` at once, good enough to look at.
    pub fn thumbnail(&self, width: u32, height: u32) -> Picture {
        let (w, h) = self.fit(width, height);
        if w > self.width || h > self.height { self.resized(w, h, Filter::Triangle) } else { resize::averaged(self, w, h) }
    }

    fn fit(&self, width: u32, height: u32) -> (u32, u32) {
        let (w, h) = (f64::from(self.width), f64::from(self.height));
        let k = (f64::from(width) / w).min(f64::from(height) / h);
        (((w * k).round() as u32).max(1), ((h * k).round() as u32).max(1))
    }
}

/// 16 bits to 8, rounded.
fn high(v: u16) -> u8 {
    ((u32::from(v) + 128) / 257) as u8
}

/// `a` times `b` of 255, rounded.
#[inline(always)]
fn share(a: u8, b: u8) -> u8 {
    let v = u32::from(a) * u32::from(b) + 128;
    ((v + (v >> 8)) >> 8) as u8
}

/// A row of colour widened to twice as many pixels, between two rows: three quarters the near
/// one and one quarter the far one, both ways. `up` is added before the last four bits go, for
/// the pixels that lie to the left of theirs and to the right.
fn doubled(near: &[u8], far: &[u8], up: (u16, u16), out: &mut [u8]) {
    let sum = |i: usize| u16::from(near[i]) * 3 + u16::from(far[i]);
    // The ends have no neighbour: they count as their own.
    out[0] = ((sum(0) * 4 + up.0) >> 4) as u8;
    let (mids, tail) = out[1..].as_chunks_mut::<2>();
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the processor has it.
    let done = if std::arch::is_x86_feature_detected!("avx2") { unsafe { avx2::doubled(near, far, up, mids) } } else { 0 };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    for (i, o) in mids.iter_mut().enumerate().skip(done) {
        let (a, b) = (sum(i), sum(i + 1));
        *o = [((a * 3 + b + up.1) >> 4) as u8, ((b * 3 + a + up.0) >> 4) as u8];
    }
    if let [o] = tail {
        *o = ((sum(mids.len()) * 4 + up.1) >> 4) as u8;
    }
}

/// Numbers from bytes that may end too early.
#[derive(Clone, Copy)]
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or(CUT)?;
        self.0 = b;
        Ok(a)
    }

    fn array<const N: usize>(&mut self) -> Res<[u8; N]> {
        let (a, b) = self.0.split_first_chunk().ok_or(CUT)?;
        self.0 = b;
        Ok(*a)
    }

    fn u8(&mut self) -> Res<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn le16(&mut self) -> Res<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn le24(&mut self) -> Res<u32> {
        self.array().map(|[a, b, c]| u32::from_le_bytes([a, b, c, 0]))
    }

    fn le32(&mut self) -> Res<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn be16(&mut self) -> Res<u16> {
        self.array().map(u16::from_be_bytes)
    }

    fn be32(&mut self) -> Res<u32> {
        self.array().map(u32::from_be_bytes)
    }
}

#[cfg(test)]
mod tests;
