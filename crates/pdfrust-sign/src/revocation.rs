//! Revocation data: X.509 CRLs (RFC 5280 section 5 and 6.3) and OCSP
//! responses (RFC 6960), read from their encoding and checked against the
//! issuer of the certificate they speak about.
//!
//! Revocation data is self-authenticating: whatever its source (the
//! document's /DSS, the signature, a download), it counts only when its
//! signature verifies with the key of the certificate's issuer (or of a
//! responder / CRL issuer that issuer authorised). Everything that cannot be
//! evaluated leaves the status unknown; nothing is assumed good.
//!
//! What a piece of data proves about a certificate at a time `T` (the
//! validation time of a signature: its proven existence time, or now):
//! - listed as revoked at `R <= T`: revoked at `T`;
//! - listed as revoked at `R > T`: not revoked at `T` (revoked later);
//! - not listed / good: not revoked at `T` if the data was issued at or
//!   after `T` (fresh: what LTV data collected after signing proves), or if
//!   it was current at `T` (`thisUpdate <= T <= nextUpdate`);
//! - data issued after the certificate expired proves "good" only when the
//!   issuer says it keeps expired certificates (expiredCertsOnCRL, OCSP
//!   archiveCutoff).
//!
//! Not supported (the data is then not used): delta CRLs, CRLs signed by
//! another key of the issuing CA than the one that signed the certificate,
//! indirect CRLs whose issuer was not itself issued by the certificate's CA,
//! distribution points named relative to the CRL issuer.

use std::collections::HashMap;
use std::ops::Range;

use crate::asn1::{self, Tlv};
use crate::crypto::{self, DigestAlg};
use crate::x509::{self, AlgId, Cert};
use crate::Error;

/// Revocation data whose own timestamps lie further in the future than this
/// (relative to now) are not used.
const CLOCK_SKEW: i64 = 3600;
/// Size limits of one item of revocation data.
pub const MAX_CRL_LEN: usize = 16 << 20;
pub const MAX_OCSP_LEN: usize = 1 << 20;
const MAX_ENTRIES: usize = 4_000_000;

/// CRLReason (RFC 5280 5.3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Unspecified,
    KeyCompromise,
    CaCompromise,
    AffiliationChanged,
    Superseded,
    CessationOfOperation,
    /// On hold (suspended): treated as revoked while listed.
    CertificateHold,
    RemoveFromCrl,
    PrivilegeWithdrawn,
    AaCompromise,
    Other(u8),
}

impl Reason {
    fn from_code(n: u8) -> Reason {
        match n {
            0 => Reason::Unspecified,
            1 => Reason::KeyCompromise,
            2 => Reason::CaCompromise,
            3 => Reason::AffiliationChanged,
            4 => Reason::Superseded,
            5 => Reason::CessationOfOperation,
            6 => Reason::CertificateHold,
            8 => Reason::RemoveFromCrl,
            9 => Reason::PrivilegeWithdrawn,
            10 => Reason::AaCompromise,
            n => Reason::Other(n),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Reason::Unspecified => "unspecified",
            Reason::KeyCompromise => "keyCompromise",
            Reason::CaCompromise => "cACompromise",
            Reason::AffiliationChanged => "affiliationChanged",
            Reason::Superseded => "superseded",
            Reason::CessationOfOperation => "cessationOfOperation",
            Reason::CertificateHold => "certificateHold",
            Reason::RemoveFromCrl => "removeFromCRL",
            Reason::PrivilegeWithdrawn => "privilegeWithdrawn",
            Reason::AaCompromise => "aACompromise",
            Reason::Other(_) => "other",
        }
    }

    /// Whether the reason means the key may have been in other hands before
    /// the revocation time (no reason given counts as such).
    pub fn is_compromise(reason: Option<Reason>) -> bool {
        matches!(reason, None | Some(Reason::Unspecified | Reason::KeyCompromise | Reason::CaCompromise | Reason::AaCompromise))
    }
}

/// The revocation status of one certificate at the time it was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevocationStatus {
    /// Not revoked at that time (it may have been revoked later: see
    /// [`CertRevocation::revoked_later`]).
    Good,
    /// Revoked at `at` (UTC seconds), at or before the time checked.
    Revoked { at: i64, reason: Option<Reason> },
    /// No usable revocation data.
    Unknown,
}

/// Where revocation data came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevocationSource {
    /// The document security store (`/DSS` of the catalog).
    Dss,
    /// The signed attribute adbe-revocationInfoArchival of the signature.
    SignedAttribute,
    /// The `crls` field of the signature's (or its time-stamp's) SignedData.
    SignedData,
    /// Downloaded while checking (only with the online opt-in).
    Online,
    /// The operating system's chain check (Windows).
    System,
}

/// What kind of data decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceKind {
    Crl,
    Ocsp,
    System,
}

