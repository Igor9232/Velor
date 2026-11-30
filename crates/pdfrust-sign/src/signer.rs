//! Creating signatures: PAdES baseline B-B and B-T signatures
//! (`ETSI.CAdES.detached`, or `adbe.pkcs7.detached`), certification
//! (DocMDP) and field locking (FieldMDP), document time-stamps, validation
//! data (`/DSS`, B-LT) followed by a document time-stamp (B-LTA), and a
//! preflight that says beforehand what signing a document implies.
//!
//! The signing key is an [`Identity`]: a certificate from the Windows store
//! or a smart card ([`crate::cng`]), a PKCS #12 file ([`crate::pkcs12`]), or
//! anything else that can sign a digest. Network access (time-stamps, OCSP,
//! CRLs) goes through the caller's [`Fetch`].
//!
//! Each call appends exactly one incremental update to the unchanged input
//! (B-LT/B-LTA: one for the validation data, one for the time-stamp).

use crate::cades::{self, KeyType, SignScheme};
use crate::cms::{self, Content};
use crate::crypto::DigestAlg;
use crate::policy::{Fetch, FetchRequest};
use crate::sigfield::appearance::{self, Texts, VisibleSignature};
use crate::sigfield::{self, Doc, FieldInfo, FieldLock, Obj, SigDictSpec, Target, Update, ValidationData};
use crate::tsa::{self, TsaConfig};
use crate::x509::Cert;

/// Why a signature could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignError {
    /// The document cannot be read or written as needed.
    Document(String),
    /// Something this signer does not do (yet).
    Unsupported(String),
    /// The options do not fit the document.
    Options(String),
    /// The document's signatures do not permit it (certification, locks).
    NotPermitted(String),
    /// The certificate cannot be used.
    Certificate(String),
    /// The key (its provider, smart card or token) failed.
    Key(String),
    /// The user cancelled (PIN dialog).
    Cancelled,
    /// The password (of a PKCS #12 file) is not correct.
    WrongPassword,
    /// A request through the fetcher failed.
    Network(String),
    /// The time-stamp is refused or not acceptable.
    Timestamp(String),
    /// The signature value does not fit the reserved space.
    TooLarge { needed: usize, reserved: usize },
    Io(String),
    Internal(String),
}

impl std::fmt::Display for SignError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SignError::Document(m) => write!(f, "the document: {m}"),
            SignError::Unsupported(m) => write!(f, "not supported: {m}"),
            SignError::Options(m) => write!(f, "{m}"),
            SignError::NotPermitted(m) => write!(f, "not permitted: {m}"),
            SignError::Certificate(m) => write!(f, "the certificate: {m}"),
            SignError::Key(m) => write!(f, "the signing key: {m}"),
            SignError::Cancelled => write!(f, "cancelled"),
            SignError::WrongPassword => write!(f, "the password is not correct"),
            SignError::Network(m) => write!(f, "network: {m}"),
            SignError::Timestamp(m) => write!(f, "time-stamp: {m}"),
            SignError::TooLarge { needed, reserved } => write!(f, "the signature needs {needed} bytes, {reserved} were reserved"),
            SignError::Io(m) => write!(f, "{m}"),
            SignError::Internal(m) => write!(f, "internal error: {m}"),
        }
    }
}

impl std::error::Error for SignError {}

impl From<crate::Error> for SignError {
    fn from(e: crate::Error) -> Self {
        match e {
            crate::Error::Malformed(m) => SignError::Certificate(format!("malformed: {m}")),
            crate::Error::Unsupported(m) => SignError::Unsupported(m),
        }
    }
}

/// A signing key and its certificate.
pub trait Identity {
    /// The signer's certificate (DER).
    fn certificate(&self) -> &[u8];
    /// Further certificates to embed: intermediates (and the root).
    fn chain(&self) -> Vec<Vec<u8>>;
    /// Sign `hash`, the `digest` digest of the data to sign. RSA: the
    /// signature value; ECDSA: the DER `ECDSA-Sig-Value`.
    fn sign_hash(&self, digest: DigestAlg, hash: &[u8], scheme: SignScheme) -> Result<Vec<u8>, SignError>;
}

/// The signature format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubFilter {
    /// `ETSI.CAdES.detached`: PAdES (ETSI EN 319 142-1).
    #[default]
    CadesDetached,
    /// `adbe.pkcs7.detached` (PDF 1.x signatures; with a signing-time attribute).
    Pkcs7Detached,
}

impl SubFilter {
    pub fn name(self) -> &'static str {
        match self {
            SubFilter::CadesDetached => "ETSI.CAdES.detached",
            SubFilter::Pkcs7Detached => "adbe.pkcs7.detached",
        }
    }
}

/// What a certification signature allows afterwards (DocMDP `/P`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MdpPermission {
    /// No changes.
    NoChanges = 1,
    /// Filling in forms, instantiating templates and signing.
    FormFilling = 2,
    /// As 2, and annotations.
    Annotations = 3,
}

/// How to sign.
#[derive(Debug, Clone, PartialEq)]
pub struct SignOptions {
    /// The signature field: an existing empty signature field of this
    /// (fully qualified) name, or a new field with this name. Default: a
    /// new field "Signature1" (or the next free number).
    pub field: Option<String>,
    pub sub_filter: SubFilter,
    /// SHA-256 (default), SHA-384 or SHA-512.
    pub digest: DigestAlg,
    /// RSASSA-PSS instead of PKCS #1 v1.5 for RSA keys.
    pub rsa_pss: bool,
    /// `/Name`, `/Reason`, `/Location`, `/ContactInfo`.
    pub name: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub contact_info: Option<String>,
    /// The claimed signing time for `/M` (UTC seconds); default: now.
    pub signing_time: Option<i64>,
    /// A visible signature; `None`: invisible (zero rectangle on the first page).
    pub visible: Option<VisibleSignature>,
    /// A signature time-stamp (PAdES B-T).
    pub timestamp: Option<TsaConfig>,
    /// A certification signature with these permissions (DocMDP); only as
    /// the document's first signature.
    pub certify: Option<MdpPermission>,
    /// Lock fields after signing (FieldMDP; a new field gets `/Lock`).
    pub lock: Option<FieldLock>,
    /// Bytes to reserve for the signature value instead of the estimate.
    pub reserve: Option<usize>,
    /// `/Prop_Build /App /Name`.
    pub app_name: Option<String>,
    /// The password of an encrypted document (user or owner; `None`: the
    /// empty one, enough for documents with only an owner password). The
    /// new objects are encrypted with the document's key (standard
    /// security handler: RC4, AES-128, AES-256), the signature value is not.
    pub password: Option<String>,
}

