//! Long-term validation: the validation data embedded in the document (the
//! catalog's `/DSS` with `/Certs`, `/CRLs`, `/OCSPs` and per-signature
//! `/VRI`, the signed attribute adbe-revocationInfoArchival, the
//! certificates and CRLs of each SignedData), the revocation status of
//! every certificate of every chain at its validation time, proof of
//! existence from time-stamps (archive time-stamp chains: each document
//! time-stamp protects the revision before it, its /DSS included), and the
//! PAdES level of each signature.
//!
//! The validation time of a signature is the earliest time a trusted
//! time-stamp proves it existed: its signature time-stamp, or a later
//! document time-stamp (which covers it); else now. A document time-stamp's
//! (and a signature time-stamp's) authority is checked at the time it
//! stamped, or with [`TimestampRule::Strict`] at the time the next trusted
//! document time-stamp proves it existed (else now).
//!
//! Embedded data is untrusted input: certificates only serve as candidate
//! intermediates, and revocation data counts only when its signature
//! verifies with the issuer's key (see `revocation.rs`).


use hayro_syntax::object::{Array, Dict, Stream};
use hayro_syntax::Pdf;

use crate::asn1::{self, Tlv};
use crate::cms::{self, Content};
use crate::crypto::DigestAlg;
use crate::policy::{
    CheckResult, Indication, PadesLevel, Policy, RevocationMode, SignatureFormat, SignatureValidation, SubIndication, TimestampRule,
};
use crate::revocation::{CertRevocation, EvidenceKind, Reason, RevocationSource, RevocationStatus, RevocationStore};
use crate::trust::{self, ChainInput, ChainResult, Purpose, SysRevocation};
use crate::x509::Cert;
use crate::{Change, Coverage, Integrity, Kind, Report, Signature, TimeSource, Trust, TrustProblem, Validity};

/// Limits on the embedded data (hostile documents).
const MAX_ITEMS: usize = 20_000;
const MAX_STREAM: usize = 16 << 20;
const MAX_TOTAL: usize = 256 << 20;
const OID_ADBE_REVOCATION: &str = "1.2.840.113583.1.1.8";
const OID_RI_OCSP: &str = "1.3.6.1.5.5.7.16.2";

/// One item of the document security store.
struct Item {
    der: Vec<u8>,
    /// Where its stream starts in the file.
    offset: Option<usize>,
}

/// The document security store.
#[derive(Default)]
struct Dss {
    certs: Vec<Item>,
    crls: Vec<Item>,
    ocsps: Vec<Item>,
    /// VRI keys (upper-case hex SHA-1) present.
    vri: Vec<String>,
}

fn offset_in(data: &[u8], s: &[u8]) -> Option<usize> {
    let (d, p) = (data.as_ptr() as usize, s.as_ptr() as usize);
    (p >= d && p.checked_add(s.len())? <= d + data.len()).then(|| p - d)
}

impl Dss {
    fn read(pdf: &Pdf, data: &[u8]) -> Dss {
        let mut out = Dss::default();
        let Some(dss) = pdf.xref().get::<Dict>(pdf.xref().root_id()).and_then(|c| c.get::<Dict>(b"DSS")) else { return out };
        let mut total = 0usize;
        let mut read = |arr: Option<Array<'_>>, into: &mut Vec<Item>| {
            let Some(arr) = arr else { return };
            for s in arr.iter::<Stream>() {
                if into.len() >= MAX_ITEMS || total > MAX_TOTAL {
                    return;
                }
                if s.raw_data().len() > MAX_STREAM {
                    continue;
                }
                let Ok(der) = s.decoded() else { continue };
                if der.len() > MAX_STREAM {
                    continue;
                }
                total += der.len();
                let offset = offset_in(data, s.dict().data());
                if !into.iter().any(|i| i.der.as_slice() == der.as_ref()) {
                    into.push(Item { der: der.into_owned(), offset });
                }
            }
        };
        read(dss.get::<Array>(b"Certs"), &mut out.certs);
        read(dss.get::<Array>(b"CRLs"), &mut out.crls);
        read(dss.get::<Array>(b"OCSPs"), &mut out.ocsps);
        if let Some(vri) = dss.get::<Dict>(b"VRI") {
            for k in vri.keys().take(MAX_ITEMS) {
                out.vri.push(String::from_utf8_lossy(k.as_ref()).to_ascii_uppercase());
                // The per-signature arrays reference streams of the store
                // (or further ones): those count as DSS data too.
                if let Some(v) = vri.get::<Dict>(k.as_ref()) {
                    read(v.get::<Array>(b"Cert"), &mut out.certs);
                    read(v.get::<Array>(b"CRL"), &mut out.crls);
                    read(v.get::<Array>(b"OCSP"), &mut out.ocsps);
                }
            }
        }
        out
    }
}

