//! A small owned PDF object model: what the editor changes or creates, and
//! how it is written. Objects read from the file (through hayro-syntax) are
//! converted to it when they are about to be changed; references stay
//! references, so nothing beyond the changed object itself is copied.

use std::fmt::Write as _;

use hayro_syntax::object::{Array, Dict as HDict, MaybeRef, Object, ObjectIdentifier};

/// An indirect object's number and generation.
pub type Id = (u32, i32);

#[derive(Debug, Clone, PartialEq)]
pub enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    /// A string (raw bytes; written literal or hex).
    Str(Vec<u8>),
    Name(Vec<u8>),
    Array(Vec<Obj>),
    Dict(Dict),
    Ref(u32, i32),
    /// Only as an indirect object: dictionary and (unencoded or already
    /// encoded, as its `/Filter` says) data. `/Length` is written for it.
    Stream(Dict, Vec<u8>),
}

/// A dictionary, keeping the order of its entries.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dict(pub Vec<(Vec<u8>, Obj)>);

impl Dict {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn get(&self, key: &str) -> Option<&Obj> {
        self.0.iter().find(|(k, _)| k == key.as_bytes()).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Obj> {
        self.0.iter_mut().find(|(k, _)| k == key.as_bytes()).map(|(_, v)| v)
    }

    /// Set (replace or append) an entry.
    pub fn set(&mut self, key: &str, value: Obj) {
        match self.get_mut(key) {
            Some(v) => *v = value,
            None => self.0.push((key.as_bytes().to_vec(), value)),
        }
    }

    pub fn with(mut self, key: &str, value: Obj) -> Self {
        self.set(key, value);
        self
    }

    pub fn remove(&mut self, key: &str) -> Option<Obj> {
        let i = self.0.iter().position(|(k, _)| k == key.as_bytes())?;
        Some(self.0.remove(i).1)
    }

    pub fn name(&self, key: &str) -> Option<&[u8]> {
        match self.get(key)? {
            Obj::Name(n) => Some(n),
            _ => None,
        }
    }
}

impl Obj {
    pub fn name(s: &str) -> Obj {
        Obj::Name(s.as_bytes().to_vec())
    }

    pub fn reference(id: Id) -> Obj {
        Obj::Ref(id.0, id.1)
    }

    pub fn num(v: f64) -> Obj {
        if v.fract() == 0.0 && v.abs() < 1e15 {
            Obj::Int(v as i64)
        } else {
            Obj::Real(v)
        }
    }

    pub fn nums(v: &[f64]) -> Obj {
        Obj::Array(v.iter().map(|&x| Obj::num(x)).collect())
    }

    /// A text string: PDFDocEncoding for printable ASCII, else UTF-16BE
    /// with a byte order mark.
    pub fn text(s: &str) -> Obj {
        Obj::Str(text_bytes(s))
    }

    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Obj::Dict(d) | Obj::Stream(d, _) => Some(d),
            _ => None,
        }
    }

    pub fn as_dict_mut(&mut self) -> Option<&mut Dict> {
        match self {
            Obj::Dict(d) | Obj::Stream(d, _) => Some(d),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Obj::Int(i) => Some(i as f64),
            Obj::Real(r) => Some(r),
            _ => None,
        }
    }

    pub fn as_ref_id(&self) -> Option<Id> {
        match *self {
            Obj::Ref(n, g) => Some((n, g)),
            _ => None,
        }
    }
}

/// PDFDocEncoding (PDF 32000-1 Annex D.3) where it differs from Latin-1:
/// codes 0x18..=0x1F and 0x80..=0xA0. `None`: the code is undefined.
const PDF_DOC_HIGH: [Option<char>; 33] = [
    Some('\u{2022}'), // 80 bullet
    Some('\u{2020}'), // 81 dagger
    Some('\u{2021}'), // 82 daggerdbl
    Some('\u{2026}'), // 83 ellipsis
    Some('\u{2014}'), // 84 emdash
    Some('\u{2013}'), // 85 endash
    Some('\u{0192}'), // 86 florin
    Some('\u{2044}'), // 87 fraction
    Some('\u{2039}'), // 88 guilsinglleft
    Some('\u{203A}'), // 89 guilsinglright
    Some('\u{2212}'), // 8A minus
    Some('\u{2030}'), // 8B perthousand
    Some('\u{201E}'), // 8C quotedblbase
    Some('\u{201C}'), // 8D quotedblleft
    Some('\u{201D}'), // 8E quotedblright
    Some('\u{2018}'), // 8F quoteleft
    Some('\u{2019}'), // 90 quoteright
    Some('\u{201A}'), // 91 quotesinglbase
    Some('\u{2122}'), // 92 trademark
    Some('\u{FB01}'), // 93 fi
    Some('\u{FB02}'), // 94 fl
    Some('\u{0141}'), // 95 Lslash
    Some('\u{0152}'), // 96 OE
    Some('\u{0160}'), // 97 Scaron
    Some('\u{0178}'), // 98 Ydieresis
    Some('\u{017D}'), // 99 Zcaron
    Some('\u{0131}'), // 9A dotlessi
    Some('\u{0142}'), // 9B lslash
    Some('\u{0153}'), // 9C oe
    Some('\u{0161}'), // 9D scaron
    Some('\u{017E}'), // 9E zcaron
    None,             // 9F
    Some('\u{20AC}'), // A0 Euro
];

