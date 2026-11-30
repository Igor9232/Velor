//! Document information: the `/Info` dictionary (every key), the XMP
//! metadata stream, and facts read from the file and its catalog (version,
//! linearization, tagging, PDF/A, PDF/X and PDF/UA claims, encryption, the
//! fonts used).
//!
//! Everything reads objects only (no page is interpreted) and is bounded:
//! strings are cut, the XMP tree has a node budget, the font scan a budget
//! of objects visited.

use std::collections::{HashMap, HashSet};
use std::fmt;

use hayro_interpret::hayro_syntax::object::String as PdfString;
use hayro_interpret::hayro_syntax::object::{Array, Dict, FromBytes, Name, Object, ObjectIdentifier, Stream};
use hayro_interpret::hayro_syntax::{Pdf, PdfVersion};

use crate::nav::text_string;
use crate::xml;

/// Entries of the information dictionary read at most.
const MAX_INFO_ENTRIES: usize = 256;
/// Characters kept of an information value.
const MAX_VALUE_CHARS: usize = 16 * 1024;
/// Bytes of an XMP packet read at most.
const MAX_XMP_BYTES: usize = 8 << 20;
/// Nodes of an XMP packet read at most.
const MAX_XMP_NODES: usize = 200_000;
/// Fonts listed at most.
const MAX_FONTS: usize = 10_000;

// ------------------------------------------------------------------- dates

/// A date as PDF (`D:YYYYMMDDHHmmSSOHH'mm'`) or XMP (ISO 8601) write it.
/// Fields that are missing are their smallest value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PdfDate {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Minutes east of UTC; `None`: not stated (local time of unknown zone).
    pub utc_offset_minutes: Option<i16>,
}

impl PdfDate {
    /// A PDF date (`D:` optional, as many fields as written) or an ISO 8601
    /// date (`2024-03-01`, `2024-03-01T10:20:30.5+01:00`, ...).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_end_matches('\0');
        let body = s.strip_prefix("D:").unwrap_or(s);
        if body.len() >= 5 && body.as_bytes()[4] == b'-' {
            return Self::parse_iso(body);
        }
        Self::parse_pdf(body)
    }

    fn parse_pdf(b: &str) -> Option<Self> {
        let bytes = b.as_bytes();
        let mut i = 0;
        let mut field = |len: usize, min: u32, max: u32| -> Option<Option<u32>> {
            if i + len > bytes.len() || !bytes[i..i + len].iter().all(u8::is_ascii_digit) {
                return Some(None);
            }
            let v: u32 = b[i..i + len].parse().ok()?;
            if v < min || v > max {
                return None;
            }
            i += len;
            Some(Some(v))
        };
        let year = field(4, 0, 9999)?? as u16;
        let month = field(2, 1, 12)?.unwrap_or(1) as u8;
        let day = field(2, 1, 31)?.unwrap_or(1) as u8;
        let hour = field(2, 0, 23)?.unwrap_or(0) as u8;
        let minute = field(2, 0, 59)?.unwrap_or(0) as u8;
        // 60: a leap second, as some producers write.
        let second = field(2, 0, 60)?.unwrap_or(0).min(59) as u8;
        let utc_offset_minutes = offset(&b[i..]);
        Some(Self { year, month, day, hour, minute, second, utc_offset_minutes })
    }

    fn parse_iso(b: &str) -> Option<Self> {
        let num = |s: &str, min: u32, max: u32| -> Option<u32> {
            let v: u32 = s.parse().ok().filter(|_| s.bytes().all(|c| c.is_ascii_digit()))?;
            (min..=max).contains(&v).then_some(v)
        };
        let (date, time) = match b.split_once(['T', ' ']) {
            Some((d, t)) => (d, Some(t)),
            None => (b, None),
        };
        let mut d = date.split('-');
        let year = num(d.next()?, 0, 9999)? as u16;
        let month = d.next().map_or(Some(1), |m| num(m, 1, 12))? as u8;
        let day = d.next().map_or(Some(1), |m| num(m, 1, 31))? as u8;
        let (mut hour, mut minute, mut second, mut utc_offset_minutes) = (0, 0, 0, None);
        if let Some(t) = time {
            let zone_at = t.find(['Z', '+', '-']).unwrap_or(t.len());
            let (clock, zone) = t.split_at(zone_at);
            let mut c = clock.split(':');
            hour = num(c.next()?, 0, 23)? as u8;
            minute = c.next().map_or(Some(0), |m| num(m, 0, 59))? as u8;
            second = c.next().map_or(Some(0), |s| num(s.split('.').next().unwrap_or("0"), 0, 60))?.min(59) as u8;
            utc_offset_minutes = offset(zone);
        }
        Some(Self { year, month, day, hour, minute, second, utc_offset_minutes })
    }
}

/// `Z`, `+HH'mm'`, `-HH:mm`, `+HH`; `None` if not given or unreadable.
fn offset(s: &str) -> Option<i16> {
    let mut chars = s.chars();
    let sign = match chars.next()? {
        'Z' | 'z' => return Some(0),
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let digits: String = chars.filter(|c| c.is_ascii_digit()).take(4).collect();
    let h: i16 = digits.get(..2)?.parse().ok().filter(|h| *h <= 23)?;
    let m: i16 = digits.get(2..4).and_then(|m| m.parse().ok()).filter(|m| *m <= 59).unwrap_or(0);
    Some(sign * (h * 60 + m))
}

impl fmt::Display for PdfDate {
    /// ISO 8601: `2024-03-01T10:20:30+01:00` (no zone if none is stated).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute, self.second)?;
        match self.utc_offset_minutes {
            Some(0) => write!(f, "Z"),
            Some(o) => write!(f, "{}{:02}:{:02}", if o < 0 { '-' } else { '+' }, o.abs() / 60, o.abs() % 60),
            None => Ok(()),
        }
    }
}

// ------------------------------------------------------------ information

/// A value of the information dictionary.
#[derive(Debug, Clone, PartialEq)]
pub enum InfoValue {
    Text(String),
    Date(PdfDate),
    /// A name (`/Trapped /True`, ...), without the slash.
    Name(String),
    Number(f64),
    Bool(bool),
    /// Anything else (an array, a dictionary), as a short description.
    Other(String),
}

impl fmt::Display for InfoValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InfoValue::Text(s) | InfoValue::Name(s) | InfoValue::Other(s) => f.write_str(s),
            InfoValue::Date(d) => write!(f, "{d}"),
            InfoValue::Number(n) => write!(f, "{n}"),
            InfoValue::Bool(b) => write!(f, "{b}"),
        }
    }
}

