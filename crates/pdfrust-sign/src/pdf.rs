//! The PDF side: signature fields, their byte ranges, and what incremental
//! updates after a signature change.

use std::collections::{HashMap, HashSet};

use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Stream};
use hayro_syntax::Pdf;

use crate::cms::{self, Content};
use crate::crypto::DigestAlg;
use crate::trust::{self, Purpose, TrustStore};
use crate::x509::Cert;
use crate::{Change, Coverage, Integrity, Kind, Report, Signature, TimeSource, Timestamp, Trust, Validity};

/// Field tree depth and size limits (malformed or hostile documents).
const MAX_DEPTH: u32 = 32;
const MAX_FIELDS: usize = 100_000;

/// A signature dictionary, read out of the document.
struct SigDict {
    field: String,
    kind: Kind,
    filter: String,
    sub_filter: String,
    name: Option<String>,
    reason: Option<String>,
    location: Option<String>,
    contact: Option<String>,
    m: Option<i64>,
    byte_range: Vec<i64>,
}

fn catalog(pdf: &Pdf) -> Option<Dict<'_>> {
    pdf.xref().get::<Dict>(pdf.xref().root_id())
}

pub fn has_signature_fields(pdf: &Pdf) -> bool {
    let Some(form) = catalog(pdf).and_then(|c| c.get::<Dict>(b"AcroForm")) else { return false };
    let Some(fields) = form.get::<Array>(b"Fields") else { return false };
    let mut found = false;
    let mut seen = HashSet::new();
    let mut count = 0;
    for f in fields.iter::<Dict>() {
        visit(&f, "", None, 0, &mut seen, &mut count, &mut |_, _| {
            found = true;
            false
        });
        if found {
            break;
        }
    }
    found
}

/// Walk a field and its descendants; `on_sig(name, field)` is called for
/// every terminal signature field and returns whether to go on.
fn visit<'a>(
    dict: &Dict<'a>,
    parent: &str,
    inherited_sig: Option<bool>,
    depth: u32,
    seen: &mut HashSet<usize>,
    count: &mut usize,
    on_sig: &mut dyn FnMut(&str, &Dict<'a>) -> bool,
) -> bool {
    *count += 1;
    if depth > MAX_DEPTH || *count > MAX_FIELDS || !seen.insert(dict.data().as_ptr() as usize) {
        return true;
    }
    let partial = dict.get::<hayro_syntax::object::String>(b"T").map(|t| text(t.as_bytes()));
    let name = match (&partial, parent.is_empty()) {
        (Some(p), true) => p.clone(),
        (Some(p), false) => format!("{parent}.{p}"),
        (None, _) => parent.to_owned(),
    };
    let is_sig = dict.get::<Name>(b"FT").map(|n| n.as_ref() == b"Sig").or(inherited_sig);
    if let Some(kids) = dict.get::<Array>(b"Kids") {
        let mut field_kids = false;
        for kid in kids.iter::<Dict>() {
            // Kids are child fields, or the field's widgets (no /T, /FT, /Kids).
            if kid.contains_key(b"T") || kid.contains_key(b"FT") || kid.contains_key(b"Kids") {
                field_kids = true;
                if !visit(&kid, &name, is_sig, depth + 1, seen, count, on_sig) {
                    return false;
                }
            }
        }
        if field_kids {
            return true;
        }
    }
    if is_sig == Some(true) {
        return on_sig(&name, dict);
    }
    true
}

/// A PDF text string: UTF-16BE or UTF-8 with a byte order mark, else
/// PDFDocEncoding.
pub fn text(b: &[u8]) -> String {
    if let Some(rest) = b.strip_prefix(&[0xfe, 0xff]) {
        return char::decode_utf16(rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])))
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
    }
    if let Some(rest) = b.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    // PDFDocEncoding: Latin-1 except for these.
    const HIGH: [char; 32] = [
        '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’', '‚', '™', 'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š',
        'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž', '\u{fffd}',
    ];
    const LOW: [char; 8] = ['˘', 'ˇ', 'ˆ', '˙', '˝', '˛', '˚', '˜'];
    b.iter()
        .map(|&c| match c {
            0x18..=0x1f => LOW[(c - 0x18) as usize],
            0x80..=0x9f => HIGH[(c - 0x80) as usize],
            0xa0 => '€',
            _ => c as char,
        })
        .collect()
}

fn read_sig_dict(field: &str, v: &Dict<'_>) -> SigDict {
    let name_of = |key: &[u8]| v.get::<Name>(key).map(|n| String::from_utf8_lossy(n.as_ref()).into_owned()).unwrap_or_default();
    let string = |key: &[u8]| {
        v.get::<hayro_syntax::object::String>(key).map(|s| text(s.as_bytes())).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    };
    let sub_filter = name_of(b"SubFilter");
    let kind = if v.get::<Name>(b"Type").is_some_and(|t| t.as_ref() == b"DocTimeStamp") || sub_filter == "ETSI.RFC3161" {
        Kind::DocTimeStamp
    } else {
        Kind::Signature
    };
    let byte_range = v
        .get::<Array>(b"ByteRange")
        .map(|a| a.iter::<hayro_syntax::object::Number>().map(|n| n.as_i64()).collect())
        .unwrap_or_default();
    SigDict {
        field: field.to_owned(),
        kind,
        filter: name_of(b"Filter"),
        sub_filter,
        name: string(b"Name"),
        reason: string(b"Reason"),
        location: string(b"Location"),
        contact: string(b"ContactInfo"),
        m: v.get::<hayro_syntax::object::String>(b"M").and_then(|s| crate::time::parse_pdf_date(s.as_bytes())),
        byte_range,
    }
}

/// The signed ranges, and the signature value in the gap between them
/// (the hex string `/Contents`), if the byte range is well formed: two
/// ranges starting at the file's start, the gap holding exactly the hex
/// string.
fn ranges_and_contents(data: &[u8], br: &[i64]) -> Option<(Vec<(u64, u64)>, Vec<u8>)> {
    if br.len() != 4 || br.iter().any(|&v| v < 0) {
        return None;
    }
    let (o1, l1, o2, l2) = (br[0] as u64, br[1] as u64, br[2] as u64, br[3] as u64);
    let len = data.len() as u64;
    if o1 != 0 || o1 + l1 > o2 || o2.checked_add(l2)? > len || l1 == 0 {
        return None;
    }
    let gap = &data[l1 as usize..o2 as usize];
    let inner = gap.strip_prefix(b"<")?.strip_suffix(b">")?;
    let digits: Vec<u8> = inner.iter().copied().filter(|c| !c.is_ascii_whitespace()).collect();
    if digits.iter().any(|c| !c.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = Vec::with_capacity(digits.len() / 2 + 1);
    for pair in digits.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = pair.get(1).map_or(Some(0), |&c| (c as char).to_digit(16))?;
        bytes.push((hi * 16 + lo) as u8);
    }
    Some((vec![(o1, l1), (o2, l2)], bytes))
}

