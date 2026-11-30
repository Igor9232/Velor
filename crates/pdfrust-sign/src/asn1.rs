//! A small, lenient DER/BER reader (and a writer for tests and examples).
//!
//! Real-world signatures are mostly DER, but some signers use BER
//! (indefinite lengths, constructed OCTET STRINGs) in the outer CMS layers.
//! The reader accepts both and always hands out the exact bytes of every
//! element, which is what signature verification needs (the signed
//! attributes and the `TBSCertificate` are verified over their original
//! encoding, never a re-encoding).

use crate::Error;

pub const BOOLEAN: u8 = 0x01;
pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const NULL: u8 = 0x05;
pub const OID: u8 = 0x06;
pub const UTF8_STRING: u8 = 0x0c;
pub const PRINTABLE_STRING: u8 = 0x13;
pub const TELETEX_STRING: u8 = 0x14;
pub const IA5_STRING: u8 = 0x16;
pub const UTC_TIME: u8 = 0x17;
pub const GENERALIZED_TIME: u8 = 0x18;
pub const UNIVERSAL_STRING: u8 = 0x1c;
pub const BMP_STRING: u8 = 0x1e;
pub const SEQUENCE: u8 = 0x30;
pub const SET: u8 = 0x31;

/// Context-specific tag `[n]`, constructed.
pub const fn ctx(n: u8) -> u8 {
    0xa0 | n
}

/// Context-specific tag `[n]`, primitive.
pub const fn ctx_prim(n: u8) -> u8 {
    0x80 | n
}

/// Nesting limit of indefinite-length elements.
const MAX_DEPTH: u32 = 64;

/// One element: its identifier octet, its contents and all of its bytes.
#[derive(Debug, Clone, Copy)]
pub struct Tlv<'a> {
    pub tag: u8,
    /// The contents (without an end-of-contents marker).
    pub value: &'a [u8],
    /// Identifier, length and contents (and end-of-contents marker).
    pub raw: &'a [u8],
}

impl<'a> Tlv<'a> {
    pub fn constructed(&self) -> bool {
        self.tag & 0x20 != 0
    }

    /// Reader over the elements inside a constructed element.
    pub fn reader(&self) -> Reader<'a> {
        Reader::new(self.value)
    }

    /// The contents of an OCTET STRING (or another string type), joining
    /// the segments of a constructed (BER) encoding.
    ///
    /// Iterative, with the nesting limited to `MAX_DEPTH` (a hostile file
    /// must not be able to exhaust the stack).
    pub fn octets(&self) -> Result<Vec<u8>, Error> {
        if !self.constructed() {
            return Ok(self.value.to_vec());
        }
        let mut out = Vec::new();
        let mut stack: Vec<Reader<'a>> = vec![self.reader()];
        while let Some(r) = stack.last_mut() {
            if r.is_empty() {
                stack.pop();
                continue;
            }
            let seg = r.next()?;
            if seg.constructed() {
                if stack.len() as u32 >= MAX_DEPTH {
                    return Err(Error::Malformed("string segments nested too deeply"));
                }
                stack.push(seg.reader());
            } else {
                out.extend_from_slice(seg.value);
            }
        }
        Ok(out)
    }

    /// Dotted form of an OBJECT IDENTIFIER.
    pub fn oid(&self) -> Result<String, Error> {
        if self.tag != OID {
            return Err(Error::Malformed("expected an object identifier"));
        }
        oid_string(self.value)
    }

    /// A small non-negative INTEGER.
    pub fn small_uint(&self) -> Result<u64, Error> {
        let v = self.value;
        if self.tag != INTEGER || v.is_empty() || v.len() > 9 || v[0] & 0x80 != 0 || (v.len() == 9 && v[0] != 0) {
            return Err(Error::Malformed("expected a small integer"));
        }
        Ok(self.value.iter().fold(0u64, |a, &b| (a << 8) | b as u64))
    }

    /// The bits of a BIT STRING without its unused-bits octet.
    pub fn bits(&self) -> Result<&'a [u8], Error> {
        if self.tag != BIT_STRING || self.value.is_empty() {
            return Err(Error::Malformed("expected a bit string"));
        }
        Ok(&self.value[1..])
    }
}

