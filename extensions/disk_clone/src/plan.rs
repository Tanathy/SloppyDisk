//! Where the partitions go on the target.

use crate::table::{Table, ALIGN};

/// Bytes missing on the target.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct TooSmall(pub u64);

const SMALL: u64 = 32 << 20;

/// The table for a target of `size` bytes: partition `i` gets `lens[i]` bytes (at least), and
/// `grow` what is left over. Each stays at its place where it can, else it moves to the next
/// free whole megabyte.
pub fn layout(t: &Table, lens: &[u64], size: u64, sector: u32, physical: u32, grow: Option<usize>) -> Result<Table, TooSmall> {
    let (first, end) = t.room(size, sector);
    // `unit`: what a start must be a multiple of to stay; None: none stays.
    let place = |unit: Option<u32>| {
        let (mut out, mut free) = (t.clone(), first);
        for (p, len) in out.parts.iter_mut().zip(lens) {
            let from = free + if p.logical() { sector as u64 } else { 0 };
            // Small ones (reserved, boot) are written once: their alignment is not worth moving the rest.
            let unit = unit.map(|u| if p.len < SMALL { sector } else { u });
            let stays = p.start >= from && unit.is_some_and(|u| p.start.is_multiple_of(u as u64));
            if !stays {
                p.start = from.next_multiple_of(ALIGN);
            }
            p.len = len.next_multiple_of(sector as u64);
            free = p.end();
        }
        (out, free)
    };
    // Aligned if there is room for it, else where they were, else one after the other.
    let ways = [Some(physical.max(sector)), Some(sector), None].map(place);
    let least = ways.iter().map(|w| w.1).min().unwrap_or(0);
    let Some((mut out, last)) = ways.into_iter().find(|w| w.1 <= end) else { return Err(TooSmall(least - end)) };
    if let Some(g) = grow.filter(|g| *g < out.parts.len()) {
        // By whole megabytes, so that those after it keep their alignment.
        let more = (end - last) / ALIGN * ALIGN;
        out.parts[g].len += more;
        out.parts[g + 1..].iter_mut().for_each(|p| p.start += more);
    }
    Ok(out)
}

/// Lengths that fit the target, no partition below its `least`: those with most to give give
/// first, so as few as possible are shrunk. Err: even the least does not fit.
pub fn shrink(t: &Table, least: &[u64], size: u64, sector: u32, physical: u32) -> Result<Vec<u64>, TooSmall> {
    let mut lens: Vec<u64> = t.parts.iter().map(|p| p.len).collect();
    let mut order: Vec<usize> = (0..lens.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(lens[i].saturating_sub(least[i])));
    let mut missing = match layout(t, &lens, size, sector, physical, None) {
        Ok(_) => return Ok(lens),
        Err(m) => m,
    };
    for i in order {
        let give = missing.0.next_multiple_of(ALIGN).min(lens[i].saturating_sub(least[i]) / ALIGN * ALIGN);
        lens[i] -= give;
        match layout(t, &lens, size, sector, physical, None) {
            Ok(_) => return Ok(lens),
            Err(m) => missing = m,
        }
    }
    Err(missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::tests::{gpt_table, mbr_table, MB};

    fn places(t: &Table) -> Vec<(u64, u64)> {
        t.parts.iter().map(|p| (p.start / MB, p.len / MB)).collect()
    }

    fn lens(t: &Table) -> Vec<u64> {
        t.parts.iter().map(|p| p.len).collect()
    }

    #[test]
    fn an_unaligned_start_stays_where_it_must() {
        let s = 34 * 512;
        // A small one moves nothing; a large one only gives way where there is room.
        let small = gpt_table(&[(s, 16 * MB - s), (16 * MB, 47 * MB)]);
        assert_eq!(layout(&small, &lens(&small), 64 * MB, 512, 4096, None).unwrap().parts, small.parts);
        let large = gpt_table(&[(s, 63 * MB)]);
        assert_eq!(layout(&large, &lens(&large), 65 * MB, 512, 4096, None).unwrap().parts[0].start, MB);
        assert_eq!(layout(&large, &lens(&large), 63 * MB + 2 * s, 512, 4096, None).unwrap().parts[0].start, s);
    }

    #[test]
    fn a_larger_target() {
        let t = gpt_table(&[(MB, 2 * MB), (3 * MB, 10 * MB), (14 * MB, MB)]);
        let go = |grow| layout(&t, &lens(&t), 32 * MB, 512, 4096, grow).unwrap();
        assert_eq!(go(None), t, "all stay");
        assert_eq!(places(&go(Some(1))), [(1, 2), (3, 26), (30, 1)], "the last one moves on");
        assert_eq!(places(&go(Some(2))), [(1, 2), (3, 10), (14, 17)]);
        go(Some(1)).check(32 * MB, 512).unwrap();
    }

    #[test]
    fn a_smaller_target() {
        let t = gpt_table(&[(MB, 2 * MB), (10 * MB, 10 * MB), (30 * MB, MB)]);
        // The gaps alone make room.
        assert_eq!(places(&layout(&t, &lens(&t), 15 * MB, 512, 512, None).unwrap()), [(1, 2), (3, 10), (13, 1)]);
        assert_eq!(layout(&t, &lens(&t), 12 * MB, 512, 512, None).unwrap_err().0.next_multiple_of(MB), 3 * MB);
        let l = shrink(&t, &[2 * MB, 4 * MB, MB], 12 * MB, 512, 512).unwrap();
        assert_eq!(l, [2 * MB, 7 * MB, MB]);
        layout(&t, &l, 12 * MB, 512, 512, None).unwrap().check(12 * MB, 512).unwrap();
        assert!(shrink(&t, &[2 * MB, 8 * MB, MB], 12 * MB, 512, 512).is_err());
    }

    #[test]
    fn other_sectors_and_logical_partitions() {
        // Started at sector 63 long ago: moved where the target's sectors are larger.
        let t = mbr_table(&[(63 * 512, 34 * MB + 512, false), (36 * MB, MB, true), (38 * MB, MB, true)]);
        assert_eq!(layout(&t, &lens(&t), 48 * MB, 512, 512, None).unwrap(), t);
        for (sector, physical) in [(512, 4096), (4096, 4096)] {
            let l = layout(&t, &lens(&t), 48 * MB, sector, physical, Some(2)).unwrap();
            assert_eq!(l.parts[0].start, MB);
            assert!(l.parts.iter().zip(&t.parts).all(|(a, b)| a.len >= b.len && a.start.is_multiple_of(4096)));
            l.check(48 * MB, sector).unwrap();
        }
    }
}
