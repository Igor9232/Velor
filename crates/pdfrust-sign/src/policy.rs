//! The validation policy (what is required, what may be used) and the
//! detailed per-signature validation report.
//!
//! The report loosely follows the result structure of ETSI EN 319 102-1:
//! an overall indication (TOTAL-PASSED, TOTAL-FAILED, INDETERMINATE) with a
//! sub-indication, built from a list of individual checks, each passed,
//! failed or indeterminate.

use std::sync::Arc;
use std::time::Duration;

use crate::revocation::{CertRevocation, RevocationSource, RevocationStatus};
use crate::{CertInfo, DigestAlg, Kind, Report, TimeSource, TrustStore};

// ------------------------------------------------------------------ fetch

/// One download (revocation data, trust lists). The application supplies
/// the transport (WinHTTP), tests supply canned answers. Nothing calls it
/// unless [`Policy::online`] is set.
pub trait Fetch: Send + Sync {
    /// GET `url` (or POST `body` with `content_type`). Must honour
    /// `max_len` (fail when the answer is longer) and `timeout`, and must not
    /// follow redirects to other schemes than http and https.
    fn fetch(&self, req: &FetchRequest<'_>) -> Result<Vec<u8>, String>;

    /// [`Fetch::fetch`] with HTTP basic authentication (a time-stamping
    /// authority's account). A transport that can send the credentials
    /// itself (an `Authorization` header, WinHTTP's
    /// `WinHttpSetCredentials`) overrides this, and `req.url` then never
    /// holds them. The default, for transports that only know
    /// [`Fetch::fetch`], puts them in the URL as its userinfo
    /// (`https://user:password@host/...`, percent-encoded, as before) and
    /// wipes that URL afterwards.
    fn fetch_authenticated(&self, req: &FetchRequest<'_>, credentials: &Credentials) -> Result<Vec<u8>, String> {
        let mut url = crate::tsa::url_with_credentials_secret(req.url, credentials);
        let r = self.fetch(&FetchRequest { url: &url, ..req.clone() });
        wipe_string(&mut url);
        r
    }
}

#[derive(Debug, Clone)]
pub struct FetchRequest<'a> {
    pub url: &'a str,
    pub body: Option<&'a [u8]>,
    pub content_type: Option<&'a str>,
    pub max_len: usize,
    pub timeout: Duration,
}

/// HTTP basic authentication credentials, wiped (volatile writes) when
/// dropped; `Debug` does not print the password.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    user: String,
    password: String,
}

impl Credentials {
    pub fn new(user: impl Into<String>, password: impl Into<String>) -> Self {
        Credentials { user: user.into(), password: password.into() }
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    pub fn password(&self) -> &str {
        &self.password
    }
}

impl Drop for Credentials {
    fn drop(&mut self) {
        wipe_string(&mut self.user);
        wipe_string(&mut self.password);
    }
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").field("user", &self.user).field("password", &"(hidden)").finish()
    }
}

/// Overwrite a string's bytes (volatile writes, so the compiler keeps them)
/// and empty it. Only the current allocation is wiped: build secrets with
/// enough capacity so they are not reallocated.
pub fn wipe_string(s: &mut String) {
    // SAFETY: zero bytes are valid UTF-8; the bytes are exclusively borrowed.
    for b in unsafe { s.as_bytes_mut() } {
        // SAFETY: a valid, exclusively borrowed byte.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    s.clear();
}

/// Whether `url` may be fetched: http or https, no white space or control
/// characters, of reasonable length. (URLs come from certificates, i.e.
/// from whoever made the document.)
pub fn fetchable(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && url.len() <= 2048
        && url.bytes().all(|b| b.is_ascii_graphic())
}

// ------------------------------------------------------------------ policy

/// What happens when revocation data is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RevocationMode {
    /// Revocation is not checked at all.
    Off,
    /// Checked with the data available; missing data is reported (as
    /// indeterminate checks) but does not change the status. Revoked
    /// certificates always do.
    #[default]
    SoftFail,
    /// Every certificate of the chains (except the roots) needs a revocation
    /// status; without one the trust is unknown.
    HardFail,
}

