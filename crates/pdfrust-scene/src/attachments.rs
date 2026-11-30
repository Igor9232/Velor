//! Embedded files: the `/EmbeddedFiles` name tree, associated files (`/AF`
//! of the catalog, the pages and the annotations, with their
//! `/AFRelationship`: PDF/A-3 e-invoices such as ZUGFeRD, Factur-X,
//! XRechnung or the Croatian e-Račun carry their XML this way) and file
//! attachment annotations.
//!
//! Listing reads objects only and is bounded; reading a file's bytes
//! decodes its stream (with a size cap and explicit errors).

use std::collections::HashMap;
use std::fmt;

use hayro_interpret::hayro_syntax::object::String as PdfString;
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier, Stream};
use hayro_interpret::hayro_syntax::object::stream::DecodeFailure;
use hayro_interpret::hayro_syntax::Pdf;

use crate::metadata::PdfDate;
use crate::nav::{text_string, tree_entries, TreeKey, TreeKind};
use crate::xml;

/// Attachments listed at most.
const MAX_ATTACHMENTS: usize = 10_000;
/// Annotations looked at per page at most.
const MAX_PAGE_ANNOTS: usize = 5_000;
/// Objects looked at in all while listing (pages, annotations, file specs).
const MAX_VISITS: usize = 500_000;
/// Bytes of an XML attachment read to tell what it is.
const SNIFF_BYTES: usize = 256 * 1024;
/// Largest attachment read to tell whether it is an e-invoice.
const MAX_INVOICE_BYTES: usize = 64 << 20;
/// XML attachments read at most to find an e-invoice.
const MAX_INVOICE_CANDIDATES: usize = 16;

/// Handle of an embedded file (its stream object), for
/// [`crate::Document::attachment_bytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AttachmentId {
    obj: u32,
    generation: i32,
}

impl AttachmentId {
    pub(crate) fn from_id(id: ObjectIdentifier) -> Self {
        Self { obj: id.obj_number, generation: id.gen_number }
    }

    fn id(self) -> ObjectIdentifier {
        ObjectIdentifier::new(self.obj, self.generation)
    }

    /// The stream's object number (for display and debugging).
    pub fn object_number(self) -> u32 {
        self.obj
    }
}

/// A file specification (`/F` of an action, `/FS` of an annotation, ...).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FileSpec {
    /// The file name as written (`/UF`, else `/F`, `/Unix`, `/DOS`,
    /// `/Mac`). Never resolved or sanitized: see [`sanitize_file_name`].
    pub name: String,
    /// `/FS /URL`: `name` is an address.
    pub is_url: bool,
    pub description: Option<String>,
    /// The embedded file, if the specification carries one (`/EF`).
    pub embedded: Option<AttachmentId>,
}

/// `/AFRelationship` of an associated file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AfRelationship {
    Source,
    /// What e-invoices use for their XML (machine-readable data of the
    /// document).
    Data,
    Alternative,
    Supplement,
    EncryptedPayload,
    FormData,
    Schema,
    Unspecified,
    Other(String),
}

impl AfRelationship {
    fn from_name(n: &str) -> Self {
        match n {
            "Source" => Self::Source,
            "Data" => Self::Data,
            "Alternative" => Self::Alternative,
            "Supplement" => Self::Supplement,
            "EncryptedPayload" => Self::EncryptedPayload,
            "FormData" => Self::FormData,
            "Schema" => Self::Schema,
            "Unspecified" => Self::Unspecified,
            other => Self::Other(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Source => "Source",
            Self::Data => "Data",
            Self::Alternative => "Alternative",
            Self::Supplement => "Supplement",
            Self::EncryptedPayload => "EncryptedPayload",
            Self::FormData => "FormData",
            Self::Schema => "Schema",
            Self::Unspecified => "Unspecified",
            Self::Other(s) => s,
        }
    }
}

/// Where a document refers to an attachment.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum AttachmentSource {
    /// The `/EmbeddedFiles` name tree (the document's attachment list).
    EmbeddedFiles,
    /// `/AF` of the catalog (associated with the whole document).
    DocumentAf,
    /// `/AF` of a page.
    PageAf { page: usize },
    /// A file attachment annotation; `rect` in page space (as links).
    Annotation { page: usize, rect: Option<[f32; 4]> },
    /// `/AF` of an annotation of a page.
    AnnotationAf { page: usize },
}

