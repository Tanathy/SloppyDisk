//! Bytes typed and shown in a test bench: C-style escapes, hex input, text or hex dump.

/// "a\r\n\x00\u{e9}" → bytes. Unknown escapes stay as typed.
pub fn unescape(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            let mut b = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            continue;
        }
        match it.next() {
            Some('n') => out.push(b'\n'),
            Some('r') => out.push(b'\r'),
            Some('t') => out.push(b'\t'),
            Some('0') => out.push(0),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let h: String = [it.next(), it.next()].into_iter().flatten().collect();
                match u8::from_str_radix(&h, 16) {
                    Ok(v) => out.push(v),
                    Err(_) => out.extend_from_slice(format!("\\x{h}").as_bytes()),
                }
            }
            Some(o) => {
                out.push(b'\\');
                let mut b = [0u8; 4];
                out.extend_from_slice(o.encode_utf8(&mut b).as_bytes());
            }
            None => out.push(b'\\'),
        }
    }
    out
}

/// "48 65 6c" or "48656c" → bytes; None when not hex.
pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let h: String = s.chars().filter(|c| !c.is_whitespace() && *c != ':' && *c != '-').collect();
    if !h.len().is_multiple_of(2) {
        return None;
    }
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok()).collect()
}

/// Readable text: valid UTF-8 without control characters other than CR, LF, tab.
pub fn is_text(b: &[u8]) -> bool {
    std::str::from_utf8(b).is_ok_and(|s| !s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')))
}

/// Classic hex dump: offset, 16 bytes, ASCII.
pub fn hex_dump(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 4 + 16);
    for (i, row) in b.chunks(16).enumerate() {
        s.push_str(&format!("{:08x}  ", i * 16));
        for j in 0..16 {
            match row.get(j) {
                Some(x) => s.push_str(&format!("{x:02x} ")),
                None => s.push_str("   "),
            }
            if j == 7 {
                s.push(' ');
            }
        }
        s.push(' ');
        s.extend(row.iter().map(|&x| if (0x20..0x7f).contains(&x) { x as char } else { '.' }));
        s.push('\n');
    }
    s
}

pub fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Text when readable, else a hex dump.
pub fn show(b: &[u8]) -> String {
    if is_text(b) { String::from_utf8_lossy(b).into_owned() } else { hex_dump(b) }
}

/// One line for a log row: line breaks and tabs made visible.
pub fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(400));
    for c in s.chars().take(400) {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push('·'),
            c => out.push(c),
        }
    }
    if s.chars().count() > 400 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(unescape(r"a\r\n\x41\t\\z\q"), b"a\r\nA\t\\z\\q");
        assert_eq!(parse_hex("48 65:6C"), Some(b"Hel".to_vec()));
        assert_eq!(parse_hex("4"), None);
        assert!(is_text(b"hi\r\n") && !is_text(&[0, 1, 2]));
        assert!(hex_dump(b"ABC").starts_with("00000000  41 42 43"));
        assert_eq!(one_line("a\nb"), "a\\nb");
        assert_eq!(["", "M", "Ma", "Man", "user:pass"].map(|s| base64(s.as_bytes())), ["", "TQ==", "TWE=", "TWFu", "dXNlcjpwYXNz"]);
    }
}
