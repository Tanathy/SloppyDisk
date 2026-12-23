//! Maker of a network card by its MAC prefix, from the public IEEE lists.
//!
//! `vendors.bin`, little endian: the number of 24, 28 and 36 bit blocks (u32 each),
//! their records, the makers. A record is a u64, `prefix << 24 | maker's offset`,
//! sorted within its length. A maker is its country (two letters or spaces), the
//! name's length (a byte) and the name in UTF-8. Offset 0 is an empty name: the
//! block is assigned, but the list names no maker.

const BUILT_IN: &[u8] = include_bytes!("vendors.bin");

/// Prefix bits, in the order of the file.
const BITS: [u32; 3] = [24, 28, 36];
const HEADER: usize = 4 * BITS.len();
const RECORD: usize = 8;
const OFFSET_BITS: u32 = 24;

/// (maker, country or ""); the longest assigned block decides.
pub fn find(mac: &[u8; 6]) -> Option<(&'static str, &'static str)> {
    find_in(BUILT_IN, mac)
}

fn count(table: &[u8], i: usize) -> usize {
    u32::from_le_bytes(table[i * 4..][..4].try_into().unwrap()) as usize
}

fn find_in<'a>(table: &'a [u8], mac: &[u8; 6]) -> Option<(&'a str, &'a str)> {
    let mac = mac.iter().fold(0u64, |a, &b| a << 8 | b as u64);
    let makers = HEADER + RECORD * (0..BITS.len()).map(|i| count(table, i)).sum::<usize>();
    let mut end = makers;
    for (i, bits) in BITS.iter().enumerate().rev() {
        let start = end - RECORD * count(table, i);
        let (records, _) = table[start..end].as_chunks::<RECORD>();
        if let Ok(r) = records.binary_search_by_key(&(mac >> (48 - bits)), |r| u64::from_le_bytes(*r) >> OFFSET_BITS) {
            let offset = u64::from_le_bytes(records[r]) & ((1 << OFFSET_BITS) - 1);
            let maker = &table[makers + offset as usize..];
            let text = |b| std::str::from_utf8(b).unwrap_or_default();
            let name = text(&maker[3..][..maker[2] as usize]);
            return (!name.is_empty()).then_some((name, text(&maker[..2]).trim_end()));
        }
        end = start;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};

    /// ISO 3166-1.
    const COUNTRIES: &str = "AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI BJ BL BM BN BO BQ BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV CW CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM FO FR GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML MM MN MO MP MQ MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RS RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN TO TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF WS YE YT ZA ZM ZW";

    /// The last country code of "street city state country postcode"; "" without one.
    fn country(address: &str) -> &str {
        let mut words: Vec<&str> = address.split_whitespace().collect();
        // A Dutch postcode ends in two letters of its own.
        if let [.., digits, letters] = words[..] {
            if digits.len() == 4 && digits.bytes().all(|b| b.is_ascii_digit()) && letters.len() == 2 {
                words.truncate(words.len() - 2);
            }
        }
        words.into_iter().rev().find(|w| COUNTRIES.split(' ').any(|c| c == *w)).unwrap_or_default()
    }

    /// Fields may be quoted, and then hold commas, line breaks and doubled quotes.
    fn csv(text: &str) -> Vec<Vec<String>> {
        let (mut rows, mut row, mut field, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' if quoted && chars.peek() == Some(&'"') => field.extend(chars.next()),
                '"' => quoted = !quoted,
                ',' if !quoted => row.push(std::mem::take(&mut field)),
                '\n' if !quoted => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                '\r' if !quoted => {}
                _ => field.push(c),
            }
        }
        if !row.is_empty() {
            row.push(field);
            rows.push(row);
        }
        rows
    }

    /// The IEEE lists → the table. Of a prefix listed twice the first row stays.
    fn build(lists: &[String]) -> Vec<u8> {
        let mut blocks: [BTreeMap<u64, (String, String)>; 3] = Default::default();
        for row in lists.iter().flat_map(|l| csv(l)) {
            let [_, prefix, name, address, ..] = &row[..] else { continue };
            let Some(i) = BITS.iter().position(|b| *b as usize == prefix.len() * 4) else { continue };
            let Ok(prefix) = u64::from_str_radix(prefix, 16) else { continue };
            let mut name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            // Private: withheld. The authority itself: the block is split into longer ones.
            if ["Private", "IEEE Registration Authority"].iter().any(|n| name.eq_ignore_ascii_case(n)) {
                name.clear();
            }
            name.truncate(name.floor_char_boundary(u8::MAX as usize));
            let cc = if name.is_empty() { "" } else { country(address) };
            blocks[i].entry(prefix).or_insert((name, cc.into()));
        }
        let mut makers = vec![b' ', b' ', 0];
        let mut at = HashMap::from([((String::new(), String::new()), 0)]);
        let mut out: Vec<u8> = blocks.iter().flat_map(|b| (b.len() as u32).to_le_bytes()).collect();
        for (prefix, maker) in blocks.into_iter().flatten() {
            let offset = *at.entry(maker).or_insert_with_key(|(name, cc)| {
                let o = makers.len() as u64;
                makers.extend(format!("{cc:2}").bytes());
                makers.push(name.len() as u8);
                makers.extend(name.bytes());
                o
            });
            out.extend((prefix << OFFSET_BITS | offset).to_le_bytes());
        }
        assert!(makers.len() < 1 << OFFSET_BITS);
        out.extend(makers);
        out
    }

    fn mac(s: &str) -> [u8; 6] {
        u64::from_str_radix(s, 16).unwrap().to_be_bytes()[2..].try_into().unwrap()
    }

    #[test]
    fn longest_block_decides() {
        let t = build(&[
            "Registry,Assignment,Organization Name,Organization Address\r\nMA-L,286FB9,\"Nokia  Bell, \"\"Ltd\"\"\",\"No.388 Road,\r\nShanghai  CN 201206 \"\r\nMA-L,286FB9,Second,x\r\nMA-L,741AE0,IEEE Registration Authority,445 Hoes Lane Piscataway NJ US 08554 \r\n".into(),
            "MA-M,741AE01,B\u{fc}hler AG,Street 1  \r\nMA-M,741AE09,Private,\r\n".into(),
            "MA-S,741AE0123,Inner,Amsterdam NL 1011 DK \r\n".into(),
        ]);
        let find = |s: &str| find_in(&t, &mac(s));
        assert_eq!(find("286fb9000001"), Some(("Nokia Bell, \"Ltd\"", "CN")));
        assert_eq!(find("741ae01fffff"), Some(("B\u{fc}hler AG", "")));
        assert_eq!(find("741ae0123456"), Some(("Inner", "NL")));
        assert_eq!(find("741ae0900000"), None, "private");
        assert_eq!(find("741ae0f00000"), None, "split block, part not assigned");
        assert_eq!(find("000000000000"), None);
        assert_eq!(find("ffffffffffff"), None);
    }

    #[test]
    fn built_in_table_reads() {
        assert_eq!(find(&mac("00000c010203")), Some(("Cisco Systems, Inc", "US")));
        assert_eq!(find(&mac("001bc5000f01")), Some(("Converging Systems Inc.", "US")));
        assert_eq!(find(&mac("0050c2f71001")), Some(("RF Code", "US")));
        let blocks: usize = (0..BITS.len()).map(|i| count(BUILT_IN, i)).sum();
        assert!(blocks > 55_000);
        // Every record leads to a maker that is whole.
        let mut start = HEADER;
        for (i, bits) in BITS.iter().enumerate() {
            let end = start + RECORD * count(BUILT_IN, i);
            for r in BUILT_IN[start..end].as_chunks::<RECORD>().0 {
                let first = (u64::from_le_bytes(*r) >> OFFSET_BITS) << (48 - bits);
                if let Some((name, cc)) = find(&first.to_be_bytes()[2..].try_into().unwrap()) {
                    assert!(!name.is_empty() && matches!(cc.len(), 0 | 2), "{first:012x}");
                }
            }
            start = end;
        }
    }

    /// Rebuilds src/vendors.bin from the folder with the four lists of
    /// https://standards-oui.ieee.org: oui/oui.csv, oui28/mam.csv, oui36/oui36.csv, iab/iab.csv.
    /// `IEEE=<folder> cargo test -p ext_netscan rebuild -- --ignored`
    #[test]
    #[ignore]
    fn rebuild() {
        let Some(dir) = std::env::var_os("IEEE").map(std::path::PathBuf::from) else { return };
        let lists = ["oui.csv", "mam.csv", "oui36.csv", "iab.csv"].map(|f| String::from_utf8_lossy(&std::fs::read(dir.join(f)).unwrap()).into_owned());
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/vendors.bin"), build(&lists)).unwrap();
    }
}