/// One attachment.
#[derive(Debug, Clone, PartialEq)]
pub struct Attachment {
    /// `None`: the specification names a file but does not embed it.
    pub id: Option<AttachmentId>,
    /// The key in `/EmbeddedFiles`, else the file name.
    pub name: String,
    /// `/UF`, else `/F`, else the key; as written (sanitize before saving).
    pub file_name: String,
    /// `/Desc` (else the annotation's `/Contents`).
    pub description: Option<String>,
    /// `/Subtype` of the embedded stream (`text/xml`, `application/pdf`).
    pub mime: Option<String>,
    /// The size of the file (`/Params /Size`, else `/DL`).
    pub size: Option<u64>,
    /// Bytes stored in the PDF (possibly compressed).
    pub stored_size: Option<u64>,
    pub created: Option<PdfDate>,
    pub modified: Option<PdfDate>,
    /// `/Params /CheckSum`: the MD5 of the file, in hexadecimal.
    pub checksum: Option<String>,
    pub relationship: Option<AfRelationship>,
    /// Every place that refers to it, in reading order.
    pub sources: Vec<AttachmentSource>,
}

impl Attachment {
    /// Whether the catalog or a page associates it (`/AF`).
    pub fn is_associated(&self) -> bool {
        self.sources.iter().any(|s| matches!(s, AttachmentSource::DocumentAf | AttachmentSource::PageAf { .. } | AttachmentSource::AnnotationAf { .. }))
    }
}

/// Why an attachment's bytes cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentError {
    /// No embedded file with that id.
    NotFound,
    /// Larger than the limit asked for (`size` is the size stated or found).
    TooLarge { size: u64, limit: usize },
    /// The stream cannot be decrypted.
    Decryption,
    /// The stream's filters fail on its data.
    Decoding,
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "the attachment does not exist"),
            Self::TooLarge { size, limit } => write!(f, "the attachment is {size} bytes, more than the limit of {limit}"),
            Self::Decryption => write!(f, "the attachment cannot be decrypted"),
            Self::Decoding => write!(f, "the attachment's data is damaged"),
        }
    }
}

impl std::error::Error for AttachmentError {}

// ------------------------------------------------------------ file specs

fn spec_name(d: &Dict<'_>) -> String {
    for k in [&b"UF"[..], b"F", b"Unix", b"DOS", b"Mac"] {
        if let Some(s) = d.get::<PdfString<'_>>(k) {
            let t = text_string(&s);
            if !t.trim().is_empty() {
                return t.trim().to_owned();
            }
        }
    }
    String::new()
}

/// The embedded file stream of a file specification (`/EF /UF`, else `/F`).
pub(crate) fn embedded_id(spec: &Object<'_>) -> Option<AttachmentId> {
    let Object::Dict(d) = spec else { return None };
    let ef = d.get::<Dict<'_>>(b"EF")?;
    let r = ef.get_ref(b"UF").or_else(|| ef.get_ref(b"F"))?;
    Some(AttachmentId::from_id(r.into()))
}

