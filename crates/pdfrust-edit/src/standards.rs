//! PDF/A and PDF/X: what a document claims, structural checks this crate
//! can make, and a conversion to PDF/A-2b or PDF/A-3b where the fixes are
//! safe to automate.
//!
//! The checks are structural: they read the objects, the content streams
//! (for device colour) and the XMP packet, not font programs, ICC profile
//! contents or image data. A file that passes them is not certified; one
//! that fails one of them is certainly not conformant. What is checked:
//!
//! - no encryption; a file identifier; the PDF version the part allows;
//! - every font embedded (Type 3 fonts count as embedded);
//! - an output intent (`GTS_PDFA1` for PDF/A, `GTS_PDFX` for PDF/X) with a
//!   destination profile; device colour (content operators, colour spaces
//!   of images, shadings and resources) matching its components (RGB needs
//!   an RGB profile, CMYK a CMYK one; PDF/X-1a: no RGB or calibrated
//!   colour at all);
//! - no JavaScript, no Launch, Sound, Movie, ResetForm, ImportData, Hide,
//!   SetOCGState, Rendition, Trans or GoTo3DView actions, no named actions
//!   other than the four page ones, no additional-actions dictionaries on
//!   the catalog, pages, fields and widgets;
//! - PDF/A-1, PDF/X-1a and PDF/X-3: no transparency (soft masks, constant
//!   alpha below 1, blend modes other than Normal, transparency groups);
//! - XMP metadata present (PDF/A-1: unfiltered) with `pdfaid:part` and
//!   `pdfaid:conformance` (PDF/X-4: `pdfxid:GTS_PDFXVersion`), and the
//!   information dictionary's title, author, subject, keywords, creator,
//!   producer and dates the same as the XMP's;
//! - annotations: none of the forbidden types, the Print flag set and the
//!   Hidden, Invisible, NoView and ToggleNoView flags clear, a normal
//!   appearance (PDF/A-2 and 3; Popup and Link exempt);
//!   `/NeedAppearances` not true; no XFA;
//! - no LZW, no PostScript or reference XObjects, no image `/Interpolate
//!   true`; PDF/A-1: no optional content;
//! - embedded files: none in PDF/A-1; PDF/A-2 only allows embedded PDF/A
//!   files, which this crate cannot verify (so any fails); PDF/A-3 allows
//!   any, each file specification with `/AFRelationship`, its embedded file
//!   stream with a MIME `/Subtype`, and associated through an `/AF` array;
//! - PDF/X: `/Trapped` True or False, every page with a TrimBox or ArtBox
//!   (not both) inside its MediaBox (and BleedBox), `/GTS_PDFXVersion` in
//!   the information dictionary (X-1a, X-3).
//!
//! [`convert_to_pdfa`] makes only these changes: an output intent with the
//! caller's ICC profile (or, without one, the built-in sRGB profile of
//! [`builtin_srgb_icc`]); annotation flags; forbidden actions, scripts and
//! additional actions removed; LZW streams re-encoded with Flate; image
//! interpolation turned off; optional content configurations named;
//! `/AFRelationship`, `/AF` and MIME types of attached files (PDF/A-3);
//! a new file identifier; XMP rebuilt from the information dictionary (an
//! existing packet's other properties are not kept). Then every check runs
//! again; only if all pass is the `pdfaid` identification written.

use std::path::Path;

use hayro_syntax::Pdf;
use rustc_hash::FxHashSet;

use crate::optimize::model::{self, Dict, Item, Model, Obj, Stream};
use crate::source::Doc;
use crate::{EditError, Options, Outcome, ProcessError, Progress};

/// A standard checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Standard {
    PdfA1b,
    PdfA2b,
    PdfA3b,
    PdfX1a,
    PdfX3,
    PdfX4,
}

impl Standard {
    pub fn name(self) -> &'static str {
        match self {
            Standard::PdfA1b => "PDF/A-1b",
            Standard::PdfA2b => "PDF/A-2b",
            Standard::PdfA3b => "PDF/A-3b",
            Standard::PdfX1a => "PDF/X-1a",
            Standard::PdfX3 => "PDF/X-3",
            Standard::PdfX4 => "PDF/X-4",
        }
    }

    fn pdfa(self) -> Option<u8> {
        match self {
            Standard::PdfA1b => Some(1),
            Standard::PdfA2b => Some(2),
            Standard::PdfA3b => Some(3),
            _ => None,
        }
    }

    /// The highest PDF version allowed (1.x as x).
    fn max_version(self) -> u32 {
        match self {
            Standard::PdfA1b | Standard::PdfX1a | Standard::PdfX3 => 4,
            Standard::PdfX4 => 6,
            Standard::PdfA2b | Standard::PdfA3b => 7,
        }
    }

    fn no_transparency(self) -> bool {
        matches!(self, Standard::PdfA1b | Standard::PdfX1a | Standard::PdfX3)
    }
}

/// One failed check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// A short identifier of the check ("fonts-embedded", ...).
    pub rule: &'static str,
    pub message: String,
    /// Whether [`convert_to_pdfa`] fixes it.
    pub fixable: bool,
}

/// The result of [`check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conformance {
    pub standard: Standard,
    /// Every structural check passed (see the module documentation for
    /// what that does and does not mean).
    pub passes: bool,
    pub issues: Vec<Issue>,
}

/// What a document says it conforms to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Claims {
    /// `pdfaid:part` and `pdfaid:conformance`.
    pub pdfa: Option<(u32, String)>,
    /// `pdfxid:GTS_PDFXVersion` or the information dictionary's
    /// `/GTS_PDFXVersion`.
    pub pdfx: Option<String>,
    /// `pdfuaid:part`.
    pub pdfua: Option<u32>,
}

/// What `doc` claims.
pub fn detect(doc: &Doc) -> Claims {
    let m = model::load(doc.pdf());
    claims(&m, doc.pdf())
}

fn claims(m: &Model, pdf: &Pdf) -> Claims {
    let xmp = xmp_of(m, pdf).unwrap_or_default();
    let pdfa = xmp_value(&xmp, "pdfaid:part").and_then(|p| p.trim().parse().ok()).map(|p| (p, xmp_value(&xmp, "pdfaid:conformance").unwrap_or_default()));
    let pdfx = xmp_value(&xmp, "pdfxid:GTS_PDFXVersion").or_else(|| info_text(m, b"GTS_PDFXVersion"));
    let pdfua = xmp_value(&xmp, "pdfuaid:part").and_then(|p| p.trim().parse().ok());
    Claims { pdfa, pdfx, pdfua }
}

/// Check `doc` against `standard`.
pub fn check(doc: &Doc, standard: Standard) -> Conformance {
    let m = model::load(doc.pdf());
    let has_id = trailer_has_id(doc.pdf().data().as_ref());
    let issues = check_model(&m, doc.pdf(), standard, doc.is_encrypted(), has_id, true);
    Conformance { standard, passes: issues.is_empty(), issues }
}

// ---------------------------------------------------------------- checks

const FORBIDDEN_ACTIONS: [&[u8]; 11] = [
    b"JavaScript", b"Launch", b"Sound", b"Movie", b"ResetForm", b"ImportData", b"Hide", b"SetOCGState", b"Rendition", b"Trans", b"GoTo3DView",
];

fn is_forbidden_action(d: &Dict) -> bool {
    match d.name(b"S") {
        Some(s) if FORBIDDEN_ACTIONS.contains(&s) => true,
        Some(b"Named") => !matches!(d.name(b"N"), Some(b"NextPage" | b"PrevPage" | b"FirstPage" | b"LastPage")),
        _ => false,
    }
}

fn every_dict<'m>(m: &'m Model, mut f: impl FnMut(u32, &'m Dict)) {
    fn walk<'m>(n: u32, o: &'m Obj, f: &mut impl FnMut(u32, &'m Dict), depth: u32) {
        if depth > 64 {
            return;
        }
        match o {
            Obj::Dict(d) => {
                f(n, d);
                d.0.iter().for_each(|(_, v)| walk(n, v, f, depth + 1));
            }
            Obj::Array(a) => a.iter().for_each(|v| walk(n, v, f, depth + 1)),
            _ => {}
        }
    }
    let reach = m.reachable();
    for (n, item) in m.objects.iter().enumerate() {
        let n = n as u32;
        if !reach.contains(&n) {
            continue;
        }
        match item {
            Some(Item::Obj(o)) => walk(n, o, &mut f, 0),
            Some(Item::Stream(s)) => {
                f(n, &s.dict);
                s.dict.0.iter().for_each(|(_, v)| walk(n, v, &mut f, 1));
            }
            None => {}
        }
    }
}