/// Codes 0x18..=0x1F: the spacing accents.
const PDF_DOC_ACCENTS: [char; 8] = [
    '\u{02D8}', // breve
    '\u{02C7}', // caron
    '\u{02C6}', // circumflex
    '\u{02D9}', // dotaccent
    '\u{02DD}', // hungarumlaut
    '\u{02DB}', // ogonek
    '\u{02DA}', // ring
    '\u{02DC}', // tilde
];

/// The character of a PDFDocEncoding code (`None`: undefined).
pub fn pdf_doc_char(c: u8) -> Option<char> {
    match c {
        0x09 | 0x0a | 0x0d => Some(c as char),
        0x18..=0x1f => Some(PDF_DOC_ACCENTS[(c - 0x18) as usize]),
        0x20..=0x7e => Some(c as char),
        0x80..=0xa0 => PDF_DOC_HIGH[(c - 0x80) as usize],
        0xad => None,
        0xa1..=0xff => Some(c as char),
        _ => None,
    }
}

/// The PDFDocEncoding code of `c`, if it has one.
pub fn pdf_doc_code(c: char) -> Option<u8> {
    let u = c as u32;
    match u {
        0x09 | 0x0a | 0x0d | 0x20..=0x7e => return Some(u as u8),
        0xa1..=0xff if u != 0xad => return Some(u as u8),
        _ => {}
    }
    if let Some(i) = PDF_DOC_ACCENTS.iter().position(|&a| a == c) {
        return Some(0x18 + i as u8);
    }
    PDF_DOC_HIGH.iter().position(|&a| a == Some(c)).map(|i| 0x80 + i as u8)
}

/// Bytes of a PDF text string for `s`: PDFDocEncoding when every
/// character has a code there, else UTF-16BE with a byte order mark.
pub fn text_bytes(s: &str) -> Vec<u8> {
    let doc: Option<Vec<u8>> = s.chars().map(pdf_doc_code).collect();
    match doc {
        // A PDFDocEncoding string must not start like a byte order mark.
        Some(b) if !b.starts_with(&[0xfe, 0xff]) && !b.starts_with(&[0xef, 0xbb, 0xbf]) => b,
        _ => {
            let mut out = vec![0xfe, 0xff];
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
            out
        }
    }
}

