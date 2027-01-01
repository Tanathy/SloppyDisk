//! The columns the extensions can fill: what there is to choose from, their names, and
//! the search among them.

use crate::i18n::tr;
use sc_api::Field;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub struct Catalogue {
    pub fields: Vec<Field>,
    at: HashMap<String, usize>,
    words: Vec<Words>,
}

/// What a field is found by, folded.
struct Words {
    label: Vec<String>,
    key: Vec<String>,
    group: Vec<String>,
    len: usize,
}

/// (what it was read for, the list).
static LIST: Mutex<(u64, Option<Arc<Catalogue>>)> = Mutex::new((0, None));
/// Bumped when the language or the extensions change.
static WANTED: AtomicU64 = AtomicU64::new(1);
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The language or the set of extensions changed: the list is read again when next needed.
pub fn invalidate() {
    WANTED.fetch_add(1, Ordering::Relaxed);
}

/// The list and which reading it is; the previous one, or none, while a thread reads it.
pub fn get() -> (u64, Option<Arc<Catalogue>>) {
    let want = WANTED.load(Ordering::Relaxed);
    if ASKED.swap(want, Ordering::Relaxed) != want {
        std::thread::spawn(move || {
            let comment = Field { key: crate::comments::FIELD.into(), label: tr("comment").into(), group: tr("kc_files").into() };
            let c = Arc::new(Catalogue::new(std::iter::once(comment).chain(crate::plugin::enabled().flat_map(|p| p.fields())).collect()));
            let mut l = LIST.lock().unwrap_or_else(|e| e.into_inner());
            if l.0 < want {
                *l = (want, Some(c));
            }
            drop(l);
            crate::plugin::request_repaint();
        });
    }
    LIST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The name of a field; of one nobody knows (its extension is off), the end of its key.
pub fn label(key: &str) -> String {
    let known = get().1.and_then(|c| c.at.get(key).map(|&i| c.fields[i].label.clone()));
    known.unwrap_or_else(|| key.rsplit('.').next().unwrap_or(key).to_string())
}

impl Catalogue {
    fn new(mut fields: Vec<Field>) -> Self {
        let mut seen = std::collections::HashSet::new();
        // '|' separates the keys in the settings.
        fields.retain(|f| !f.key.contains('|') && seen.insert(f.key.clone()));
        let words = fields
            .iter()
            .map(|f| {
                let mut label = words(&f.label);
                label.push(label.concat());
                let last = f.key.rsplit('.').next().unwrap_or_default();
                let mut key = words(f.key.trim_start_matches("System.").trim_start_matches("md_"));
                key.push(fold(last));
                Words { len: f.label.chars().count(), label, key, group: words(&f.group) }
            })
            .collect();
        let at = fields.iter().enumerate().map(|(i, f)| (f.key.clone(), i)).collect();
        Catalogue { fields, at, words }
    }

    /// The fields that match every word of `query`, the best first.
    pub fn search(&self, query: &str) -> Vec<usize> {
        let q = words(query);
        let mut hits: Vec<(u32, usize, usize)> = (0..self.fields.len()).filter_map(|i| Some((self.words[i].score(&q)?, self.words[i].len, i))).collect();
        hits.sort_unstable();
        hits.into_iter().map(|h| h.2).collect()
    }
}

impl Words {
    fn score(&self, q: &[String]) -> Option<u32> {
        let best = |w: &str, list: &[String], cost: u32| list.iter().filter_map(|x| distance(w, x)).min().map(|d| d + cost);
        q.iter().map(|w| [best(w, &self.label, 0), best(w, &self.key, 4), best(w, &self.group, 6)].into_iter().flatten().min()).sum()
    }
}

/// How well a typed word matches a standard column's name; None: not at all.
pub fn matches(query: &str, label: &str) -> Option<u32> {
    let (q, l) = (words(query), words(label));
    q.iter().map(|w| l.iter().filter_map(|x| distance(w, x)).min()).sum()
}

/// Lowercase words without accents; "FNumber" and "frame_rate" are two each.
fn words(s: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut lower = false;
    for ch in s.chars() {
        if !ch.is_alphanumeric() || (ch.is_uppercase() && lower) {
            out.push(String::new());
        }
        lower = ch.is_lowercase();
        if ch.is_alphanumeric() {
            out.last_mut().unwrap().push_str(&fold(ch.encode_utf8(&mut [0; 4])));
        }
    }
    out.retain(|w| !w.is_empty());
    out
}

fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' | 'ă' | 'ą' | 'ã' | 'å' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'ď' | 'đ' => 'd',
            'é' | 'è' | 'ê' | 'ë' | 'ę' | 'ě' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ľ' | 'ĺ' | 'ł' => 'l',
            'ñ' | 'ń' | 'ň' => 'n',
            'ó' | 'ò' | 'ô' | 'ö' | 'ő' | 'õ' => 'o',
            'ŕ' | 'ř' => 'r',
            'ś' | 'š' | 'ș' | 'ş' => 's',
            'ť' | 'ț' | 'ţ' => 't',
            'ú' | 'ù' | 'û' | 'ü' | 'ű' | 'ů' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            c => c,
        })
        .collect()
}