pub fn check(pdf: &Pdf, store: &TrustStore) -> Option<Report> {
    let form = catalog(pdf)?.get::<Dict>(b"AcroForm")?;
    let fields = form.get::<Array>(b"Fields")?;
    let mut dicts: Vec<SigDict> = Vec::new();
    let mut empty = 0;
    let mut seen = HashSet::new();
    let mut count = 0;
    let mut any = false;
    for f in fields.iter::<Dict>() {
        visit(&f, "", None, 0, &mut seen, &mut count, &mut |name, field| {
            any = true;
            match field.get::<Dict>(b"V") {
                Some(v) => dicts.push(read_sig_dict(name, &v)),
                None => empty += 1,
            }
            true
        });
    }
    if !any {
        return None;
    }
    let data: &[u8] = pdf.data().as_ref();
    // The same signature dictionary reached twice counts once.
    let mut ranges_seen = HashSet::new();
    dicts.retain(|d| ranges_seen.insert(d.byte_range.clone()));
    let mut sigs: Vec<Signature> = dicts.iter().map(|d| verify_one(data, d, store)).collect();
    let end = |s: &Signature| s.byte_range.iter().map(|&(o, l)| o + l).max().unwrap_or(0);
    sigs.sort_by_key(end);

    // What follows each signature.
    let ends: Vec<u64> = sigs.iter().map(end).collect();
    let mut changes: HashMap<u64, Change> = HashMap::new();
    for (i, s) in sigs.iter_mut().enumerate() {
        if s.integrity == Integrity::BadByteRange {
            continue;
        }
        let e = ends[i] as usize;
        let rest = &data[e.min(data.len())..];
        if rest.iter().all(|&b| b.is_ascii_whitespace() || b == 0) {
            s.coverage = Coverage::Whole;
            continue;
        }
        let change = *changes.entry(ends[i]).or_insert_with(|| classify(pdf, e));
        s.coverage = Coverage::Appended {
            bytes: rest.len() as u64,
            updates: count_eof(rest),
            later_signatures: ends.iter().filter(|&&x| x > ends[i]).count(),
            change,
        };
    }
    Some(Report { signatures: sigs, empty_fields: empty, file_len: data.len() as u64 })
}

fn count_eof(b: &[u8]) -> usize {
    b.windows(5).filter(|w| *w == b"%%EOF").count()
}

fn verify_one(data: &[u8], d: &SigDict, store: &TrustStore) -> Signature {
    let mut s = Signature {
        kind: d.kind,
        field: d.field.clone(),
        filter: d.filter.clone(),
        sub_filter: d.sub_filter.clone(),
        name: d.name.clone(),
        reason: d.reason.clone(),
        location: d.location.clone(),
        contact: d.contact.clone(),
        m: d.m,
        byte_range: Vec::new(),
        integrity: Integrity::BadByteRange,
        coverage: Coverage::Whole,
        signer: None,
        certificates: Vec::new(),
        signer_index: None,
        signing_time: None,
        timestamp: None,
        checked_at: None,
        validity: Validity::Unknown,
        trust: Trust::Unknown("not checked".into()),
        algorithm: None,
    };
    let Some((ranges, contents)) = ranges_and_contents(data, &d.byte_range) else {
        s.byte_range = d.byte_range.chunks(2).map(|p| (p[0].max(0) as u64, p.get(1).copied().unwrap_or(0).max(0) as u64)).collect();
        return s;
    };
    s.byte_range = ranges.clone();
    let parts: Vec<&[u8]> = ranges.iter().map(|&(o, l)| &data[o as usize..(o + l) as usize]).collect();
    let digest_of_ranges = |alg: DigestAlg| alg.digest(&parts);

    let sd = match cms::parse(&contents) {
        Ok(sd) => sd,
        Err(e) => {
            s.integrity = match e {
                crate::Error::Unsupported(m) => Integrity::Unsupported(m),
                crate::Error::Malformed(m) => Integrity::Malformed(m.into()),
            };
            return s;
        }
    };
    s.certificates = sd.certs.iter().map(|c| c.to_vec()).collect();
    let verified = match d.sub_filter.as_str() {
        "adbe.x509.rsa_sha1" => {
            s.integrity = Integrity::Unsupported("adbe.x509.rsa_sha1".into());
            return s;
        }
        "adbe.pkcs7.sha1" => {
            // The SignedData carries the SHA-1 digest of the ranges as its content.
            if sd.econtent.as_deref() != Some(digest_of_ranges(DigestAlg::Sha1).as_slice()) {
                s.integrity = Integrity::DigestMismatch;
                return s;
            }
            cms::verify(&sd, Content::Encapsulated)
        }
        _ if d.kind == Kind::DocTimeStamp => {
            let Some(econtent) = &sd.econtent else {
                s.integrity = Integrity::Malformed("time-stamp without content".into());
                return s;
            };
            match cms::tst_info(econtent) {
                Ok((alg, imprint, time)) => {
                    if imprint != digest_of_ranges(alg) {
                        s.integrity = Integrity::DigestMismatch;
                        return s;
                    }
                    let v = cms::verify(&sd, Content::Encapsulated);
                    if v.integrity.is_valid() {
                        s.checked_at = Some((time, TimeSource::Timestamp));
                    }
                    s.timestamp = Some(Timestamp { time: Some(time), tsa: None, integrity: v.integrity.clone(), trust: Trust::Unknown(String::new()) });
                    v
                }
                Err(e) => {
                    s.integrity = Integrity::Malformed(e.to_string());
                    return s;
                }
            }
        }
        _ => cms::verify(&sd, Content::Detached(&digest_of_ranges)),
    };
    s.integrity = verified.integrity.clone();
    s.algorithm = verified.algorithm.clone();
    if d.sub_filter == "adbe.pkcs7.sha1" {
        // What is signed is a SHA-1 digest of the document.
        if let Some(a) = &mut s.algorithm {
            a.digest = a.digest.weaker(DigestAlg::Sha1);
        }
    }
    s.signing_time = verified.signing_time;
    s.signer_index = verified.signer_index;
    let signer = verified.signer_index.and_then(|i| sd.certs.get(i)).and_then(|c| Cert::parse(c).ok());
    s.signer = signer.as_ref().map(|c| c.info());
    if s.kind == Kind::DocTimeStamp {
        if let Some(t) = &mut s.timestamp {
            t.tsa = s.signer.clone();
        }
    }

    // A time-stamp over the signature value.
    if let (Some(token), Some(si)) = (&verified.timestamp_token, sd.signers.first()) {
        s.timestamp = Some(timestamp(token, si.signature, store));
    }
    // The time the certificate is checked at. Only a time-stamp that
    // verifies and whose authority is trusted proves when the signature
    // existed; the signing-time attribute and /M come from the signer's
    // computer (or from whoever forged the signature), so without such a
    // time-stamp the certificate must be valid now. (A document time-stamp
    // set `checked_at` to its own time above; its authority is checked
    // below.)
    if s.kind == Kind::Signature {
        let trusted_ts = s.timestamp.as_ref().filter(|t| t.integrity.is_valid() && t.trust == Trust::Trusted).and_then(|t| t.time);
        s.checked_at = Some(match trusted_ts {
            Some(t) => (t, TimeSource::Timestamp),
            None => (now(), TimeSource::Now),
        });
    }
    let purpose = if s.kind == Kind::DocTimeStamp { Purpose::Timestamp } else { Purpose::Document };
    if let Some(c) = &signer {
        let mut at = s.checked_at.map_or_else(now, |(t, _)| t);
        s.trust = trust::check(store, c.raw, &s.certificates, at, purpose);
        if s.kind == Kind::DocTimeStamp && s.trust != Trust::Trusted && s.checked_at.is_some_and(|(_, src)| src == TimeSource::Timestamp) {
            // An untrusted authority's time proves nothing: check now.
            at = now();
            s.checked_at = Some((at, TimeSource::Now));
            s.trust = trust::check(store, c.raw, &s.certificates, at, purpose);
        }
        s.validity = match (c.not_before, c.not_after) {
            (Some(nb), _) if at < nb => Validity::NotYetValid,
            (_, Some(na)) if at > na => Validity::Expired,
            (Some(_), Some(_)) => Validity::Valid,
            // An unreadable validity period.
            _ => Validity::Unknown,
        };
    }
    if s.kind == Kind::DocTimeStamp {
        if let Some(t) = &mut s.timestamp {
            t.trust = s.trust.clone();
        }
    }
    s
}