impl Default for SignOptions {
    fn default() -> Self {
        SignOptions {
            field: None,
            sub_filter: SubFilter::CadesDetached,
            digest: DigestAlg::Sha256,
            rsa_pss: false,
            name: None,
            reason: None,
            location: None,
            contact_info: None,
            signing_time: None,
            visible: None,
            timestamp: None,
            certify: None,
            lock: None,
            reserve: None,
            app_name: Some("Velor".into()),
            password: None,
        }
    }
}

/// `pdf` opened for signing with `opts`'s password: an encrypted document
/// must open with it, and its permissions must allow filling in forms
/// (signing is form filling: bit 6, or bit 9 from revision 3 on).
fn open_for_signing(pdf: &[u8], opts: &SignOptions) -> Result<Doc, SignError> {
    open_protected(pdf, opts.password.as_deref())
}

/// [`open_for_signing`] with a password: also for document time-stamps and
/// validation data (an update that signs or adds to the signatures).
fn open_protected(pdf: &[u8], password: Option<&str>) -> Result<Doc, SignError> {
    let doc = Doc::open_with_password(pdf, password.unwrap_or("").as_bytes())?;
    if doc.trailer.encrypted {
        let Some(sec) = &doc.security else { return Err(SignError::Unsupported("signing documents with this encryption".into())) };
        if !sec.allows_form_filling() {
            return Err(SignError::NotPermitted("the document's permissions do not allow signing (filling in forms); its owner password does".into()));
        }
    }
    Ok(doc)
}

/// Bytes reserved for a signature time-stamp token (with its chain).
const TIMESTAMP_RESERVE: usize = 10_000;

/// `n` random bytes from the system's generator.
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    #[cfg(windows)]
    crate::cng::random(&mut b);
    #[cfg(not(windows))]
    {
        use std::io::Read as _;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = f.read_exact(&mut b);
        }
    }
    b
}

pub(crate) fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A PDF date with the offset of the computer's time zone.
pub fn pdf_date(unix: i64) -> String {
    let off = crate::time::local_offset(unix);
    let (y, mo, d, h, mi, s) = crate::time::to_civil(unix + off);
    if off == 0 {
        return format!("D:{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}Z");
    }
    let sign = if off < 0 { '-' } else { '+' };
    let o = off.abs();
    format!("D:{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}{sign}{:02}'{:02}'", o / 3600, o % 3600 / 60)
}

/// The date as a visible signature shows it by default.
fn display_date(unix: i64) -> String {
    let off = crate::time::local_offset(unix);
    let (y, mo, d, h, mi, s) = crate::time::to_civil(unix + off);
    let sign = if off < 0 { '-' } else { '+' };
    let o = off.abs();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} {sign}{:02}:{:02}", o / 3600, o % 3600 / 60)
}

fn check_digest(d: DigestAlg) -> Result<(), SignError> {
    match d {
        DigestAlg::Sha256 | DigestAlg::Sha384 | DigestAlg::Sha512 => Ok(()),
        other => Err(SignError::Options(format!("{} is not accepted for new signatures", other.name()))),
    }
}

// ------------------------------------------------------------ existing signatures

/// What the document's existing signatures say about further changes.
#[derive(Debug, Clone, Default)]
struct Existing {
    signatures: usize,
    doc_timestamps: usize,
    /// DocMDP `/P` of a certification signature.
    docmdp: Option<u8>,
    /// FieldMDP locks of signatures that are applied.
    locks: Vec<FieldLock>,
    usage_rights: bool,
}

fn transform_params(doc: &Doc, sig: &sigfield::Dict, out: &mut Existing) {
    let Some(Obj::Array(refs)) = sig.get("Reference").and_then(|r| doc.resolve(r)) else { return };
    for r in refs {
        let Some(Obj::Dict(r)) = doc.resolve(&r) else { continue };
        let params = match r.get("TransformParams").and_then(|p| doc.resolve(p)) {
            Some(Obj::Dict(p)) => p,
            _ => sigfield::Dict::new(),
        };
        let p = params.get("P").and_then(|p| doc.resolve(p)).and_then(|p| p.as_f64()).map(|v| v as u8);
        match r.name("TransformMethod") {
            Some(b"DocMDP") => {
                let p = p.filter(|p| (1..=3).contains(p)).unwrap_or(2);
                out.docmdp = Some(out.docmdp.map_or(p, |q| q.min(p)));
            }
            Some(b"FieldMDP") => {
                if let Some((lock, p)) = sigfield::read_lock(doc, &params) {
                    out.locks.push(lock);
                    if let Some(p) = p {
                        out.docmdp = Some(out.docmdp.map_or(p, |q| q.min(p)));
                    }
                }
            }
            _ => {}
        }
    }
}

fn existing(doc: &Doc, fields: &[FieldInfo]) -> Existing {
    let mut e = Existing::default();
    for f in fields.iter().filter(|f| f.is_signature()) {
        let Some(Obj::Dict(v)) = f.value.as_ref().and_then(|v| doc.resolve(v)) else { continue };
        if v.name("Type") == Some(b"DocTimeStamp") || v.name("SubFilter") == Some(b"ETSI.RFC3161") {
            e.doc_timestamps += 1;
        } else {
            e.signatures += 1;
        }
        transform_params(doc, &v, &mut e);
    }
    if let Ok(c) = doc.catalog() {
        if let Some(Obj::Dict(perms)) = c.get("Perms").and_then(|p| doc.resolve(p)) {
            if let Some(Obj::Dict(sig)) = perms.get("DocMDP").and_then(|p| doc.resolve(p)) {
                transform_params(doc, &sig, &mut e);
            }
            e.usage_rights = perms.get("UR3").is_some() || perms.get("UR").is_some();
        }
    }
    e
}

