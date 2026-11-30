//! Revocation (CRL, OCSP), embedded validation data (/DSS, signed attribute,
//! SignedData), proof of existence by time-stamps, PAdES levels, chain
//! constraints and the validation report. Everything is built here with the
//! test PKI; nothing touches the network (downloads go to a canned fetcher).

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use hayro_syntax::Pdf;
use pdfrust_sign::asn1::{self, bit_string, explicit, generalized_time, null, octets, oid, seq, set_of, small, tlv};
use pdfrust_sign::policy::{
    Fetch, FetchRequest, Indication, PadesLevel, Policy, RevocationMode, SignatureFormat, SubIndication, TimestampRule,
};
use pdfrust_sign::revocation::{EvidenceKind, Reason, RevocationSource, RevocationStatus};
use pdfrust_sign::{check_at, Status, TimeSource, Trust, TrustProblem, TrustStore, Validation, Validity};
use sha2::{Digest, Sha256};

const DAY: i64 = 86_400;

fn roots() -> TrustStore {
    TrustStore::Roots(vec![pki().root.clone()])
}

fn policy() -> Policy {
    Policy { validation_time: Some(NOW), ..Policy::new(roots()) }
}

fn validate_with(pdf: &[u8], policy: &Policy) -> Validation {
    let doc = Pdf::new(pdf.to_vec()).expect("the test document parses");
    pdfrust_sign::validate(&doc, policy).expect("signature fields")
}

fn validate(pdf: &[u8]) -> Validation {
    validate_with(pdf, &policy())
}

/// Element `i` of a certificate's TBSCertificate (0: version, 1: serial,
/// 3: issuer, 5: subject, 6: subjectPublicKeyInfo).
fn tbs_field(cert: &[u8], i: usize) -> Vec<u8> {
    let c = asn1::first(cert).unwrap();
    let tbs = c.reader().next().unwrap();
    let mut r = tbs.reader();
    for _ in 0..i {
        r.next().unwrap();
    }
    r.next().unwrap().raw.to_vec()
}

fn subject(cert: &[u8]) -> Vec<u8> {
    tbs_field(cert, 5)
}

fn key_bits(cert: &[u8]) -> Vec<u8> {
    let spki = tbs_field(cert, 6);
    let t = asn1::first(&spki).unwrap();
    let mut r = t.reader();
    r.next().unwrap();
    r.next().unwrap().bits().unwrap().to_vec()
}

fn sha1(b: &[u8]) -> Vec<u8> {
    sha1::Sha1::digest(b).to_vec()
}

/// A CRL by `key` (issuer `issuer_cert`) listing (serial, time, reason code).
fn crl_ext(key: &Key, issuer_cert: &[u8], this: i64, next: i64, entries: &[(u64, i64, Option<u8>)], mut exts: Vec<Vec<u8>>) -> Vec<u8> {
    let alg = key.alg_id(key.hash(), false);
    let list: Vec<Vec<u8>> = entries
        .iter()
        .map(|&(serial, at, reason)| match reason {
            Some(r) => seq(&[&small(serial), &generalized_time(at), &seq(&[&ext("2.5.29.21", false, &tlv(0x0a, &[r]))])]),
            None => seq(&[&small(serial), &generalized_time(at)]),
        })
        .collect();
    exts.insert(0, ext("2.5.29.20", false, &small(7)));
    let ext_refs: Vec<&[u8]> = exts.iter().map(|e| e.as_slice()).collect();
    let mut parts = vec![small(1), alg.clone(), subject(issuer_cert), generalized_time(this), generalized_time(next)];
    if !list.is_empty() {
        let refs: Vec<&[u8]> = list.iter().map(|e| e.as_slice()).collect();
        parts.push(seq(&refs));
    }
    parts.push(explicit(0, &seq(&ext_refs)));
    let refs: Vec<&[u8]> = parts.iter().map(|e| e.as_slice()).collect();
    let tbs = seq(&refs);
    let sig = key.sign(key.hash(), &tbs, false);
    seq(&[&tbs, &alg, &bit_string(&sig)])
}

fn crl(key: &Key, issuer_cert: &[u8], this: i64, entries: &[(u64, i64, Option<u8>)]) -> Vec<u8> {
    crl_ext(key, issuer_cert, this, this + 7 * DAY, entries, vec![])
}

/// The intermediate's and the root's CRLs, issued at `this`.
fn crls(this: i64, revoked: &[(u64, i64, Option<u8>)]) -> Vec<Vec<u8>> {
    let p = pki();
    vec![crl(&p.inter_key, &p.inter, this, revoked), crl(&p.root_key, &p.root, this, &[])]
}

enum St {
    Good,
    Revoked(i64, u8),
    Unknown,
}

struct OcspSpec<'a> {
    signer: (&'a Key, &'a [u8]),
    by_key: bool,
    ca: &'a [u8],
    target: &'a [u8],
    status: St,
    this: i64,
    next: Option<i64>,
    produced: i64,
    certs: Vec<&'a [u8]>,
}