fn info_text(m: &Model, key: &[u8]) -> Option<String> {
    let info = m.dict(m.info?)?;
    match m.resolve(info.get(key)?)? {
        Obj::Str(s) => Some(text_string(s)),
        Obj::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

/// A PDF text string (UTF-16BE with its mark, else PDFDocEncoding).
fn text_string(s: &[u8]) -> String {
    if s.starts_with(&[0xFE, 0xFF]) {
        let u: Vec<u16> = s[2..].chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
        return String::from_utf16_lossy(&u);
    }
    if s.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&s[3..]).into_owned();
    }
    s.iter().map(|&b| pdfdoc_char(b)).collect()
}

fn pdfdoc_char(b: u8) -> char {
    if b < 0x80 && !(0x18..0x20).contains(&b) || (0xA1..=0xFF).contains(&b) && b != 0xAD {
        return b as char;
    }
    // The few bytes whose characters are elsewhere in Unicode.
    const CANDIDATES: [u32; 41] = [
        0x2022, 0x2020, 0x2021, 0x2026, 0x2014, 0x2013, 0x0192, 0x2044, 0x2039, 0x203A, 0x2212, 0x2030, 0x201E, 0x201C, 0x201D, 0x2018,
        0x2019, 0x201A, 0x2122, 0xFB01, 0xFB02, 0x0141, 0x0152, 0x0160, 0x0178, 0x017D, 0x0131, 0x0142, 0x0153, 0x0161, 0x017E, 0x20AC,
        0x02D8, 0x02C7, 0x02C6, 0x02D9, 0x02DD, 0x02DB, 0x02DA, 0x02DC, 0xFFFD,
    ];
    CANDIDATES.iter().filter_map(|&u| char::from_u32(u)).find(|&c| crate::encrypt::pdfdoc_byte(c) == Some(b)).unwrap_or('\u{FFFD}')
}

fn trailer_has_id(data: &[u8]) -> bool {
    let tail = &data[data.len().saturating_sub(64 << 10)..];
    let Some(sx) = tail.windows(9).rposition(|w| w == b"startxref") else { return false };
    // The last trailer or cross-reference stream dictionary: the region
    // before startxref (a table's trailer) or at the offset it names.
    let before = &tail[sx.saturating_sub(4096)..sx];
    if before.windows(7).rposition(|w| w == b"trailer").is_some_and(|t| before[t..].windows(3).any(|w| w == b"/ID")) {
        return true;
    }
    let digits: String = tail[sx + 9..].iter().skip_while(|b| b.is_ascii_whitespace()).take_while(|b| b.is_ascii_digit()).map(|&b| b as char).collect();
    let Ok(off) = digits.parse::<usize>() else { return false };
    let region = &data[off.min(data.len())..data.len().min(off + 4096)];
    let end = region.windows(6).position(|w| w == b"stream").unwrap_or(region.len());
    region[..end].windows(3).any(|w| w == b"/ID")
}