/// Where a trust anchor comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustSource {
    /// The operating system's certificate store.
    System,
    /// Roots given explicitly ([`TrustStore::Roots`], `PDFRUST_SIGN_ROOTS`).
    OwnRoots,
    /// Adobe Approved Trust List (imported by the user).
    Aatl,
    /// The EU trusted lists (a granted CA/QC service).
    EuTrustedList,
}

impl TrustSource {
    pub fn name(self) -> &'static str {
        match self {
            TrustSource::System => "system store",
            TrustSource::OwnRoots => "own roots",
            TrustSource::Aatl => "Adobe Approved Trust List",
            TrustSource::EuTrustedList => "EU trusted list",
        }
    }
}

/// An additional trust anchor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    pub cert: Vec<u8>,
    pub source: TrustSource,
}

/// How a time-stamp's authority is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimestampRule {
    /// At the time it stamped (what most readers do).
    #[default]
    AtStampTime,
    /// At the time a later trusted document time-stamp proves the token
    /// existed, else now (ETSI EN 319 102-1 past signature validation): an
    /// expired time-stamping certificate needs an archive time-stamp.
    Strict,
}

/// The validation policy.
#[derive(Clone)]
pub struct Policy {
    /// The primary trust source (system store, own roots, none).
    pub trust: TrustStore,
    /// Further trust anchors (AATL, EU trusted list CAs).
    pub anchors: Vec<Anchor>,
    pub revocation: RevocationMode,
    /// May revocation data (and trust lists) be downloaded. Off unless the
    /// user opted in; downloads only go through `fetcher`.
    pub online: bool,
    pub fetcher: Option<Arc<dyn Fetch>>,
    /// Digests below this many bits do not count for time-stamps and
    /// revocation data (224: SHA-1 does not).
    pub min_digest_bits: usize,
    /// Signatures with shorter RSA keys are reported as too weak (keys
    /// under 2048 bits are rejected anyway).
    pub min_rsa_bits: usize,
    /// Check as of this time instead of now (UTC seconds).
    pub validation_time: Option<i64>,
    pub timestamps: TimestampRule,
    /// The EU trusted lists, when loaded: the eIDAS qualification of a
    /// trusted chain is then confirmed (or not) by them.
    pub eu_trusted_list: Option<Arc<crate::trustlist::TrustedLists>>,
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Policy")
            .field("trust", &self.trust)
            .field("anchors", &self.anchors.len())
            .field("revocation", &self.revocation)
            .field("online", &self.online)
            .field("fetcher", &self.fetcher.is_some())
            .field("min_digest_bits", &self.min_digest_bits)
            .field("min_rsa_bits", &self.min_rsa_bits)
            .field("validation_time", &self.validation_time)
            .field("timestamps", &self.timestamps)
            .field("eu_trusted_list", &self.eu_trusted_list.as_ref().map(|t| t.lists.len()))
            .finish()
    }
}

impl Policy {
    /// The defaults with `trust` as the trust source: revocation from the
    /// data in the document (soft-fail), nothing downloaded.
    pub fn new(trust: TrustStore) -> Self {
        Policy {
            trust,
            anchors: Vec::new(),
            revocation: RevocationMode::SoftFail,
            online: false,
            fetcher: None,
            min_digest_bits: 224,
            min_rsa_bits: 2048,
            validation_time: None,
            timestamps: TimestampRule::AtStampTime,
            eu_trusted_list: None,
        }
    }

    /// [`TrustStore::from_env`] with the defaults; `PDFRUST_SIGN_ONLINE=1`
    /// also allows downloads (once the application sets a fetcher).
    pub fn from_env() -> Self {
        let trust = TrustStore::from_env();
        let online = matches!(trust, TrustStore::System { offline: false });
        Policy { online, ..Policy::new(trust) }
    }

    /// The fetcher, if downloading is allowed.
    pub(crate) fn fetcher(&self) -> Option<&dyn Fetch> {
        if self.online {
            self.fetcher.as_deref()
        } else {
            None
        }
    }

    pub(crate) fn digest_ok(&self, d: DigestAlg) -> bool {
        d.bits() >= self.min_digest_bits
    }
}

