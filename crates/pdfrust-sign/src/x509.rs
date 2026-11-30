//! X.509 certificates: the fields signature checks need, read leniently from
//! the original encoding.

use crate::asn1::{self, Reader, Tlv};
use crate::{CertInfo, Error, NameInfo};

/// An algorithm identifier: its OID and parameters.
#[derive(Debug, Clone, Copy)]
pub struct AlgId<'a> {
    pub oid: &'a [u8],
    pub params: Option<Tlv<'a>>,
}

impl<'a> AlgId<'a> {
    pub fn parse(t: &Tlv<'a>) -> Result<Self, Error> {
        if t.tag != asn1::SEQUENCE {
            return Err(Error::Malformed("expected an algorithm identifier"));
        }
        let mut r = t.reader();
        let oid = r.expect(asn1::OID)?.value;
        let params = if r.is_empty() { None } else { Some(r.next()?) };
        Ok(Self { oid, params })
    }

    pub fn dotted(&self) -> String {
        asn1::oid_string(self.oid).unwrap_or_default()
    }
}

pub struct Cert<'a> {
    pub raw: &'a [u8],
    /// The `TBSCertificate` as encoded (what the issuer signed).
    pub tbs: &'a [u8],
    pub sig_alg: AlgId<'a>,
    pub signature: &'a [u8],
    /// Contents of the serial number INTEGER.
    pub serial: &'a [u8],
    /// The issuer and subject names, whole elements.
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    pub not_before: Option<i64>,
    pub not_after: Option<i64>,
    /// SubjectPublicKeyInfo, the whole element.
    pub spki: &'a [u8],
    pub subject_key_id: Option<&'a [u8]>,
    pub authority_key_id: Option<&'a [u8]>,
    /// basicConstraints cA.
    pub is_ca: Option<bool>,
    /// basicConstraints pathLenConstraint.
    pub path_len: Option<u64>,
    /// keyUsage bits (bit 0 = digitalSignature is the highest bit of the first octet).
    /// An unreadable keyUsage reads as empty (allows nothing).
    pub key_usage: Option<&'a [u8]>,
    /// extKeyUsage purposes (dotted OIDs); an unreadable one reads as empty.
    pub ext_key_usage: Option<Vec<String>>,
    pub ext_key_usage_critical: bool,
    /// A nameConstraints extension is present (not enforced here).
    pub name_constraints: bool,
    /// A critical extension this reader does not process, or an extension
    /// that appears twice: the certificate must not be relied on.
    pub unhandled_critical: bool,
    pub qualified: bool,
    pub qscd: bool,
    pub qc_types: Vec<crate::QcType>,
    /// cRLDistributionPoints (an unreadable one reads as empty).
    pub crl_dps: Vec<DistPoint<'a>>,
    /// authorityInfoAccess: OCSP responder and CA issuer URLs.
    pub ocsp_urls: Vec<String>,
    pub ca_issuer_urls: Vec<String>,
    /// id-pkix-ocsp-nocheck: an OCSP responder certificate whose own status
    /// is not checked.
    pub ocsp_no_check: bool,
    /// certificatePolicies (dotted OIDs); `None` without the extension.
    pub policies: Option<Vec<String>>,
    /// policyMappings (issuer domain, subject domain).
    pub policy_mappings: Vec<(String, String)>,
    /// policyConstraints (requireExplicitPolicy, inhibitPolicyMapping).
    pub policy_constraints: Option<(Option<u64>, Option<u64>)>,
    /// inhibitAnyPolicy SkipCerts.
    pub inhibit_any_policy: Option<u64>,
    /// A policy extension that could not be read: the policy checks treat
    /// it in the strictest way.
    pub policy_unreadable: bool,
}

/// One entry of cRLDistributionPoints.
#[derive(Debug, Clone, Default)]
pub struct DistPoint<'a> {
    /// fullName GeneralName elements, whole (compared as encoded).
    pub names: Vec<&'a [u8]>,
    /// The URIs among them.
    pub urls: Vec<String>,
    /// nameRelativeToCRLIssuer is used (not supported for matching).
    pub relative: bool,
    /// The reasons this point is for (bits), if limited.
    pub reasons: Option<&'a [u8]>,
    /// cRLIssuer directory names (whole Name elements): an indirect CRL.
    pub crl_issuer: Vec<&'a [u8]>,
}