/// A full OCSPResponse.
fn ocsp(o: &OcspSpec<'_>) -> Vec<u8> {
    let (key, signer) = o.signer;
    let id = seq(&[&seq(&[&oid("1.3.14.3.2.26"), &null()]), &octets(&sha1(&subject(o.ca))), &octets(&sha1(&key_bits(o.ca))), &tbs_field(o.target, 1)]);
    let status = match o.status {
        St::Good => tlv(0x80, &[]),
        St::Revoked(at, r) => tlv(0xa1, &[generalized_time(at), explicit(0, &tlv(0x0a, &[r]))].concat()),
        St::Unknown => tlv(0x82, &[]),
    };
    let next = o.next.map(|n| explicit(0, &generalized_time(n))).unwrap_or_default();
    let single = seq(&[&id, &status, &generalized_time(o.this), &next]);
    let rid = if o.by_key { explicit(2, &octets(&sha1(&key_bits(signer)))) } else { explicit(1, &subject(signer)) };
    let tbs = seq(&[&rid, &generalized_time(o.produced), &seq(&[&single])]);
    let alg = key.alg_id(key.hash(), false);
    let sig = key.sign(key.hash(), &tbs, false);
    let certs = if o.certs.is_empty() { Vec::new() } else { explicit(0, &seq(&o.certs)) };
    let basic = seq(&[&tbs, &alg, &bit_string(&sig), &certs]);
    seq(&[&tlv(0x0a, &[0]), &explicit(0, &seq(&[&oid("1.3.6.1.5.5.7.48.1.1"), &octets(&basic)]))])
}

fn ocsp_by_inter(target: &[u8], status: St) -> Vec<u8> {
    let p = pki();
    ocsp(&OcspSpec {
        signer: (&p.inter_key, &p.inter),
        by_key: false,
        ca: &p.inter,
        target,
        status,
        this: NOW - 3600,
        next: Some(NOW + DAY),
        produced: NOW - 3600,
        certs: vec![],
    })
}

const CATALOG_ONE: &str = "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> /DSS 20 0 R >>";
const CATALOG_TWO: &str = "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 8 0 R] /SigFlags 3 >> /DSS 20 0 R >>";

/// An incremental update adding a /DSS (object 20, streams from 21) to a
/// document with one signature.
fn add_dss(prev: Vec<u8>, certs: &[&[u8]], crls: &[Vec<u8>], ocsps: &[Vec<u8>]) -> Vec<u8> {
    let prev_xref = last_xref(&prev);
    let mut buf = prev;
    if !buf.ends_with(b"\n") {
        buf.push(b'\n');
    }
    let mut offsets: Vec<(u32, usize)> = Vec::new();
    let mut num = 21u32;
    let mut refs = |items: &[&[u8]], buf: &mut Vec<u8>, offsets: &mut Vec<(u32, usize)>| -> String {
        let mut r = String::new();
        for item in items {
            offsets.push((num, buf.len()));
            buf.extend_from_slice(format!("{num} 0 obj\n<< /Length {} >>\nstream\n", item.len()).as_bytes());
            buf.extend_from_slice(item);
            buf.extend_from_slice(b"\nendstream\nendobj\n");
            r.push_str(&format!("{num} 0 R "));
            num += 1;
        }
        r
    };
    let c = refs(certs, &mut buf, &mut offsets);
    let crl_refs: Vec<&[u8]> = crls.iter().map(|v| v.as_slice()).collect();
    let l = refs(&crl_refs, &mut buf, &mut offsets);
    let ocsp_refs: Vec<&[u8]> = ocsps.iter().map(|v| v.as_slice()).collect();
    let o = refs(&ocsp_refs, &mut buf, &mut offsets);
    offsets.push((20, buf.len()));
    buf.extend_from_slice(format!("20 0 obj\n<< /Type /DSS /Certs [{c}] /CRLs [{l}] /OCSPs [{o}] >>\nendobj\n").as_bytes());
    offsets.push((1, buf.len()));
    buf.extend_from_slice(format!("1 0 obj\n{CATALOG_ONE}\nendobj\n").as_bytes());
    let xref = buf.len();
    let mut s = String::from("xref\n");
    offsets.sort();
    for (n, off) in &offsets {
        s.push_str(&format!("{n} 1\n{off:010} 00000 n\r\n"));
    }
    s.push_str(&format!("trailer\n<< /Size 60 /Root 1 0 R /Prev {prev_xref} >>\nstartxref\n{xref}\n%%EOF\n"));
    buf.extend_from_slice(s.as_bytes());
    buf
}

/// A document time-stamp (field 8, value 9) at `at` by `tsa` after `prev`
/// (which has a /DSS).
fn add_doc_ts(prev: Vec<u8>, at: i64, tsa: Option<(&Key, &[u8])>) -> Vec<u8> {
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> >> /Annots [5 0 R 8 0 R] >>";
    let pdf = update(
        prev,
        &[
            (1, CATALOG_TWO),
            (3, page),
            (8, "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /T (Archive) /P 3 0 R /V 9 0 R >>"),
            (9, &sig_dict("ETSI.RFC3161", true)),
        ],
        60,
    );
    fill(pdf, |parts| {
        let imprint = Sha256::digest(parts.concat()).to_vec();
        match tsa {
            Some((k, c)) => timestamp_token_by(&imprint, Hash::Sha256, at, k, c),
            None => timestamp_token(&imprint, Hash::Sha256, at),
        }
    })
}

fn signed(o: &SignOpts<'_>) -> Vec<u8> {
    signed_doc(o)
}

// ------------------------------------------------------------ revocation