fn locked_by(locks: &[FieldLock], name: &str) -> bool {
    locks.iter().any(|l| match l {
        FieldLock::All => true,
        FieldLock::Include(v) => v.iter().any(|n| n == name),
        FieldLock::Exclude(v) => !v.iter().any(|n| n == name),
    })
}

/// The first free "Signature<n>".
fn default_field_name(fields: &[FieldInfo]) -> String {
    (1..).map(|i| format!("Signature{i}")).find(|n| !fields.iter().any(|f| &f.name == n)).unwrap_or_else(|| "Signature".into())
}

/// Resolve where the signature goes.
fn target(doc: &Doc, fields: &[FieldInfo], field: Option<&str>, visible: Option<&VisibleSignature>, lock: Option<&FieldLock>) -> Result<Target, SignError> {
    if let Some(name) = field {
        if let Some(f) = fields.iter().find(|f| f.name == name) {
            if !f.is_signature() {
                return Err(SignError::Options(format!("the field {name} is not a signature field")));
            }
            if f.value.is_some() {
                return Err(SignError::Options(format!("the field {name} is already signed")));
            }
            return Ok(Target::Existing(f.clone()));
        }
        if name.contains('.') {
            return Err(SignError::Options(format!("a new field cannot be named {name} (a name with '.')")));
        }
    }
    let name = match field {
        Some(n) if !n.trim().is_empty() => sigfield::unique_name(doc, n),
        _ => default_field_name(fields),
    };
    let (page, rect) = match visible {
        Some(v) => {
            let r = v.rect;
            let r = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
            (v.page, r)
        }
        None => (0, [0.0; 4]),
    };
    if page >= doc.pages.len() {
        return Err(SignError::Options(format!("the document has no page {}", page + 1)));
    }
    Ok(Target::New { name, page, rect, lock: lock.cloned() })
}

// ------------------------------------------------------------ signing

/// Sign `pdf` (the whole file) as `opts` say. Returns the signed file: the
/// input unchanged, followed by one incremental update.
///
/// `fetch` is needed only for a time-stamp. The identity is asked to sign
/// once, or a second time in the rare case the signature value does not fit
/// the space reserved from the estimate (a smart card may then ask for its
/// PIN again).
pub fn sign(pdf: &[u8], identity: &dyn Identity, opts: &SignOptions, fetch: Option<&dyn Fetch>) -> Result<Vec<u8>, SignError> {
    sign_with_report(pdf, identity, opts, fetch).map(|r| r.signed)
}

/// What [`sign_with_report`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignReport {
    /// The signed file (the input followed by one incremental update).
    pub signed: Vec<u8>,
    /// The fully qualified name of the signature field that was created or
    /// filled: the name [`make_ltv`] and [`add_validation_data`] take to
    /// address this signature only.
    pub field: String,
}

/// [`sign`], also naming the signature field that holds the signature.
pub fn sign_with_report(pdf: &[u8], identity: &dyn Identity, opts: &SignOptions, fetch: Option<&dyn Fetch>) -> Result<SignReport, SignError> {
    check_digest(opts.digest)?;
    let doc = open_for_signing(pdf, opts)?;
    let fields = doc.fields();
    let ex = existing(&doc, &fields);
    if opts.certify.is_some() && ex.signatures > 0 {
        return Err(SignError::NotPermitted("a certification signature must be the document's first signature".into()));
    }
    if ex.docmdp == Some(1) {
        return Err(SignError::NotPermitted("the document is certified with no changes allowed".into()));
    }
    if opts.timestamp.is_some() && fetch.is_none() {
        return Err(SignError::Options("a time-stamp needs network access (no fetcher given)".into()));
    }
    let cert = identity.certificate().to_vec();
    let parsed = Cert::parse(&cert).map_err(|e| SignError::Certificate(e.to_string()))?;
    if !parsed.may_sign() {
        return Err(SignError::Certificate("its key usage does not allow signatures".into()));
    }
    let key = KeyType::of_cert(&cert)?;
    let scheme = SignScheme::for_key(key, opts.rsa_pss);
    let chain: Vec<Vec<u8>> = identity.chain().into_iter().filter(|c| *c != cert).collect();
    let info = parsed.info();
    let time = opts.signing_time.unwrap_or_else(now);

    let mut capacity = opts.reserve.unwrap_or_else(|| {
        cades::estimate(&cert, &chain, key) + if opts.timestamp.is_some() { TIMESTAMP_RESERVE } else { 0 } + 512
    });
    let tgt_field = opts.field.as_deref();
    for attempt in 0..2 {
        let target = target(&doc, &fields, tgt_field, opts.visible.as_ref(), opts.lock.as_ref())?;
        let mut references = Vec::new();
        if let Some(p) = opts.certify {
            references.push(sigfield::docmdp_reference(p as u8));
        }
        let field_name = match &target {
            Target::Existing(f) => {
                if locked_by(&ex.locks, &f.name) {
                    return Err(SignError::NotPermitted(format!("the field {} is locked by an earlier signature", f.name)));
                }
                f.name.clone()
            }
            Target::New { name, .. } => name.clone(),
        };
        // An existing field's /Lock is honoured; else the requested lock.
        let lock = match &target {
            Target::Existing(f) => f.lock.as_ref().and_then(|l| sigfield::read_lock(&doc, l)).map(|(l, p)| (l, p)).or_else(|| opts.lock.clone().map(|l| (l, None))),
            Target::New { .. } => opts.lock.clone().map(|l| (l, None)),
        };
        if let Some((l, p)) = &lock {
            references.push(sigfield::fieldmdp_reference(l, *p));
        }
        let spec = SigDictSpec {
            doc_timestamp: false,
            sub_filter: opts.sub_filter.name().into(),
            m: Some(pdf_date(time)),
            name: opts.name.clone().or_else(|| Some(info.subject.display())),
            reason: opts.reason.clone(),
            location: opts.location.clone(),
            contact: opts.contact_info.clone(),
            references,
            capacity,
            app: opts.app_name.clone(),
        };
        let mut upd = Update::new(&doc);
        let texts = Texts {
            name: opts.visible.as_ref().and_then(|v| v.name.clone()).unwrap_or_else(|| info.subject.display()),
            date: opts.visible.as_ref().and_then(|v| v.date_text.clone()).unwrap_or_else(|| display_date(time)),
            reason: opts.reason.clone(),
            location: opts.location.clone(),
        };
        let vis = opts.visible.clone().unwrap_or_default();
        let wants_ap = opts.visible.is_some();
        let placed = sigfield::place(&doc, &mut upd, target, &spec, &mut |upd, rect, page| {
            if !wants_ap {
                return Ok(None);
            }
            appearance::build(upd, rect, page, &vis, &texts).map(Some)
        })?;
        if opts.certify.is_some() {
            sigfield::set_docmdp(&doc, &mut upd, placed.sig)?;
        }
        if opts.sub_filter == SubFilter::CadesDetached {
            sigfield::declare_esic(&doc, &mut upd)?;
        }
        let prepared = sigfield::prepare(pdf, &doc.trailer, &upd, placed.sig)?;

        // The CMS signature over the byte ranges.
        let message_digest = opts.digest.digest(&prepared.signed());
        let signing_time = (opts.sub_filter == SubFilter::Pkcs7Detached).then_some(time);
        let attrs = cades::signed_attributes(&message_digest, &cert, opts.digest, signing_time)?;
        let hash = opts.digest.digest(&[&attrs]);
        let signature = identity.sign_hash(opts.digest, &hash, scheme)?;
        let token = match (&opts.timestamp, fetch) {
            (Some(cfg), Some(f)) => Some(tsa::timestamp(f, cfg, &signature)?),
            _ => None,
        };
        let der = cades::signed_data(&cades::Parts {
            cert: &cert,
            chain: &chain,
            digest: opts.digest,
            scheme,
            signed_attrs: &attrs,
            signature: &signature,
            timestamp_token: token.as_ref().map(|t| t.der.as_slice()),
        })?;
        self_check(&der, &prepared.signed())?;
        match prepared.embed(&der) {
            Ok(out) => return Ok(SignReport { signed: out, field: field_name }),
            Err(SignError::TooLarge { needed, .. }) if attempt == 0 => capacity = needed + 1024,
            Err(e) => return Err(e),
        }
    }
    Err(SignError::Internal("the signature does not fit".into()))
}