// ------------------------------------------------------------------ report

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Indication {
    TotalFailed,
    Indeterminate,
    TotalPassed,
}

impl Indication {
    pub fn name(self) -> &'static str {
        match self {
            Indication::TotalPassed => "TOTAL-PASSED",
            Indication::TotalFailed => "TOTAL-FAILED",
            Indication::Indeterminate => "INDETERMINATE",
        }
    }
}

/// Sub-indications of ETSI EN 319 102-1 (those this checker can reach).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubIndication {
    FormatFailure,
    HashFailure,
    SigCryptoFailure,
    Revoked,
    SigConstraintsFailure,
    ChainConstraintsFailure,
    CertificateChainGeneralFailure,
    CryptoConstraintsFailure,
    CryptoConstraintsFailureNoPoe,
    Expired,
    NotYetValid,
    NoSigningCertificateFound,
    NoCertificateChainFound,
    RevokedNoPoe,
    RevokedCaNoPoe,
    OutOfBoundsNoPoe,
    TryLater,
}

impl SubIndication {
    pub fn name(self) -> &'static str {
        match self {
            SubIndication::FormatFailure => "FORMAT_FAILURE",
            SubIndication::HashFailure => "HASH_FAILURE",
            SubIndication::SigCryptoFailure => "SIG_CRYPTO_FAILURE",
            SubIndication::Revoked => "REVOKED",
            SubIndication::SigConstraintsFailure => "SIG_CONSTRAINTS_FAILURE",
            SubIndication::ChainConstraintsFailure => "CHAIN_CONSTRAINTS_FAILURE",
            SubIndication::CertificateChainGeneralFailure => "CERTIFICATE_CHAIN_GENERAL_FAILURE",
            SubIndication::CryptoConstraintsFailure => "CRYPTO_CONSTRAINTS_FAILURE",
            SubIndication::CryptoConstraintsFailureNoPoe => "CRYPTO_CONSTRAINTS_FAILURE_NO_POE",
            SubIndication::Expired => "EXPIRED",
            SubIndication::NotYetValid => "NOT_YET_VALID",
            SubIndication::NoSigningCertificateFound => "NO_SIGNING_CERTIFICATE_FOUND",
            SubIndication::NoCertificateChainFound => "NO_CERTIFICATE_CHAIN_FOUND",
            SubIndication::RevokedNoPoe => "REVOKED_NO_POE",
            SubIndication::RevokedCaNoPoe => "REVOKED_CA_NO_POE",
            SubIndication::OutOfBoundsNoPoe => "OUT_OF_BOUNDS_NO_POE",
            SubIndication::TryLater => "TRY_LATER",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckResult {
    Passed,
    Failed,
    Indeterminate,
    /// Not applicable to this signature.
    Skipped,
}

impl CheckResult {
    pub fn name(self) -> &'static str {
        match self {
            CheckResult::Passed => "PASSED",
            CheckResult::Failed => "FAILED",
            CheckResult::Indeterminate => "INDETERMINATE",
            CheckResult::Skipped => "SKIPPED",
        }
    }
}

/// One check of a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Stable identifier (e.g. "signature-value", "revocation").
    pub id: &'static str,
    pub result: CheckResult,
    /// What a failed or indeterminate result means for the signature (none:
    /// it does not change the indication, e.g. soft-fail revocation).
    pub sub_indication: Option<SubIndication>,
    pub indication: Option<Indication>,
    pub detail: String,
}

/// The signature format (its /SubFilter).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureFormat {
    /// adbe.pkcs7.detached (PKCS #7, Adobe's).
    Pkcs7Detached,
    /// ETSI.CAdES.detached (PAdES).
    CadesDetached,
    /// adbe.pkcs7.sha1.
    Pkcs7Sha1,
    /// ETSI.RFC3161 document time-stamp.
    DocTimeStamp,
    Other(String),
}

impl SignatureFormat {
    pub fn from_sub_filter(sub_filter: &str, kind: Kind) -> Self {
        match sub_filter {
            "adbe.pkcs7.detached" => SignatureFormat::Pkcs7Detached,
            "ETSI.CAdES.detached" => SignatureFormat::CadesDetached,
            "adbe.pkcs7.sha1" => SignatureFormat::Pkcs7Sha1,
            "ETSI.RFC3161" => SignatureFormat::DocTimeStamp,
            _ if kind == Kind::DocTimeStamp => SignatureFormat::DocTimeStamp,
            s => SignatureFormat::Other(s.to_owned()),
        }
    }
}