const OID_SKI: &str = "2.5.29.14";
const OID_KEY_USAGE: &str = "2.5.29.15";
const OID_BASIC_CONSTRAINTS: &str = "2.5.29.19";
const OID_AKI: &str = "2.5.29.35";
const OID_EKU: &str = "2.5.29.37";
const OID_NAME_CONSTRAINTS: &str = "2.5.29.30";
const OID_QC_STATEMENTS: &str = "1.3.6.1.5.5.7.1.3";
const OID_QC_COMPLIANCE: &str = "0.4.0.1862.1.1";
const OID_QC_SSCD: &str = "0.4.0.1862.1.4";
const OID_QC_TYPE: &str = "0.4.0.1862.1.6";
const OID_CRL_DP: &str = "2.5.29.31";
const OID_AIA: &str = "1.3.6.1.5.5.7.1.1";
const OID_OCSP_NO_CHECK: &str = "1.3.6.1.5.5.7.48.1.5";
const OID_CERT_POLICIES: &str = "2.5.29.32";
const OID_POLICY_MAPPINGS: &str = "2.5.29.33";
const OID_POLICY_CONSTRAINTS: &str = "2.5.29.36";
const OID_INHIBIT_ANY: &str = "2.5.29.54";
pub const ANY_POLICY: &str = "2.5.29.32.0";
pub const EKU_OCSP_SIGNING: &str = "1.3.6.1.5.5.7.3.9";

/// Extensions that may be critical without this reader processing them
/// further: names, distribution points, and the policy extensions (which
/// `trust.rs` processes).
const UNDERSTOOD: &[&str] = &[
    OID_SKI,
    OID_KEY_USAGE,
    OID_BASIC_CONSTRAINTS,
    OID_AKI,
    OID_EKU,
    OID_QC_STATEMENTS,
    "2.5.29.17",               // subjectAltName
    "2.5.29.18",               // issuerAltName
    "2.5.29.31",               // cRLDistributionPoints
    "2.5.29.46",               // freshestCRL
    "2.5.29.32",               // certificatePolicies
    "2.5.29.33",               // policyMappings
    "2.5.29.36",               // policyConstraints
    "2.5.29.54",               // inhibitAnyPolicy
    "1.3.6.1.5.5.7.1.1",       // authorityInfoAccess
    "1.3.6.1.5.5.7.1.11",      // subjectInfoAccess
    "1.3.6.1.5.5.7.48.1.5",    // OCSP no check
];

pub const EKU_ANY: &str = "2.5.29.37.0";
pub const EKU_EMAIL_PROTECTION: &str = "1.3.6.1.5.5.7.3.4";
pub const EKU_TIME_STAMPING: &str = "1.3.6.1.5.5.7.3.8";
/// id-kp-documentSigning (RFC 9336).
pub const EKU_DOCUMENT_SIGNING: &str = "1.3.6.1.5.5.7.3.36";
/// Adobe Authentic Documents Trust.
pub const EKU_ADOBE_DOCUMENT: &str = "1.2.840.113583.1.1.5";
/// Microsoft Document Signing.
pub const EKU_MS_DOCUMENT: &str = "1.3.6.1.4.1.311.10.3.12";