/// The signature just made must verify (a key that does not belong to the
/// certificate, a provider that pads differently).
fn self_check(der: &[u8], parts: &[&[u8]; 2]) -> Result<(), SignError> {
    let sd = cms::parse(der).map_err(|e| SignError::Internal(e.to_string()))?;
    let digest = |alg: DigestAlg| alg.digest(parts);
    let v = cms::verify(&sd, Content::Detached(&digest));
    if v.integrity.is_valid() {
        Ok(())
    } else {
        Err(SignError::Key(format!("the signature made with the key does not verify with its certificate ({:?})", v.integrity)))
    }
}

/// [`sign`] a file: `output` is written through a temporary file next to
/// it and renamed into place (it may be `input`).
pub fn sign_file(input: &std::path::Path, output: &std::path::Path, identity: &dyn Identity, opts: &SignOptions, fetch: Option<&dyn Fetch>) -> Result<(), SignError> {
    let data = std::fs::read(input).map_err(|e| SignError::Io(format!("{}: {e}", input.display())))?;
    let signed = sign(&data, identity, opts, fetch)?;
    write_atomic(output, &signed)
}

/// [`sign_file`], returning the name of the signature field that holds the
/// signature (see [`SignReport::field`]).
pub fn sign_file_with_report(input: &std::path::Path, output: &std::path::Path, identity: &dyn Identity, opts: &SignOptions, fetch: Option<&dyn Fetch>) -> Result<String, SignError> {
    let data = std::fs::read(input).map_err(|e| SignError::Io(format!("{}: {e}", input.display())))?;
    let r = sign_with_report(&data, identity, opts, fetch)?;
    write_atomic(output, &r.signed)?;
    Ok(r.field)
}

fn write_atomic(output: &std::path::Path, data: &[u8]) -> Result<(), SignError> {
    use std::io::Write as _;
    let name = output.file_name().map_or_else(|| "document.pdf".into(), |n| n.to_string_lossy().into_owned());
    let tmp = output.with_file_name(format!(".{name}.{}-{:x}.pdfrust-signing", std::process::id(), now()));
    let io = |e: std::io::Error| SignError::Io(format!("{}: {e}", output.display()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(io)?;
    let r = f.write_all(data).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    std::fs::rename(&tmp, output).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(e)
    })
}

// ------------------------------------------------------------ document time-stamps

/// Add a document time-stamp (`/Type /DocTimeStamp`, `ETSI.RFC3161`) in a
/// new invisible field (or the empty signature field `field`).
///
/// An encrypted document opens with the empty password (enough when it has
/// only an owner password); see [`timestamp_document_with_password`].
pub fn timestamp_document(pdf: &[u8], cfg: &TsaConfig, fetch: &dyn Fetch, field: Option<&str>) -> Result<Vec<u8>, SignError> {
    timestamp_document_with_password(pdf, cfg, fetch, field, None)
}