/// PAdES baseline levels (ETSI EN 319 142-1). For adbe.pkcs7.detached the
/// same levels describe what the signature has (`SignatureValidation::baseline`
/// is false: it is not a PAdES baseline signature).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PadesLevel {
    /// Signature only.
    BB,
    /// With a time-stamp (signature time-stamp or a document time-stamp
    /// over it).
    BT,
    /// With the validation data in the document security store.
    BLT,
    /// With that data covered by a (trusted) document time-stamp.
    BLTA,
}

impl PadesLevel {
    pub fn name(self) -> &'static str {
        match self {
            PadesLevel::BB => "B-B",
            PadesLevel::BT => "B-T",
            PadesLevel::BLT => "B-LT",
            PadesLevel::BLTA => "B-LTA",
        }
    }
}

/// What an EU trusted list says about the signer's chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustListConfirmation {
    /// The chain is anchored in a CA/QC service granted at the validation time.
    pub granted: bool,
    /// The service's (or certificate's) qualification: for e-signatures,
    /// e-seals, with a QSCD.
    pub qualified_esig: bool,
    pub qualified_eseal: bool,
    pub qscd: bool,
    /// The trust service provider and the list (territory, issue date).
    pub provider: String,
    pub service: String,
    pub territory: String,
    pub list_issued: Option<i64>,
    /// The list's XML signature was verified (else it was pinned by hash).
    pub list_signature_verified: bool,
}

/// The detailed validation of one signature.
#[derive(Debug, Clone)]
pub struct SignatureValidation {
    pub field: String,
    pub kind: Kind,
    pub format: SignatureFormat,
    /// The PAdES level the signature has (none for document time-stamps).
    pub level: Option<PadesLevel>,
    /// A PAdES baseline signature (ETSI.CAdES.detached with a signed
    /// signing-certificate attribute).
    pub baseline: bool,
    /// The time the signer's certificate was checked at.
    pub validation_time: Option<(i64, TimeSource)>,
    /// The earliest proven time the signature existed (time-stamps).
    pub proof_of_existence: Option<i64>,
    /// The signer's (or the authority's) chain, leaf first.
    pub chain: Vec<CertInfo>,
    /// The same certificates (DER), e.g. for the certificate dialog.
    pub chain_der: Vec<Vec<u8>>,
    pub trust_source: Option<TrustSource>,
    /// Revocation status of each certificate of `chain` but the root.
    pub revocation: Vec<CertRevocation>,
    /// The same for the signature time-stamp's authority.
    pub timestamp_revocation: Vec<CertRevocation>,
    /// Long-term validation enabled: every status needed is in the document
    /// and valid at the trusted time-stamp's time.
    pub ltv: bool,
    pub ltv_note: Option<String>,
    pub eu_trusted_list: Option<TrustListConfirmation>,
    pub indication: Indication,
    pub sub_indication: Option<SubIndication>,
    pub checks: Vec<Check>,
    /// What was downloaded (online opt-in only).
    pub downloads: Vec<String>,
}

impl SignatureValidation {
    pub(crate) fn new(field: &str, kind: Kind, format: SignatureFormat) -> Self {
        SignatureValidation {
            field: field.to_owned(),
            kind,
            format,
            level: None,
            baseline: false,
            validation_time: None,
            proof_of_existence: None,
            chain: Vec::new(),
            chain_der: Vec::new(),
            trust_source: None,
            revocation: Vec::new(),
            timestamp_revocation: Vec::new(),
            ltv: false,
            ltv_note: None,
            eu_trusted_list: None,
            indication: Indication::Indeterminate,
            sub_indication: None,
            checks: Vec::new(),
            downloads: Vec::new(),
        }
    }