/// A file specification: a string, or a dictionary.
pub(crate) fn read_file_spec(o: &Object<'_>) -> Option<FileSpec> {
    match o {
        Object::String(s) => Some(FileSpec { name: text_string(s), ..Default::default() }),
        Object::Dict(d) => Some(FileSpec {
            name: spec_name(d),
            is_url: d.get::<Name<'_>>(b"FS").is_some_and(|n| n.as_ref() == b"URL"),
            description: d.get::<PdfString<'_>>(b"Desc").map(|s| text_string(&s)).filter(|s| !s.trim().is_empty()),
            embedded: embedded_id(o),
        }),
        _ => None,
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An attachment from its file specification.
fn from_spec(spec: &Dict<'_>, key: Option<String>, source: AttachmentSource) -> Attachment {
    let ef = spec.get::<Dict<'_>>(b"EF");
    let stream = ef.as_ref().and_then(|ef| ef.get::<Stream<'_>>(b"UF").or_else(|| ef.get::<Stream<'_>>(b"F")));
    let id = embedded_id(&Object::Dict(spec.clone()));
    let sd = stream.as_ref().map(|s| s.dict().clone());
    let params = sd.as_ref().and_then(|d| d.get::<Dict<'_>>(b"Params"));
    let pdate = |k: &[u8]| params.as_ref().and_then(|p| p.get::<PdfString<'_>>(k)).and_then(|s| PdfDate::parse(&text_string(&s)));
    let file_name = {
        let n = spec_name(spec);
        if n.is_empty() { key.clone().unwrap_or_default() } else { n }
    };
    Attachment {
        id,
        name: key.filter(|k| !k.is_empty()).unwrap_or_else(|| file_name.clone()),
        file_name,
        description: spec.get::<PdfString<'_>>(b"Desc").map(|s| text_string(&s).trim().to_owned()).filter(|s| !s.is_empty()),
        mime: sd.as_ref().and_then(|d| d.get::<Name<'_>>(b"Subtype")).map(|n| n.as_str().to_owned()),
        size: params
            .as_ref()
            .and_then(|p| p.get::<i64>(b"Size"))
            .or_else(|| sd.as_ref().and_then(|d| d.get::<i64>(b"DL")))
            .filter(|s| *s >= 0)
            .map(|s| s as u64),
        stored_size: stream.as_ref().map(|s| s.raw_data().len() as u64),
        created: pdate(b"CreationDate"),
        modified: pdate(b"ModDate"),
        checksum: params.as_ref().and_then(|p| p.get::<PdfString<'_>>(b"CheckSum")).map(|s| hex(&s)).filter(|s| !s.is_empty()),
        relationship: spec.get::<Name<'_>>(b"AFRelationship").map(|n| AfRelationship::from_name(n.as_str())),
        sources: vec![source],
    }
}

// --------------------------------------------------------------- listing

#[derive(Hash, PartialEq, Eq)]
enum Key {
    Stream(AttachmentId),
    Name(String),
}

struct Collector {
    list: Vec<Attachment>,
    index: HashMap<Key, usize>,
    visits: usize,
}

impl Collector {
    fn add(&mut self, spec: &Dict<'_>, key: Option<String>, source: AttachmentSource, description: Option<String>) {
        if self.visits >= MAX_VISITS {
            return;
        }
        self.visits += 1;
        let a = from_spec(spec, key, source.clone());
        // A file once, by its stream; a specification without one by its
        // name (a direct specification reports the id of its holder).
        let k = match a.id {
            Some(id) => Key::Stream(id),
            None => Key::Name(a.file_name.clone()),
        };
        if let Some(&i) = self.index.get(&k) {
            let e = &mut self.list[i];
            if !e.sources.contains(&source) {
                e.sources.push(source);
            }
            // The first one that says so.
            if e.relationship.is_none() {
                e.relationship = a.relationship;
            }
            if e.description.is_none() {
                e.description = a.description.or(description);
            }
            return;
        }
        if self.list.len() >= MAX_ATTACHMENTS {
            return;
        }
        let mut a = a;
        if a.description.is_none() {
            a.description = description;
        }
        self.index.insert(k, self.list.len());
        self.list.push(a);
    }

    fn af(&mut self, owner: &Dict<'_>, source: AttachmentSource) {
        let Some(af) = owner.get::<Array<'_>>(b"AF") else { return };
        for spec in af.iter::<Dict<'_>>().take(MAX_ATTACHMENTS) {
            self.add(&spec, None, source.clone(), None);
        }
    }
}

pub(crate) fn list(pdf: &Pdf, nav: &crate::nav::Nav<'_>) -> Vec<Attachment> {
    let mut c = Collector { list: Vec::new(), index: HashMap::new(), visits: 0 };
    let xref = pdf.xref();
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else { return Vec::new() };
    if let Some(tree) = catalog.get::<Dict<'_>>(b"Names").and_then(|n| n.get::<Dict<'_>>(b"EmbeddedFiles")) {
        for (k, v) in tree_entries(xref, &tree, TreeKind::Names, MAX_ATTACHMENTS) {
            let (TreeKey::Str(k), Object::Dict(spec)) = (k, v) else { continue };
            c.add(&spec, Some(text_string(&k)), AttachmentSource::EmbeddedFiles, None);
        }
    }
    c.af(&catalog, AttachmentSource::DocumentAf);
    for (i, page) in pdf.pages().iter().enumerate() {
        if c.visits >= MAX_VISITS {
            break;
        }
        c.visits += 1;
        c.af(page.raw(), AttachmentSource::PageAf { page: i });
        let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") else { continue };
        for a in annots.iter::<Dict<'_>>().take(MAX_PAGE_ANNOTS) {
            if c.visits >= MAX_VISITS {
                break;
            }
            c.visits += 1;
            if a.get::<Name<'_>>(b"Subtype").is_some_and(|s| s.as_ref() == b"FileAttachment") {
                if let Some(spec) = a.get::<Dict<'_>>(b"FS") {
                    let rect = a.get::<hayro_interpret::hayro_syntax::object::Rect>(b"Rect").and_then(|r| nav.page_rect_of(i, r));
                    let contents = a.get::<PdfString<'_>>(b"Contents").map(|s| text_string(&s).trim().to_owned()).filter(|s| !s.is_empty());
                    c.add(&spec, None, AttachmentSource::Annotation { page: i, rect }, contents);
                }
            }
            c.af(&a, AttachmentSource::AnnotationAf { page: i });
        }
    }
    c.list
}

