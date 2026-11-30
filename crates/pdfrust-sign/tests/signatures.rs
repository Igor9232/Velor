//! Signature checks on documents signed here, with a test PKI and a
//! custom root store (nothing is installed in the system's store).

mod common;

use common::*;
use hayro_syntax::Pdf;
use pdfrust_sign::asn1::{null, seq};
use pdfrust_sign::{
    check, check_at, has_signature_fields, Change, Coverage, DigestAlg, Integrity, Kind, QcType, Report, Scheme, Status, TimeSource, Trust,
    TrustProblem, TrustStore, Validity,
};

fn roots() -> TrustStore {
    TrustStore::Roots(vec![pki().root.clone()])
}

fn report_with(pdf: &[u8], store: &TrustStore) -> Report {
    let doc = Pdf::new(pdf.to_vec()).expect("the test document parses");
    assert!(has_signature_fields(&doc));
    // Checked as of the test PKI's "now", so the tests do not age.
    check_at(&doc, store, NOW).expect("signature fields")
}

fn report(pdf: &[u8]) -> Report {
    report_with(pdf, &roots())
}

#[test]
fn a_valid_signature() {
    let p = pki();
    let pdf = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    let r = report(&pdf);
    assert_eq!(r.signatures.len(), 1);
    assert_eq!(r.empty_fields, 0);
    let s = &r.signatures[0];
    assert_eq!(s.integrity, Integrity::Valid);
    assert_eq!(s.coverage, Coverage::Whole);
    assert_eq!(s.trust, Trust::Trusted);
    assert_eq!(s.validity, Validity::Valid);
    assert_eq!(s.status(), Status::Valid);
    assert_eq!(r.status(), Status::Valid);
    assert_eq!(s.kind, Kind::Signature);
    assert_eq!(s.field, "Signature1");
    assert_eq!(s.sub_filter, "adbe.pkcs7.detached");
    assert_eq!(s.filter, "Adobe.PPKLite");
    assert_eq!(s.reason.as_deref(), Some("Ugovor o suradnji"));
    assert_eq!(s.location.as_deref(), Some("Zagreb"));
    assert_eq!(s.contact.as_deref(), Some("ivana@example.hr"));
    assert_eq!(s.name.as_deref(), Some("Ivana Horvat"));
    assert_eq!(s.m, Some(NOW));
    assert_eq!(s.signing_time, Some(NOW));
    // The signing-time attribute is shown, but the certificate is checked now.
    assert_eq!(s.checked_at, Some((NOW, TimeSource::Now)));
    let c = s.signer.as_ref().unwrap();
    assert_eq!(c.subject.common_name.as_deref(), Some("Ivana Horvat"));
    assert_eq!(c.subject.organization.as_deref(), Some("Primjer d.o.o."));
    assert_eq!(c.issuer.common_name.as_deref(), Some("PDFRUST Test Qualified CA"));
    assert_eq!(c.subject.full, "CN=Ivana Horvat, O=Primjer d.o.o., C=HR");
    assert_eq!(c.serial, "64");
    assert!(c.qualified && c.qscd);
    assert_eq!(c.qc_types, vec![QcType::ESign]);
    assert_eq!(s.signer_name().as_deref(), Some("Ivana Horvat"));
    assert_eq!(s.certificates.len(), 3);
    assert_eq!(s.signer_index, Some(0));
    let a = s.algorithm.as_ref().unwrap();
    assert_eq!((a.digest, a.scheme, a.key_bits), (DigestAlg::Sha256, Scheme::RsaPkcs1, 2048));
    assert!(s.timestamp.is_none());
}

