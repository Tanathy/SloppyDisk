use super::raw::{be32, be64, le32, le64, set};
use super::*;
use crate::block::Mem;
use std::path::PathBuf;

/// A folder of its own in the temp folder, gone at the end.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("sc_vdisk_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The same numbers every time.
struct Dice(u64);

impl Dice {
    fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below
    }
}

fn all(d: &mut dyn Disk) -> Vec<u8> {
    let mut b = vec![0xEE; d.size() as usize];
    d.read(0, &mut b).unwrap();
    b
}

fn refused(path: &Path, write: bool) -> Option<Why> {
    match open(path, write) {
        Ok(_) => None,
        Err(e) => Some(why(&e).unwrap_or_else(|| panic!("{e}"))),
    }
}

/// Writes of any size and place, some of zeros, read back as from memory: at once, after a flush in the
/// middle, and from the file opened again.
#[test]
fn every_format_keeps_what_is_written() {
    let dir = Dir::new("roundtrip");
    let mut dice = Dice(0x5EED_1234_ABCD);
    for format in Format::ALL {
        for dynamic in [false, true] {
            for sector in [512u32, 4096].into_iter().filter(|&s| format.supports_sector(s)) {
                // Not a whole number of blocks in any of the formats.
                let size = (9 << 20) + 5 * 4096;
                let path = dir.at(&format!("{format:?}-{dynamic}-{sector}.{}", format.extension()));
                let mut m = Mem::new(size, sector);
                let mut d = create(&path, format, size, sector, dynamic).unwrap();
                assert_eq!((d.size(), d.sector()), (size, sector));
                assert!(all(&mut *d).iter().all(|&b| b == 0));
                for round in 0..3 {
                    for _ in 0..25 {
                        let s = sector as u64;
                        let longest = if dice.next(4) == 0 { 3 << 20 } else { 64 << 10 };
                        let len = (dice.next(longest) / s + 1) * s;
                        let at = dice.next((size - len) / s + 1) * s;
                        let v = if dice.next(4) == 0 { 0 } else { dice.next(255) as u8 + 1 };
                        let data: Vec<u8> = (0..len).map(|i| if v == 0 { 0 } else { v ^ (i / 512) as u8 }).collect();
                        m.write(at, &data).unwrap();
                        d.write(at, &data).unwrap();
                    }
                    assert!(all(&mut *d) == m.data, "{format:?} {dynamic} {sector}: round {round}");
                    if round == 0 {
                        d.flush().unwrap();
                    } else {
                        // Opened again, the last time without a flush: closing does it.
                        if round == 1 {
                            d.flush().unwrap();
                        }
                        drop(d);
                        d = open(&path, round == 1).unwrap();
                        assert_eq!((d.size(), d.sector()), (size, sector));
                        assert!(all(&mut *d) == m.data, "{format:?} {dynamic} {sector}: reopened {round}");
                    }
                }
                // Whatever is not told as stored is zeros.
                if dynamic {
                    let mut at = 0;
                    for r in d.stored().unwrap().into_iter().chain(std::iter::once(size..size)) {
                        assert!(m.data[at as usize..r.start as usize].iter().all(|&b| b == 0));
                        assert!(r.end <= size);
                        at = r.end;
                    }
                } else {
                    assert!(format == Format::Vhdx || d.stored().is_none());
                }
                assert_eq!(why(&d.write(0, &vec![1; sector as usize]).unwrap_err()), Some(Why::ReadOnly));
                assert!(d.read(1, &mut [0; 512]).is_err());
                assert!(d.read(size, &mut vec![0; sector as usize]).is_err());
            }
        }
    }
}