#[test]
fn a_certificate_revoked_before_the_validation_time() {
    let p = pki();
    let pdf = add_dss(signed(&SignOpts::new(&p.signer_key, &p.signer)), &[], &crls(NOW - DAY, &[(100, NOW - 10 * DAY, Some(1))]), &[]);
    let v = validate(&pdf);
    let s = &v.report.signatures[0];
    assert_eq!(s.integrity, pdfrust_sign::Integrity::Valid);
    assert_eq!(s.trust, Trust::Untrusted(TrustProblem::Revoked));
    assert_eq!(s.status(), Status::Untrusted);
    let d = &v.signatures[0];
    assert_eq!(d.revocation[0].status, RevocationStatus::Revoked { at: NOW - 10 * DAY, reason: Some(Reason::KeyCompromise) });
    assert_eq!(d.revocation[0].source, Some(RevocationSource::Dss));
    assert_eq!(d.revocation[0].kind, Some(EvidenceKind::Crl));
    // No time-stamp: revoked, no proof of an earlier existence.
    assert_eq!((d.indication, d.sub_indication), (Indication::Indeterminate, Some(SubIndication::RevokedNoPoe)));
    // The plain check sees the revocation too (embedded data, offline).
    let doc = Pdf::new(pdf).unwrap();
    assert_eq!(check_at(&doc, &roots(), NOW).unwrap().signatures[0].trust, Trust::Untrusted(TrustProblem::Revoked));
}

#[test]
fn a_revocation_after_the_trusted_time_stamp_does_not_count() {
    let p = pki();
    let o = SignOpts { timestamp_at: Some(NOW - 30 * DAY), ..SignOpts::new(&p.signer_key, &p.signer) };
    let pdf = add_dss(signed(&o), &[], &crls(NOW - DAY, &[(100, NOW - 10 * DAY, Some(4))]), &[]);
    let v = validate(&pdf);
    let s = &v.report.signatures[0];
    assert_eq!(s.checked_at, Some((NOW - 30 * DAY, TimeSource::Timestamp)));
    assert_eq!(s.trust, Trust::Trusted);
    assert_eq!(s.status(), Status::Valid);
    let d = &v.signatures[0];
    assert_eq!(d.revocation[0].status, RevocationStatus::Good);
    assert_eq!(d.revocation[0].revoked_later, Some((NOW - 10 * DAY, Some(Reason::Superseded))));
    // Every status is in the document, valid at the time-stamp's time.
    assert!(d.ltv, "{:?}", d.ltv_note);
    assert_eq!(d.revocation.len(), 2, "signer and intermediate, not the root");
    assert_eq!(d.timestamp_revocation.len(), 2);
    assert_eq!(d.level, Some(PadesLevel::BLT));
    assert!(!d.baseline, "adbe.pkcs7.detached");
    assert_eq!(d.format, SignatureFormat::Pkcs7Detached);
    assert_eq!(d.indication, Indication::TotalPassed);

    // Revoked before the time-stamp: not valid, even with the proof.
    let pdf = add_dss(signed(&o), &[], &crls(NOW - DAY, &[(100, NOW - 40 * DAY, Some(1))]), &[]);
    let v = validate(&pdf);
    assert_eq!(v.report.signatures[0].trust, Trust::Untrusted(TrustProblem::Revoked));
    assert_eq!((v.signatures[0].indication, v.signatures[0].sub_indication), (Indication::TotalFailed, Some(SubIndication::Revoked)));
}

#[test]
fn a_revoked_intermediate() {
    let p = pki();
    let root_crl = crl(&p.root_key, &p.root, NOW - DAY, &[(2, NOW - 5 * DAY, Some(2))]);
    let pdf = add_dss(signed(&SignOpts::new(&p.signer_key, &p.signer)), &[], &[root_crl], &[]);
    let v = validate(&pdf);
    assert_eq!(v.report.signatures[0].trust, Trust::Untrusted(TrustProblem::Revoked));
    assert_eq!(v.signatures[0].sub_indication, Some(SubIndication::RevokedCaNoPoe));
}

#[test]
fn unusable_crls_say_nothing() {
    let p = pki();
    let doc = signed(&SignOpts::new(&p.signer_key, &p.signer));
    let revoked = [(100u64, NOW - 10 * DAY, Some(1u8))];
    let unknown = |crls: Vec<Vec<u8>>| {
        let v = validate(&add_dss(doc.clone(), &[], &crls, &[]));
        let r = v.signatures[0].revocation[0].clone();
        assert_eq!(v.report.signatures[0].trust, Trust::Trusted, "soft-fail");
        assert_eq!(r.status, RevocationStatus::Unknown);
        r.note.unwrap_or_default()
    };
    // Signed by another key than the issuer's.
    let forged = crl(&p.root_key, &p.inter, NOW - DAY, &revoked);
    assert!(unknown(vec![forged]).contains("does not verify"));
    // A delta CRL, and an unknown critical extension.
    let delta = crl_ext(&p.inter_key, &p.inter, NOW - DAY, NOW + DAY, &revoked, vec![ext("2.5.29.27", true, &small(6))]);
    assert!(unknown(vec![delta]).contains("delta"));
    let odd = crl_ext(&p.inter_key, &p.inter, NOW - DAY, NOW + DAY, &revoked, vec![ext("1.2.3.4.9", true, &null())]);
    assert!(unknown(vec![odd]).contains("not supported"));
    // Only for CA certificates (issuing distribution point).
    let only_ca = crl_ext(&p.inter_key, &p.inter, NOW - DAY, NOW + DAY, &revoked, vec![ext("2.5.29.28", true, &seq(&[&tlv(0x82, &[0xff])]))]);
    assert!(unknown(vec![only_ca]).contains("no revocation data"));
    // Out of date at the validation time (no time-stamp: now).
    let stale = crl_ext(&p.inter_key, &p.inter, NOW - 30 * DAY, NOW - 20 * DAY, &[], vec![]);
    assert!(unknown(vec![stale]).contains("not current"));
    // From the future.
    let future = crl(&p.inter_key, &p.inter, NOW + 30 * DAY, &[]);
    assert!(unknown(vec![future]).contains("future"));
}