    pub(crate) fn check(&mut self, id: &'static str, result: CheckResult, effect: Option<(Indication, SubIndication)>, detail: impl Into<String>) {
        let (indication, sub_indication) = match (result, effect) {
            (CheckResult::Failed | CheckResult::Indeterminate, Some((i, s))) => (Some(i), Some(s)),
            _ => (None, None),
        };
        self.checks.push(Check { id, result, sub_indication, indication, detail: detail.into() });
    }

    /// The overall indication from the checks: the first TOTAL-FAILED, else
    /// the first INDETERMINATE, else TOTAL-PASSED.
    pub(crate) fn conclude(&mut self) {
        let worst = self.checks.iter().filter_map(|c| c.indication.map(|i| (i, c.sub_indication))).min_by_key(|(i, _)| *i);
        match worst {
            Some((i, s)) => {
                self.indication = i;
                self.sub_indication = s;
            }
            None => {
                self.indication = Indication::TotalPassed;
                self.sub_indication = None;
            }
        }
    }

    /// Plain text, one line per item.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let kind = if self.kind == Kind::DocTimeStamp { "Document time-stamp" } else { "Signature" };
        s.push_str(&format!("{kind} {:?}: {}", self.field, self.indication.name()));
        if let Some(si) = self.sub_indication {
            s.push_str(&format!(" / {}", si.name()));
        }
        s.push('\n');
        s.push_str(&format!("  format: {}\n", format_name(&self.format)));
        if let Some(l) = self.level {
            let base = if self.baseline { "PAdES baseline" } else { "not a PAdES baseline signature; has the parts of" };
            s.push_str(&format!("  level: {} ({base})\n", l.name()));
        }
        if let Some((t, src)) = self.validation_time {
            s.push_str(&format!("  validation time: {} ({})\n", utc(t), time_source_name(src)));
        }
        if let Some(p) = self.proof_of_existence {
            s.push_str(&format!("  proof of existence: {}\n", utc(p)));
        }
        for (i, c) in self.chain.iter().enumerate() {
            s.push_str(&format!("  chain[{i}]: {} (serial {})\n", c.subject.display(), c.serial));
        }
        if let Some(src) = self.trust_source {
            s.push_str(&format!("  trust anchor from: {}\n", src.name()));
        }
        for r in &self.revocation {
            s.push_str(&format!("  revocation: {}\n", revocation_line(r)));
        }
        for r in &self.timestamp_revocation {
            s.push_str(&format!("  time-stamp revocation: {}\n", revocation_line(r)));
        }
        s.push_str(&format!("  long-term validation: {}", if self.ltv { "enabled" } else { "not enabled" }));
        if let Some(n) = &self.ltv_note {
            s.push_str(&format!(" ({n})"));
        }
        s.push('\n');
        if let Some(e) = &self.eu_trusted_list {
            s.push_str(&format!(
                "  EU trusted list: {} {} / {} ({}), qualified e-signature {}, e-seal {}, QSCD {}{}\n",
                if e.granted { "granted:" } else { "not granted:" },
                e.provider,
                e.service,
                e.territory,
                e.qualified_esig,
                e.qualified_eseal,
                e.qscd,
                e.list_issued.map(|t| format!(", list issued {}", utc(t))).unwrap_or_default()
            ));
        }
        for c in &self.checks {
            s.push_str(&format!("  [{}] {}", c.result.name(), c.id));
            if let Some(si) = c.sub_indication {
                s.push_str(&format!(" ({})", si.name()));
            }
            if !c.detail.is_empty() {
                s.push_str(&format!(": {}", c.detail));
            }
            s.push('\n');
        }
        for d in &self.downloads {
            s.push_str(&format!("  download: {d}\n"));
        }
        s
    }

    /// A JSON object.
    pub fn to_json(&self) -> String {
        let mut o = Json::object();
        o.str("field", &self.field);
        o.str("kind", if self.kind == Kind::DocTimeStamp { "document-timestamp" } else { "signature" });
        o.str("format", &format_name(&self.format));
        o.opt_str("level", self.level.map(|l| l.name()));
        o.bool("baseline", self.baseline);
        o.str("indication", self.indication.name());
        o.opt_str("subIndication", self.sub_indication.map(|s| s.name()));
        match self.validation_time {
            Some((t, src)) => {
                o.str("validationTime", &utc(t));
                o.str("validationTimeSource", time_source_name(src));
            }
            None => o.null("validationTime"),
        }
        o.opt_str("proofOfExistence", self.proof_of_existence.map(utc).as_deref());
        o.raw("chain", &Json::array(self.chain.iter().map(|c| {
            let mut x = Json::object();
            x.str("subject", &c.subject.full);
            x.str("issuer", &c.issuer.full);
            x.str("serial", &c.serial);
            x.finish()
        })));
        o.opt_str("trustSource", self.trust_source.map(|s| s.name()));
        o.raw("revocation", &Json::array(self.revocation.iter().map(revocation_json)));
        o.raw("timestampRevocation", &Json::array(self.timestamp_revocation.iter().map(revocation_json)));
        o.bool("ltv", self.ltv);
        o.opt_str("ltvNote", self.ltv_note.as_deref());
        match &self.eu_trusted_list {
            Some(e) => {
                let mut x = Json::object();
                x.bool("granted", e.granted);
                x.bool("qualifiedESig", e.qualified_esig);
                x.bool("qualifiedESeal", e.qualified_eseal);
                x.bool("qscd", e.qscd);
                x.str("provider", &e.provider);
                x.str("service", &e.service);
                x.str("territory", &e.territory);
                x.opt_str("listIssued", e.list_issued.map(utc).as_deref());
                x.bool("listSignatureVerified", e.list_signature_verified);
                o.raw("euTrustedList", &x.finish());
            }
            None => o.null("euTrustedList"),
        }
        o.raw("checks", &Json::array(self.checks.iter().map(|c| {
            let mut x = Json::object();
            x.str("id", c.id);
            x.str("result", c.result.name());
            x.opt_str("subIndication", c.sub_indication.map(|s| s.name()));
            x.str("detail", &c.detail);
            x.finish()
        })));
        o.raw("downloads", &Json::array(self.downloads.iter().map(|d| Json::string(d))));
        o.finish()
    }
}