#[test]
fn bytes_appended_after_signing() {
    let p = pki();
    let pdf = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    // Trailing white space is not a change.
    let mut padded = pdf.clone();
    padded.extend_from_slice(b"\r\n\n");
    assert_eq!(report(&padded).signatures[0].coverage, Coverage::Whole);
    let mut appended = pdf;
    appended.extend_from_slice(b"% appended by someone\n");
    let s = &report(&appended).signatures[0];
    assert_eq!(s.integrity, Integrity::Valid, "the signed bytes themselves are intact");
    match &s.coverage {
        Coverage::Appended { bytes, updates, later_signatures, change } => {
            assert_eq!(*bytes, 22);
            assert_eq!(*updates, 0);
            assert_eq!(*later_signatures, 0);
            assert_eq!(*change, Change::Unknown);
        }
        c => panic!("{c:?}"),
    }
    assert_eq!(s.status(), Status::Changed);
}

#[test]
fn content_changed_in_a_later_update() {
    let p = pki();
    let pdf = change_content(signed_doc(&SignOpts::new(&p.signer_key, &p.signer)));
    // The reader sees the changed text.
    let doc = Pdf::new(pdf.clone()).unwrap();
    let text = doc.pages()[0].page_stream().unwrap().to_vec();
    assert!(String::from_utf8_lossy(&text).contains("92.500,00"));
    let r = report(&pdf);
    let s = &r.signatures[0];
    assert_eq!(s.integrity, Integrity::Valid);
    match &s.coverage {
        Coverage::Appended { updates, change, .. } => {
            assert_eq!(*updates, 1);
            assert_eq!(*change, Change::Content);
        }
        c => panic!("{c:?}"),
    }
    assert_eq!(r.status(), Status::Changed);
}

#[test]
fn a_comment_added_after_signing() {
    let p = pki();
    let pdf = add_comment(signed_doc(&SignOpts::new(&p.signer_key, &p.signer)));
    let s = &report(&pdf).signatures[0];
    assert!(matches!(s.coverage, Coverage::Appended { change: Change::Annotations, .. }), "{:?}", s.coverage);
    assert_eq!(s.status(), Status::Changed);
}

#[test]
fn a_second_signature_does_not_change_the_first() {
    let p = pki();
    let first = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    let pdf = countersign(first, &SignOpts::new(&p.ec_key, &p.ec_signer));
    let r = report(&pdf);
    assert_eq!(r.signatures.len(), 2);
    let (a, b) = (&r.signatures[0], &r.signatures[1]);
    assert_eq!(a.field, "Signature1");
    assert_eq!(b.field, "Signature2");
    match &a.coverage {
        Coverage::Appended { later_signatures, change, updates, .. } => {
            assert_eq!((*later_signatures, *change, *updates), (1, Change::Signatures, 1));
        }
        c => panic!("{c:?}"),
    }
    assert_eq!(a.status(), Status::Valid);
    assert_eq!(b.coverage, Coverage::Whole);
    assert_eq!(b.status(), Status::Valid);
    assert_eq!(b.signer_name().as_deref(), Some("Marko Kovač"));
    assert_eq!(r.status(), Status::Valid);
    // A content change after both signatures shows on both.
    let r = report(&change_content(pdf));
    assert!(r.signatures.iter().all(|s| s.status() == Status::Changed));
}

#[test]
fn a_corrupted_signature_value() {
    let p = pki();
    let pdf = signed_doc(&SignOpts { corrupt_signature: true, ..SignOpts::new(&p.signer_key, &p.signer) });
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.integrity, Integrity::BadSignature);
    assert_eq!(s.status(), Status::Invalid);
    // The signer is still shown.
    assert_eq!(s.signer_name().as_deref(), Some("Ivana Horvat"));
}

#[test]
fn a_wrong_message_digest() {
    let p = pki();
    let pdf = signed_doc(&SignOpts { wrong_digest: true, ..SignOpts::new(&p.signer_key, &p.signer) });
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.integrity, Integrity::DigestMismatch);
    assert_eq!(s.status(), Status::Invalid);
}

#[test]
fn signed_bytes_changed_in_place() {
    let p = pki();
    let mut pdf = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    let at = pdf.windows(9).position(|w| w == b"12.500,00").unwrap();
    pdf[at] = b'9';
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.integrity, Integrity::DigestMismatch);
    assert_eq!(s.status(), Status::Invalid);
}