/// [`timestamp_document`] for an encrypted document opened with `password`
/// (user or owner; its permissions must allow filling in forms, as for
/// signing): the update's strings and streams are encrypted with the
/// document's key, the time-stamp token (`/Contents`) is not.
pub fn timestamp_document_with_password(pdf: &[u8], cfg: &TsaConfig, fetch: &dyn Fetch, field: Option<&str>, password: Option<&str>) -> Result<Vec<u8>, SignError> {
    check_digest(cfg.digest)?;
    let doc = open_protected(pdf, password)?;
    let fields = doc.fields();
    let mut capacity = 12_000;
    for attempt in 0..2 {
        let target = target(&doc, &fields, field, None, None)?;
        let spec = SigDictSpec { doc_timestamp: true, sub_filter: "ETSI.RFC3161".into(), capacity, ..Default::default() };
        let mut upd = Update::new(&doc);
        let placed = sigfield::place(&doc, &mut upd, target, &spec, &mut |_, _, _| Ok(None))?;
        sigfield::declare_esic(&doc, &mut upd)?;
        let prepared = sigfield::prepare(pdf, &doc.trailer, &upd, placed.sig)?;
        let data = prepared.signed().concat();
        let token = tsa::timestamp(fetch, cfg, &data)?;
        match prepared.embed(&token.der) {
            Ok(out) => return Ok(out),
            Err(SignError::TooLarge { needed, .. }) if attempt == 0 => capacity = needed + 1024,
            Err(e) => return Err(e),
        }
    }
    Err(SignError::Internal("the time-stamp does not fit".into()))
}

// ------------------------------------------------------------ validation data (B-LT, B-LTA)

/// The contents (whole `/Contents` value) and CMS certificates of every
/// signature and document time-stamp, by field name.
fn signature_values(doc: &Doc) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for f in doc.fields().into_iter().filter(|f| f.is_signature()) {
        let Some(Obj::Dict(v)) = f.value.as_ref().and_then(|v| doc.resolve(v)) else { continue };
        if let Some(Obj::Str(c)) = v.get("Contents").and_then(|c| doc.resolve(c)) {
            out.push((f.name, c));
        }
    }
    out
}

/// Add validation data: `all` to the document-wide lists, and for each
/// `(field, data)` a `/VRI` entry for that field's signature. One
/// incremental update.
///
/// An encrypted document opens with the empty password; see
/// [`add_validation_data_with_password`].
pub fn add_validation_data(pdf: &[u8], all: &ValidationData, per_signature: &[(String, ValidationData)]) -> Result<Vec<u8>, SignError> {
    add_validation_data_with_password(pdf, all, per_signature, None)
}

/// [`add_validation_data`] for an encrypted document opened with
/// `password` (user or owner; permissions as for signing): the `/DSS`
/// streams and strings are encrypted with the document's key.
pub fn add_validation_data_with_password(pdf: &[u8], all: &ValidationData, per_signature: &[(String, ValidationData)], password: Option<&str>) -> Result<Vec<u8>, SignError> {
    let doc = open_protected(pdf, password)?;
    let values = signature_values(&doc);
    let mut vri = Vec::new();
    let mut merged = all.clone();
    for (field, data) in per_signature {
        let (_, contents) = values.iter().find(|(n, _)| n == field).ok_or_else(|| SignError::Options(format!("no signature in the field {field}")))?;
        vri.push((contents.clone(), data.clone()));
        for (into, from) in [(&mut merged.certs, &data.certs), (&mut merged.ocsps, &data.ocsps), (&mut merged.crls, &data.crls)] {
            for d in from {
                if !into.contains(d) {
                    into.push(d.clone());
                }
            }
        }
    }
    let mut upd = Update::new(&doc);
    sigfield::add_dss(&doc, &mut upd, &merged, &vri)?;
    sigfield::declare_esic(&doc, &mut upd)?;
    let (bytes, _) = sigfield::write_update(pdf, &doc.trailer, &upd);
    let mut out = pdf.to_vec();
    out.extend_from_slice(&bytes);
    Ok(out)
}

fn self_signed(c: &Cert<'_>) -> bool {
    c.issuer == c.subject
}

/// The digest strength `revocation.rs` requires of revocation data.
const MIN_DIGEST_BITS: usize = 224;

/// Check an OCSPResponse for `cert` (issued by `issuer`) with the
/// verifier's parser: its signature verifies with the issuer or with a
/// responder certificate the issuer signed, and the certificate's status is
/// good. Returns the certificates the response carries.
pub fn check_ocsp_response(resp: &[u8], cert: &[u8], issuer: &[u8]) -> Result<Vec<Vec<u8>>, SignError> {
    let bad = |m: &str| SignError::Network(format!("the OCSP response cannot be used ({m})"));
    let o = crate::revocation::Ocsp::parse(resp).map_err(|e| bad(&e.to_string()))?;
    if let Some(u) = &o.unusable {
        return Err(bad(u));
    }
    let c = Cert::parse(cert)?;
    let ca = Cert::parse(issuer)?;
    let verified = o.verify(&ca, MIN_DIGEST_BITS).is_ok()
        || o.certs.iter().any(|r| Cert::parse(r).is_ok_and(|r| crate::revocation::signed_by(&r, &ca) && o.verify(&r, MIN_DIGEST_BITS).is_ok()));
    if !verified {
        return Err(bad("its signature does not verify"));
    }
    let single = o.single_for(&c, &ca).ok_or_else(|| bad("no status for the certificate"))?;
    if let Some(u) = &single.unusable {
        return Err(bad(u));
    }
    match single.status {
        crate::revocation::SingleStatus::Good => Ok(o.certs.clone()),
        crate::revocation::SingleStatus::Revoked { .. } => Err(SignError::Certificate("the certificate is revoked".into())),
        crate::revocation::SingleStatus::Unknown => Err(bad("the responder does not know the certificate")),
    }
}

/// Check a CRL for `cert` (issued by `issuer`) with the verifier's parser:
/// it covers the certificate, its signature verifies, the certificate is
/// not listed.
pub fn check_crl(crl: &[u8], cert: &[u8], issuer: &[u8]) -> Result<(), SignError> {
    use crate::revocation::CrlVerdict;
    let bad = |m: &str| SignError::Network(format!("the CRL cannot be used ({m})"));
    let l = crate::revocation::Crl::parse(crl).map_err(|e| bad(&e.to_string()))?;
    let c = Cert::parse(cert)?;
    let ca = Cert::parse(issuer)?;
    match crate::revocation::crl_verdict(&l, &c, &ca, &[issuer.to_vec()], MIN_DIGEST_BITS) {
        CrlVerdict::NotListed { partial: false } => Ok(()),
        CrlVerdict::NotListed { partial: true } => Err(bad("it covers only some revocation reasons")),
        CrlVerdict::Listed { .. } => Err(SignError::Certificate("the certificate is revoked (listed in its CRL)".into())),
        CrlVerdict::NotApplicable => Err(bad("it is not about this certificate")),
        CrlVerdict::Unusable(m) => Err(bad(&m)),
    }
}

