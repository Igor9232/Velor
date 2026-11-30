//! Digital signatures of PDF documents: finds the signature fields, checks
//! that the signed bytes are unchanged, that the signature verifies with the
//! signer's certificate, what was changed after signing, and whether the
//! certificate chain reaches a trusted root.
//!
//! Everything here is meant for a background thread: [`check`] reads the
//! document's signature fields through hayro's parsed `Pdf` and hashes the
//! signed byte ranges. [`has_signature_fields`] is the cheap test (a few
//! dictionary lookups) that lets documents without signatures cost nothing
//! more.
//!
//! Supported: `adbe.pkcs7.detached`, `ETSI.CAdES.detached`,
//! `adbe.pkcs7.sha1` and document time-stamps (`ETSI.RFC3161`); RSA
//! (PKCS #1 v1.5 and PSS) and ECDSA (P-256, P-384) with SHA-1/224/256/384/512;
//! RFC 3161 signature time-stamps in the unsigned attributes. Revocation is
//! not checked, and by default nothing is fetched from the network: the
//! system chain check runs cache-only (see [`TrustStore::from_env`] for the
//! opt-in).
//!
//! What a signature claims about its own time (the signing-time attribute,
//! `/M`) is shown but never used for the certificate check: only an RFC 3161
//! time-stamp that verifies and whose authority is trusted moves the
//! validation time into the past; otherwise certificates are checked now.

pub mod asn1;
mod cms;
mod crypto;
mod dss;
mod pdf;
pub mod policy;
pub mod revocation;
pub mod time;
mod trust;
pub mod trustlist;
mod x509;
#[cfg(windows)]
mod win;
// Signing (see `signer`).
pub mod cades;
#[cfg(windows)]
pub mod cng;
pub mod der;
#[cfg(windows)]
pub mod pkcs12;
pub mod sigfield;
pub mod signer;
pub mod tsa;

use hayro_syntax::Pdf;

pub use crypto::{DigestAlg, Scheme};
pub use policy::{Policy, Validation};
pub use trust::TrustStore;

/// A structural problem in the data of a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Malformed(&'static str),
    Unsupported(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Malformed(m) => write!(f, "malformed: {m}"),
            Error::Unsupported(m) => write!(f, "not supported: {m}"),
        }
    }
}

/// The signatures of a document (only produced when it has signature fields).
#[derive(Debug, Clone)]
pub struct Report {
    /// In the order they were applied (by the end of their byte range).
    pub signatures: Vec<Signature>,
    /// Signature fields that are not signed.
    pub empty_fields: usize,
    pub file_len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A signature by a person or organisation.
    Signature,
    /// A document time-stamp (`/Type /DocTimeStamp`, `ETSI.RFC3161`).
    DocTimeStamp,
}

/// One signature.
#[derive(Debug, Clone)]
pub struct Signature {
    pub kind: Kind,
    /// Fully qualified field name (`/T` of the field and its parents).
    pub field: String,
    pub filter: String,
    pub sub_filter: String,
    /// `/Name`, `/Reason`, `/Location`, `/ContactInfo` of the signature dictionary.
    pub name: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub contact: Option<String>,
    /// `/M`: the signing time the signing software wrote (UTC seconds).
    pub m: Option<i64>,
    /// `/ByteRange` as (offset, length) pairs.
    pub byte_range: Vec<(u64, u64)>,
    pub integrity: Integrity,
    pub coverage: Coverage,
    /// The signer's (or for a document time-stamp, the TSA's) certificate.
    pub signer: Option<CertInfo>,
    /// Every certificate embedded in the signature (DER).
    pub certificates: Vec<Vec<u8>>,
    /// Index into `certificates` of the signer's certificate.
    pub signer_index: Option<usize>,
    /// The signing-time attribute (signed, but from the signer's clock).
    pub signing_time: Option<i64>,
    /// An RFC 3161 time-stamp over the signature (or, for a document
    /// time-stamp, the token itself).
    pub timestamp: Option<Timestamp>,
    /// The time the certificate was checked at, and where it comes from.
    pub checked_at: Option<(i64, TimeSource)>,
    /// The signer's certificate at `checked_at`.
    pub validity: Validity,
    pub trust: Trust,
    pub algorithm: Option<Algorithm>,
}

/// Whether the signed bytes are unchanged and the signature is genuine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Integrity {
    /// The digest matches and the signature verifies.
    Valid,
    /// The signed bytes were changed: their digest is not the signed one.
    DigestMismatch,
    /// The signature value does not verify with the signer's key.
    BadSignature,
    /// The byte range does not cover the file around the signature value.
    BadByteRange,
    /// The certificate named in the signed attributes is not the signer's.
    CertificateMismatch,
    /// The certificate of the signer is not in the signature.
    SignerNotFound,
    /// Not a format or algorithm this reader knows.
    Unsupported(String),
    /// The signature data cannot be read.
    Malformed(String),
}