#[test]
fn a_signing_certificate_attribute_for_another_certificate() {
    let p = pki();
    let pdf = signed_doc(&SignOpts { wrong_cert_ref: true, ..SignOpts::new(&p.signer_key, &p.signer) });
    assert_eq!(report(&pdf).signatures[0].integrity, Integrity::CertificateMismatch);
}

#[test]
fn an_expired_certificate() {
    let p = pki();
    let pdf = signed_doc(&SignOpts::new(&p.signer_key, &p.expired));
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.integrity, Integrity::Valid);
    assert_eq!(s.validity, Validity::Expired);
    assert_eq!(s.trust, Trust::Untrusted(TrustProblem::NotTimeValid));
    assert_eq!(s.status(), Status::NotValidAtSigning);
}

#[test]
fn an_untrusted_root() {
    let p = pki();
    let pdf = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    let other = TrustStore::Roots(vec![p.other_root.clone()]);
    let s = &report_with(&pdf, &other).signatures[0];
    assert_eq!(s.integrity, Integrity::Valid);
    assert_eq!(s.trust, Trust::Untrusted(TrustProblem::UntrustedRoot));
    assert_eq!(s.status(), Status::Untrusted);
    // Without the root and intermediate in the signature: the chain stops.
    let pdf = signed_doc(&SignOpts { chain: vec![], ..SignOpts::new(&p.signer_key, &p.signer) });
    let s = &report_with(&pdf, &other).signatures[0];
    assert_eq!(s.trust, Trust::Untrusted(TrustProblem::Incomplete));
    // With the right root, the intermediate alone is enough.
    let pdf = signed_doc(&SignOpts { chain: vec![&p.inter], ..SignOpts::new(&p.signer_key, &p.signer) });
    assert_eq!(report(&pdf).signatures[0].trust, Trust::Trusted);
}

#[test]
fn ecdsa_and_pss_signatures() {
    let p = pki();
    for (key, cert, pss, scheme, digest) in [
        (&p.ec_key, &p.ec_signer, false, Scheme::EcdsaP256, DigestAlg::Sha256),
        (&p.ec384_key, &p.ec384_signer, false, Scheme::EcdsaP384, DigestAlg::Sha384),
        (&p.signer_key, &p.signer, true, Scheme::RsaPss, DigestAlg::Sha256),
    ] {
        let pdf = signed_doc(&SignOpts { pss, ..SignOpts::new(key, cert) });
        let s = &report(&pdf).signatures[0];
        assert_eq!(s.status(), Status::Valid, "{scheme:?}: {:?}", s.integrity);
        let a = s.algorithm.as_ref().unwrap();
        assert_eq!((a.scheme, a.digest), (scheme, digest));
        let bad = signed_doc(&SignOpts { pss, corrupt_signature: true, ..SignOpts::new(key, cert) });
        assert_eq!(report(&bad).signatures[0].integrity, Integrity::BadSignature, "{scheme:?}");
    }
}

#[test]
fn cades_and_pkcs7_sha1() {
    let p = pki();
    for (sub, status, digest) in
        [("ETSI.CAdES.detached", Status::Valid, DigestAlg::Sha256), ("adbe.pkcs7.sha1", Status::WeakAlgorithm, DigestAlg::Sha1)]
    {
        let pdf = signed_doc(&SignOpts { sub_filter: sub, ..SignOpts::new(&p.signer_key, &p.signer) });
        let s = &report(&pdf).signatures[0];
        assert_eq!(s.sub_filter, sub);
        assert_eq!(s.integrity, Integrity::Valid, "{sub}");
        // adbe.pkcs7.sha1 signs a SHA-1 digest of the document: weak.
        assert_eq!(s.algorithm.as_ref().unwrap().digest, digest, "{sub}");
        assert_eq!(s.status(), status, "{sub}: {:?}", s.integrity);
    }
    // adbe.pkcs7.sha1 whose signed content is not the digest of the ranges.
    let mut pdf = signed_doc(&SignOpts { sub_filter: "adbe.pkcs7.sha1", ..SignOpts::new(&p.signer_key, &p.signer) });
    let at = pdf.windows(9).position(|w| w == b"12.500,00").unwrap();
    pdf[at] = b'7';
    assert_eq!(report(&pdf).signatures[0].integrity, Integrity::DigestMismatch);
}