fn xmp_of(m: &Model, pdf: &Pdf) -> Option<String> {
    let r = m.catalog()?.get(b"Metadata")?.as_ref()?;
    let data = m.decoded(pdf, r)?;
    Some(String::from_utf8_lossy(&data).into_owned())
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// The value of XMP property `tag`, as an element or an attribute (for
/// arrays, the first item).
pub(crate) fn xmp_value(xmp: &str, tag: &str) -> Option<String> {
    let attr = format!("{tag}=");
    if let Some(i) = xmp.find(&attr) {
        let rest = &xmp[i + attr.len()..];
        let q = rest.chars().next()?;
        if q == '"' || q == '\'' {
            let end = rest[1..].find(q)?;
            return Some(unescape(&rest[1..1 + end]));
        }
    }
    let open = format!("<{tag}");
    let i = xmp.find(&open)?;
    let rest = &xmp[i + open.len()..];
    let gt = rest.find('>')?;
    if rest[..gt].ends_with('/') {
        return None;
    }
    let close = format!("</{tag}>");
    let body = &rest[gt + 1..rest.find(&close)?];
    // rdf:Alt, rdf:Seq, rdf:Bag: the first rdf:li.
    if let Some(li) = body.find("<rdf:li") {
        let b = &body[li..];
        let gt = b.find('>')?;
        let end = b.find("</rdf:li>")?;
        return Some(unescape(b[gt + 1..end].trim()));
    }
    Some(unescape(body.trim()))
}

/// A PDF date as (year, month, day, hour, minute, second, offset minutes).
fn parse_pdf_date(s: &str) -> Option<(i32, u32, u32, u32, u32, u32, i32)> {
    let s = s.strip_prefix("D:").unwrap_or(s);
    let num = |a: usize, b: usize, def: u32| -> Option<u32> { if s.len() >= b { s.get(a..b)?.parse().ok() } else { Some(def) } };
    let y: i32 = s.get(0..4)?.parse().ok()?;
    let (mo, d, h, mi, se) = (num(4, 6, 1)?, num(6, 8, 1)?, num(8, 10, 0)?, num(10, 12, 0)?, num(12, 14, 0)?);
    let tz = s.get(14..).unwrap_or("");
    let off = match tz.chars().next() {
        Some('+') | Some('-') => {
            let sign = if tz.starts_with('-') { -1 } else { 1 };
            let digits: String = tz[1..].chars().filter(char::is_ascii_digit).collect();
            let hh: i32 = digits.get(0..2).and_then(|x| x.parse().ok()).unwrap_or(0);
            let mm: i32 = digits.get(2..4).and_then(|x| x.parse().ok()).unwrap_or(0);
            sign * (hh * 60 + mm)
        }
        _ => 0,
    };
    Some((y, mo, d, h, mi, se, off))
}

fn parse_iso_date(s: &str) -> Option<(i32, u32, u32, u32, u32, u32, i32)> {
    let s = s.trim();
    let digits: String = s.chars().take(19).filter(char::is_ascii_digit).collect();
    let y: i32 = digits.get(0..4)?.parse().ok()?;
    let g = |a: usize, def: u32| digits.get(a..a + 2).and_then(|x| x.parse().ok()).unwrap_or(def);
    let rest = s.get(19..).unwrap_or("");
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let off = match rest.chars().next() {
        Some('+') | Some('-') => {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let d: String = rest[1..].chars().filter(char::is_ascii_digit).collect();
            sign * (d.get(0..2).and_then(|x| x.parse::<i32>().ok()).unwrap_or(0) * 60 + d.get(2..4).and_then(|x| x.parse::<i32>().ok()).unwrap_or(0))
        }
        _ => 0,
    };
    Some((y, g(4, 1), g(6, 1), g(8, 0), g(10, 0), g(12, 0), off))
}

fn iso_of_pdf_date(s: &str) -> Option<String> {
    let (y, mo, d, h, mi, se, off) = parse_pdf_date(s)?;
    let tz = if off == 0 { "Z".to_owned() } else { format!("{}{:02}:{:02}", if off < 0 { '-' } else { '+' }, off.abs() / 60, off.abs() % 60) };
    Some(format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{se:02}{tz}"))
}

fn info_dict_text(m: &Model) -> Vec<(&'static str, String)> {
    let mut v = Vec::new();
    for key in ["Title", "Author", "Subject", "Keywords", "Creator", "Producer", "CreationDate", "ModDate", "Trapped"] {
        if let Some(t) = info_text(m, key.as_bytes()) {
            v.push((key, t));
        }
    }
    v
}

fn colour_components_of_profile(data: &[u8]) -> Option<usize> {
    match data.get(16..20)? {
        b"RGB " => Some(3),
        b"GRAY" => Some(1),
        b"CMYK" => Some(4),
        b"Lab " => Some(3),
        _ => None,
    }
}

/// The output intent of `subtype` and its profile's components.
fn output_intent(m: &Model, pdf: &Pdf, subtype: &[u8]) -> Option<(Option<usize>, bool)> {
    let Some(Obj::Array(ois)) = m.catalog()?.get(b"OutputIntents").and_then(|o| m.resolve(o)) else { return None };
    for oi in ois {
        let Some(d) = m.resolve_dict(oi) else { continue };
        if d.name(b"S") != Some(subtype) {
            continue;
        }
        let profile = d.get(b"DestOutputProfile").and_then(Obj::as_ref);
        let comps = profile.and_then(|p| {
            m.stream(p).and_then(|s| s.dict.get(b"N").and_then(Obj::as_i64).map(|n| n as usize)).or_else(|| m.decoded(pdf, p).and_then(|d| colour_components_of_profile(&d)))
        });
        let registered = d.get(b"OutputConditionIdentifier").is_some();
        return Some((comps.or(if profile.is_some() { Some(0) } else { None }), profile.is_none() && registered));
    }
    None
}

pub(crate) fn check_model(m: &Model, pdf: &Pdf, std: Standard, encrypted: bool, has_id: bool, expect_claim: bool) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut add = |rule: &'static str, fixable: bool, message: String| {
        if !issues.iter().any(|i: &Issue| i.rule == rule && i.message == message) {
            issues.push(Issue { rule, message, fixable });
        }
    };
    let part = std.pdfa();
    let is_x = part.is_none();
    if encrypted {
        add("encryption", true, "the file is encrypted".into());
    }
    if !has_id && part.is_some() {
        add("file-id", true, "the trailer has no file identifier".into());
    }
    let v = if m.version >= 20 { 20 } else { m.version };
    if v > std.max_version() {
        add("version", false, format!("PDF {} is newer than {} allows", model::version_header(v), std.name()));
    }
    // Fonts.
    let reach = m.reachable();
    for (n, item) in m.objects.iter().enumerate() {
        let Some(d) = item.as_ref().and_then(Item::dict) else { continue };
        if d.name(b"Type") != Some(b"Font") || matches!(d.name(b"Subtype"), Some(b"Type3" | b"CIDFontType0" | b"CIDFontType2")) {
            continue;
        }
        let embedded = crate::optimize::font_descriptor(m, d)
            .is_some_and(|fd| [&b"FontFile"[..], b"FontFile2", b"FontFile3"].iter().any(|k| fd.get(k).is_some()));
        if !embedded && reach.contains(&(n as u32)) {
            add("fonts-embedded", false, format!("font {} is not embedded", String::from_utf8_lossy(d.name(b"BaseFont").unwrap_or(b"?"))));
        }
    }
    // Output intent and device colour.
    let oi = output_intent(m, pdf, if is_x { b"GTS_PDFX" } else { b"GTS_PDFA1" });
    match oi {
        None => add("output-intent", part.is_some(), format!("no {} output intent", if is_x { "GTS_PDFX" } else { "GTS_PDFA1" })),
        Some((None, registered)) if !registered || std == Standard::PdfX4 || part.is_some() => {
            add("output-intent", part.is_some(), "the output intent has no destination profile".into())
        }
        _ => {}
    }
    let scan = crate::optimize::scan(m, pdf);
    let mut device = scan.device;
    let mut calibrated = false;
    every_dict(m, |_, d| {
        for (k, v) in &d.0 {
            if k == b"Alternate" {
                continue;
            }
            let names: Vec<&[u8]> = match v {
                Obj::Name(n) if matches!(&k[..], b"ColorSpace" | b"CS") || d.get(b"Type").is_none() => vec![n],
                Obj::Array(a) => a.iter().take(2).filter_map(Obj::as_name).collect(),
                _ => Vec::new(),
            };
            for n in names {
                match n {
                    b"DeviceGray" => device[0] = true,
                    b"DeviceRGB" => device[1] = true,
                    b"DeviceCMYK" => device[2] = true,
                    b"CalRGB" | b"Lab" | b"ICCBased" | b"CalGray" => calibrated = true,
                    _ => {}
                }
            }
        }
    });
    let comps = oi.and_then(|o| o.0);
    if std == Standard::PdfX1a {
        if device[1] {
            add("device-colour", false, "RGB colour is used (PDF/X-1a allows only CMYK, gray and spot colours)".into());
        }
        if calibrated {
            add("device-colour", false, "calibrated or ICC-based colour is used (not in PDF/X-1a)".into());
        }
    } else {
        if device[1] && comps.is_some_and(|c| c != 3) {
            add("device-colour", false, "DeviceRGB is used but the output intent is not an RGB profile".into());
        }
        if device[2] && comps.is_some_and(|c| c != 4) {
            add("device-colour", false, "DeviceCMYK is used but the output intent is not a CMYK profile".into());
        }
    }
    // Actions and scripts.
    let cat = m.catalog().cloned().unwrap_or_default();
    if cat.get(b"Names").and_then(|n| m.resolve_dict(n)).is_some_and(|n| n.contains(b"JavaScript")) {
        add("javascript", true, "document JavaScript".into());
    }
    if cat.contains(b"AA") {
        add("actions", true, "the catalog has additional actions".into());
    }
    let pages = m.pages();
    for (i, &p) in pages.iter().enumerate() {
        if m.dict(p).is_some_and(|d| d.contains(b"AA")) {
            add("actions", true, format!("page {} has additional actions", i + 1));
        }
    }
    let mut forbidden = 0;
    let mut widget_aa = false;
    every_dict(m, |_, d| {
        if is_forbidden_action(d) {
            forbidden += 1;
        }
        if (d.contains(b"FT") || d.name(b"Subtype") == Some(b"Widget")) && d.contains(b"AA") {
            widget_aa = true;
        }
    });
    if forbidden > 0 {
        add("actions", true, format!("{forbidden} forbidden actions (JavaScript, Launch, ...)"));
    }
    if widget_aa && part.is_some() {
        add("actions", true, "form fields with additional actions".into());
    }
    // Transparency.
    if std.no_transparency() {
        let mut found = Vec::new();
        every_dict(m, |_, d| {
            if d.name(b"Type") == Some(b"ExtGState") || d.contains(b"CA") || d.contains(b"ca") || d.contains(b"BM") {
                if d.get(b"SMask").is_some_and(|s| s.as_name() != Some(b"None")) {
                    found.push("a soft mask");
                }
                for k in [&b"CA"[..], b"ca"] {
                    if d.get(k).and_then(Obj::as_f64).is_some_and(|a| a < 1.0) {
                        found.push("constant alpha below 1");
                    }
                }
                if d.get(b"BM").and_then(Obj::as_name).is_some_and(|b| !matches!(b, b"Normal" | b"Compatible")) {
                    found.push("a blend mode");
                }
            }
            if d.name(b"Subtype") == Some(b"Image") && d.contains(b"SMask") {
                found.push("an image with a soft mask");
            }
            if d.get(b"Group").and_then(|g| m.resolve_dict(g)).is_some_and(|g| g.name(b"S") == Some(b"Transparency")) {
                found.push("a transparency group");
            }
        });
        found.sort_unstable();
        found.dedup();
        for f in found {
            add("transparency", false, format!("{f} ({} allows no transparency)", std.name()));
        }
    }
    // XMP.
    let xmp = xmp_of(m, pdf);
    match (&xmp, part) {
        (None, Some(_)) => add("xmp", true, "no XMP metadata".into()),
        (None, None) if std == Standard::PdfX4 => add("xmp", true, "no XMP metadata".into()),
        _ => {}
    }
    if let Some(x) = &xmp {
        if part == Some(1) {
            if let Some(r) = cat.get(b"Metadata").and_then(Obj::as_ref) {
                if m.stream(r).is_some_and(|s| !s.filters().is_empty()) {
                    add("xmp", true, "the metadata stream is compressed (PDF/A-1)".into());
                }
            }
        }
        if expect_claim {
            if let Some(p) = part {
                let claimed = xmp_value(x, "pdfaid:part");
                if claimed.as_deref().map(str::trim) != Some(&p.to_string()) {
                    add("identification", true, format!("the XMP does not identify the file as PDF/A-{p} (pdfaid:part {claimed:?})"));
                }
                let conf = xmp_value(x, "pdfaid:conformance").unwrap_or_default();
                if !conf.eq_ignore_ascii_case("B") && !conf.eq_ignore_ascii_case("A") && !(p > 1 && conf.eq_ignore_ascii_case("U")) {
                    add("identification", true, format!("pdfaid:conformance is {conf:?}"));
                }
            }
            if std == Standard::PdfX4 && xmp_value(x, "pdfxid:GTS_PDFXVersion").is_none_or(|v| !v.starts_with("PDF/X-4")) {
                add("identification", false, "the XMP does not identify the file as PDF/X-4".into());
            }
        }
        // Info and XMP agree.
        for (key, value) in info_dict_text(m) {
            let (tag, date) = match key {
                "Title" => ("dc:title", false),
                "Author" => ("dc:creator", false),
                "Subject" => ("dc:description", false),
                "Keywords" => ("pdf:Keywords", false),
                "Creator" => ("xmp:CreatorTool", false),
                "Producer" => ("pdf:Producer", false),
                "CreationDate" => ("xmp:CreateDate", true),
                "ModDate" => ("xmp:ModifyDate", true),
                "Trapped" => ("pdf:Trapped", false),
                _ => continue,
            };
            let x_value = xmp_value(x, tag);
            let same = match (date, &x_value) {
                (true, Some(xv)) => parse_pdf_date(&value).is_some() && parse_pdf_date(&value) == parse_iso_date(xv),
                (false, Some(xv)) => xv == &value,
                (_, None) => false,
            };
            if !same && part.is_some() {
                add("info-xmp", true, format!("/{key} of the information dictionary and {tag} of the XMP differ"));
            }
        }
    }
    // Annotations.
    for (i, &p) in pages.iter().enumerate() {
        let Some(Obj::Array(annots)) = m.dict(p).and_then(|d| d.get(b"Annots")).and_then(|o| m.resolve(o)) else { continue };
        for a in annots {
            let Some(ad) = m.resolve_dict(a) else { continue };
            let sub = ad.name(b"Subtype").unwrap_or(b"");
            let forbidden_types: &[&[u8]] = match part {
                Some(1) => &[b"Sound", b"Movie", b"FileAttachment", b"3D", b"RichMedia", b"Screen"],
                Some(2) => &[b"Sound", b"Movie", b"FileAttachment", b"3D", b"RichMedia", b"Screen"],
                Some(_) => &[b"Sound", b"Movie", b"3D", b"RichMedia", b"Screen"],
                None => &[],
            };
            if forbidden_types.contains(&sub) {
                add("annotations", false, format!("page {}: a {} annotation", i + 1, String::from_utf8_lossy(sub)));
                continue;
            }
            if part.is_none() || sub == b"Popup" {
                continue;
            }
            let f = ad.get(b"F").and_then(Obj::as_i64).unwrap_or(0);
            if f & 4 == 0 || f & (1 | 2 | 32 | 256) != 0 {
                add("annotations", true, format!("page {}: an annotation without the Print flag, or hidden", i + 1));
            }
            if part != Some(1) && sub != b"Link" && ad.get(b"AP").and_then(|ap| m.resolve_dict(ap)).is_none_or(|ap| !ap.contains(b"N")) {
                let r: Vec<f64> = match ad.get(b"Rect").and_then(|o| m.resolve(o)) {
                    Some(Obj::Array(r)) => r.iter().filter_map(Obj::as_f64).collect(),
                    _ => Vec::new(),
                };
                let empty = r.len() == 4 && (r[2] - r[0]).abs() < 1e-9 && (r[3] - r[1]).abs() < 1e-9;
                if !empty {
                    add("appearances", false, format!("page {}: a {} annotation without an appearance", i + 1, String::from_utf8_lossy(sub)));
                }
            }
        }
    }
    if let Some(form) = cat.get(b"AcroForm").and_then(|o| m.resolve_dict(o)) {
        if part.is_some() && matches!(form.get(b"NeedAppearances"), Some(Obj::Bool(true))) {
            add("forms", true, "/NeedAppearances is true".into());
        }
        if part.unwrap_or(0) >= 2 && form.contains(b"XFA") {
            add("forms", false, "an XFA form".into());
        }
    }
    // Filters, XObjects, images.
    if part.is_some() {
        for item in m.objects.iter().flatten() {
            if let Item::Stream(s) = item {
                if s.filters().iter().any(|f| f == b"LZWDecode" || f == b"LZW") {
                    add("lzw", true, "LZW-compressed streams".into());
                }
                match (s.dict.name(b"Subtype"), s.dict.name(b"Subtype2")) {
                    (Some(b"PS"), _) | (_, Some(b"PS")) => add("xobjects", false, "PostScript XObjects".into()),
                    (Some(b"Form"), _) if s.dict.contains(b"Ref") => add("xobjects", false, "reference XObjects".into()),
                    (Some(b"Image"), _) if matches!(s.dict.get(b"Interpolate"), Some(Obj::Bool(true))) => {
                        add("interpolate", true, "images with /Interpolate true".into())
                    }
                    (Some(b"Image"), _) if s.dict.contains(b"Alternates") => add("xobjects", false, "alternate images".into()),
                    _ => {}
                }
            }
        }
        if part == Some(1) && cat.contains(b"OCProperties") {
            add("optional-content", false, "optional content (PDF/A-1)".into());
        }
        if part.unwrap_or(0) >= 2 {
            if let Some(oc) = cat.get(b"OCProperties").and_then(|o| m.resolve_dict(o)) {
                let mut configs: Vec<&Obj> = oc.get(b"D").into_iter().collect();
                if let Some(Obj::Array(c)) = oc.get(b"Configs").and_then(|o| m.resolve(o)) {
                    configs.extend(c.iter());
                }
                if configs.iter().any(|c| m.resolve_dict(c).is_some_and(|d| !d.contains(b"Name"))) {
                    add("optional-content", true, "an optional content configuration without a /Name".into());
                }
            }
        }
    }
    // Embedded files.
    let files = embedded_files(m);
    if !files.is_empty() {
        match part {
            Some(1) => add("embedded-files", false, "embedded files (PDF/A-1 has none)".into()),
            Some(2) => add("embedded-files", false, "embedded files (PDF/A-2 allows only PDF/A files, which is not checked here)".into()),
            Some(_) => {
                let associated = associated_files(m);
                for f in &files {
                    let Some(d) = m.dict(*f) else { continue };
                    if !d.contains(b"AFRelationship") {
                        add("embedded-files", true, "an attached file without /AFRelationship".into());
                    }
                    let ef = d.get(b"EF").and_then(|e| m.resolve_dict(e)).and_then(|e| e.get(b"F")).and_then(Obj::as_ref);
                    if ef.and_then(|e| m.stream(e)).is_none_or(|s| s.dict.name(b"Subtype").is_none()) {
                        add("embedded-files", true, "an embedded file without a MIME type".into());
                    }
                    if !associated.contains(f) {
                        add("embedded-files", true, "an attached file not associated through /AF".into());
                    }
                }
            }
            None => {}
        }
    }
    // PDF/X.
    if is_x {
        match info_text(m, b"Trapped").as_deref() {
            Some("True" | "False") => {}
            other => add("trapped", false, format!("/Trapped is {other:?}, not True or False")),
        }
        if std != Standard::PdfX4 && info_text(m, b"GTS_PDFXVersion").is_none() {
            add("identification", false, "no /GTS_PDFXVersion in the information dictionary".into());
        }
        for (i, &p) in pages.iter().enumerate() {
            let Some(d) = m.dict(p) else { continue };
            let rect = |k: &[u8]| -> Option<[f64; 4]> {
                let Obj::Array(a) = m.resolve(d.get(k)?)? else { return None };
                let v: Vec<f64> = a.iter().filter_map(|x| m.resolve(x).and_then(Obj::as_f64)).collect();
                (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
            };
            let (trim, art) = (rect(b"TrimBox"), rect(b"ArtBox"));
            match (trim, art) {
                (None, None) => add("page-boxes", false, format!("page {} has neither TrimBox nor ArtBox", i + 1)),
                (Some(_), Some(_)) => add("page-boxes", false, format!("page {} has both TrimBox and ArtBox", i + 1)),
                _ => {}
            }
            let inside = |a: [f64; 4], b: [f64; 4]| a[0] >= b[0] - 0.01 && a[1] >= b[1] - 0.01 && a[2] <= b[2] + 0.01 && a[3] <= b[3] + 0.01;
            if let Some(media) = rect(b"MediaBox") {
                for (name, b) in [("TrimBox", trim), ("ArtBox", art), ("BleedBox", rect(b"BleedBox"))] {
                    if b.is_some_and(|b| !inside(b, media)) {
                        add("page-boxes", false, format!("page {}: the {name} is not inside the MediaBox", i + 1));
                    }
                }
            }
            if let (Some(t), Some(b)) = (trim, rect(b"BleedBox")) {
                if !inside(t, b) {
                    add("page-boxes", false, format!("page {}: the TrimBox is not inside the BleedBox", i + 1));
                }
            }
        }
    }
    issues
}

/// File specifications in the /EmbeddedFiles name tree and in file
/// attachment annotations.
fn embedded_files(m: &Model) -> Vec<u32> {
    let mut out = Vec::new();
    every_dict(m, |n, d| {
        if d.contains(b"EF") && m.dict(n).is_some_and(|own| std::ptr::eq(own, d)) {
            out.push(n);
        }
    });
    out.sort_unstable();
    out.dedup();
    out
}

fn associated_files(m: &Model) -> FxHashSet<u32> {
    let mut out = FxHashSet::default();
    every_dict(m, |_, d| {
        if let Some(af) = d.get(b"AF").and_then(|a| m.resolve(a)) {
            if let Obj::Array(a) = af {
                out.extend(a.iter().filter_map(Obj::as_ref));
            }
        }
    });
    out
}

// ------------------------------------------------------------ conversion

/// What [`convert_to_pdfa`] needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfaOptions {
    /// [`Standard::PdfA2b`] or [`Standard::PdfA3b`].
    pub standard: Standard,
    /// An ICC profile for the output intent (used when the document has no
    /// PDF/A output intent), e.g. sRGB. `None`: the built-in sRGB profile
    /// ([`builtin_srgb_icc`]).
    pub icc_profile: Option<Vec<u8>>,
    /// Its /OutputConditionIdentifier ("sRGB IEC61966-2.1", ...). Empty:
    /// [`SRGB_CONDITION`] with the built-in profile, else "Custom".
    pub output_condition: String,
}

