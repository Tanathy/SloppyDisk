//! Virtual disk files as disks: VHD, VHDX and VMDK, read, created (fixed and dynamic) and written.
//!
//! What a format holds beyond that is refused with a `Why`, never read as something else: differencing
//! disks, compressed and split-log variants, files cut short.

mod raw;
mod sparse;
#[cfg(test)]
mod tests;
mod vhd;
mod vhdx;
mod vmdk;

use crate::block::Disk;
use raw::Raw;
use std::io;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Vhd,
    Vhdx,
    Vmdk,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Vhd, Format::Vhdx, Format::Vmdk];

    pub fn name(self) -> &'static str {
        match self {
            Format::Vhd => "VHD",
            Format::Vhdx => "VHDX",
            Format::Vmdk => "VMDK",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Vhd => "vhd",
            Format::Vhdx => "vhdx",
            Format::Vmdk => "vmdk",
        }
    }

    pub fn supports_sector(self, sector: u32) -> bool {
        sector == 512 || (sector == 4096 && self == Format::Vhdx)
    }

    /// The biggest disk `create` makes.
    pub fn max_size(self, dynamic: bool) -> u64 {
        match self {
            Format::Vhd => 2040 << 30,
            Format::Vhdx => 64 << 40,
            // Sparse: its tables count the file's sectors in 32 bits, and take room of their own.
            Format::Vmdk if dynamic => (2 << 40) - (1 << 30),
            Format::Vmdk => 62 << 40,
        }
    }
}

/// Why a virtual disk is refused; inside the `io::Error`, see `why`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// None of the three formats.
    Unknown,
    /// A differencing disk or snapshot: a part of it is in another file.
    Parent,
    /// A variant of the format that is not handled.
    Variant,
    /// Cut short, a wrong checksum, values that contradict each other.
    Damaged,
    /// A VMDK naming a part outside its own folder.
    Outside,
    /// Of a virtual machine that is suspended, not to be written.
    Suspended,
    /// Size or sector size the format cannot have.
    Size,
    /// Opened for reading.
    ReadOnly,
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Why::Unknown => "not a virtual disk",
            Why::Parent => "differencing disk",
            Why::Variant => "unsupported variant",
            Why::Damaged => "damaged virtual disk",
            Why::Outside => "part outside the folder",
            Why::Suspended => "virtual machine suspended",
            Why::Size => "unsupported size",
            Why::ReadOnly => "opened for reading",
        })
    }
}

impl std::error::Error for Why {}

impl From<Why> for io::Error {
    fn from(w: Why) -> io::Error {
        let kind = match w {
            Why::Unknown | Why::Damaged => io::ErrorKind::InvalidData,
            Why::Parent | Why::Variant | Why::Outside | Why::Suspended => io::ErrorKind::Unsupported,
            Why::Size => io::ErrorKind::InvalidInput,
            Why::ReadOnly => io::ErrorKind::PermissionDenied,
        };
        io::Error::new(kind, w)
    }
}

pub fn why(e: &io::Error) -> Option<Why> {
    e.get_ref()?.downcast_ref().copied()
}

/// The format is told by the content, not by the name.
pub fn open(path: &Path, write: bool) -> io::Result<Box<dyn Disk>> {
    let mut f = Raw::open(path, write)?;
    let head = f.read_up_to(0, 512)?;
    let tail = f.read_up_to(f.len().saturating_sub(512), 512)?;
    if head.starts_with(b"vhdxfile") {
        vhdx::open(f)
    } else if head.starts_with(b"KDMV") {
        vmdk::open_sparse(f)
    } else if vmdk::is_descriptor(&head) {
        vmdk::open_descriptor(f, path)
    } else if head.starts_with(b"conectix") || tail.starts_with(b"conectix") {
        vhd::open(f)
    } else if head.starts_with(b"COWD") || head.starts_with(&0xCAFE_BABEu64.to_le_bytes()) {
        Err(Why::Variant.into())
    } else {
        Err(Why::Unknown.into())
    }
}

/// Makes a new file; one that is there is not touched (`AlreadyExists`). A fixed VMDK is two files:
/// the one named, and `<name>-flat.vmdk` with the data. `size` in bytes, a multiple of `sector`.
pub fn create(path: &Path, format: Format, size: u64, sector: u32, dynamic: bool) -> io::Result<Box<dyn Disk>> {
    if !format.supports_sector(sector) || size == 0 || !size.is_multiple_of(sector as u64) || size > format.max_size(dynamic) {
        return Err(Why::Size.into());
    }
    if format == Format::Vmdk && !dynamic {
        return vmdk::create_flat(path, size);
    }
    let f = Raw::create(path)?;
    match format {
        Format::Vhd => vhd::create(f, size, dynamic),
        Format::Vhdx => vhdx::create(f, size, sector, dynamic),
        Format::Vmdk => vmdk::create_sparse(f, path, size),
    }
    .inspect_err(|_| {
        let _ = std::fs::remove_file(path);
    })
}

/// 16 random bytes, marked as a version 4 UUID in a GUID's byte order.
fn new_guid() -> [u8; 16] {
    let mut g = [0u8; 16];
    g[..8].copy_from_slice(&random().to_le_bytes());
    g[8..].copy_from_slice(&random().to_le_bytes());
    g[7] = g[7] & 0x0F | 0x40;
    g[8] = g[8] & 0x3F | 0x80;
    g
}

/// The standard library seeds its hash maps from the system's random source.
fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::hash::RandomState::new().build_hasher().finish()
}