#[test]
fn a_time_stamp_decides_the_validity() {
    let p = pki();
    // The certificate expired years before "now" and before the signing-time
    // attribute claims, but the time-stamp puts the signature in its validity.
    let at = NOW - 5 * YEAR - 100 * 86_400;
    let pdf = signed_doc(&SignOpts { timestamp_at: Some(at), signing_time: Some(NOW), ..SignOpts::new(&p.signer_key, &p.expired) });
    let s = &report(&pdf).signatures[0];
    let t = s.timestamp.as_ref().expect("time-stamp");
    assert_eq!(t.integrity, Integrity::Valid);
    assert_eq!(t.time, Some(at));
    assert_eq!(t.tsa.as_ref().unwrap().subject.common_name.as_deref(), Some("PDFRUST Test Time-Stamping Authority"));
    assert_eq!(t.trust, Trust::Trusted);
    assert_eq!(s.checked_at, Some((at, TimeSource::Timestamp)));
    assert_eq!(s.validity, Validity::Valid);
    assert_eq!(s.status(), Status::Valid);
}

#[test]
fn a_document_time_stamp() {
    let pdf = doc_timestamped(NOW);
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.kind, Kind::DocTimeStamp);
    assert_eq!(s.integrity, Integrity::Valid);
    assert_eq!(s.checked_at, Some((NOW, TimeSource::Timestamp)));
    assert_eq!(s.signer.as_ref().unwrap().subject.common_name.as_deref(), Some("PDFRUST Test Time-Stamping Authority"));
    assert_eq!(s.status(), Status::Valid);
    let mut bad = pdf.clone();
    let at = bad.windows(9).position(|w| w == b"12.500,00").unwrap();
    bad[at] = b'8';
    assert_eq!(report(&bad).signatures[0].integrity, Integrity::DigestMismatch);
}

#[test]
fn documents_without_signatures() {
    // A form without signature fields, and one with an empty signature field.
    let mut w = Writer::new();
    w.obj(1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>")
        .obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>")
        .obj(4, "<< /FT /Tx /T (Name) /V (x) >>");
    let doc = Pdf::new(w.finish(5, None)).unwrap();
    assert!(!has_signature_fields(&doc));
    assert!(check(&doc, &roots()).is_none());

    let mut w = Writer::new();
    w.obj(1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>")
        .obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>")
        .obj(4, "<< /FT /Sig /T (Sign here) /Kids [5 0 R] >>")
        .obj(5, "<< /Type /Annot /Subtype /Widget /Parent 4 0 R /Rect [0 0 10 10] >>");
    let doc = Pdf::new(w.finish(6, None)).unwrap();
    assert!(has_signature_fields(&doc));
    let r = check(&doc, &roots()).unwrap();
    assert!(r.signatures.is_empty());
    assert_eq!(r.empty_fields, 1);
}

#[test]
fn the_test_corpus_has_no_signatures() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata");
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().is_some_and(|x| x == "pdf") {
            let file = std::fs::File::open(&path).unwrap();
            let data = std::fs::read(&path).unwrap();
            drop(file);
            let doc = Pdf::new(data).unwrap();
            let t = std::time::Instant::now();
            assert!(!has_signature_fields(&doc), "{}", path.display());
            assert!(t.elapsed().as_millis() < 50, "the cheap check is cheap: {:?}", t.elapsed());
        }
    }
}