#[test]
fn a_crl_issued_after_the_certificate_expired_proves_nothing() {
    let p = pki();
    // Signed (and time-stamped) while valid; the CRL comes years later.
    let at = NOW - 5 * YEAR - 100 * DAY;
    let o = SignOpts { timestamp_at: Some(at), ..SignOpts::new(&p.signer_key, &p.expired) };
    let v = validate(&add_dss(signed(&o), &[], &crls(NOW - DAY, &[]), &[]));
    let r = &v.signatures[0].revocation[0];
    assert_eq!(r.status, RevocationStatus::Unknown);
    assert!(r.note.as_deref().unwrap_or_default().contains("expired"), "{r:?}");
    // ... unless the issuer keeps expired certificates on its CRL.
    let keeps = crl_ext(&p.inter_key, &p.inter, NOW - DAY, NOW + DAY, &[], vec![ext("2.5.29.60", false, &generalized_time(NOW - 10 * YEAR))]);
    let v = validate(&add_dss(signed(&o), &[], &[keeps], &[]));
    assert_eq!(v.signatures[0].revocation[0].status, RevocationStatus::Good);
}

#[test]
fn ocsp_responses() {
    let p = pki();
    let doc = signed(&SignOpts::new(&p.signer_key, &p.signer));
    let status_with = |ocsps: Vec<Vec<u8>>, certs: &[&[u8]]| {
        let v = validate(&add_dss(doc.clone(), certs, &[], &ocsps));
        (v.report.signatures[0].trust.clone(), v.signatures[0].revocation[0].clone())
    };
    // By the issuing CA.
    let (t, r) = status_with(vec![ocsp_by_inter(&p.signer, St::Good)], &[]);
    assert_eq!((t, r.status, r.kind), (Trust::Trusted, RevocationStatus::Good, Some(EvidenceKind::Ocsp)));
    // Revoked.
    let (t, r) = status_with(vec![ocsp_by_inter(&p.signer, St::Revoked(NOW - 2 * DAY, 1))], &[]);
    assert_eq!(t, Trust::Untrusted(TrustProblem::Revoked));
    assert_eq!(r.status, RevocationStatus::Revoked { at: NOW - 2 * DAY, reason: Some(Reason::KeyCompromise) });
    // Unknown to the responder; a response about another certificate.
    assert_eq!(status_with(vec![ocsp_by_inter(&p.signer, St::Unknown)], &[]).1.status, RevocationStatus::Unknown);
    assert_eq!(status_with(vec![ocsp_by_inter(&p.ec_signer, St::Revoked(NOW - DAY, 1))], &[]).1.status, RevocationStatus::Unknown);

    // A delegated responder (id-kp-OCSPSigning, issued by the CA), named by key.
    let rk = Key::p256(71);
    let delegated = |serial: u64, nocheck: bool, issuer: (&Key, &[u8])| {
        let mut extra = vec![eku(false, &["1.3.6.1.5.5.7.3.9"])];
        if nocheck {
            extra.push(ext("1.3.6.1.5.5.7.48.1.5", false, &null()));
        }
        cert(
            &CertSpec { subject: name("OCSP Responder", None), serial, not_before: NOW - YEAR, not_after: NOW + YEAR, issuer: Some(issuer), extra, ..Default::default() },
            &rk,
        )
    };
    let by = |responder: &[u8]| {
        ocsp(&OcspSpec {
            signer: (&rk, responder),
            by_key: true,
            ca: &p.inter,
            target: &p.signer,
            status: St::Good,
            this: NOW - 3600,
            next: Some(NOW + DAY),
            produced: NOW - 3600,
            certs: vec![responder],
        })
    };
    let ok = delegated(500, true, (&p.inter_key, &p.inter));
    assert_eq!(status_with(vec![by(&ok)], &[]).1.status, RevocationStatus::Good);
    // Without id-pkix-ocsp-nocheck its own status is needed (a CRL here).
    let checked = delegated(501, false, (&p.inter_key, &p.inter));
    let r = status_with(vec![by(&checked)], &[]).1;
    assert_eq!(r.status, RevocationStatus::Unknown);
    assert!(r.note.unwrap().contains("own revocation status"));
    let v = validate(&add_dss(doc.clone(), &[], &crls(NOW - DAY, &[]), &[by(&checked)]));
    assert_eq!(v.signatures[0].revocation[0].status, RevocationStatus::Good);
    // A responder another CA certified is not authorised.
    let rogue_ca_key = Key::p256(73);
    let rogue_ca = cert(
        &CertSpec { subject: name("PDFRUST Test Qualified CA", Some("PDFRUST Test")), serial: 77, not_before: NOW - YEAR, not_after: NOW + YEAR, ca: true, ..Default::default() },
        &rogue_ca_key,
    );
    let rogue = delegated(502, true, (&rogue_ca_key, &rogue_ca));
    let r = status_with(vec![by(&rogue)], &[]).1;
    assert_eq!(r.status, RevocationStatus::Unknown);
    assert!(r.note.unwrap().contains("not authorised"));
}