impl Integrity {
    pub fn is_valid(&self) -> bool {
        *self == Integrity::Valid
    }
}

/// What the signature covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// The whole file (up to trailing white space).
    Whole,
    /// Data follows the signed part of the file.
    Appended {
        bytes: u64,
        /// Incremental updates (`%%EOF` markers) in that data.
        updates: usize,
        /// Signatures applied after this one.
        later_signatures: usize,
        /// The most far-reaching kind of change those updates make.
        change: Change,
    },
}

/// What incremental updates after a signature change, from least to most
/// far-reaching (see `pdf.rs::classify` for how objects are judged).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    /// Nothing that changes the document (e.g. only an unchanged rewrite).
    Nothing,
    /// Signatures, time-stamps, validation data, document information.
    Signatures,
    /// Annotations (comments) or form fields.
    Annotations,
    /// Pages, their content or resources, or anything not recognised.
    Content,
    /// The data after the signature could not be read as PDF updates.
    Unknown,
}

/// Where the time used for the certificate check comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeSource {
    /// A verified RFC 3161 time-stamp by a trusted authority.
    Timestamp,
    /// The signing-time attribute (the signer's computer clock). No longer
    /// used for the check (the signer controls it); kept for callers.
    SigningTime,
    /// `/M` of the signature dictionary (the signer's computer clock). No
    /// longer used for the check; kept for callers.
    Dictionary,
    /// No trusted time-stamp: the certificate was checked now.
    Now,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validity {
    Valid,
    Expired,
    NotYetValid,
    Unknown,
}

/// Whether the certificate chain reaches a trusted root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    Trusted,
    Untrusted(TrustProblem),
    /// The check could not be made (no platform support, the call failed).
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustProblem {
    /// The chain ends in a root that is not trusted.
    UntrustedRoot,
    /// An issuer certificate is missing.
    Incomplete,
    /// A certificate of the chain was not valid at the signing time.
    NotTimeValid,
    /// A certificate signature in the chain does not verify.
    BadChainSignature,
    Revoked,
    /// The certificate may not be used for signing (key usage, extended key
    /// usage; for a time-stamp: not a time-stamping authority's).
    NotForSigning,
    /// A certificate of the chain breaks a constraint: an issuer that is not
    /// a CA, a path length exceeded, a critical extension that is not
    /// processed here, or name constraints (not enforced here).
    ChainConstraints,
    /// Another error of the platform's chain check (its code).
    Other(u32),
}

/// An RFC 3161 time-stamp token.
#[derive(Debug, Clone)]
pub struct Timestamp {
    /// `genTime` of the token (UTC seconds).
    pub time: Option<i64>,
    /// The time-stamping authority's certificate.
    pub tsa: Option<CertInfo>,
    /// The token's signature, and that it stamps what it should.
    pub integrity: Integrity,
    pub trust: Trust,
}

/// The algorithms of a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Algorithm {
    pub digest: DigestAlg,
    pub scheme: Scheme,
    /// RSA modulus or curve size.
    pub key_bits: usize,
}

/// What a certificate says about its subject and issuer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CertInfo {
    pub subject: NameInfo,
    pub issuer: NameInfo,
    /// Serial number, hexadecimal.
    pub serial: String,
    pub not_before: Option<i64>,
    pub not_after: Option<i64>,
    /// The certificate states it is an eIDAS qualified certificate
    /// (QcCompliance statement). A claim of the certificate itself: it means
    /// something only when the chain is trusted, and no EU trusted list is
    /// consulted here.
    pub qualified: bool,
    /// The certificate states the key is on a qualified signature (or seal)
    /// creation device (QcSSCD).
    pub qscd: bool,
    /// The QcType statement: what the qualified certificate is for.
    pub qc_types: Vec<QcType>,
}

/// eIDAS QcType (ETSI EN 319 412-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QcType {
    /// Electronic signatures (natural persons).
    ESign,
    /// Electronic seals (legal persons).
    ESeal,
    /// Website authentication.
    Web,
}

/// The parts of a distinguished name a reader shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameInfo {
    pub common_name: Option<String>,
    pub organization: Option<String>,
    pub organizational_unit: Option<String>,
    /// organizationIdentifier (eIDAS, e.g. "VATHR-12345678901").
    pub organization_id: Option<String>,
    pub given_name: Option<String>,
    pub surname: Option<String>,
    /// serialNumber attribute (often a personal identification number).
    pub serial_number: Option<String>,
    pub country: Option<String>,
    pub email: Option<String>,
    /// RFC 4514-style string of the whole name.
    pub full: String,
}