#[cfg(windows)]
#[test]
fn the_windows_store_does_not_trust_the_test_root() {
    // Offline: no root update or issuer download. The test root is not in
    // the store, so the chain is not trusted (or the check reports why not).
    let p = pki();
    let pdf = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    let s = &report_with(&pdf, &TrustStore::System { offline: true }).signatures[0];
    assert_eq!(s.integrity, Integrity::Valid);
    assert!(matches!(s.trust, Trust::Untrusted(_) | Trust::Unknown(_)), "{:?}", s.trust);
    assert_ne!(s.status(), Status::Valid);
}

// ------------------------------------------------------------ hardening

/// A certificate issued by `issuer` (key, certificate).
fn issue(cn: &str, serial: u64, key: &Key, issuer: (&Key, &[u8]), ca: bool, f: impl FnOnce(&mut CertSpec)) -> Vec<u8> {
    let mut spec = CertSpec {
        subject: name(cn, Some("PDFRUST Test")),
        serial,
        not_before: NOW - YEAR,
        not_after: NOW + 2 * YEAR,
        ca,
        issuer: Some(issuer),
        ..Default::default()
    };
    f(&mut spec);
    cert(&spec, key)
}

#[test]
fn a_backdated_signing_time_does_not_save_an_expired_certificate() {
    let p = pki();
    // The signing-time attribute (and /M) claim a time inside the expired
    // certificate's validity; nothing proves it.
    let claimed = NOW - 5 * YEAR - 100 * 86_400;
    let pdf = signed_doc(&SignOpts { signing_time: Some(claimed), ..SignOpts::new(&p.signer_key, &p.expired) });
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.integrity, Integrity::Valid);
    assert_eq!(s.signing_time, Some(claimed), "still shown");
    assert_eq!(s.checked_at, Some((NOW, TimeSource::Now)));
    assert_eq!(s.validity, Validity::Expired);
    assert_eq!(s.status(), Status::NotValidAtSigning);
}

#[test]
fn a_time_stamp_by_an_untrusted_authority_does_not_backdate() {
    let p = pki();
    let rogue_key = Key::p256(41);
    let rogue = cert(
        &CertSpec {
            subject: name("Rogue TSA", None),
            serial: 66,
            not_before: NOW - 10 * YEAR,
            not_after: NOW + 10 * YEAR,
            extra: vec![eku(true, &["1.3.6.1.5.5.7.3.8"])],
            ..Default::default()
        },
        &rogue_key,
    );
    let at = NOW - 5 * YEAR - 100 * 86_400;
    let pdf = signed_doc(&SignOpts { timestamp_at: Some(at), tsa: Some((&rogue_key, &rogue)), ..SignOpts::new(&p.signer_key, &p.expired) });
    let s = &report(&pdf).signatures[0];
    let t = s.timestamp.as_ref().unwrap();
    assert_eq!(t.integrity, Integrity::Valid, "the token itself verifies");
    assert_eq!(t.trust, Trust::Untrusted(TrustProblem::UntrustedRoot));
    assert_eq!(s.checked_at, Some((NOW, TimeSource::Now)));
    assert_eq!(s.validity, Validity::Expired);
    assert_eq!(s.status(), Status::NotValidAtSigning);

    // A document time-stamp by it proves no time either.
    let pdf = fill(unsigned_doc("ETSI.RFC3161", true), |parts| {
        timestamp_token_by(&Hash::Sha256.digest(&parts.concat()), Hash::Sha256, NOW - 3 * YEAR, &rogue_key, &rogue)
    });
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.kind, Kind::DocTimeStamp);
    assert_eq!(s.checked_at, Some((NOW, TimeSource::Now)));
    assert_eq!(s.trust, Trust::Untrusted(TrustProblem::UntrustedRoot));
}