/// [`Report`] with the detailed validation of each of its signatures (same
/// order).
#[derive(Debug, Clone)]
pub struct Validation {
    pub report: Report,
    pub signatures: Vec<SignatureValidation>,
}

impl Validation {
    pub fn to_text(&self) -> String {
        self.signatures.iter().map(|s| s.to_text()).collect::<Vec<_>>().join("\n")
    }

    pub fn to_json(&self) -> String {
        format!("{{\"signatures\":{}}}", Json::array(self.signatures.iter().map(|s| s.to_json())))
    }
}

/// ISO 8601 UTC.
pub(crate) fn utc(t: i64) -> String {
    let (y, mo, d, h, mi, s) = crate::time::to_civil(t);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn format_name(f: &SignatureFormat) -> String {
    match f {
        SignatureFormat::Pkcs7Detached => "adbe.pkcs7.detached".into(),
        SignatureFormat::CadesDetached => "ETSI.CAdES.detached".into(),
        SignatureFormat::Pkcs7Sha1 => "adbe.pkcs7.sha1".into(),
        SignatureFormat::DocTimeStamp => "ETSI.RFC3161".into(),
        SignatureFormat::Other(s) => s.clone(),
    }
}

fn time_source_name(t: TimeSource) -> &'static str {
    match t {
        TimeSource::Timestamp => "trusted time-stamp",
        TimeSource::SigningTime => "signing-time attribute",
        TimeSource::Dictionary => "signature dictionary",
        TimeSource::Now => "now",
    }
}

pub(crate) fn source_name(s: RevocationSource) -> &'static str {
    match s {
        RevocationSource::Dss => "DSS",
        RevocationSource::SignedAttribute => "adbe-revocationInfoArchival",
        RevocationSource::SignedData => "SignedData",
        RevocationSource::Online => "online",
        RevocationSource::System => "system",
    }
}

fn status_text(r: &CertRevocation) -> String {
    if r.no_check {
        return "not checked (OCSP responder with id-pkix-ocsp-nocheck)".into();
    }
    match r.status {
        RevocationStatus::Good => "good".into(),
        RevocationStatus::Revoked { at, reason } => {
            format!("revoked {}{}", utc(at), reason.map(|r| format!(" ({})", r.name())).unwrap_or_default())
        }
        RevocationStatus::Unknown => "unknown".into(),
    }
}

