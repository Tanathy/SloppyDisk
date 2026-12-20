//! Maker of a network card by its MAC prefix (IEEE MA-L, MA-M and MA-S blocks).
//! Table lines: `HEX<TAB>country<TAB>organization`, HEX = 6, 7 or 9 digits (24, 28 or
//! 36 bits). Built from Wireshark's `manuf` export of the IEEE registry merged with
//! github.com/Tanathy/OUI-lookup (countries, and blocks the export lacks).

use std::collections::HashMap;
use std::sync::OnceLock;

const BUILT_IN: &str = include_str!("vendors.txt");

pub struct Table {
    map: HashMap<String, (String, String)>,
}

impl Table {
    pub fn parse(text: &str) -> Table {
        let map = text
            .lines()
            .filter_map(|l| {
                let mut f = l.splitn(3, '\t');
                Some((f.next()?.to_string(), (f.next()?.to_string(), f.next()?.to_string())))
            })
            .collect();
        Table { map }
    }

    /// (organization, country); the longest matching block wins.
    pub fn find(&self, mac: &[u8; 6]) -> Option<(&str, &str)> {
        let hex: String = mac.iter().map(|b| format!("{b:02X}")).collect();
        [9, 7, 6].iter().find_map(|&n| self.map.get(&hex[..n])).map(|(cc, org)| (org.as_str(), cc.as_str()))
    }
}

pub fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| Table::parse(BUILT_IN))
}

/// Wireshark `manuf` + an older table → table text: countries come from `old`,
/// and its blocks the export lacks stay.
#[cfg(test)]
fn convert(manuf: &str, old: &Table) -> String {
    let mut rows: Vec<(String, String, String)> = Vec::new();
    for l in manuf.lines().filter(|l| !l.starts_with('#')) {
        let mut f = l.split('\t').map(str::trim);
        let (Some(prefix), Some(short)) = (f.next(), f.next()) else { continue };
        let org = f.next().filter(|s| !s.is_empty()).unwrap_or(short);
        let (addr, bits) = prefix.split_once('/').map(|(a, b)| (a, b.parse().unwrap_or(24))).unwrap_or((prefix, 24usize));
        let hex: String = addr.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_uppercase();
        let n = bits.div_ceil(4);
        if ![6, 7, 9].contains(&n) || hex.len() < n || org.is_empty() {
            continue;
        }
        let hex = hex[..n].to_string();
        let cc = if n == 6 { old.map.get(&hex).map(|v| v.0.clone()).unwrap_or_default() } else { String::new() };
        rows.push((hex, cc, org.to_string()));
    }
    let have: std::collections::HashSet<String> = rows.iter().map(|r| r.0.clone()).collect();
    rows.extend(old.map.iter().filter(|(k, _)| !have.contains(*k)).map(|(k, (c, o))| (k.clone(), c.clone(), o.clone())));
    rows.sort();
    rows.dedup_by(|a, b| a.0 == b.0);
    rows.iter().map(|(h, c, o)| format!("{h}\t{c}\t{o}\n")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_block_wins_and_the_old_table_is_merged() {
        let old = Table::parse("001BC5\tUS\tOld name\nC0EAC3\tUS\tIEEE Registration Authority\n");
        let manuf = "# comment\n00:1B:C5\tIEEE\tIEEE Registration Authority\n00:1B:C5:00:00:00/36\tConverg\tConverging Systems Inc.\n00:1B:C6:00:00:00/28\tShort\t\n";
        let t = Table::parse(&convert(manuf, &old));
        assert_eq!(t.find(&[0x00, 0x1B, 0xC5, 0x00, 0x0F, 0x01]), Some(("Converging Systems Inc.", "")));
        assert_eq!(t.find(&[0x00, 0x1B, 0xC5, 0x10, 0, 0]), Some(("IEEE Registration Authority", "US")));
        assert_eq!(t.find(&[0x00, 0x1B, 0xC6, 0x0A, 0, 0]), Some(("Short", "")));
        assert_eq!(t.find(&[0xC0, 0xEA, 0xC3, 1, 2, 3]), Some(("IEEE Registration Authority", "US")));
        assert_eq!(t.find(&[0x12, 0x34, 0x56, 0, 0, 0]), None);
    }

    #[test]
    fn built_in_table_reads() {
        let t = table();
        assert!(t.map.len() > 50_000);
        assert_eq!(t.find(&[0x00, 0x00, 0x0C, 1, 2, 3]), Some(("Cisco Systems, Inc", "US")));
    }

    /// Rebuilds src/vendors.txt: `MANUF=<manuf file> OUI_JSON=<oui_macs.json>
    /// cargo test -p ext_netscan rebuild -- --ignored`.
    #[test]
    #[ignore]
    fn rebuild() {
        let (Some(m), Some(j)) = (std::env::var_os("MANUF"), std::env::var_os("OUI_JSON")) else { return };
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(j).unwrap()).unwrap();
        let (ccs, orgs) = (v["countries"].as_array().unwrap(), v["organizations"].as_array().unwrap());
        let old: String = v["ouis"]
            .as_object()
            .unwrap()
            .iter()
            .filter_map(|(k, e)| {
                let cc = ccs.get(e["cc"].as_u64()? as usize)?.as_str()?;
                let org = orgs.get(e["org"].as_u64()? as usize)?.as_str()?;
                Some(format!("{}\t{cc}\t{org}\n", k.to_uppercase()))
            })
            .collect();
        let text = convert(&std::fs::read_to_string(m).unwrap(), &Table::parse(&old));
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/vendors.txt"), text).unwrap();
    }
}