#[test]
fn a_time_stamp_needs_a_time_stamping_certificate() {
    let p = pki();
    // Signed by a trusted certificate that is not a TSA's.
    let pdf = signed_doc(&SignOpts { timestamp_at: Some(NOW - 60), tsa: Some((&p.signer_key, &p.signer)), ..SignOpts::new(&p.signer_key, &p.signer) });
    let s = &report(&pdf).signatures[0];
    let t = s.timestamp.as_ref().unwrap();
    assert_eq!(t.integrity, Integrity::Valid);
    assert_eq!(t.trust, Trust::Untrusted(TrustProblem::NotForSigning));
    assert_eq!(s.checked_at, Some((NOW, TimeSource::Now)));
    // A non-critical id-kp-timeStamping is not enough either (RFC 3161 2.3).
    let k = Key::p256(43);
    let tsa = issue("Lax TSA", 300, &k, (&p.inter_key, &p.inter), false, |c| c.extra = vec![eku(false, &["1.3.6.1.5.5.7.3.8"])]);
    let pdf = signed_doc(&SignOpts { timestamp_at: Some(NOW - 60), tsa: Some((&k, &tsa)), ..SignOpts::new(&p.signer_key, &p.signer) });
    assert_eq!(report(&pdf).signatures[0].timestamp.as_ref().unwrap().trust, Trust::Untrusted(TrustProblem::NotForSigning));
}

#[test]
fn extended_key_usage_decides_who_may_sign_documents() {
    let p = pki();
    let k = Key::p256(45);
    let check = |purposes: &[&str], serial: u64| {
        let c = issue("EKU signer", serial, &k, (&p.inter_key, &p.inter), false, |c| c.extra = vec![eku(false, purposes)]);
        let pdf = signed_doc(&SignOpts::new(&k, &c));
        report(&pdf).signatures[0].trust.clone()
    };
    // A TLS server certificate is not a document signer.
    assert_eq!(check(&["1.3.6.1.5.5.7.3.1"], 310), Trust::Untrusted(TrustProblem::NotForSigning));
    assert_eq!(check(&["1.3.6.1.5.5.7.3.1", "1.3.6.1.5.5.7.3.2"], 311), Trust::Untrusted(TrustProblem::NotForSigning));
    // A time-stamping certificate does not sign documents.
    assert_eq!(check(&["1.3.6.1.5.5.7.3.8"], 312), Trust::Untrusted(TrustProblem::NotForSigning));
    // Personal signing certificates, document signing, any purpose.
    assert_eq!(check(&["1.3.6.1.5.5.7.3.2", "1.3.6.1.5.5.7.3.4"], 313), Trust::Trusted);
    assert_eq!(check(&["1.2.840.113583.1.1.5"], 314), Trust::Trusted);
    assert_eq!(check(&["1.3.6.1.4.1.311.10.3.12"], 315), Trust::Trusted);
    assert_eq!(check(&["1.3.6.1.5.5.7.3.36"], 316), Trust::Trusted);
    assert_eq!(check(&["2.5.29.37.0"], 317), Trust::Trusted);
}

#[test]
fn an_end_entity_certificate_is_not_an_issuer() {
    let p = pki();
    // No basicConstraints and no keyUsage: an end entity, whatever it signs.
    let fake_key = Key::p256(47);
    let fake = issue("Not a CA", 320, &fake_key, (&p.inter_key, &p.inter), false, |c| c.omit_key_usage = true);
    let leaf_key = Key::p256(49);
    let leaf = issue("Leaf under a leaf", 321, &leaf_key, (&fake_key, &fake), false, |_| {});
    let pdf = signed_doc(&SignOpts { chain: vec![&fake, &p.inter, &p.root], ..SignOpts::new(&leaf_key, &leaf) });
    assert_eq!(report(&pdf).signatures[0].trust, Trust::Untrusted(TrustProblem::ChainConstraints));
}

#[test]
fn the_path_length_constraint_holds() {
    let p = pki();
    let chain_with = |len: u64, base: u64| {
        let ca_key = Key::p256(51);
        let ca = issue(&format!("Path {len} CA"), base, &ca_key, (&p.root_key, &p.root), true, |c| c.path_len = Some(len));
        let sub_key = Key::p256(53);
        let sub = issue(&format!("Sub CA {len}"), base + 1, &sub_key, (&ca_key, &ca), true, |_| {});
        let leaf_key = Key::p256(55);
        let leaf = issue("Deep signer", base + 2, &leaf_key, (&sub_key, &sub), false, |_| {});
        let pdf = signed_doc(&SignOpts { chain: vec![&sub, &ca, &p.root], ..SignOpts::new(&leaf_key, &leaf) });
        report(&pdf).signatures[0].trust.clone()
    };
    assert_eq!(chain_with(0, 330), Trust::Untrusted(TrustProblem::ChainConstraints));
    assert_eq!(chain_with(1, 340), Trust::Trusted);
}

