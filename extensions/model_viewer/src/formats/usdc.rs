//! Binary USD layers ("crate" files, versions 0.4 to 0.10).

use super::usd::{Prim, Val, DEPTH};
use super::{le, BAD, VARIANT};
use std::collections::HashMap;

type R<T> = Result<T, &'static str>;

/// One LZ4 block.
fn lz4(s: &[u8], out: &mut Vec<u8>, max: usize) -> R<()> {
    let (start, mut i) = (out.len(), 0);
    let more = |i: &mut usize, n: usize| -> R<usize> {
        let mut n = n;
        if n == 15 {
            loop {
                let b = *s.get(*i).ok_or(BAD)?;
                *i += 1;
                n += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        Ok(n)
    };
    while i < s.len() {
        let tok = s[i] as usize;
        i += 1;
        let n = more(&mut i, tok >> 4)?;
        out.extend_from_slice(s.get(i..i + n).ok_or(BAD)?);
        i += n;
        if i >= s.len() {
            break;
        }
        let back = u16::from_le_bytes(le(s, i).ok_or(BAD)?) as usize;
        i += 2;
        let n = more(&mut i, tok & 15)? + 4;
        if back == 0 || back > out.len() - start || out.len() - start + n > max {
            return Err(BAD);
        }
        for _ in 0..n {
            out.push(out[out.len() - back]);
        }
    }
    Ok(())
}

/// First byte 0: one block; else that many, each with its length before it.
fn unpack(s: &[u8], max: usize) -> R<Vec<u8>> {
    let (n, mut s) = s.split_first().ok_or(BAD)?;
    let mut out = Vec::new();
    if *n == 0 {
        lz4(s, &mut out, max)?;
        return Ok(out);
    }
    for _ in 0..*n {
        let k = u32::from_le_bytes(le(s, 0).ok_or(BAD)?) as usize;
        lz4(s.get(4..4 + k).ok_or(BAD)?, &mut out, max)?;
        s = &s[4 + k..];
    }
    Ok(out)
}

struct File<'a> {
    b: &'a [u8],
    old: bool,
    tokens: Vec<String>,
    strings: Vec<u32>,
}

impl File<'_> {
    fn u32(&self, at: usize) -> R<u32> {
        le(self.b, at).map(u32::from_le_bytes).ok_or(BAD)
    }
    fn u64(&self, at: usize) -> R<usize> {
        le(self.b, at).map(|v| u64::from_le_bytes(v) as usize).ok_or(BAD)
    }
    fn span(&self, at: usize, n: usize) -> R<&[u8]> {
        self.b.get(at..at.checked_add(n).ok_or(BAD)?).ok_or(BAD)
    }

    /// `n` packed integers: their packed size, then differences, most of them the common one.
    fn ints(&self, at: &mut usize, n: usize, wide: bool) -> R<Vec<i64>> {
        let size = self.u64(*at)?;
        let s = self.span(*at + 8, size)?;
        *at += 8 + size;
        // LZ4 cannot pack better than 255 : 1, and an integer takes 2 bits.
        if n / 1024 > s.len() {
            return Err(BAD);
        }
        let w = if wide { 8 } else { 4 };
        let b = unpack(s, w + n.div_ceil(4) + n * w)?;
        let num = |at: usize, n: usize| -> R<i64> {
            Ok(match n {
                1 => *b.get(at).ok_or(BAD)? as i8 as i64,
                2 => i16::from_le_bytes(le(&b, at).ok_or(BAD)?) as i64,
                4 => i32::from_le_bytes(le(&b, at).ok_or(BAD)?) as i64,
                _ => i64::from_le_bytes(le(&b, at).ok_or(BAD)?),
            })
        };
        let (common, mut v, mut sum) = (num(0, w)?, w + n.div_ceil(4), 0i64);
        let sizes = if wide { [0, 2, 4, 8] } else { [0, 1, 2, 4] };
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let k = sizes[(*b.get(w + i / 4).ok_or(BAD)? >> (i % 4 * 2) & 3) as usize];
            sum = sum.wrapping_add(if k == 0 { common } else { num(v, k)? });
            v += k;
            if !wide {
                sum = sum as i32 as i64;
            }
            out.push(sum);
        }
        Ok(out)
    }

    fn token(&self, i: usize) -> R<String> {
        self.tokens.get(i).cloned().ok_or(BAD)
    }
    fn string(&self, i: usize) -> R<String> {
        self.token(*self.strings.get(i).ok_or(BAD)? as usize)
    }

    fn scalar(&self, kind: Num, at: usize) -> R<f64> {
        let b = self.b;
        Ok(match kind {
            Num::U8 => *b.get(at).ok_or(BAD)? as f64,
            Num::I32 => i32::from_le_bytes(le(b, at).ok_or(BAD)?) as f64,
            Num::U32 => self.u32(at)? as f64,
            Num::I64 => i64::from_le_bytes(le(b, at).ok_or(BAD)?) as f64,
            Num::U64 => self.u64(at)? as f64,
            Num::F16 => half(u16::from_le_bytes(le(b, at).ok_or(BAD)?)),
            Num::F32 => f32::from_le_bytes(le(b, at).ok_or(BAD)?) as f64,
            Num::F64 => f64::from_le_bytes(le(b, at).ok_or(BAD)?),
        })
    }

    /// Names at `at`: a count, then their numbers.
    fn names(&self, at: usize, strings: bool) -> R<Vec<String>> {
        let n = self.u64(at)?;
        self.span(at + 8, n.checked_mul(4).ok_or(BAD)?)?;
        (0..n).map(|k| self.u32(at + 8 + k * 4).and_then(|i| if strings { self.string(i as usize) } else { self.token(i as usize) })).collect()
    }

    fn value(&self, rep: u64, depth: usize) -> R<Val> {
        let (array, inline, packed) = (rep >> 63 & 1 == 1, rep >> 62 & 1 == 1, rep >> 61 & 1 == 1);
        let (ty, pay) = ((rep >> 48 & 0xff) as u8, (rep & 0xffff_ffff_ffff) as usize);
        let shape = shape(ty);
        if inline {
            let lo = pay as u32;
            return Ok(match ty {
                TOKEN | ASSET => Val::Str(self.token(lo as usize)?),
                STRING => Val::Str(self.string(lo as usize)?),
                SPECIFIER => Val::Nums(vec![lo as f64]),
                3 | 5 => Val::Nums(vec![lo as i32 as f64]),
                1 | 2 | 4 | 6 => Val::Nums(vec![lo as f64]),
                7 => Val::Nums(vec![half(lo as u16)]),
                8 | 9 | 56 => Val::Nums(vec![f32::from_bits(lo) as f64]),
                // Small whole numbers, one byte each; of a matrix, its diagonal.
                _ => match shape {
                    Some((_, n)) => {
                        let b = (pay as u64).to_le_bytes().map(|v| v as i8 as f64);
                        Val::Nums(match (ty, n) {
                            (13..=15, _) => {
                                let d = ty as usize - 11;
                                (0..n).map(|k| if k % (d + 1) == 0 { b[k / (d + 1)] } else { 0.0 }).collect()
                            }
                            _ => b[..n.min(8)].to_vec(),
                        })
                    }
                    None => Val::None,
                },
            });
        }
        if !array {
            return Ok(match (ty, shape) {
                (_, Some((kind, n))) => self.one(ty, kind, n, pay)?,
                (TOKEN_VECTOR, _) => Val::Strs(self.names(pay, false)?),
                (STRING_VECTOR, _) => Val::Strs(self.names(pay, true)?),
                (TOKEN_LIST, _) => {
                    // Explicit, added, prepended... lists one after another.
                    let (h, mut at, mut all) = (*self.b.get(pay).ok_or(BAD)?, pay + 1, Vec::new());
                    for bit in [2, 4, 32, 64, 8, 16] {
                        if h & bit != 0 {
                            let l = self.names(at, false)?;
                            at += 8 + l.len() * 4;
                            if bit != 8 {
                                all.extend(l);
                            }
                        }
                    }
                    Val::Strs(all)
                }
                // References and payloads: that there are any.
                (35 | 47, _) => Val::Str(String::new()),
                (SAMPLES, _) if depth == 0 => {
                    // A jump to the times, one to the values: the first of them.
                    let at = pay.checked_add(self.u64(pay)?).and_then(|a| a.checked_add(8)).ok_or(BAD)?;
                    let v = at.checked_add(self.u64(at)?).ok_or(BAD)?;
                    if self.u64(v)? == 0 { Val::None } else { self.value(self.u64(v + 8)? as u64, 1)? }
                }
                _ => Val::None,
            });
        }
        if pay == 0 {
            return Ok(Val::Nums(Vec::new()));
        }
        let (n, mut at) = if self.old { (self.u32(pay)? as usize, pay + 4) } else { (self.u64(pay)?, pay + 8) };
        if matches!(ty, TOKEN | ASSET | STRING) {
            self.span(at, n.checked_mul(4).ok_or(BAD)?)?;
            return (0..n).map(|k| self.u32(at + k * 4).and_then(|i| if ty == STRING { self.string(i as usize) } else { self.token(i as usize) })).collect::<R<_>>().map(Val::Strs);
        }
        let Some((kind, c)) = shape else { return Ok(Val::None) };
        if packed && c == 1 {
            let floats = |v: Vec<i64>| v.into_iter().map(|i| i as f64).collect();
            return Ok(Val::Nums(match kind {
                Num::I32 => floats(self.ints(&mut at, n, false)?),
                Num::U32 => self.ints(&mut at, n, false)?.into_iter().map(|i| i as u32 as f64).collect(),
                Num::I64 | Num::U64 => floats(self.ints(&mut at, n, true)?),
                Num::U8 => return Ok(Val::None),
                _ => {
                    let code = *self.b.get(at).ok_or(BAD)?;
                    at += 1;
                    match code {
                        // All of them whole numbers, or numbers of a table.
                        b'i' => floats(self.ints(&mut at, n, false)?),
                        b't' => {
                            let l = self.u32(at)? as usize;
                            self.span(at + 4, l.checked_mul(kind.bytes()).ok_or(BAD)?)?;
                            let table = (0..l).map(|k| self.scalar(kind, at + 4 + k * kind.bytes())).collect::<R<Vec<_>>>()?;
                            at += 4 + l * kind.bytes();
                            self.ints(&mut at, n, false)?.into_iter().map(|i| table.get(i as usize).copied().ok_or(BAD)).collect::<R<_>>()?
                        }
                        _ => return Err(BAD),
                    }
                }
            }));
        }
        let total = n.checked_mul(c).ok_or(BAD)?;
        self.span(at, total.checked_mul(kind.bytes()).ok_or(BAD)?)?;
        (0..total).map(|k| self.scalar(kind, at + k * kind.bytes())).collect::<R<_>>().map(Val::Nums)
    }

    fn one(&self, ty: u8, kind: Num, n: usize, at: usize) -> R<Val> {
        let mut v = (0..n).map(|k| self.scalar(kind, at + k * kind.bytes())).collect::<R<Vec<_>>>()?;
        // The real part is last here, first in the text form.
        if matches!(ty, 16..=18) {
            v.rotate_right(1);
        }
        Ok(Val::Nums(v))
    }
}