thread_local! {
    /// The current time for [`crate::check_at`].
    static NOW: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Run `f` with `now()` returning `at` on this thread.
pub fn with_now<R>(at: i64, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<i64>);
    impl Drop for Reset {
        fn drop(&mut self) {
            NOW.with(|n| n.set(self.0));
        }
    }
    let _reset = Reset(NOW.with(|n| n.replace(Some(at))));
    f()
}

fn now() -> i64 {
    NOW.with(|n| n.get())
        .unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64))
}

/// Verify an RFC 3161 token that stamps `signature` (a signer's signature value).
fn timestamp(token: &[u8], signature: &[u8], store: &TrustStore) -> Timestamp {
    let mut t = Timestamp { time: None, tsa: None, integrity: Integrity::Malformed("unreadable".into()), trust: Trust::Unknown(String::new()) };
    let sd = match cms::parse(token) {
        Ok(sd) => sd,
        Err(e) => {
            t.integrity = Integrity::Malformed(e.to_string());
            return t;
        }
    };
    let Some(econtent) = sd.econtent.as_deref().filter(|_| sd.econtent_type == cms::OID_TST_INFO) else { return t };
    let (alg, imprint, time) = match cms::tst_info(econtent) {
        Ok(v) => v,
        Err(e) => {
            t.integrity = Integrity::Malformed(e.to_string());
            return t;
        }
    };
    t.time = Some(time);
    if imprint != alg.digest(&[signature]) {
        t.integrity = Integrity::DigestMismatch;
        return t;
    }
    let v = cms::verify(&sd, Content::Encapsulated);
    t.integrity = v.integrity;
    let certs: Vec<Vec<u8>> = sd.certs.iter().map(|c| c.to_vec()).collect();
    if let Some(c) = v.signer_index.and_then(|i| sd.certs.get(i)).and_then(|c| Cert::parse(c).ok()) {
        t.tsa = Some(c.info());
        // A time-stamping authority's certificate (critical
        // id-kp-timeStamping), checked at the time it stamped.
        t.trust = trust::check(store, c.raw, &certs, time, Purpose::Timestamp);
    }
    t
}

// --------------------------------------------------------------- changes

/// Bounds of the comparison (malformed or hostile documents): objects
/// reached, and nesting of direct objects.
const MAX_OBJECTS: usize = 2_000_000;
const MAX_NESTING: u32 = 64;

/// What the updates after byte `end` change, compared with the revision
/// that ends there (the one that was signed).
///
/// Nothing is read from the appended bytes themselves: both revisions are
/// parsed (the same parser the reader renders with) and the final document
/// is walked from its trailer (/Root, /Info), every reachable object being
/// compared with the object of the same identifier in the signed revision.
/// So whatever the updates do (new objects, a cross-reference section that
/// points an identifier at other bytes, object streams, comments in
/// headers), what the reader would show is what is compared. Each object is
/// judged by the role through which the final document reaches it (an
/// object reached in several roles is judged in each), and in the
/// structured roles against what it was in the signed revision, never by
/// its own /Type:
/// - signature-related: new signature values, document time-stamp and
///   validation data (/DSS), document information and XMP metadata, the
///   catalog when only /AcroForm, /DSS, /Extensions or /Metadata differ, the
///   form, a page's /Annots or the field list when only signature fields
///   were added, a new signature field that paints nothing, or whose
///   appearance a later signature (one the report verifies) covers, an
///   existing empty signature field that got its value;
/// - annotations or forms: annotations, fields and their appearances;
/// - content: everything else, including anything reached through the
///   page tree, page content, resources and the catalog's other entries,
///   objects whose kind in the signed revision does not fit their role, and
///   any change to an earlier signature value.
///
/// The signature's /DocMDP and /FieldMDP permissions are not modelled: the
/// levels above are reported as they are.
fn classify(pdf: &Pdf, end: usize) -> Change {
    let data: &[u8] = pdf.data().as_ref();
    let end = end.min(data.len());
    // Without a new cross-reference section, the appended bytes are no
    // incremental update (and a repairing parser might still pick them up).
    if !data[end..].windows(9).any(|w| w == b"startxref") {
        return Change::Unknown;
    }
    // The signed revision, decrypted with the final document's key (same
    // file identifier and encryption dictionary, or it does not open).
    let old = match pdf.reopen_prefix(end) {
        Ok(p) => p,
        Err(_) => return Change::Unknown,
    };
    // Twice: a failed lookup makes the parser rebuild its cross-reference
    // table (once), so the second pass resolves every object as the reader
    // will from then on.
    let first = Diff::new(pdf, &old, end).run();
    first.max(Diff::new(pdf, &old, end).run())
}

/// The role through which the final document reaches an object.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    /// The trailer's /Root.
    Catalog,
    /// A node of the page tree (pages included).
    Pages,
    /// The interactive form dictionary.
    AcroForm,
    /// A page's /Annots, the form's /Fields or /CO.
    List,
    /// An annotation, a field or a widget.
    Annot,
    /// Anything an annotation or field refers to (appearances, values, ...).
    AnnotPart,
    /// The appearance of a signature widget that may paint (see
    /// [`Diff::sig_widget_ok`]).
    SigAppearance,
    /// A signature field's value (a signature dictionary) and its parts.
    SigValue,
    /// Document information, XMP metadata, /DSS, /Extensions.
    Aux,
    /// Everything else.
    Other,
}

/// The comparison of the final document (`pdf`) with the signed revision
/// (`old`, its first `end` bytes).
struct Diff<'a> {
    pdf: &'a Pdf,
    old: &'a Pdf,
    end: usize,
    /// The roles each identifier was reached in (bit set of [`Role`]).
    roles: HashMap<ObjectIdentifier, u16>,
    queue: Vec<(ObjectIdentifier, Role)>,
    level: Change,
    overflow: bool,
    /// The byte ranges of the signatures the report verifies.
    reported: Option<Vec<Vec<i64>>>,
}

impl<'a> Diff<'a> {
    fn new(pdf: &'a Pdf, old: &'a Pdf, end: usize) -> Self {
        Diff { pdf, old, end, roles: HashMap::new(), queue: Vec::new(), level: Change::Nothing, overflow: false, reported: None }
    }

    fn run(&mut self) -> Change {
        if self.pdf.xref().is_encrypted() != self.old.xref().is_encrypted() {
            return Change::Content;
        }
        self.level = self.catalog();
        self.push(self.pdf.xref().root_id(), Role::Catalog);
        if let Some(info) = self.pdf.xref().info_id() {
            self.push(info, Role::Aux);
        }
        while let Some((id, role)) = self.queue.pop() {
            if self.level >= Change::Content || self.overflow {
                break;
            }
            self.visit(id, role);
        }
        if self.overflow {
            Change::Unknown
        } else {
            self.level
        }
    }