/// Revocation data and certificates of one SignedData.
#[derive(Default)]
struct CmsData {
    certs: Vec<Vec<u8>>,
    /// The `crls` field: CRLs and OCSP responses (id-ri-ocsp-response).
    crls: Vec<Vec<u8>>,
    ocsps: Vec<Vec<u8>>,
    /// adbe-revocationInfoArchival of the first signer.
    attr_crls: Vec<Vec<u8>>,
    attr_ocsps: Vec<Vec<u8>>,
    /// The ESS signing-certificate(-v2) attribute is present.
    signing_cert_attr: bool,
}

/// What is read from a SignedData beyond what `cms::parse` keeps.
fn cms_data(der: &[u8]) -> CmsData {
    let mut out = CmsData::default();
    let Ok(sd) = cms::parse(der) else { return out };
    out.certs = sd.certs.iter().map(|c| c.to_vec()).collect();
    if let Some(attrs) = sd.signers.first().and_then(|s| s.signed_attrs.as_ref()) {
        for (oid, v) in cms::attributes(attrs) {
            match oid.as_str() {
                OID_ADBE_REVOCATION => archival(&v, &mut out),
                "1.2.840.113549.1.9.16.2.12" | "1.2.840.113549.1.9.16.2.47" => out.signing_cert_attr = true,
                _ => {}
            }
        }
    }
    // The crls [1] field of SignedData (cms::parse skips it).
    let mut read = || -> Option<()> {
        let ci = asn1::first(der).ok()?;
        let mut r = ci.reader();
        r.next().ok()?;
        let sd = asn1::first(r.expect(asn1::ctx(0)).ok()?.value).ok()?;
        let mut s = sd.reader();
        s.next().ok()?; // version
        s.next().ok()?; // digestAlgorithms
        s.next().ok()?; // encapContentInfo
        s.optional(asn1::ctx(0)).ok()?;
        let crls = s.optional(asn1::ctx(1)).ok()??;
        let mut cr = crls.reader();
        while let Ok(c) = cr.next() {
            match c.tag {
                asn1::SEQUENCE => out.crls.push(c.raw.to_vec()),
                // [1] IMPLICIT OtherRevocationInfoFormat { OID, ANY }
                0xa1 => {
                    let mut o = c.reader();
                    if o.next().ok().and_then(|x| x.oid().ok()).as_deref() == Some(OID_RI_OCSP) {
                        if let Ok(v) = o.next() {
                            out.ocsps.push(v.raw.to_vec());
                        }
                    }
                }
                _ => {}
            }
            if out.crls.len() + out.ocsps.len() > MAX_ITEMS {
                break;
            }
        }
        Some(())
    };
    read();
    out
}

/// RevocationInfoArchival ::= SEQUENCE { crl [0] EXPLICIT SEQUENCE OF CRLs,
/// ocsp [1] EXPLICIT SEQUENCE OF OCSPResponse, otherRevInfo [2] ... }
fn archival(v: &Tlv<'_>, out: &mut CmsData) {
    let mut r = v.reader();
    while let Ok(f) = r.next() {
        let Ok(list) = asn1::first(f.value) else { continue };
        let mut lr = list.reader();
        while let Ok(item) = lr.next() {
            match f.tag {
                0xa0 => out.attr_crls.push(item.raw.to_vec()),
                0xa1 => out.attr_ocsps.push(item.raw.to_vec()),
                _ => {}
            }
            if out.attr_crls.len() + out.attr_ocsps.len() > MAX_ITEMS {
                return;
            }
        }
    }
}

/// An RFC 3161 token as needed here.
struct Token {
    gen: i64,
    imprint_alg: DigestAlg,
    /// The digest the token's signature uses.
    sig_digest: Option<DigestAlg>,
    tsa: Option<Vec<u8>>,
    data: CmsData,
}

fn token(der: &[u8]) -> Option<Token> {
    let sd = cms::parse(der).ok()?;
    let (imprint_alg, _, gen) = cms::tst_info(sd.econtent.as_deref()?).ok()?;
    let v = cms::verify(&sd, Content::Encapsulated);
    let tsa = v.signer_index.and_then(|i| sd.certs.get(i)).map(|c| c.to_vec());
    Some(Token { gen, imprint_alg, sig_digest: v.algorithm.map(|a| a.digest), tsa, data: cms_data(der) })
}

/// What is read again from each signature's /Contents.
struct Material {
    /// SHA-1 (upper-case hex) of the /Contents value, with and without the
    /// padding (VRI keys are written both ways).
    vri_keys: [String; 2],
    data: CmsData,
    /// The signature time-stamp token, or the document time-stamp itself.
    token: Option<Token>,
}