/// The decoded bytes of embedded file `id`, at most `max` of them.
/// Only embedded file streams are read (not any stream of the file): a
/// stream typed otherwise is refused, an untyped one only if `listed` says
/// an attachment refers to it.
pub(crate) fn bytes(pdf: &Pdf, id: AttachmentId, max: usize, listed: &dyn Fn() -> bool) -> Result<Vec<u8>, AttachmentError> {
    let s = pdf.xref().get::<Stream<'_>>(id.id()).ok_or(AttachmentError::NotFound)?;
    let d = s.dict();
    match d.get::<Name<'_>>(b"Type") {
        Some(t) if t.as_ref() == b"EmbeddedFile" => {}
        None if listed() => {}
        _ => return Err(AttachmentError::NotFound),
    }
    let stated = d.get::<Dict<'_>>(b"Params").and_then(|p| p.get::<i64>(b"Size")).or_else(|| d.get::<i64>(b"DL"));
    if let Some(size) = stated.filter(|&s| s > 0 && s as u64 > max as u64) {
        return Err(AttachmentError::TooLarge { size: size as u64, limit: max });
    }
    s.try_raw_data().map_err(|_| AttachmentError::Decryption)?;
    let data = s.decoded_data().map_err(|e| match e {
        DecodeFailure::Decryption => AttachmentError::Decryption,
        _ => AttachmentError::Decoding,
    })?;
    if data.len() > max {
        return Err(AttachmentError::TooLarge { size: data.len() as u64, limit: max });
    }
    Ok(data.into_owned())
}

// -------------------------------------------------------------- e-invoices

/// The syntax of an e-invoice XML.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvoiceSyntax {
    /// UN/CEFACT Cross Industry Invoice (ZUGFeRD, Factur-X, XRechnung CII).
    Cii,
    /// OASIS UBL 2 `Invoice` or `CreditNote` (XRechnung UBL, Peppol, HR e-Račun).
    Ubl,
    /// A known e-invoice file name whose root element is something else.
    Unknown,
}

/// What an XML says about itself.
#[derive(Debug, Clone, PartialEq)]
pub struct InvoiceXml {
    pub syntax: InvoiceSyntax,
    /// The root element's local name (`CrossIndustryInvoice`, `Invoice`,
    /// `CreditNote`).
    pub root: String,
    /// CII `GuidelineSpecifiedDocumentContextParameter/ID` or UBL
    /// `CustomizationID`: the specification (and profile) it follows.
    pub guideline: Option<String>,
    /// UBL `ProfileID` (business process).
    pub profile_id: Option<String>,
}

/// An e-invoice carried by a PDF.
#[derive(Debug, Clone, PartialEq)]
pub struct EInvoice {
    pub attachment: AttachmentId,
    pub file_name: String,
    pub syntax: InvoiceSyntax,
    /// "Factur-X", "ZUGFeRD", "XRechnung", "Order-X", "HR e-Račun", "Peppol
    /// BIS", "EN 16931", "UBL", "CII": the best name found.
    pub standard: Option<String>,
    /// The profile: the XMP's `ConformanceLevel`, else the end of a
    /// Factur-X / ZUGFeRD guideline (`EN16931`, `EXTENDED`, ...).
    pub profile: Option<String>,
    pub guideline: Option<String>,
    pub profile_id: Option<String>,
    /// The XMP extension schema's `Version` and `DocumentType`.
    pub version: Option<String>,
    pub document_type: Option<String>,
    pub relationship: Option<AfRelationship>,
    /// The XMP extension schema names this file.
    pub declared_in_xmp: bool,
}

/// What an XML document is, if it is an e-invoice (CII or UBL root).
pub fn detect_invoice_xml(bytes: &[u8]) -> Option<InvoiceXml> {
    let cut = &bytes[..bytes.len().min(SNIFF_BYTES)];
    let text = crate::metadata::decode_xml_bytes(cut);
    let doc = xml::parse(&text, 20_000)?;
    let r = &doc.root;
    let ns = r.ns.to_ascii_lowercase();
    let syntax = match r.local.as_str() {
        "CrossIndustryInvoice" | "CrossIndustryDocument" if ns.contains("crossindustry") => InvoiceSyntax::Cii,
        "Invoice" | "CreditNote" if ns.contains("ubl:schema:xsd") => InvoiceSyntax::Ubl,
        _ => return None,
    };
    let (guideline, profile_id) = match syntax {
        InvoiceSyntax::Cii => {
            let mut g = None;
            r.walk(&mut |e| {
                if g.is_none() && e.local == "GuidelineSpecifiedDocumentContextParameter" {
                    g = e.child_local("ID").map(|i| i.text()).filter(|t| !t.is_empty());
                }
            });
            (g, None)
        }
        _ => {
            let t = |l: &str| r.child_local(l).map(|e| e.text()).filter(|t| !t.is_empty());
            (t("CustomizationID"), t("ProfileID"))
        }
    };
    Some(InvoiceXml { syntax, root: r.local.clone(), guideline, profile_id })
}