#[test]
fn hard_fail_needs_revocation_data() {
    let p = pki();
    let doc = signed(&SignOpts::new(&p.signer_key, &p.signer));
    let hard = Policy { revocation: RevocationMode::HardFail, ..policy() };
    let v = validate_with(&doc, &hard);
    assert!(matches!(&v.report.signatures[0].trust, Trust::Unknown(m) if m.contains("no revocation information")));
    assert_eq!(v.report.signatures[0].status(), Status::TrustUnknown);
    assert_eq!(v.signatures[0].sub_indication, Some(SubIndication::TryLater));
    // Soft-fail (the default) reports it without changing the status.
    let v = validate(&doc);
    assert_eq!(v.report.signatures[0].status(), Status::Valid);
    assert!(v.signatures[0].checks.iter().any(|c| c.id == "revocation" && c.result == pdfrust_sign::policy::CheckResult::Indeterminate));
    // With the data, hard-fail passes.
    let v = validate_with(&add_dss(doc.clone(), &[], &crls(NOW - DAY, &[]), &[]), &hard);
    assert_eq!(v.report.signatures[0].trust, Trust::Trusted);
    // Revocation off: not even a revoked certificate is noticed.
    let off = Policy { revocation: RevocationMode::Off, ..policy() };
    let v = validate_with(&add_dss(doc, &[], &crls(NOW - DAY, &[(100, NOW - DAY, None)]), &[]), &off);
    assert_eq!(v.report.signatures[0].trust, Trust::Trusted);
}

#[test]
fn revocation_data_inside_the_signature() {
    let p = pki();
    let revoked = crl(&p.inter_key, &p.inter, NOW - DAY, &[(100, NOW - 10 * DAY, None)]);
    // adbe-revocationInfoArchival.
    let archival = seq(&[&explicit(0, &seq(&[&revoked]))]);
    let attr = seq(&[&oid("1.2.840.113583.1.1.8"), &set_of(&[&archival])]);
    let o = SignOpts { extra_signed_attrs: vec![attr], ..SignOpts::new(&p.signer_key, &p.signer) };
    let v = validate(&signed(&o));
    assert_eq!(v.report.signatures[0].trust, Trust::Untrusted(TrustProblem::Revoked));
    assert_eq!(v.signatures[0].revocation[0].source, Some(RevocationSource::SignedAttribute));
    // The SignedData crls field, with an OCSP response as other revocation info.
    let good = ocsp_by_inter(&p.signer, St::Good);
    let other = tlv(0xa1, &[oid("1.3.6.1.5.5.7.16.2"), good].concat());
    let o = SignOpts { crls: vec![crl(&p.root_key, &p.root, NOW - DAY, &[]), other], ..SignOpts::new(&p.signer_key, &p.signer) };
    let v = validate(&signed(&o));
    let d = &v.signatures[0];
    assert_eq!(v.report.signatures[0].trust, Trust::Trusted);
    assert_eq!((d.revocation[0].source, d.revocation[0].kind), (Some(RevocationSource::SignedData), Some(EvidenceKind::Ocsp)));
    assert_eq!((d.revocation[1].source, d.revocation[1].kind), (Some(RevocationSource::SignedData), Some(EvidenceKind::Crl)));
}

// ------------------------------------------------------------ time-stamps

#[test]
fn pades_levels_up_to_lta() {
    let p = pki();
    let o = SignOpts { timestamp_at: Some(NOW - 2 * DAY), sub_filter: "ETSI.CAdES.detached", ..SignOpts::new(&p.signer_key, &p.signer) };
    let bt = signed(&o);
    let v = validate(&bt);
    assert_eq!((v.signatures[0].level, v.signatures[0].baseline), (Some(PadesLevel::BT), true));
    assert_eq!(v.signatures[0].format, SignatureFormat::CadesDetached);
    let lt = add_dss(bt, &[], &crls(NOW - DAY, &[]), &[]);
    let v = validate(&lt);
    assert_eq!(v.signatures[0].level, Some(PadesLevel::BLT));
    assert!(v.signatures[0].ltv);
    let lta = add_doc_ts(lt, NOW - DAY / 2, None);
    let v = validate(&lta);
    assert_eq!(v.report.signatures.len(), 2);
    assert_eq!(v.report.status(), Status::Valid, "{:?}", v.report.signatures.iter().map(|s| (&s.coverage, &s.trust)).collect::<Vec<_>>());
    assert_eq!(v.signatures[0].level, Some(PadesLevel::BLTA));
    let dts = &v.signatures[1];
    assert_eq!(dts.format, SignatureFormat::DocTimeStamp);
    assert_eq!(dts.level, None);
    assert!(dts.ltv, "{:?}", dts.ltv_note);
    // A signature without any time-stamp is B-B.
    let v = validate(&signed(&SignOpts { sub_filter: "ETSI.CAdES.detached", ..SignOpts::new(&p.signer_key, &p.signer) }));
    assert_eq!(v.signatures[0].level, Some(PadesLevel::BB));
    assert!(!v.signatures[0].ltv);
}