/// One entry of the information dictionary.
#[derive(Debug, Clone, PartialEq)]
pub struct InfoEntry {
    pub key: String,
    pub value: InfoValue,
    /// One of the keys ISO 32000 defines (`Title`, `Author`, `Subject`,
    /// `Keywords`, `Creator`, `Producer`, `CreationDate`, `ModDate`,
    /// `Trapped`); the others are custom.
    pub standard: bool,
}

const STANDARD_KEYS: [&str; 9] = ["Title", "Author", "Subject", "Keywords", "Creator", "Producer", "CreationDate", "ModDate", "Trapped"];

fn info_value(o: Object<'_>, key: &str) -> InfoValue {
    let cut = |s: String| -> String { if s.chars().count() > MAX_VALUE_CHARS { s.chars().take(MAX_VALUE_CHARS).collect() } else { s } };
    match o {
        Object::String(s) => {
            let text = cut(text_string(&s));
            let datey = key == "CreationDate" || key == "ModDate" || text.starts_with("D:");
            match datey.then(|| PdfDate::parse(&text)).flatten() {
                Some(d) => InfoValue::Date(d),
                None => InfoValue::Text(text.trim_end_matches('\0').to_owned()),
            }
        }
        Object::Name(n) => InfoValue::Name(n.as_str().to_owned()),
        Object::Number(n) => InfoValue::Number(n.as_f64()),
        Object::Boolean(b) => InfoValue::Bool(b),
        Object::Array(a) => InfoValue::Other(format!("[array of {}]", a.raw_iter().count())),
        Object::Dict(_) => InfoValue::Other("[dictionary]".into()),
        Object::Stream(s) => InfoValue::Other(format!("[stream, {} bytes]", s.raw_data().len())),
        Object::Null(_) => InfoValue::Other("null".into()),
    }
}

// --------------------------------------------------------------------- XMP

/// The XMP namespaces read.
pub(crate) mod ns {
    pub const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    pub const DC: &str = "http://purl.org/dc/elements/1.1/";
    pub const XMP: &str = "http://ns.adobe.com/xap/1.0/";
    pub const XMP_MM: &str = "http://ns.adobe.com/xap/1.0/mm/";
    pub const PDF: &str = "http://ns.adobe.com/pdf/1.3/";
    pub const PDFAID: &str = "http://www.aiim.org/pdfa/ns/id/";
    pub const PDFXID: &str = "http://www.npes.org/pdfx/ns/id/";
    pub const PDFX: &str = "http://ns.adobe.com/pdfx/1.3/";
    pub const PDFUAID: &str = "http://www.aiim.org/pdfua/ns/id/";
}

/// The e-invoice extension schema of the XMP (Factur-X, ZUGFeRD,
/// XRechnung, Order-X: `fx:DocumentFileName`, `fx:ConformanceLevel`, ...).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct XmpInvoice {
    /// The schema's namespace URI.
    pub namespace: String,
    pub document_file_name: Option<String>,
    /// `INVOICE`, `ORDER`, ...
    pub document_type: Option<String>,
    pub version: Option<String>,
    /// `MINIMUM`, `BASIC WL`, `BASIC`, `EN 16931`, `EXTENDED`, `XRECHNUNG`, ...
    pub conformance_level: Option<String>,
}

/// What the XMP metadata stream says.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct XmpMetadata {
    /// `dc:title` (the default language).
    pub title: Option<String>,
    pub creators: Vec<String>,
    pub description: Option<String>,
    /// `dc:subject` (keywords as a list).
    pub subject: Vec<String>,
    pub create_date: Option<PdfDate>,
    pub modify_date: Option<PdfDate>,
    pub metadata_date: Option<PdfDate>,
    pub creator_tool: Option<String>,
    pub producer: Option<String>,
    pub keywords: Option<String>,
    /// `pdf:PDFVersion`.
    pub pdf_version: Option<String>,
    pub trapped: Option<String>,
    pub document_id: Option<String>,
    pub instance_id: Option<String>,
    /// `pdfaid:part` ("1", "2", "3", "4"), `pdfaid:conformance` ("A", "B", "U", ...).
    pub pdfa_part: Option<String>,
    pub pdfa_conformance: Option<String>,
    /// `pdfxid:GTS_PDFXVersion` (else `pdfx:GTS_PDFXVersion`).
    pub pdfx_version: Option<String>,
    pub pdfx_conformance: Option<String>,
    /// `pdfuaid:part`.
    pub pdfua_part: Option<String>,
    pub invoice: Option<XmpInvoice>,
    /// The packet was too large or malformed and was read only in part.
    pub truncated: bool,
}

/// The value of XMP property `ns:local`: the items of an `rdf:Alt` /
/// `rdf:Seq` / `rdf:Bag` (the default language first), an `rdf:resource`,
/// or the text; also the attribute form on an `rdf:Description`.
pub(crate) fn xmp_prop(root: &xml::Element, ns: &str, local: &str) -> Vec<String> {
    let mut out = Vec::new();
    root.walk(&mut |e| {
        if !out.is_empty() {
            return;
        }
        if e.is(ns::RDF, "Description") {
            if let Some(v) = e.attr(ns, local) {
                out.push(v.trim().to_owned());
            }
            return;
        }
        if !e.is(ns, local) {
            return;
        }
        let list = e.elements().find(|c| c.ns == ns::RDF && matches!(c.local.as_str(), "Alt" | "Seq" | "Bag"));
        if let Some(list) = list {
            let mut items: Vec<(bool, String)> = list
                .elements()
                .filter(|li| li.is(ns::RDF, "li"))
                .map(|li| (li.attr(xml::XML_NS, "lang") == Some("x-default"), li.text()))
                .filter(|(_, t)| !t.is_empty())
                .collect();
            items.sort_by_key(|(default, _)| !*default);
            out.extend(items.into_iter().map(|(_, t)| t));
        } else if let Some(r) = e.attr(ns::RDF, "resource") {
            out.push(r.to_owned());
        } else {
            let t = e.text();
            if !t.is_empty() {
                out.push(t);
            }
        }
    });
    out
}

fn first(v: Vec<String>) -> Option<String> {
    v.into_iter().next().filter(|s| !s.is_empty())
}

