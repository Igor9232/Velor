//! EU trusted lists and AATL imports. The fixtures in `tests/data` were
//! signed by .NET's `SignedXml` (an independent XMLDSig and canonical XML
//! implementation) with throw-away keys: `tsl-hr-exc.xml` (exclusive
//! canonicalization), `tsl-hr-inc.xml` (inclusive), and `lotl.xml` (a list of
//! the lists pointing to HR, signed by the key of `lotl-signer.pem`). The HR
//! list names the test PKI's intermediate as a CA/QC service: granted from
//! 2020-01-01, withdrawn 2026-01-01, granted again from 2026-06-01.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use hayro_syntax::Pdf;
use pdfrust_sign::policy::{Policy, TrustSource};
use pdfrust_sign::trustlist::{aatl_anchors, ListTrust, TrustedLists, Tsl};
use pdfrust_sign::{Trust, TrustStore};
use sha2::{Digest, Sha256};

fn data(name: &str) -> Vec<u8> {
    std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap()
}

fn pem_cert(pem: &[u8]) -> Vec<u8> {
    let text = String::from_utf8(pem.to_vec()).unwrap();
    let b64: String = text.lines().filter(|l| !l.starts_with("-----")).collect();
    base64(&b64)
}

fn base64(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    } as u32;
    let mut out = Vec::new();
    let (mut acc, mut n) = (0u32, 0);
    for &c in s.trim_end_matches('=').as_bytes() {
        acc = (acc << 6) | val(c);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
            acc &= (1 << n) - 1;
        }
    }
    out
}

/// The HR list's signer, as the LOTL names it.
fn hr_signer() -> Vec<Vec<u8>> {
    let lotl = Tsl::parse(&data("lotl.xml"), ListTrust::Signers(&[pem_cert(&data("lotl-signer.pem"))])).unwrap();
    lotl.pointers[0].signers.clone()
}