#[test]
fn a_document_time_stamp_proves_an_expired_certificate_was_valid() {
    let p = pki();
    // Signed while the certificate was valid, no signature time-stamp.
    let doc = add_dss(signed(&SignOpts::new(&p.signer_key, &p.expired)), &[], &[], &[]);
    assert_eq!(validate(&doc).report.signatures[0].status(), Status::NotValidAtSigning);
    let at = NOW - 5 * YEAR - 100 * DAY;
    let v = validate(&add_doc_ts(doc, at, None));
    let s = &v.report.signatures[0];
    assert_eq!(s.checked_at, Some((at, TimeSource::Timestamp)));
    assert_eq!(s.validity, Validity::Valid);
    assert_eq!(s.status(), Status::Valid);
    assert_eq!(v.signatures[0].proof_of_existence, Some(at));
    assert_eq!(v.signatures[0].level, Some(PadesLevel::BT));
}

#[test]
fn an_archive_time_stamp_keeps_an_expired_time_stamping_certificate_valid() {
    let p = pki();
    // A TSA whose certificate expired two years ago.
    let old_key = Key::p256(81);
    let old_tsa = cert(
        &CertSpec {
            subject: name("Old TSA", Some("PDFRUST Test")),
            serial: 600,
            not_before: NOW - 6 * YEAR,
            not_after: NOW - 2 * YEAR,
            issuer: Some((&p.inter_key, &p.inter)),
            extra: vec![eku(true, &["1.3.6.1.5.5.7.3.8"])],
            ..Default::default()
        },
        &old_key,
    );
    let at = NOW - 5 * YEAR - 100 * DAY;
    let o = SignOpts { timestamp_at: Some(at), tsa: Some((&old_key, &old_tsa)), ..SignOpts::new(&p.signer_key, &p.expired) };
    let doc = add_dss(signed(&o), &[], &[], &[]);
    // By default the authority is checked at the time it stamped.
    assert_eq!(validate(&doc).report.signatures[0].status(), Status::Valid);
    // Strictly, its certificate must be valid now or at a later proof.
    let strict = Policy { timestamps: TimestampRule::Strict, ..policy() };
    let v = validate_with(&doc, &strict);
    assert_eq!(v.report.signatures[0].checked_at, Some((NOW, TimeSource::Now)));
    assert_eq!(v.report.signatures[0].status(), Status::NotValidAtSigning);
    // An archive time-stamp while the old authority was valid.
    let archived = add_doc_ts(doc, NOW - 3 * YEAR, None);
    let v = validate_with(&archived, &strict);
    let s = &v.report.signatures[0];
    assert_eq!(s.timestamp.as_ref().unwrap().trust, Trust::Trusted);
    assert_eq!(s.checked_at, Some((at, TimeSource::Timestamp)));
    assert_eq!(s.status(), Status::Valid);
    // The archive time-stamp itself is checked now.
    assert_eq!(v.report.signatures[1].checked_at, Some((NOW, TimeSource::Now)));
}

#[test]
fn a_compromised_time_stamping_key_voids_its_stamps() {
    let p = pki();
    let at = NOW - 5 * YEAR - 100 * DAY;
    let o = SignOpts { timestamp_at: Some(at), ..SignOpts::new(&p.signer_key, &p.expired) };
    // The test TSA (serial 104) revoked for key compromise later on.
    let pdf = add_dss(signed(&o), &[], &crls(NOW - DAY, &[(104, NOW - YEAR, Some(1))]), &[]);
    let v = validate(&pdf);
    let s = &v.report.signatures[0];
    assert_eq!(s.timestamp.as_ref().unwrap().trust, Trust::Untrusted(TrustProblem::Revoked));
    assert_eq!(s.checked_at, Some((NOW, TimeSource::Now)));
    assert_eq!(s.status(), Status::NotValidAtSigning);
    // Superseded (no compromise) leaves the stamp good.
    let pdf = add_dss(signed(&o), &[], &crls(NOW - DAY, &[(104, NOW - YEAR, Some(4))]), &[]);
    assert_eq!(validate(&pdf).report.signatures[0].status(), Status::Valid);
}

#[test]
fn a_sha1_time_stamp_proves_no_time() {
    let p = pki();
    let doc = add_dss(signed(&SignOpts::new(&p.signer_key, &p.expired)), &[], &[], &[]);
    let at = NOW - 5 * YEAR - 100 * DAY;
    // A document time-stamp whose imprint is SHA-1 (its signature SHA-256).
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> >> /Annots [5 0 R 8 0 R] >>";
    let pdf = update(
        doc,
        &[
            (1, CATALOG_TWO),
            (3, page),
            (8, "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /T (Archive) /P 3 0 R /V 9 0 R >>"),
            (9, &sig_dict("ETSI.RFC3161", true)),
        ],
        60,
    );
    let pdf = fill(pdf, |parts| {
        let tst = seq(&[&small(1), &oid("1.2.3.4.1"), &seq(&[&seq(&[&oid("1.3.14.3.2.26")]), &octets(&sha1(&parts.concat()))]), &small(9), &generalized_time(at)]);
        let o = SignOpts { chain: vec![&p.inter], signing_time: None, ..SignOpts::new(&p.tsa_key, &p.tsa) };
        signed_data(&o, "1.2.840.113549.1.9.16.1.4", None, Some(&tst))
    });
    let v = validate(&pdf);
    assert_eq!(v.report.signatures[1].integrity, pdfrust_sign::Integrity::Valid);
    assert!(matches!(&v.report.signatures[1].trust, Trust::Unknown(m) if m.contains("SHA-1")));
    assert_eq!(v.report.signatures[1].status(), Status::WeakAlgorithm);
    assert_eq!(v.report.signatures[1].algorithm.as_ref().unwrap().digest, pdfrust_sign::DigestAlg::Sha1);
    // The signature is still checked now: expired.
    assert_eq!(v.report.signatures[0].checked_at, Some((NOW, TimeSource::Now)));
    assert_eq!(v.report.signatures[0].status(), Status::NotValidAtSigning);
}