/// Zeros take no room, and the far end of the biggest disks is reached.
#[test]
fn dynamic_disks_grow_with_their_content() {
    let dir = Dir::new("sparse");
    for (format, size) in [(Format::Vhd, 2040u64 << 30), (Format::Vhdx, 64 << 40), (Format::Vmdk, 100 << 30)] {
        let path = dir.at(format.extension());
        let mut d = create(&path, format, size, 512, true).unwrap();
        d.flush().unwrap();
        let empty = std::fs::metadata(&path).unwrap().len();
        d.write(5 << 30, &vec![0; 8 << 20]).unwrap();
        d.flush().unwrap();
        assert_eq!(d.stored().unwrap(), []);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), empty, "{format:?}");
        d.write(size - 512, &[7; 512]).unwrap();
        d.flush().unwrap();
        let held = d.stored().unwrap();
        assert_eq!((held.len(), held[0].end), (1, size));
        let grown = std::fs::metadata(&path).unwrap().len() - empty;
        assert!(grown > 0 && grown <= (64 << 20) + (1 << 20), "{format:?}: {grown}");
        drop(d);
        let mut d = open(&path, false).unwrap();
        let mut b = [0; 1024];
        d.read(size - 1024, &mut b).unwrap();
        assert!(b[..512] == [0; 512] && b[512..] == [7; 512]);
    }
}

#[test]
fn create_refuses_what_a_format_cannot_hold_and_files_that_are_there() {
    let dir = Dir::new("create");
    let p = dir.at("a.vhd");
    for (format, size, sector, dynamic) in
        [(Format::Vhd, 1 << 20, 4096, true), (Format::Vmdk, 1 << 20, 4096, false), (Format::Vhd, (2040 << 30) + 512, 512, true), (Format::Vhdx, (64 << 40) + 512, 512, true), (Format::Vmdk, 2 << 40, 512, true), (Format::Vhdx, 0, 512, true), (Format::Vhdx, 1000, 512, true)]
    {
        assert_eq!(create(&p, format, size, sector, dynamic).err().and_then(|e| why(&e)), Some(Why::Size));
        assert!(!p.exists());
    }
    std::fs::write(&p, b"mine").unwrap();
    assert_eq!(create(&p, Format::Vhd, 1 << 20, 512, true).err().unwrap().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&p).unwrap(), b"mine");
    // The data file of a fixed VMDK is in the way: nothing of the new disk stays.
    std::fs::write(dir.at("b-flat.vmdk"), b"mine").unwrap();
    assert_eq!(create(&dir.at("b.vmdk"), Format::Vmdk, 1 << 20, 512, false).err().unwrap().kind(), io::ErrorKind::AlreadyExists);
    assert!(!dir.at("b.vmdk").exists());
    assert_eq!(std::fs::read(dir.at("b-flat.vmdk")).unwrap(), b"mine");
}

fn made(dir: &Dir, format: Format, dynamic: bool) -> (PathBuf, Vec<u8>) {
    let p = dir.at(&format!("made-{dynamic}.{}", format.extension()));
    let mut d = create(&p, format, 8 << 20, 512, dynamic).unwrap();
    d.write(0, &[1; 4096]).unwrap();
    d.write(6 << 20, &[2; 4096]).unwrap();
    d.flush().unwrap();
    drop(d);
    let b = std::fs::read(&p).unwrap();
    (p, b)
}

