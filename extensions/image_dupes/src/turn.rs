//! The eight ways a picture can be turned and mirrored.

use sc_base::image::Picture;

/// First mirrored left to right (bit 2), then turned right by 90° as many times as the low
/// two bits say.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Turn(pub u8);

impl Turn {
    pub const NONE: Turn = Turn(0);

    pub fn all() -> impl Iterator<Item = Turn> {
        (0..8).map(Turn)
    }

    fn mirrored(self) -> bool {
        self.0 & 4 != 0
    }

    fn quarters(self) -> u8 {
        self.0 & 3
    }

    /// This one, then `next`.
    pub fn then(self, next: Turn) -> Turn {
        // Mirroring after a turn is mirroring first and turning the other way.
        let q = if next.mirrored() { 4 - self.quarters() } else { self.quarters() };
        Turn(((self.0 ^ next.0) & 4) | ((q + next.quarters()) & 3))
    }

    pub fn inverse(self) -> Turn {
        Turn::all().find(|t| self.then(*t) == Turn::NONE).unwrap_or_default()
    }

    /// Where a point (0..1) of the picture gets.
    pub fn point(self, (mut x, mut y): (f32, f32)) -> (f32, f32) {
        if self.mirrored() {
            x = 1.0 - x;
        }
        for _ in 0..self.quarters() {
            (x, y) = (1.0 - y, x);
        }
        (x, y)
    }

    /// The same for a region (left, top, right, bottom).
    pub fn region(self, r: [f32; 4]) -> [f32; 4] {
        let ((ax, ay), (bx, by)) = (self.point((r[0], r[1])), self.point((r[2], r[3])));
        [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
    }

    pub fn image(self, img: Picture) -> Picture {
        let img = if self.mirrored() { img.mirrored() } else { img };
        if self.quarters() == 0 { img } else { img.turned(self.quarters()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_follow_each_other_as_on_a_picture() {
        let img = Picture::from_fn(3, 2, |x, y| [(y * 3 + x) as u8, 0, 0]);
        for a in Turn::all() {
            assert_eq!(a.then(a.inverse()), Turn::NONE);
            assert_eq!(a.inverse().then(a), Turn::NONE);
            for b in Turn::all() {
                assert_eq!(b.image(a.image(img.clone())), a.then(b).image(img.clone()), "{a:?} then {b:?}");
            }
            // The pixel at a point is found where the point went.
            let t = a.image(img.clone());
            let (x, y) = a.point((0.5 / 3.0, 0.25));
            assert_eq!(t.get::<3>((x * t.width() as f32) as u32, (y * t.height() as f32) as u32)[0], 0, "{a:?}");
        }
    }
}