/// The output condition of the built-in profile.
pub const SRGB_CONDITION: &str = "sRGB IEC61966-2.1";

/// An ICC v2.1 display profile of sRGB (IEC 61966-2-1), built here so that
/// a PDF/A output intent needs no profile file: a matrix/TRC profile with
/// the sRGB primaries adapted to the D50 PCS (Bradford), a D50 media white
/// point and one 1024-entry curve of the exact sRGB transfer function shared
/// by the three channels (`curv`, which every v2 reader understands).
/// About 2.5 KB; the same bytes on every call.
pub fn builtin_srgb_icc() -> Vec<u8> {
    fn s15(v: f64) -> [u8; 4] {
        ((v * 65536.0).round() as i32).to_be_bytes()
    }
    fn xyz(x: f64, y: f64, z: f64) -> Vec<u8> {
        let mut t = b"XYZ \0\0\0\0".to_vec();
        for v in [x, y, z] {
            t.extend_from_slice(&s15(v));
        }
        t
    }
    // textDescriptionType (ICC.1:2001-04 6.5.17): the ASCII part, empty
    // Unicode and ScriptCode parts.
    fn desc(text: &str) -> Vec<u8> {
        let mut t = b"desc\0\0\0\0".to_vec();
        t.extend_from_slice(&(text.len() as u32 + 1).to_be_bytes());
        t.extend_from_slice(text.as_bytes());
        t.push(0);
        t.extend_from_slice(&[0; 4 + 4 + 2 + 1 + 67]);
        t
    }
    fn text(text: &str) -> Vec<u8> {
        let mut t = b"text\0\0\0\0".to_vec();
        t.extend_from_slice(text.as_bytes());
        t.push(0);
        t
    }
    const CURVE: usize = 1024;
    let mut curv = b"curv\0\0\0\0".to_vec();
    curv.extend_from_slice(&(CURVE as u32).to_be_bytes());
    for i in 0..CURVE {
        let c = i as f64 / (CURVE - 1) as f64;
        let l = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        curv.extend_from_slice(&((l * 65535.0).round() as u16).to_be_bytes());
    }
    // Tag signatures and the data each uses (the three curves share one).
    let tags: [(&[u8; 4], usize); 9] =
        [(b"desc", 0), (b"cprt", 1), (b"wtpt", 2), (b"rXYZ", 3), (b"gXYZ", 4), (b"bXYZ", 5), (b"rTRC", 6), (b"gTRC", 6), (b"bTRC", 6)];
    let data: [Vec<u8>; 7] = [
        desc(SRGB_CONDITION),
        text("No copyright, use freely (CC0)"),
        xyz(0.9642, 1.0, 0.8249),
        // The sRGB primaries (D65) adapted to D50 with the Bradford
        // transform, as the ICC's own sRGB profiles give them.
        xyz(0.436_074_7, 0.222_504_5, 0.013_932_2),
        xyz(0.385_064_9, 0.716_878_6, 0.097_104_5),
        xyz(0.143_080_4, 0.060_616_9, 0.714_173_3),
        curv,
    ];
    let mut offsets = Vec::with_capacity(data.len());
    let mut at = 128 + 4 + 12 * tags.len();
    for d in &data {
        offsets.push(at);
        at += d.len().next_multiple_of(4);
    }
    let size = at;
    let mut p = Vec::with_capacity(size);
    p.extend_from_slice(&(size as u32).to_be_bytes());
    p.extend_from_slice(&[0; 4]); // preferred CMM: none
    p.extend_from_slice(&0x0210_0000u32.to_be_bytes());
    p.extend_from_slice(b"mntrRGB XYZ ");
    for v in [2026u16, 1, 1, 0, 0, 0] {
        p.extend_from_slice(&v.to_be_bytes());
    }
    p.extend_from_slice(b"acsp");
    p.extend_from_slice(&[0; 4]); // primary platform: none
    p.extend_from_slice(&[0; 4]); // flags
    p.extend_from_slice(b"IEC sRGB"); // device manufacturer and model
    p.extend_from_slice(&[0; 8]); // device attributes
    p.extend_from_slice(&0u32.to_be_bytes()); // perceptual
    for v in [0.9642, 1.0, 0.8249] {
        p.extend_from_slice(&s15(v));
    }
    p.resize(128, 0); // creator, reserved
    p.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    for (sig, d) in &tags {
        p.extend_from_slice(*sig);
        p.extend_from_slice(&(offsets[*d] as u32).to_be_bytes());
        p.extend_from_slice(&(data[*d].len() as u32).to_be_bytes());
    }
    for d in &data {
        p.extend_from_slice(d);
        p.resize(p.len().next_multiple_of(4), 0);
    }
    debug_assert_eq!(p.len(), size);
    p
}