/// The revocation check of one certificate of a chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertRevocation {
    /// The certificate (subject's short name, serial in hexadecimal).
    pub subject: String,
    pub serial: String,
    /// The time the status is for.
    pub at: i64,
    pub status: RevocationStatus,
    pub source: Option<RevocationSource>,
    pub kind: Option<EvidenceKind>,
    /// thisUpdate of the deciding CRL or OCSP response.
    pub issued: Option<i64>,
    pub next_update: Option<i64>,
    /// Revoked after `at` (time and reason), if the data says so.
    pub revoked_later: Option<(i64, Option<Reason>)>,
    /// An OCSP responder certificate with id-pkix-ocsp-nocheck: no status
    /// is needed.
    pub no_check: bool,
    /// Why the status is unknown, or a remark about the data.
    pub note: Option<String>,
    /// Where the deciding data is in the file (data from the /DSS).
    pub offset: Option<u64>,
}

impl CertRevocation {
    pub fn unknown(cert: &Cert<'_>, at: i64, note: &str) -> Self {
        CertRevocation {
            subject: x509::name_info(cert.subject).display(),
            serial: x509::hex(cert.serial_norm()),
            at,
            status: RevocationStatus::Unknown,
            source: None,
            kind: None,
            issued: None,
            next_update: None,
            revoked_later: None,
            no_check: false,
            note: Some(note.into()),
            offset: None,
        }
    }

    /// Whether the status is decided (good or revoked).
    pub fn determined(&self) -> bool {
        self.no_check || self.status != RevocationStatus::Unknown
    }
}

/// Position of `part` (a subslice) in `base`.
fn range_of(base: &[u8], part: &[u8]) -> Range<usize> {
    let start = part.as_ptr() as usize - base.as_ptr() as usize;
    start..start + part.len()
}

fn enumerated(t: &Tlv<'_>) -> Option<u8> {
    (t.tag == 0x0a && t.value.len() == 1).then(|| t.value[0])
}

fn boolean(t: &Tlv<'_>) -> bool {
    t.value.first().is_some_and(|&v| v != 0)
}

/// Extensions as (oid, critical, value).
fn extensions<'a>(list: &Tlv<'a>) -> Result<Vec<(String, bool, &'a [u8])>, Error> {
    let mut out = Vec::new();
    let mut r = list.reader();
    while !r.is_empty() {
        let ext = r.next()?;
        let mut x = ext.reader();
        let oid = x.expect(asn1::OID)?.oid()?;
        let critical = x.optional(asn1::BOOLEAN)?.is_some_and(|b| boolean(&b));
        let value = x.expect(asn1::OCTET_STRING)?.value;
        if out.iter().any(|(o, _, _)| *o == oid) {
            return Err(Error::Malformed("an extension appears twice"));
        }
        out.push((oid, critical, value));
    }
    Ok(out)
}

/// Verify a signature over `tbs` with `signer`, and that its digest is
/// strong enough.
fn verify_by(signer: &Cert<'_>, sig_alg: &[u8], tbs: &[u8], signature: &[u8], min_bits: usize) -> Result<(), String> {
    let alg = asn1::first(sig_alg).and_then(|t| AlgId::parse(&t)).map_err(|e| e.to_string())?;
    match crypto::verify(signer.spki, &alg, DigestAlg::Sha256, tbs, signature) {
        Ok(Ok(a)) if a.digest.bits() >= min_bits => Ok(()),
        Ok(Ok(a)) => Err(format!("signed with {}, which is too weak", a.digest.name())),
        Ok(Err(())) => Err("the signature does not verify".into()),
        Err(e) => Err(e.to_string()),
    }
}

// ------------------------------------------------------------------ CRL

/// An issuingDistributionPoint.
#[derive(Debug, Clone, Default)]
pub struct Idp {
    /// fullName GeneralNames (whole elements).
    pub names: Vec<Vec<u8>>,
    pub relative: bool,
    pub only_user: bool,
    pub only_ca: bool,
    pub only_some_reasons: bool,
    pub indirect: bool,
    pub only_attribute: bool,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    at: i64,
    reason: Option<Reason>,
}

/// A certificate revocation list.
#[derive(Debug, Clone)]
pub struct Crl {
    raw: Vec<u8>,
    tbs: Range<usize>,
    sig_alg: Range<usize>,
    signature: Vec<u8>,
    /// The CRL issuer's name (whole element).
    pub issuer: Vec<u8>,
    pub this_update: i64,
    pub next_update: Option<i64>,
    pub authority_key_id: Option<Vec<u8>>,
    pub idp: Option<Idp>,
    /// A delta CRL (deltaCRLIndicator): not supported.
    pub delta: bool,
    /// expiredCertsOnCRL: certificates that expired after this time stay listed.
    pub expired_certs_on_crl: Option<i64>,
    /// Why the CRL cannot be used, if it cannot.
    pub unusable: Option<String>,
    /// (certificate issuer name, serial without leading zeros) -> entry.
    entries: HashMap<(Vec<u8>, Vec<u8>), Entry>,
}