fn revocation_line(r: &CertRevocation) -> String {
    let mut s = format!("{} [{}]: {} at {}", r.subject, r.serial, status_text(r), utc(r.at));
    if let (Some(src), Some(k)) = (r.source, r.kind) {
        s.push_str(&format!(", {} {:?}", source_name(src), k));
    }
    if let Some(i) = r.issued {
        s.push_str(&format!(", issued {}", utc(i)));
    }
    if let Some((t, reason)) = r.revoked_later {
        s.push_str(&format!(", revoked later {}{}", utc(t), reason.map(|r| format!(" ({})", r.name())).unwrap_or_default()));
    }
    if let Some(n) = &r.note {
        s.push_str(&format!(" - {n}"));
    }
    s
}

fn revocation_json(r: &CertRevocation) -> String {
    let mut x = Json::object();
    x.str("subject", &r.subject);
    x.str("serial", &r.serial);
    x.str("at", &utc(r.at));
    x.str(
        "status",
        match r.status {
            RevocationStatus::Good => "good",
            RevocationStatus::Revoked { .. } => "revoked",
            RevocationStatus::Unknown => "unknown",
        },
    );
    if let RevocationStatus::Revoked { at, reason } = r.status {
        x.str("revokedAt", &utc(at));
        x.opt_str("reason", reason.map(|r| r.name()));
    }
    x.opt_str("source", r.source.map(source_name));
    x.opt_str(
        "kind",
        r.kind.map(|k| match k {
            crate::revocation::EvidenceKind::Crl => "crl",
            crate::revocation::EvidenceKind::Ocsp => "ocsp",
            crate::revocation::EvidenceKind::System => "system",
        }),
    );
    x.opt_str("issued", r.issued.map(utc).as_deref());
    x.bool("noCheck", r.no_check);
    x.opt_str("note", r.note.as_deref());
    x.finish()
}

/// A minimal JSON writer.
struct Json {
    out: String,
    first: bool,
}

impl Json {
    fn object() -> Json {
        Json { out: "{".into(), first: true }
    }

    fn key(&mut self, k: &str) {
        if !self.first {
            self.out.push(',');
        }
        self.first = false;
        self.out.push_str(&Json::string(k));
        self.out.push(':');
    }

    fn str(&mut self, k: &str, v: &str) {
        self.key(k);
        self.out.push_str(&Json::string(v));
    }

    fn opt_str(&mut self, k: &str, v: Option<&str>) {
        match v {
            Some(v) => self.str(k, v),
            None => self.null(k),
        }
    }

    fn bool(&mut self, k: &str, v: bool) {
        self.key(k);
        self.out.push_str(if v { "true" } else { "false" });
    }

    fn null(&mut self, k: &str) {
        self.key(k);
        self.out.push_str("null");
    }

    fn raw(&mut self, k: &str, v: &str) {
        self.key(k);
        self.out.push_str(v);
    }

    fn finish(mut self) -> String {
        self.out.push('}');
        self.out
    }

    fn array(items: impl Iterator<Item = String>) -> String {
        format!("[{}]", items.collect::<Vec<_>>().join(","))
    }

    fn string(s: &str) -> String {
        let mut o = String::with_capacity(s.len() + 2);
        o.push('"');
        for c in s.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                '\n' => o.push_str("\\n"),
                '\r' => o.push_str("\\r"),
                '\t' => o.push_str("\\t"),
                c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                c => o.push(c),
            }
        }
        o.push('"');
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_is_fetched() {
        assert!(fetchable("http://ocsp.example.hr/"));
        assert!(fetchable("HTTPS://crl.example.hr/ca.crl"));
        assert!(!fetchable("ldap://ldap.example.hr/cn=CA?certificateRevocationList"));
        assert!(!fetchable("file:///C:/Windows/win.ini"));
        assert!(!fetchable("http://example.hr/a b"));
        assert!(!fetchable("http://example.hr/\u{7f}"));
        assert!(!fetchable(&format!("http://example.hr/{}", "a".repeat(3000))));
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(Json::string("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
    }
}