/// Sequential reader of elements.
#[derive(Debug, Clone, Copy)]
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Tag of the next element.
    pub fn peek_tag(&self) -> Option<u8> {
        self.data.first().copied()
    }

    pub fn next(&mut self) -> Result<Tlv<'a>, Error> {
        let (tlv, rest) = read_tlv(self.data, 0)?;
        self.data = rest;
        Ok(tlv)
    }

    /// The next element, which must have tag `tag`.
    pub fn expect(&mut self, tag: u8) -> Result<Tlv<'a>, Error> {
        match self.peek_tag() {
            Some(t) if t == tag => self.next(),
            _ => Err(Error::Malformed("unexpected element")),
        }
    }

    /// The next element if it has tag `tag`.
    pub fn optional(&mut self, tag: u8) -> Result<Option<Tlv<'a>>, Error> {
        if self.peek_tag() == Some(tag) {
            self.next().map(Some)
        } else {
            Ok(None)
        }
    }
}

/// Parse one element from the start of `data`; returns it and the rest.
pub fn read_tlv(data: &[u8], depth: u32) -> Result<(Tlv<'_>, &[u8]), Error> {
    const TRUNC: Error = Error::Malformed("truncated encoding");
    let tag = *data.first().ok_or(TRUNC)?;
    if tag & 0x1f == 0x1f {
        return Err(Error::Malformed("long tag numbers are not supported"));
    }
    let first = *data.get(1).ok_or(TRUNC)?;
    let mut pos = 2usize;
    if first == 0x80 {
        // Indefinite length (BER): contents end at an end-of-contents marker.
        if tag & 0x20 == 0 || depth > MAX_DEPTH {
            return Err(Error::Malformed("bad indefinite length"));
        }
        let start = pos;
        loop {
            let rest = data.get(pos..).ok_or(TRUNC)?;
            if rest.len() >= 2 && rest[0] == 0 && rest[1] == 0 {
                let value = &data[start..pos];
                let end = pos + 2;
                return Ok((Tlv { tag, value, raw: &data[..end] }, &data[end..]));
            }
            let (_, after) = read_tlv(rest, depth + 1)?;
            pos = data.len() - after.len();
        }
    }
    let len = if first & 0x80 == 0 {
        first as usize
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 4 {
            return Err(Error::Malformed("bad length"));
        }
        let bytes = data.get(2..2 + n).ok_or(TRUNC)?;
        pos += n;
        bytes.iter().fold(0usize, |a, &b| (a << 8) | b as usize)
    };
    let end = pos.checked_add(len).ok_or(TRUNC)?;
    let value = data.get(pos..end).ok_or(TRUNC)?;
    Ok((Tlv { tag, value, raw: &data[..end] }, &data[end..]))
}

/// The first complete element of `data` (anything after it, such as the
/// zero padding of a PDF signature's `/Contents`, is ignored).
pub fn first(data: &[u8]) -> Result<Tlv<'_>, Error> {
    read_tlv(data, 0).map(|(t, _)| t)
}

pub fn oid_string(v: &[u8]) -> Result<String, Error> {
    if v.is_empty() {
        return Err(Error::Malformed("empty object identifier"));
    }
    let mut arcs: Vec<u64> = Vec::new();
    let mut acc: u64 = 0;
    for (i, &b) in v.iter().enumerate() {
        if acc > (u64::MAX >> 7) {
            return Err(Error::Malformed("object identifier arc too large"));
        }
        acc = (acc << 7) | (b & 0x7f) as u64;
        if b & 0x80 == 0 {
            if arcs.is_empty() {
                let (a, b) = if acc < 40 {
                    (0, acc)
                } else if acc < 80 {
                    (1, acc - 40)
                } else {
                    (2, acc - 80)
                };
                arcs.push(a);
                arcs.push(b);
            } else {
                arcs.push(acc);
            }
            acc = 0;
        } else if i + 1 == v.len() {
            return Err(Error::Malformed("truncated object identifier"));
        }
    }
    Ok(arcs.iter().map(|a| a.to_string()).collect::<Vec<_>>().join("."))
}