impl Crl {
    pub fn parse(der: &[u8]) -> Result<Crl, Error> {
        if der.len() > MAX_CRL_LEN {
            return Err(Error::Unsupported("a CRL this large".into()));
        }
        let top = asn1::first(der)?;
        if top.tag != asn1::SEQUENCE {
            return Err(Error::Malformed("a CRL is a sequence"));
        }
        let raw = top.raw.to_vec();
        let top = asn1::first(&raw)?;
        let mut r = top.reader();
        let tbs = r.expect(asn1::SEQUENCE)?;
        let sig_alg = r.expect(asn1::SEQUENCE)?;
        let signature = r.expect(asn1::BIT_STRING)?.bits()?.to_vec();
        let mut t = tbs.reader();
        let version = t.optional(asn1::INTEGER)?.map(|v| v.small_uint()).transpose()?;
        let inner_alg = t.expect(asn1::SEQUENCE)?;
        let issuer = t.expect(asn1::SEQUENCE)?.raw.to_vec();
        let this_update = asn1::time(&t.next()?)?;
        let next_update = match t.peek_tag() {
            Some(asn1::UTC_TIME) | Some(asn1::GENERALIZED_TIME) => Some(asn1::time(&t.next()?)?),
            _ => None,
        };
        let mut crl = Crl {
            tbs: range_of(&raw, tbs.raw),
            sig_alg: range_of(&raw, sig_alg.raw),
            signature,
            issuer: issuer.clone(),
            this_update,
            next_update,
            authority_key_id: None,
            idp: None,
            delta: false,
            expired_certs_on_crl: None,
            unusable: None,
            entries: HashMap::new(),
            raw: Vec::new(),
        };
        if inner_alg.raw != sig_alg.raw {
            crl.unusable = Some("the signature algorithm is named differently inside and outside".into());
        }
        if version.is_some_and(|v| v > 1) {
            crl.unusable = Some("an unknown CRL version".into());
        }
        let revoked = t.optional(asn1::SEQUENCE)?;
        if let Some(exts) = t.optional(asn1::ctx(0))? {
            for (oid, critical, value) in extensions(&asn1::first(exts.value)?)? {
                match oid.as_str() {
                    "2.5.29.20" => {} // cRLNumber
                    "2.5.29.27" => crl.delta = true,
                    "2.5.29.35" => {
                        if let Ok(s) = asn1::first(value) {
                            if let Ok(Some(k)) = s.reader().optional(asn1::ctx_prim(0)) {
                                crl.authority_key_id = Some(k.value.to_vec());
                            }
                        }
                    }
                    "2.5.29.28" => match parse_idp(value) {
                        Ok(i) => crl.idp = Some(i),
                        Err(_) => crl.unusable = Some("the issuing distribution point cannot be read".into()),
                    },
                    "2.5.29.60" => crl.expired_certs_on_crl = asn1::first(value).and_then(|t| asn1::time(&t)).ok(),
                    "2.5.29.18" | "2.5.29.46" | "1.3.6.1.5.5.7.1.1" => {}
                    _ if critical => crl.unusable = Some(format!("the critical CRL extension {oid} is not supported")),
                    _ => {}
                }
            }
        }
        if crl.delta {
            crl.unusable = Some("delta CRLs are not supported".into());
        }
        let indirect = crl.idp.as_ref().is_some_and(|i| i.indirect);
        if let Some(list) = revoked {
            let mut current_issuer = issuer;
            let mut lr = list.reader();
            while !lr.is_empty() {
                if crl.entries.len() >= MAX_ENTRIES {
                    return Err(Error::Unsupported("a CRL with this many entries".into()));
                }
                let e = lr.next()?;
                let mut er = e.reader();
                let serial = x509::strip_zeros(er.expect(asn1::INTEGER)?.value).to_vec();
                let at = asn1::time(&er.next()?)?;
                let mut reason = None;
                if let Some(exts) = er.optional(asn1::SEQUENCE)? {
                    for (oid, critical, value) in extensions(&exts)? {
                        match oid.as_str() {
                            "2.5.29.21" => reason = asn1::first(value).ok().and_then(|t| enumerated(&t)).map(Reason::from_code),
                            "2.5.29.24" => {} // invalidityDate: informational
                            "2.5.29.29" => {
                                let dn = asn1::first(value).ok().and_then(|g| x509::general_names(&g).iter().find_map(x509::directory_name));
                                match dn {
                                    Some(dn) if indirect => current_issuer = dn.to_vec(),
                                    _ => crl.unusable = Some("an entry names a certificate issuer the CRL may not speak for".into()),
                                }
                            }
                            _ if critical => crl.unusable = Some(format!("the critical CRL entry extension {oid} is not supported")),
                            _ => {}
                        }
                    }
                }
                if reason == Some(Reason::RemoveFromCrl) {
                    crl.unusable = Some("removeFromCRL outside a delta CRL".into());
                }
                crl.entries.insert((current_issuer.clone(), serial), Entry { at, reason });
            }
        }
        crl.raw = raw;
        Ok(crl)
    }

    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// Verify the CRL's signature with `signer`.
    pub fn verify(&self, signer: &Cert<'_>, min_bits: usize) -> Result<(), String> {
        if let (Some(a), Some(s)) = (&self.authority_key_id, signer.subject_key_id) {
            if a.as_slice() != s {
                return Err("the CRL names another key of its issuer".into());
            }
        }
        verify_by(signer, &self.raw[self.sig_alg.clone()], &self.raw[self.tbs.clone()], &self.signature, min_bits)
    }

    fn lookup(&self, issuer: &[u8], serial: &[u8]) -> Option<Entry> {
        self.entries.get(&(issuer.to_vec(), serial.to_vec())).copied()
    }
}