/// Cut short anywhere, or of a kind that needs more than this file: an error, not other data.
#[test]
fn damaged_and_unknown_files_are_refused() {
    let dir = Dir::new("refused");
    for format in Format::ALL {
        for dynamic in [false, true] {
            let (p, b) = made(&dir, format, dynamic);
            assert_eq!(refused(&p, true), None);
            // A fixed VMDK is its other file.
            let flat = dir.at("made-false-flat.vmdk");
            let (p, b) = if format == Format::Vmdk && !dynamic { (flat.clone(), std::fs::read(&flat).unwrap()) } else { (p, b) };
            let open_it = |p: &Path| if *p == flat { open(&dir.at("made-false.vmdk"), false) } else { open(p, false) };
            for cut in [b.len() - 512, b.len() / 2, 600] {
                if cut < b.len() {
                    std::fs::write(&p, &b[..cut]).unwrap();
                    let r = open_it(&p);
                    // The copy of the footer stands in for the one cut off.
                    let whole = format == Format::Vhd && dynamic && cut == b.len() - 512;
                    assert_eq!(r.is_ok(), whole, "{format:?} {dynamic} cut at {cut}");
                    if whole {
                        let mut d = r.unwrap();
                        assert!(all(&mut *d)[6 << 20..][..4096] == [2; 4096]);
                    }
                }
            }
        }
    }
    let p = dir.at("x");
    for (content, want) in [
        (vec![0; 4096], Why::Unknown),
        (Vec::new(), Why::Unknown),
        (b"COWD".repeat(200), Why::Variant),
        (0xCAFE_BABEu64.to_le_bytes().repeat(100), Why::Variant),
        (b"# Disk DescriptorFile\nparentCID=12345678\nRW 8 FLAT \"a\" 0\n".to_vec(), Why::Parent),
        (b"# Disk DescriptorFile\nRW 8 FLAT \"../a\" 0\n".to_vec(), Why::Outside),
        (b"# Disk DescriptorFile\nRW 8 FLAT \"\\\\.\\PhysicalDrive0\" 0\n".to_vec(), Why::Outside),
        (b"# Disk DescriptorFile\nRW 8 FLAT \"C:a\" 0\n".to_vec(), Why::Outside),
        (b"# Disk DescriptorFile\nRW 8 VMFSSPARSE \"a\"\n".to_vec(), Why::Variant),
        (b"# Disk DescriptorFile\nRW x FLAT \"a\" 0\n".to_vec(), Why::Damaged),
        (b"# Disk DescriptorFile\n".to_vec(), Why::Damaged),
    ] {
        std::fs::write(&p, &content).unwrap();
        assert_eq!(refused(&p, false), Some(want), "{}", String::from_utf8_lossy(&content[..content.len().min(80)]));
    }
    // Compressed grains.
    std::fs::remove_file(dir.at("made-true.vmdk")).unwrap();
    let (p, mut b) = made(&dir, Format::Vmdk, true);
    set(&mut b, 8, &(3u32 | 3 << 16).to_le_bytes());
    std::fs::write(&p, &b).unwrap();
    assert_eq!(refused(&p, false), Some(Why::Variant));
}

/// The sum of a VHD footer or header, put right after a change.
fn vhd_sum(b: &mut [u8], at: usize) {
    set(b, at, &[0; 4]);
    let s = !b.iter().fold(0u32, |s, &x| s + x as u32);
    set(b, at, &s.to_be_bytes());
}

#[test]
fn vhd_kinds_and_bitmaps() {
    let dir = Dir::new("vhd");
    let (p, b) = made(&dir, Format::Vhd, true);
    let last = b.len() - 512;
    let mut c = b.clone();
    set(&mut c[last..], 60, &4u32.to_be_bytes());
    vhd_sum(&mut c[last..], 64);
    std::fs::write(&p, &c).unwrap();
    assert_eq!(refused(&p, false), Some(Why::Parent));
    let mut c = b.clone();
    c[last + 84] = 1;
    vhd_sum(&mut c[last..], 64);
    std::fs::write(&p, &c).unwrap();
    assert_eq!((refused(&p, false), refused(&p, true)), (None, Some(Why::Suspended)));

    // Block 0 with only its first 8 sectors marked, as a system that fills it bit by bit leaves it.
    let at = be32(&b, 1536) as usize * 512;
    let mut c = b.clone();
    c[at + 1..at + 512].fill(0);
    std::fs::write(&p, &c).unwrap();
    let mut d = open(&p, true).unwrap();
    d.write(9 * 512, &[3; 512]).unwrap();
    d.flush().unwrap();
    drop(d);
    let after = std::fs::read(&p).unwrap();
    assert_eq!(after[at..at + 3], [0xFF, 0x40, 0]);
    let got = all(&mut *open(&p, false).unwrap());
    assert!(got[..4096] == [1; 4096] && got[4096..4608] == [0; 512] && got[4608..5120] == [3; 512]);
    // Content where the bitmap says there is none.
    let mut c = after;
    c[at + 512 + 20 * 512] = 9;
    std::fs::write(&p, &c).unwrap();
    let mut d = open(&p, false).unwrap();
    d.read(0, &mut [0; 512]).unwrap();
    assert_eq!(d.read(20 * 512, &mut [0; 512]).err().and_then(|e| why(&e)), Some(Why::Damaged));
}

fn crc32c(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, &x| (0..8).fold(c ^ x as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0x82F6_3B78 } else { c >> 1 }))
}

