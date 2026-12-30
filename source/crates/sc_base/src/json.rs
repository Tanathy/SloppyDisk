//! JSON (RFC 8259): a value tree, a strict reader, compact and indented output,
//! and reading and writing of plain structs. Objects keep the order of their
//! members, numbers keep the text they were written with.

use std::collections::{BTreeMap, HashMap};
use std::fmt::{self, Write};
use std::ops::{Index, IndexMut};

/// Arrays and objects inside each other; the reader recurses.
const MAX_DEPTH: usize = 512;

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Object),
}

/// A number as written: no digit is lost, `1.0` stays `1.0`.
#[derive(Clone, Debug, PartialEq)]
pub struct Number(Box<str>);

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Object(Vec<(String, Value)>);

static NULL: Value = Value::Null;

impl Object {
    pub fn get(&self, k: &str) -> Option<&Value> {
        self.0.iter().find(|m| m.0 == k).map(|m| &m.1)
    }
    /// Replaces the member in its place, or adds it at the end.
    pub fn insert(&mut self, k: String, v: Value) {
        match self.0.iter_mut().find(|m| m.0 == k) {
            Some(m) => m.1 = v,
            None => self.0.push((k, v)),
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }
}

impl IntoIterator for Object {
    type Item = (String, Value);
    type IntoIter = std::vec::IntoIter<(String, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// Of members with the same name the last one counts, in the place of the first.
impl FromIterator<(String, Value)> for Object {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(it: I) -> Object {
        let v: Vec<(String, Value)> = it.into_iter().collect();
        if v.len() <= 16 {
            let mut o = Object(Vec::with_capacity(v.len()));
            v.into_iter().for_each(|(k, v)| o.insert(k, v));
            return o;
        }
        let mut at: HashMap<&str, usize> = HashMap::with_capacity(v.len());
        let mut to = Vec::with_capacity(v.len());
        for (k, _) in &v {
            let n = at.len();
            to.push(*at.entry(k).or_insert(n));
        }
        let mut out: Vec<(String, Value)> = Vec::with_capacity(at.len());
        for (m, i) in v.into_iter().zip(to) {
            match out.get_mut(i) {
                Some(old) => *old = m,
                None => out.push(m),
            }
        }
        Object(out)
    }
}

impl Value {
    pub fn get(&self, k: &str) -> Option<&Value> {
        self.as_object()?.get(k)
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    /// The items of an array; of anything else none.
    pub fn list(&self) -> &[Value] {
        self.as_array().unwrap_or_default()
    }
    /// The text of a string; of anything else "".
    pub fn text(&self) -> &str {
        self.as_str().unwrap_or_default()
    }
    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }
    /// The number, if `T` holds it without loss (an integer type takes no `1.0`).
    fn number<T: std::str::FromStr>(&self) -> Option<T> {
        match self {
            Value::Number(n) => n.0.parse().ok(),
            _ => None,
        }
    }
    /// A whole number that is not negative.
    pub fn as_u64(&self) -> Option<u64> {
        self.number()
    }
    pub fn as_f64(&self) -> Option<f64> {
        self.number().filter(|n: &f64| n.is_finite())
    }
    /// Indented by two spaces, one member a line.
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        let _ = write(self, &mut out, Some(0));
        out
    }
}

/// A missing member, or one of something that is no object, is null.
impl Index<&str> for Value {
    type Output = Value;
    fn index(&self, k: &str) -> &Value {
        self.get(k).unwrap_or(&NULL)
    }
}

/// An item that is not there is null.
impl Index<usize> for Value {
    type Output = Value;
    fn index(&self, i: usize) -> &Value {
        self.list().get(i).unwrap_or(&NULL)
    }
}

/// Makes the member (and the object, from null) when it is not there. Panics on other values.
impl IndexMut<&str> for Value {
    fn index_mut(&mut self, k: &str) -> &mut Value {
        if self.is_null() {
            *self = Value::Object(Object::default());
        }
        let Value::Object(o) = self else { panic!("member {k:?} of a JSON value that is no object") };
        let i = o.0.iter().position(|m| m.0 == k).unwrap_or_else(|| {
            o.0.push((k.to_string(), Value::Null));
            o.0.len() - 1
        });
        &mut o.0[i].1
    }
}

// ---- Writing ----

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write(self, f, None)
    }
}