/// Read an XMP packet.
pub fn parse_xmp(bytes: &[u8]) -> Option<XmpMetadata> {
    let bytes = &bytes[..bytes.len().min(MAX_XMP_BYTES)];
    let text = decode_xml_bytes(bytes);
    let doc = xml::parse(&text, MAX_XMP_NODES)?;
    let r = &doc.root;
    let p = |n: &str, l: &str| first(xmp_prop(r, n, l));
    let date = |n: &str, l: &str| p(n, l).and_then(|d| PdfDate::parse(&d));
    let mut invoice = None;
    r.walk(&mut |e| {
        if invoice.is_some() {
            return;
        }
        let is_invoice_ns = |n: &str| {
            let n = n.to_ascii_lowercase();
            n.contains("factur-x") || n.contains("zugferd") || n.contains("urn:ferd:") || n.contains("xrechnung") || n.contains("crossindustrydocument")
        };
        let mut found = None;
        if e.is(ns::RDF, "Description") {
            found = e.attrs.iter().find(|a| is_invoice_ns(&a.ns)).map(|a| a.ns.clone());
            if found.is_none() {
                found = e.elements().find(|c| is_invoice_ns(&c.ns)).map(|c| c.ns.clone());
            }
        }
        if let Some(n) = found {
            invoice = Some(XmpInvoice {
                document_file_name: first(xmp_prop(r, &n, "DocumentFileName")),
                document_type: first(xmp_prop(r, &n, "DocumentType")),
                version: first(xmp_prop(r, &n, "Version")),
                conformance_level: first(xmp_prop(r, &n, "ConformanceLevel")),
                namespace: n,
            });
        }
    });
    Some(XmpMetadata {
        title: p(ns::DC, "title"),
        creators: xmp_prop(r, ns::DC, "creator"),
        description: p(ns::DC, "description"),
        subject: xmp_prop(r, ns::DC, "subject"),
        create_date: date(ns::XMP, "CreateDate"),
        modify_date: date(ns::XMP, "ModifyDate"),
        metadata_date: date(ns::XMP, "MetadataDate"),
        creator_tool: p(ns::XMP, "CreatorTool"),
        producer: p(ns::PDF, "Producer"),
        keywords: p(ns::PDF, "Keywords"),
        pdf_version: p(ns::PDF, "PDFVersion"),
        trapped: p(ns::PDF, "Trapped"),
        document_id: p(ns::XMP_MM, "DocumentID"),
        instance_id: p(ns::XMP_MM, "InstanceID"),
        pdfa_part: p(ns::PDFAID, "part"),
        pdfa_conformance: p(ns::PDFAID, "conformance"),
        pdfx_version: p(ns::PDFXID, "GTS_PDFXVersion").or_else(|| p(ns::PDFX, "GTS_PDFXVersion")),
        pdfx_conformance: p(ns::PDFX, "GTS_PDFXConformance"),
        pdfua_part: p(ns::PDFUAID, "part"),
        invoice,
        truncated: doc.truncated,
    })
}

/// XML bytes as text: UTF-8 (with or without its mark) or UTF-16 with a mark.
pub(crate) fn decode_xml_bytes(b: &[u8]) -> String {
    let utf16 = |rest: &[u8], be: bool| {
        let units: Vec<u16> =
            rest.chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, true);
    }
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, false);
    }
    String::from_utf8_lossy(b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b)).into_owned()
}

// -------------------------------------------------------------- encryption

/// What the permission bits (`/P`) allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Permissions {
    pub print: bool,
    /// Print at full quality (otherwise a low-resolution print only).
    pub print_high_quality: bool,
    pub modify: bool,
    pub copy: bool,
    pub annotate: bool,
    pub fill_forms: bool,
    pub extract_for_accessibility: bool,
    pub assemble: bool,
}

impl Permissions {
    /// `/P` of a security handler of revision `r`.
    pub fn from_bits(p: i32, r: i64) -> Self {
        let bit = |n: u32| p & (1 << (n - 1)) != 0;
        let print = bit(3);
        let modify = bit(4);
        let copy = bit(5);
        let annotate = bit(6);
        if r < 3 {
            // Revision 2 has bits 3 to 6 only; the others follow them.
            return Self { print, print_high_quality: print, modify, copy, annotate, fill_forms: annotate, extract_for_accessibility: copy, assemble: modify };
        }
        Self {
            print,
            print_high_quality: print && bit(12),
            modify,
            copy,
            annotate,
            fill_forms: bit(9) || annotate,
            extract_for_accessibility: bit(10),
            assemble: bit(11),
        }
    }
}

/// The encryption dictionary, as far as it can be read.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EncryptionInfo {
    /// `/Filter`: the security handler (`Standard`, `Adobe.PubSec`, ...).
    pub filter: String,
    pub sub_filter: Option<String>,
    pub v: i64,
    pub r: Option<i64>,
    /// Key length in bits.
    pub length_bits: u32,
    /// `/P` as written (`None` for handlers without one).
    pub p: Option<i32>,
    pub permissions: Option<Permissions>,
    pub encrypt_metadata: bool,
    /// "RC4 40-bit", "RC4 128-bit", "AES 128-bit", "AES 256-bit", or the
    /// crypt filter method as written.
    pub cipher: String,
}

fn encryption_info(e: &Dict<'_>) -> EncryptionInfo {
    let name = |d: &Dict<'_>, k: &[u8]| d.get::<Name<'_>>(k).map(|n| n.as_str().to_owned());
    let v = e.get::<i64>(b"V").unwrap_or(0);
    let r = e.get::<i64>(b"R");
    let mut length_bits = e.get::<i64>(b"Length").filter(|l| (40..=256).contains(l)).unwrap_or(40) as u32;
    let p = e.get::<i64>(b"P").map(|p| p as i32);
    let cipher = match v {
        1 | 2 => format!("RC4 {length_bits}-bit"),
        4 | 5 => {
            let stmf = name(e, b"StmF").unwrap_or_else(|| "Identity".into());
            let cfm = e.get::<Dict<'_>>(b"CF").and_then(|cf| cf.get::<Dict<'_>>(stmf.as_bytes())).and_then(|f| name(&f, b"CFM"));
            match cfm.as_deref() {
                Some("AESV2") => {
                    length_bits = 128;
                    "AES 128-bit".to_owned()
                }
                Some("AESV3") => {
                    length_bits = 256;
                    "AES 256-bit".to_owned()
                }
                Some("V2") => format!("RC4 {length_bits}-bit"),
                Some(other) => other.to_owned(),
                None if stmf == "Identity" => "none (Identity)".to_owned(),
                None => stmf,
            }
        }
        _ => format!("unknown (V {v})"),
    };
    EncryptionInfo {
        filter: name(e, b"Filter").unwrap_or_default(),
        sub_filter: name(e, b"SubFilter"),
        v,
        r,
        length_bits,
        p,
        permissions: p.map(|p| Permissions::from_bits(p, r.unwrap_or(2))),
        encrypt_metadata: e.get::<bool>(b"EncryptMetadata").unwrap_or(true),
        cipher,
    }
}