#[test]
fn unprocessed_critical_extensions_and_name_constraints_fail() {
    let p = pki();
    let k = Key::p256(57);
    let with = |critical: bool, serial: u64| {
        let c = issue("Odd extension", serial, &k, (&p.inter_key, &p.inter), false, |c| c.extra = vec![ext("1.2.3.4.5.6", critical, &null())]);
        report(&signed_doc(&SignOpts::new(&k, &c))).signatures[0].trust.clone()
    };
    assert_eq!(with(true, 350), Trust::Untrusted(TrustProblem::ChainConstraints));
    assert_eq!(with(false, 351), Trust::Trusted);
    // Name constraints on an intermediate are not enforced here: fail closed.
    let ca_key = Key::p256(59);
    let ca = issue("Constrained CA", 352, &ca_key, (&p.root_key, &p.root), true, |c| c.extra = vec![ext("2.5.29.30", true, &seq(&[]))]);
    let leaf_key = Key::p256(61);
    let leaf = issue("Constrained signer", 353, &leaf_key, (&ca_key, &ca), false, |_| {});
    let pdf = signed_doc(&SignOpts { chain: vec![&ca, &p.root], ..SignOpts::new(&leaf_key, &leaf) });
    assert_eq!(report(&pdf).signatures[0].trust, Trust::Untrusted(TrustProblem::ChainConstraints));
}

#[test]
fn the_signing_certificate_attribute_is_checked_whatever_the_signer_identifier() {
    let p = pki();
    // An identifier that names no certificate: the signer is found by key.
    let pdf = signed_doc(&SignOpts { wrong_sid: true, ..SignOpts::new(&p.signer_key, &p.signer) });
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.integrity, Integrity::Valid);
    assert_eq!(s.signer_index, Some(0));
    // ... and the signed attribute naming another certificate still counts.
    let pdf = signed_doc(&SignOpts { wrong_sid: true, wrong_cert_ref: true, ..SignOpts::new(&p.signer_key, &p.signer) });
    assert_eq!(report(&pdf).signatures[0].integrity, Integrity::CertificateMismatch);
    // An attribute that cannot be read fails.
    let pdf = signed_doc(&SignOpts { malformed_cert_ref: true, ..SignOpts::new(&p.signer_key, &p.signer) });
    assert_eq!(report(&pdf).signatures[0].integrity, Integrity::CertificateMismatch);
}

#[test]
fn a_sha1_document_digest_is_reported_and_weak() {
    let p = pki();
    // sha256WithRSAEncryption over the attributes, but the document digest is SHA-1.
    let pdf = signed_doc(&SignOpts { sha1_content: true, ..SignOpts::new(&p.signer_key, &p.signer) });
    let s = &report(&pdf).signatures[0];
    assert_eq!(s.integrity, Integrity::Valid);
    assert_eq!(s.algorithm.as_ref().unwrap().digest, DigestAlg::Sha1);
    assert_eq!(s.status(), Status::WeakAlgorithm);
}

#[test]
fn short_rsa_keys_are_rejected() {
    let p = pki();
    let k = Key::rsa(19, 1024);
    let c = issue("Short key", 360, &k, (&p.inter_key, &p.inter), false, |_| {});
    let s = &report(&signed_doc(&SignOpts::new(&k, &c))).signatures[0];
    assert!(matches!(&s.integrity, Integrity::Unsupported(m) if m.contains("1024")), "{:?}", s.integrity);
    assert_eq!(s.status(), Status::Invalid);
}