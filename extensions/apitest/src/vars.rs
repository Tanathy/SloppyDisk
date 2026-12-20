//! `{{name}}` substitution. Lookup order, narrowest first (like Postman):
//! iteration data, environment, collection, global. `{{$name}}` are dynamic values.

use crate::model::{enabled, Kv};
use std::collections::HashMap;

#[derive(Default, Clone)]
pub struct Vars {
    /// Narrowest first.
    layers: Vec<HashMap<String, String>>,
}

impl Vars {
    pub fn new(layers: &[&[Kv]]) -> Vars {
        Vars { layers: layers.iter().map(|l| enabled(l).map(|k| (k.key.trim().to_string(), k.value.clone())).collect()).collect() }
    }

    /// Iteration data from the runner goes in front of everything.
    pub fn with_data(mut self, data: &HashMap<String, String>) -> Vars {
        self.layers.insert(0, data.clone());
        self
    }

    pub fn get(&self, k: &str) -> Option<&str> {
        self.layers.iter().find_map(|l| l.get(k)).map(String::as_str)
    }

    /// Replaces every `{{…}}`; unknown names stay as they are, so they show up in the
    /// result. Values may hold variables too (up to a small depth, against loops).
    pub fn apply(&self, s: &str) -> String {
        let mut cur = s.to_string();
        for _ in 0..5 {
            let next = self.once(&cur);
            if next == cur {
                break;
            }
            cur = next;
        }
        cur
    }

    fn once(&self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(i) = rest.find("{{") {
            out.push_str(&rest[..i]);
            let after = &rest[i + 2..];
            let Some(j) = after.find("}}") else {
                out.push_str(&rest[i..]);
                return out;
            };
            let name = after[..j].trim();
            match name.strip_prefix('$').and_then(dynamic).or_else(|| self.get(name).map(str::to_string)) {
                Some(v) => out.push_str(&v),
                None => {
                    out.push_str("{{");
                    out.push_str(&after[..j]);
                    out.push_str("}}");
                }
            }
            rest = &after[j + 2..];
        }
        out.push_str(rest);
        out
    }

    /// Names used in `s` that have no value (shown as a warning before sending).
    pub fn missing(&self, s: &str) -> Vec<String> {
        let mut v = Vec::new();
        let applied = self.apply(s);
        let mut rest = applied.as_str();
        while let Some(i) = rest.find("{{") {
            let after = &rest[i + 2..];
            let Some(j) = after.find("}}") else { break };
            let n = after[..j].trim().to_string();
            if !v.contains(&n) {
                v.push(n);
            }
            rest = &after[j + 2..];
        }
        v
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    sc_vault::random::<N>().unwrap_or_else(|_| {
        // No OS randomness: time-based bytes are still fine for test data.
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let mut b = [0u8; N];
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 16) * 8)) as u8 ^ i as u8;
        }
        b
    })
}

fn rand_u64() -> u64 {
    u64::from_le_bytes(random_bytes::<8>())
}

pub fn uuid() -> String {
    let mut b = random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = sc_vault::hex(&b);
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn pick<'a>(v: &[&'a str]) -> &'a str {
    v[(rand_u64() % v.len() as u64) as usize]
}

fn alnum(n: usize) -> String {
    const A: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    random_bytes::<32>().iter().take(n).map(|b| A[*b as usize % A.len()] as char).collect()
}

fn dynamic(name: &str) -> Option<String> {
    let first = ["Anna", "Bence", "Csilla", "Dávid", "Emma", "Ferenc", "Grace", "Henry", "Ivy", "Jack"];
    let last = ["Kovács", "Nagy", "Smith", "Brown", "Tóth", "Miller", "Szabó", "Wilson"];
    let words = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel"];
    Some(match name {
        "guid" | "randomUUID" => uuid(),
        "timestamp" => sc_api_time().0.to_string(),
        "isoTimestamp" => sc_api_time().1,
        "randomInt" => (rand_u64() % 1001).to_string(),
        "randomAlphaNumeric" => alnum(1),
        "randomBoolean" => rand_u64().is_multiple_of(2).to_string(),
        "randomFirstName" => pick(&first).into(),
        "randomLastName" => pick(&last).into(),
        "randomFullName" => format!("{} {}", pick(&first), pick(&last)),
        "randomEmail" => format!("{}@example.com", alnum(8)),
        "randomUserName" => format!("{}{}", pick(&words), rand_u64() % 1000),
        "randomIP" => {
            let b = random_bytes::<4>();
            format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
        }
        "randomColor" => pick(&["red", "green", "blue", "yellow", "purple", "orange"]).into(),
        "randomWord" => pick(&words).into(),
        "randomPassword" => alnum(15),
        _ => return None,
    })
}

/// (unix seconds, ISO-8601 UTC with milliseconds).
pub fn sc_api_time() -> (u64, String) {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let s = d.as_secs();
    let (days, rem) = (s / 86400, s % 86400);
    let (y, m, dd) = civil(days as i64);
    (s, format!("{y:04}-{m:02}-{dd:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3600, rem / 60 % 60, rem % 60, d.subsec_millis()))
}

/// Days since 1970-01-01 → (year, month, day). (Howard Hinnant's algorithm.)
pub fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitution() {
        let env = [Kv::new("host", "{{base}}.example.com"), Kv::new("id", "7")];
        let glob = [Kv::new("id", "1"), Kv::new("base", "api")];
        let v = Vars::new(&[&env, &glob]);
        assert_eq!(v.apply("https://{{host}}/u/{{ id }}?x={{nope}}"), "https://api.example.com/u/7?x={{nope}}");
        assert_eq!(v.missing("{{nope}} {{id}} {{nope}}"), vec!["nope".to_string()]);
        let loopy = [Kv::new("a", "{{a}}")];
        assert_eq!(Vars::new(&[&loopy]).apply("{{a}}"), "{{a}}");
        assert_eq!(v.apply("{{$guid}}").len(), 36);
        assert!(v.apply("{{$isoTimestamp}}").ends_with('Z'));
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19723), (2024, 1, 1));
    }
}