// ----------------------------------------------------------------- trailer

/// The file's last trailer dictionary (or cross-reference stream
/// dictionary). References in a classic trailer cannot be resolved through
/// it: see [`trailer_get`].
pub(crate) fn trailer<'a>(pdf: &'a Pdf) -> Option<Dict<'a>> {
    let data: &'a [u8] = pdf.data().as_ref();
    let tail_start = data.len().saturating_sub(4096);
    let tail = &data[tail_start..];
    if let Some(i) = rfind(tail, b"startxref") {
        let digits: Vec<u8> =
            tail[i + 9..].iter().copied().skip_while(|c| c.is_ascii_whitespace()).take_while(|c| c.is_ascii_digit()).collect();
        if let Some(off) = std::str::from_utf8(&digits).ok().and_then(|s| s.parse::<usize>().ok()).filter(|&o| o < data.len()) {
            let at = &data[off..];
            if at.starts_with(b"xref") {
                if let Some(t) = find(&at[..at.len().min(64 << 20)], b"trailer") {
                    if let Some(d) = dict_at(&at[t + 7..]) {
                        return Some(d);
                    }
                }
            } else if let Some(id) = ObjectIdentifier::from_bytes(&at[..at.len().min(64)]) {
                if let Some(s) = pdf.xref().get::<Stream<'a>>(id) {
                    return Some(s.dict().clone());
                }
            }
        }
    }
    // A damaged file: the last `trailer` keyword.
    let window = &data[data.len().saturating_sub(1 << 20)..];
    rfind(window, b"trailer").and_then(|t| dict_at(&window[t + 7..]))
}

fn dict_at(b: &[u8]) -> Option<Dict<'_>> {
    let start = b.iter().position(|c| !c.is_ascii_whitespace())?;
    Dict::from_bytes(&b[start..])
}

/// Value `key` of the trailer, references resolved through the file.
pub(crate) fn trailer_get<'a>(pdf: &'a Pdf, trailer: &Dict<'a>, key: &[u8]) -> Option<Object<'a>> {
    match trailer.get_ref(key) {
        Some(r) => pdf.xref().get::<Object<'a>>(r.into()),
        None => trailer.get::<Object<'a>>(key),
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}

// ------------------------------------------------------------ the summary

/// Facts about a document for an information panel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocumentInfo {
    /// The version in effect ("1.7", "2.0", ...): the catalog's `/Version`
    /// if it is later than the header's.
    pub version: String,
    /// `%PDF-x.y` of the header.
    pub header_version: Option<String>,
    /// `/Version` of the catalog.
    pub catalog_version: Option<String>,
    pub page_count: usize,
    pub file_size: u64,
    /// Linearized ("fast web view").
    pub linearized: bool,
    /// `/MarkInfo /Marked true`.
    pub tagged: bool,
    /// `/MarkInfo /Suspects true` (the tagging may be unreliable).
    pub suspects: bool,
    /// A `/StructTreeRoot` is present.
    pub has_structure_tree: bool,
    /// `/Lang` of the catalog.
    pub lang: Option<String>,
    /// An interactive form (`/AcroForm` with fields).
    pub has_form: bool,
    /// Document-level scripts (`/Names /JavaScript`) or an open action
    /// that is a script.
    pub has_javascript: bool,
    /// Every entry of the information dictionary: the standard keys in
    /// their usual order, then the custom ones by name.
    pub info: Vec<InfoEntry>,
    pub xmp: Option<XmpMetadata>,
    /// "PDF/A-3B", "PDF/A-4", ... as the XMP claims (not verified).
    pub pdfa: Option<String>,
    /// "PDF/X-4", ... (XMP or the information dictionary).
    pub pdfx: Option<String>,
    /// "PDF/UA-1", ...
    pub pdfua: Option<String>,
    /// `None`: not encrypted.
    pub encryption: Option<EncryptionInfo>,
    /// The two parts of the trailer's `/ID`, in hexadecimal.
    pub file_id: Option<[String; 2]>,
}

impl DocumentInfo {
    /// Value of information key `key`.
    pub fn info_value(&self, key: &str) -> Option<&InfoValue> {
        self.info.iter().find(|e| e.key == key).map(|e| &e.value)
    }