#[derive(Clone, Copy)]
enum Num {
    U8,
    I32,
    U32,
    I64,
    U64,
    F16,
    F32,
    F64,
}

impl Num {
    fn bytes(self) -> usize {
        match self {
            Num::U8 => 1,
            Num::F16 => 2,
            Num::I32 | Num::U32 | Num::F32 => 4,
            _ => 8,
        }
    }
}

const STRING: u8 = 10;
const TOKEN: u8 = 11;
const ASSET: u8 = 12;
const TOKEN_LIST: u8 = 32;
const TOKEN_VECTOR: u8 = 41;
const SPECIFIER: u8 = 42;
const SAMPLES: u8 = 46;
const STRING_VECTOR: u8 = 50;

/// Types of a fixed size: what they are made of and how many.
fn shape(ty: u8) -> Option<(Num, usize)> {
    use Num::*;
    Some(match ty {
        1 | 2 => (U8, 1),
        3 => (I32, 1),
        4 => (U32, 1),
        5 => (I64, 1),
        6 => (U64, 1),
        7 => (F16, 1),
        8 => (F32, 1),
        9 | 56 => (F64, 1),
        13 => (F64, 4),
        14 => (F64, 9),
        15 => (F64, 16),
        16 => (F64, 4),
        17 => (F32, 4),
        18 => (F16, 4),
        // Vectors of 2, 3, 4: double, float, half, int.
        19..=30 => ([F64, F32, F16, I32][(ty as usize - 19) % 4], (ty as usize - 19) / 4 + 2),
        _ => return None,
    })
}