#[test]
fn signed_lists_verify_and_parse() {
    let signers = hr_signer();
    for name in ["tsl-hr-exc.xml", "tsl-hr-inc.xml"] {
        let t = Tsl::parse(&data(name), ListTrust::Signers(&signers)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(t.signature_verified);
        assert_eq!(t.territory, "HR");
        assert_eq!(t.sequence, Some(42));
        assert_eq!(t.operator, "PDFRUST Test Supervisory Body & Co <test>");
        assert_eq!(t.providers.len(), 1);
        assert_eq!(t.providers[0].name, "PDFRUST Test QTSP");
        let svc = &t.providers[0].services[0];
        assert_eq!(svc.statuses.len(), 3);
        assert_eq!(svc.statuses[0].status, "granted");
        assert_eq!(svc.statuses[0].qualifications[0].qualifiers, vec!["QCWithQSCD".to_owned()]);
        assert_eq!(svc.statuses[0].additional, vec!["ForeSignatures".to_owned()]);
        assert_eq!(svc.at(NOW - 300 * 86_400).unwrap().status, "withdrawn");
    }
}

#[test]
fn a_changed_or_unpinned_list_is_rejected() {
    let signers = hr_signer();
    let good = data("tsl-hr-exc.xml");
    // A changed status.
    let text = String::from_utf8(good.clone()).unwrap().replacen("Svcstatus/granted", "Svcstatus/grantee", 1);
    let e = Tsl::parse(text.as_bytes(), ListTrust::Signers(&signers)).unwrap_err();
    assert!(e.contains("changed"), "{e}");
    // A changed signature value (white space in it is fine).
    let text = String::from_utf8(good.clone()).unwrap();
    let at = text.find("<SignatureValue>").unwrap() + "<SignatureValue>".len();
    let mut bytes = text.into_bytes();
    bytes[at + 5] = if bytes[at + 5] == b'A' { b'B' } else { b'A' };
    assert!(Tsl::parse(&bytes, ListTrust::Signers(&signers)).unwrap_err().contains("does not verify"));
    // Another key: the LOTL's signer does not sign HR.
    let lotl_signer = vec![pem_cert(&data("lotl-signer.pem"))];
    assert!(Tsl::parse(&good, ListTrust::Signers(&lotl_signer)).unwrap_err().contains("does not verify"));
    // Pinned by hash instead: accepted, marked as such; another hash is not.
    let h: [u8; 32] = Sha256::digest(&good).into();
    let t = Tsl::parse(&good, ListTrust::Sha256(h)).unwrap();
    assert!(!t.signature_verified);
    assert!(Tsl::parse(&good, ListTrust::Sha256([0; 32])).is_err());
    // The signature moved into an element (wrapping): rejected.
    let text = String::from_utf8(good).unwrap();
    let s = text.find("<Signature ").unwrap();
    let e = text.find("</Signature>").unwrap() + "</Signature>".len();
    let sig = &text[s..e];
    let moved = text.replace(sig, "").replacen("<tsl:SchemeInformation>", &format!("<tsl:SchemeInformation>{sig}"), 1);
    assert!(Tsl::parse(moved.as_bytes(), ListTrust::Signers(&signers)).is_err());
}

fn cache_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pdfrust-tsl-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn the_cache_directory_and_the_lookup() {
    let dir = cache_dir("lookup");
    std::fs::write(dir.join("lotl.xml"), data("lotl.xml")).unwrap();
    std::fs::write(dir.join("HR.xml"), data("tsl-hr-exc.xml")).unwrap();
    let lotl_signer = vec![pem_cert(&data("lotl-signer.pem"))];
    let lists = TrustedLists::load_dir(&dir, &lotl_signer, NOW);
    assert!(lists.problems.is_empty(), "{:?}", lists.problems);
    assert_eq!(lists.lists.len(), 2, "HR and the LOTL");

    let p = pki();
    let chain = vec![p.signer.clone(), p.inter.clone(), p.root.clone()];
    let c = lists.confirm(&chain, NOW).expect("listed");
    assert!(c.granted && c.qualified_esig && c.qscd && !c.qualified_eseal, "{c:?}");
    assert!(c.list_signature_verified);
    assert_eq!((c.territory.as_str(), c.service.as_str()), ("HR", "PDFRUST Test Qualified CA"));
    // While the service was withdrawn.
    let c = lists.confirm(&chain, NOW - 300 * 86_400).unwrap();
    assert!(!c.granted && !c.qualified_esig);
    // A chain the lists do not know.
    assert!(lists.confirm(&[p.signer.clone(), p.other_root.clone()], NOW).is_none());
    // The granted CA as a trust anchor.
    let anchors = lists.anchors(NOW);
    assert_eq!(anchors.len(), 1);
    assert_eq!((anchors[0].cert.as_slice(), anchors[0].source), (p.inter.as_slice(), TrustSource::EuTrustedList));

    // Wrong LOTL signer: nothing is loaded.
    let lists = TrustedLists::load_dir(&dir, &[p.root.clone()], NOW);
    assert!(lists.lists.is_empty() && !lists.problems.is_empty());
    // Out of date.
    let lists = TrustedLists::load_dir(&dir, &lotl_signer, NOW + 2 * YEAR);
    assert!(lists.lists.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pinned_list_by_hand() {
    let dir = cache_dir("pinned");
    let list = data("tsl-hr-inc.xml");
    std::fs::write(dir.join("hr-imported.xml"), &list).unwrap();
    let h: String = Sha256::digest(&list).iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(dir.join("pinned.txt"), format!("# imported by the user\n{h} hr-imported.xml\n{h} ../escape.xml\n")).unwrap();
    let lists = TrustedLists::load_dir(&dir, &[], NOW);
    assert_eq!(lists.lists.len(), 1);
    assert!(!lists.lists[0].signature_verified);
    assert!(lists.problems.iter().any(|p| p.contains("lotl.xml")));
    assert!(lists.problems.iter().any(|p| p.contains("escape")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_validation_confirms_the_qualification() {
    let dir = cache_dir("validate");
    std::fs::write(dir.join("lotl.xml"), data("lotl.xml")).unwrap();
    std::fs::write(dir.join("HR.xml"), data("tsl-hr-exc.xml")).unwrap();
    let lists = TrustedLists::load_dir(&dir, &[pem_cert(&data("lotl-signer.pem"))], NOW);
    let p = pki();
    let pdf = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    let doc = Pdf::new(pdf).unwrap();
    // The trusted list's CA as the only anchor (no root store at all).
    let policy = Policy {
        anchors: lists.anchors(NOW),
        eu_trusted_list: Some(Arc::new(lists)),
        validation_time: Some(NOW),
        ..Policy::new(TrustStore::Roots(vec![]))
    };
    let v = pdfrust_sign::validate(&doc, &policy).unwrap();
    assert_eq!(v.report.signatures[0].trust, Trust::Trusted);
    let d = &v.signatures[0];
    assert_eq!(d.trust_source, Some(TrustSource::EuTrustedList));
    let c = d.eu_trusted_list.as_ref().expect("confirmed");
    assert!(c.granted && c.qualified_esig && c.qscd);
    assert!(d.to_text().contains("EU trusted list: granted"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn aatl_bundles() {
    let p = pki();
    let pem = |d: &[u8]| {
        let b64: String = {
            const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::new();
            for ch in d.chunks(3) {
                let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
                for i in 0..4 {
                    if i <= ch.len() {
                        s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                    } else {
                        s.push('=');
                    }
                }
            }
            s
        };
        format!("-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----\n")
    };
    // PEM with a CA and an end entity: only the CA is an anchor.
    let bundle = format!("{}{}", pem(&p.root), pem(&p.signer));
    let a = aatl_anchors(bundle.as_bytes());
    assert_eq!(a.len(), 1);
    assert_eq!((a[0].cert.as_slice(), a[0].source), (p.root.as_slice(), TrustSource::Aatl));
    // DER, and a PKCS #7 certificate bundle (.p7c).
    assert_eq!(aatl_anchors(&p.inter).len(), 1);
    use pdfrust_sign::asn1::{explicit, oid, seq, set_of, small, tlv};
    let certs = [p.root.clone(), p.inter.clone()].concat();
    let sd = seq(&[&small(1), &set_of(&[]), &seq(&[&oid("1.2.840.113549.1.7.1")]), &tlv(0xa0, &certs), &set_of(&[])]);
    let p7 = seq(&[&oid("1.2.840.113549.1.7.2"), &explicit(0, &sd)]);
    assert_eq!(aatl_anchors(&p7).len(), 2);
    assert!(aatl_anchors(b"not a certificate").is_empty());
}