impl<'a> Cert<'a> {
    pub fn parse(raw: &'a [u8]) -> Result<Self, Error> {
        let cert = asn1::first(raw)?;
        if cert.tag != asn1::SEQUENCE {
            return Err(Error::Malformed("certificate is not a sequence"));
        }
        let mut r = cert.reader();
        let tbs = r.expect(asn1::SEQUENCE)?;
        let sig_alg = AlgId::parse(&r.next()?)?;
        let signature = r.expect(asn1::BIT_STRING)?.bits()?;

        let mut t = tbs.reader();
        t.optional(asn1::ctx(0))?; // version
        let serial = t.expect(asn1::INTEGER)?.value;
        t.next()?; // signature algorithm (repeated)
        let issuer = t.expect(asn1::SEQUENCE)?.raw;
        let validity = t.expect(asn1::SEQUENCE)?;
        let mut v = validity.reader();
        let not_before = v.next().ok().and_then(|x| asn1::time(&x).ok());
        let not_after = v.next().ok().and_then(|x| asn1::time(&x).ok());
        let subject = t.expect(asn1::SEQUENCE)?.raw;
        let spki = t.expect(asn1::SEQUENCE)?.raw;
        let mut c = Cert {
            raw: cert.raw,
            tbs: tbs.raw,
            sig_alg,
            signature,
            serial,
            issuer,
            subject,
            not_before,
            not_after,
            spki,
            subject_key_id: None,
            authority_key_id: None,
            is_ca: None,
            path_len: None,
            key_usage: None,
            ext_key_usage: None,
            ext_key_usage_critical: false,
            name_constraints: false,
            unhandled_critical: false,
            qualified: false,
            qscd: false,
            qc_types: Vec::new(),
            crl_dps: Vec::new(),
            ocsp_urls: Vec::new(),
            ca_issuer_urls: Vec::new(),
            ocsp_no_check: false,
            policies: None,
            policy_mappings: Vec::new(),
            policy_constraints: None,
            inhibit_any_policy: None,
            policy_unreadable: false,
        };
        // issuerUniqueID [1], subjectUniqueID [2], extensions [3].
        let mut seen: Vec<String> = Vec::new();
        while !t.is_empty() {
            let e = t.next()?;
            if e.tag != asn1::ctx(3) {
                continue;
            }
            let list = asn1::first(e.value)?;
            let mut exts = list.reader();
            while !exts.is_empty() {
                let ext = exts.next()?;
                let mut x = ext.reader();
                let oid = x.expect(asn1::OID)?.oid()?;
                let critical = x.optional(asn1::BOOLEAN)?.is_some_and(|b| b.value.first().is_some_and(|&v| v != 0));
                let value = x.expect(asn1::OCTET_STRING)?.value;
                if seen.contains(&oid) || (critical && !UNDERSTOOD.contains(&oid.as_str())) {
                    c.unhandled_critical = true;
                }
                seen.push(oid.clone());
                c.extension(&oid, critical, value);
            }
        }
        Ok(c)
    }