/// The standard a known e-invoice file name implies.
fn standard_of_name(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "factur-x.xml" => Some("Factur-X"),
        "zugferd-invoice.xml" | "zugferd_invoice.xml" | "zugferd-invoice.xml.xml" => Some("ZUGFeRD"),
        "xrechnung.xml" => Some("XRechnung"),
        "order-x.xml" => Some("Order-X"),
        _ => None,
    }
}

fn standard_of_guideline(g: &str) -> Option<&'static str> {
    let g = g.to_ascii_lowercase();
    if g.contains("xrechnung") {
        Some("XRechnung")
    } else if g.contains("mfin.gov.hr") {
        Some("HR e-Ra\u{10d}un")
    } else if g.contains("factur-x") {
        Some("Factur-X")
    } else if g.contains("zugferd") || g.contains("urn:ferd") {
        Some("ZUGFeRD")
    } else if g.contains("peppol") {
        Some("Peppol BIS")
    } else if g.contains("en16931") {
        Some("EN 16931")
    } else {
        None
    }
}

/// The profile at the end of a Factur-X / ZUGFeRD guideline URN
/// (`urn:factur-x.eu:1p0:extended`, `urn:cen.eu:en16931:2017`, ...).
fn profile_of_guideline(g: &str) -> Option<String> {
    let l = g.to_ascii_lowercase();
    if l.contains("factur-x.eu") || l.contains("zugferd") || l.contains("urn:ferd") {
        let tail = l.rsplit([':', '#']).next()?;
        let p = match tail {
            "minimum" => "MINIMUM",
            "basicwl" => "BASIC WL",
            "basic" => "BASIC",
            "extended" => "EXTENDED",
            "comfort" => "COMFORT",
            "xrechnung" => "XRECHNUNG",
            _ => return None,
        };
        return Some(p.to_owned());
    }
    if l == "urn:cen.eu:en16931:2017" {
        return Some("EN 16931".to_owned());
    }
    None
}

pub(crate) fn e_invoice(pdf: &Pdf, list: &[Attachment]) -> Option<EInvoice> {
    let xmp = crate::metadata::xmp_bytes(pdf).and_then(|b| crate::metadata::parse_xmp(&b)).and_then(|x| x.invoice);
    let declared = xmp.as_ref().and_then(|x| x.document_file_name.clone());
    // Known names (and the one the XMP declares) first, then other XML.
    let rank = |a: &Attachment| -> u8 {
        let n = a.file_name.to_ascii_lowercase();
        if declared.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(&a.file_name)) {
            0
        } else if standard_of_name(&n).is_some() {
            1
        } else if a.relationship == Some(AfRelationship::Data) && n.ends_with(".xml") {
            2
        } else if n.ends_with(".xml") || a.mime.as_deref().is_some_and(|m| m.ends_with("/xml") || m.ends_with("+xml")) {
            3
        } else {
            u8::MAX
        }
    };
    let mut candidates: Vec<(u8, &Attachment)> = list.iter().filter(|a| a.id.is_some()).map(|a| (rank(a), a)).filter(|(r, _)| *r != u8::MAX).collect();
    candidates.sort_by_key(|(r, _)| *r);
    for (r, a) in candidates.into_iter().take(MAX_INVOICE_CANDIDATES) {
        let id = a.id?;
        let found = bytes(pdf, id, MAX_INVOICE_BYTES, &|| true).ok().and_then(|b| detect_invoice_xml(&b));
        let named = r <= 1;
        let Some(x) = found.or_else(|| {
            named.then(|| InvoiceXml { syntax: InvoiceSyntax::Unknown, root: String::new(), guideline: None, profile_id: None })
        }) else {
            continue;
        };
        let declared_in_xmp = r == 0;
        let inv = if declared_in_xmp || named { xmp.as_ref() } else { None };
        let standard = standard_of_name(&a.file_name)
            .or_else(|| x.guideline.as_deref().and_then(standard_of_guideline))
            .map(str::to_owned)
            .or_else(|| match x.syntax {
                InvoiceSyntax::Ubl => Some("UBL".to_owned()),
                InvoiceSyntax::Cii => Some("CII".to_owned()),
                InvoiceSyntax::Unknown => None,
            });
        let profile = inv
            .and_then(|i| i.conformance_level.clone())
            .or_else(|| x.guideline.as_deref().and_then(profile_of_guideline));
        return Some(EInvoice {
            attachment: id,
            file_name: a.file_name.clone(),
            syntax: x.syntax,
            standard,
            profile,
            guideline: x.guideline,
            profile_id: x.profile_id,
            version: inv.and_then(|i| i.version.clone()),
            document_type: inv.and_then(|i| i.document_type.clone()),
            relationship: a.relationship.clone(),
            declared_in_xmp,
        });
    }
    None
}