/// The text of a PDF text string (UTF-16BE with a byte order mark, UTF-8
/// with one, or PDFDocEncoding). Undefined PDFDocEncoding codes are read as
/// the Latin-1 character of the byte.
pub fn decode_text(b: &[u8]) -> String {
    if b.len() >= 2 && b[0] == 0xfe && b[1] == 0xff {
        let units: Vec<u16> = b[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if b.len() >= 3 && b[..3] == [0xef, 0xbb, 0xbf] {
        return String::from_utf8_lossy(&b[3..]).into_owned();
    }
    b.iter().map(|&c| pdf_doc_char(c).unwrap_or(c as char)).collect()
}

// ------------------------------------------------------------------ writing

fn is_regular(b: u8) -> bool {
    (0x21..=0x7e).contains(&b) && !b"()<>[]{}/%#".contains(&b)
}

pub fn write_name(out: &mut Vec<u8>, n: &[u8]) {
    out.push(b'/');
    for &b in n {
        if is_regular(b) {
            out.push(b);
        } else {
            let _ = write!(Hex(out), "#{b:02X}");
        }
    }
}

struct Hex<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for Hex<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// A real number: the shortest decimal that reads back as `v`, never in
/// exponent notation (PDF has none). Values beyond the range of PDF reals
/// in practice (|v| >= 1e15) are clamped to it.
pub fn write_real(out: &mut Vec<u8>, v: f64) {
    let v = if v.is_finite() { v.clamp(-1e15, 1e15) } else { 0.0 };
    if v.fract() == 0.0 {
        let _ = write!(Hex(out), "{}", v as i64);
        return;
    }
    // `Display` for f64 is the shortest round-trip form, without exponent.
    let s = format!("{v}");
    out.extend_from_slice(s.as_bytes());
}

pub fn write_string(out: &mut Vec<u8>, s: &[u8]) {
    let literal = s.iter().all(|&b| (0x20..0x7f).contains(&b));
    if literal {
        out.push(b'(');
        for &b in s {
            if matches!(b, b'(' | b')' | b'\\') {
                out.push(b'\\');
            }
            out.push(b);
        }
        out.push(b')');
    } else {
        out.push(b'<');
        for &b in s {
            let _ = write!(Hex(out), "{b:02X}");
        }
        out.push(b'>');
    }
}

pub fn write_obj(out: &mut Vec<u8>, o: &Obj) {
    match o {
        Obj::Null => out.extend_from_slice(b"null"),
        Obj::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Obj::Int(i) => {
            let _ = write!(Hex(out), "{i}");
        }
        Obj::Real(r) => write_real(out, *r),
        Obj::Str(s) => write_string(out, s),
        Obj::Name(n) => write_name(out, n),
        Obj::Array(a) => {
            out.push(b'[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_obj(out, v);
            }
            out.push(b']');
        }
        Obj::Dict(d) => write_dict(out, d, None),
        Obj::Ref(n, g) => {
            let _ = write!(Hex(out), "{n} {g} R");
        }
        Obj::Stream(d, data) => {
            write_dict(out, d, Some(data.len()));
            out.extend_from_slice(b"\nstream\n");
            out.extend_from_slice(data);
            out.extend_from_slice(b"\nendstream");
        }
    }
}

fn write_dict(out: &mut Vec<u8>, d: &Dict, length: Option<usize>) {
    out.extend_from_slice(b"<<");
    for (k, v) in &d.0 {
        if length.is_some() && k == b"Length" {
            continue;
        }
        write_name(out, k);
        out.push(b' ');
        write_obj(out, v);
    }
    if let Some(n) = length {
        let _ = write!(Hex(out), "/Length {n}");
    }
    out.extend_from_slice(b">>");
}

/// `N G obj ... endobj` for `o`.
pub fn write_indirect(out: &mut Vec<u8>, id: Id, o: &Obj) {
    let _ = write!(Hex(out), "{} {} obj\n", id.0, id.1);
    write_obj(out, o);
    out.extend_from_slice(b"\nendobj\n");
}

// ------------------------------------------------------------------ reading

/// The owned form of an object of the file. Indirect references stay
/// references; a stream (which can only be indirect) becomes `Null` (the
/// editor never copies streams).
pub fn from_maybe_ref(o: MaybeRef<Object<'_>>, depth: u32) -> Obj {
    match o {
        MaybeRef::Ref(r) => Obj::Ref(r.obj_number, r.gen_number),
        MaybeRef::NotRef(o) => from_object(o, depth),
    }
}

pub fn from_object(o: Object<'_>, depth: u32) -> Obj {
    if depth > 64 {
        return Obj::Null;
    }
    match o {
        Object::Null(_) => Obj::Null,
        Object::Boolean(b) => Obj::Bool(b),
        Object::Number(n) => {
            let v = n.as_f64();
            if v.fract() == 0.0 && v.abs() < 1e15 {
                Obj::Int(v as i64)
            } else {
                Obj::Real(v)
            }
        }
        Object::String(s) => Obj::Str(s.as_bytes().to_vec()),
        Object::Name(n) => Obj::Name(n.as_ref().to_vec()),
        Object::Dict(d) => Obj::Dict(from_dict(&d, depth + 1)),
        Object::Array(a) => from_array(&a, depth + 1),
        Object::Stream(_) => Obj::Null,
    }
}

pub fn from_dict(d: &HDict<'_>, depth: u32) -> Dict {
    // `entries` sorts by key; the file's order is not kept (it means nothing).
    Dict(d.entries().map(|(k, v)| (k.as_ref().to_vec(), from_maybe_ref(v, depth))).collect())
}

pub fn from_array(a: &Array<'_>, depth: u32) -> Obj {
    Obj::Array(a.raw_iter().map(|v| from_maybe_ref(v, depth)).collect())
}

pub fn ident(id: Id) -> ObjectIdentifier {
    ObjectIdentifier::new(id.0, id.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(o: &Obj) -> String {
        let mut v = Vec::new();
        write_obj(&mut v, o);
        String::from_utf8(v).unwrap()
    }

    #[test]
    fn writes_objects() {
        let d = Dict::new()
            .with("Type", Obj::name("Annot"))
            .with("Rect", Obj::nums(&[1.0, 2.5, -3.25, 1.0 / 3.0]))
            .with("T", Obj::text("a(b)\\"))
            .with("N", Obj::name("A B#"))
            .with("P", Obj::Ref(4, 0));
        assert_eq!(
            s(&Obj::Dict(d)),
            "<</Type /Annot/Rect [1 2.5 -3.25 0.3333333333333333]/T (a\\(b\\)\\\\)/N /A#20B#23/P 4 0 R>>"
        );
        assert_eq!(s(&Obj::text("Čađ")), "<FEFF010C0061 0111>".replace(' ', ""));
        assert_eq!(s(&Obj::Stream(Dict::new().with("Length", Obj::Int(99)), b"abc".to_vec())), "<</Length 3>>\nstream\nabc\nendstream");
        assert_eq!(decode_text(&text_bytes("Čađ")), "Čađ");
        assert_eq!(decode_text(b"plain"), "plain");
    }

    #[test]
    fn reals_keep_their_precision() {
        assert_eq!(s(&Obj::Real(-0.00001)), "-0.00001");
        assert_eq!(s(&Obj::Real(0.00002)), "0.00002", "small values are not rounded to 0");
        assert_eq!(s(&Obj::Real(1e-7)), "0.0000001", "no exponent notation");
        assert_eq!(s(&Obj::Real(-0.0)), "0");
        assert_eq!(s(&Obj::Real(612.5)), "612.5");
        assert_eq!(s(&Obj::Real(f64::NAN)), "0");
        for v in [std::f64::consts::FRAC_1_SQRT_2, -0.000123456789, 1234.000001] {
            assert_eq!(s(&Obj::Real(v)).parse::<f64>().unwrap(), v, "round trip of {v}");
        }
    }

    #[test]
    fn pdf_doc_encoding_both_ways() {
        // The codes Latin-1 gets wrong: Š š Ž ž Ł ł … ™ „ and the accents.
        let cases = [
            (0x97u8, 'Š'),
            (0x9d, 'š'),
            (0x99, 'Ž'),
            (0x9e, 'ž'),
            (0x95, 'Ł'),
            (0x9b, 'ł'),
            (0x83, '…'),
            (0x92, '™'),
            (0x8c, '„'),
            (0x8d, '“'),
            (0xa0, '€'),
            (0x19, 'ˇ'),
            (0x18, '˘'),
            (0x1f, '˜'),
            (0xe9, 'é'),
        ];
        for (code, c) in cases {
            assert_eq!(pdf_doc_char(code), Some(c), "code {code:#x}");
            assert_eq!(pdf_doc_code(c), Some(code), "char {c}");
        }
        assert_eq!(pdf_doc_char(0x9f), None);
        assert_eq!(pdf_doc_char(0xad), None);
        // Existing text in PDFDocEncoding reads right and is written back
        // unchanged (not as C1 control characters).
        let existing = b"\x97ibenik \x99upanja \x9el\x9dica\x83 \x8cnavod\x8d \x92";
        let text = decode_text(existing);
        assert_eq!(text, "Šibenik Županja žlšica… „navod“ ™");
        assert!(!text.chars().any(|c| ('\u{80}'..='\u{9f}').contains(&c)));
        assert_eq!(text_bytes(&text), existing.to_vec());
        // Not representable: UTF-16BE with a byte order mark.
        assert_eq!(text_bytes("čć"), vec![0xfe, 0xff, 0x01, 0x0d, 0x01, 0x07]);
        assert_eq!(text_bytes("Ćevapi")[..2], [0xfe, 0xff]);
        assert_eq!(text_bytes("\u{0}x")[..2], [0xfe, 0xff], "undefined codes are not written raw");
        // A PDFDocEncoding string that would look like a byte order mark.
        assert_eq!(decode_text(&text_bytes("þÿab")), "þÿab");
    }
}