fn contents_of(data: &[u8], s: &Signature) -> Option<Vec<u8>> {
    let [(o1, l1), (o2, _)] = s.byte_range.as_slice() else { return None };
    let gap = data.get((o1 + l1) as usize..*o2 as usize)?;
    let inner = gap.strip_prefix(b"<")?.strip_suffix(b">")?;
    let digits: Vec<u8> = inner.iter().copied().filter(|c| !c.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(digits.len() / 2 + 1);
    for pair in digits.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = pair.get(1).map_or(Some(0), |&c| (c as char).to_digit(16))?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

fn material(data: &[u8], s: &Signature) -> Option<Material> {
    let contents = contents_of(data, s)?;
    let der = asn1::first(&contents).ok()?.raw;
    let hex = |b: &[u8]| crate::x509::hex(&DigestAlg::Sha1.digest(&[b]));
    let vri_keys = [hex(&contents), hex(der)];
    let token_der = match s.kind {
        Kind::DocTimeStamp => Some(der.to_vec()),
        Kind::Signature => cms::parse(der).ok().and_then(|sd| {
            let u = sd.signers.first()?.unsigned_attrs.as_ref()?;
            cms::attributes(u).into_iter().find(|(o, _)| o == cms::OID_TIMESTAMP_TOKEN).map(|(_, v)| v.raw.to_vec())
        }),
    };
    Some(Material { vri_keys, data: cms_data(der), token: token_der.as_deref().and_then(token) })
}

/// Everything shared by the checks of one document.
struct Ctx<'a> {
    policy: &'a Policy,
    now: i64,
    store: RevocationStore,
    crls: Vec<Vec<u8>>,
    ocsps: Vec<Vec<u8>>,
    downloads: Vec<String>,
}

/// The chain check of one certificate with the revocation of its chain.
struct Checked {
    chain: ChainResult,
    trust: Trust,
    revocation: Vec<CertRevocation>,
}

impl Ctx<'_> {
    /// Chain and revocation of `cert` at `at`.
    fn check(&mut self, cert: &[u8], others: &[Vec<u8>], at: i64, purpose: Purpose) -> Checked {
        let revocation_on = self.policy.revocation != RevocationMode::Off;
        let input = ChainInput {
            others,
            anchors: &self.policy.anchors,
            crls: &self.crls,
            ocsps: &self.ocsps,
            revocation: revocation_on,
        };
        let chain = trust::check_chain(&self.policy.trust, cert, &input, at, purpose);
        let mut trust = chain.trust.clone();
        let mut revocation = Vec::new();
        if !revocation_on || chain.path.is_empty() {
            return Checked { chain, trust, revocation };
        }
        let parsed: Vec<Option<Cert>> = chain.path.iter().map(|c| Cert::parse(c).ok()).collect();
        for k in 0..parsed.len() {
            let Some(c) = &parsed[k] else { break };
            // The anchor itself (and a self-signed end of an untrusted
            // chain) is not checked.
            let last = k + 1 == parsed.len();
            if (last && chain.trust == Trust::Trusted) || c.issuer == c.subject {
                break;
            }
            let mut st = match parsed.get(k + 1).and_then(|x| x.as_ref()) {
                Some(issuer) => {
                    let mut st = self.store.status(c, issuer, at, self.now, self.policy.min_digest_bits);
                    if !st.determined() {
                        if let Some(f) = self.policy.fetcher() {
                            let log = self.store.fetch_for(c, issuer, f);
                            self.downloads.extend(log);
                            st = self.store.status(c, issuer, at, self.now, self.policy.min_digest_bits);
                        }
                    }
                    st
                }
                None => CertRevocation::unknown(c, at, "the issuer's certificate is missing"),
            };
            // The system's result (Windows), merged: data that says when
            // wins; a revocation without a time counts as before `at`.
            match chain.system.get(k) {
                Some(SysRevocation::Revoked(t)) => {
                    let decided = matches!(st.status, RevocationStatus::Revoked { .. });
                    let earlier = t.is_none_or(|t| t <= at);
                    if !decided && (earlier || st.status != RevocationStatus::Good) {
                        if earlier {
                            st.status = RevocationStatus::Revoked { at: t.unwrap_or(at), reason: None };
                            st.note = Some(if t.is_some() { "revoked (system)".into() } else { "revoked (system; the time is not known)".into() });
                        } else {
                            st.status = RevocationStatus::Good;
                            st.revoked_later = t.map(|t| (t, None));
                            st.note = None;
                        }
                        st.source = Some(RevocationSource::System);
                        st.kind = Some(EvidenceKind::System);
                    }
                }
                Some(SysRevocation::Good) if st.status == RevocationStatus::Unknown => {
                    st.status = RevocationStatus::Good;
                    st.source = Some(RevocationSource::System);
                    st.kind = Some(EvidenceKind::System);
                    st.note = None;
                }
                _ => {}
            }
            revocation.push(st);
        }
        if trust == Trust::Trusted {
            if revocation.iter().any(|r| matches!(r.status, RevocationStatus::Revoked { .. })) {
                trust = Trust::Untrusted(TrustProblem::Revoked);
            } else if self.policy.revocation == RevocationMode::HardFail {
                if let Some(r) = revocation.iter().find(|r| !r.determined()) {
                    trust = Trust::Unknown(format!("no revocation information for {}", r.subject));
                }
            }
        }
        Checked { chain, trust, revocation }
    }

    /// Whether every status is decided by data in the document.
    fn embedded(revs: &[CertRevocation]) -> bool {
        revs.iter().all(|r| {
            r.no_check
                || (r.determined()
                    && matches!(r.source, Some(RevocationSource::Dss | RevocationSource::SignedAttribute | RevocationSource::SignedData)))
        })
    }

    /// Whether every status is decided by data of the /DSS (PAdES B-LT).
    fn in_dss(revs: &[CertRevocation]) -> bool {
        revs.iter().all(|r| r.no_check || (r.determined() && r.source == Some(RevocationSource::Dss)))
    }
}