/// UTCTime or GeneralizedTime as seconds since 1970 (UTC).
pub fn time(t: &Tlv<'_>) -> Result<i64, Error> {
    const BAD: Error = Error::Malformed("bad time");
    let s = std::str::from_utf8(t.value).map_err(|_| BAD)?;
    let (year, rest) = match t.tag {
        UTC_TIME => {
            let yy: i64 = s.get(0..2).and_then(|v| v.parse().ok()).ok_or(BAD)?;
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, &s[2..])
        }
        GENERALIZED_TIME => (s.get(0..4).and_then(|v| v.parse().ok()).ok_or(BAD)?, &s[4..]),
        _ => return Err(BAD),
    };
    let num = |r: &str, i: usize| -> Option<i64> { r.get(i..i + 2).filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?.parse().ok() };
    let month = num(rest, 0).ok_or(BAD)?;
    let day = num(rest, 2).ok_or(BAD)?;
    let hour = num(rest, 4).ok_or(BAD)?;
    let minute = num(rest, 6).unwrap_or(0);
    let mut i = if num(rest, 6).is_some() { 8 } else { 6 };
    let second = if let Some(s) = num(rest, i) {
        i += 2;
        s
    } else {
        0
    };
    // Fractions of a second.
    let tail = &rest[i.min(rest.len())..];
    let tail = tail.trim_start_matches(|c: char| c == '.' || c == ',' || c.is_ascii_digit());
    let offset = match tail.as_bytes().first() {
        None | Some(b'Z') => 0,
        Some(b'+') | Some(b'-') => {
            let sign = if tail.starts_with('-') { -1 } else { 1 };
            let h = num(tail, 1).ok_or(BAD)?;
            let m = num(tail, 3).unwrap_or(0);
            sign * (h * 3600 + m * 60)
        }
        _ => return Err(BAD),
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return Err(BAD);
    }
    Ok(crate::time::from_civil(year, month as u32, day as u32) * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// Text of a directory string (the string types X.509 names use).
pub fn text(t: &Tlv<'_>) -> Option<String> {
    let v = t.octets().ok()?;
    Some(match t.tag {
        UTF8_STRING | PRINTABLE_STRING | IA5_STRING | 0x1a /* VisibleString */ | 0x12 /* NumericString */ => {
            String::from_utf8_lossy(&v).into_owned()
        }
        // T.61: in practice Latin-1.
        TELETEX_STRING => v.iter().map(|&b| b as char).collect(),
        BMP_STRING => char::decode_utf16(v.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])))
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
        UNIVERSAL_STRING => v
            .chunks_exact(4)
            .map(|c| char::from_u32(u32::from_be_bytes([c[0], c[1], c[2], c[3]])).unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
        _ => return None,
    })
}

// ------------------------------------------------------------------ writer
//
// Only for building test documents (tests, examples): DER from parts.

/// Encode one element.
pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().iter().copied().skip_while(|&b| b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(content);
    out
}

pub fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(SEQUENCE, &parts.concat())
}

/// A SET OF, sorted as DER wants it.
pub fn set_of(parts: &[&[u8]]) -> Vec<u8> {
    let mut v: Vec<&[u8]> = parts.to_vec();
    v.sort();
    tlv(SET, &v.concat())
}

/// An INTEGER from big-endian unsigned bytes.
pub fn uint(bytes: &[u8]) -> Vec<u8> {
    let mut b: Vec<u8> = bytes.iter().copied().skip_while(|&x| x == 0).collect();
    if b.is_empty() || b[0] & 0x80 != 0 {
        b.insert(0, 0);
    }
    tlv(INTEGER, &b)
}

pub fn small(n: u64) -> Vec<u8> {
    uint(&n.to_be_bytes())
}

pub fn oid(dotted: &str) -> Vec<u8> {
    let arcs: Vec<u64> = dotted.split('.').map(|a| a.parse().expect("object identifier")).collect();
    let mut body = Vec::new();
    let mut push = |mut v: u64| {
        let mut tmp = vec![(v & 0x7f) as u8];
        v >>= 7;
        while v > 0 {
            tmp.push(0x80 | (v & 0x7f) as u8);
            v >>= 7;
        }
        tmp.reverse();
        body.extend(tmp);
    };
    push(arcs[0] * 40 + arcs[1]);
    for &a in &arcs[2..] {
        push(a);
    }
    tlv(OID, &body)
}

pub fn octets(b: &[u8]) -> Vec<u8> {
    tlv(OCTET_STRING, b)
}

pub fn bit_string(b: &[u8]) -> Vec<u8> {
    let mut v = vec![0u8];
    v.extend_from_slice(b);
    tlv(BIT_STRING, &v)
}

pub fn null() -> Vec<u8> {
    vec![NULL, 0]
}

pub fn utf8(s: &str) -> Vec<u8> {
    tlv(UTF8_STRING, s.as_bytes())
}