/// 0: the same, 1: how it starts, 3: inside it; then ten for each edit (Levenshtein, two
/// swapped letters being one) from the word or its beginning, one edit allowed for four letters.
fn distance(q: &str, w: &str) -> Option<u32> {
    if let Some(at) = w.find(q) {
        return Some(if q.len() == w.len() { 0 } else if at == 0 { 1 } else { 3 });
    }
    let (q, w): (Vec<char>, Vec<char>) = (q.chars().collect(), w.chars().collect());
    let most = (q.len() / 4).min(3) as u32;
    if most == 0 || w.len() as u32 + most < q.len() as u32 {
        return None;
    }
    let mut rows = [Vec::new(), (0..=w.len() as u32).collect::<Vec<_>>(), Vec::new()];
    for i in 1..=q.len() {
        let mut row = vec![i as u32];
        for j in 1..=w.len() {
            let mut d = (rows[1][j] + 1).min(row[j - 1] + 1).min(rows[1][j - 1] + u32::from(q[i - 1] != w[j - 1]));
            if i > 1 && j > 1 && q[i - 1] == w[j - 2] && q[i - 2] == w[j - 1] {
                d = d.min(rows[0][j - 2] + 1);
            }
            row.push(d);
        }
        rows[2] = row;
        rows.rotate_left(1);
    }
    let (whole, start) = (*rows[1].last()?, *rows[1].iter().min()?);
    (start <= most).then_some(start * 10 + u32::from(whole != start))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Catalogue {
        let f = |key: &str, label: &str, group: &str| Field { key: key.into(), label: label.into(), group: group.into() };
        Catalogue::new(vec![
            f("System.Image.HorizontalResolution", "Vízszintes felbontás", "Kép"),
            f("md_dimensions", "Felbontás", "Kép"),
            f("System.Photo.FNumber", "F-stop", "Fotó"),
            f("md_exposure", "Expozíció", "Fotó"),
            f("System.Photo.ExposureBias", "Expozíciókorrekció", "Fotó"),
            f("md_sig", "Aláírás", "Program"),
            f("md_signer", "Aláíró", "Program"),
            f("md_signer", "Twice", "Program"),
            f("System.Video.FrameRate", "Frame rate", "Videó"),
        ])
    }

    #[test]
    fn best_match_first() {
        let c = list();
        let find = |q: &str| c.search(q).into_iter().map(|i| c.fields[i].label.as_str()).collect::<Vec<_>>();
        assert_eq!(c.fields.len(), 8, "one key, one column");
        assert_eq!(find("felbontas"), ["Felbontás", "Vízszintes felbontás"]);
        assert_eq!(find("FELBONTÁS viz"), ["Vízszintes felbontás"]);
        // Mistyped: a letter missing, two swapped, one wrong.
        for q in ["felbotás", "fleбontás".replace('б', "b").as_str(), "felbantás"] {
            assert_eq!(find(q)[0], "Felbontás", "{q}");
        }
        assert_eq!(find("expozicio"), ["Expozíció", "Expozíciókorrekció"]);
        assert_eq!(find("framerate"), ["Frame rate"]);
        assert_eq!(find("fnumber"), ["F-stop"], "by its key");
        assert_eq!(find("alair"), ["Aláíró", "Aláírás"]);
        assert_eq!(find("program").len(), 2, "by its group");
        assert!(find("xyzzy").is_empty());
        assert!(find("zz").is_empty(), "short words need a real match");
    }
}