impl NameInfo {
    /// The best short name: the common name, else given name and surname,
    /// else the organisation.
    pub fn display(&self) -> String {
        if let Some(cn) = &self.common_name {
            return cn.clone();
        }
        match (&self.given_name, &self.surname) {
            (Some(g), Some(s)) => return format!("{g} {s}"),
            (None, Some(s)) | (Some(s), None) => return s.clone(),
            _ => {}
        }
        self.organization.clone().unwrap_or_else(|| self.full.clone())
    }
}

/// The overall state of one signature, most serious first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// The signature does not verify (or cannot be read).
    Invalid,
    /// The document was changed after signing.
    Changed,
    /// The certificate was not valid at the time it was checked: the signing
    /// time proved by a trusted time-stamp, else now.
    NotValidAtSigning,
    /// The certificate chain does not reach a trusted root.
    Untrusted,
    /// The signature relies on a broken digest (SHA-1).
    WeakAlgorithm,
    /// The trust could not be checked.
    TrustUnknown,
    Valid,
}

impl Coverage {
    /// Whether what follows the signature changes the document beyond what
    /// later signers add (signatures, time-stamps, validation data).
    pub fn changed(&self) -> bool {
        match self {
            Coverage::Whole => false,
            Coverage::Appended { change, .. } => *change > Change::Signatures,
        }
    }
}

impl Signature {
    pub fn status(&self) -> Status {
        if !self.integrity.is_valid() {
            return Status::Invalid;
        }
        if self.coverage.changed() {
            return Status::Changed;
        }
        if matches!(self.validity, Validity::Expired | Validity::NotYetValid) {
            return Status::NotValidAtSigning;
        }
        let trust = match &self.trust {
            Trust::Trusted => Status::Valid,
            Trust::Untrusted(TrustProblem::NotTimeValid) => Status::NotValidAtSigning,
            Trust::Untrusted(_) => Status::Untrusted,
            Trust::Unknown(_) => Status::TrustUnknown,
        };
        if self.algorithm.as_ref().is_some_and(|a| a.digest.is_weak()) {
            return trust.min(Status::WeakAlgorithm);
        }
        trust
    }

    /// The signer's name as shown: from the certificate, else `/Name`.
    pub fn signer_name(&self) -> Option<String> {
        self.signer.as_ref().map(|c| c.subject.display()).or_else(|| self.name.clone())
    }
}

impl Report {
    /// The most serious status of all signatures.
    pub fn status(&self) -> Status {
        self.signatures.iter().map(Signature::status).min().unwrap_or(Status::Valid)
    }

    /// The signatures that are not document time-stamps.
    pub fn signers(&self) -> impl Iterator<Item = &Signature> {
        self.signatures.iter().filter(|s| s.kind == Kind::Signature)
    }
}

/// Whether the document has at least one signature field (cheap: the
/// catalog's `/AcroForm` and its `/Fields`, no hashing).
pub fn has_signature_fields(pdf: &Pdf) -> bool {
    pdf::has_signature_fields(pdf)
}

/// Find and verify every signature of the document. `None` if it has no
/// signature fields. Hashes the signed bytes, so it belongs on a background
/// thread.
///
/// Revocation is checked with the data the document carries (its /DSS and
/// the signatures' own data; soft-fail), nothing is downloaded: see
/// [`validate`] for the other choices.
pub fn check(pdf: &Pdf, trust: &TrustStore) -> Option<Report> {
    validate(pdf, &Policy::new(trust.clone())).map(|v| v.report)
}

/// [`check`] as if the current time were `now` (UTC seconds): for tests and
/// for re-checking a document as of a given moment.
pub fn check_at(pdf: &Pdf, trust: &TrustStore, now: i64) -> Option<Report> {
    validate(pdf, &Policy { validation_time: Some(now), ..Policy::new(trust.clone()) }).map(|v| v.report)
}

/// [`check`] under `policy`, with the detailed validation of each signature
/// (revocation of every chain certificate, long-term validation, PAdES
/// level, the individual checks).
pub fn validate(pdf: &Pdf, policy: &Policy) -> Option<Validation> {
    let now = policy.validation_time.unwrap_or_else(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
    });
    pdf::with_now(now, || {
        // The signatures themselves; chains, times and revocation are
        // decided afterwards, with all of the document's validation data.
        let mut report = pdf::check(pdf, &TrustStore::None)?;
        let signatures = dss::validate(pdf, &mut report, policy, now);
        Some(Validation { report, signatures })
    })
}

/// Show the Windows certificate dialog for `der` (with `others` available to
/// build its chain). Blocks until the dialog is closed: call it from a
/// thread of its own. Returns false if the dialog is not available.
pub fn show_certificate(der: &[u8], others: &[Vec<u8>], title: &str) -> bool {
    #[cfg(windows)]
    {
        win::show_certificate(der, others, title)
    }
    #[cfg(not(windows))]
    {
        let _ = (der, others, title);
        false
    }
}