    fn push(&mut self, id: ObjectIdentifier, role: Role) {
        let bit = 1u16 << role as u16;
        let e = self.roles.entry(id).or_insert(0);
        if *e & bit == 0 {
            *e |= bit;
            self.queue.push((id, role));
        }
        if self.roles.len() > MAX_OBJECTS {
            self.overflow = true;
        }
    }

    fn visit(&mut self, id: ObjectIdentifier, role: Role) {
        let new = self.pdf.xref().get::<Object>(id);
        let old = self.old.xref().get::<Object>(id);
        let changed = match (&new, &old) {
            (None, None) => false,
            (Some(n), Some(o)) => !identical(n, o),
            _ => true,
        };
        if changed {
            let c = self.judge(role, new.as_ref(), old.as_ref());
            self.level = self.level.max(c);
        }
        if let Some(n) = &new {
            self.edges(role, n, 0);
        }
    }

    /// Follow the references of `obj` (reached in `role`), direct objects
    /// included.
    fn edges(&mut self, role: Role, obj: &Object<'a>, depth: u32) {
        if depth > MAX_NESTING {
            self.overflow = true;
            return;
        }
        let dict = match obj {
            Object::Dict(d) => d.clone(),
            Object::Stream(s) => s.dict().clone(),
            Object::Array(a) => {
                let child = match role {
                    Role::List | Role::Annot => Role::Annot,
                    Role::Pages => Role::Pages,
                    Role::Catalog | Role::AcroForm => Role::Other,
                    r => r,
                };
                for e in a.raw_iter() {
                    self.link(child, e, depth + 1);
                }
                return;
            }
            _ => return,
        };
        let sig_field = role == Role::Annot && is_signature_field(&dict);
        let ap_ok = sig_field && self.sig_widget_ok(&dict);
        let keys: Vec<Name<'a>> = dict.keys().collect();
        for key in keys {
            let Some(v) = dict.get_raw::<Object>(key.as_ref()) else { continue };
            let k = key.as_ref();
            let child = match role {
                Role::Catalog => match k {
                    b"Pages" => Role::Pages,
                    b"AcroForm" => Role::AcroForm,
                    b"DSS" | b"Metadata" | b"Extensions" => Role::Aux,
                    _ => Role::Other,
                },
                Role::Pages => match k {
                    b"Kids" | b"Parent" => Role::Pages,
                    b"Annots" => Role::List,
                    _ => Role::Other,
                },
                Role::AcroForm => match k {
                    b"Fields" | b"CO" => Role::List,
                    _ => Role::Other,
                },
                Role::Annot => match k {
                    b"Parent" | b"Kids" | b"Popup" | b"IRT" => Role::Annot,
                    b"P" => Role::Pages,
                    b"V" if sig_field => Role::SigValue,
                    b"AP" if ap_ok => Role::SigAppearance,
                    _ => Role::AnnotPart,
                },
                Role::List => Role::Other,
                r => r,
            };
            self.link(child, v, depth + 1);
        }
    }

    fn link(&mut self, role: Role, v: MaybeRef<Object<'a>>, depth: u32) {
        match v {
            MaybeRef::Ref(r) => self.push(r.into(), role),
            MaybeRef::NotRef(o) => self.edges(role, &o, depth),
        }
    }

    /// How far-reaching the change of one object reached in `role` is
    /// (`new` differs from `old`, the object of that identifier in the
    /// signed revision; `None`: there is none).
    fn judge(&mut self, role: Role, new: Option<&Object<'a>>, old: Option<&Object<'a>>) -> Change {
        match role {
            Role::Catalog => Change::Nothing, // see `catalog`
            Role::Pages => page_change(new, old, |n, o| self.only_signatures_added(n, o)),
            Role::AcroForm => self.form(new, old),
            Role::List => self.list(new, old),
            Role::Annot => self.annot(new, old),
            Role::AnnotPart => Change::Annotations,
            Role::SigAppearance if old.is_none() => Change::Signatures,
            Role::SigAppearance => Change::Annotations,
            Role::SigValue if old.is_none() => Change::Signatures,
            // An earlier signature value replaced.
            Role::SigValue => Change::Content,
            Role::Aux => Change::Signatures,
            Role::Other => Change::Content,
        }
    }

    /// The catalog (/Root of the final document) against the signed one.
    fn catalog(&mut self) -> Change {
        let n = self.pdf.xref().get::<Dict>(self.pdf.xref().root_id());
        let o = self.old.xref().get::<Dict>(self.old.xref().root_id());
        let (Some(n), Some(o)) = (n, o) else { return Change::Content };
        if same_dict(&n, &o, 0, &[]) {
            return Change::Nothing;
        }
        if !same_dict(&n, &o, 0, &[b"AcroForm", b"DSS", b"Extensions", b"Metadata"]) {
            return Change::Content;
        }
        let form = match (n.get_raw::<Object>(b"AcroForm"), o.get_raw::<Object>(b"AcroForm")) {
            (None, None) => Change::Nothing,
            // The same reference: the form is compared as an object.
            (Some(a), Some(b)) if same_ref(&a, &b, 0) => Change::Nothing,
            (Some(_), _) => match n.get::<Dict>(b"AcroForm") {
                Some(nf) => {
                    let of = o.get::<Dict>(b"AcroForm").map(Object::Dict);
                    self.form(Some(&Object::Dict(nf)), of.as_ref())
                }
                None => Change::Content,
            },
            (None, Some(_)) => Change::Annotations,
        };
        form.max(Change::Signatures)
    }

    /// The form dictionary.
    fn form(&mut self, new: Option<&Object<'a>>, old: Option<&Object<'a>>) -> Change {
        let Some(Object::Dict(n)) = new else { return Change::Content };
        // A new form object: compared with the signed revision's form.
        let old_form = match old {
            Some(Object::Dict(o)) => Some(o.clone()),
            Some(_) => return Change::Content,
            None => catalog(self.old).and_then(|c| c.get::<Dict>(b"AcroForm")),
        };
        let ok = match &old_form {
            Some(o) => same_dict(n, o, 0, &[b"Fields", b"SigFlags"]) && self.only_signatures_added(n.get(b"Fields"), o.get(b"Fields")),
            None => n.keys().all(|k| matches!(k.as_ref(), b"Fields" | b"SigFlags")) && self.only_signatures_added(n.get(b"Fields"), None),
        };
        if ok {
            Change::Signatures
        } else {
            Change::Annotations
        }
    }

    /// A page's /Annots or the form's /Fields, as an object of its own.
    fn list(&mut self, new: Option<&Object<'a>>, old: Option<&Object<'a>>) -> Change {
        let n = match new {
            Some(Object::Array(a)) => a.clone(),
            None => return Change::Annotations,
            Some(_) => return Change::Content,
        };
        let o = match old {
            Some(Object::Array(a)) => Some(a.clone()),
            None => None,
            Some(_) => return Change::Content,
        };
        if self.only_signatures_added(Some(n), o) {
            Change::Signatures
        } else {
            Change::Annotations
        }
    }

