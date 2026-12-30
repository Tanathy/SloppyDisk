use super::*;

macro_rules! samples {
    ($($name:literal, $w:literal, $h:literal, $channels:literal, $sum:literal;)*) => {
        &[$(($name, include_bytes!(concat!("samples/", $name)), ($w, $h, $channels), $sum)),*]
    };
}

type Sample = (&'static str, &'static [u8], (u32, u32, usize), u32);

/// Files of other programs and the CRC-32 of the pixels that two other readers agree on.
const SAMPLES: &[Sample] = samples![
    "alpha.bmp", 35, 19, 3, 0x524377fc;
    "alpha.png", 35, 19, 4, 0x82c84239;
    "alpha.webp", 35, 19, 4, 0xe0b0b835;
    "bits.tif", 35, 19, 3, 0x524377fc;
    "deep.png", 35, 19, 1, 0xf99da3d4;
    "deflate.tif", 35, 19, 4, 0x82c84239;
    "grey.jpg", 35, 19, 1, 0x36f2024f;
    "group3.tif", 35, 19, 1, 0x28fcf9a5;
    "group4.tif", 35, 19, 1, 0x28fcf9a5;
    "half.jpg", 35, 19, 3, 0x29422601;
    "icon.ico", 32, 32, 4, 0x7b2b67d6;
    "inks.jpg", 35, 19, 3, 0x7192a10f;
    "jpeg.tif", 35, 19, 3, 0xbbe0c5cf;
    "laced.gif", 35, 19, 4, 0x05aa5100;
    "lossless.webp", 35, 19, 4, 0x82c84239;
    "lossy.webp", 35, 19, 3, 0x32db05e8;
    "lzw.tif", 35, 19, 3, 0x524377fc;
    "packed.tga", 35, 19, 4, 0x82c84239;
    "palette.bmp", 35, 19, 3, 0x676c336a;
    "palette.png", 35, 19, 4, 0x917b007e;
    "palette.tga", 35, 19, 3, 0x676c336a;
    "plain.gif", 35, 19, 4, 0x05aa5100;
    "progressive.jpg", 35, 19, 3, 0x86f9b45d;
    "turned.jpg", 35, 19, 3, 0xef27a832;
    "two.bmp", 35, 19, 3, 0x508306ac;
];

fn read(name: &str) -> Res<Picture> {
    let s = SAMPLES.iter().find(|s| s.0 == name).unwrap();
    decode(s.1, Some(Path::new(name)), &Limits::default())
}

/// Numbers that look random.
fn noise(mut seed: u32) -> impl FnMut() -> u32 {
    move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    }
}

#[test]
fn files_of_others() {
    for (name, d, (w, h, channels), sum) in SAMPLES {
        let p = read(name).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((p.width(), p.height(), p.channels()), (*w, *h, *channels), "{name}");
        assert_eq!(crate::crc::hash(p.data()), *sum, "{name}");
        let i = info(d, Some(Path::new(name))).unwrap();
        assert_eq!((i.width, i.height, i.orientation), (*w, *h, if *name == "turned.jpg" { 6 } else { 1 }), "{name}");
    }
}

#[test]
fn the_content_tells_the_format() {
    for (name, d, ..) in SAMPLES {
        let known = Format::of(d, None).map(Format::name);
        let ending = match name.rsplit('.').next().unwrap() {
            "png" => Some("PNG"),
            "jpg" => Some("JPEG"),
            "gif" => Some("GIF"),
            "bmp" => Some("BMP"),
            "webp" => Some("WebP"),
            "ico" => Some("ICO"),
            "tif" => Some("TIFF"),
            _ => None,
        };
        assert_eq!(known, ending, "{name}");
    }
    assert_eq!(Format::of(b"some text", Some(Path::new("a.TGA"))), Some(Format::Tga));
    assert_eq!(Format::of(b"some text", Some(Path::new("a.png"))), None);
}

#[test]
fn damage_is_no_panic() {
    let mut rnd = noise(77);
    for (name, d, ..) in SAMPLES {
        let read = |d: &[u8]| {
            let _ = info(d, Some(Path::new(name)));
            if let Ok(p) = decode(d, Some(Path::new(name)), &Limits { bytes: 1 << 22, ..Limits::default() }) {
                assert_eq!(p.data().len(), p.width() as usize * p.height() as usize * p.channels());
            }
        };
        (0..d.len()).step_by(7).for_each(|n| read(&d[..n]));
        for _ in 0..300 {
            let mut d = d.to_vec();
            for _ in 0..=rnd() % 4 {
                let at = rnd() as usize % d.len();
                d[at] = rnd() as u8;
            }
            read(&d);
        }
    }
}

#[test]
fn limits_hold() {
    let d = SAMPLES.iter().find(|s| s.0 == "alpha.png").unwrap().1;
    let with = |side, bytes| decode(d, None, &Limits { side, bytes });
    assert!(with(35, 35 * 19 * 4).is_ok());
    assert_eq!(with(34, 1 << 20), Err(Error::TooLarge));
    assert_eq!(with(35, 35 * 19 * 4 - 1), Err(Error::TooLarge));
}