    fn info_text(&self, key: &str) -> Option<String> {
        match self.info_value(key)? {
            InfoValue::Text(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            _ => None,
        }
    }

    /// The title: `/Title` of the information dictionary, else `dc:title`.
    pub fn title(&self) -> Option<String> {
        self.info_text("Title").or_else(|| self.xmp.as_ref()?.title.clone())
    }

    pub fn author(&self) -> Option<String> {
        self.info_text("Author").or_else(|| {
            let c = &self.xmp.as_ref()?.creators;
            (!c.is_empty()).then(|| c.join(", "))
        })
    }

    pub fn subject(&self) -> Option<String> {
        self.info_text("Subject").or_else(|| self.xmp.as_ref()?.description.clone())
    }

    pub fn keywords(&self) -> Option<String> {
        self.info_text("Keywords").or_else(|| self.xmp.as_ref()?.keywords.clone())
    }

    pub fn creator(&self) -> Option<String> {
        self.info_text("Creator").or_else(|| self.xmp.as_ref()?.creator_tool.clone())
    }

    pub fn producer(&self) -> Option<String> {
        self.info_text("Producer").or_else(|| self.xmp.as_ref()?.producer.clone())
    }

    pub fn created(&self) -> Option<PdfDate> {
        match self.info_value("CreationDate") {
            Some(InfoValue::Date(d)) => Some(*d),
            _ => self.xmp.as_ref()?.create_date,
        }
    }

    pub fn modified(&self) -> Option<PdfDate> {
        match self.info_value("ModDate") {
            Some(InfoValue::Date(d)) => Some(*d),
            _ => self.xmp.as_ref()?.modify_date,
        }
    }
}

fn version_str(v: PdfVersion) -> &'static str {
    match v {
        PdfVersion::Pdf10 => "1.0",
        PdfVersion::Pdf11 => "1.1",
        PdfVersion::Pdf12 => "1.2",
        PdfVersion::Pdf13 => "1.3",
        PdfVersion::Pdf14 => "1.4",
        PdfVersion::Pdf15 => "1.5",
        PdfVersion::Pdf16 => "1.6",
        PdfVersion::Pdf17 => "1.7",
        PdfVersion::Pdf20 => "2.0",
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// The information dictionary of `pdf`.
pub(crate) fn info_dict<'a>(pdf: &'a Pdf, trailer: Option<&Dict<'a>>) -> Option<Dict<'a>> {
    if let Some(id) = pdf.xref().info_id() {
        if let Some(d) = pdf.xref().get::<Dict<'a>>(id) {
            return Some(d);
        }
    }
    match trailer_get(pdf, trailer?, b"Info")? {
        Object::Dict(d) => Some(d),
        _ => None,
    }
}

/// The catalog's XMP stream, decoded.
pub(crate) fn xmp_bytes(pdf: &Pdf) -> Option<Vec<u8>> {
    let xref = pdf.xref();
    let catalog = xref.get::<Dict<'_>>(xref.root_id())?;
    let s = catalog.get::<Stream<'_>>(b"Metadata")?;
    let data = s.decoded_data().ok()?;
    Some(data[..data.len().min(MAX_XMP_BYTES)].to_vec())
}

pub(crate) fn document_info(pdf: &Pdf) -> DocumentInfo {
    let data: &[u8] = pdf.data().as_ref();
    let xref = pdf.xref();
    let catalog = xref.get::<Dict<'_>>(xref.root_id());
    let trailer = trailer(pdf);
    let head = &data[..data.len().min(1024)];
    let header_version = find(head, b"%PDF-").and_then(|i| {
        let v: String = head[i + 5..].iter().take(3).map(|&c| c as char).collect();
        (v.len() == 3 && v.as_bytes()[1] == b'.' && v.as_bytes()[0].is_ascii_digit() && v.as_bytes()[2].is_ascii_digit()).then_some(v)
    });
    let catalog_version = catalog.as_ref().and_then(|c| c.get::<Name<'_>>(b"Version")).map(|n| n.as_str().to_owned());
    let mark = catalog.as_ref().and_then(|c| c.get::<Dict<'_>>(b"MarkInfo"));
    let mut info = Vec::new();
    if let Some(d) = info_dict(pdf, trailer.as_ref()) {
        for key in d.keys().take(MAX_INFO_ENTRIES) {
            let k = key.as_str().to_owned();
            if let Some(v) = d.get::<Object<'_>>(key.as_ref()) {
                info.push(InfoEntry { standard: STANDARD_KEYS.contains(&k.as_str()), value: info_value(v, &k), key: k });
            }
        }
    }
    // Standard keys first (in their order), then the custom ones by name
    // (the dictionary's own order is not kept by the parser).
    info.sort_by(|a, b| {
        let rank = |e: &InfoEntry| STANDARD_KEYS.iter().position(|k| *k == e.key).unwrap_or(STANDARD_KEYS.len());
        rank(a).cmp(&rank(b)).then_with(|| a.key.cmp(&b.key))
    });
    let xmp = xmp_bytes(pdf).and_then(|b| parse_xmp(&b));
    // The catalog's /Version counts when it is later than the header's.
    let version = match (&header_version, &catalog_version) {
        (Some(h), Some(c)) if c.len() == 3 && c > h => c.clone(),
        (None, Some(c)) if c.len() == 3 => c.clone(),
        (Some(h), _) => h.clone(),
        _ => version_str(pdf.version()).to_owned(),
    };
    let mut out = DocumentInfo {
        version,
        header_version,
        catalog_version,
        page_count: pdf.pages().len(),
        file_size: data.len() as u64,
        linearized: find(head, b"/Linearized").is_some(),
        tagged: mark.as_ref().and_then(|m| m.get::<bool>(b"Marked")).unwrap_or(false),
        suspects: mark.as_ref().and_then(|m| m.get::<bool>(b"Suspects")).unwrap_or(false),
        has_structure_tree: catalog.as_ref().is_some_and(|c| c.contains_key(b"StructTreeRoot")),
        lang: catalog.as_ref().and_then(|c| c.get::<PdfString<'_>>(b"Lang")).map(|s| text_string(&s)).filter(|s| !s.is_empty()),
        has_form: catalog
            .as_ref()
            .and_then(|c| c.get::<Dict<'_>>(b"AcroForm"))
            .and_then(|f| f.get::<Array<'_>>(b"Fields"))
            .is_some_and(|f| f.raw_iter().next().is_some()),
        has_javascript: catalog.as_ref().is_some_and(|c| {
            c.get::<Dict<'_>>(b"Names").is_some_and(|n| n.contains_key(b"JavaScript"))
                || c.get::<Dict<'_>>(b"OpenAction").and_then(|a| a.get::<Name<'_>>(b"S")).is_some_and(|s| s.as_ref() == b"JavaScript")
        }),
        info,
        xmp,
        ..Default::default()
    };
    if let Some(x) = &out.xmp {
        out.pdfa = x.pdfa_part.as_ref().map(|p| format!("PDF/A-{p}{}", x.pdfa_conformance.as_deref().unwrap_or("").to_ascii_uppercase()));
        out.pdfua = x.pdfua_part.as_ref().map(|p| format!("PDF/UA-{p}"));
        out.pdfx = x.pdfx_version.clone();
    }
    if out.pdfx.is_none() {
        out.pdfx = out.info_text("GTS_PDFXVersion");
    }
    if let Some(t) = &trailer {
        out.encryption = match trailer_get(pdf, t, b"Encrypt") {
            Some(Object::Dict(e)) => Some(encryption_info(&e)),
            _ => None,
        };
        if out.encryption.is_none() && xref.is_encrypted() {
            out.encryption = Some(EncryptionInfo { cipher: "unknown".into(), encrypt_metadata: true, ..Default::default() });
        }
        out.file_id = t.get::<Array<'_>>(b"ID").and_then(|a| {
            let v: Vec<PdfString<'_>> = a.iter::<PdfString<'_>>().take(2).collect();
            (v.len() == 2).then(|| [hex(&v[0]), hex(&v[1])])
        });
    }
    out
}

// ------------------------------------------------------------------- fonts

/// A font the document's pages use.
#[derive(Debug, Clone, PartialEq)]
pub struct FontEntry {
    /// `/BaseFont` without a subset prefix (`/Name` of a Type 3 font).
    pub name: String,
    /// Type1, MMType1, TrueType, Type0, Type3.
    pub subtype: String,
    /// The descendant's subtype of a Type 0 font (CIDFontType0 / 2).
    pub cid_subtype: Option<String>,
    pub embedded: bool,
    /// The name has a subset prefix (`ABCDEF+`).
    pub subset: bool,
    /// The encoding: a name (`WinAnsiEncoding`, `Identity-H`), "Custom"
    /// (a `/Differences` dictionary, with its base), "Embedded CMap", or
    /// `None` (the font's built-in encoding).
    pub encoding: Option<String>,
    /// A `/ToUnicode` map is present (text can be extracted reliably).
    pub to_unicode: bool,
    /// First page (0-based) it is used on.
    pub first_page: usize,
    /// Pages it is used on.
    pub pages: usize,
}

/// What [`crate::Document::fonts`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FontList {
    pub fonts: Vec<FontEntry>,
    /// Pages whose resources were read completely.
    pub pages_scanned: usize,
    /// Every page was read within the budget.
    pub complete: bool,
}

fn font_entry(f: &Dict<'_>, page: usize) -> FontEntry {
    let name_of = |d: &Dict<'_>, k: &[u8]| d.get::<Name<'_>>(k).map(|n| n.as_str().to_owned());
    let subtype = name_of(f, b"Subtype").unwrap_or_default();
    let raw = name_of(f, b"BaseFont").or_else(|| name_of(f, b"Name")).unwrap_or_default();
    let subset = raw.len() > 7 && raw.as_bytes()[6] == b'+' && raw.as_bytes()[..6].iter().all(u8::is_ascii_uppercase);
    let name = if subset { raw[7..].to_owned() } else { raw };
    let descendant = f.get::<Array<'_>>(b"DescendantFonts").and_then(|a| a.iter::<Dict<'_>>().next());
    let descriptor = descendant.as_ref().unwrap_or(f).get::<Dict<'_>>(b"FontDescriptor");
    let embedded = subtype == "Type3"
        || descriptor.is_some_and(|d| d.contains_key(b"FontFile") || d.contains_key(b"FontFile2") || d.contains_key(b"FontFile3"));
    let encoding = match f.get::<Object<'_>>(b"Encoding") {
        Some(Object::Name(n)) => Some(n.as_str().to_owned()),
        Some(Object::Dict(d)) => Some(match name_of(&d, b"BaseEncoding") {
            Some(b) => format!("Custom ({b})"),
            None => "Custom".to_owned(),
        }),
        Some(Object::Stream(_)) => Some("Embedded CMap".to_owned()),
        _ => None,
    };
    FontEntry {
        name,
        cid_subtype: descendant.as_ref().and_then(|d| name_of(d, b"Subtype")),
        subtype,
        embedded,
        subset,
        encoding,
        to_unicode: f.contains_key(b"ToUnicode"),
        first_page: page,
        pages: 0,
    }
}