/// What [`convert_to_pdfa`] did.
#[derive(Debug, Clone)]
pub struct PdfaReport {
    pub outcome: Outcome,
    /// The changes made.
    pub fixes: Vec<String>,
    /// The checks run on the result.
    pub result: Conformance,
    /// Whether the PDF/A identification was written (only when every check
    /// passed).
    pub identified: bool,
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn build_xmp(m: &Model, part: Option<u8>) -> String {
    let info: Vec<(&str, String)> = info_dict_text(m);
    let get = |k: &str| info.iter().find(|(key, _)| *key == k).map(|(_, v)| v.clone());
    let mut props = String::new();
    if let Some(t) = get("Title") {
        props.push_str(&format!("<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:title>", xml(&t)));
    }
    if let Some(a) = get("Author") {
        props.push_str(&format!("<dc:creator><rdf:Seq><rdf:li>{}</rdf:li></rdf:Seq></dc:creator>", xml(&a)));
    }
    if let Some(s) = get("Subject") {
        props.push_str(&format!("<dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:description>", xml(&s)));
    }
    if let Some(k) = get("Keywords") {
        props.push_str(&format!("<pdf:Keywords>{}</pdf:Keywords>", xml(&k)));
    }
    if let Some(p) = get("Producer") {
        props.push_str(&format!("<pdf:Producer>{}</pdf:Producer>", xml(&p)));
    }
    if let Some(t) = get("Trapped") {
        props.push_str(&format!("<pdf:Trapped>{}</pdf:Trapped>", xml(&t)));
    }
    if let Some(c) = get("Creator") {
        props.push_str(&format!("<xmp:CreatorTool>{}</xmp:CreatorTool>", xml(&c)));
    }
    if let Some(d) = get("CreationDate").and_then(|d| iso_of_pdf_date(&d)) {
        props.push_str(&format!("<xmp:CreateDate>{d}</xmp:CreateDate>"));
    }
    if let Some(d) = get("ModDate").and_then(|d| iso_of_pdf_date(&d)) {
        props.push_str(&format!("<xmp:ModifyDate>{d}</xmp:ModifyDate><xmp:MetadataDate>{d}</xmp:MetadataDate>"));
    }
    if let Some(p) = part {
        props.push_str(&format!("<pdfaid:part>{p}</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance>"));
    }
    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">{props}</rdf:Description></rdf:RDF></x:xmpmeta>\n{}<?xpacket end=\"w\"?>",
        " ".repeat(2000)
    )
}