/// A checked time-stamp.
struct StampResult {
    trusted: bool,
    trust: Trust,
    control: i64,
    chain: Vec<Vec<u8>>,
    revocation: Vec<CertRevocation>,
    anchor: Option<crate::policy::TrustSource>,
    weak: Option<String>,
}

/// The signature validations of `report`'s signatures (same order); the
/// trust, validity and validation time of each signature are set here.
pub(crate) fn validate(pdf: &Pdf, report: &mut Report, policy: &Policy, now: i64) -> Vec<SignatureValidation> {
    let data: &[u8] = pdf.data().as_ref();
    let dss = Dss::read(pdf, data);
    let mats: Vec<Option<Material>> = report.signatures.iter().map(|s| material(data, s)).collect();

    let mut store = RevocationStore::default();
    for c in &dss.certs {
        store.add_cert(&c.der);
    }
    for c in &dss.crls {
        store.add_crl_at(&c.der, RevocationSource::Dss, c.offset);
    }
    for o in &dss.ocsps {
        store.add_ocsp_at(&o.der, RevocationSource::Dss, o.offset);
    }
    let add_cms = |d: &CmsData, store: &mut RevocationStore| {
        for c in &d.certs {
            store.add_cert(c);
        }
        for c in &d.crls {
            store.add_crl(c, RevocationSource::SignedData);
        }
        for o in &d.ocsps {
            store.add_ocsp(o, RevocationSource::SignedData);
        }
        for c in &d.attr_crls {
            store.add_crl(c, RevocationSource::SignedAttribute);
        }
        for o in &d.attr_ocsps {
            store.add_ocsp(o, RevocationSource::SignedAttribute);
        }
    };
    for m in mats.iter().flatten() {
        add_cms(&m.data, &mut store);
        if let Some(t) = &m.token {
            add_cms(&t.data, &mut store);
        }
    }
    let crls: Vec<Vec<u8>> = store.crls.iter().map(|(c, _, _)| c.raw().to_vec()).collect();
    let ocsps: Vec<Vec<u8>> = store.ocsps.iter().map(|(o, _, _)| o.raw().to_vec()).collect();
    let pool = store.certs.clone();
    let mut ctx = Ctx { policy, now, store, crls, ocsps, downloads: Vec::new() };

    let ends: Vec<u64> = report.signatures.iter().map(|s| s.byte_range.iter().map(|&(o, l)| o + l).max().unwrap_or(0)).collect();
    let n = report.signatures.len();
    let mut out: Vec<Option<SignatureValidation>> = (0..n).map(|_| None).collect();
    // Trusted document time-stamps: (index, genTime).
    let mut poes: Vec<(usize, i64)> = Vec::new();
    for i in (0..n).rev() {
        // The earliest trusted document time-stamp over this signature.
        let later = poes.iter().filter(|(j, _)| ends[*j] > ends[i]).min_by_key(|(_, t)| *t).copied();
        let s = &mut report.signatures[i];
        let m = mats[i].as_ref();
        let others = others_for(s, m, &pool);
        ctx.downloads.clear();
        let mut v = SignatureValidation::new(&s.field, s.kind, SignatureFormat::from_sub_filter(&s.sub_filter, s.kind));
        match s.kind {
            Kind::DocTimeStamp => {
                let r = doc_timestamp(&mut ctx, s, m, &others, later.map(|(_, t)| t));
                if r.trusted {
                    if let Some(t) = m.and_then(|m| m.token.as_ref()) {
                        poes.push((i, t.gen));
                    }
                }
                v.chain = chain_info(&r.chain);
                v.chain_der = r.chain.clone();
                v.revocation = r.revocation.clone();
                v.validation_time = s.checked_at;
                v.proof_of_existence = later.map(|(_, t)| t);
                v.trust_source = if r.trusted { r.anchor } else { None };
                v.ltv = r.trusted && Ctx::embedded(&r.revocation);
                if !v.ltv {
                    v.ltv_note = Some(ltv_note(r.trusted, &r.revocation, true, ""));
                }
                checks_common(&mut v, s, policy);
                let proven = s.checked_at.is_some_and(|(_, src)| src == TimeSource::Timestamp);
                check_chain(&mut v, &s.trust, s.validity, proven, &r.revocation, policy, true);
                if let Some(w) = &r.weak {
                    v.check("timestamp-digest", CheckResult::Failed, Some((Indication::Indeterminate, SubIndication::CryptoConstraintsFailureNoPoe)), w.clone());
                }
            }
            Kind::Signature => {
                signature(&mut ctx, &mut v, s, m, &others, later, &out, &ends, i, &dss);
            }
        }
        v.downloads = ctx.downloads.clone();
        if let Some(tl) = &policy.eu_trusted_list {
            if s.kind == Kind::Signature && s.trust == Trust::Trusted {
                let at = s.checked_at.map_or(now, |(t, _)| t);
                v.eu_trusted_list = tl.confirm(&v.chain_der, at);
                let detail = match &v.eu_trusted_list {
                    Some(c) if c.granted => (CheckResult::Passed, format!("{} / {} ({})", c.provider, c.service, c.territory)),
                    Some(c) => (CheckResult::Indeterminate, format!("{}: not granted at the validation time", c.service)),
                    None => (CheckResult::Indeterminate, "the chain is not anchored in a listed CA/QC service".into()),
                };
                v.check("eu-trusted-list", detail.0, None, detail.1);
            }
        }
        v.conclude();
        out[i] = Some(v);
    }
    out.into_iter().map(|v| v.expect("every signature validated")).collect()
}