struct FontScan<'a> {
    budget: usize,
    /// Font object id (or, for a direct font, its description) → index.
    index: HashMap<FontKey, usize>,
    fonts: Vec<FontEntry>,
    _pdf: std::marker::PhantomData<&'a ()>,
}

#[derive(Hash, PartialEq, Eq)]
enum FontKey {
    Obj(ObjectIdentifier),
    Direct(String, String),
}

impl<'a> FontScan<'a> {
    /// The fonts of `resources` and of the form XObjects, patterns and
    /// Type 3 fonts below it, into `used`.
    fn resources(&mut self, res: &Dict<'a>, page: usize, seen: &mut HashSet<ObjectIdentifier>, used: &mut HashSet<usize>, depth: usize) {
        let get = |k: &[u8]| res.get::<Dict<'a>>(k);
        self.parts([get(b"Font"), get(b"XObject"), get(b"Pattern")], page, seen, used, depth);
    }

    /// The `/Font`, `/XObject` and `/Pattern` dictionaries of resources.
    fn parts(
        &mut self,
        [fonts, xobjects, patterns]: [Option<Dict<'a>>; 3],
        page: usize,
        seen: &mut HashSet<ObjectIdentifier>,
        used: &mut HashSet<usize>,
        depth: usize,
    ) {
        if depth > 32 || self.budget == 0 {
            return;
        }
        self.budget -= 1;
        if let Some(fonts) = fonts {
            for key in fonts.keys() {
                if self.budget == 0 || self.fonts.len() >= MAX_FONTS {
                    return;
                }
                self.budget -= 1;
                let Some(f) = fonts.get::<Dict<'a>>(key.as_ref()) else { continue };
                let k = match fonts.get_ref(key.as_ref()) {
                    Some(r) => FontKey::Obj(r.into()),
                    None => FontKey::Direct(
                        f.get::<Name<'_>>(b"BaseFont").map(|n| n.as_str().to_owned()).unwrap_or_default(),
                        f.get::<Name<'_>>(b"Subtype").map(|n| n.as_str().to_owned()).unwrap_or_default(),
                    ),
                };
                let (i, new) = match self.index.get(&k) {
                    Some(&i) => (i, false),
                    None => {
                        self.fonts.push(font_entry(&f, page));
                        self.index.insert(k, self.fonts.len() - 1);
                        (self.fonts.len() - 1, true)
                    }
                };
                used.insert(i);
                // A Type 3 font's glyphs have resources of their own (read
                // once: the font is new).
                if new {
                    if let Some(r) = f.get::<Dict<'a>>(b"Resources") {
                        self.resources(&r, page, seen, used, depth + 1);
                    }
                }
            }
        }
        for d in [xobjects, patterns] {
            let Some(d) = d else { continue };
            for key in d.keys() {
                if self.budget == 0 {
                    return;
                }
                self.budget -= 1;
                if let Some(r) = d.get_ref(key.as_ref()) {
                    if !seen.insert(r.into()) {
                        continue;
                    }
                }
                let Some(s) = d.get::<Stream<'a>>(key.as_ref()) else { continue };
                if let Some(r) = s.dict().get::<Dict<'a>>(b"Resources") {
                    self.resources(&r, page, seen, used, depth + 1);
                }
            }
        }
    }
}