fn crc_seal(b: &mut [u8]) {
    set(b, 4, &[0; 4]);
    let s = crc32c(b);
    set(b, 4, &s.to_le_bytes());
}

/// One entry: a sector of data and a stretch of zeros.
fn log_entry(seq: u64, tail: u32, id: &[u8], data: (u64, &[u8]), zeros: (u64, u64), len: u64) -> Vec<u8> {
    let mut e = vec![0; 8192];
    set(&mut e, 0, b"loge");
    set(&mut e, 8, &8192u32.to_le_bytes());
    set(&mut e, 12, &tail.to_le_bytes());
    set(&mut e, 16, &seq.to_le_bytes());
    set(&mut e, 24, &2u32.to_le_bytes());
    set(&mut e, 32, id);
    set(&mut e, 48, &len.to_le_bytes());
    set(&mut e, 56, &len.to_le_bytes());
    set(&mut e, 64, b"zero");
    set(&mut e, 72, &zeros.1.to_le_bytes());
    set(&mut e, 80, &zeros.0.to_le_bytes());
    set(&mut e, 88, &seq.to_le_bytes());
    set(&mut e, 96, b"desc");
    set(&mut e, 100, &data.1[4092..]);
    set(&mut e, 104, &data.1[..8]);
    set(&mut e, 112, &data.0.to_le_bytes());
    set(&mut e, 120, &seq.to_le_bytes());
    set(&mut e, 4096, b"data");
    set(&mut e, 4100, &((seq >> 32) as u32).to_le_bytes());
    set(&mut e, 4104, &data.1[8..4092]);
    set(&mut e, 8188, &(seq as u32).to_le_bytes());
    crc_seal(&mut e);
    e
}

/// The table entry of block 6 is only in the log, in a run that goes over the end of the ring; an older run
/// is there too. Read: laid over the file, which stays as it is. Written: applied, and the log let go.
#[test]
fn vhdx_log_is_applied_first() {
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    let dir = Dir::new("log");
    let (p, b) = made(&dir, Format::Vhdx, true);
    let (table, block0) = (3usize << 20, le64(&b, 3 << 20) >> 20 << 20);
    let sector = b[table..table + 4096].to_vec();
    let mut c = b.clone();
    c[table..table + 4096].fill(0);
    let id = [9u8; 16];
    let (len, ring) = (b.len() as u64, 1usize << 20);
    let half = sector.iter().enumerate().map(|(i, &x)| if i < 8 { x } else { 0 }).collect::<Vec<_>>();
    // Seq 90 alone, not of the run; 100 at the last 4 KiB of the ring and its first, 101 behind it.
    let old = log_entry(90, 0x8000, &id, (table as u64, &half), (block0, 4096), len);
    let first = log_entry(100, 0xFF000, &id, (table as u64, &half), (block0 + 512 * 1024, 4096), len);
    let second = log_entry(101, 0xFF000, &id, (table as u64, &sector), (block0, 4096), len);
    set(&mut c, ring + 0x8000, &old);
    set(&mut c, ring + 0xFF000, &first[..4096]);
    set(&mut c, ring, &first[4096..]);
    set(&mut c, ring + 4096, &second);
    for at in [64 << 10, 128 << 10] {
        set(&mut c[at..at + 4096], 48, &id);
        crc_seal(&mut c[at..at + 4096]);
    }
    std::fs::write(&p, &c).unwrap();
    let check = |d: &mut dyn Disk| {
        let got = all(d);
        assert!(got[..4096] == [0; 4096] && got[6 << 20..][..4096] == [2; 4096]);
    };
    check(&mut *open(&p, false).unwrap());
    assert!(std::fs::read(&p).unwrap() == c);
    check(&mut *open(&p, true).unwrap());
    let after = std::fs::read(&p).unwrap();
    assert!(after[table..table + 4096] == sector);
    for at in [64 << 10, 128 << 10] {
        assert_eq!(after[at + 48..at + 64], [0; 16]);
    }
    check(&mut *open(&p, false).unwrap());

    // Its newest entry torn: the run before it is not complete without the header saying so.
    let mut t = c.clone();
    t[ring + 4096 + 5000] ^= 1;
    std::fs::write(&p, &t).unwrap();
    let mut d = open(&p, false).unwrap();
    let mut s = [0; 512];
    d.read(6 << 20, &mut s).unwrap();
    assert_eq!(s, [0; 512]);
    drop(d);
    // No entry whole.
    t[ring..2 * ring].fill(0);
    std::fs::write(&p, &t).unwrap();
    assert_eq!(refused(&p, false), Some(Why::Damaged));
    // Cut short since the log was written.
    let long = log_entry(5, 0, &id, (table as u64, &sector), (block0, 4096), len + (1 << 20));
    set(&mut t, ring, &long);
    std::fs::write(&p, &t).unwrap();
    assert_eq!(refused(&p, false), Some(Why::Damaged));
}