fn write(v: &Value, out: &mut impl Write, indent: Option<usize>) -> fmt::Result {
    let line = |out: &mut dyn Write, n: usize| write!(out, "\n{:1$}", "", n * 2);
    match v {
        Value::Null => out.write_str("null"),
        Value::Bool(b) => out.write_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.write_str(&n.0),
        Value::String(s) => quote(s, out),
        Value::Array(a) if a.is_empty() => out.write_str("[]"),
        Value::Object(o) if o.0.is_empty() => out.write_str("{}"),
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                out.write_char(if i == 0 { '[' } else { ',' })?;
                if let Some(n) = indent {
                    line(out, n + 1)?;
                }
                write(v, out, indent.map(|n| n + 1))?;
            }
            indent.map_or(Ok(()), |n| line(out, n))?;
            out.write_char(']')
        }
        Value::Object(o) => {
            for (i, (k, v)) in o.0.iter().enumerate() {
                out.write_char(if i == 0 { '{' } else { ',' })?;
                if let Some(n) = indent {
                    line(out, n + 1)?;
                }
                quote(k, out)?;
                out.write_str(if indent.is_some() { ": " } else { ":" })?;
                write(v, out, indent.map(|n| n + 1))?;
            }
            indent.map_or(Ok(()), |n| line(out, n))?;
            out.write_char('}')
        }
    }
}

fn quote(s: &str, out: &mut impl Write) -> fmt::Result {
    out.write_char('"')?;
    let mut from = 0;
    for (i, c) in s.bytes().enumerate() {
        if c >= 0x20 && c != b'"' && c != b'\\' {
            continue;
        }
        out.write_str(&s[from..i])?;
        from = i + 1;
        match c {
            b'"' => out.write_str("\\\""),
            b'\\' => out.write_str("\\\\"),
            b'\n' => out.write_str("\\n"),
            b'\r' => out.write_str("\\r"),
            b'\t' => out.write_str("\\t"),
            8 => out.write_str("\\b"),
            12 => out.write_str("\\f"),
            c => write!(out, "\\u{c:04x}"),
        }?;
    }
    out.write_str(&s[from..])?;
    out.write_char('"')
}

// ---- Reading ----

/// What is wrong and where (line and column from 1, the column in characters).
#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    what: &'static str,
    line: usize,
    column: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at line {} column {}", self.what, self.line, self.column)
    }
}

impl std::error::Error for Error {}

pub fn parse(s: &str) -> Result<Value, Error> {
    let mut p = Reader { s, b: s.as_bytes(), i: 0 };
    let r = p.value(0).and_then(|v| {
        p.blank();
        if p.i == s.len() { Ok(v) } else { Err("unexpected text after the value") }
    });
    r.map_err(|what| p.error(what))
}

pub fn parse_bytes(b: &[u8]) -> Result<Value, Error> {
    match std::str::from_utf8(b) {
        Ok(s) => parse(s),
        Err(e) => {
            let s = std::str::from_utf8(&b[..e.valid_up_to()]).unwrap_or_default();
            Err(Reader { s, b: s.as_bytes(), i: s.len() }.error("invalid UTF-8"))
        }
    }
}

struct Reader<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

type Read<T> = Result<T, &'static str>;