fn http_get(fetch: &dyn Fetch, url: &str) -> Result<Vec<u8>, String> {
    fetch.fetch(&FetchRequest { url, body: None, content_type: None, max_len: 32 << 20, timeout: std::time::Duration::from_secs(30) })
}

fn http_post(fetch: &dyn Fetch, url: &str, content_type: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    fetch.fetch(&FetchRequest { url, body: Some(body), content_type: Some(content_type), max_len: 1 << 20, timeout: std::time::Duration::from_secs(30) })
}
/// A certificate from DER or PEM bytes.
fn der_or_pem(b: &[u8]) -> Vec<u8> {
    let s = String::from_utf8_lossy(b);
    if let Some(start) = s.find("-----BEGIN") {
        let body: String = s[start..].lines().skip(1).take_while(|l| !l.starts_with("-----END")).collect();
        if let Some(d) = base64_decode(body.trim()) {
            return d;
        }
    }
    b.to_vec()
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Revocation data for the certificates of one signature (or time-stamp):
/// for each certificate below a self-signed root, an OCSP response from its
/// responder, else its CRL. Issuers missing from `certs` are fetched from
/// the authority-information-access URL. Errors name the first
/// certificate whose status cannot be established.
pub fn collect_validation_data(signer: &[u8], certs: &[Vec<u8>], fetch: &dyn Fetch) -> Result<ValidationData, SignError> {
    let mut pool: Vec<Vec<u8>> = certs.to_vec();
    if !pool.iter().any(|c| c.as_slice() == signer) {
        pool.insert(0, signer.to_vec());
    }
    let mut data = ValidationData::default();
    let mut queue = vec![signer.to_vec()];
    let mut done: Vec<Vec<u8>> = Vec::new();
    while let Some(cert) = queue.pop() {
        if done.contains(&cert) || done.len() > 16 {
            continue;
        }
        done.push(cert.clone());
        if !data.certs.contains(&cert) {
            data.certs.push(cert.clone());
        }
        let c = Cert::parse(&cert)?;
        if self_signed(&c) {
            continue;
        }
        let mut issuer = pool.iter().find(|i| Cert::parse(i).is_ok_and(|i| i.subject == c.issuer)).cloned();
        if issuer.is_none() {
            for url in c.ca_issuer_urls.iter().filter(|u| crate::policy::fetchable(u)) {
                if let Ok(body) = http_get(fetch, url) {
                    let d = der_or_pem(&body);
                    if Cert::parse(&d).is_ok_and(|i| i.subject == c.issuer) {
                        pool.push(d.clone());
                        issuer = Some(d);
                        break;
                    }
                }
            }
        }
        let issuer = issuer.ok_or_else(|| SignError::Certificate(format!("the issuer of {} is not available", c.info().subject.display())))?;
        queue.push(issuer.clone());
        // OCSP first, then the CRL.
        let mut got = false;
        let mut last = String::new();
        let ca = Cert::parse(&issuer)?;
        for url in c.ocsp_urls.iter().filter(|u| crate::policy::fetchable(u)) {
            let Some(req) = crate::revocation::ocsp_request(&c, &ca) else { continue };
            match http_post(fetch, url, "application/ocsp-request", &req) {
                Ok(body) => match check_ocsp_response(&body, &cert, &issuer) {
                    Ok(responders) => {
                        data.ocsps.push(body);
                        for r in responders {
                            if !data.certs.contains(&r) {
                                data.certs.push(r);
                            }
                        }
                        got = true;
                        break;
                    }
                    Err(e @ SignError::Certificate(_)) => return Err(e),
                    Err(e) => last = e.to_string(),
                },
                Err(e) => last = format!("OCSP: {e}"),
            }
        }
        if !got {
            for url in c.crl_dps.iter().flat_map(|d| d.urls.iter()).filter(|u| crate::policy::fetchable(u)) {
                match http_get(fetch, url) {
                    Ok(body) => {
                        let crl = der_or_pem(&body);
                        match check_crl(&crl, &cert, &issuer) {
                            Ok(()) => {
                                if !data.crls.contains(&crl) {
                                    data.crls.push(crl);
                                }
                                got = true;
                                break;
                            }
                            Err(e @ SignError::Certificate(_)) => return Err(e),
                            Err(e) => last = e.to_string(),
                        }
                    }
                    Err(e) => last = format!("CRL: {e}"),
                }
            }
        }
        if !got {
            let why = if last.is_empty() { "it names no OCSP responder or CRL".to_owned() } else { last };
            return Err(SignError::Network(format!("the revocation status of {} cannot be established: {why}", c.info().subject.display())));
        }
    }
    Ok(data)
}

/// The certificates of the signature in `field` (signer first) and of its
/// signature time-stamp's authority, if any.
fn signature_certs(doc: &Doc, field: &str) -> Result<Vec<(Vec<u8>, Vec<Vec<u8>>)>, SignError> {
    let (_, contents) = signature_values(doc).into_iter().find(|(n, _)| n == field).ok_or_else(|| SignError::Options(format!("no signature in the field {field}")))?;
    let sd = cms::parse(&contents).map_err(|e| SignError::Document(format!("the signature in {field} cannot be read ({e})")))?;
    let certs: Vec<Vec<u8>> = sd.certs.iter().map(|c| c.to_vec()).collect();
    let mut out = Vec::new();
    let signer = sd.signers.first().and_then(|si| {
        let parsed: Vec<_> = sd.certs.iter().filter_map(|c| Cert::parse(c).ok()).collect();
        parsed
            .into_iter()
            .find(|c| match &si.sid {
                cms::Sid::IssuerSerial { issuer, serial } => c.issuer == *issuer && strip0(c.serial) == strip0(serial),
                cms::Sid::KeyId(k) => c.subject_key_id == Some(*k),
            })
            .map(|c| c.raw.to_vec())
    });
    let signer = signer.ok_or_else(|| SignError::Document(format!("the signer's certificate is not in the signature in {field}")))?;
    out.push((signer, certs));
    // A signature time-stamp's authority.
    if let Some(u) = sd.signers.first().and_then(|si| si.unsigned_attrs) {
        for (o, v) in cms::attributes(&u) {
            if o == cms::OID_TIMESTAMP_TOKEN {
                if let Ok(ts) = cms::parse(v.raw) {
                    let tcerts: Vec<Vec<u8>> = ts.certs.iter().map(|c| c.to_vec()).collect();
                    let v = cms::verify(&ts, Content::Encapsulated);
                    if let Some(i) = v.signer_index {
                        out.push((tcerts[i].clone(), tcerts.clone()));
                    }
                }
            }
        }
    }
    // A document time-stamp is its own token.
    if sd.econtent_type == cms::OID_TST_INFO {
        out.truncate(1);
    }
    Ok(out)
}

fn strip0(b: &[u8]) -> &[u8] {
    let i = b.iter().position(|&x| x != 0).unwrap_or(b.len());
    &b[i..]
}

/// PAdES B-LT: fetch the validation data of the signatures in `fields`
/// (all signatures and document time-stamps when empty) and add it as
/// `/DSS` with `/VRI` entries. With `lta`, then a document time-stamp
/// (B-LTA). Two incremental updates (one without `lta`).
pub fn make_ltv(pdf: &[u8], fields: &[String], fetch: &dyn Fetch, lta: Option<&TsaConfig>) -> Result<Vec<u8>, SignError> {
    make_ltv_with_password(pdf, fields, fetch, lta, None)
}

/// [`make_ltv`] for an encrypted document opened with `password` (see
/// [`add_validation_data_with_password`], [`timestamp_document_with_password`]).
pub fn make_ltv_with_password(pdf: &[u8], fields: &[String], fetch: &dyn Fetch, lta: Option<&TsaConfig>, password: Option<&str>) -> Result<Vec<u8>, SignError> {
    let doc = open_protected(pdf, password)?;
    let names: Vec<String> = if fields.is_empty() { signature_values(&doc).into_iter().map(|(n, _)| n).collect() } else { fields.to_vec() };
    if names.is_empty() {
        return Err(SignError::Options("the document has no signatures".into()));
    }
    let mut per = Vec::new();
    for name in &names {
        let mut data = ValidationData::default();
        for (signer, certs) in signature_certs(&doc, name)? {
            let d = collect_validation_data(&signer, &certs, fetch)?;
            for (into, from) in [(&mut data.certs, d.certs), (&mut data.ocsps, d.ocsps), (&mut data.crls, d.crls)] {
                for x in from {
                    if !into.contains(&x) {
                        into.push(x);
                    }
                }
            }
        }
        per.push((name.clone(), data));
    }
    let with_dss = add_validation_data_with_password(pdf, &ValidationData::default(), &per, password)?;
    match lta {
        Some(cfg) => timestamp_document_with_password(&with_dss, cfg, fetch, None, password),
        None => Ok(with_dss),
    }
}

// ------------------------------------------------------------ preflight

/// An empty signature field of the document.
#[derive(Debug, Clone, PartialEq)]
pub struct EmptyField {
    pub name: String,
    /// Page index of its widget.
    pub page: Option<usize>,
    /// Its rectangle (zero: invisible).
    pub rect: [f64; 4],
    /// Its `/Lock` (what signing it will lock).
    pub lock: Option<FieldLock>,
    /// Locked by an earlier signature (FieldMDP): signing it would break that signature.
    pub locked: bool,
}

/// What signing a document implies, before it is signed.
#[derive(Debug, Clone, PartialEq)]
pub struct Preflight {
    /// Signing with these options is possible.
    pub can_sign: bool,
    /// Why not (empty when `can_sign`).
    pub blockers: Vec<String>,
    /// What the user should know (signing is still possible).
    pub warnings: Vec<String>,
    pub encrypted: bool,
    /// Signatures (not counting document time-stamps) already applied.
    pub signatures: usize,
    pub doc_timestamps: usize,
    /// DocMDP `/P` of the document's certification (or a FieldMDP lock's `/P`).
    pub certification: Option<u8>,
    pub empty_fields: Vec<EmptyField>,
    /// The signature goes into this existing field (else a new one).
    pub existing_field: Option<String>,
    /// Bytes the signature value will reserve.
    pub placeholder: usize,
    /// The update gets a cross-reference stream (else a table).
    pub xref_stream: bool,
    pub pdf_version: (u8, u8),
    /// The document carries usage rights (`/Perms /UR3`), which some
    /// viewers drop after any change.
    pub usage_rights: bool,
    pub pages: usize,
}

/// Where a signature field's widget is (for a reader to go to it).
#[derive(Debug, Clone, PartialEq)]
pub struct FieldLocation {
    /// Fully qualified name.
    pub name: String,
    /// Page index of its first widget.
    pub page: Option<usize>,
    /// The widget's rectangle in default user space (zero: invisible).
    pub rect: [f64; 4],
    /// The field holds a signature (or document time-stamp).
    pub signed: bool,
}

/// Every signature field of `pdf` with the place of its first widget.
pub fn signature_field_locations(pdf: &[u8]) -> Vec<FieldLocation> {
    let Ok(doc) = Doc::open(pdf) else { return Vec::new() };
    doc.fields()
        .into_iter()
        .filter(|f| f.is_signature())
        .map(|f| FieldLocation {
            page: f.widgets.first().and_then(|w| doc.page_of(*w)),
            rect: f.widgets.first().and_then(|w| doc.rect_of(*w)).unwrap_or([0.0; 4]),
            signed: f.value.is_some(),
            name: f.name,
        })
        .collect()
}

/// What signing `pdf` with `opts` (and `identity`, if known) implies.
pub fn preflight(pdf: &[u8], identity: Option<&dyn Identity>, opts: &SignOptions) -> Preflight {
    let mut p = Preflight {
        can_sign: false,
        blockers: Vec::new(),
        warnings: Vec::new(),
        encrypted: false,
        signatures: 0,
        doc_timestamps: 0,
        certification: None,
        empty_fields: Vec::new(),
        existing_field: None,
        placeholder: 0,
        xref_stream: false,
        pdf_version: (1, 4),
        usage_rights: false,
        pages: 0,
    };
    p.encrypted = sigfield::read_trailer(pdf).is_ok_and(|t| t.encrypted);
    let doc = match open_for_signing(pdf, opts) {
        Ok(d) => d,
        Err(e) => {
            p.blockers.push(e.to_string());
            return p;
        }
    };
    p.encrypted = doc.trailer.encrypted;
    p.xref_stream = doc.trailer.stream;
    p.pdf_version = doc.version();
    p.pages = doc.pages.len();
    let fields = doc.fields();
    let ex = existing(&doc, &fields);
    p.signatures = ex.signatures;
    p.doc_timestamps = ex.doc_timestamps;
    p.certification = ex.docmdp;
    p.usage_rights = ex.usage_rights;
    for f in fields.iter().filter(|f| f.is_signature() && f.value.is_none()) {
        p.empty_fields.push(EmptyField {
            name: f.name.clone(),
            page: f.widgets.first().and_then(|w| doc.page_of(*w)),
            rect: f.widgets.first().and_then(|w| doc.rect_of(*w)).unwrap_or([0.0; 4]),
            lock: f.lock.as_ref().and_then(|l| sigfield::read_lock(&doc, l)).map(|(l, _)| l),
            locked: locked_by(&ex.locks, &f.name),
        });
    }
    match ex.docmdp {
        Some(1) => p.blockers.push("the document is certified with no changes allowed: a new signature would invalidate the certification".into()),
        Some(2) => p.warnings.push("the document is certified: only form filling and signing are allowed".into()),
        Some(_) => p.warnings.push("the document is certified: form filling, signing and comments are allowed".into()),
        None => {}
    }
    if opts.certify.is_some() && ex.signatures > 0 {
        p.blockers.push("a certification signature must be the document's first signature".into());
    }
    if let Some(name) = &opts.field {
        if let Some(f) = fields.iter().find(|f| &f.name == name) {
            if !f.is_signature() {
                p.blockers.push(format!("the field {name} is not a signature field"));
            } else if f.value.is_some() {
                p.blockers.push(format!("the field {name} is already signed"));
            } else {
                p.existing_field = Some(name.clone());
                if locked_by(&ex.locks, name) {
                    p.blockers.push(format!("the field {name} is locked by an earlier signature"));
                }
            }
        } else if name.contains('.') {
            p.blockers.push(format!("a new field cannot be named {name}"));
        }
    }
    if let Some(v) = &opts.visible {
        if p.existing_field.is_none() && v.page >= doc.pages.len() {
            p.blockers.push(format!("the document has no page {}", v.page + 1));
        }
        let texts = [v.name.as_deref(), opts.reason.as_deref(), opts.location.as_deref(), v.date_text.as_deref(), Some(v.labels.signed_by.as_str())];
        let texts: Vec<&str> = texts.iter().flatten().copied().collect();
        if !appearance::shows_all(&texts) {
            p.warnings.push("some characters of the visible signature's text have no font on this computer and appear as '?'".into());
        }
    }
    if let Err(e) = check_digest(opts.digest) {
        p.blockers.push(e.to_string());
    }
    if ex.signatures + ex.doc_timestamps > 0 {
        p.warnings.push("the document is already signed: the new signature is appended as an incremental update and leaves the earlier signatures valid".into());
    }
    if p.usage_rights {
        p.warnings.push("the document has usage rights, which some viewers no longer honour after it is changed".into());
    }
    let tsa = if opts.timestamp.is_some() { TIMESTAMP_RESERVE } else { 0 };
    p.placeholder = opts.reserve.unwrap_or(8192 + tsa);
    if let Some(id) = identity {
        let cert = id.certificate();
        match (Cert::parse(cert), KeyType::of_cert(cert)) {
            (Ok(c), Ok(key)) => {
                let chain: Vec<Vec<u8>> = id.chain();
                p.placeholder = opts.reserve.unwrap_or_else(|| cades::estimate(cert, &chain, key) + tsa + 512);
                if !c.may_sign() {
                    p.blockers.push("the certificate's key usage does not allow signatures".into());
                }
                let t = now();
                if c.not_after.is_some_and(|na| t > na) {
                    p.blockers.push("the certificate has expired".into());
                } else if c.not_before.is_some_and(|nb| t < nb) {
                    p.blockers.push("the certificate is not valid yet".into());
                }
                if !c.may_sign_documents() {
                    p.warnings.push("the certificate's extended key usage is not meant for signing documents".into());
                }
                if opts.rsa_pss && !key.is_rsa() {
                    p.warnings.push("RSASSA-PSS applies to RSA keys only; this key signs with ECDSA".into());
                }
                if let KeyType::Rsa { bits } = key {
                    if bits < 2048 {
                        p.blockers.push(format!("an RSA key of {bits} bits is too weak"));
                    }
                }
                if key == KeyType::EcP521 {
                    p.warnings.push("P-521 signatures cannot be checked by this reader".into());
                }
            }
            (Err(e), _) | (_, Err(e)) => p.blockers.push(format!("the certificate cannot be used ({e})")),
        }
    }
    p.can_sign = p.blockers.is_empty();
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let d = pdf_date(1_795_255_200);
        assert!(d.starts_with("D:2026112"), "{d}");
        assert_eq!(crate::time::parse_pdf_date(d.as_bytes()), Some(1_795_255_200));
    }

    #[test]
    fn base64() {
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
    }
}