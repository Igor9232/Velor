//! The PDF side of signing: the signature field and widget (new, or an
//! existing empty signature field), its appearance, the signature
//! dictionary with a `/Contents` placeholder, the `/ByteRange` patched once
//! the update is laid out, and validation data (`/DSS`); all appended to the
//! unchanged file as an incremental update (objects, a cross-reference
//! table or stream in the style of the file's last section, a trailer with
//! `/Prev`).
//!
//! Only what the verifier's change classifier (`pdf.rs`) accepts as
//! "signatures added" is rewritten, so earlier signatures stay valid: the
//! catalog (only its `/AcroForm`, `/DSS`, `/Extensions`, and `/Perms` for a
//! certification, which is always the first signature), the form
//! dictionary (only `/Fields` and `/SigFlags`), the page's `/Annots` (only
//! the new widget added), and an existing signature field (only `/V` and
//! `/AP`).

pub mod appearance;

use pdfrust_annot::{Security, SecurityError};

use std::collections::HashSet;
use std::fmt::Write as _;

use hayro_syntax::object::{Array, Dict as HDict, MaybeRef, Name, Object, ObjectIdentifier};
use hayro_syntax::reader::{Reader, ReaderExt};
use hayro_syntax::Pdf;

use crate::signer::SignError;

/// An indirect object's number and generation.
pub(crate) type Id = (u32, i32);