    /// An annotation, field or widget.
    fn annot(&mut self, new: Option<&Object<'a>>, old: Option<&Object<'a>>) -> Change {
        let n = match new {
            Some(Object::Dict(d)) => d.clone(),
            None => return Change::Annotations,
            Some(_) => return Change::Content,
        };
        match old {
            None if is_signature_field(&n) && self.sig_widget_ok(&n) => Change::Signatures,
            None => Change::Annotations,
            Some(Object::Dict(o)) => {
                // An existing signature field: only its value may be added
                // (and its appearance changed when the signature covers it).
                if is_signature_field(o) && is_signature_field(&n) && same_dict(&n, o, 0, &[b"V", b"AP"]) {
                    let v_ok = match o.get_raw::<Object>(b"V") {
                        None => true,
                        Some(ov) => n.get_raw::<Object>(b"V").is_some_and(|nv| same_ref(&nv, &ov, 0)),
                    };
                    let ap_same = match (n.get_raw::<Object>(b"AP"), o.get_raw::<Object>(b"AP")) {
                        (None, None) => true,
                        (Some(a), Some(b)) => same_ref(&a, &b, 0),
                        _ => false,
                    };
                    if v_ok && (ap_same || self.sig_widget_ok(&n)) {
                        return Change::Signatures;
                    }
                }
                Change::Annotations
            }
            // Not an annotation in the signed revision.
            Some(_) => Change::Content,
        }
    }

    /// Whether `new` (an /Annots or /Fields array) is `old` with only
    /// signature fields added that may be added (see `sig_widget_ok`):
    /// nothing removed, direct entries unchanged.
    fn only_signatures_added(&mut self, new: Option<Array<'a>>, old: Option<Array<'a>>) -> bool {
        let entries = |a: Option<Array<'a>>| a.map(|a| a.raw_iter().collect::<Vec<_>>()).unwrap_or_default();
        let (n, o) = (entries(new), entries(old));
        let refs = |v: &[MaybeRef<Object<'a>>]| v.iter().filter_map(|m| m.as_obj_ref()).collect::<HashSet<_>>();
        let (nr, or) = (refs(&n), refs(&o));
        if !or.is_subset(&nr) {
            return false;
        }
        let inline = |v: &'_ [MaybeRef<Object<'a>>]| {
            v.iter()
                .filter_map(|m| match m {
                    MaybeRef::NotRef(x) => Some(x.clone()),
                    MaybeRef::Ref(_) => None,
                })
                .collect::<Vec<_>>()
        };
        let (ni, oi) = (inline(&n), inline(&o));
        if ni.len() != oi.len() || ni.iter().zip(&oi).any(|(a, b)| !same(a, b, 0)) {
            return false;
        }
        let added: Vec<_> = nr.difference(&or).copied().collect();
        added.into_iter().all(|r| self.pdf.xref().get::<Dict>(r.into()).is_some_and(|d| self.sig_widget_ok(&d)))
    }

    /// Whether `d` is a signature field or widget that may be added after
    /// the signature: it paints nothing (see [`invisible`]), or its value is
    /// a later signature, one of those the report verifies, whose byte
    /// range covers the widget and all its appearance streams.
    fn sig_widget_ok(&mut self, d: &Dict<'a>) -> bool {
        if !is_signature_field(d) {
            return false;
        }
        if invisible(d) {
            return true;
        }
        let Some(v) = sig_value(d) else { return false };
        let br = byte_range_of(&v);
        let data: &'a [u8] = self.pdf.data().as_ref();
        let Some((ranges, _)) = ranges_and_contents(data, &br) else { return false };
        if ranges.iter().map(|&(o, l)| o + l).max().unwrap_or(0) <= self.end as u64 {
            return false; // not a later signature
        }
        if !self.reported().contains(&br) {
            return false;
        }
        let covered = |s: &[u8]| {
            offset_in(data, s).is_some_and(|at| {
                let (at, e) = (at as u64, (at + s.len()) as u64);
                ranges.iter().any(|&(o, l)| at >= o && e <= o + l)
            })
        };
        covered(d.data())
            && appearance_streams(d).iter().all(|s| {
                covered(s.dict().data()) && matches!(s.raw_data(), std::borrow::Cow::Borrowed(b) if covered(b))
            })
    }

    /// The byte ranges of the signatures `check` reports (and verifies).
    fn reported(&mut self) -> &[Vec<i64>] {
        if self.reported.is_none() {
            let mut out = Vec::new();
            if let Some(fields) = catalog(self.pdf).and_then(|c| c.get::<Dict>(b"AcroForm")).and_then(|f| f.get::<Array>(b"Fields")) {
                let mut seen = HashSet::new();
                let mut count = 0;
                for f in fields.iter::<Dict>() {
                    visit(&f, "", None, 0, &mut seen, &mut count, &mut |_, field| {
                        if let Some(v) = field.get::<Dict>(b"V") {
                            out.push(byte_range_of(&v));
                        }
                        true
                    });
                }
            }
            self.reported = Some(out);
        }
        self.reported.as_deref().unwrap_or_default()
    }
}

/// A page (tree node) against its version in the signed revision: the
/// same page but for signature fields (or annotations) added to /Annots.
fn page_change<'a>(
    new: Option<&Object<'a>>,
    old: Option<&Object<'a>>,
    mut only_signatures_added: impl FnMut(Option<Array<'a>>, Option<Array<'a>>) -> bool,
) -> Change {
    let (Some(Object::Dict(n)), Some(Object::Dict(o))) = (new, old) else { return Change::Content };
    let is_page = |d: &Dict<'_>| !d.contains_key(b"Kids") && type_of(d).is_none_or(|t| t.as_ref() == b"Page");
    if !is_page(n) || !is_page(o) || !same_dict(n, o, 0, &[b"Annots"]) {
        return Change::Content;
    }
    if only_signatures_added(n.get(b"Annots"), o.get(b"Annots")) {
        Change::Signatures
    } else {
        Change::Annotations
    }
}

/// The same object: the same bytes of the file (fast), or equal.
fn identical(a: &Object<'_>, b: &Object<'_>) -> bool {
    let at = |x: &[u8], y: &[u8]| x.as_ptr() == y.as_ptr() && x.len() == y.len();
    match (a, b) {
        (Object::Dict(x), Object::Dict(y)) if at(x.data(), y.data()) => true,
        (Object::Array(x), Object::Array(y)) if at(x.data(), y.data()) => true,
        (Object::Stream(x), Object::Stream(y)) if at(x.dict().data(), y.dict().data()) => match (x.raw_data(), y.raw_data()) {
            (std::borrow::Cow::Borrowed(p), std::borrow::Cow::Borrowed(q)) if at(p, q) => true,
            _ => same(a, b, 0),
        },
        _ => same(a, b, 0),
    }
}

/// Where `s` lies in `data`, if it is part of it.
fn offset_in(data: &[u8], s: &[u8]) -> Option<usize> {
    let (d, p) = (data.as_ptr() as usize, s.as_ptr() as usize);
    (p >= d && p.checked_add(s.len())? <= d + data.len()).then(|| p - d)
}

fn byte_range_of(v: &Dict<'_>) -> Vec<i64> {
    v.get::<Array>(b"ByteRange").map(|a| a.iter::<hayro_syntax::object::Number>().map(|n| n.as_i64()).collect()).unwrap_or_default()
}

/// The value of a signature field (its own /V, or a parent's).
fn sig_value<'a>(d: &Dict<'a>) -> Option<Dict<'a>> {
    let mut cur = d.clone();
    for _ in 0..MAX_DEPTH {
        if let Some(v) = cur.get::<Dict>(b"V") {
            return Some(v);
        }
        cur = cur.get::<Dict>(b"Parent")?;
    }
    None
}