    fn extension(&mut self, oid: &str, critical: bool, value: &'a [u8]) {
        match oid {
            OID_SKI => self.subject_key_id = asn1::first(value).ok().filter(|t| t.tag == asn1::OCTET_STRING).map(|t| t.value),
            OID_AKI => {
                // SEQUENCE { keyIdentifier [0] IMPLICIT OCTET STRING OPTIONAL, ... }
                if let Ok(s) = asn1::first(value) {
                    let mut r = s.reader();
                    if let Ok(Some(k)) = r.optional(asn1::ctx_prim(0)) {
                        self.authority_key_id = Some(k.value);
                    }
                }
            }
            OID_BASIC_CONSTRAINTS => {
                // SEQUENCE { cA BOOLEAN DEFAULT FALSE, pathLenConstraint INTEGER OPTIONAL }
                match asn1::first(value).ok().filter(|s| s.tag == asn1::SEQUENCE) {
                    Some(s) => {
                        let mut r = s.reader();
                        let ca = r.optional(asn1::BOOLEAN).ok().flatten().is_some_and(|b| b.value.first().is_some_and(|&v| v != 0));
                        self.is_ca = Some(ca);
                        match r.optional(asn1::INTEGER) {
                            Ok(Some(n)) => match n.small_uint() {
                                Ok(n) => self.path_len = Some(n),
                                // Unreadable: allow no CA below.
                                Err(_) => self.path_len = Some(0),
                            },
                            Ok(None) => {}
                            Err(_) => self.path_len = Some(0),
                        }
                    }
                    // Unreadable: not a CA.
                    None => self.is_ca = Some(false),
                }
            }
            // Unreadable: allows nothing.
            OID_KEY_USAGE => self.key_usage = Some(asn1::first(value).ok().and_then(|t| t.bits().ok()).unwrap_or(&[])),
            OID_EKU => {
                // SEQUENCE OF KeyPurposeId
                let mut list = Vec::new();
                let ok = asn1::first(value).ok().filter(|s| s.tag == asn1::SEQUENCE).is_some_and(|s| {
                    let mut r = s.reader();
                    while !r.is_empty() {
                        match r.next().and_then(|o| o.oid()) {
                            Ok(o) => list.push(o),
                            Err(_) => return false,
                        }
                    }
                    true
                });
                self.ext_key_usage = Some(if ok { list } else { Vec::new() });
                self.ext_key_usage_critical = critical;
            }
            OID_NAME_CONSTRAINTS => self.name_constraints = true,
            OID_CRL_DP => self.crl_dps = parse_dps(value).unwrap_or_default(),
            OID_AIA => {
                if let Ok(s) = asn1::first(value) {
                    let mut r = s.reader();
                    while let Ok(ad) = r.next() {
                        let mut a = ad.reader();
                        let (Ok(method), Ok(loc)) = (a.next().and_then(|o| o.oid()), a.next()) else { continue };
                        let Some(url) = uri(&loc) else { continue };
                        match method.as_str() {
                            "1.3.6.1.5.5.7.48.1" => self.ocsp_urls.push(url),
                            "1.3.6.1.5.5.7.48.2" => self.ca_issuer_urls.push(url),
                            _ => {}
                        }
                    }
                }
            }
            OID_OCSP_NO_CHECK => self.ocsp_no_check = true,
            OID_CERT_POLICIES => {
                let mut list = Vec::new();
                let ok = asn1::first(value).ok().filter(|s| s.tag == asn1::SEQUENCE).is_some_and(|s| {
                    let mut r = s.reader();
                    while !r.is_empty() {
                        match r.next().and_then(|pi| pi.reader().next()).and_then(|o| o.oid()) {
                            Ok(o) => list.push(o),
                            Err(_) => return false,
                        }
                    }
                    true
                });
                if !ok {
                    self.policy_unreadable = true;
                }
                self.policies = Some(list);
            }
            OID_POLICY_MAPPINGS => {
                let ok = asn1::first(value).ok().filter(|s| s.tag == asn1::SEQUENCE).is_some_and(|s| {
                    let mut r = s.reader();
                    while !r.is_empty() {
                        let Ok(m) = r.next() else { return false };
                        let mut mr = m.reader();
                        match (mr.next().and_then(|o| o.oid()), mr.next().and_then(|o| o.oid())) {
                            (Ok(a), Ok(b)) => self.policy_mappings.push((a, b)),
                            _ => return false,
                        }
                    }
                    true
                });
                if !ok {
                    self.policy_unreadable = true;
                }
            }
            OID_POLICY_CONSTRAINTS => {
                // SEQUENCE { requireExplicitPolicy [0] IMPLICIT INTEGER OPTIONAL,
                //            inhibitPolicyMapping [1] IMPLICIT INTEGER OPTIONAL }
                let skip = |t: &Tlv<'_>| -> Option<u64> {
                    let v = t.value;
                    (!v.is_empty() && v.len() <= 8 && v[0] & 0x80 == 0).then(|| v.iter().fold(0u64, |a, &b| (a << 8) | b as u64))
                };
                let parsed = asn1::first(value).ok().filter(|s| s.tag == asn1::SEQUENCE).and_then(|s| {
                    let mut r = s.reader();
                    let mut req = None;
                    let mut inh = None;
                    while !r.is_empty() {
                        let t = r.next().ok()?;
                        match t.tag {
                            0x80 => req = Some(skip(&t)?),
                            0x81 => inh = Some(skip(&t)?),
                            _ => return None,
                        }
                    }
                    Some((req, inh))
                });
                match parsed {
                    Some(p) => self.policy_constraints = Some(p),
                    None => {
                        // Unreadable: the strictest reading.
                        self.policy_unreadable = true;
                        self.policy_constraints = Some((Some(0), Some(0)));
                    }
                }
            }
            OID_INHIBIT_ANY => {
                self.inhibit_any_policy = Some(match asn1::first(value).and_then(|t| t.small_uint()) {
                    Ok(n) => n,
                    Err(_) => {
                        self.policy_unreadable = true;
                        0
                    }
                })
            }
            OID_QC_STATEMENTS => {
                // SEQUENCE OF QCStatement { statementId OID, statementInfo ANY OPTIONAL }
                if let Ok(s) = asn1::first(value) {
                    let mut r = s.reader();
                    while let Ok(st) = r.next() {
                        let mut sr = st.reader();
                        let id = sr.next().ok().and_then(|o| o.oid().ok());
                        match id.as_deref() {
                            Some(OID_QC_COMPLIANCE) => self.qualified = true,
                            Some(OID_QC_SSCD) => self.qscd = true,
                            Some(OID_QC_TYPE) => {
                                // QcType ::= SEQUENCE OF OBJECT IDENTIFIER
                                if let Ok(types) = sr.next() {
                                    let mut tr = types.reader();
                                    while let Ok(o) = tr.next() {
                                        let ty = match o.oid().ok().as_deref() {
                                            Some("0.4.0.1862.1.6.1") => crate::QcType::ESign,
                                            Some("0.4.0.1862.1.6.2") => crate::QcType::ESeal,
                                            Some("0.4.0.1862.1.6.3") => crate::QcType::Web,
                                            _ => continue,
                                        };
                                        if !self.qc_types.contains(&ty) {
                                            self.qc_types.push(ty);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether the key usage (if present) allows signatures (digitalSignature
    /// or nonRepudiation).
    pub fn may_sign(&self) -> bool {
        self.key_usage.is_none_or(|b| b.first().is_some_and(|&v| v & 0xc0 != 0))
    }

    /// Whether the extended key usage (if present) allows signing documents:
    /// any purpose, e-mail protection (S/MIME, what most personal signing
    /// certificates carry) or one of the document-signing purposes. A
    /// certificate only for e.g. TLS servers is not a document signer.
    pub fn may_sign_documents(&self) -> bool {
        self.ext_key_usage.as_ref().is_none_or(|l| {
            l.iter().any(|o| {
                [EKU_ANY, EKU_EMAIL_PROTECTION, EKU_DOCUMENT_SIGNING, EKU_ADOBE_DOCUMENT, EKU_MS_DOCUMENT].contains(&o.as_str())
            })
        })
    }

    /// Whether this is a time-stamping authority's certificate (RFC 3161
    /// 2.3: a critical extended key usage with id-kp-timeStamping).
    pub fn is_tsa(&self) -> bool {
        self.ext_key_usage_critical && self.ext_key_usage.as_ref().is_some_and(|l| l.iter().any(|o| o == EKU_TIME_STAMPING))
    }

    /// Whether the key usage (if present) allows signing certificates.
    pub fn may_sign_certs(&self) -> bool {
        self.key_usage.is_none_or(|b| b.first().is_some_and(|&v| v & 0x04 != 0))
    }

    /// Whether the key usage (if present) allows signing CRLs (cRLSign).
    pub fn may_sign_crls(&self) -> bool {
        self.key_usage.is_none_or(|b| b.first().is_some_and(|&v| v & 0x02 != 0))
    }

    /// Whether the extended key usage (if present) allows `purpose` (or any
    /// purpose).
    pub fn eku_allows(&self, purposes: &[&str]) -> bool {
        self.ext_key_usage.as_ref().is_none_or(|l| l.iter().any(|o| o == EKU_ANY || purposes.contains(&o.as_str())))
    }

    /// The subjectPublicKey bits (what OCSP key hashes and key identifiers
    /// are computed over).
    pub fn public_key_bits(&self) -> Option<&'a [u8]> {
        let s = asn1::first(self.spki).ok()?;
        let mut r = s.reader();
        r.next().ok()?;
        r.expect(asn1::BIT_STRING).ok()?.bits().ok()
    }

    /// Within the validity period at `at`; an unreadable validity is not.
    pub fn valid_at(&self, at: i64) -> bool {
        self.not_before.is_some_and(|t| t <= at) && self.not_after.is_some_and(|t| at <= t)
    }

    /// Serial number without leading zero octets.
    pub fn serial_norm(&self) -> &'a [u8] {
        strip_zeros(self.serial)
    }

    pub fn info(&self) -> CertInfo {
        CertInfo {
            subject: name_info(self.subject),
            issuer: name_info(self.issuer),
            serial: hex(self.serial.strip_prefix(&[0]).filter(|s| !s.is_empty()).unwrap_or(self.serial)),
            not_before: self.not_before,
            not_after: self.not_after,
            qualified: self.qualified,
            qscd: self.qscd,
            qc_types: self.qc_types.clone(),
        }
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// An INTEGER's contents without leading zero octets (for comparing serials).
pub fn strip_zeros(s: &[u8]) -> &[u8] {
    let n = s.iter().take_while(|&&b| b == 0).count();
    &s[n..]
}

/// The URI of a GeneralName ([6] IA5String), if it is one.
pub fn uri(t: &Tlv<'_>) -> Option<String> {
    (t.tag == asn1::ctx_prim(6)).then(|| String::from_utf8_lossy(t.value).into_owned())
}

/// The elements of GeneralNames (an IMPLICIT [n] SEQUENCE OF GeneralName).
pub fn general_names<'a>(t: &Tlv<'a>) -> Vec<Tlv<'a>> {
    let mut out = Vec::new();
    let mut r = t.reader();
    while let Ok(n) = r.next() {
        out.push(n);
    }
    out
}

/// The Name inside a directoryName GeneralName ([4] EXPLICIT Name).
pub fn directory_name<'a>(t: &Tlv<'a>) -> Option<&'a [u8]> {
    (t.tag == asn1::ctx(4)).then(|| asn1::first(t.value).ok().map(|n| n.raw)).flatten()
}

/// cRLDistributionPoints.
fn parse_dps(value: &[u8]) -> Result<Vec<DistPoint<'_>>, Error> {
    let s = asn1::first(value)?;
    let mut out = Vec::new();
    let mut r = s.reader();
    while !r.is_empty() {
        let dp = r.next()?;
        out.push(parse_dist_point(&dp)?);
    }
    Ok(out)
}

/// The `[0]` distributionPoint field (of a DistributionPoint or an
/// IssuingDistributionPoint): a DistributionPointName CHOICE, so explicitly
/// tagged.
pub fn dp_name<'a>(f: &Tlv<'a>, d: &mut DistPoint<'a>) -> Result<(), Error> {
    let name = asn1::first(f.value)?;
    match name.tag {
        0xa0 => {
            for n in general_names(&name) {
                if let Some(u) = uri(&n) {
                    d.urls.push(u);
                }
                d.names.push(n.raw);
            }
        }
        _ => d.relative = true,
    }
    Ok(())
}

/// A DistributionPoint.
pub fn parse_dist_point<'a>(dp: &Tlv<'a>) -> Result<DistPoint<'a>, Error> {
    let mut d = DistPoint::default();
    let mut r = dp.reader();
    while !r.is_empty() {
        let f = r.next()?;
        match f.tag {
            0xa0 => dp_name(&f, &mut d)?,
            0x81 => d.reasons = Some(f.value.get(1..).unwrap_or_default()),
            0xa2 => {
                for n in general_names(&f) {
                    if let Some(dn) = directory_name(&n) {
                        d.crl_issuer.push(dn);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(d)
}

/// Read the attributes of a distinguished name (a whole `Name` element).
pub fn name_info(raw: &[u8]) -> NameInfo {
    let mut n = NameInfo::default();
    let mut parts: Vec<String> = Vec::new();
    let Ok(name) = asn1::first(raw) else { return n };
    let mut rdns = name.reader();
    while let Ok(rdn) = rdns.next() {
        let mut atvs = rdn.reader();
        while let Ok(atv) = atvs.next() {
            let mut r: Reader = atv.reader();
            let (Ok(oid), Ok(value)) = (r.next().and_then(|o| o.oid()), r.next()) else { continue };
            let Some(text) = asn1::text(&value) else { continue };
            let (key, slot): (&str, Option<&mut Option<String>>) = match oid.as_str() {
                "2.5.4.3" => ("CN", Some(&mut n.common_name)),
                "2.5.4.10" => ("O", Some(&mut n.organization)),
                "2.5.4.11" => ("OU", Some(&mut n.organizational_unit)),
                "2.5.4.97" => ("organizationIdentifier", Some(&mut n.organization_id)),
                "2.5.4.42" => ("GN", Some(&mut n.given_name)),
                "2.5.4.4" => ("SN", Some(&mut n.surname)),
                "2.5.4.5" => ("serialNumber", Some(&mut n.serial_number)),
                "2.5.4.6" => ("C", Some(&mut n.country)),
                "1.2.840.113549.1.9.1" => ("E", Some(&mut n.email)),
                "2.5.4.7" => ("L", None),
                "2.5.4.8" => ("ST", None),
                _ => ("", None),
            };
            if let Some(slot) = slot {
                if slot.is_none() {
                    *slot = Some(text.clone());
                }
            }
            let key = if key.is_empty() { oid.as_str() } else { key };
            parts.push(format!("{key}={text}"));
        }
    }
    // RFC 4514 lists the most specific part first.
    parts.reverse();
    n.full = parts.join(", ");
    n
}