impl Reader<'_> {
    fn error(&self, what: &'static str) -> Error {
        let before = &self.b[..self.i.min(self.b.len())];
        let start = before.iter().rposition(|c| *c == b'\n').map_or(0, |i| i + 1);
        // Characters, counted by their first bytes.
        let column = before[start..].iter().filter(|c| **c & 0xC0 != 0x80).count() + 1;
        Error { what, line: before.iter().filter(|c| **c == b'\n').count() + 1, column }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn blank(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(c);
        self.i += hit as usize;
        hit
    }

    fn value(&mut self, depth: usize) -> Read<Value> {
        self.blank();
        match self.peek() {
            Some(b'{' | b'[') if depth == MAX_DEPTH => Err("nested too deep"),
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => self.string().map(Value::String),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b't') => self.word("true", Value::Bool(true)),
            Some(b'f') => self.word("false", Value::Bool(false)),
            Some(b'n') => self.word("null", Value::Null),
            Some(_) => Err("expected a value"),
            None => Err("unexpected end"),
        }
    }

    fn word(&mut self, w: &str, v: Value) -> Read<Value> {
        if !self.b[self.i..].starts_with(w.as_bytes()) {
            return Err("expected a value");
        }
        self.i += w.len();
        Ok(v)
    }

    fn object(&mut self, depth: usize) -> Read<Value> {
        self.i += 1;
        self.blank();
        let mut v = Vec::new();
        if !self.eat(b'}') {
            loop {
                self.blank();
                if self.peek() != Some(b'"') {
                    return Err(self.or_end("expected a name in quotes"));
                }
                let k = self.string()?;
                self.blank();
                if !self.eat(b':') {
                    return Err(self.or_end("expected ':'"));
                }
                v.push((k, self.value(depth)?));
                self.blank();
                if self.eat(b'}') {
                    break;
                }
                if !self.eat(b',') {
                    return Err(self.or_end("expected ',' or '}'"));
                }
            }
        }
        Ok(Value::Object(v.into_iter().collect()))
    }

    fn array(&mut self, depth: usize) -> Read<Value> {
        self.i += 1;
        self.blank();
        let mut v = Vec::new();
        if !self.eat(b']') {
            loop {
                v.push(self.value(depth)?);
                self.blank();
                if self.eat(b']') {
                    break;
                }
                if !self.eat(b',') {
                    return Err(self.or_end("expected ',' or ']'"));
                }
            }
        }
        Ok(Value::Array(v))
    }

    fn or_end(&self, what: &'static str) -> &'static str {
        if self.i < self.b.len() { what } else { "unexpected end" }
    }

    fn digits(&mut self) -> Read<()> {
        let from = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        if self.i > from { Ok(()) } else { Err(self.or_end("expected a digit")) }
    }

    fn number(&mut self) -> Read<Value> {
        let from = self.i;
        self.eat(b'-');
        if !self.eat(b'0') {
            self.digits()?;
        }
        if self.eat(b'.') {
            self.digits()?;
        }
        if self.eat(b'e') || self.eat(b'E') {
            let _ = self.eat(b'+') || self.eat(b'-');
            self.digits()?;
        }
        Ok(Value::Number(Number(self.s[from..self.i].into())))
    }

    fn string(&mut self) -> Read<String> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let from = self.i;
            let n = self.b[from..].iter().position(|c| *c < 0x20 || *c == b'"' || *c == b'\\');
            self.i = n.map_or(self.b.len(), |n| from + n);
            out.push_str(&self.s[from..self.i]);
            match self.peek() {
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => out.push(self.escape()?),
                Some(_) => return Err("control character in a string"),
                None => return Err("unexpected end"),
            }
        }
    }

    fn escape(&mut self) -> Read<char> {
        self.i += 1;
        let c = match self.peek() {
            Some(c @ (b'"' | b'\\' | b'/')) => c as char,
            Some(b'n') => '\n',
            Some(b't') => '\t',
            Some(b'r') => '\r',
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'u') => {
                self.i += 1;
                let mut c = self.hex()?;
                if (0xD800..0xDC00).contains(&c) && self.b[self.i..].starts_with(b"\\u") {
                    self.i += 2;
                    let low = self.hex()?;
                    if !(0xDC00..0xE000).contains(&low) {
                        return Err("half of a surrogate pair");
                    }
                    c = 0x10000 + ((c - 0xD800) << 10) + (low - 0xDC00);
                }
                return char::from_u32(c).ok_or("half of a surrogate pair");
            }
            Some(_) => return Err("unknown escape"),
            None => return Err("unexpected end"),
        };
        self.i += 1;
        Ok(c)
    }

    fn hex(&mut self) -> Read<u32> {
        let mut n = 0;
        for _ in 0..4 {
            let d = self.peek().and_then(|c| (c as char).to_digit(16)).ok_or_else(|| self.or_end("expected four hex digits"))?;
            n = n << 4 | d;
            self.i += 1;
        }
        Ok(n)
    }
}

// ---- Rust values ----

pub trait ToJson {
    fn to_json(&self) -> Value;
}

pub trait FromJson: Sized {
    /// The error names the member that does not fit.
    fn from_json(v: &Value) -> Result<Self, String>;
}

impl<T: ToJson + ?Sized> ToJson for &T {
    fn to_json(&self) -> Value {
        (**self).to_json()
    }
}

impl ToJson for Value {
    fn to_json(&self) -> Value {
        self.clone()
    }
}

impl ToJson for str {
    fn to_json(&self) -> Value {
        Value::String(self.to_string())
    }
}

impl ToJson for String {
    fn to_json(&self) -> Value {
        Value::String(self.clone())
    }
}

impl FromJson for String {
    fn from_json(v: &Value) -> Result<String, String> {
        v.as_str().map(str::to_string).ok_or_else(|| "expected a string".into())
    }
}