// ---------------------------------------------------------------- saving

/// A file name safe to save an attachment under on any common system: the
/// last path component only (no `..`, no directories, no drive), without
/// control and reserved characters (`<>:"/\|?*`), without trailing dots
/// and spaces, not a reserved Windows device name (`CON`, `NUL`, `COM1`,
/// ... with any extension), at most 200 characters (the extension kept).
/// Never empty: "attachment" if nothing is left.
pub fn sanitize_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = last
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) || c == '\u{202E}' || c == '\u{202D}' { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches(['.', ' ']).trim_start_matches(' ').to_owned();
    if s.chars().all(|c| c == '.' || c == '_') {
        s.clear();
    }
    if s.is_empty() {
        return "attachment".to_owned();
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || {
        // COM0..COM9, LPT0..LPT9, and with a superscript digit.
        let chars: Vec<char> = stem.chars().collect();
        let head: String = chars.iter().take(3).collect();
        (head == "COM" || head == "LPT") && chars.len() == 4 && (chars[3].is_ascii_digit() || "\u{b9}\u{b2}\u{b3}".contains(chars[3]))
    };
    if reserved {
        s.insert(0, '_');
    }
    const MAX: usize = 200;
    if s.chars().count() > MAX {
        let ext: String = match s.rfind('.') {
            Some(i) if s.len() - i <= 16 && i > 0 => s[i..].to_owned(),
            _ => String::new(),
        };
        let keep = MAX - ext.chars().count();
        s = s.chars().take(keep).collect::<String>() + &ext;
    }
    s
}

impl crate::Document {
    /// Every attachment: the `/EmbeddedFiles` name tree, associated files
    /// of the catalog, pages and annotations, and file attachment
    /// annotations; each file once, with every place that refers to it.
    /// Objects only, bounded; for a background thread.
    pub fn attachments(&self) -> Vec<Attachment> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| list(&self.pdf, &crate::nav::Nav::new(&self.pdf, &self.nav)))).unwrap_or_default()
    }

    /// The decoded content of embedded file `id`, if it is at most `max`
    /// bytes.
    pub fn attachment_bytes(&self, id: AttachmentId, max: usize) -> Result<Vec<u8>, AttachmentError> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            bytes(&self.pdf, id, max, &|| self.attachments().iter().any(|a| a.id == Some(id)))
        }))
        .unwrap_or(Err(AttachmentError::Decoding))
    }

    /// The e-invoice the document carries (ZUGFeRD / Factur-X / XRechnung
    /// / UBL / CII XML attachment), with its profile. Reads the candidate
    /// attachments (at most a few, each up to 64 MB).
    pub fn e_invoice(&self) -> Option<EInvoice> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e_invoice(&self.pdf, &self.attachments()))).ok().flatten()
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

    const CII: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rsm:CrossIndustryInvoice xmlns:rsm="urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100" xmlns:ram="urn:un:unece:uncefact:data:standard:ReusableAggregateBusinessInformationEntity:100">
  <rsm:ExchangedDocumentContext>
    <ram:GuidelineSpecifiedDocumentContextParameter><ram:ID>urn:cen.eu:en16931:2017#conformant#urn:factur-x.eu:1p0:extended</ram:ID></ram:GuidelineSpecifiedDocumentContextParameter>
  </rsm:ExchangedDocumentContext>
</rsm:CrossIndustryInvoice>"#;

    const UBL_HR: &str = r#"<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cbc:CustomizationID>urn:cen.eu:en16931:2017#compliant#urn:mfin.gov.hr:cius-2025:1.0#conformant#urn:mfin.gov.hr:ext-2025:1.0</cbc:CustomizationID>
  <cbc:ProfileID>P1</cbc:ProfileID>