/// Every appearance stream of an annotation (normal, down and rollover, all
/// states).
fn appearance_streams<'a>(d: &Dict<'a>) -> Vec<Stream<'a>> {
    let mut out = Vec::new();
    let Some(ap) = d.get::<Dict>(b"AP") else { return out };
    for k in [&b"N"[..], b"D", b"R"] {
        match ap.get::<Object>(k) {
            Some(Object::Stream(s)) => out.push(s),
            Some(Object::Dict(states)) => {
                for state in states.keys() {
                    if let Some(s) = states.get::<Stream>(state.as_ref()) {
                        out.push(s);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether an annotation paints nothing, as the renderer draws annotations
/// (hayro-interpret `interpret_annotation`): hidden, no (or an empty)
/// rectangle, or no appearance stream with anything in it.
fn invisible(d: &Dict<'_>) -> bool {
    const HIDDEN: u32 = 1 << 1;
    const NO_VIEW: u32 = 1 << 5;
    if d.get::<u32>(b"F").unwrap_or(0) & (HIDDEN | NO_VIEW) != 0 {
        return true;
    }
    let Some(r) = d.get::<hayro_syntax::object::Rect>(b"Rect") else { return true };
    if r.width() == 0.0 || r.height() == 0.0 {
        return true;
    }
    appearance_streams(d).iter().all(|s| s.decoded().is_ok_and(|b| b.iter().all(|c| c.is_ascii_whitespace())))
}

/// Structural equality: the same keys and values, references by number,
/// streams by their decoded data.
fn same(a: &Object<'_>, b: &Object<'_>, depth: u32) -> bool {
    if depth > 16 {
        return a == b;
    }
    match (a, b) {
        (Object::Dict(x), Object::Dict(y)) => same_dict(x, y, depth, &[]),
        (Object::Array(x), Object::Array(y)) => {
            let (mut i, mut j) = (x.raw_iter(), y.raw_iter());
            loop {
                match (i.next(), j.next()) {
                    (None, None) => return true,
                    (Some(p), Some(q)) => {
                        if !same_ref(&p, &q, depth + 1) {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
        }
        (Object::Stream(x), Object::Stream(y)) => {
            if !same_dict(x.dict(), y.dict(), depth, &[b"Length"]) {
                return false;
            }
            if x.raw_data() == y.raw_data() {
                return true;
            }
            match (x.decoded(), y.decoded()) {
                (Ok(p), Ok(q)) => p == q,
                _ => false,
            }
        }
        (Object::Number(x), Object::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

fn same_ref(a: &MaybeRef<Object<'_>>, b: &MaybeRef<Object<'_>>, depth: u32) -> bool {
    match (a, b) {
        (MaybeRef::Ref(x), MaybeRef::Ref(y)) => x == y,
        (MaybeRef::NotRef(x), MaybeRef::NotRef(y)) => same(x, y, depth),
        _ => false,
    }
}

/// Whether two dictionaries agree on every key except `ignore`.
fn same_dict(a: &Dict<'_>, b: &Dict<'_>, depth: u32, ignore: &[&[u8]]) -> bool {
    let keys = |d: &Dict<'_>| -> Vec<Vec<u8>> {
        let mut k: Vec<Vec<u8>> = d.keys().map(|n| n.as_ref().to_vec()).filter(|k| !ignore.contains(&k.as_slice())).collect();
        k.sort();
        k
    };
    let (ka, kb) = (keys(a), keys(b));
    if ka != kb {
        return false;
    }
    ka.iter().all(|k| match (a.get_raw::<Object>(k.as_slice()), b.get_raw::<Object>(k.as_slice())) {
        (Some(x), Some(y)) => same_ref(&x, &y, depth + 1),
        (None, None) => true,
        _ => false,
    })
}

fn type_of<'a>(d: &Dict<'a>) -> Option<Name<'a>> {
    d.get::<Name>(b"Type")
}

/// A signature field or widget (its own /FT, or a parent's).
fn is_signature_field(d: &Dict<'_>) -> bool {
    let mut cur = d.clone();
    for _ in 0..MAX_DEPTH {
        if let Some(ft) = cur.get::<Name>(b"FT") {
            return ft.as_ref() == b"Sig";
        }
        match cur.get::<Dict>(b"Parent") {
            Some(p) => cur = p,
            None => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    // ------------------------------------------- incremental updates

    const CONTENT: &str = "BT /F1 12 Tf 72 690 Td (Iznos: 12.500,00 EUR) Tj ET";
    const FORGED: &str = "BT /F1 12 Tf 72 690 Td (Iznos: 92.500,00 EUR) Tj ET";
    const PAGE: &str = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources 8 0 R /Annots [5 0 R] >>";
    /// An opaque full-page form XObject.
    const COVER: &str = "0 0 0 rg 0 0 595 842 re f";

    fn stream(dict: &str, content: &str) -> String {
        format!("<< /Length {} {dict} >>\nstream\n{content}\nendstream", content.len())
    }

    fn last_startxref(buf: &[u8]) -> Option<usize> {
        let at = buf.windows(9).rposition(|w| w == b"startxref")?;
        String::from_utf8_lossy(&buf[at + 9..]).split_whitespace().next()?.parse().ok()
    }

    /// Append `objects` (number, body) and a cross-reference section for them
    /// and for `extra` (number, offset) to `buf`.
    fn rev(buf: &mut Vec<u8>, objects: &[(u32, &str)], extra: &[(u32, usize)]) {
        if !buf.ends_with(b"\n") {
            buf.push(b'\n');
        }
        let prev = last_startxref(buf);
        let mut entries = extra.to_vec();
        for (n, body) in objects {
            entries.push((*n, buf.len()));
            buf.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        xref(buf, &entries, prev);
    }

    fn xref(buf: &mut Vec<u8>, entries: &[(u32, usize)], prev: Option<usize>) {
        let at = buf.len();
        let mut s = String::from("xref\n");
        if prev.is_none() {
            s.push_str("0 1\n0000000000 65535 f\r\n");
        }
        let mut entries = entries.to_vec();
        entries.sort();
        for (n, off) in entries {
            s.push_str(&format!("{n} 1\n{off:010} 00000 n\r\n"));
        }
        let prev = prev.map_or(String::new(), |p| format!(" /Prev {p}"));
        s.push_str(&format!("trailer\n<< /Size 100 /Root 1 0 R{prev} >>\nstartxref\n{at}\n%%EOF\n"));
        buf.extend_from_slice(s.as_bytes());
    }

    /// The signed revision: one page (3) with its content (4), resources (8),
    /// font (6) and an invisible signature widget (5) whose value is 7.
    /// `shadow` objects are written first and left out of the cross-reference
    /// section.
    fn signed(shadow: &[(u32, &str)]) -> (Vec<u8>, Vec<usize>) {
        let mut b = b"%PDF-1.7\n".to_vec();
        let mut at = Vec::new();
        for (n, body) in shadow {
            at.push(b.len());
            b.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        rev(
            &mut b,
            &[
                (1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> >>"),
                (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (3, PAGE),
                (4, &stream("", CONTENT)),
                (5, "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /T (Signature1) /P 3 0 R /V 7 0 R >>"),
                (6, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
                (7, "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange [0 0 0 0] /Contents <00> >>"),
                (8, "<< /Font << /F1 6 0 R >> >>"),
            ],
            &[],
        );
        (b, at)
    }

    fn change(buf: &[u8], end: usize) -> Change {
        classify(&Pdf::new(buf.to_vec()).expect("the test document parses"), end)
    }

    /// What the reader renders on the page.
    fn shown(buf: &[u8]) -> String {
        let pdf = Pdf::new(buf.to_vec()).unwrap();
        String::from_utf8_lossy(pdf.pages()[0].page_stream().unwrap_or_default()).into_owned()
    }

    fn update(objects: &[(u32, &str)]) -> Change {
        let (mut b, _) = signed(&[]);
        let end = b.len();
        rev(&mut b, objects, &[]);
        change(&b, end)
    }

    /// Fill the `/ByteRange` placeholder of the last signature dictionary so
    /// that it covers the whole file but its `/Contents` gap.
    fn cover_all(mut b: Vec<u8>) -> Vec<u8> {
        const BR: &[u8] = b"/ByteRange [0 AAAAAAAAAA BBBBBBBBBB CCCCCCCCCC]";
        let br = b.windows(BR.len()).rposition(|w| w == BR).unwrap();
        let lt = br + b[br..].windows(11).position(|w| w == b"/Contents <").unwrap() + 10;
        let gt = lt + b[lt..].iter().position(|&c| c == b'>').unwrap();
        let (a, c0) = (lt, gt + 1);
        let c = b.len() - c0;
        let text = format!("/ByteRange [0 {a:<10} {c0:<10} {c:<10}]");
        assert_eq!(text.len(), BR.len());
        b[br..br + BR.len()].copy_from_slice(text.as_bytes());
        b
    }

    #[test]
    fn honest_updates() {
        // An object written again unchanged, and the info dictionary.
        assert_eq!(update(&[(3, PAGE)]), Change::Nothing);
        // The content changed.
        assert_eq!(update(&[(4, &stream("", FORGED))]), Change::Content);
        // A comment.
        let page = PAGE.replace("[5 0 R]", "[5 0 R 10 0 R]");
        assert_eq!(update(&[(3, &page), (10, "<< /Type /Annot /Subtype /Text /Rect [100 100 120 120] /Contents (ok) /P 3 0 R >>")]), Change::Annotations);
        // A second, invisible signature, and validation data.
        let sig = "<< /Type /Sig /Filter /Adobe.PPKLite /ByteRange [0 0 0 0] /Contents <00> >>";
        let catalog = "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 9 0 R] /SigFlags 3 >> /DSS 12 0 R >>";
        let widget = "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /T (Signature2) /P 3 0 R /V 11 0 R >>";
        let page = PAGE.replace("[5 0 R]", "[5 0 R 9 0 R]");
        assert_eq!(
            update(&[(1, catalog), (3, &page), (9, widget), (11, sig), (12, "<< /Type /DSS /Certs [13 0 R] >>"), (13, &stream("", "x"))]),
            Change::Signatures
        );
        // Bytes that are no update.
        let (mut b, _) = signed(&[]);
        let end = b.len();
        b.extend_from_slice(b"% appended\n");
        assert_eq!(change(&b, end), Change::Unknown);
    }

    /// Bypass: an object that claims a harmless /Type (or /FT) where the
    /// document uses it as content.
    #[test]
    fn a_harmless_type_does_not_hide_content() {
        for extra in ["/Type /XRef", "/Type /ObjStm", "/Type /Sig", "/Type /Metadata /Subtype /XML", "/Type /DSS /Certs []"] {
            let (mut b, _) = signed(&[]);
            let end = b.len();
            rev(&mut b, &[(4, &stream(extra, FORGED))], &[]);
            assert!(shown(&b).contains("92.500,00"), "the reader shows the forged text");
            assert_eq!(change(&b, end), Change::Content, "{extra}");
        }
        // A dictionary that becomes "a signature" or "document information".
        let resources = "<< /Type /Sig /FT /Sig /Font << /F1 9 0 R >> >>";
        assert_eq!(update(&[(8, resources), (9, "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>")]), Change::Content);
        let font = "<< /FT /Sig /Subtype /Widget /Rect [0 0 1 1] /Type /Font /BaseFont /Courier >>";
        assert_eq!(update(&[(6, font)]), Change::Content);
        assert_eq!(update(&[(6, "<< /Title (x) /Author (y) >>")]), Change::Content);
        assert_eq!(update(&[(8, "<< /VRI << >> /Certs [] >>")]), Change::Content);
    }

    /// Bypass: a new signature widget whose appearance paints over the page.
    #[test]
    fn a_signature_widget_that_paints() {
        let catalog = "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 11 0 R] /SigFlags 3 >> >>";
        let page = PAGE.replace("[5 0 R]", "[5 0 R 11 0 R]");
        let cover = stream("/Type /XObject /Subtype /Form /BBox [0 0 595 842]", COVER);
        let with = |widget: &str, more: &[(u32, &str)]| {
            let mut objects = vec![(1, catalog), (3, page.as_str()), (10, cover.as_str()), (11, widget)];
            objects.extend_from_slice(more);
            update(&objects)
        };
        let w = "<< /FT /Sig /Type /Annot /Subtype /Widget /T (S2) /P 3 0 R /Rect [0 0 595 842] /AP << /N 10 0 R >> >>";
        assert_eq!(with(w, &[]), Change::Annotations);
        // With a value that is no later, verified signature.
        let w = "<< /FT /Sig /Type /Annot /Subtype /Widget /T (S2) /P 3 0 R /Rect [0 0 595 842] /AP << /N 10 0 R >> /V 12 0 R >>";
        assert_eq!(with(w, &[(12, "<< /Type /Sig /ByteRange [0 0 0 0] /Contents <00> >>")]), Change::Annotations);
        let w = "<< /FT /Sig /Type /Annot /Subtype /Widget /T (S2) /P 3 0 R /Rect [0 0 595 842] /AP << /N 10 0 R >> /V 7 0 R >>";
        assert_eq!(with(w, &[]), Change::Annotations, "the earlier signature does not cover it");
        // Only on a page's /Annots, not a field of the form.
        let (mut b, _) = signed(&[]);
        let end = b.len();
        let w = "<< /FT /Sig /Type /Annot /Subtype /Widget /T (S2) /P 3 0 R /Rect [0 0 595 842] /AP << /N 10 0 R >> >>";
        rev(&mut b, &[(3, &page), (10, &cover), (11, w)], &[]);
        assert_eq!(change(&b, end), Change::Annotations);
        // An appearance for the existing, empty-rectangle widget.
        let w5 = "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 595 842] /F 132 /T (Signature1) /P 3 0 R /V 7 0 R /AP << /N 10 0 R >> >>";
        assert_eq!(update(&[(5, w5), (10, &cover)]), Change::Annotations);
        let w5 = "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /T (Signature1) /P 3 0 R /V 7 0 R /AP << /N 10 0 R >> >>";
        assert_eq!(update(&[(5, w5), (10, &cover)]), Change::Signatures, "zero rectangle: paints nothing");

        // Hidden, or an empty appearance: nothing painted.
        let w = "<< /FT /Sig /Type /Annot /Subtype /Widget /T (S2) /P 3 0 R /F 2 /Rect [0 0 595 842] /AP << /N 10 0 R >> >>";
        assert_eq!(with(w, &[]), Change::Signatures);
        let empty = stream("/Type /XObject /Subtype /Form /BBox [0 0 595 842]", " \n");
        let w = "<< /FT /Sig /Type /Annot /Subtype /Widget /T (S2) /P 3 0 R /Rect [0 0 595 842] /AP << /N 13 0 R >> >>";
        assert_eq!(with(w, &[(13, &empty)]), Change::Signatures);

        // A later signature whose byte range covers its widget and appearance.
        let (mut b, _) = signed(&[]);
        let end = b.len();
        let w = "<< /FT /Sig /Type /Annot /Subtype /Widget /T (S2) /P 3 0 R /Rect [0 0 595 842] /AP << /N 10 0 R >> /V 12 0 R >>";
        let sig = "<< /Type /Sig /Filter /Adobe.PPKLite /ByteRange [0 AAAAAAAAAA BBBBBBBBBB CCCCCCCCCC] /Contents <0000> >>";
        rev(&mut b, &[(1, catalog), (3, &page), (10, &cover), (11, w), (12, sig)], &[]);
        let b = cover_all(b);
        assert_eq!(change(&b, end), Change::Signatures);
        // ... but not one that is no field of the form (not verified).
        let (mut b, _) = signed(&[]);
        let end = b.len();
        rev(&mut b, &[(3, &page), (10, &cover), (11, w), (12, sig)], &[]);
        let b = cover_all(b);
        assert_eq!(change(&b, end), Change::Annotations);
    }

    /// Bypass: only a new cross-reference section, pointing the content at
    /// another object of the same number hidden in the signed bytes.
    #[test]
    fn a_cross_reference_section_alone() {
        let forged = stream("", FORGED);
        let (mut b, at) = signed(&[(4, &forged)]);
        assert!(shown(&b).contains("12.500,00"));
        let end = b.len();
        let prev = last_startxref(&b);
        xref(&mut b, &[(4, at[0])], prev);
        assert!(shown(&b).contains("92.500,00"), "the reader shows the shadow object");
        assert_eq!(change(&b, end), Change::Content);
        // The same, as a cross-reference stream.
        let (mut b, at) = signed(&[(4, &forged)]);
        let end = b.len();
        let prev = last_startxref(&b).unwrap();
        let me = b.len();
        let mut rows = Vec::new();
        for (ty, off) in [(1u8, at[0] as u32), (1, me as u32)] {
            rows.push(ty);
            rows.extend_from_slice(&off.to_be_bytes());
            rows.extend_from_slice(&[0, 0]);
        }
        b.extend_from_slice(
            format!("20 0 obj\n<< /Type /XRef /Size 21 /Root 1 0 R /Prev {prev} /W [1 4 2] /Index [4 1 20 1] /Length {} >>\nstream\n", rows.len())
                .as_bytes(),
        );
        b.extend_from_slice(&rows);
        b.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{me}\n%%EOF\n").as_bytes());
        assert!(shown(&b).contains("92.500,00"));
        assert_eq!(change(&b, end), Change::Content);
    }

    /// Real documents with an update that defines nothing: nothing changed,
    /// and the comparison stays quick.
    #[test]
    fn the_test_corpus_unchanged() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
        let Ok(entries) = std::fs::read_dir(&dir) else { return };
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "pdf") {
                continue;
            }
            let mut b = std::fs::read(&path).unwrap();
            let end = b.len();
            let Some(prev) = last_startxref(&b) else { continue };
            xref(&mut b, &[], Some(prev));
            let t = std::time::Instant::now();
            assert_eq!(change(&b, end), Change::Nothing, "{}", path.display());
            assert!(t.elapsed().as_secs() < 2, "{}: {:?}", path.display(), t.elapsed());
            // Every page was reached.
            let (pdf, old) = (Pdf::new(b.clone()).unwrap(), Pdf::new(b[..end].to_vec()).unwrap());
            let mut d = Diff::new(&pdf, &old, end);
            d.run();
            assert!(d.roles.len() > pdf.pages().len(), "{}", path.display());
        }
    }

    /// Bypass: comments inside `N G obj` and object stream headers, which
    /// the parser skips.
    #[test]
    fn commented_object_headers() {
        let (mut b, _) = signed(&[]);
        let end = b.len();
        let prev = last_startxref(&b);
        let at = b.len();
        b.extend_from_slice(format!("4 0 %c\nobj\n{}\nendobj\n", stream("", FORGED)).as_bytes());
        xref(&mut b, &[(4, at)], prev);
        assert!(shown(&b).contains("92.500,00"));
        assert_eq!(change(&b, end), Change::Content);

        // A page in an object stream whose header starts with a comment.
        let (mut b, _) = signed(&[]);
        let end = b.len();
        let prev = last_startxref(&b).unwrap();
        let head = "% 9\n3 0 ";
        let page = PAGE.replace("4 0 R", "31 0 R");
        let body = format!("{head}{page}");
        let objstm = 30;
        let at30 = b.len();
        b.extend_from_slice(
            format!("{objstm} 0 obj\n<< /Type /ObjStm /N 1 /First {} /Length {} >>\nstream\n{body}\nendstream\nendobj\n", head.len(), body.len()).as_bytes(),
        );
        let at31 = b.len();
        b.extend_from_slice(format!("31 0 obj\n{}\nendobj\n", stream("", FORGED)).as_bytes());
        let me = b.len();
        let mut rows = Vec::new();
        for (ty, f2, f3) in [(2u8, objstm as u32, 0u16), (1, at30 as u32, 0), (1, at31 as u32, 0), (1, me as u32, 0)] {
            rows.push(ty);
            rows.extend_from_slice(&f2.to_be_bytes());
            rows.extend_from_slice(&f3.to_be_bytes());
        }
        b.extend_from_slice(
            format!("32 0 obj\n<< /Type /XRef /Size 33 /Root 1 0 R /Prev {prev} /W [1 4 2] /Index [3 1 30 3] /Length {} >>\nstream\n", rows.len())
                .as_bytes(),
        );
        b.extend_from_slice(&rows);
        b.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{me}\n%%EOF\n").as_bytes());
        assert!(shown(&b).contains("92.500,00"), "the reader reads the page from the object stream");
        assert_eq!(change(&b, end), Change::Content);
    }

    #[test]
    fn text_strings() {
        assert_eq!(text(b"Zagreb"), "Zagreb");
        assert_eq!(text(&[0xfe, 0xff, 0x01, 0x0d, 0x00, 0x61]), "ča");
        assert_eq!(text(&[0xef, 0xbb, 0xbf, 0xc5, 0xa1]), "š");
        assert_eq!(text(&[0x93, 0x94, 0xa0]), "ﬁﬂ€");
    }

    #[test]
    fn byte_ranges() {
        let data = b"%PDF-1.7 aaaa<0aFF>bbbb";
        let (r, c) = ranges_and_contents(data, &[0, 13, 19, 4]).unwrap();
        assert_eq!(r, vec![(0, 13), (19, 4)]);
        assert_eq!(c, vec![0x0a, 0xff]);
        assert!(ranges_and_contents(data, &[0, 12, 19, 4]).is_none(), "gap must be the hex string");
        assert!(ranges_and_contents(data, &[1, 12, 19, 4]).is_none(), "must start at 0");
        assert!(ranges_and_contents(data, &[0, 13, 19, 5]).is_none(), "beyond the file");
        assert!(ranges_and_contents(data, &[0, 13, 19]).is_none());
    }
}