/// One header or region table broken: the other one is used.
#[test]
fn vhdx_copies_stand_in() {
    let dir = Dir::new("copies");
    let (p, b) = made(&dir, Format::Vhdx, true);
    for broken in [&[64usize][..], &[128], &[192], &[256], &[64, 192], &[64, 128], &[192, 256]] {
        let mut c = b.clone();
        broken.iter().for_each(|&k| c[(k << 10) + 100] ^= 1);
        std::fs::write(&p, &c).unwrap();
        let both = matches!(broken, [64, 128] | [192, 256]);
        assert_eq!(refused(&p, false).is_some(), both, "{broken:?}");
    }
    // Both headers whole and different after writing: the content has a new id.
    std::fs::write(&p, &b).unwrap();
    open(&p, true).unwrap().write(0, &[5; 512]).unwrap();
    let c = std::fs::read(&p).unwrap();
    assert_ne!(c[(64 << 10) + 32..][..16], b[(64 << 10) + 32..][..16]);
    assert_eq!(c[(64 << 10) + 32..][..16], c[(128 << 10) + 32..][..16]);
}

/// Several parts, sparse and flat, of which one starts inside its file.
#[test]
fn vmdk_of_parts() {
    let dir = Dir::new("parts");
    let mut s = create(&dir.at("d-s001.vmdk"), Format::Vmdk, 1 << 20, 512, true).unwrap();
    s.write(0, &[1; 512]).unwrap();
    drop(s);
    let mut flat = vec![0; (1 << 20) + 1024];
    flat[1024..1536].fill(2);
    std::fs::write(dir.at("d-f002.vmdk"), &flat).unwrap();
    let text = |third: &str| format!("# Disk DescriptorFile\r\nversion=1\r\nCID=0badf00d\r\nparentCID=ffffffff\r\ncreateType=\"custom\"\r\nRW 2048 SPARSE \"d-s001.vmdk\"\r\nRW 2048 FLAT \"d-f002.vmdk\" 2\r\n{third}");
    let p = dir.at("d.vmdk");
    std::fs::write(&p, text("RW 100 ZERO\r\n")).unwrap();
    let mut d = open(&p, false).unwrap();
    assert_eq!(d.size(), (2 << 20) + 100 * 512);
    assert_eq!(d.stored().unwrap(), [0..64 << 10, 1 << 20..2 << 20]);
    let b = all(&mut *d);
    assert!(b[..512] == [1; 512] && b[1 << 20..][..512] == [2; 512]);
    drop(d);
    assert_eq!(refused(&p, true), Some(Why::Variant));

    std::fs::write(&p, text("")).unwrap();
    let mut d = open(&p, true).unwrap();
    // Over the border of the two.
    d.write((1 << 20) - 512, &[4; 1024]).unwrap();
    d.flush().unwrap();
    drop(d);
    let b = all(&mut *open(&p, false).unwrap());
    assert!(b[(1 << 20) - 512..][..1024] == [4; 1024] && b[(1 << 20) + 512..].iter().all(|&x| x == 0));
    let t = std::fs::read_to_string(&p).unwrap();
    assert!(!t.contains("0badf00d") && t.len() == text("").len());
    std::fs::remove_file(dir.at("d-f002.vmdk")).unwrap();
    assert_eq!(open(&p, false).err().unwrap().kind(), io::ErrorKind::NotFound);
}