/// Candidate issuers: the signature's own certificates first, then every
/// other embedded certificate.
fn others_for(s: &Signature, m: Option<&Material>, pool: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut v: Vec<Vec<u8>> = s.certificates.clone();
    if let Some(t) = m.and_then(|m| m.token.as_ref()) {
        for c in &t.data.certs {
            if !v.contains(c) {
                v.push(c.clone());
            }
        }
    }
    for c in pool {
        if !v.contains(c) {
            v.push(c.clone());
        }
    }
    v
}

fn chain_info(path: &[Vec<u8>]) -> Vec<crate::CertInfo> {
    path.iter().filter_map(|c| Cert::parse(c).ok().map(|c| c.info())).collect()
}


fn ltv_note(trusted: bool, revs: &[CertRevocation], poe: bool, what: &str) -> String {
    if !trusted {
        return "the chain is not trusted".into();
    }
    if let Some(r) = revs.iter().find(|r| !r.determined()) {
        return format!("no revocation information for {} in the document", r.subject);
    }
    if !Ctx::embedded(revs) {
        return "revocation information is not all in the document".into();
    }
    if !poe {
        return format!("no trusted time-stamp ({what})");
    }
    String::new()
}

/// Check a time-stamp token's authority.
fn stamp(ctx: &mut Ctx<'_>, t: &Token, valid: bool, others: &[Vec<u8>], later: Option<i64>) -> StampResult {
    let control = match ctx.policy.timestamps {
        TimestampRule::AtStampTime => t.gen,
        TimestampRule::Strict => later.unwrap_or(ctx.now),
    };
    let mut r = StampResult {
        trusted: false,
        trust: Trust::Unknown("the time-stamp does not verify".into()),
        control,
        chain: Vec::new(),
        revocation: Vec::new(),
        anchor: None,
        weak: None,
    };
    let Some(tsa) = &t.tsa else { return r };
    let mut all: Vec<Vec<u8>> = t.data.certs.clone();
    for o in others {
        if !all.contains(o) {
            all.push(o.clone());
        }
    }
    let c = ctx.check(tsa, &all, control, Purpose::Timestamp);
    r.chain = c.chain.path.clone();
    r.anchor = c.chain.anchor;
    r.trust = c.trust;
    r.revocation = c.revocation;
    // A key compromise of the authority after the stamp (and before any
    // later proof of the token's existence) makes the stamp worthless.
    if r.trust == Trust::Trusted {
        if let Some((rt, reason)) = r.revocation.first().and_then(|x| x.revoked_later) {
            if Reason::is_compromise(reason) && rt <= ctx.now && !later.is_some_and(|p| p < rt) {
                r.trust = Trust::Untrusted(TrustProblem::Revoked);
            }
        }
    }
    let weakest = t.sig_digest.map_or(t.imprint_alg, |d| d.weaker(t.imprint_alg));
    if !ctx.policy.digest_ok(weakest) {
        r.weak = Some(format!("the time-stamp uses {}, which is too weak to prove a time", weakest.name()));
    }
    r.trusted = valid && r.trust == Trust::Trusted && r.weak.is_none();
    r
}