impl ToJson for bool {
    fn to_json(&self) -> Value {
        Value::Bool(*self)
    }
}

impl FromJson for bool {
    fn from_json(v: &Value) -> Result<bool, String> {
        v.as_bool().ok_or_else(|| "expected true or false".into())
    }
}

macro_rules! integers {
    ($($t:ty)*) => {$(
        impl ToJson for $t {
            fn to_json(&self) -> Value {
                Value::Number(Number(self.to_string().into()))
            }
        }
        impl FromJson for $t {
            fn from_json(v: &Value) -> Result<$t, String> {
                v.number().ok_or_else(|| concat!("expected a number (", stringify!($t), ")").into())
            }
        }
    )*};
}
integers!(u16 u32 u64 usize i32 i64);

impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_json)
    }
}

impl<T: FromJson> FromJson for Option<T> {
    fn from_json(v: &Value) -> Result<Option<T>, String> {
        if v.is_null() { Ok(None) } else { T::from_json(v).map(Some) }
    }
}

impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Value {
        Value::Array(self.iter().map(T::to_json).collect())
    }
}

impl<T: FromJson> FromJson for Vec<T> {
    fn from_json(v: &Value) -> Result<Vec<T>, String> {
        v.as_array().ok_or("expected a list")?.iter().enumerate().map(|(i, v)| T::from_json(v).map_err(|e| format!("[{i}] {e}"))).collect()
    }
}

impl<T: ToJson> ToJson for BTreeMap<String, T> {
    fn to_json(&self) -> Value {
        Value::Object(Object(self.iter().map(|(k, v)| (k.clone(), v.to_json())).collect()))
    }
}

impl<T: FromJson> FromJson for BTreeMap<String, T> {
    fn from_json(v: &Value) -> Result<BTreeMap<String, T>, String> {
        v.as_object().ok_or("expected an object")?.iter().map(|(k, v)| Ok((k.to_string(), T::from_json(v).map_err(|e| format!("{k}: {e}"))?))).collect()
    }
}

/// `json_object!{"name": value, ..}`: an object of anything that is `ToJson`.
#[macro_export]
macro_rules! json_object {
    ($($k:literal: $v:expr),* $(,)?) => {
        $crate::json::Value::Object([$(($k.to_string(), $crate::json::ToJson::to_json(&$v))),*].into_iter().collect())
    };
}

/// `json_struct!(Type { field, .. })`: the listed fields under their own names.
/// A member that is missing keeps the value it has in `Type::default()`, an
/// unknown one is skipped.
#[macro_export]
macro_rules! json_struct {
    ($t:ident { $($f:ident),* $(,)? }) => {
        impl $crate::json::ToJson for $t {
            fn to_json(&self) -> $crate::json::Value {
                $crate::json::Value::Object([$((stringify!($f).to_string(), $crate::json::ToJson::to_json(&self.$f))),*].into_iter().collect())
            }
        }
        impl $crate::json::FromJson for $t {
            fn from_json(v: &$crate::json::Value) -> Result<$t, String> {
                let o = v.as_object().ok_or(concat!("expected an object (", stringify!($t), ")"))?;
                let mut out = <$t>::default();
                $(if let Some(v) = o.get(stringify!($f)) {
                    out.$f = $crate::json::FromJson::from_json(v).map_err(|e| format!(concat!(stringify!($f), ": {}"), e))?;
                })*
                Ok(out)
            }
        }
    };
}