fn set_xmp(m: &mut Model, part: Option<u8>) {
    let x = build_xmp(m, part);
    let mut d = Dict::default();
    d.set(b"Type", Obj::name("Metadata"));
    d.set(b"Subtype", Obj::name("XML"));
    let n = m.add(Item::Stream(Stream { dict: d, data: x.into_bytes() }));
    if let Some(c) = m.catalog_mut() {
        c.set(b"Metadata", Obj::Ref(n));
    }
}

/// Remove forbidden actions, scripts and additional actions; how many.
fn remove_actions(m: &mut Model) -> usize {
    let mut removed = 0;
    let forbidden: FxHashSet<u32> = (0..m.objects.len() as u32).filter(|&n| m.dict(n).is_some_and(is_forbidden_action)).collect();
    fn clean(d: &mut Dict, forbidden: &FxHashSet<u32>, removed: &mut usize, depth: u32) {
        if depth > 64 {
            return;
        }
        if d.remove(b"AA").is_some() {
            *removed += 1;
        }
        for key in [&b"A"[..], b"OpenAction", b"Next"] {
            let bad = match d.get(key) {
                Some(Obj::Ref(r)) => forbidden.contains(r),
                Some(Obj::Dict(a)) => is_forbidden_action(a),
                Some(Obj::Array(a)) => a.iter().any(|x| matches!(x, Obj::Ref(r) if forbidden.contains(r)) || matches!(x, Obj::Dict(ad) if is_forbidden_action(ad))),
                _ => false,
            };
            if bad {
                d.remove(key);
                *removed += 1;
            }
        }
        for (_, v) in d.0.iter_mut() {
            match v {
                Obj::Dict(dd) => clean(dd, forbidden, removed, depth + 1),
                Obj::Array(a) => {
                    for x in a.iter_mut() {
                        if let Obj::Dict(dd) = x {
                            clean(dd, forbidden, removed, depth + 1);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for item in m.objects.iter_mut().flatten() {
        if let Some(d) = item.dict_mut() {
            clean(d, &forbidden, &mut removed, 0);
        }
    }
    let names = m.catalog().and_then(|c| c.get(b"Names")).cloned();
    let js = match names {
        Some(Obj::Ref(n)) => m.dict_mut(n).and_then(|d| d.remove(b"JavaScript")).is_some(),
        Some(Obj::Dict(_)) => match m.catalog_mut().and_then(|c| c.get_mut(b"Names")) {
            Some(Obj::Dict(d)) => d.remove(b"JavaScript").is_some(),
            _ => false,
        },
        _ => false,
    };
    removed + usize::from(js)
}

/// Write `doc` as PDF/A-2b or PDF/A-3b where that can be done safely (see
/// the module documentation). The file is written in every case; it is
/// identified as PDF/A only if every check passes afterwards.
pub fn convert_to_pdfa(doc: Doc, out: &Path, opts: &Options, o: &PdfaOptions, progress: &Progress) -> Result<PdfaReport, ProcessError> {
    let Some(part) = o.standard.pdfa().filter(|&p| p >= 2) else {
        return Err(ProcessError::Edit(EditError::Open { path: out.to_path_buf(), reason: "only PDF/A-2b and PDF/A-3b can be made".into() }));
    };
    if doc.is_encrypted() {
        let a = crate::encrypt::authority(&doc, opts)?;
        if !a.owner && !a.permissions.modify {
            return Err(ProcessError::Encryption(crate::EncryptError::NotOwner));
        }
    }
    // The document as the writer rewrites it, into memory.
    let plan: Vec<crate::OutPage> = (0..doc.page_count()).map(|page| crate::OutPage { doc: 0, page, rotate: None }).collect();
    progress.set_total(plan.len());
    let docs = [&doc];
    let w = crate::writer::Writer::new(Vec::new(), &docs, crate::writer::Layout::default())
        .write(&plan, crate::CatalogFrom::Full(0), |_| progress.step())
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::Interrupted {
                ProcessError::Edit(EditError::Cancelled)
            } else {
                ProcessError::Edit(EditError::Write { path: out.to_path_buf(), error })
            }
        })?;
    let signatures_removed = w.signatures_removed;
    let pdf = Pdf::new(w.out).map_err(|_| ProcessError::Edit(EditError::Unreadable(doc.path().to_path_buf())))?;
    let mut m = model::load(&pdf);
    let mut fixes = Vec::new();

    // Output intent.
    if output_intent(&m, &pdf, b"GTS_PDFA1").is_none_or(|(c, _)| c.is_none()) {
        let builtin = o.icc_profile.is_none();
        let icc = o.icc_profile.clone().unwrap_or_else(builtin_srgb_icc);
        let condition = match o.output_condition.trim() {
            "" if builtin => SRGB_CONDITION,
            "" => "Custom",
            c => c,
        };
        let n = colour_components_of_profile(&icc).unwrap_or(3);
        let mut sd = Dict::default();
        sd.set(b"N", Obj::Int(n as i64));
        sd.set(b"Filter", Obj::name("FlateDecode"));
        let profile = m.add(Item::Stream(Stream { dict: sd, data: model::deflate_level(&icc, 9) }));
        let mut oi = Dict::default();
        oi.set(b"Type", Obj::name("OutputIntent"));
        oi.set(b"S", Obj::name("GTS_PDFA1"));
        oi.set(b"OutputConditionIdentifier", Obj::Str(condition.as_bytes().to_vec()));
        oi.set(b"Info", Obj::Str(condition.as_bytes().to_vec()));
        oi.set(b"DestOutputProfile", Obj::Ref(profile));
        let oin = m.add(Item::Obj(Obj::Dict(oi)));
        if let Some(c) = m.catalog_mut() {
            c.set(b"OutputIntents", Obj::Array(vec![Obj::Ref(oin)]));
        }
        fixes.push(if builtin { format!("added an output intent ({condition}, built-in profile)") } else { format!("added an output intent ({condition})") });
    }
    // Annotation flags.
    let pages = m.pages();
    let mut flagged = 0;
    for p in &pages {
        let annots: Vec<u32> = match m.dict(*p).and_then(|d| d.get(b"Annots")).and_then(|o| m.resolve(o)) {
            Some(Obj::Array(a)) => a.iter().filter_map(Obj::as_ref).collect(),
            _ => Vec::new(),
        };
        for a in annots {
            if let Some(d) = m.dict_mut(a) {
                if d.name(b"Subtype") == Some(b"Popup") {
                    continue;
                }
                let f = d.get(b"F").and_then(Obj::as_i64).unwrap_or(0);
                let nf = (f | 4) & !(1 | 2 | 32 | 256);
                if nf != f {
                    d.set(b"F", Obj::Int(nf));
                    flagged += 1;
                }
            }
        }
    }
    if flagged > 0 {
        fixes.push(format!("set the Print flag of {flagged} annotations"));
    }
    let actions = remove_actions(&mut m);
    if actions > 0 {
        fixes.push(format!("removed {actions} scripts and forbidden actions"));
    }
    // LZW: decoded and compressed with Flate.
    let mut lzw = 0;
    for n in 0..m.objects.len() as u32 {
        let is_lzw = m.stream(n).is_some_and(|s| s.filters().iter().any(|f| f == b"LZWDecode" || f == b"LZW"));
        if !is_lzw {
            continue;
        }
        if let Some(data) = m.decoded(&pdf, n) {
            if let Some(Item::Stream(s)) = m.get_mut(n) {
                s.data = model::deflate_level(&data, 9);
                s.dict.set(b"Filter", Obj::name("FlateDecode"));
                s.dict.remove(b"DecodeParms");
                lzw += 1;
            }
        }
    }
    if lzw > 0 {
        fixes.push(format!("re-encoded {lzw} LZW streams with Flate"));
    }
    let mut interp = 0;
    for item in m.objects.iter_mut().flatten() {
        if let Item::Stream(s) = item {
            if s.dict.name(b"Subtype") == Some(b"Image") && matches!(s.dict.get(b"Interpolate"), Some(Obj::Bool(true))) {
                s.dict.set(b"Interpolate", Obj::Bool(false));
                interp += 1;
            }
        }
    }
    if interp > 0 {
        fixes.push(format!("turned off interpolation of {interp} images"));
    }
    // Optional content configurations get names.
    let oc = m.catalog().and_then(|c| c.get(b"OCProperties")).cloned();
    if let Some(oc) = oc {
        let configs: Vec<Obj> = m
            .resolve_dict(&oc)
            .map(|d| {
                let mut v: Vec<Obj> = d.get(b"D").cloned().into_iter().collect();
                if let Some(Obj::Array(c)) = d.get(b"Configs").and_then(|o| m.resolve(o)) {
                    v.extend(c.iter().cloned());
                }
                v
            })
            .unwrap_or_default();
        for c in configs {
            if let Obj::Ref(r) = c {
                if let Some(d) = m.dict_mut(r) {
                    if !d.contains(b"Name") {
                        d.set(b"Name", Obj::Str(b"Default".to_vec()));
                        fixes.push("named an optional content configuration".into());
                    }
                }
            }
        }
        if let Obj::Ref(r) = oc {
            if let Some(Obj::Dict(d)) = m.dict_mut(r).and_then(|d| d.get_mut(b"D")) {
                if !d.contains(b"Name") {
                    d.set(b"Name", Obj::Str(b"Default".to_vec()));
                    fixes.push("named the default optional content configuration".into());
                }
            }
        }
    }
    // Attached files (PDF/A-3).
    if part == 3 {
        let files = embedded_files(&m);
        let associated = associated_files(&m);
        let mut add_af = Vec::new();
        for f in files {
            if let Some(d) = m.dict_mut(f) {
                if !d.contains(b"AFRelationship") {
                    d.set(b"AFRelationship", Obj::name("Unspecified"));
                    fixes.push("set /AFRelationship of an attached file".into());
                }
            }
            let ef = m.dict(f).and_then(|d| d.get(b"EF")).and_then(|e| m.resolve_dict(e)).and_then(|e| e.get(b"F")).and_then(Obj::as_ref);
            if let Some(Item::Stream(s)) = ef.and_then(|e| m.get_mut(e)) {
                if s.dict.name(b"Subtype").is_none() {
                    s.dict.set(b"Subtype", Obj::Name(b"application/octet-stream".to_vec()));
                    fixes.push("gave an embedded file a MIME type".into());
                }
            }
            if !associated.contains(&f) {
                add_af.push(Obj::Ref(f));
            }
        }
        if !add_af.is_empty() {
            let n = add_af.len();
            if let Some(c) = m.catalog_mut() {
                let mut af = match c.get(b"AF") {
                    Some(Obj::Array(a)) => a.clone(),
                    _ => Vec::new(),
                };
                af.extend(add_af);
                c.set(b"AF", Obj::Array(af));
            }
            fixes.push(format!("associated {n} attached files with the document (/AF)"));
        }
    }
    // Dates now (information dictionary and XMP the same instant).
    let now = crate::now_date();
    let info = match m.info {
        Some(i) => i,
        None => {
            let i = m.add(Item::Obj(Obj::Dict(Dict::default())));
            m.info = Some(i);
            i
        }
    };
    if let Some(d) = m.dict_mut(info) {
        d.set(b"ModDate", Obj::Str(now.clone().into_bytes()));
        if !d.contains(b"CreationDate") {
            d.set(b"CreationDate", Obj::Str(now.into_bytes()));
        }
    }
    if m.version >= 20 {
        // Nothing of 2.0 is used by this crate's writer; the header can
        // only say 2.0 if the input did, and that is not allowed.
        fixes.push("left the PDF 2.0 header (PDF/A-2 and 3 need 1.7 or older)".into());
    }
    fixes.push("rebuilt the XMP metadata from the information dictionary".into());
    set_xmp(&mut m, None);
    let issues = check_model(&m, &pdf, o.standard, false, true, false);
    let identified = issues.is_empty();
    if identified {
        set_xmp(&mut m, Some(part));
    }
    m.collect_garbage();
    // Re-check what is written (the identification included).
    let data = model::write(&m, &model::WriteOptions { object_streams: true, enc: None, order: crate::optimize::page_order(&m), level: 9 });
    let written = Pdf::new(data.clone()).map_err(|_| ProcessError::Edit(EditError::Unreadable(out.to_path_buf())))?;
    let wm = model::load(&written);
    let final_issues = check_model(&wm, &written, o.standard, false, trailer_has_id(&data), identified);
    let passes = final_issues.is_empty();
    if identified && !passes {
        // Never a claim the checks do not support.
        return Err(ProcessError::Edit(EditError::Write {
            path: out.to_path_buf(),
            error: std::io::Error::other(format!("the PDF/A result failed its own checks: {:?}", final_issues)),
        }));
    }
    // Write through a temporary file next to `out`.
    let werr = |error: std::io::Error| ProcessError::Edit(EditError::Write { path: out.to_path_buf(), error });
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(werr)?;
    }
    let in_place = crate::same_file(doc.path(), out);
    let pages_n = plan.len();
    drop(pdf);
    drop(doc);
    let (tmp, mut file) = crate::temp_file(out).map_err(werr)?;
    std::io::Write::write_all(&mut file, &data).map_err(werr)?;
    file.sync_all().map_err(werr)?;
    drop(file);
    crate::commit(&tmp, out, in_place)?;
    let outcome = Outcome { files: vec![out.to_path_buf()], pages: pages_n, bytes: data.len() as u64, decrypted: false, signatures_removed };
    Ok(PdfaReport { outcome, fixes, result: Conformance { standard: o.standard, passes, issues: final_issues }, identified })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xmp_values_and_dates() {
        let x = r#"<rdf:Description pdfaid:part="2" pdfaid:conformance='B'><dc:title><rdf:Alt><rdf:li xml:lang="x-default">A &amp; B</rdf:li></rdf:Alt></dc:title><xmp:CreateDate>2024-02-29T13:05:09+01:00</xmp:CreateDate></rdf:Description>"#;
        assert_eq!(xmp_value(x, "pdfaid:part").as_deref(), Some("2"));
        assert_eq!(xmp_value(x, "pdfaid:conformance").as_deref(), Some("B"));
        assert_eq!(xmp_value(x, "dc:title").as_deref(), Some("A & B"));
        assert_eq!(parse_pdf_date("D:20240229130509+01'00'"), parse_iso_date(&xmp_value(x, "xmp:CreateDate").unwrap()));
        assert_eq!(iso_of_pdf_date("D:20240229130509Z").as_deref(), Some("2024-02-29T13:05:09Z"));
        assert_eq!(text_string(b"\xFE\xFF\x01\x0C\x00a"), "Ča");
        assert_eq!(text_string(b"\x97uma"), "Šuma");
    }

    fn be32(p: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(p[at..at + 4].try_into().unwrap())
    }

    /// The data of tag `sig` of profile `p`.
    fn tag<'a>(p: &'a [u8], sig: &[u8; 4]) -> &'a [u8] {
        let n = be32(p, 128) as usize;
        (0..n)
            .map(|i| 132 + 12 * i)
            .find(|&e| &p[e..e + 4] == sig)
            .map(|e| {
                let (off, len) = (be32(p, e + 4) as usize, be32(p, e + 8) as usize);
                &p[off..off + len]
            })
            .unwrap_or_else(|| panic!("no {:?} tag", String::from_utf8_lossy(sig)))
    }

    fn xyz_of(t: &[u8]) -> [f64; 3] {
        assert_eq!(&t[..4], b"XYZ ");
        [0, 1, 2].map(|i| be32(t, 8 + 4 * i) as i32 as f64 / 65536.0)
    }

    /// The built-in sRGB profile is a well-formed ICC v2.1 RGB display
    /// profile whose matrix and curve give sRGB's colorimetry.
    #[test]
    fn builtin_srgb_profile_is_valid() {
        let p = builtin_srgb_icc();
        assert_eq!(p, builtin_srgb_icc(), "deterministic");
        assert!(p.len() > 2000 && p.len() < 3000, "{}", p.len());
        assert_eq!(be32(&p, 0) as usize, p.len());
        assert_eq!(p.len() % 4, 0);
        assert_eq!(be32(&p, 8), 0x0210_0000);
        assert_eq!(&p[12..24], b"mntrRGB XYZ ");
        assert_eq!(&p[36..40], b"acsp");
        assert_eq!(be32(&p, 64), 0, "perceptual");
        assert_eq!([be32(&p, 68), be32(&p, 72), be32(&p, 76)], [0xF6D6, 0x1_0000, 0xD32D], "D50 PCS illuminant");
        assert!(p[84..128].iter().all(|&b| b == 0), "no profile ID or reserved bytes in v2");
        assert_eq!(colour_components_of_profile(&p), Some(3));
        // Tags: inside the profile, aligned, no overlaps but the shared curve.
        let n = be32(&p, 128) as usize;
        assert_eq!(n, 9);
        let mut spans = Vec::new();
        for i in 0..n {
            let e = 132 + 12 * i;
            let (off, len) = (be32(&p, e + 4) as usize, be32(&p, e + 8) as usize);
            assert_eq!(off % 4, 0);
            assert!(off >= 132 + 12 * n && off + len <= p.len());
            if !spans.contains(&(off, len)) {
                spans.push((off, len));
            }
        }
        spans.sort();
        assert_eq!(spans.len(), 7);
        assert!(spans.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0));
        let desc = tag(&p, b"desc");
        assert_eq!(&desc[..4], b"desc");
        let k = be32(desc, 8) as usize;
        assert_eq!(&desc[12..12 + k], b"sRGB IEC61966-2.1\0");
        assert_eq!(desc.len(), 12 + k + 78, "empty Unicode and ScriptCode parts");
        assert!(tag(&p, b"cprt").starts_with(b"text"));
        // Colorimetry: the white of the matrix is the D50 PCS white point.
        let white = xyz_of(tag(&p, b"wtpt"));
        let (r, g, b) = (xyz_of(tag(&p, b"rXYZ")), xyz_of(tag(&p, b"gXYZ")), xyz_of(tag(&p, b"bXYZ")));
        for c in 0..3 {
            assert!((r[c] + g[c] + b[c] - [0.9642, 1.0, 0.8249][c]).abs() < 1e-3, "{c}");
            assert!((white[c] - [0.9642, 1.0, 0.8249][c]).abs() < 1e-4);
        }
        // Luminances of the primaries (Rec. 709 / sRGB).
        assert!((r[1] - 0.2225).abs() < 1e-3 && (g[1] - 0.7169).abs() < 1e-3 && (b[1] - 0.0606).abs() < 1e-3);
        // One curve for the three channels: the sRGB transfer function.
        let curve = tag(&p, b"rTRC");
        assert_eq!(curve.as_ptr(), tag(&p, b"gTRC").as_ptr());
        assert_eq!(curve.as_ptr(), tag(&p, b"bTRC").as_ptr());
        assert_eq!(&curve[..4], b"curv");
        let count = be32(curve, 8) as usize;
        assert_eq!(count, 1024);
        let v: Vec<f64> = (0..count).map(|i| u16::from_be_bytes([curve[12 + 2 * i], curve[13 + 2 * i]]) as f64 / 65535.0).collect();
        assert_eq!((v[0], v[count - 1]), (0.0, 1.0));
        assert!(v.windows(2).all(|w| w[0] <= w[1]), "monotonic");
        let eval = |x: f64| {
            let f = x * (count - 1) as f64;
            let i = (f.floor() as usize).min(count - 2);
            v[i] + (v[i + 1] - v[i]) * (f - i as f64)
        };
        for (c, linear) in [(0.5, 0.214_041), (0.04045, 0.003_130_8), (0.2, 0.033_105), (0.8, 0.603_827), (1.0, 1.0)] {
            assert!((eval(c) - linear).abs() < 2e-4, "{c}: {} vs {linear}", eval(c));
        }
        // Mid grey goes to the PCS as the grey of the white point.
        let y = eval(0.5);
        for c in 0..3 {
            assert!(((r[c] + g[c] + b[c]) * y - white[c] * 0.214_041).abs() < 1e-3);
        }
    }

    fn one_page_pdf(path: &Path) {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << >> >>".to_string(),
            {
                let c = "1 0 0 rg 10 10 100 100 re f 0 0 1 RG 2 w 20 150 m 180 150 l S";
                format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len())
            },
            "<< /Title (Built-in sRGB) /CreationDate (D:20240101120000Z) >>".to_string(),
        ];
        let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        std::fs::write(path, out).unwrap();
    }

    /// Without a profile of the caller's, PDF/A-2b and 3b conversion embeds
    /// the built-in sRGB profile and the result passes every check.
    #[test]
    fn pdfa_conversion_without_a_profile_uses_builtin_srgb() {
        let dir = std::env::temp_dir().join(format!("pdfrust-edit-standards-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("rgb.pdf");
        one_page_pdf(&input);
        for standard in [Standard::PdfA2b, Standard::PdfA3b] {
            let out = dir.join(format!("rgb-{}.pdf", standard.pdfa().unwrap()));
            let o = PdfaOptions { standard, icc_profile: None, output_condition: String::new() };
            let r = convert_to_pdfa(Doc::open(&input).unwrap(), &out, &Options::default(), &o, &Progress::new()).unwrap();
            assert!(r.identified && r.result.passes, "{:?} {:?}", r.result.issues, r.fixes);
            assert!(r.fixes.iter().any(|f| f.contains("sRGB IEC61966-2.1, built-in profile")), "{:?}", r.fixes);
            let d = Doc::open(&out).unwrap();
            let c = check(&d, standard);
            assert!(c.passes, "{:?}", c.issues);
            assert_eq!(detect(&d).pdfa, Some((u32::from(standard.pdfa().unwrap()), "B".to_owned())));
            // The output intent carries the built-in profile and its condition.
            let pdf = Pdf::new(std::fs::read(&out).unwrap()).unwrap();
            let m = model::load(&pdf);
            let Some(Obj::Array(ois)) = m.catalog().and_then(|c| c.get(b"OutputIntents")).and_then(|o| m.resolve(o)) else { panic!("no output intents") };
            let oi = m.resolve_dict(&ois[0]).unwrap();
            assert_eq!(oi.get(b"OutputConditionIdentifier"), Some(&Obj::Str(SRGB_CONDITION.as_bytes().to_vec())));
            let profile = oi.get(b"DestOutputProfile").and_then(Obj::as_ref).unwrap();
            assert_eq!(m.decoded(&pdf, profile).unwrap(), builtin_srgb_icc());
            assert_eq!(m.stream(profile).unwrap().dict.get(b"N").and_then(Obj::as_i64), Some(3));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