// ------------------------------------------------------------ object model

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Str(Vec<u8>),
    Name(Vec<u8>),
    Array(Vec<Obj>),
    Dict(Dict),
    Ref(u32, i32),
    /// Dictionary and data as its `/Filter` says (`/Length` is written).
    Stream(Dict, Vec<u8>),
    /// Already serialized.
    Raw(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Dict(pub Vec<(Vec<u8>, Obj)>);

impl Dict {
    pub fn new() -> Self {
        Dict(Vec::new())
    }
    pub fn get(&self, key: &str) -> Option<&Obj> {
        self.0.iter().find(|(k, _)| k == key.as_bytes()).map(|(_, v)| v)
    }
    pub fn set(&mut self, key: &str, value: Obj) {
        match self.0.iter_mut().find(|(k, _)| k == key.as_bytes()) {
            Some((_, v)) => *v = value,
            None => self.0.push((key.as_bytes().to_vec(), value)),
        }
    }
    pub fn with(mut self, key: &str, value: Obj) -> Self {
        self.set(key, value);
        self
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
    pub fn r(id: Id) -> Obj {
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
    pub fn text(s: &str) -> Obj {
        Obj::Str(text_bytes(s))
    }
    pub fn as_ref_id(&self) -> Option<Id> {
        match *self {
            Obj::Ref(n, g) => Some((n, g)),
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
}

/// PDFDocEncoding of `c` where it differs from Latin-1 (0x80..=0xA0).
fn pdf_doc_code(c: char) -> Option<u8> {
    const HIGH: [char; 33] = [
        '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}', '\u{2044}', '\u{2039}', '\u{203A}', '\u{2212}',
        '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}', '\u{0141}',
        '\u{0152}', '\u{0160}', '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}', '\u{0153}', '\u{0161}', '\u{017E}', '\u{FFFF}', '\u{20AC}',
    ];
    let u = c as u32;
    match u {
        0x0a | 0x0d | 0x09 | 0x20..=0x7e => Some(u as u8),
        0xa1..=0xff if u != 0xad => Some(u as u8),
        _ => HIGH.iter().position(|&h| h == c && h != '\u{FFFF}').map(|i| 0x80 + i as u8),
    }
}

/// A PDF text string: PDFDocEncoding when possible, else UTF-16BE with a
/// byte order mark.
pub(crate) fn text_bytes(s: &str) -> Vec<u8> {
    match s.chars().map(pdf_doc_code).collect::<Option<Vec<u8>>>() {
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

fn is_regular(b: u8) -> bool {
    (0x21..=0x7e).contains(&b) && !b"()<>[]{}/%#".contains(&b)
}

fn put(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
}

pub(crate) fn write_name(out: &mut Vec<u8>, n: &[u8]) {
    out.push(b'/');
    for &b in n {
        if is_regular(b) {
            out.push(b);
        } else {
            put(out, &format!("#{b:02X}"));
        }
    }
}

pub(crate) fn write_real(out: &mut Vec<u8>, v: f64) {
    let v = if v.is_finite() { v.clamp(-1e15, 1e15) } else { 0.0 };
    if v.fract() == 0.0 {
        put(out, &format!("{}", v as i64));
    } else {
        put(out, &format!("{v}"));
    }
}

pub(crate) fn write_string(out: &mut Vec<u8>, s: &[u8]) {
    if s.iter().all(|&b| (0x20..0x7f).contains(&b)) {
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
            put(out, &format!("{b:02X}"));
        }
        out.push(b'>');
    }
}

pub(crate) fn write_obj(out: &mut Vec<u8>, o: &Obj) {
    match o {
        Obj::Null => put(out, "null"),
        Obj::Bool(b) => put(out, if *b { "true" } else { "false" }),
        Obj::Int(i) => put(out, &i.to_string()),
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
        Obj::Ref(n, g) => put(out, &format!("{n} {g} R")),
        Obj::Stream(d, data) => {
            write_dict(out, d, Some(data.len()));
            put(out, "\nstream\n");
            out.extend_from_slice(data);
            put(out, "\nendstream");
        }
        Obj::Raw(b) => out.extend_from_slice(b),
    }
}

fn write_dict(out: &mut Vec<u8>, d: &Dict, length: Option<usize>) {
    put(out, "<<");
    for (k, v) in &d.0 {
        if length.is_some() && k == b"Length" {
            continue;
        }
        write_name(out, k);
        out.push(b' ');
        write_obj(out, v);
    }
    if let Some(n) = length {
        put(out, &format!("/Length {n}"));
    }
    put(out, ">>");
}

fn write_indirect(out: &mut Vec<u8>, id: Id, o: &Obj) {
    put(out, &format!("{} {} obj\n", id.0, id.1));
    write_obj(out, o);
    put(out, "\nendobj\n");
}

/// `o` (indirect object `id`) with its strings and stream data encrypted
/// with the document's key (standard security handler). `Raw` objects (the
/// signature dictionary) were encrypted when they were serialized.
pub(crate) fn encrypt_obj(sec: &Security, id: Id, o: &Obj) -> Obj {
    match o {
        Obj::Str(s) => Obj::Str(sec.encrypt_string(id, s)),
        Obj::Array(a) => Obj::Array(a.iter().map(|v| encrypt_obj(sec, id, v)).collect()),
        Obj::Dict(d) => Obj::Dict(encrypt_dict(sec, id, d)),
        Obj::Stream(d, data) => Obj::Stream(encrypt_dict(sec, id, d), sec.encrypt_stream(id, data, d.name("Type") == Some(b"Metadata"))),
        o => o.clone(),
    }
}

fn encrypt_dict(sec: &Security, id: Id, d: &Dict) -> Dict {
    Dict(d.0.iter().map(|(k, v)| (k.clone(), encrypt_obj(sec, id, v))).collect())
}

/// zlib-compressed `data` (`/FlateDecode`).
pub(crate) fn deflate(data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

/// A compressed stream object.
pub(crate) fn flate_stream(dict: Dict, data: &[u8]) -> Obj {
    Obj::Stream(dict.with("Filter", Obj::name("FlateDecode")), deflate(data))
}

// ------------------------------------------------------------ reading

fn from_maybe_ref(o: MaybeRef<Object<'_>>, depth: u32) -> Obj {
    match o {
        MaybeRef::Ref(r) => Obj::Ref(r.obj_number, r.gen_number),
        MaybeRef::NotRef(o) => from_object(o, depth),
    }
}

fn from_object(o: Object<'_>, depth: u32) -> Obj {
    if depth > 64 {
        return Obj::Null;
    }
    match o {
        Object::Null(_) => Obj::Null,
        Object::Boolean(b) => Obj::Bool(b),
        Object::Number(n) => Obj::num(n.as_f64()),
        Object::String(s) => Obj::Str(s.as_bytes().to_vec()),
        Object::Name(n) => Obj::Name(n.as_ref().to_vec()),
        Object::Dict(d) => Obj::Dict(from_dict(&d, depth + 1)),
        Object::Array(a) => Obj::Array(a.raw_iter().map(|v| from_maybe_ref(v, depth + 1)).collect()),
        // Streams are never copied (they are only indirect).
        Object::Stream(_) => Obj::Null,
    }
}

fn from_dict(d: &HDict<'_>, depth: u32) -> Dict {
    Dict(d.entries().map(|(k, v)| (k.as_ref().to_vec(), from_maybe_ref(v, depth))).collect())
}

pub(crate) fn ident(id: Id) -> ObjectIdentifier {
    ObjectIdentifier::new(id.0, id.1)
}

/// The last cross-reference section and what the chain of sections says.
#[derive(Debug, Clone)]
pub(crate) struct Trailer {
    pub xref_offset: usize,
    /// The last section is a cross-reference stream.
    pub stream: bool,
    pub size: u32,
    /// Above every object number any section lists.
    pub next_free: u32,
    pub root: Id,
    pub info: Option<Id>,
    pub id: Option<(Vec<u8>, Vec<u8>)>,
    pub encrypted: bool,
    /// `/Encrypt` of the newest section that has it (a reference, or the
    /// dictionary as written): repeated in the update's trailer.
    pub encrypt: Option<Obj>,
}

struct Section {
    dict: Dict,
    stream: bool,
    end: u32,
}

fn read_int(r: &mut Reader<'_>) -> Option<i64> {
    r.skip_white_spaces_and_comments();
    r.read_without_context::<i64>()
}

fn find_from(data: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    data.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

fn read_section(data: &[u8], off: usize) -> Option<Section> {
    let mut r = Reader::new(data);
    r.jump(off);
    r.skip_white_spaces_and_comments();
    if r.forward_tag(b"xref").is_some() {
        let mut end = 0u32;
        let mut trailer_at = None;
        for _ in 0..1_000_000 {
            r.skip_white_spaces_and_comments();
            if r.peek_tag(b"trailer").is_some() {
                trailer_at = Some(r.offset());
                break;
            }
            let (Some(first), Some(count)) = (read_int(&mut r), read_int(&mut r)) else { break };
            if first < 0 || count < 0 || first + count > u32::MAX as i64 {
                break;
            }
            if count > 0 {
                end = end.max((first + count) as u32);
            }
            let mut ok = true;
            for _ in 0..count {
                if read_int(&mut r).is_none() || read_int(&mut r).is_none() {
                    ok = false;
                    break;
                }
                r.skip_white_spaces();
                if !matches!(r.read_byte(), Some(b'n' | b'f')) {
                    ok = false;
                    break;
                }
            }
            if !ok {
                break;
            }
        }
        let t = trailer_at.or_else(|| find_from(data, off, b"trailer"))?;
        let mut r = Reader::new(data);
        r.jump(t + 7);
        r.skip_white_spaces_and_comments();
        let d = r.read_without_context::<HDict<'_>>()?;
        return Some(Section { dict: from_dict(&d, 0), stream: false, end });
    }
    r.read_without_context::<ObjectIdentifier>()?;
    r.skip_white_spaces_and_comments();
    let d = r.read_without_context::<HDict<'_>>()?;
    let dict = from_dict(&d, 0);
    if dict.name("Type") != Some(b"XRef") {
        return None;
    }
    let size = dict.get("Size").and_then(Obj::as_f64).unwrap_or(0.0).max(0.0) as u64;
    let mut end = 0u64;
    match dict.get("Index") {
        Some(Obj::Array(a)) => {
            let v: Vec<u64> = a.iter().filter_map(Obj::as_f64).map(|x| x.max(0.0) as u64).collect();
            for p in v.chunks_exact(2) {
                if p[1] > 0 {
                    end = end.max(p[0] + p[1]);
                }
            }
        }
        _ => end = size,
    }
    Some(Section { dict, stream: true, end: end.min(u32::MAX as u64) as u32 })
}

fn offset_of(d: &Dict, key: &str, len: usize) -> Option<usize> {
    let v = d.get(key)?.as_f64()?;
    (v > 0.0 && (v as usize) < len).then_some(v as usize)
}

pub(crate) fn read_trailer(data: &[u8]) -> Result<Trailer, SignError> {
    let damaged = || SignError::Document("the cross-reference data of this file is damaged".into());
    let from = data.len().saturating_sub(64 * 1024);
    let sx = data[from..].windows(9).rposition(|w| w == b"startxref").map(|p| p + from).ok_or_else(damaged)?;
    let mut r = Reader::new(data);
    r.jump(sx + 9);
    r.skip_white_spaces_and_comments();
    let off = r.read_without_context::<i64>().filter(|&o| o > 0 && (o as usize) < data.len()).ok_or_else(damaged)? as usize;
    let last = read_section(data, off).ok_or_else(damaged)?;
    let mut t = Trailer { xref_offset: off, stream: last.stream, size: 0, next_free: 0, root: (0, 0), info: None, id: None, encrypted: false, encrypt: None };
    let mut root = None;
    let mut visited = HashSet::new();
    let mut next = Some((off, last));
    let mut sections = 0;
    while let Some((at, s)) = next.take() {
        visited.insert(at);
        sections += 1;
        let d = &s.dict;
        let size = d.get("Size").and_then(Obj::as_f64).filter(|&v| v > 0.0 && v < u32::MAX as f64).map(|v| v as u32);
        if sections == 1 && size.is_none() {
            return Err(damaged());
        }
        t.size = t.size.max(size.unwrap_or(0));
        t.next_free = t.next_free.max(s.end);
        if root.is_none() {
            root = d.get("Root").and_then(Obj::as_ref_id);
        }
        if t.info.is_none() {
            t.info = d.get("Info").and_then(Obj::as_ref_id);
        }
        if t.id.is_none() {
            if let Some(Obj::Array(a)) = d.get("ID") {
                if let (Some(Obj::Str(a0)), Some(Obj::Str(a1))) = (a.first(), a.get(1)) {
                    t.id = Some((a0.clone(), a1.clone()));
                }
            }
        }
        if let Some(e) = d.get("Encrypt").filter(|e| !matches!(e, Obj::Null)) {
            t.encrypted = true;
            if t.encrypt.is_none() {
                t.encrypt = Some(e.clone());
            }
        }
        if let Some(x) = offset_of(d, "XRefStm", data.len()) {
            if visited.insert(x) {
                if let Some(xs) = read_section(data, x) {
                    t.next_free = t.next_free.max(xs.end);
                    t.size = t.size.max(xs.dict.get("Size").and_then(Obj::as_f64).unwrap_or(0.0).max(0.0) as u32);
                }
            }
        }
        if sections < 4096 {
            if let Some(p) = offset_of(d, "Prev", data.len()).filter(|p| !visited.contains(p)) {
                next = read_section(data, p).map(|s| (p, s));
            }
        }
    }
    t.root = root.ok_or_else(damaged)?;
    t.next_free = t.next_free.max(t.size).max(1);
    Ok(t)
}

// ------------------------------------------------------------ document

/// A page as signing needs it.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct PageInfo {
    pub id: Id,
    /// The crop box (what is shown), in default user space.
    pub crop: [f64; 4],
    /// `/Rotate`, 0/90/180/270.
    pub rotate: u16,
}

/// A terminal form field.
#[derive(Debug, Clone)]
pub(crate) struct FieldInfo {
    /// Fully qualified name.
    pub name: String,
    pub id: Id,
    /// `/FT`, inherited.
    pub ft: Option<Vec<u8>>,
    /// The widgets (the field itself when they are merged).
    pub widgets: Vec<Id>,
    /// `/V` (signature fields: the signature dictionary's identifier, or
    /// the field's own for a direct value).
    pub value: Option<Obj>,
    /// `/Lock` of a signature field.
    pub lock: Option<Dict>,
}

impl FieldInfo {
    pub fn is_signature(&self) -> bool {
        self.ft.as_deref() == Some(b"Sig")
    }
}

pub(crate) struct Doc {
    pub pdf: Pdf,
    pub trailer: Trailer,
    /// An encrypted document opened with its password: what new objects
    /// are encrypted with.
    pub security: Option<Security>,
    pub pages: Vec<PageInfo>,
    /// The first free object number.
    pub next: u32,
}

const MAX_DEPTH: u32 = 32;
const MAX_FIELDS: usize = 100_000;

impl Doc {
    pub fn open(data: &[u8]) -> Result<Doc, SignError> {
        Self::open_inner(data, None)
    }

    /// [`Doc::open`] for an encrypted document: `password` (user or owner)
    /// opens it, and new objects are encrypted with its key (standard
    /// security handler; RC4 or AES).
    pub fn open_with_password(data: &[u8], password: &[u8]) -> Result<Doc, SignError> {
        Self::open_inner(data, Some(password))
    }

    fn open_inner(data: &[u8], password: Option<&[u8]>) -> Result<Doc, SignError> {
        let trailer = read_trailer(data)?;
        let pdf = match password {
            Some(pw) => Pdf::new_with_password(data.to_vec(), &String::from_utf8_lossy(pw)),
            None => Pdf::new(data.to_vec()),
        }
        .map_err(|e| match e {
            hayro_syntax::LoadPdfError::Decryption(_) => SignError::Document("the document is encrypted and the password does not open it".into()),
            e => SignError::Document(format!("the file cannot be read as PDF ({e:?})")),
        })?;
        let mut pages = Vec::new();
        for (i, p) in pdf.pages().iter().enumerate() {
            let id = p.raw().obj_id().map(|o| (o.obj_number, o.gen_number)).ok_or_else(|| SignError::Document(format!("page {} is not an indirect object", i + 1)))?;
            let c = p.crop_box();
            let rotate = match p.rotation() {
                hayro_syntax::page::Rotation::None => 0,
                hayro_syntax::page::Rotation::Horizontal => 90,
                hayro_syntax::page::Rotation::Flipped => 180,
                hayro_syntax::page::Rotation::FlippedHorizontal => 270,
            };
            pages.push(PageInfo { id, crop: [c.x0.min(c.x1), c.y0.min(c.y1), c.x0.max(c.x1), c.y0.max(c.y1)], rotate });
        }
        let encrypted = trailer.encrypted || pdf.xref().is_encrypted();
        let mut next = trailer.next_free.max(1);
        for _ in 0..4096 {
            if !(0..4).any(|g| pdf.xref().get::<Object<'_>>(ObjectIdentifier::new(next, g)).is_some()) {
                break;
            }
            next += 1;
        }
        let security = match (encrypted, password) {
            (true, Some(pw)) => Some(security_of(data, &trailer, pw)?),
            _ => None,
        };
        let mut d = Doc { pdf, trailer, security, pages, next };
        d.trailer.encrypted = encrypted;
        Ok(d)
    }

    pub fn data(&self) -> &[u8] {
        self.pdf.data().as_ref()
    }

    pub fn hdict(&self, id: Id) -> Option<HDict<'_>> {
        self.pdf.xref().get::<HDict>(ident(id))
    }

    /// An object of the file in owned form (streams: `Null`).
    pub fn get(&self, id: Id) -> Option<Obj> {
        self.pdf.xref().get::<Object>(ident(id)).map(|o| from_object(o, 0))
    }

    pub fn get_dict(&self, id: Id) -> Option<Dict> {
        self.hdict(id).map(|d| from_dict(&d, 0))
    }

    /// `o`, or the object it refers to.
    pub fn resolve(&self, o: &Obj) -> Option<Obj> {
        match o {
            Obj::Ref(n, g) => self.get((*n, *g)),
            other => Some(other.clone()),
        }
    }

    pub fn catalog(&self) -> Result<Dict, SignError> {
        self.get_dict(self.trailer.root).ok_or_else(|| SignError::Document("the document catalog cannot be read".into()))
    }

    /// Header version or the catalog's `/Version`, as (major, minor).
    pub fn version(&self) -> (u8, u8) {
        let data = self.data();
        let mut v = (1, 4);
        if let Some(p) = data.get(..1024).and_then(|h| h.windows(5).position(|w| w == b"%PDF-")) {
            if let (Some(a), Some(b)) = (data.get(p + 5), data.get(p + 7)) {
                if a.is_ascii_digit() && b.is_ascii_digit() {
                    v = (a - b'0', b - b'0');
                }
            }
        }
        if let Ok(c) = self.catalog() {
            if let Some(n) = c.name("Version") {
                if n.len() == 3 && n[0].is_ascii_digit() && n[2].is_ascii_digit() {
                    v = v.max((n[0] - b'0', n[2] - b'0'));
                }
            }
        }
        v
    }

    /// The terminal fields of the form.
    pub fn fields(&self) -> Vec<FieldInfo> {
        let mut out = Vec::new();
        let Some(form) = self.pdf.xref().get::<HDict>(ident(self.trailer.root)).and_then(|c| c.get::<HDict>(b"AcroForm")) else { return out };
        let Some(fields) = form.get::<Array>(b"Fields") else { return out };
        let mut seen = HashSet::new();
        for f in fields.raw_iter() {
            if let MaybeRef::Ref(r) = f {
                self.walk((r.obj_number, r.gen_number), "", None, 0, &mut seen, &mut out);
            }
        }
        out
    }

    fn walk(&self, id: Id, parent: &str, ft: Option<Vec<u8>>, depth: u32, seen: &mut HashSet<Id>, out: &mut Vec<FieldInfo>) {
        if depth > MAX_DEPTH || seen.len() > MAX_FIELDS || !seen.insert(id) {
            return;
        }
        let Some(d) = self.hdict(id) else { return };
        let partial = d.get::<hayro_syntax::object::String>(b"T").map(|t| crate::pdf::text(t.as_bytes()));
        let name = match (&partial, parent.is_empty()) {
            (Some(p), true) => p.clone(),
            (Some(p), false) => format!("{parent}.{p}"),
            (None, _) => parent.to_owned(),
        };
        let ft = d.get::<Name>(b"FT").map(|n| n.as_ref().to_vec()).or(ft);
        let mut widgets = Vec::new();
        if let Some(kids) = d.get::<Array>(b"Kids") {
            let mut field_kids = false;
            for k in kids.raw_iter() {
                let MaybeRef::Ref(r) = k else { continue };
                let kid = (r.obj_number, r.gen_number);
                let Some(kd) = self.hdict(kid) else { continue };
                if kd.contains_key(b"T") || kd.contains_key(b"FT") || kd.contains_key(b"Kids") {
                    field_kids = true;
                    self.walk(kid, &name, ft.clone(), depth + 1, seen, out);
                } else {
                    widgets.push(kid);
                }
            }
            if field_kids {
                return;
            }
        }
        if widgets.is_empty() {
            widgets.push(id);
        }
        let value = d.get_raw::<Object>(b"V").map(|v| from_maybe_ref(v, 0)).filter(|v| !matches!(v, Obj::Null));
        let lock = d.get::<HDict>(b"Lock").map(|l| from_dict(&l, 0));
        out.push(FieldInfo { name, id, ft, widgets, value, lock });
    }

    /// The page a widget is on: its `/P`, else the page whose `/Annots`
    /// lists it.
    pub fn page_of(&self, widget: Id) -> Option<usize> {
        if let Some(p) = self.get_dict(widget).and_then(|w| w.get("P").and_then(Obj::as_ref_id)) {
            if let Some(i) = self.pages.iter().position(|pg| pg.id == p) {
                return Some(i);
            }
        }
        self.pages.iter().position(|pg| {
            let annots = self.get_dict(pg.id).and_then(|d| d.get("Annots").cloned()).and_then(|a| self.resolve(&a));
            matches!(annots, Some(Obj::Array(a)) if a.iter().any(|x| x.as_ref_id() == Some(widget)))
        })
    }

    /// The `/Rect` of an annotation, normalized.
    pub fn rect_of(&self, widget: Id) -> Option<[f64; 4]> {
        let d = self.get_dict(widget)?;
        let Some(Obj::Array(a)) = d.get("Rect").and_then(|r| self.resolve(r)) else { return None };
        let v: Vec<f64> = a.iter().filter_map(|x| self.resolve(x).and_then(|x| x.as_f64())).collect();
        (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
    }
}

/// The standard security handler of encrypted `data` unlocked with
/// `password` (pdfrust-annot's, which also writes encrypted edits).
pub(crate) fn security_of(data: &[u8], t: &Trailer, password: &[u8]) -> Result<Security, SignError> {
    use pdfrust_annot::obj::Obj as AObj;
    let dict = match &t.encrypt {
        Some(Obj::Ref(n, g)) => pdfrust_annot::incr::read_raw_dict(data, (*n, *g)),
        // A direct dictionary: read through pdfrust-annot's trailer reader.
        _ => match pdfrust_annot::incr::read_trailer(data).ok().and_then(|at| at.encrypt) {
            Some(AObj::Dict(d)) => Some(d),
            Some(AObj::Ref(n, g)) => pdfrust_annot::incr::read_raw_dict(data, (n, g)),
            _ => None,
        },
    }
    .ok_or_else(|| SignError::Document("the document's encryption dictionary cannot be read".into()))?;
    let id0 = t.id.as_ref().map(|(a, _)| a.clone()).unwrap_or_default();
    Security::new(&dict, &id0, password).map_err(|e| match e {
        SecurityError::Password => SignError::Document("the document is encrypted and the password does not open it".into()),
        SecurityError::Unsupported(m) => SignError::Unsupported(format!("signing documents encrypted with {m}")),
        SecurityError::Invalid => SignError::Document("the document's encryption dictionary is damaged".into()),
    })
}

// ------------------------------------------------------------ the update

/// The objects of one incremental update.
pub(crate) struct Update {
    pub objects: Vec<(Id, Obj)>,
    pub next: u32,
    /// The document's security handler: objects are encrypted as written.
    pub security: Option<Security>,
}

impl Update {
    pub fn new(doc: &Doc) -> Self {
        Update { objects: Vec::new(), next: doc.next, security: doc.security.clone() }
    }

    pub fn alloc(&mut self) -> Id {
        let id = (self.next, 0);
        self.next += 1;
        id
    }

    /// Add or replace an object.
    pub fn put(&mut self, id: Id, o: Obj) {
        match self.objects.iter_mut().find(|(i, _)| *i == id) {
            Some((_, v)) => *v = o,
            None => self.objects.push((id, o)),
        }
    }

    pub fn add(&mut self, o: Obj) -> Id {
        let id = self.alloc();
        self.put(id, o);
        id
    }

    /// The changed version of a file object (or the one already in this update).
    pub fn current(&self, doc: &Doc, id: Id) -> Option<Obj> {
        self.objects.iter().find(|(i, _)| *i == id).map(|(_, o)| o.clone()).or_else(|| doc.get(id))
    }

    pub fn current_dict(&self, doc: &Doc, id: Id) -> Option<Dict> {
        match self.current(doc, id)? {
            Obj::Dict(d) => Some(d),
            _ => None,
        }
    }
}

/// 16 bytes that differ from update to update (the second `/ID` part).
fn fresh_id(seed: &[u8]) -> Vec<u8> {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let digest = crate::crypto::DigestAlg::Sha256.digest(&[&t.to_le_bytes(), seed]);
    digest[..16].to_vec()
}

fn subsections(nums: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &n in nums {
        match out.last_mut() {
            Some((s, c)) if *s + *c == n => *c += 1,
            _ => out.push((n, 1)),
        }
    }
    out
}

/// The bytes to append to `base` for `objects`, and each object's offset
/// in the whole file.
pub(crate) fn write_update(base: &[u8], t: &Trailer, update: &Update) -> (Vec<u8>, Vec<(Id, usize)>) {
    let start = base.len();
    let mut objs: Vec<&(Id, Obj)> = update.objects.iter().collect();
    objs.sort_by_key(|(id, _)| id.0);
    let mut out = Vec::new();
    if !matches!(base.last(), Some(b'\n' | b'\r')) {
        out.push(b'\n');
    }
    let mut offsets: Vec<(Id, usize)> = Vec::with_capacity(objs.len() + 1);
    for (id, o) in objs {
        offsets.push((*id, start + out.len()));
        match &update.security {
            Some(sec) if !matches!(o, Obj::Raw(_)) => write_indirect(&mut out, *id, &encrypt_obj(sec, *id, o)),
            _ => write_indirect(&mut out, *id, o),
        }
    }
    let max_num = offsets.iter().map(|(id, _)| id.0).max().unwrap_or(0);
    let mut size = update.next.max(t.size).max(max_num + 1);
    let id_arr = t.id.as_ref().map(|(first, _)| Obj::Array(vec![Obj::Str(first.clone()), Obj::Str(fresh_id(&out))]));
    let common = |mut d: Dict, size: u32| {
        d.set("Size", Obj::Int(size as i64));
        d.set("Root", Obj::r(t.root));
        if let Some(i) = t.info {
            d.set("Info", Obj::r(i));
        }
        if let Some(a) = &id_arr {
            d.set("ID", a.clone());
        }
        // An encrypted file's every trailer names its encryption (the
        // cross-reference stream itself is not encrypted).
        if let Some(e) = &t.encrypt {
            d.set("Encrypt", e.clone());
        }
        d.set("Prev", Obj::Int(t.xref_offset as i64));
        d
    };
    let too_far = start as u64 + out.len() as u64 >= 10_000_000_000;
    let result_offsets = offsets.clone();
    if t.stream || too_far {
        let xref_id = (size, 0);
        size += 1;
        let xref_pos = start + out.len();
        offsets.push((xref_id, xref_pos));
        let max_off = offsets.iter().map(|(_, o)| *o as u64).max().unwrap_or(0);
        let width = ((64 - max_off.leading_zeros()).div_ceil(8)).max(1) as usize;
        let nums: Vec<u32> = offsets.iter().map(|(id, _)| id.0).collect();
        let mut data = Vec::with_capacity(offsets.len() * (3 + width));
        for (id, off) in &offsets {
            data.push(1u8);
            data.extend_from_slice(&(*off as u64).to_be_bytes()[8 - width..]);
            data.extend_from_slice(&(id.1.clamp(0, 65535) as u16).to_be_bytes());
        }
        let index: Vec<Obj> = subsections(&nums).into_iter().flat_map(|(s, c)| [Obj::Int(s as i64), Obj::Int(c as i64)]).collect();
        let tdict = common(
            Dict::new().with("Type", Obj::name("XRef")).with("Index", Obj::Array(index)).with("W", Obj::nums(&[1.0, width as f64, 2.0])),
            size,
        );
        write_indirect(&mut out, xref_id, &Obj::Stream(tdict, data));
        put(&mut out, &format!("startxref\n{xref_pos}\n%%EOF\n"));
    } else {
        let xref_pos = start + out.len();
        let mut table = String::from("xref\n");
        let mut i = 0;
        let nums: Vec<u32> = offsets.iter().map(|(id, _)| id.0).collect();
        for (s, c) in subsections(&nums) {
            let _ = writeln!(table, "{s} {c}");
            for (id, off) in &offsets[i..i + c as usize] {
                let _ = write!(table, "{:010} {:05} n\r\n", off, id.1.clamp(0, 65535));
            }
            i += c as usize;
        }
        out.extend_from_slice(table.as_bytes());
        put(&mut out, "trailer\n");
        write_obj(&mut out, &Obj::Dict(common(Dict::new(), size)));
        put(&mut out, &format!("\nstartxref\n{xref_pos}\n%%EOF\n"));
    }
    (out, result_offsets)
}

// ------------------------------------------------------------ placeholder

const BR_PLACEHOLDER: &[u8] = b"[0 0000000000 0000000000 0000000000]";

/// What goes into the signature dictionary.
#[derive(Debug, Clone, Default)]
pub(crate) struct SigDictSpec {
    /// `/Type /DocTimeStamp` (else `/Sig`).
    pub doc_timestamp: bool,
    pub sub_filter: String,
    /// `/M` as a PDF date string.
    pub m: Option<String>,
    pub name: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub contact: Option<String>,
    /// `/Reference` entries (signature reference dictionaries).
    pub references: Vec<Obj>,
    /// Bytes reserved for the signature value.
    pub capacity: usize,
    /// `/Prop_Build /App /Name`.
    pub app: Option<String>,
}

impl SigDictSpec {
    /// The serialized dictionary with the placeholders; with `crypt` (the
    /// dictionary's object), its strings are encrypted, except `/Contents`
    /// (never encrypted, ISO 32000-2 7.6.2) and the byte range (numbers).
    fn serialize(&self, crypt: Option<(&Security, Id)>) -> Vec<u8> {
        let mut out = Vec::new();
        put(&mut out, if self.doc_timestamp { "<</Type /DocTimeStamp" } else { "<</Type /Sig" });
        put(&mut out, "/Filter /Adobe.PPKLite/SubFilter ");
        write_name(&mut out, self.sub_filter.as_bytes());
        put(&mut out, "/ByteRange ");
        out.extend_from_slice(BR_PLACEHOLDER);
        put(&mut out, "/Contents <");
        out.extend(std::iter::repeat_n(b'0', self.capacity * 2));
        put(&mut out, ">");
        let mut d = Dict::new();
        if let Some(m) = &self.m {
            d.set("M", Obj::Str(m.as_bytes().to_vec()));
        }
        for (k, v) in [("Name", &self.name), ("Reason", &self.reason), ("Location", &self.location), ("ContactInfo", &self.contact)] {
            if let Some(v) = v.as_deref().filter(|v| !v.trim().is_empty()) {
                d.set(k, Obj::text(v));
            }
        }
        if !self.references.is_empty() {
            d.set("Reference", Obj::Array(self.references.clone()));
        }
        if let Some(app) = &self.app {
            d.set(
                "Prop_Build",
                Obj::Dict(
                    Dict::new()
                        .with("Filter", Obj::Dict(Dict::new().with("Name", Obj::name("Adobe.PPKLite"))))
                        .with("App", Obj::Dict(Dict::new().with("Name", Obj::Name(app.as_bytes().iter().map(|&b| if is_regular(b) { b } else { b'_' }).collect())))),
                ),
            );
        }
        if let Some((sec, id)) = crypt {
            d = encrypt_dict(sec, id, &d);
        }
        for (k, v) in &d.0 {
            write_name(&mut out, k);
            out.push(b' ');
            write_obj(&mut out, v);
        }
        put(&mut out, ">>");
        out
    }
}

/// The file with the update laid out and the byte range written; the
/// signature value is still zeros.
pub(crate) struct Prepared {
    pub data: Vec<u8>,
    /// Offsets of `<` and one past `>` of `/Contents`.
    pub lt: usize,
    pub gt_end: usize,
}

impl Prepared {
    pub fn capacity(&self) -> usize {
        (self.gt_end - self.lt - 2) / 2
    }

    #[allow(dead_code)]
    pub fn byte_range(&self) -> [usize; 4] {
        [0, self.lt, self.gt_end, self.data.len() - self.gt_end]
    }

    /// The two signed ranges.
    pub fn signed(&self) -> [&[u8]; 2] {
        [&self.data[..self.lt], &self.data[self.gt_end..]]
    }

    /// Put `value` (zero-padded) into `/Contents`.
    pub fn embed(mut self, value: &[u8]) -> Result<Vec<u8>, SignError> {
        if value.len() > self.capacity() {
            return Err(SignError::TooLarge { needed: value.len(), reserved: self.capacity() });
        }
        let mut hex = String::with_capacity(value.len() * 2);
        for b in value {
            let _ = write!(hex, "{b:02X}");
        }
        self.data[self.lt + 1..self.lt + 1 + hex.len()].copy_from_slice(hex.as_bytes());
        Ok(self.data)
    }
}

/// Lay out `update` after `base` and write the byte range of the signature
/// dictionary `sig`.
pub(crate) fn prepare(base: &[u8], t: &Trailer, update: &Update, sig: Id) -> Result<Prepared, SignError> {
    let (bytes, offsets) = write_update(base, t, update);
    let at = offsets.iter().find(|(id, _)| *id == sig).map(|(_, o)| *o - base.len()).ok_or_else(|| SignError::Internal("no signature dictionary".into()))?;
    let br = find_from(&bytes, at, BR_PLACEHOLDER).ok_or_else(|| SignError::Internal("no byte range placeholder".into()))?;
    let lt = find_from(&bytes, br, b"/Contents <").ok_or_else(|| SignError::Internal("no contents placeholder".into()))? + "/Contents ".len();
    let gt = find_from(&bytes, lt, b">").ok_or_else(|| SignError::Internal("no contents placeholder".into()))?;
    let mut data = Vec::with_capacity(base.len() + bytes.len());
    data.extend_from_slice(base);
    data.extend_from_slice(&bytes);
    let (lt, gt_end, br) = (lt + base.len(), gt + 1 + base.len(), br + base.len());
    let tail = data.len() - gt_end;
    if data.len() as u64 >= 10_000_000_000 {
        return Err(SignError::Unsupported("files of 10 GB or more".into()));
    }
    let text = format!("[0 {lt} {gt_end} {tail}]");
    let mut patch = text.into_bytes();
    patch.resize(BR_PLACEHOLDER.len(), b' ');
    // Padding inside the brackets: "[0 a b c]   " would break the
    // dictionary; keep the bracket last.
    let close = patch.iter().position(|&b| b == b']').unwrap_or(0);
    patch.remove(close);
    patch.push(b']');
    data[br..br + BR_PLACEHOLDER.len()].copy_from_slice(&patch);
    Ok(Prepared { data, lt, gt_end })
}

// ------------------------------------------------------------ the field

/// FieldMDP: which fields a signature locks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldLock {
    /// Every field of the document.
    All,
    /// Only these fields (fully qualified names).
    Include(Vec<String>),
    /// Every field but these.
    Exclude(Vec<String>),
}

/// A signature reference dictionary for DocMDP.
pub(crate) fn docmdp_reference(p: u8) -> Obj {
    Obj::Dict(
        Dict::new()
            .with("Type", Obj::name("SigRef"))
            .with("TransformMethod", Obj::name("DocMDP"))
            .with("TransformParams", Obj::Dict(Dict::new().with("Type", Obj::name("TransformParams")).with("P", Obj::Int(p as i64)).with("V", Obj::name("1.2")))),
    )
}

fn lock_entries(lock: &FieldLock) -> Dict {
    let names = |v: &[String]| Obj::Array(v.iter().map(|s| Obj::text(s)).collect());
    match lock {
        FieldLock::All => Dict::new().with("Action", Obj::name("All")),
        FieldLock::Include(v) => Dict::new().with("Action", Obj::name("Include")).with("Fields", names(v)),
        FieldLock::Exclude(v) => Dict::new().with("Action", Obj::name("Exclude")).with("Fields", names(v)),
    }
}

/// A signature reference dictionary for FieldMDP.
pub(crate) fn fieldmdp_reference(lock: &FieldLock, p: Option<u8>) -> Obj {
    let mut params = Dict::new().with("Type", Obj::name("TransformParams"));
    for (k, v) in lock_entries(lock).0 {
        params.0.push((k, v));
    }
    if let Some(p) = p {
        params.set("P", Obj::Int(p as i64));
    }
    params.set("V", Obj::name("1.2"));
    Obj::Dict(Dict::new().with("Type", Obj::name("SigRef")).with("TransformMethod", Obj::name("FieldMDP")).with("TransformParams", Obj::Dict(params)))
}

/// A field's `/Lock` dictionary read back: the lock and its `/P`.
pub(crate) fn read_lock(doc: &Doc, lock: &Dict) -> Option<(FieldLock, Option<u8>)> {
    let names = |o: Option<&Obj>| -> Vec<String> {
        match o.and_then(|o| doc.resolve(o)) {
            Some(Obj::Array(a)) => a
                .iter()
                .filter_map(|x| match doc.resolve(x) {
                    Some(Obj::Str(s)) => Some(crate::pdf::text(&s)),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    };
    let action = match lock.name("Action")? {
        b"All" => FieldLock::All,
        b"Include" => FieldLock::Include(names(lock.get("Fields"))),
        b"Exclude" => FieldLock::Exclude(names(lock.get("Fields"))),
        _ => return None,
    };
    let p = lock.get("P").and_then(Obj::as_f64).map(|v| v as u8).filter(|v| (1..=3).contains(v));
    Some((action, p))
}

/// Where the signature goes.
pub(crate) enum Target {
    /// A new field with this partial name on `page`, at `rect` (zero:
    /// invisible).
    New { name: String, page: usize, rect: [f64; 4], lock: Option<FieldLock> },
    /// An existing empty signature field.
    Existing(FieldInfo),
}

/// What [`place`] wrote.
#[allow(dead_code)]
pub(crate) struct Placed {
    pub sig: Id,
    /// The field's (first) widget and its rectangle and page.
    pub widget: Id,
    pub rect: [f64; 4],
    pub page: usize,
}

/// A field name not used yet: `base`, else `base2`, `base3`...
pub(crate) fn unique_name(doc: &Doc, base: &str) -> String {
    let names: HashSet<String> = doc.fields().into_iter().map(|f| f.name).collect();
    let base: String = base.chars().map(|c| if c == '.' { '_' } else { c }).collect();
    let base = if base.trim().is_empty() { "Signature".to_owned() } else { base };
    if !names.contains(&base) {
        return base;
    }
    (2..).map(|i| format!("{base}{i}")).find(|n| !names.contains(n)).unwrap_or(base)
}

/// Add the signature field (or fill the existing one), the signature
/// dictionary and the form entries to `upd`. `ap`: builds the appearance
/// for the widget's rectangle and page, returning the stream's identifier.
pub(crate) fn place(
    doc: &Doc,
    upd: &mut Update,
    target: Target,
    sig: &SigDictSpec,
    ap: &mut dyn FnMut(&mut Update, [f64; 4], &PageInfo) -> Result<Option<Id>, SignError>,
) -> Result<Placed, SignError> {
    let sig_id = upd.alloc();
    let raw = sig.serialize(upd.security.as_ref().map(|s| (s, sig_id)));
    upd.put(sig_id, Obj::Raw(raw));
    let mut catalog = doc.catalog()?;
    let mut catalog_changed = false;

    match target {
        Target::New { name, page, rect, lock } => {
            let pg = doc.pages.get(page).ok_or_else(|| SignError::Options(format!("the document has no page {}", page + 1)))?.clone();
            let widget = upd.alloc();
            let mut w = Dict::new()
                .with("Type", Obj::name("Annot"))
                .with("Subtype", Obj::name("Widget"))
                .with("FT", Obj::name("Sig"))
                .with("T", Obj::text(&name))
                .with("F", Obj::Int(132))
                .with("Rect", Obj::nums(&rect))
                .with("P", Obj::r(pg.id))
                .with("V", Obj::r(sig_id));
            if let Some(l) = &lock {
                w.set("Lock", Obj::Dict(lock_entries(l).with("Type", Obj::name("SigFieldLock"))));
            }
            let visible = rect[2] - rect[0] > 0.0 && rect[3] - rect[1] > 0.0;
            if visible {
                if let Some(ap_id) = ap(upd, rect, &pg)? {
                    w.set("AP", Obj::Dict(Dict::new().with("N", Obj::r(ap_id))));
                }
            }
            upd.put(widget, Obj::Dict(w));
            add_to_annots(doc, upd, pg.id, widget)?;
            add_to_form(doc, upd, &mut catalog, &mut catalog_changed, Some(widget))?;
            if catalog_changed {
                upd.put(doc.trailer.root, Obj::Dict(catalog));
            }
            Ok(Placed { sig: sig_id, widget, rect, page })
        }
        Target::Existing(f) => {
            if f.value.is_some() {
                return Err(SignError::Options(format!("the field {} is already signed", f.name)));
            }
            let widget = f.widgets[0];
            let rect = doc.rect_of(widget).unwrap_or([0.0; 4]);
            let page = doc.page_of(widget).unwrap_or(0);
            let mut field = upd.current_dict(doc, f.id).ok_or_else(|| SignError::Document(format!("the field {} cannot be read", f.name)))?;
            field.set("V", Obj::r(sig_id));
            let visible = rect[2] - rect[0] > 0.0 && rect[3] - rect[1] > 0.0;
            let ap_id = match (visible, doc.pages.get(page)) {
                (true, Some(pg)) => ap(upd, rect, &pg.clone())?,
                _ => None,
            };
            if let Some(ap_id) = ap_id {
                let ap = Obj::Dict(Dict::new().with("N", Obj::r(ap_id)));
                if widget == f.id {
                    field.set("AP", ap);
                } else {
                    let mut w = upd.current_dict(doc, widget).ok_or_else(|| SignError::Document("the signature widget cannot be read".into()))?;
                    w.set("AP", ap);
                    upd.put(widget, Obj::Dict(w));
                }
            }
            upd.put(f.id, Obj::Dict(field));
            add_to_form(doc, upd, &mut catalog, &mut catalog_changed, None)?;
            if catalog_changed {
                upd.put(doc.trailer.root, Obj::Dict(catalog));
            }
            Ok(Placed { sig: sig_id, widget, rect, page })
        }
    }
}

/// Append `widget` to the page's `/Annots` (the array object when it is one).
fn add_to_annots(doc: &Doc, upd: &mut Update, page: Id, widget: Id) -> Result<(), SignError> {
    let mut pd = upd.current_dict(doc, page).ok_or_else(|| SignError::Document("the page cannot be read".into()))?;
    match pd.get("Annots").cloned() {
        Some(Obj::Ref(n, g)) => {
            let mut arr = match upd.current(doc, (n, g)) {
                Some(Obj::Array(a)) => a,
                _ => return Err(SignError::Document("the page's annotation list cannot be read".into())),
            };
            arr.push(Obj::r(widget));
            upd.put((n, g), Obj::Array(arr));
        }
        Some(Obj::Array(mut a)) => {
            a.push(Obj::r(widget));
            pd.set("Annots", Obj::Array(a));
            upd.put(page, Obj::Dict(pd));
        }
        _ => {
            pd.set("Annots", Obj::Array(vec![Obj::r(widget)]));
            upd.put(page, Obj::Dict(pd));
        }
    }
    Ok(())
}

/// Add `field` to the form's `/Fields` (if any) and set `/SigFlags 3`.
fn add_to_form(doc: &Doc, upd: &mut Update, catalog: &mut Dict, catalog_changed: &mut bool, field: Option<Id>) -> Result<(), SignError> {
    // The form dictionary, and where it lives.
    let (form_id, mut form) = match catalog.get("AcroForm").cloned() {
        Some(Obj::Ref(n, g)) => (Some((n, g)), upd.current_dict(doc, (n, g)).unwrap_or_default()),
        Some(Obj::Dict(d)) => (None, d),
        _ => (None, Dict::new()),
    };
    let mut form_changed = false;
    if let Some(field) = field {
        match form.get("Fields").cloned() {
            Some(Obj::Ref(n, g)) => {
                let mut arr = match upd.current(doc, (n, g)) {
                    Some(Obj::Array(a)) => a,
                    _ => Vec::new(),
                };
                arr.push(Obj::r(field));
                upd.put((n, g), Obj::Array(arr));
            }
            Some(Obj::Array(mut a)) => {
                a.push(Obj::r(field));
                form.set("Fields", Obj::Array(a));
                form_changed = true;
            }
            _ => {
                form.set("Fields", Obj::Array(vec![Obj::r(field)]));
                form_changed = true;
            }
        }
    }
    let flags = form.get("SigFlags").and_then(|f| doc.resolve(f)).and_then(|f| f.as_f64()).unwrap_or(0.0) as i64;
    if flags & 3 != 3 || !matches!(form.get("SigFlags"), Some(Obj::Int(_))) {
        form.set("SigFlags", Obj::Int(flags | 3));
        form_changed = true;
    }
    if form_changed {
        match form_id {
            Some(id) => upd.put(id, Obj::Dict(form)),
            None => {
                catalog.set("AcroForm", Obj::Dict(form));
                *catalog_changed = true;
            }
        }
    }
    Ok(())
}

/// Declare the ETSI extension (`/Extensions /ESIC`, PAdES for PDF 1.7) in
/// the catalog if the document is older than PDF 2.0 and does not declare
/// it.
pub(crate) fn declare_esic(doc: &Doc, upd: &mut Update) -> Result<(), SignError> {
    if doc.version() >= (2, 0) {
        return Ok(());
    }
    let mut catalog = upd.current_dict(doc, doc.trailer.root).ok_or_else(|| SignError::Document("the document catalog cannot be read".into()))?;
    let mut ext = match catalog.get("Extensions").and_then(|e| doc.resolve(e)) {
        Some(Obj::Dict(d)) => d,
        _ => Dict::new(),
    };
    if ext.get("ESIC").is_some() {
        return Ok(());
    }
    ext.set("ESIC", Obj::Dict(Dict::new().with("BaseVersion", Obj::name("1.7")).with("ExtensionLevel", Obj::Int(2))));
    match catalog.get("Extensions").cloned() {
        Some(Obj::Ref(n, g)) => upd.put((n, g), Obj::Dict(ext)),
        _ => {
            catalog.set("Extensions", Obj::Dict(ext));
            upd.put(doc.trailer.root, Obj::Dict(catalog));
        }
    }
    Ok(())
}

/// Add `/Perms /DocMDP` (a certification signature) to the catalog.
pub(crate) fn set_docmdp(doc: &Doc, upd: &mut Update, sig: Id) -> Result<(), SignError> {
    let mut catalog = upd.current_dict(doc, doc.trailer.root).ok_or_else(|| SignError::Document("the document catalog cannot be read".into()))?;
    let mut perms = match catalog.get("Perms").and_then(|e| doc.resolve(e)) {
        Some(Obj::Dict(d)) => d,
        _ => Dict::new(),
    };
    perms.set("DocMDP", Obj::r(sig));
    catalog.set("Perms", Obj::Dict(perms));
    upd.put(doc.trailer.root, Obj::Dict(catalog));
    Ok(())
}

// ------------------------------------------------------------ DSS

/// Validation data for `/DSS` (DER each).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationData {
    pub certs: Vec<Vec<u8>>,
    pub ocsps: Vec<Vec<u8>>,
    pub crls: Vec<Vec<u8>>,
}

impl ValidationData {
    pub fn is_empty(&self) -> bool {
        self.certs.is_empty() && self.ocsps.is_empty() && self.crls.is_empty()
    }
}

/// Add `/DSS` entries: the document-wide lists, and a `/VRI` entry for each
/// `(signature contents, data)` (the key is the uppercase hex SHA-1 of the
/// signature's whole `/Contents` value). Existing DSS entries are kept and
/// data already there is not added twice.
pub(crate) fn add_dss(doc: &Doc, upd: &mut Update, all: &ValidationData, vri: &[(Vec<u8>, ValidationData)]) -> Result<(), SignError> {
    let mut catalog = upd.current_dict(doc, doc.trailer.root).ok_or_else(|| SignError::Document("the document catalog cannot be read".into()))?;
    let mut dss = match catalog.get("DSS").and_then(|e| doc.resolve(e)) {
        Some(Obj::Dict(d)) => d,
        _ => Dict::new().with("Type", Obj::name("DSS")),
    };
    // Existing streams, by their decoded content (nothing is stored twice).
    let existing = |key: &str| -> Vec<(Vec<u8>, Obj)> {
        let mut out = Vec::new();
        if let Some(Obj::Array(a)) = dss.get(key).and_then(|a| doc.resolve(a)) {
            for e in a {
                let content = e.as_ref_id().and_then(|id| doc.pdf.xref().get::<hayro_syntax::object::Stream>(ident(id))).and_then(|s| s.decoded().ok().map(|c| c.to_vec()));
                out.push((content.unwrap_or_default(), e));
            }
        }
        out
    };
    let mut lists: Vec<(&str, Vec<(Vec<u8>, Obj)>)> = vec![("Certs", existing("Certs")), ("OCSPs", existing("OCSPs")), ("CRLs", existing("CRLs"))];
    let add = |lists: &mut Vec<(&str, Vec<(Vec<u8>, Obj)>)>, upd: &mut Update, key: &str, der: &[u8]| -> Obj {
        let list = &mut lists.iter_mut().find(|(k, _)| *k == key).expect("list").1;
        if let Some((_, r)) = list.iter().find(|(c, _)| c == der) {
            return r.clone();
        }
        let id = upd.add(flate_stream(Dict::new(), der));
        list.push((der.to_vec(), Obj::r(id)));
        Obj::r(id)
    };
    for c in &all.certs {
        add(&mut lists, upd, "Certs", c);
    }
    for c in &all.ocsps {
        add(&mut lists, upd, "OCSPs", c);
    }
    for c in &all.crls {
        add(&mut lists, upd, "CRLs", c);
    }
    let mut vri_dict = match dss.get("VRI").and_then(|e| doc.resolve(e)) {
        Some(Obj::Dict(d)) => d,
        _ => Dict::new(),
    };
    for (contents, data) in vri {
        let key: String = crate::crypto::DigestAlg::Sha1.digest(&[contents]).iter().map(|b| format!("{b:02X}")).collect();
        let mut entry = Dict::new();
        for (k, list, items) in [("Cert", "Certs", &data.certs), ("OCSP", "OCSPs", &data.ocsps), ("CRL", "CRLs", &data.crls)] {
            if !items.is_empty() {
                let refs: Vec<Obj> = items.iter().map(|d| add(&mut lists, upd, list, d)).collect();
                entry.set(k, Obj::Array(refs));
            }
        }
        vri_dict.set(&key, Obj::Dict(entry));
    }
    for (k, list) in lists {
        if !list.is_empty() {
            dss.set(k, Obj::Array(list.into_iter().map(|(_, r)| r).collect()));
        }
    }
    if !vri_dict.0.is_empty() {
        dss.set("VRI", Obj::Dict(vri_dict));
    }
    match catalog.get("DSS").cloned() {
        Some(Obj::Ref(n, g)) => upd.put((n, g), Obj::Dict(dss)),
        _ => {
            let id = upd.add(Obj::Dict(dss));
            catalog.set("DSS", Obj::r(id));
            upd.put(doc.trailer.root, Obj::Dict(catalog));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_objects() {
        let mut v = Vec::new();
        write_obj(&mut v, &Obj::Dict(Dict::new().with("T", Obj::text("Potpis Čć")).with("N", Obj::name("A B")).with("R", Obj::nums(&[1.0, 2.5]))));
        let s = String::from_utf8(v).unwrap();
        assert_eq!(s, "<</T <FEFF0050006F00740070006900730020010C0107>/N /A#20B/R [1 2.5]>>");
    }

    #[test]
    fn byte_range_patch_keeps_its_length() {
        let head = "%PDF-1.7\n1 0 obj\n<</Type /Catalog>>\nendobj\n";
        let base = format!("{head}xref\n0 2\n0000000000 65535 f\r\n0000000009 00000 n\r\ntrailer\n<</Size 2/Root 1 0 R>>\nstartxref\n{}\n%%EOF\n", head.len());
        let base = base.as_bytes();
        let t = read_trailer(base).unwrap();
        assert_eq!(t.root, (1, 0));
        let mut upd = Update { objects: Vec::new(), next: 2, security: None };
        let spec = SigDictSpec { sub_filter: "ETSI.CAdES.detached".into(), capacity: 8, ..Default::default() };
        let sig_id = upd.alloc();
        let raw = spec.serialize(upd.security.as_ref().map(|s| (s, sig_id)));
        upd.put(sig_id, Obj::Raw(raw));
        let sig = sig_id;
        let p = prepare(base, &t, &upd, sig).unwrap();
        let br = p.byte_range();
        assert_eq!(&p.data[br[1]..br[1] + 1], b"<");
        assert_eq!(&p.data[br[2] - 1..br[2]], b">");
        assert_eq!(p.capacity(), 8);
        let s = String::from_utf8_lossy(&p.data);
        assert!(s.contains(&format!("/ByteRange [0 {} {} {}", br[1], br[2], br[3])), "{s}");
        let out = p.embed(&[0xab; 3]).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("<ABABAB0000000000>"));
    }
}