</Invoice>"#;

    /// A document with: "factur-x.xml" in /EmbeddedFiles and the catalog's
    /// /AF (Data); "notes.txt" (ASCIIHex encoded) in the tree only; a file
    /// attachment annotation on page 2 holding "hr.xml" (UBL); a page /AF
    /// with a file specification that embeds nothing.
    fn attachment_doc() -> Vec<u8> {
        let mut b = simple(
            2,
            &[("Names", V::dict(&[("EmbeddedFiles", V::Ref(300))])), ("AF", V::Arr(vec![V::Ref(310)]))],
            |i| match i {
                0 => vec![("AF".into(), V::Arr(vec![V::dict(&[("Type", V::name("Filespec")), ("F", V::str("../../etc/passwd"))])]))],
                _ => vec![(
                    "Annots".into(),
                    V::Arr(vec![V::dict(&[
                        ("Type", V::name("Annot")),
                        ("Subtype", V::name("FileAttachment")),
                        ("Rect", V::rect([10.0, 560.0, 30.0, 590.0])),
                        ("Contents", V::str("Croatian invoice")),
                        ("FS", V::Ref(330)),
                    ])]),
                )],
            },
        );
        b.add(300, V::dict(&[("Names", V::Arr(vec![V::str("factur-x.xml"), V::Ref(310), V::str("notes"), V::Ref(320)]))]));
        b.add(
            310,
            V::dict(&[
                ("Type", V::name("Filespec")),
                ("F", V::str("factur-x.xml")),
                ("UF", V::text("factur-x.xml")),
                ("Desc", V::str("Factur-X Invoice")),
                ("AFRelationship", V::name("Data")),
                ("EF", V::dict(&[("F", V::Ref(311)), ("UF", V::Ref(311))])),
            ]),
        );
        b.stream(
            311,
            &[
                ("Type", V::name("EmbeddedFile")),
                ("Subtype", V::name("text/xml")),
                (
                    "Params",
                    V::dict(&[
                        ("Size", V::Int(CII.len() as i64)),
                        ("ModDate", V::str("D:20240301120000+01'00'")),
                        ("CheckSum", V::Str(vec![0xAB, 0xCD])),
                    ]),
                ),
            ],
            CII.as_bytes(),
        );
        b.add(320, V::dict(&[("Type", V::name("Filespec")), ("F", V::str("notes.txt")), ("EF", V::dict(&[("F", V::Ref(321))]))]));
        b.stream(321, &[("Type", V::name("EmbeddedFile")), ("Filter", V::name("ASCIIHexDecode"))], b"48656C6C6F>");
        b.add(330, V::dict(&[("Type", V::name("Filespec")), ("UF", V::str("hr.xml")), ("EF", V::dict(&[("F", V::Ref(331))]))]));
        b.stream(331, &[("Type", V::name("EmbeddedFile"))], UBL_HR.as_bytes());
        b.finish(1)
    }

    #[test]
    fn lists_attachments_from_every_source() {
        let doc = open(attachment_doc());
        let list = doc.attachments();
        assert_eq!(list.len(), 4, "{list:#?}");
        let fx = &list[0];
        assert_eq!((fx.name.as_str(), fx.file_name.as_str()), ("factur-x.xml", "factur-x.xml"));
        assert_eq!(fx.sources, [AttachmentSource::EmbeddedFiles, AttachmentSource::DocumentAf]);
        assert!(fx.is_associated());
        assert_eq!(fx.relationship, Some(AfRelationship::Data));
        assert_eq!(fx.mime.as_deref(), Some("text/xml"));
        assert_eq!(fx.size, Some(CII.len() as u64));
        assert_eq!(fx.modified.unwrap().to_string(), "2024-03-01T12:00:00+01:00");
        assert_eq!(fx.checksum.as_deref(), Some("abcd"));
        assert_eq!(fx.description.as_deref(), Some("Factur-X Invoice"));
        let notes = &list[1];
        assert_eq!((notes.name.as_str(), notes.file_name.as_str()), ("notes", "notes.txt"));
        assert_eq!(doc.attachment_bytes(notes.id.unwrap(), 100).unwrap(), b"Hello");
        assert_eq!(doc.attachment_bytes(notes.id.unwrap(), 3), Err(AttachmentError::TooLarge { size: 5, limit: 3 }));
        // Stated sizes are checked before decoding.
        assert!(matches!(doc.attachment_bytes(fx.id.unwrap(), 10), Err(AttachmentError::TooLarge { limit: 10, .. })));
        let page_af = &list[2];
        assert_eq!(page_af.id, None);
        assert_eq!(page_af.file_name, "../../etc/passwd");
        assert_eq!(page_af.sources, [AttachmentSource::PageAf { page: 0 }]);
        assert_eq!(sanitize_file_name(&page_af.file_name), "passwd");
        let hr = &list[3];
        assert_eq!(hr.file_name, "hr.xml");
        assert_eq!(hr.description.as_deref(), Some("Croatian invoice"));
        // 10..30 x 560..590 in user space: 10..40 from the top of a 600 pt page.
        assert_eq!(hr.sources, [AttachmentSource::Annotation { page: 1, rect: Some([10.0, 10.0, 30.0, 40.0]) }]);
        // Not an embedded file stream: refused.
        assert_eq!(doc.attachment_bytes(AttachmentId::from_id(ObjectIdentifier::new(11, 0)), 1000), Err(AttachmentError::NotFound));
        assert_eq!(doc.attachment_bytes(AttachmentId::from_id(ObjectIdentifier::new(999, 0)), 1000), Err(AttachmentError::NotFound));
    }

    #[test]
    fn finds_the_e_invoice() {
        let doc = open(attachment_doc());
        let inv = doc.e_invoice().expect("an e-invoice");
        assert_eq!(inv.file_name, "factur-x.xml");
        assert_eq!(inv.syntax, InvoiceSyntax::Cii);
        assert_eq!(inv.standard.as_deref(), Some("Factur-X"));
        assert_eq!(inv.profile.as_deref(), Some("EXTENDED"));
        assert_eq!(inv.relationship, Some(AfRelationship::Data));
        let ubl = detect_invoice_xml(UBL_HR.as_bytes()).unwrap();
        assert_eq!(ubl.syntax, InvoiceSyntax::Ubl);
        assert_eq!(standard_of_guideline(ubl.guideline.as_deref().unwrap()), Some("HR e-Ra\u{10d}un"));
        assert_eq!(ubl.profile_id.as_deref(), Some("P1"));
        assert!(detect_invoice_xml(b"<html/>").is_none());
        assert!(detect_invoice_xml(b"\x00\xFF garbage").is_none());

        // Only the UBL attachment: found by its root element.
        let mut b = simple(1, &[("Names", V::dict(&[("EmbeddedFiles", V::dict(&[("Names", V::Arr(vec![V::str("r"), V::Ref(330)]))]))]))], |_| Vec::new());
        b.add(330, V::dict(&[("Type", V::name("Filespec")), ("UF", V::str("racun.xml")), ("EF", V::dict(&[("F", V::Ref(331))]))]));
        b.stream(331, &[("Type", V::name("EmbeddedFile"))], UBL_HR.as_bytes());
        let inv = open(b.finish(1)).e_invoice().unwrap();
        assert_eq!((inv.syntax, inv.standard.as_deref(), inv.profile.as_deref()), (InvoiceSyntax::Ubl, Some("HR e-Ra\u{10d}un"), None));
        assert!(open(simple(1, &[], |_| Vec::new()).finish(1)).e_invoice().is_none());
    }

    #[test]
    fn reads_attachments_of_encrypted_documents() {
        let mut b = simple(1, &[("Names", V::dict(&[("EmbeddedFiles", V::Ref(300))]))], |_| Vec::new());
        b.add(300, V::dict(&[("Names", V::Arr(vec![V::str("a.txt"), V::Ref(320)]))]));
        b.add(320, V::dict(&[("Type", V::name("Filespec")), ("F", V::str("a.txt")), ("EF", V::dict(&[("F", V::Ref(321))]))]));
        b.stream(321, &[("Type", V::name("EmbeddedFile"))], b"secret data");
        b.encrypt("", "owner", -4);
        let bytes = b.finish(1);
        assert!(!bytes.windows(11).any(|w| w == b"secret data"));
        let doc = open(bytes);
        let list = doc.attachments();
        assert_eq!(list[0].file_name, "a.txt");
        assert_eq!(doc.attachment_bytes(list[0].id.unwrap(), 100).unwrap(), b"secret data");
    }

    #[test]
    fn sanitizes_file_names() {
        assert_eq!(sanitize_file_name("invoice.xml"), "invoice.xml");
        assert_eq!(sanitize_file_name("..\\..\\Windows\\system.ini"), "system.ini");
        assert_eq!(sanitize_file_name("C:evil.exe"), "C_evil.exe");
        assert_eq!(sanitize_file_name(".."), "attachment");
        assert_eq!(sanitize_file_name(""), "attachment");
        assert_eq!(sanitize_file_name("dir/"), "attachment");
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name("com1.tar.gz"), "_com1.tar.gz");
        assert_eq!(sanitize_file_name("LPT\u{b9}"), "_LPT\u{b9}");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
        assert_eq!(sanitize_file_name("a\u{0}b\u{7}c?.txt. . "), "a_b_c_.txt");
        assert_eq!(sanitize_file_name("gpj.\u{202E}exe"), "gpj._exe");
        let long = format!("{}.xml", "x".repeat(500));
        let s = sanitize_file_name(&long);
        assert_eq!(s.chars().count(), 200);
        assert!(s.ends_with(".xml"));
        assert_eq!(sanitize_file_name("ra\u{10d}un.pdf"), "ra\u{10d}un.pdf");
    }
}