/// Both directories of a sparse VMDK lead to the same grains.
#[test]
fn vmdk_tables_are_kept_twice() {
    let dir = Dir::new("twice");
    let (_, b) = made(&dir, Format::Vmdk, true);
    let table = |at: usize| {
        let gd = le64(&b, at) as usize * 512;
        let gt = le32(&b, gd) as usize * 512;
        b[gt..gt + 2048].to_vec()
    };
    assert_eq!(table(48), table(56));
    assert_eq!(table(48).as_chunks::<4>().0.iter().filter(|e| **e != [0; 4]).count(), 2);
}

/// What every made image holds, for other programs to check.
fn pattern(size: u64) -> Vec<u8> {
    let mut b = vec![0; size as usize];
    for (at, len, v) in [(0u64, 70_000u64, 0x11u8), (1 << 20, 512, 0x22), ((5 << 20) - 512, 1024, 0x33), (20 << 20, 3 << 20, 0x44), (size - 4096, 4096, 0x55)] {
        for i in at..at + len.div_ceil(512) * 512 {
            b[i as usize] = v ^ (i / 512) as u8;
        }
    }
    b
}

/// By hand, `VDISK_OUT` a folder: images for other programs to open, and the raw disk they hold.
#[test]
#[ignore]
fn write_images() {
    let out = PathBuf::from(std::env::var_os("VDISK_OUT").expect("VDISK_OUT"));
    let size = (40 << 20) + 5 * 4096;
    let want = pattern(size);
    std::fs::write(out.join("want.raw"), &want).unwrap();
    for format in Format::ALL {
        for (dynamic, kind) in [(false, "fixed"), (true, "dynamic")] {
            for sector in [512u32, 4096].into_iter().filter(|&s| format.supports_sector(s)) {
                let mut d = create(&out.join(format!("{kind}-{sector}.{}", format.extension())), format, size, sector, dynamic).unwrap();
                for (i, c) in want.chunks(256 << 10).enumerate().rev() {
                    d.write(i as u64 * (256 << 10), c).unwrap();
                }
                d.flush().unwrap();
            }
        }
    }
}

/// By hand, `VDISK_IN` a folder: images of other programs that hold `want.raw`, read, then written and
/// left for them to check against `after.raw`.
#[test]
#[ignore]
fn read_images() {
    let dir = PathBuf::from(std::env::var_os("VDISK_IN").expect("VDISK_IN"));
    let mut want = std::fs::read(dir.join("want.raw")).unwrap();
    let images: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| Format::ALL.iter().any(|f| p.extension().is_some_and(|e| e == f.extension()))).collect();
    let mut seen = 0;
    let own = |p: &Path| !["-flat.vmdk", "-s001.vmdk", "-f001.vmdk"].iter().any(|e| p.to_str().unwrap().ends_with(e));
    let changes: [(usize, &[u8]); 3] = [(512, &[0x99; 1536]), (12 << 20, &[0x77; 200 << 10]), (20 << 20, &[0; 64 << 10])];
    for p in images.iter().filter(|p| own(p)) {
        let mut d = open(p, true).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let got = all(&mut *d);
        // The size can be rounded up.
        assert!(got.len() >= want.len() && got[..want.len()] == want && got[want.len()..].iter().all(|&b| b == 0), "{}", p.display());
        for (at, b) in changes {
            d.write(at as u64, b).unwrap();
        }
        d.flush().unwrap();
        seen += 1;
        println!("{}", p.display());
    }
    changes.iter().for_each(|(at, b)| want[*at..at + b.len()].copy_from_slice(b));
    std::fs::write(dir.join("after.raw"), want).unwrap();
    assert!(seen > 0);
}

#[test]
fn vhd_headers_are_as_told() {
    let dir = Dir::new("headers");
    let (_, b) = made(&dir, Format::Vhd, true);
    let foot = &b[b.len() - 512..];
    assert!(foot == &b[..512]);
    assert_eq!((be64(foot, 48), be32(foot, 60), be64(foot, 16)), (8 << 20, 3, 512));
    // 16384 sectors: 17 a track, 963 tracks, 4 heads, 240 cylinders.
    assert_eq!(foot[56..60], [0, 240, 4, 17]);
}