/// A document time-stamp: its trust, validity and validation time.
fn doc_timestamp(ctx: &mut Ctx<'_>, s: &mut Signature, m: Option<&Material>, others: &[Vec<u8>], later: Option<i64>) -> StampResult {
    let valid = s.integrity.is_valid();
    let Some(t) = m.and_then(|m| m.token.as_ref()) else {
        s.trust = Trust::Unknown("not checked".into());
        s.checked_at = Some((ctx.now, TimeSource::Now));
        return StampResult { trusted: false, trust: s.trust.clone(), control: ctx.now, chain: Vec::new(), revocation: Vec::new(), anchor: None, weak: None };
    };
    // The imprint's digest is part of what the token proves.
    if let Some(a) = &mut s.algorithm {
        a.digest = a.digest.weaker(t.imprint_alg);
    }
    let mut r = stamp(ctx, t, valid, others, later);
    let mut at = r.control;
    let mut source = if ctx.policy.timestamps == TimestampRule::Strict && later.is_none() { TimeSource::Now } else { TimeSource::Timestamp };
    if !r.trusted && source == TimeSource::Timestamp && r.weak.is_none() {
        // An untrusted authority's time proves nothing: check now.
        at = ctx.now;
        source = TimeSource::Now;
        if let Some(tsa) = &t.tsa {
            let c = ctx.check(tsa, others, at, Purpose::Timestamp);
            r.trust = c.trust;
            r.revocation = c.revocation;
            r.anchor = c.chain.anchor;
            r.chain = c.chain.path;
        }
    }
    s.trust = if r.weak.is_some() && r.trust == Trust::Trusted { Trust::Unknown(r.weak.clone().unwrap_or_default()) } else { r.trust.clone() };
    s.checked_at = Some((at, source));
    s.validity = validity_of(s, at);
    if let Some(ts) = &mut s.timestamp {
        ts.trust = s.trust.clone();
    }
    r.control = at;
    r
}

fn validity_of(s: &Signature, at: i64) -> Validity {
    match s.signer.as_ref().map(|c| (c.not_before, c.not_after)) {
        Some((Some(nb), _)) if at < nb => Validity::NotYetValid,
        Some((_, Some(na))) if at > na => Validity::Expired,
        Some((Some(_), Some(_))) => Validity::Valid,
        _ => Validity::Unknown,
    }
}

/// A signature: its time-stamp, validation time, trust, revocation, level.
#[allow(clippy::too_many_arguments)]
fn signature(
    ctx: &mut Ctx<'_>,
    v: &mut SignatureValidation,
    s: &mut Signature,
    m: Option<&Material>,
    others: &[Vec<u8>],
    later: Option<(usize, i64)>,
    done: &[Option<SignatureValidation>],
    ends: &[u64],
    i: usize,
    dss: &Dss,
) {
    let policy = ctx.policy;
    // The signature time-stamp.
    let mut ts_result: Option<StampResult> = None;
    if let (Some(ts), Some(t)) = (&mut s.timestamp, m.and_then(|m| m.token.as_ref())) {
        let r = stamp(ctx, t, ts.integrity.is_valid(), others, later.map(|(_, t)| t));
        ts.trust = if let Some(w) = &r.weak { Trust::Unknown(w.clone()) } else { r.trust.clone() };
        ts_result = Some(r);
    } else if let Some(ts) = &mut s.timestamp {
        ts.trust = Trust::Unknown("the time-stamp cannot be read".into());
    }
    let ts_poe = ts_result.as_ref().filter(|r| r.trusted).and_then(|_| m.and_then(|m| m.token.as_ref()).map(|t| t.gen));
    // The earliest proof of existence.
    let (poe, from_doc_ts) = match (ts_poe, later) {
        (Some(a), Some((j, b))) if b < a => (Some(b), Some(j)),
        (Some(a), _) => (Some(a), None),
        (None, Some((j, b))) => (Some(b), Some(j)),
        (None, None) => (None, None),
    };
    let at = poe.unwrap_or(ctx.now);
    s.checked_at = Some((at, if poe.is_some() { TimeSource::Timestamp } else { TimeSource::Now }));
    v.validation_time = s.checked_at;
    v.proof_of_existence = poe;
    let mut revs = Vec::new();
    if let Some(cert) = s.signer_index.and_then(|i| s.certificates.get(i)).cloned() {
        let c = ctx.check(&cert, others, at, Purpose::Document);
        s.trust = c.trust.clone();
        v.chain = chain_info(&c.chain.path);
        v.chain_der = c.chain.path.clone();
        v.trust_source = if c.chain.trust == Trust::Trusted { c.chain.anchor } else { None };
        revs = c.revocation;
    } else {
        s.trust = Trust::Unknown("not checked".into());
    }
    s.validity = validity_of(s, at);
    v.revocation = revs.clone();
    if let Some(r) = &ts_result {
        v.timestamp_revocation = r.revocation.clone();
    }

    // Long-term validation.
    let poe_ltv = match from_doc_ts {
        Some(j) => done[j].as_ref().is_some_and(|d| d.ltv),
        None => ts_result.as_ref().is_some_and(|r| Ctx::embedded(&r.revocation)),
    };
    let trusted = s.trust == Trust::Trusted && s.validity == Validity::Valid;
    v.ltv = trusted && poe.is_some() && Ctx::embedded(&revs) && poe_ltv;
    if !v.ltv {
        let mut note = ltv_note(trusted, &revs, poe.is_some(), "signature time-stamp or document time-stamp");
        if note.is_empty() {
            note = "the time-stamp's own validation data is not all in the document".into();
        }
        v.ltv_note = Some(note);
    }

    // PAdES level.
    let cms = m.map(|m| &m.data);
    v.baseline = v.format == SignatureFormat::CadesDetached && cms.is_some_and(|c| c.signing_cert_attr);
    let mut level = PadesLevel::BB;
    let ts_present = s.timestamp.as_ref().is_some_and(|t| t.integrity.is_valid());
    let doc_ts_valid: Vec<usize> = (i + 1..ends.len()).filter(|&j| done[j].as_ref().is_some_and(|d| d.kind == Kind::DocTimeStamp)).collect();
    if ts_present || !doc_ts_valid.is_empty() {
        level = PadesLevel::BT;
        let ts_revs_dss = ts_result.as_ref().is_none_or(|r| Ctx::in_dss(&r.revocation));
        if trusted && Ctx::in_dss(&revs) && ts_revs_dss && !revs.is_empty() {
            level = PadesLevel::BLT;
            // The data used must be in a revision a trusted document
            // time-stamp covers.
            let used: Vec<Option<u64>> = revs
                .iter()
                .chain(ts_result.iter().flat_map(|r| r.revocation.iter()))
                .filter(|r| r.source == Some(RevocationSource::Dss))
                .map(|r| r.offset)
                .collect();
            let covered = doc_ts_valid.iter().any(|&j| {
                done[j].as_ref().is_some_and(|d| d.indication != Indication::TotalFailed && d.trust_source.is_some())
                    && used.iter().all(|o| o.is_some_and(|o| o < ends[j]))
            });
            if covered {
                level = PadesLevel::BLTA;
            }
        }
    }
    v.level = Some(level);
    if let Some(m) = m {
        if m.vri_keys.iter().any(|k| dss.vri.contains(k)) {
            v.check("validation-data", CheckResult::Passed, None, "the document security store has a VRI entry for this signature");
        }
    }

    // The checks.
    checks_common(v, s, policy);
    if let Some(r) = &ts_result {
        match (&r.weak, r.trusted) {
            (Some(w), _) => v.check("signature-timestamp", CheckResult::Indeterminate, None, w.clone()),
            (None, true) => v.check("signature-timestamp", CheckResult::Passed, None, format!("{}", crate::policy::utc(m.and_then(|m| m.token.as_ref()).map_or(0, |t| t.gen)))),
            (None, false) => v.check("signature-timestamp", CheckResult::Indeterminate, None, format!("not used: {:?}", r.trust)),
        }
    }
    check_chain(v, &s.trust, s.validity, poe.is_some(), &revs, policy, false);
}