pub(crate) fn fonts(pdf: &Pdf, max_objects: usize) -> FontList {
    let mut scan = FontScan { budget: max_objects, index: HashMap::new(), fonts: Vec::new(), _pdf: std::marker::PhantomData };
    let pages = pdf.pages();
    let mut done = 0;
    for (i, page) in pages.iter().enumerate() {
        if scan.budget == 0 {
            break;
        }
        let mut seen = HashSet::new();
        let mut used = HashSet::new();
        let res = page.resources();
        scan.parts([Some(res.fonts.clone()), Some(res.x_objects.clone()), Some(res.patterns.clone())], i, &mut seen, &mut used, 0);
        // Annotation appearances.
        if let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") {
            for a in annots.iter::<Dict<'_>>().take(1000) {
                let Some(ap) = a.get::<Dict<'_>>(b"AP") else { continue };
                let normal = match ap.get::<Object<'_>>(b"N") {
                    Some(Object::Stream(s)) => vec![s],
                    Some(Object::Dict(states)) => states.keys().take(8).filter_map(|k| states.get::<Stream<'_>>(k.as_ref())).collect(),
                    _ => Vec::new(),
                };
                for s in normal {
                    if !seen.insert(s.obj_id()) {
                        continue;
                    }
                    if let Some(r) = s.dict().get::<Dict<'_>>(b"Resources") {
                        scan.resources(&r, i, &mut seen, &mut used, 1);
                    }
                }
            }
        }
        for u in used {
            scan.fonts[u].pages += 1;
        }
        if scan.budget > 0 {
            done = i + 1;
        }
    }
    let mut fonts = scan.fonts;
    fonts.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.first_page.cmp(&b.first_page)));
    FontList { complete: done == pages.len(), pages_scanned: done, fonts }
}