// ------------------------------------------------------------ chains

fn ca_with(serial: u64, extra: Vec<Vec<u8>>) -> (Key, Vec<u8>) {
    let p = pki();
    let k = Key::p256(90 + serial as u8 % 50);
    let c = cert(
        &CertSpec {
            subject: name(&format!("Constrained CA {serial}"), Some("PDFRUST Test")),
            serial,
            not_before: NOW - YEAR,
            not_after: NOW + 5 * YEAR,
            ca: true,
            issuer: Some((&p.root_key, &p.root)),
            extra,
            ..Default::default()
        },
        &k,
    );
    (k, c)
}

fn leaf_under(ca: &(Key, Vec<u8>), serial: u64, extra: Vec<Vec<u8>>) -> Trust {
    let p = pki();
    let k = Key::p256(140 + serial as u8 % 50);
    let c = cert(
        &CertSpec {
            subject: name("Constrained signer", None),
            serial,
            not_before: NOW - YEAR,
            not_after: NOW + YEAR,
            issuer: Some((&ca.0, &ca.1)),
            extra,
            ..Default::default()
        },
        &k,
    );
    let pdf = signed(&SignOpts { chain: vec![&ca.1, &p.root], ..SignOpts::new(&k, &c) });
    validate(&pdf).report.signatures[0].trust.clone()
}

fn policies(list: &[&str]) -> Vec<u8> {
    let items: Vec<Vec<u8>> = list.iter().map(|o| seq(&[&oid(o)])).collect();
    let refs: Vec<&[u8]> = items.iter().map(|i| i.as_slice()).collect();
    ext("2.5.29.32", false, &seq(&refs))
}

#[test]
fn policy_constraints_are_enforced() {
    let require = ext("2.5.29.36", true, &seq(&[&tlv(0x80, &[0])]));
    // An explicit policy is required: the leaf has none.
    let ca = ca_with(700, vec![require.clone(), policies(&["2.5.29.32.0"])]);
    assert_eq!(leaf_under(&ca, 701, vec![]), Trust::Untrusted(TrustProblem::ChainConstraints));
    // The leaf's policy is carried by the CA's anyPolicy.
    assert_eq!(leaf_under(&ca, 702, vec![policies(&["1.2.3.4"])]), Trust::Trusted);
    // A policy the CA does not allow.
    let ca = ca_with(710, vec![require.clone(), policies(&["1.2.3.5"])]);
    assert_eq!(leaf_under(&ca, 711, vec![policies(&["1.2.3.4"])]), Trust::Untrusted(TrustProblem::ChainConstraints));
    // Mapped: 1.2.3.5 in the CA's domain is 1.2.3.4 in the subject's.
    let ca = ca_with(720, vec![require.clone(), policies(&["1.2.3.5"]), ext("2.5.29.33", true, &seq(&[&seq(&[&oid("1.2.3.5"), &oid("1.2.3.4")])]))]);
    assert_eq!(leaf_under(&ca, 721, vec![policies(&["1.2.3.4"])]), Trust::Trusted);
    // inhibitAnyPolicy 0: the CA's anyPolicy no longer counts for the leaf.
    let ca = ca_with(730, vec![require.clone(), policies(&["2.5.29.32.0"]), ext("2.5.29.54", true, &small(0))]);
    assert_eq!(leaf_under(&ca, 731, vec![policies(&["2.5.29.32.0"])]), Trust::Untrusted(TrustProblem::ChainConstraints));
    // Without a requirement, policies do not matter.
    let ca = ca_with(740, vec![policies(&["1.2.3.5"])]);
    assert_eq!(leaf_under(&ca, 741, vec![policies(&["1.2.3.4"])]), Trust::Trusted);
    // An unreadable critical policy constraint fails closed.
    let ca = ca_with(750, vec![ext("2.5.29.36", true, &tlv(0x04, b"x")), policies(&["1.2.3.5"])]);
    assert_eq!(leaf_under(&ca, 751, vec![policies(&["1.2.3.4"])]), Trust::Untrusted(TrustProblem::ChainConstraints));
}

#[test]
fn an_intermediate_eku_restricts_the_chain() {
    let ca = ca_with(760, vec![eku(false, &["1.3.6.1.5.5.7.3.1"])]);
    assert_eq!(leaf_under(&ca, 761, vec![]), Trust::Untrusted(TrustProblem::NotForSigning));
    let ca = ca_with(770, vec![eku(false, &["1.3.6.1.5.5.7.3.1", "1.3.6.1.5.5.7.3.4"])]);
    assert_eq!(leaf_under(&ca, 771, vec![]), Trust::Trusted);
}