/// Checks every signature (and document time-stamp) has: format, hash,
/// signature value, changes, algorithms.
fn checks_common(v: &mut SignatureValidation, s: &Signature, policy: &Policy) {
    use CheckResult::*;
    let fail = |si| Some((Indication::TotalFailed, si));
    let ind = |si| Some((Indication::Indeterminate, si));
    match &s.integrity {
        Integrity::BadByteRange => v.check("format", Failed, fail(SubIndication::FormatFailure), "the byte range does not cover the file around the signature"),
        Integrity::Malformed(m) => v.check("format", Failed, fail(SubIndication::FormatFailure), m.clone()),
        Integrity::Unsupported(m) => v.check("format", Indeterminate, ind(SubIndication::FormatFailure), format!("not supported: {m}")),
        _ => v.check("format", Passed, None, ""),
    }
    match &s.integrity {
        Integrity::SignerNotFound => v.check("signing-certificate", Indeterminate, ind(SubIndication::NoSigningCertificateFound), "the signer's certificate is not in the signature"),
        Integrity::CertificateMismatch => {
            v.check("signing-certificate", Indeterminate, ind(SubIndication::NoSigningCertificateFound), "the signed attributes name another certificate")
        }
        Integrity::Valid | Integrity::DigestMismatch | Integrity::BadSignature => v.check("signing-certificate", Passed, None, ""),
        _ => {}
    }
    match &s.integrity {
        Integrity::DigestMismatch => v.check("message-digest", Failed, fail(SubIndication::HashFailure), "the signed bytes were changed"),
        Integrity::Valid | Integrity::BadSignature => v.check("message-digest", Passed, None, ""),
        _ => {}
    }
    match &s.integrity {
        Integrity::BadSignature => v.check("signature-value", Failed, fail(SubIndication::SigCryptoFailure), "the signature value does not verify"),
        Integrity::Valid => v.check("signature-value", Passed, None, ""),
        _ => {}
    }
    match &s.coverage {
        Coverage::Whole => v.check("document-changes", Passed, None, "the signature covers the whole file"),
        Coverage::Appended { change, .. } => {
            let (r, e, d) = match change {
                Change::Nothing | Change::Signatures => (Passed, None, "later updates add signatures, time-stamps or validation data"),
                Change::Annotations => (Failed, ind(SubIndication::SigConstraintsFailure), "comments or form fields were changed after signing"),
                Change::Content => (Failed, fail(SubIndication::SigConstraintsFailure), "the document content was changed after signing"),
                Change::Unknown => (Failed, ind(SubIndication::SigConstraintsFailure), "data after the signature cannot be read as PDF updates"),
            };
            v.check("document-changes", r, e, d);
        }
    }
    if let Some(a) = &s.algorithm {
        let weak_digest = a.digest.is_weak() || a.digest.bits() < policy.min_digest_bits;
        let short_key = matches!(a.scheme, crate::Scheme::RsaPkcs1 | crate::Scheme::RsaPss) && a.key_bits < policy.min_rsa_bits;
        if weak_digest || short_key {
            let what = if weak_digest { format!("{} is too weak", a.digest.name()) } else { format!("an RSA key of {} bits is too short", a.key_bits) };
            v.check("cryptographic-constraints", Failed, ind(SubIndication::CryptoConstraintsFailureNoPoe), what);
        } else {
            v.check("cryptographic-constraints", Passed, None, format!("{} with {:?}, {} bits", a.digest.name(), a.scheme, a.key_bits));
        }
    }
}