/// `json_names!(Enum { Variant, .. })`: plain variants, stored as their names.
#[macro_export]
macro_rules! json_names {
    ($t:ident { $($v:ident),* $(,)? }) => {
        impl $crate::json::ToJson for $t {
            fn to_json(&self) -> $crate::json::Value {
                $crate::json::ToJson::to_json(match self { $($t::$v => stringify!($v)),* })
            }
        }
        impl $crate::json::FromJson for $t {
            fn from_json(v: &$crate::json::Value) -> Result<$t, String> {
                match v.as_str() {
                    $(Some(stringify!($v)) => Ok($t::$v),)*
                    _ => Err(format!(concat!("unknown ", stringify!($t), " {}"), v)),
                }
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes() {
        let t = r#"{"b":[1,-2.50,1e3,123456789012345678901234567890],"a":{"x":null,"y":true},"s":"a\"\\/\b\f\n\r\t\u0001é😀","e":[],"o":{}}"#;
        let v = parse(t).unwrap();
        assert_eq!(v.to_string(), t);
        assert_eq!(parse(&v.pretty()).unwrap(), v);
        assert_eq!(parse(r#"{"a":[1,{}],"b":{"c":2}}"#).unwrap().pretty(), "{\n  \"a\": [\n    1,\n    {}\n  ],\n  \"b\": {\n    \"c\": 2\n  }\n}");
        assert_eq!(parse(r#""\ud83d\ude00\u00e9\/""#).unwrap().as_str(), Some("😀é/"));
        assert_eq!((v["b"][2].as_f64(), v["b"][1].as_u64(), v["b"].list().len()), (Some(1000.0), None, 4));
        assert!(v["b"][9].is_null() && v["b"].text().is_empty());
        assert!(v["a"]["x"].is_null() && v["none"]["none"].is_null() && v.get("none").is_none());
    }

    #[test]
    fn refuses_what_is_not_json() {
        for t in ["", " ", "[1,]", "{\"a\":1,}", "{a:1}", "01", "1.", ".5", "+1", "1e", "-", "tru", "nul", "'a'", "\"a", "\"\\x\"", "\"\\u12g4\"", "\"\\ud800\"", "\"\\udc00\"", "\"\\ud800\\u0041\"", "\"\n\"", "[1 2]", "{\"a\" 1}", "1 2", "\u{feff}1", "\u{a0}1", "NaN", "[", "{\"a\":"] {
            assert!(parse(t).is_err(), "{t:?}");
        }
        assert_eq!(parse("{\n  \"é\": x}").unwrap_err().to_string(), "expected a value at line 2 column 8");
        assert_eq!(parse_bytes(b"[\n\"\xff\"]").unwrap_err().to_string(), "invalid UTF-8 at line 2 column 2");
        let deep = |n: usize| "[".repeat(n) + &"]".repeat(n);
        assert!(parse(&deep(MAX_DEPTH)).is_ok());
        assert!(parse(&deep(MAX_DEPTH + 1)).is_err());
        assert!(parse(&"[".repeat(1_000_000)).is_err());
    }

    #[test]
    fn the_last_of_equal_names_counts() {
        assert_eq!(parse(r#"{"a":1,"b":2,"a":3}"#).unwrap().to_string(), r#"{"a":3,"b":2}"#);
        let many: Object = (0..100).map(|i| (format!("k{}", i % 40), i.to_json())).collect();
        let want: Vec<(String, Value)> = (0..40).map(|k| (format!("k{k}"), (if k < 20 { k + 80 } else { k + 40 }).to_json())).collect();
        assert_eq!(many.0, want);
        let mut o = json_object! {"a": 1, "b": ["x"].to_vec()};
        o["a"] = "z".to_json();
        o["c"] = Value::Null;
        assert_eq!(o.to_string(), r#"{"a":"z","b":["x"],"c":null}"#);
    }

    #[derive(Debug, PartialEq, Clone, Copy)]
    enum Kind {
        One,
        Two,
    }
    json_names!(Kind { One, Two });

    #[derive(Debug, PartialEq)]
    struct Item {
        kind: Kind,
        n: u16,
        at: Option<i64>,
        tags: Vec<String>,
        map: BTreeMap<String, bool>,
    }
    impl Default for Item {
        fn default() -> Item {
            Item { kind: Kind::Two, n: 7, at: Some(1), tags: Vec::new(), map: BTreeMap::new() }
        }
    }
    json_struct!(Item { kind, n, at, tags, map });

    #[test]
    fn structs() {
        let i = Item { kind: Kind::One, n: 65535, at: None, tags: vec!["é".into()], map: [("k".to_string(), true)].into() };
        let t = i.to_json().to_string();
        assert_eq!(t, r#"{"kind":"One","n":65535,"at":null,"tags":["é"],"map":{"k":true}}"#);
        assert_eq!(Item::from_json(&parse(&t).unwrap()), Ok(i));
        let read = |t: &str| Item::from_json(&parse(t).unwrap());
        assert_eq!(read(r#"{"new":1}"#), Ok(Item::default()));
        assert_eq!(read(r#"{"n":65536}"#).unwrap_err(), "n: expected a number (u16)");
        assert_eq!(read(r#"{"tags":["a",1]}"#).unwrap_err(), "tags: [1] expected a string");
        assert_eq!(read(r#"{"kind":"Three"}"#).unwrap_err(), "kind: unknown Kind \"Three\"");
        assert!(read("[]").is_err());
    }
}