#[test]
fn png_comes_back() {
    let mut rnd = noise(5);
    for channels in 1..=4 {
        for (w, h) in [(1, 1), (3, 50), (64, 17)] {
            let p = Picture::new(w, h, channels, (0..w * h * channels as u32).map(|i| if i % 5 == 0 { rnd() as u8 } else { i as u8 }).collect());
            for level in [0, 1, 6, 9] {
                assert_eq!(decode(&png::encode(&p, level), None, &Limits::default()).unwrap(), p);
            }
        }
    }
}

#[test]
fn jpeg_comes_back_close() {
    let p = Picture::from_fn(61, 43, |x, y| [(x * 3) as u8, (y * 5) as u8, (x + y) as u8]);
    let off = |quality| {
        let q = decode(&jpeg::encode(&p, quality), None, &Limits::default()).unwrap();
        assert_eq!((q.width(), q.height(), q.channels()), (61, 43, 3));
        p.data().iter().zip(q.data()).map(|(a, b)| u64::from(a.abs_diff(*b))).sum::<u64>() as f64 / p.data().len() as f64
    };
    let (fine, rough) = (off(95), off(20));
    assert!(fine < 2.0 && rough < 12.0 && fine < rough, "{fine} {rough}");
    let grey = p.to_grey();
    assert_eq!(decode(&jpeg::encode(&grey, 90), None, &Limits::default()).unwrap().channels(), 1);
}

#[test]
fn standing_upright() {
    // Two pixels in the upper row, one below the first.
    let p = Picture::new(2, 2, 1, vec![1, 2, 3, 0]);
    let turned: Vec<_> = (1..=8).map(|o| p.clone().upright(o).into_data()).collect();
    let of = |d: [u8; 4]| d.to_vec();
    assert_eq!(turned, [[1, 2, 3, 0], [2, 1, 0, 3], [0, 3, 2, 1], [3, 0, 1, 2], [1, 3, 2, 0], [3, 1, 0, 2], [0, 2, 3, 1], [2, 0, 1, 3]].map(of));
    assert_eq!(read("turned.jpg").unwrap().upright(6).width(), 19);
}

#[test]
fn resizing() {
    let flat = Picture::from_fn(40, 30, |_, _| [9, 200, 77]);
    for f in [Filter::Triangle, Filter::Lanczos3] {
        assert!(flat.resized(7, 90, f).data().as_chunks::<3>().0.iter().all(|p| *p == [9, 200, 77]));
    }
    let steps = Picture::new(4, 1, 1, vec![0, 100, 100, 200]);
    assert_eq!(steps.resized(2, 1, Filter::Triangle).data(), [57, 143]);
    let sizes = |p: Picture| (p.width(), p.height());
    assert_eq!(sizes(flat.fitted(20, 20, Filter::Triangle)), (20, 15));
    assert_eq!(sizes(flat.thumbnail(80, 1000)), (80, 60));
    assert_eq!(Picture::new(4, 2, 1, vec![1, 3, 10, 20, 5, 7, 30, 41]).thumbnail(2, 1).data(), [4, 25]);
}

#[test]
fn parts_and_colours() {
    let p = Picture::from_fn(5, 4, |x, y| [x as u8, y as u8, 7, 200]);
    let c = p.crop(1, 2, 3, 2);
    assert_eq!((c.width(), c.height(), c.get::<4>(2, 1)), (3, 2, [3, 3, 7, 200]));
    assert_eq!(p.to_rgb().get::<3>(4, 0), [4, 0, 7]);
    let grey = |c: [u8; 3]| Picture::new(1, 1, 3, c.to_vec()).to_grey().data()[0];
    assert_eq!([[255; 3], [255, 0, 0], [0, 255, 0], [0, 0, 255], [0; 3]].map(grey), [255, 54, 182, 18, 0]);
}

/// What the processor does eight or sixteen at a time is the same as one by one.
#[cfg(target_arch = "x86_64")]
#[test]
fn both_ways_agree() {
    if !std::arch::is_x86_feature_detected!("avx2") {
        return;
    }
    let mut rnd = noise(31);
    for i in 0..4000 {
        // Small ones, as they are, and any.
        let c = std::array::from_fn(|k| if rnd() as usize % 64 < k { 0 } else { (rnd() as i16) >> (i % 13) });
        let q = std::array::from_fn(|_| (rnd() as u16) >> (i % 16));
        // SAFETY: asked above.
        assert_eq!(unsafe { avx2::block(&c, &q) }, jpeg::block(&c, &q));
    }
    let all: Vec<[u8; 3]> = (0..1 << 16).map(|i| [rnd() as u8, i as u8, (i >> 8) as u8]).collect();
    let part = |k: usize| all.iter().map(|p| p[k]).collect::<Vec<_>>();
    let mut out = vec![[0; 3]; all.len()];
    // SAFETY: asked above.
    assert_eq!(unsafe { avx2::rgb(&part(0), &part(1), &part(2), &mut out) }, all.len());
    all.iter().zip(&out).for_each(|(a, b)| assert_eq!(jpeg::rgb(a[0], a[1], a[2]), *b));

    let (near, far) = (&part(0)[..500], &part(0)[500..1000]);
    let mut out = vec![0; 1000];
    doubled(near, far, (8, 7), &mut out);
    let sum = |i: usize| u32::from(near[i]) * 3 + u32::from(far[i]);
    for i in 0..499 {
        assert_eq!(out[2 * i + 1..][..2], [((sum(i) * 3 + sum(i + 1) + 7) >> 4) as u8, ((sum(i + 1) * 3 + sum(i) + 8) >> 4) as u8]);
    }
}