fn parse_idp(value: &[u8]) -> Result<Idp, Error> {
    let s = asn1::first(value)?;
    let mut idp = Idp::default();
    let mut r = s.reader();
    while !r.is_empty() {
        let f = r.next()?;
        match f.tag {
            0xa0 => {
                let mut d = x509::DistPoint::default();
                x509::dp_name(&f, &mut d)?;
                idp.names = d.names.iter().map(|n| n.to_vec()).collect();
                idp.relative = d.relative;
            }
            0x81 => idp.only_user = boolean(&f),
            0x82 => idp.only_ca = boolean(&f),
            0x83 => idp.only_some_reasons = true,
            0x84 => idp.indirect = boolean(&f),
            0x85 => idp.only_attribute = boolean(&f),
            _ => return Err(Error::Malformed("unknown issuing distribution point field")),
        }
    }
    Ok(idp)
}

/// What a CRL says about a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrlVerdict {
    /// The CRL is not about this certificate.
    NotApplicable,
    /// It is, but cannot be used (and why).
    Unusable(String),
    Listed { at: i64, reason: Option<Reason> },
    /// Not listed. `partial`: the CRL covers only some reasons, so this
    /// proves nothing.
    NotListed { partial: bool },
}

/// Whether `crl` covers `cert` (issued by `ca`), and what it says, with its
/// signature checked. `pool`: certificates that may be an indirect CRL's
/// issuer.
pub fn crl_verdict(crl: &Crl, cert: &Cert<'_>, ca: &Cert<'_>, pool: &[Vec<u8>], min_bits: usize) -> CrlVerdict {
    let idp = crl.idp.clone().unwrap_or_default();
    let direct = crl.issuer == cert.issuer;
    let indirect_ok = idp.indirect && cert.crl_dps.iter().any(|dp| dp.crl_issuer.contains(&crl.issuer.as_slice()));
    if !direct && !indirect_ok {
        return CrlVerdict::NotApplicable;
    }
    // Scope (RFC 5280 6.3.3 b).
    if idp.relative {
        return CrlVerdict::Unusable("a distribution point named relative to the CRL issuer".into());
    }
    if !idp.names.is_empty() {
        let in_scope = cert.crl_dps.iter().any(|dp| {
            if dp.names.is_empty() {
                // The point is named by its CRL issuer only.
                idp.names.iter().any(|n| asn1::first(n).ok().and_then(|t| x509::directory_name(&t)).is_some_and(|dn| dp.crl_issuer.contains(&dn)))
            } else {
                dp.names.iter().any(|n| idp.names.iter().any(|m| m.as_slice() == *n))
            }
        });
        if !in_scope {
            return CrlVerdict::NotApplicable;
        }
    }
    if idp.only_attribute || (idp.only_user && cert.is_ca == Some(true)) || (idp.only_ca && cert.is_ca != Some(true)) {
        return CrlVerdict::NotApplicable;
    }
    if let Some(why) = &crl.unusable {
        return CrlVerdict::Unusable(why.clone());
    }
    // The signature: the certificate's issuer, or an indirect CRL issuer
    // that issuer certified with cRLSign.
    let signed = if direct && crl.issuer == ca.subject {
        if !ca.may_sign_crls() {
            Err("the issuer may not sign CRLs".to_string())
        } else {
            crl.verify(ca, min_bits)
        }
    } else {
        let mut last = Err("the CRL issuer's certificate is missing".to_string());
        for c in pool {
            let Ok(s) = Cert::parse(c) else { continue };
            if s.subject != crl.issuer.as_slice() || s.key_usage.is_none() || !s.may_sign_crls() {
                continue;
            }
            if !signed_by(&s, ca) || !s.valid_at(crl.this_update) {
                continue;
            }
            last = crl.verify(&s, min_bits);
            if last.is_ok() {
                break;
            }
        }
        last
    };
    if let Err(e) = signed {
        return CrlVerdict::Unusable(e);
    }
    match crl.lookup(cert.issuer, cert.serial_norm()) {
        Some(e) => CrlVerdict::Listed { at: e.at, reason: e.reason },
        None => CrlVerdict::NotListed { partial: idp.only_some_reasons },
    }
}

/// Whether `issuer` signed `child` (name, key identifier and signature).
pub fn signed_by(child: &Cert<'_>, issuer: &Cert<'_>) -> bool {
    if child.issuer != issuer.subject {
        return false;
    }
    if let (Some(a), Some(s)) = (child.authority_key_id, issuer.subject_key_id) {
        if a != s {
            return false;
        }
    }
    matches!(crypto::verify(issuer.spki, &child.sig_alg, DigestAlg::Sha256, child.tbs, child.signature), Ok(Ok(_)))
}

// ------------------------------------------------------------------ OCSP