/// Explicitly tagged `[n]`.
pub fn explicit(n: u8, inner: &[u8]) -> Vec<u8> {
    tlv(ctx(n), inner)
}

/// GeneralizedTime of `unix` seconds.
pub fn generalized_time(unix: i64) -> Vec<u8> {
    let (y, mo, d, h, mi, s) = crate::time::to_civil(unix);
    tlv(GENERALIZED_TIME, format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}Z").as_bytes())
}

/// UTCTime of `unix` seconds (years 1950-2049).
pub fn utc_time(unix: i64) -> Vec<u8> {
    let (y, mo, d, h, mi, s) = crate::time::to_civil(unix);
    tlv(UTC_TIME, format!("{:02}{mo:02}{d:02}{h:02}{mi:02}{s:02}Z", y % 100).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_der_and_ber() {
        let inner = seq(&[&small(5), &oid("1.2.840.113549.1.7.2")]);
        let t = first(&inner).unwrap();
        let mut r = t.reader();
        assert_eq!(r.next().unwrap().small_uint().unwrap(), 5);
        assert_eq!(r.next().unwrap().oid().unwrap(), "1.2.840.113549.1.7.2");
        assert!(r.is_empty());
        // The same with an indefinite length and padding behind it.
        let mut ber = vec![0x30, 0x80];
        ber.extend(small(5));
        ber.extend([0x24, 0x80, 0x04, 0x01, b'a', 0x04, 0x02, b'b', b'c', 0, 0]);
        // End of contents, then padding.
        ber.extend([0, 0, 0, 0, 0]);
        let t = first(&ber).unwrap();
        assert_eq!(t.raw.len(), ber.len() - 3);
        let mut r = t.reader();
        r.next().unwrap();
        assert_eq!(r.next().unwrap().octets().unwrap(), b"abc");
        // Long lengths.
        let big = octets(&vec![7u8; 70_000]);
        assert_eq!(first(&big).unwrap().value.len(), 70_000);
        assert!(first(&big[..big.len() - 1]).is_err());
    }

    #[test]
    fn times() {
        let t = |tag, s: &str| time(&first(&tlv(tag, s.as_bytes())).unwrap()).unwrap();
        assert_eq!(t(UTC_TIME, "700101000000Z"), 0);
        assert_eq!(t(GENERALIZED_TIME, "20261121143005Z"), 1_795_271_405);
        assert_eq!(t(GENERALIZED_TIME, "20261121143005.123Z"), 1_795_271_405);
        assert_eq!(t(UTC_TIME, "261121153005+0100"), 1_795_271_405);
        assert_eq!(t(UTC_TIME, "4912310000Z"), crate::time::from_civil(2049, 12, 31) * 86400);
        let g = generalized_time(1_795_271_405);
        assert_eq!(time(&first(&g).unwrap()).unwrap(), 1_795_271_405);
    }

    /// Constructed OCTET STRINGs nested `depth` deep around "x".
    fn nested_octets(depth: usize) -> Vec<u8> {
        let core = tlv(OCTET_STRING, b"x");
        let mut headers: Vec<Vec<u8>> = Vec::with_capacity(depth);
        let mut len = core.len();
        for _ in 0..depth {
            let mut h = vec![0x24u8]; // constructed OCTET STRING
            if len < 0x80 {
                h.push(len as u8);
            } else {
                let bytes: Vec<u8> = len.to_be_bytes().iter().copied().skip_while(|&b| b == 0).collect();
                h.push(0x80 | bytes.len() as u8);
                h.extend(bytes);
            }
            len += h.len();
            headers.push(h);
        }
        let mut out: Vec<u8> = headers.into_iter().rev().flatten().collect();
        out.extend(core);
        out
    }

    #[test]
    fn deeply_nested_strings_do_not_overflow_the_stack() {
        assert_eq!(first(&nested_octets(10)).unwrap().octets().unwrap(), b"x");
        // Far deeper than any stack would survive with recursion.
        let deep = nested_octets(200_000);
        assert!(first(&deep).unwrap().octets().is_err());
        assert!(text(&first(&deep).unwrap()).is_none());
    }

    #[test]
    fn small_integers_do_not_overflow() {
        assert_eq!(first(&tlv(INTEGER, &[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])).unwrap().small_uint().unwrap(), u64::MAX);
        assert!(first(&tlv(INTEGER, &[1, 0, 0, 0, 0, 0, 0, 0, 0])).unwrap().small_uint().is_err());
    }
}