/// The chain, validity and revocation checks.
fn check_chain(v: &mut SignatureValidation, trust: &Trust, validity: Validity, poe: bool, revs: &[CertRevocation], policy: &Policy, timestamp: bool) {
    use CheckResult::*;
    let ind = |si| Some((Indication::Indeterminate, si));
    let fail = |si| Some((Indication::TotalFailed, si));
    // Revocation first (a revoked certificate also makes the chain untrusted).
    let revoked = revs.iter().enumerate().find(|(_, r)| matches!(r.status, RevocationStatus::Revoked { .. }));
    match revoked {
        Some((k, r)) => {
            let si = if k > 0 {
                ind(SubIndication::RevokedCaNoPoe)
            } else if poe {
                fail(SubIndication::Revoked)
            } else {
                ind(SubIndication::RevokedNoPoe)
            };
            v.check("revocation", Failed, si, format!("{} is revoked", r.subject));
        }
        None if policy.revocation == RevocationMode::Off => v.check("revocation", Skipped, None, "not checked (policy)"),
        None if revs.is_empty() => v.check("revocation", Skipped, None, "no chain to check"),
        None => match revs.iter().find(|r| !r.determined()) {
            Some(r) => {
                let effect = if policy.revocation == RevocationMode::HardFail { ind(SubIndication::TryLater) } else { None };
                v.check("revocation", Indeterminate, effect, format!("no revocation information for {}{}", r.subject, r.note.as_ref().map(|n| format!(" ({n})")).unwrap_or_default()));
            }
            None => v.check("revocation", Passed, None, format!("{} certificates not revoked", revs.len())),
        },
    }
    let id = if timestamp { "timestamp-chain" } else { "certificate-chain" };
    match trust {
        Trust::Trusted => v.check(id, Passed, None, ""),
        Trust::Untrusted(p) => {
            let si = match p {
                TrustProblem::UntrustedRoot | TrustProblem::Incomplete => SubIndication::NoCertificateChainFound,
                TrustProblem::BadChainSignature | TrustProblem::Other(_) => SubIndication::CertificateChainGeneralFailure,
                TrustProblem::ChainConstraints | TrustProblem::NotForSigning => SubIndication::ChainConstraintsFailure,
                TrustProblem::NotTimeValid => SubIndication::OutOfBoundsNoPoe,
                // Reported by the revocation check.
                TrustProblem::Revoked => SubIndication::RevokedNoPoe,
            };
            if *p == TrustProblem::Revoked {
                v.check(id, Failed, None, "a certificate of the chain is revoked");
            } else {
                v.check(id, Failed, ind(si), format!("{p:?}"));
            }
        }
        Trust::Unknown(why) => v.check(id, Indeterminate, ind(SubIndication::CertificateChainGeneralFailure), why.clone()),
    }
    match validity {
        Validity::Valid => v.check("certificate-validity", Passed, None, ""),
        Validity::Expired if poe => v.check("certificate-validity", Failed, fail(SubIndication::Expired), "expired before the proven signing time"),
        Validity::Expired => v.check("certificate-validity", Failed, ind(SubIndication::OutOfBoundsNoPoe), "expired, and no time-stamp proves an earlier signing time"),
        Validity::NotYetValid => v.check("certificate-validity", Failed, ind(SubIndication::NotYetValid), "not yet valid at the validation time"),
        Validity::Unknown => v.check("certificate-validity", Indeterminate, ind(SubIndication::CertificateChainGeneralFailure), "no signer certificate"),
    }
}