const OID_OCSP_BASIC: &str = "1.3.6.1.5.5.7.48.1.1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponderId {
    ByName(Vec<u8>),
    /// SHA-1 of the responder's subjectPublicKey bits.
    ByKey(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleStatus {
    Good,
    Revoked { at: i64, reason: Option<Reason> },
    Unknown,
}

/// One SingleResponse.
#[derive(Debug, Clone)]
pub struct Single {
    pub hash: Option<DigestAlg>,
    pub name_hash: Vec<u8>,
    pub key_hash: Vec<u8>,
    /// Without leading zeros.
    pub serial: Vec<u8>,
    pub status: SingleStatus,
    pub this_update: i64,
    pub next_update: Option<i64>,
    pub archive_cutoff: Option<i64>,
    pub unusable: Option<String>,
}

/// A BasicOCSPResponse.
#[derive(Debug, Clone)]
pub struct Ocsp {
    raw: Vec<u8>,
    tbs: Range<usize>,
    sig_alg: Range<usize>,
    signature: Vec<u8>,
    pub responder: ResponderId,
    pub produced_at: i64,
    pub responses: Vec<Single>,
    /// Certificates in the response (the responder's, usually).
    pub certs: Vec<Vec<u8>>,
    pub unusable: Option<String>,
}

impl Ocsp {
    /// Parse an OCSPResponse (what /DSS /OCSPs and the CMS attributes hold)
    /// or a bare BasicOCSPResponse.
    pub fn parse(der: &[u8]) -> Result<Ocsp, Error> {
        if der.len() > MAX_OCSP_LEN {
            return Err(Error::Unsupported("an OCSP response this large".into()));
        }
        let top = asn1::first(der)?;
        let mut r = top.reader();
        // OCSPResponse ::= SEQUENCE { responseStatus ENUMERATED, responseBytes [0] EXPLICIT ... }
        if r.peek_tag() == Some(0x0a) {
            let status = enumerated(&r.next()?).ok_or(Error::Malformed("bad OCSP response status"))?;
            if status != 0 {
                return Err(Error::Unsupported(format!("an unsuccessful OCSP response (status {status})")));
            }
            let bytes = r.expect(asn1::ctx(0))?;
            let rb = asn1::first(bytes.value)?;
            let mut b = rb.reader();
            let ty = b.expect(asn1::OID)?.oid()?;
            if ty != OID_OCSP_BASIC {
                return Err(Error::Unsupported(format!("OCSP response type {ty}")));
            }
            let inner = b.expect(asn1::OCTET_STRING)?.octets()?;
            return Self::parse_basic(&inner);
        }
        Self::parse_basic(top.raw)
    }

    fn parse_basic(der: &[u8]) -> Result<Ocsp, Error> {
        let raw = asn1::first(der)?.raw.to_vec();
        let top = asn1::first(&raw)?;
        let mut r = top.reader();
        let tbs = r.expect(asn1::SEQUENCE)?;
        let sig_alg = r.expect(asn1::SEQUENCE)?;
        let signature = r.expect(asn1::BIT_STRING)?.bits()?.to_vec();
        let mut certs = Vec::new();
        if let Some(c) = r.optional(asn1::ctx(0))? {
            let list = asn1::first(c.value)?;
            let mut cr = list.reader();
            while !cr.is_empty() {
                certs.push(cr.next()?.raw.to_vec());
            }
        }
        let mut t = tbs.reader();
        if let Some(v) = t.optional(asn1::ctx(0))? {
            if asn1::first(v.value)?.small_uint()? != 0 {
                return Err(Error::Unsupported("an unknown OCSP response version".into()));
            }
        }
        let rid = t.next()?;
        let responder = match rid.tag {
            0xa1 => ResponderId::ByName(asn1::first(rid.value)?.raw.to_vec()),
            0xa2 => ResponderId::ByKey(asn1::first(rid.value)?.octets()?),
            _ => return Err(Error::Malformed("bad OCSP responder identifier")),
        };
        let produced_at = asn1::time(&t.expect(asn1::GENERALIZED_TIME)?)?;
        let list = t.expect(asn1::SEQUENCE)?;
        let mut unusable = None;
        if let Some(exts) = t.optional(asn1::ctx(1))? {
            for (oid, critical, _) in extensions(&asn1::first(exts.value)?)? {
                // nonce, extended revoke: nothing to process.
                if critical && !matches!(oid.as_str(), "1.3.6.1.5.5.7.48.1.2" | "1.3.6.1.5.5.7.48.1.9") {
                    unusable = Some(format!("the critical OCSP extension {oid} is not supported"));
                }
            }
        }
        let mut responses = Vec::new();
        let mut lr = list.reader();
        while !lr.is_empty() {
            responses.push(parse_single(&lr.next()?)?);
        }
        Ok(Ocsp {
            tbs: range_of(&raw, tbs.raw),
            sig_alg: range_of(&raw, sig_alg.raw),
            signature,
            responder,
            produced_at,
            responses,
            certs,
            unusable,
            raw: raw.clone(),
        })
    }

    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// Whether `c` is the certificate the responder identifier names.
    pub fn names(&self, c: &Cert<'_>) -> bool {
        match &self.responder {
            ResponderId::ByName(n) => n.as_slice() == c.subject,
            ResponderId::ByKey(k) => c.public_key_bits().is_some_and(|b| DigestAlg::Sha1.digest(&[b]) == *k),
        }
    }

    pub fn verify(&self, signer: &Cert<'_>, min_bits: usize) -> Result<(), String> {
        verify_by(signer, &self.raw[self.sig_alg.clone()], &self.raw[self.tbs.clone()], &self.signature, min_bits)
    }

    /// The response for `cert` issued by `ca`.
    pub fn single_for(&self, cert: &Cert<'_>, ca: &Cert<'_>) -> Option<&Single> {
        let key = ca.public_key_bits()?;
        self.responses.iter().find(|s| {
            let Some(h) = s.hash else { return false };
            s.serial == cert.serial_norm() && s.name_hash == h.digest(&[cert.issuer]) && s.key_hash == h.digest(&[key])
        })
    }
}

fn parse_single(t: &Tlv<'_>) -> Result<Single, Error> {
    let mut r = t.reader();
    let id = r.expect(asn1::SEQUENCE)?;
    let mut ir = id.reader();
    let hash = crypto::digest_of(&AlgId::parse(&ir.next()?)?).ok();
    let name_hash = ir.expect(asn1::OCTET_STRING)?.value.to_vec();
    let key_hash = ir.expect(asn1::OCTET_STRING)?.value.to_vec();
    let serial = x509::strip_zeros(ir.expect(asn1::INTEGER)?.value).to_vec();
    let st = r.next()?;
    let status = match st.tag {
        0x80 => SingleStatus::Good,
        0xa1 => {
            let mut sr = st.reader();
            let at = asn1::time(&sr.expect(asn1::GENERALIZED_TIME)?)?;
            let reason = match sr.optional(asn1::ctx(0))? {
                Some(x) => asn1::first(x.value).ok().and_then(|t| enumerated(&t)).map(Reason::from_code),
                None => None,
            };
            SingleStatus::Revoked { at, reason }
        }
        0x82 => SingleStatus::Unknown,
        _ => return Err(Error::Malformed("bad OCSP certificate status")),
    };
    let this_update = asn1::time(&r.expect(asn1::GENERALIZED_TIME)?)?;
    let mut next_update = None;
    if let Some(n) = r.optional(asn1::ctx(0))? {
        next_update = Some(asn1::time(&asn1::first(n.value)?)?);
    }
    let mut archive_cutoff = None;
    let mut unusable = None;
    if let Some(exts) = r.optional(asn1::ctx(1))? {
        for (oid, critical, value) in extensions(&asn1::first(exts.value)?)? {
            match oid.as_str() {
                "1.3.6.1.5.5.7.48.1.6" => archive_cutoff = asn1::first(value).and_then(|t| asn1::time(&t)).ok(),
                "1.3.6.1.5.5.7.48.1.3" => {} // CRL references
                _ if critical => unusable = Some(format!("the critical OCSP extension {oid} is not supported")),
                _ => {}
            }
        }
    }
    Ok(Single { hash, name_hash, key_hash, serial, status, this_update, next_update, archive_cutoff, unusable })
}

// ------------------------------------------------------------- evaluation

/// Revocation data from all sources, and certificates that may be OCSP
/// responders or CRL issuers.
#[derive(Default)]
pub struct RevocationStore {
    /// With the source and, for /DSS data, the offset of its stream.
    pub crls: Vec<(Crl, RevocationSource, Option<usize>)>,
    pub ocsps: Vec<(Ocsp, RevocationSource, Option<usize>)>,
    /// Untrusted certificates (responders, CRL issuers, intermediates).
    pub certs: Vec<Vec<u8>>,
    /// Data that could not be read (source, reason).
    pub unreadable: Vec<(RevocationSource, String)>,
}

impl RevocationStore {
    pub fn add_crl(&mut self, der: &[u8], src: RevocationSource) {
        self.add_crl_at(der, src, None)
    }

    pub fn add_crl_at(&mut self, der: &[u8], src: RevocationSource, offset: Option<usize>) {
        match Crl::parse(der) {
            Ok(c) => {
                if !self.crls.iter().any(|(x, _, _)| x.raw == c.raw) {
                    self.crls.push((c, src, offset));
                }
            }
            Err(e) => self.unreadable.push((src, format!("CRL: {e}"))),
        }
    }

    pub fn add_ocsp(&mut self, der: &[u8], src: RevocationSource) {
        self.add_ocsp_at(der, src, None)
    }

    pub fn add_ocsp_at(&mut self, der: &[u8], src: RevocationSource, offset: Option<usize>) {
        match Ocsp::parse(der) {
            Ok(o) => {
                if !self.ocsps.iter().any(|(x, _, _)| x.raw == o.raw) {
                    for c in &o.certs {
                        self.add_cert(c);
                    }
                    self.ocsps.push((o, src, offset));
                }
            }
            Err(e) => self.unreadable.push((src, format!("OCSP: {e}"))),
        }
    }

    pub fn add_cert(&mut self, der: &[u8]) {
        if !self.certs.iter().any(|c| c == der) {
            self.certs.push(der.to_vec());
        }
    }

    /// The revocation status of `cert` (issued by `ca`) at `at`; `now` is
    /// the current time (data from the future is not used).
    pub fn status(&self, cert: &Cert<'_>, ca: &Cert<'_>, at: i64, now: i64, min_bits: usize) -> CertRevocation {
        self.status_inner(cert, ca, at, now, min_bits, true)
    }

    fn status_inner(&self, cert: &Cert<'_>, ca: &Cert<'_>, at: i64, now: i64, min_bits: usize, allow_ocsp: bool) -> CertRevocation {
        let mut out = CertRevocation::unknown(cert, at, "no revocation data for this certificate");
        let mut good: Option<CertRevocation> = None;
        let mut notes: Vec<String> = Vec::new();
        // Data issued after the certificate expired says "good" only when
        // the issuer keeps expired certificates.
        let after_expiry = |issued: i64, kept_since: Option<i64>| {
            cert.not_after.is_some_and(|na| issued > na) && !kept_since.is_some_and(|k| cert.not_after.is_some_and(|na| na >= k))
        };
        let fresh = |issued: i64, next: Option<i64>| issued >= at || next.is_some_and(|n| issued <= at && at <= n);
        let mut revoked_later: Option<(i64, Option<Reason>)> = None;

        for (crl, src, offset) in &self.crls {
            if crl.this_update > now + CLOCK_SKEW {
                notes.push("a CRL dated in the future".into());
                continue;
            }
            match crl_verdict(crl, cert, ca, &self.certs, min_bits) {
                CrlVerdict::NotApplicable => {}
                CrlVerdict::Unusable(why) => notes.push(format!("CRL: {why}")),
                CrlVerdict::Listed { at: r, reason } if r <= at => {
                    return CertRevocation {
                        status: RevocationStatus::Revoked { at: r, reason },
                        source: Some(*src),
                        kind: Some(EvidenceKind::Crl),
                        issued: Some(crl.this_update),
                        next_update: crl.next_update,
                            offset: offset.map(|o| o as u64),
                        note: None,
                        ..out
                    };
                }
                CrlVerdict::Listed { at: r, reason } => {
                    revoked_later = Some((r, reason));
                    if good.is_none() {
                        good = Some(CertRevocation {
                            status: RevocationStatus::Good,
                            source: Some(*src),
                            kind: Some(EvidenceKind::Crl),
                            issued: Some(crl.this_update),
                            next_update: crl.next_update,
                            offset: offset.map(|o| o as u64),
                            note: None,
                            ..out.clone()
                        });
                    }
                }
                CrlVerdict::NotListed { partial: true } => notes.push("CRL: covers only some reasons".into()),
                CrlVerdict::NotListed { .. } => {
                    if after_expiry(crl.this_update, crl.expired_certs_on_crl) {
                        notes.push("CRL: issued after the certificate expired".into());
                    } else if !fresh(crl.this_update, crl.next_update) {
                        notes.push("CRL: not current at the time checked".into());
                    } else if good.is_none() {
                        good = Some(CertRevocation {
                            status: RevocationStatus::Good,
                            source: Some(*src),
                            kind: Some(EvidenceKind::Crl),
                            issued: Some(crl.this_update),
                            next_update: crl.next_update,
                            offset: offset.map(|o| o as u64),
                            note: None,
                            ..out.clone()
                        });
                    }
                }
            }
        }

        if allow_ocsp {
            for (ocsp, src, offset) in &self.ocsps {
                let Some(single) = ocsp.single_for(cert, ca) else { continue };
                if single.this_update > now + CLOCK_SKEW || ocsp.produced_at > now + CLOCK_SKEW {
                    notes.push("an OCSP response dated in the future".into());
                    continue;
                }
                if let Some(why) = ocsp.unusable.as_ref().or(single.unusable.as_ref()) {
                    notes.push(format!("OCSP: {why}"));
                    continue;
                }
                if let Err(why) = self.responder_ok(ocsp, ca, now, min_bits) {
                    notes.push(format!("OCSP: {why}"));
                    continue;
                }
                let base = CertRevocation {
                    source: Some(*src),
                    kind: Some(EvidenceKind::Ocsp),
                    issued: Some(single.this_update),
                    next_update: single.next_update,
                    offset: offset.map(|o| o as u64),
                    note: None,
                    ..out.clone()
                };
                match single.status {
                    SingleStatus::Revoked { at: r, reason } if r <= at => {
                        return CertRevocation { status: RevocationStatus::Revoked { at: r, reason }, ..base };
                    }
                    SingleStatus::Revoked { at: r, reason } => {
                        revoked_later = Some((r, reason));
                        if good.is_none() {
                            good = Some(CertRevocation { status: RevocationStatus::Good, ..base });
                        }
                    }
                    SingleStatus::Unknown => notes.push("OCSP: the responder does not know the certificate".into()),
                    SingleStatus::Good => {
                        if after_expiry(single.this_update, single.archive_cutoff) {
                            notes.push("OCSP: issued after the certificate expired".into());
                        } else if !fresh(single.this_update, single.next_update) {
                            notes.push("OCSP: not current at the time checked".into());
                        } else if good.is_none() {
                            good = Some(CertRevocation { status: RevocationStatus::Good, ..base });
                        }
                    }
                }
            }
        }
        if let Some(mut g) = good {
            g.revoked_later = revoked_later;
            return g;
        }
        if !notes.is_empty() {
            notes.dedup();
            out.note = Some(notes.join("; "));
        }
        out
    }

    /// Whether the OCSP response was signed by `ca` or by a responder `ca`
    /// authorised (RFC 6960 4.2.2.2).
    fn responder_ok(&self, ocsp: &Ocsp, ca: &Cert<'_>, now: i64, min_bits: usize) -> Result<(), String> {
        if ocsp.names(ca) {
            return ocsp.verify(ca, min_bits);
        }
        let mut why = "the responder's certificate is missing".to_string();
        for raw in ocsp.certs.iter().chain(self.certs.iter()) {
            let Ok(r) = Cert::parse(raw) else { continue };
            if !ocsp.names(&r) {
                continue;
            }
            if !signed_by(&r, ca) {
                why = "the responder was not authorised by the certificate's issuer".into();
                continue;
            }
            if !r.ext_key_usage.as_ref().is_some_and(|l| l.iter().any(|o| o == x509::EKU_OCSP_SIGNING)) || !r.may_sign() {
                why = "the responder's certificate is not for OCSP signing".into();
                continue;
            }
            if !r.valid_at(ocsp.produced_at) {
                why = "the responder's certificate was not valid when it answered".into();
                continue;
            }
            if let Err(e) = ocsp.verify(&r, min_bits) {
                why = e;
                continue;
            }
            if r.ocsp_no_check {
                return Ok(());
            }
            // The responder's own status, from CRLs only (no OCSP loops).
            let st = self.status_inner(&r, ca, ocsp.produced_at, now, min_bits, false);
            return match st.status {
                RevocationStatus::Good => Ok(()),
                RevocationStatus::Revoked { .. } => Err("the responder's certificate is revoked".into()),
                RevocationStatus::Unknown => Err("the responder's own revocation status is unknown".into()),
            };
        }
        Err(why)
    }

    /// Download revocation data for `cert` (issued by `ca`) through
    /// `fetch`: OCSP from its authority information access, else CRLs from
    /// its distribution points. Only http and https addresses are used.
    pub fn fetch_for(&mut self, cert: &Cert<'_>, ca: &Cert<'_>, fetch: &dyn crate::policy::Fetch) -> Vec<String> {
        let mut log = Vec::new();
        for url in &cert.ocsp_urls {
            if !crate::policy::fetchable(url) {
                log.push(format!("not fetched (not http): {url}"));
                continue;
            }
            let Some(req) = ocsp_request(cert, ca) else { continue };
            let r = crate::policy::FetchRequest {
                url,
                body: Some(&req),
                content_type: Some("application/ocsp-request"),
                max_len: MAX_OCSP_LEN,
                timeout: std::time::Duration::from_secs(10),
            };
            match fetch.fetch(&r) {
                Ok(b) if b.len() <= MAX_OCSP_LEN => {
                    let before = self.ocsps.len();
                    self.add_ocsp(&b, RevocationSource::Online);
                    if self.ocsps.len() > before {
                        log.push(format!("OCSP from {url}"));
                        return log;
                    }
                }
                Ok(_) => log.push(format!("too large: {url}")),
                Err(e) => log.push(format!("{url}: {e}")),
            }
        }
        for url in cert.crl_dps.iter().flat_map(|d| d.urls.iter()) {
            if !crate::policy::fetchable(url) {
                log.push(format!("not fetched (not http): {url}"));
                continue;
            }
            let r = crate::policy::FetchRequest {
                url,
                body: None,
                content_type: None,
                max_len: MAX_CRL_LEN,
                timeout: std::time::Duration::from_secs(20),
            };
            match fetch.fetch(&r) {
                Ok(b) if b.len() <= MAX_CRL_LEN => {
                    self.add_crl(&b, RevocationSource::Online);
                    log.push(format!("CRL from {url}"));
                    return log;
                }
                Ok(_) => log.push(format!("too large: {url}")),
                Err(e) => log.push(format!("{url}: {e}")),
            }
        }
        log
    }
}

/// An OCSPRequest for one certificate (CertID with SHA-1, as responders
/// universally support; no nonce, no signature).
pub fn ocsp_request(cert: &Cert<'_>, ca: &Cert<'_>) -> Option<Vec<u8>> {
    use asn1::{null, octets, oid, seq, tlv};
    let key = ca.public_key_bits()?;
    let mut serial = cert.serial.to_vec();
    if serial.is_empty() {
        return None;
    }
    if serial[0] & 0x80 != 0 {
        serial.insert(0, 0);
    }
    let id = seq(&[
        &seq(&[&oid(DigestAlg::Sha1.oid()), &null()]),
        &octets(&DigestAlg::Sha1.digest(&[cert.issuer])),
        &octets(&DigestAlg::Sha1.digest(&[key])),
        &tlv(asn1::INTEGER, &serial),
    ]);
    Some(seq(&[&seq(&[&seq(&[&seq(&[&id])])])]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons() {
        assert_eq!(Reason::from_code(1), Reason::KeyCompromise);
        assert_eq!(Reason::from_code(7), Reason::Other(7));
        assert!(Reason::is_compromise(None));
        assert!(!Reason::is_compromise(Some(Reason::Superseded)));
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(Crl::parse(&[0x30, 0x00]).is_err());
        assert!(Ocsp::parse(&[0x30, 0x03, 0x0a, 0x01, 0x01]).is_err(), "malformedRequest status");
        assert!(Ocsp::parse(&[0x04, 0x00]).is_err());
    }
}
