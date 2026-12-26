//! The pictures of disks and partitions: drawn for this view, filled, white; the colour comes
//! where they are painted.

use crate::device::Info;
use guirust::image::Image;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Nvme,
    Ssd,
    Hdd,
    Usb,
    Card,
    Image,
    Part,
}

impl Kind {
    #[cfg(test)]
    const ALL: [Kind; 7] = [Kind::Nvme, Kind::Ssd, Kind::Hdd, Kind::Usb, Kind::Card, Kind::Image, Kind::Part];

    /// By how a disk is connected, then by whether it has heads to move; None: a file.
    pub fn of(i: Option<&Info>) -> Kind {
        let Some(i) = i else { return Kind::Image };
        match i.bus {
            "NVMe" => Kind::Nvme,
            "USB" => Kind::Usb,
            "SD" | "MMC" => Kind::Card,
            "Virtual" => Kind::Image,
            _ if i.spins == Some(true) => Kind::Hdd,
            _ => Kind::Ssd,
        }
    }

    fn svg(self) -> &'static str {
        match self {
            Kind::Nvme => include_str!("icons/nvme.svg"),
            Kind::Ssd => include_str!("icons/ssd.svg"),
            Kind::Hdd => include_str!("icons/hdd.svg"),
            Kind::Usb => include_str!("icons/usb.svg"),
            Kind::Card => include_str!("icons/card.svg"),
            Kind::Image => include_str!("icons/image.svg"),
            Kind::Part => include_str!("icons/part.svg"),
        }
    }
}

#[derive(Default)]
pub struct Icons(RefCell<HashMap<(Kind, u32), Arc<Image>>>);

impl Icons {
    /// `px` pixels a side.
    pub fn get(&self, kind: Kind, px: u32) -> Arc<Image> {
        let make = || Arc::new(Image::from_svg(kind.svg().as_bytes(), px, px).unwrap_or_else(|_| Image::from_rgba(1, 1, &[0; 4])));
        self.0.borrow_mut().entry((kind, px)).or_insert_with(make).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(bus: &'static str, spins: Option<bool>) -> Info {
        Info { path: String::new(), model: String::new(), serial: String::new(), bus, size: 1, sector: 512, physical: 512, spins, read_only: false, system: false, vols: Vec::new() }
    }

    #[test]
    fn every_icon_is_drawn() {
        let icons = Icons::default();
        for kind in Kind::ALL {
            for px in [16, 20, 32] {
                let img = icons.get(kind, px);
                assert_eq!((img.w, img.h), (px as usize, px as usize), "{kind:?}");
                // Something of it is there, and it has holes: not a filled square.
                let lit = img.px.iter().filter(|p| p[3] > 127).count();
                assert!(lit > (px * px / 8) as usize && lit < (px * px * 7 / 8) as usize, "{kind:?} {px}: {lit}");
            }
        }
    }

    #[test]
    fn a_disk_gets_the_icon_of_its_kind() {
        let of = |bus, spins| Kind::of(Some(&disk(bus, spins)));
        assert_eq!([of("NVMe", Some(false)), of("SATA", Some(false)), of("SATA", Some(true)), of("SAS", None), of("USB", Some(true)), of("SD", None), of("MMC", None), of("Virtual", None)], [Kind::Nvme, Kind::Ssd, Kind::Hdd, Kind::Ssd, Kind::Usb, Kind::Card, Kind::Card, Kind::Image]);
        assert_eq!(Kind::of(None), Kind::Image);
    }
}