// ------------------------------------------------------------ downloads

#[derive(Default)]
struct Canned {
    answer: Vec<u8>,
    asked: Mutex<Vec<String>>,
}

impl Fetch for Canned {
    fn fetch(&self, req: &FetchRequest<'_>) -> Result<Vec<u8>, String> {
        self.asked.lock().unwrap().push(req.url.to_owned());
        assert!(req.max_len > 0 && !req.timeout.is_zero());
        Ok(self.answer.clone())
    }
}

#[test]
fn downloads_only_with_the_opt_in() {
    let p = pki();
    let aia = ext(
        "1.3.6.1.5.5.7.1.1",
        false,
        &seq(&[
            &seq(&[&oid("1.3.6.1.5.5.7.48.1"), &tlv(0x86, b"ldap://ocsp.test/")]),
            &seq(&[&oid("1.3.6.1.5.5.7.48.1"), &tlv(0x86, b"http://ocsp.test/")]),
        ]),
    );
    let k = Key::p256(97);
    let leaf = cert(
        &CertSpec {
            subject: name("Online signer", None),
            serial: 800,
            not_before: NOW - YEAR,
            not_after: NOW + YEAR,
            issuer: Some((&p.inter_key, &p.inter)),
            extra: vec![aia],
            ..Default::default()
        },
        &k,
    );
    let pdf = signed(&SignOpts::new(&k, &leaf));
    let canned = Arc::new(Canned { answer: ocsp_by_inter(&leaf, St::Good), ..Default::default() });
    // A fetcher, but no opt-in: nothing is asked.
    let offline = Policy { fetcher: Some(canned.clone()), ..policy() };
    let v = validate_with(&pdf, &offline);
    assert_eq!(v.signatures[0].revocation[0].status, RevocationStatus::Unknown);
    assert!(canned.asked.lock().unwrap().is_empty());
    // With it: only the http address.
    let online = Policy { online: true, ..offline };
    let v = validate_with(&pdf, &online);
    let r = &v.signatures[0].revocation[0];
    assert_eq!((r.status, r.source), (RevocationStatus::Good, Some(RevocationSource::Online)));
    assert!(canned.asked.lock().unwrap().iter().all(|u| u == "http://ocsp.test/"));
    assert!(v.signatures[0].downloads.iter().any(|d| d.contains("not http")));
    // Downloaded data is not "in the document".
    assert!(!v.signatures[0].ltv);
}

// ------------------------------------------------------------ report

#[test]
fn the_report_lists_the_checks() {
    let p = pki();
    let o = SignOpts { timestamp_at: Some(NOW - 2 * DAY), ..SignOpts::new(&p.signer_key, &p.signer) };
    let v = validate(&add_dss(signed(&o), &[], &crls(NOW - DAY, &[]), &[]));
    let d = &v.signatures[0];
    assert_eq!(d.indication, Indication::TotalPassed);
    for id in ["format", "message-digest", "signature-value", "document-changes", "revocation", "certificate-chain", "signature-timestamp"] {
        assert!(d.checks.iter().any(|c| c.id == id), "{id}");
    }
    let text = v.to_text();
    assert!(text.contains("TOTAL-PASSED") && text.contains("long-term validation: enabled"), "{text}");
    let json = v.to_json();
    assert!(json.starts_with("{\"signatures\":[{") && json.contains("\"indication\":\"TOTAL-PASSED\"") && json.contains("\"ltv\":true"), "{json}");
    // A broken signature.
    let v = validate(&signed(&SignOpts { corrupt_signature: true, ..SignOpts::new(&p.signer_key, &p.signer) }));
    assert_eq!((v.signatures[0].indication, v.signatures[0].sub_indication), (Indication::TotalFailed, Some(SubIndication::SigCryptoFailure)));
    // A changed document.
    let v = validate(&change_content(signed(&SignOpts::new(&p.signer_key, &p.signer))));
    assert_eq!((v.signatures[0].indication, v.signatures[0].sub_indication), (Indication::TotalFailed, Some(SubIndication::SigConstraintsFailure)));
}

#[cfg(windows)]
#[test]
fn the_windows_store_takes_the_embedded_data() {
    // Offline; the test root is not installed: never valid, and no crash
    // with CRLs and OCSP responses handed to the chain engine.
    let p = pki();
    let pdf = add_dss(signed(&SignOpts::new(&p.signer_key, &p.signer)), &[], &crls(NOW - DAY, &[]), &[ocsp_by_inter(&p.signer, St::Good)]);
    let v = validate_with(&pdf, &Policy { validation_time: Some(NOW), ..Policy::new(TrustStore::System { offline: true }) });
    assert_ne!(v.report.signatures[0].status(), Status::Valid);
    // With the test root as an additional anchor (as a trust list would add it).
    let anchors = vec![pdfrust_sign::policy::Anchor { cert: p.root.clone(), source: pdfrust_sign::policy::TrustSource::Aatl }];
    let v = validate_with(&pdf, &Policy { anchors, validation_time: Some(NOW), ..Policy::new(TrustStore::System { offline: true }) });
    assert_eq!(v.report.signatures[0].trust, Trust::Trusted);
    assert_eq!(v.signatures[0].trust_source, Some(pdfrust_sign::policy::TrustSource::Aatl));
}