impl crate::Document {
    /// The document information panel's data: information dictionary,
    /// XMP, version, tagging, standards claimed, encryption. Objects only
    /// (no page is interpreted); cheap enough for the UI thread on most
    /// files, but meant for a background thread.
    pub fn document_info(&self) -> DocumentInfo {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| document_info(&self.pdf))).unwrap_or_default()
    }

    /// The XMP metadata of the catalog (`None` if there is none or it
    /// cannot be read).
    pub fn xmp_metadata(&self) -> Option<XmpMetadata> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| xmp_bytes(&self.pdf).and_then(|b| parse_xmp(&b)))).ok().flatten()
    }

    /// The raw XMP packet, decoded (for showing or saving it).
    pub fn xmp_packet(&self) -> Option<Vec<u8>> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| xmp_bytes(&self.pdf))).ok().flatten()
    }

    /// The fonts the pages use (their resources, form XObjects, patterns,
    /// Type 3 glyphs, annotation appearances), visiting at most
    /// `max_objects` dictionaries: `complete` says whether every page was
    /// read. Sorted by name.
    pub fn fonts(&self, max_objects: usize) -> FontList {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fonts(&self.pdf, max_objects))).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;
    use crate::testpdf::{V, simple};
    use std::sync::Arc;

    fn open(bytes: Vec<u8>) -> Arc<Document> {
        Document::from_bytes(Arc::new(bytes)).expect("test document opens")
    }

    #[test]
    fn parses_pdf_and_iso_dates() {
        let d = PdfDate::parse("D:20231225143015+01'30'").unwrap();
        assert_eq!((d.year, d.month, d.day, d.hour, d.minute, d.second, d.utc_offset_minutes), (2023, 12, 25, 14, 30, 15, Some(90)));
        assert_eq!(d.to_string(), "2023-12-25T14:30:15+01:30");
        assert_eq!(PdfDate::parse("D:2023").unwrap().to_string(), "2023-01-01T00:00:00");
        assert_eq!(PdfDate::parse("D:199812231952-08'00").unwrap().utc_offset_minutes, Some(-480));
        assert_eq!(PdfDate::parse("20200101120000Z").unwrap().utc_offset_minutes, Some(0));
        assert_eq!(PdfDate::parse("2024-03-01T10:20:30.25+02:00").unwrap().to_string(), "2024-03-01T10:20:30+02:00");
        assert_eq!(PdfDate::parse("2024-03").unwrap().to_string(), "2024-03-01T00:00:00");
        assert_eq!(PdfDate::parse("2024-03-05T08:09Z").unwrap().to_string(), "2024-03-05T08:09:00Z");
        for bad in ["", "D:", "D:20231301", "hello", "2024-13-01", "D:2023122525"] {
            assert_eq!(PdfDate::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn decodes_permissions() {
        // -3904: everything but bits 3..6 and 9..12 ... as the test builder uses.
        let all = Permissions::from_bits(-4, 3);
        assert!(all.print && all.copy && all.modify && all.annotate && all.fill_forms && all.assemble && all.print_high_quality);
        let none = Permissions::from_bits(-3904, 3);
        assert_eq!(none, Permissions::default());
        // Print only, low quality.
        let p = Permissions::from_bits(0b100, 3);
        assert!(p.print && !p.print_high_quality && !p.copy);
        // Revision 2: the later bits follow the early ones.
        let r2 = Permissions::from_bits(0b110100, 2);
        assert!(r2.print && r2.print_high_quality && r2.copy && r2.extract_for_accessibility && !r2.modify && !r2.assemble);
    }

    const XMP: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="3" pdfaid:conformance="b"/>
  <rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">
   <dc:title><rdf:Alt><rdf:li xml:lang="de">Rechnung</rdf:li><rdf:li xml:lang="x-default">Invoice 42</rdf:li></rdf:Alt></dc:title>
   <dc:creator><rdf:Seq><rdf:li>Ana</rdf:li><rdf:li>Ivo</rdf:li></rdf:Seq></dc:creator>
   <dc:subject><rdf:Bag><rdf:li>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>
  </rdf:Description>
  <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:pdf="http://ns.adobe.com/pdf/1.3/">
   <xmp:CreateDate>2024-01-02T03:04:05+01:00</xmp:CreateDate>
   <xmp:CreatorTool>Writer &amp; Co</xmp:CreatorTool>
   <pdf:Producer>pdfrust</pdf:Producer>
  </rdf:Description>
  <rdf:Description rdf:about="" xmlns:pdfuaid="http://www.aiim.org/pdfua/ns/id/"><pdfuaid:part>1</pdfuaid:part></rdf:Description>
  <rdf:Description rdf:about="" xmlns:fx="urn:factur-x:pdfa:CrossIndustryDocument:invoice:1p0#">
   <fx:DocumentType>INVOICE</fx:DocumentType>
   <fx:DocumentFileName>factur-x.xml</fx:DocumentFileName>
   <fx:Version>1.0</fx:Version>
   <fx:ConformanceLevel>EN 16931</fx:ConformanceLevel>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

    #[test]
    fn reads_xmp() {
        let x = parse_xmp(XMP.as_bytes()).unwrap();
        assert_eq!(x.title.as_deref(), Some("Invoice 42"));
        assert_eq!(x.creators, ["Ana", "Ivo"]);
        assert_eq!(x.subject, ["a", "b"]);
        assert_eq!(x.create_date.unwrap().to_string(), "2024-01-02T03:04:05+01:00");
        assert_eq!(x.creator_tool.as_deref(), Some("Writer & Co"));
        assert_eq!(x.producer.as_deref(), Some("pdfrust"));
        assert_eq!((x.pdfa_part.as_deref(), x.pdfa_conformance.as_deref()), (Some("3"), Some("b")));
        assert_eq!(x.pdfua_part.as_deref(), Some("1"));
        let inv = x.invoice.unwrap();
        assert_eq!(inv.conformance_level.as_deref(), Some("EN 16931"));
        assert_eq!(inv.document_file_name.as_deref(), Some("factur-x.xml"));
        assert_eq!(inv.document_type.as_deref(), Some("INVOICE"));
        // UTF-16 packets read as well.
        let mut utf16 = vec![0xFE, 0xFF];
        for u in XMP.encode_utf16() {
            utf16.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(parse_xmp(&utf16).unwrap().title.as_deref(), Some("Invoice 42"));
        assert!(parse_xmp(b"not xml").is_none());
    }

    #[test]
    fn reads_the_information_dictionary_and_facts() {
        let mut b = simple(
            2,
            &[
                ("Metadata", V::Ref(60)),
                ("MarkInfo", V::dict(&[("Marked", V::Bool(true))])),
                ("Lang", V::str("hr-HR")),
                ("Version", V::name("1.7")),
            ],
            |_| Vec::new(),
        );
        b.stream(60, &[("Type", V::name("Metadata")), ("Subtype", V::name("XML"))], XMP.as_bytes());
        b.add(
            70,
            V::dict(&[
                ("Title", V::text("Ra\u{10d}un")),
                // PDFDocEncoding: 0x8D, 0x8E are the curly double quotes.
                ("Author", V::Str(b"Mr \x8DSmith\x8E".to_vec())),
                ("CreationDate", V::str("D:20240102030405Z")),
                ("Trapped", V::name("False")),
                ("Department", V::str("Sales")),
                ("Pages", V::Int(2)),
            ]),
        );
        let bytes = b.finish(1);
        // The builder has no /Info in the trailer: add one.
        let s = String::from_utf8_lossy(&bytes).into_owned();
        let bytes: Vec<u8> = {
            let at = s.rfind("trailer\n<<").unwrap() + "trailer\n<<".len();
            let mut v = bytes[..at].to_vec();
            v.extend_from_slice(b"/Info 70 0 R ");
            v.extend_from_slice(&bytes[at..]);
            v
        };
        let doc = open(bytes);
        let info = doc.document_info();
        assert_eq!(info.page_count, 2);
        assert_eq!(info.header_version.as_deref(), Some("1.6"));
        assert_eq!(info.catalog_version.as_deref(), Some("1.7"));
        assert_eq!(info.version, "1.7");
        assert!(info.tagged && !info.suspects && !info.linearized && !info.has_structure_tree);
        assert_eq!(info.lang.as_deref(), Some("hr-HR"));
        assert_eq!(info.title().as_deref(), Some("Ra\u{10d}un"));
        assert_eq!(info.author().as_deref(), Some("Mr \u{201C}Smith\u{201D}"));
        assert_eq!(info.created().unwrap().to_string(), "2024-01-02T03:04:05Z");
        assert_eq!(info.info_value("Trapped"), Some(&InfoValue::Name("False".into())));
        let custom: Vec<_> = info.info.iter().filter(|e| !e.standard).map(|e| e.key.as_str()).collect();
        assert_eq!(custom, ["Department", "Pages"]);
        assert_eq!(info.info_value("Pages"), Some(&InfoValue::Number(2.0)));
        assert_eq!(info.pdfa.as_deref(), Some("PDF/A-3B"));
        assert_eq!(info.pdfua.as_deref(), Some("PDF/UA-1"));
        assert_eq!(info.producer().as_deref(), Some("pdfrust"));
        assert!(info.encryption.is_none());
        assert_eq!(doc.xmp_metadata().unwrap().title.as_deref(), Some("Invoice 42"));
    }

    #[test]
    fn reads_the_encryption_dictionary() {
        let mut b = simple(1, &[], |_| Vec::new());
        b.encrypt("", "owner", -3904);
        let doc = open(b.finish(1));
        let e = doc.document_info().encryption.expect("encrypted");
        assert_eq!((e.filter.as_str(), e.v, e.r, e.length_bits), ("Standard", 2, Some(3), 128));
        assert_eq!(e.cipher, "RC4 128-bit");
        assert_eq!(e.p, Some(-3904));
        assert_eq!(e.permissions, Some(Permissions::default()));
        assert!(doc.document_info().file_id.is_some());
    }

    #[test]
    fn lists_fonts_within_a_budget() {
        let mut b = simple(3, &[], |i| {
            if i == 2 {
                // Its own resources: a font through a form XObject.
                vec![("Resources".into(), V::dict(&[("XObject", V::dict(&[("X1", V::Ref(80))]))]))]
            } else {
                Vec::new()
            }
        });
        b.stream(80, &[("Type", V::name("XObject")), ("Subtype", V::name("Form")), ("Resources", V::dict(&[("Font", V::dict(&[("F9", V::Ref(81))]))]))], b"");
        b.add(
            81,
            V::dict(&[
                ("Type", V::name("Font")),
                ("Subtype", V::name("Type0")),
                ("BaseFont", V::name("ABCDEF+NotoSans")),
                ("Encoding", V::name("Identity-H")),
                ("ToUnicode", V::Ref(83)),
                ("DescendantFonts", V::Arr(vec![V::Ref(82)])),
            ]),
        );
        b.add(82, V::dict(&[("Type", V::name("Font")), ("Subtype", V::name("CIDFontType2")), ("FontDescriptor", V::Ref(84))]));
        b.stream(83, &[], b"");
        b.add(84, V::dict(&[("Type", V::name("FontDescriptor")), ("FontFile2", V::Ref(83))]));
        let doc = open(b.finish(1));
        let list = doc.fonts(10_000);
        assert!(list.complete);
        assert_eq!(list.pages_scanned, 3);
        assert_eq!(list.fonts.len(), 2, "{:#?}", list.fonts);
        let helv = list.fonts.iter().find(|f| f.name == "Helvetica").unwrap();
        assert_eq!((helv.subtype.as_str(), helv.embedded, helv.subset, helv.first_page, helv.pages), ("Type1", false, false, 0, 2));
        let noto = list.fonts.iter().find(|f| f.name == "NotoSans").unwrap();
        assert!(noto.embedded && noto.subset && noto.to_unicode);
        assert_eq!((noto.encoding.as_deref(), noto.cid_subtype.as_deref(), noto.first_page), (Some("Identity-H"), Some("CIDFontType2"), 2));
        let partial = doc.fonts(3);
        assert!(!partial.complete);
    }
}