fn half(h: u16) -> f64 {
    let (s, e, f) = (if h & 0x8000 != 0 { -1.0 } else { 1.0 }, (h >> 10 & 31) as i32, (h & 1023) as f64);
    match e {
        0 => s * f * 2f64.powi(-24),
        31 => f64::NAN,
        _ => s * (1.0 + f / 1024.0) * 2f64.powi(e - 15),
    }
}

pub fn read(b: &[u8]) -> R<Prim> {
    let v = b.get(8..11).ok_or(BAD)?;
    let version = v[0] as u32 * 10000 + v[1] as u32 * 100 + v[2] as u32;
    if version < 400 {
        return Err(VARIANT);
    }
    let mut f = File { b, old: version < 700, tokens: Vec::new(), strings: Vec::new() };
    let toc = f.u64(16)?;
    let mut sections = HashMap::new();
    for k in 0..f.u64(toc)?.min(64) {
        let at = toc + 8 + k * 32;
        let name = String::from_utf8_lossy(f.span(at, 16)?).trim_end_matches('\0').to_owned();
        sections.insert(name, f.u64(at + 16)?);
    }
    let start = |n: &str| sections.get(n).copied().ok_or(BAD);

    let at = start("TOKENS")?;
    let (n, raw, size) = (f.u64(at)?, f.u64(at + 8)?, f.u64(at + 16)?);
    let names = unpack(f.span(at + 24, size)?, raw)?;
    f.tokens = names.split(|c| *c == 0).take(n).map(|t| String::from_utf8_lossy(t).into_owned()).collect();
    let at = start("STRINGS")?;
    let n = f.u64(at)?;
    f.strings = f.span(at + 8, n.checked_mul(4).ok_or(BAD)?)?.as_chunks().0.iter().map(|v| u32::from_le_bytes(*v)).collect();

    let mut at = start("FIELDS")?;
    let n = f.u64(at)?;
    at += 8;
    let names = f.ints(&mut at, n, false)?;
    let size = f.u64(at)?;
    let reps = unpack(f.span(at + 8, size)?, n * 8)?;
    let fields: Vec<(i64, u64)> = names.into_iter().zip(reps.as_chunks().0.iter().map(|v| u64::from_le_bytes(*v))).collect();

    let mut at = start("FIELDSETS")?;
    let n = f.u64(at)?;
    at += 8;
    let sets = f.ints(&mut at, n, false)?;

    let mut at = start("PATHS")?;
    let count = f.u64(at)?;
    let n = f.u64(at + 8)?;
    at += 16;
    let (ids, elems, jumps) = (f.ints(&mut at, n, false)?, f.ints(&mut at, n, false)?, f.ints(&mut at, n, false)?);
    let mut at = start("SPECS")?;
    let ns = f.u64(at)?;
    at += 8;
    let (paths, first, _kinds) = (f.ints(&mut at, ns, false)?, f.ints(&mut at, ns, false)?, f.ints(&mut at, ns, false)?);
    if count > n.saturating_mul(2) + 1 {
        return Err(BAD);
    }
    // Where a path's fields begin.
    let mut spec = vec![usize::MAX; count];
    for (p, s) in paths.iter().zip(first) {
        if let Some(o) = spec.get_mut(*p as usize) {
            *o = s as usize;
        }
    }
    let field = |path: i64, want: &mut dyn FnMut(&str, u64) -> R<()>| -> R<()> {
        let from = spec.get(path as usize).copied().unwrap_or(usize::MAX);
        for i in sets.get(from..).unwrap_or(&[]).iter().take_while(|i| **i >= 0) {
            let (name, rep) = *fields.get(*i as usize).ok_or(BAD)?;
            want(f.tokens.get(name as usize).ok_or(BAD)?, rep)?;
        }
        Ok(())
    };
    // The tree, depth first: jump > 0: a child follows and the next sibling is that far;
    // 0: only a sibling follows; -1: only a child; -2: neither.
    let mut stack: Vec<(Prim, usize)> = Vec::new();
    let mut i = 0;
    // The index of the sibling still to come at each open level.
    let close = |stack: &mut Vec<(Prim, usize)>| {
        if let Some((p, _)) = stack.pop() {
            if let Some((up, _)) = stack.last_mut() {
                up.kids.push(p);
            } else {
                stack.push((p, usize::MAX));
                return false;
            }
        }
        true
    };
    while i < n {
        let (path, elem, jump) = (ids[i], elems[i], jumps[i]);
        let name = f.tokens.get(elem.unsigned_abs() as usize).ok_or(BAD)?;
        let (child, sibling) = (jump > 0 || jump == -1, jump >= 0);
        if elem < 0 && !stack.is_empty() {
            // A property; those hold nothing below that matters here.
            let (mut value, mut sample) = (None, None);
            field(path, &mut |n, rep| {
                match n {
                    "default" => value = Some(rep),
                    "timeSamples" => sample = Some(rep),
                    _ => {}
                }
                Ok(())
            })?;
            let used = ["points", "faceVertexCounts", "faceVertexIndices", "curveVertexCounts", "size", "radius", "height", "width", "length", "axis", "basis", "type", "wrap", "visibility", "purpose"].contains(&&**name) || name.starts_with("xformOp");
            if let (Some(rep), true, Some((p, _))) = (value.or(sample), used, stack.last_mut()) {
                match f.value(rep, 0)? {
                    Val::None => {}
                    v => {
                        p.attrs.insert(name.clone(), v);
                    }
                }
            }
        } else {
            let mut p = Prim { def: true, ..Prim::default() };
            field(path, &mut |n, rep| {
                match n {
                    "specifier" => p.def = f.value(rep, 0)? == Val::Nums(vec![0.0]),
                    "typeName" => {
                        if let Val::Str(s) = f.value(rep, 0)? {
                            p.kind = s;
                        }
                    }
                    "upAxis" | "active" | "references" | "payload" | "subLayers" => {
                        p.meta.insert(n.into(), f.value(rep, 0)?);
                    }
                    _ => {}
                }
                Ok(())
            })?;
            if stack.len() > DEPTH {
                return Err(BAD);
            }
            let next = if sibling { i + if jump > 0 { jump as usize } else { 1 } } else { usize::MAX };
            stack.push((p, next));
            i += 1;
            if child {
                continue;
            }
            // Nothing below: closed, and so are those above whose last child it was.
            while let Some((_, next)) = stack.last() {
                let next = *next;
                if !close(&mut stack) {
                    return Ok(stack.remove(0).0);
                }
                if next != usize::MAX {
                    if next < i {
                        return Err(BAD);
                    }
                    i = next;
                    break;
                }
            }
            continue;
        }
        i = if jump > 0 { i + jump as usize } else { i + 1 };
        if !sibling {
            // The last of its level.
            while let Some((_, next)) = stack.last() {
                let next = *next;
                if !close(&mut stack) {
                    return Ok(stack.remove(0).0);
                }
                if next != usize::MAX {
                    if next < i {
                        return Err(BAD);
                    }
                    i = next;
                    break;
                }
            }
        }
    }
    while stack.len() > 1 {
        close(&mut stack);
    }
    stack.pop().map(|s| s.0).ok_or(BAD)
}
