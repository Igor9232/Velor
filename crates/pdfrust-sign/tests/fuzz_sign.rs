//! Deterministic mutation tests of pdfrust-sign: the DER/BER reader, CMS
//! and X.509 parsing (through `check`, with the mutated blob as a
//! signature's `/Contents`), and the full check of mutated signed
//! documents including the incremental-update classifier. The always-on
//! counterpart of `fuzz/fuzz_targets/sign_*.rs`.
//!
//!     cargo test -p pdfrust-sign --test fuzz_sign
//!
//! Seeds are real signatures made by the test PKI of `tests/common`
//! (RSA PKCS #1 / PSS, ECDSA P-256 / P-384, RFC 3161 time-stamps,
//! counter-signatures, updates after signing).

mod common;

#[path = "../../../fuzz/shared/harness.rs"]
mod harness;
#[path = "../../../fuzz/shared/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/shared/seeds.rs"]
mod seeds;
#[path = "../../../fuzz/shared/targets/sign.rs"]
mod target;

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use common::*;
use harness::{fuzz, fuzz_with, property, regression, Budget};
use mutate::Flavor;
use sha2::{Digest, Sha256};

fn budget() -> Budget {
    Budget {
        iterations: 1500,
        max_len: 128 << 10,
        wall: Duration::from_secs(4),
        ..Budget::default()
    }
}

/// CMS SignedData blobs (DER) of every kind the test PKI makes.
fn cms_seeds() -> &'static Vec<Vec<u8>> {
    static S: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    S.get_or_init(|| {
        let p = pki();
        let digest = Sha256::digest(b"signed bytes").to_vec();
        let data_oid = "1.2.840.113549.1.7.1";
        let rsa = SignOpts::new(&p.signer_key, &p.signer);
        let mut pss = SignOpts::new(&p.signer_key, &p.signer);
        pss.pss = true;
        let ec = SignOpts::new(&p.ec_key, &p.ec_signer);
        let ec384 = SignOpts::new(&p.ec384_key, &p.ec384_signer);
        let mut ts = SignOpts::new(&p.signer_key, &p.signer);
        ts.timestamp_at = Some(NOW - 3600);
        let mut odd = SignOpts::new(&p.signer_key, &p.signer);
        odd.wrong_sid = true;
        odd.malformed_cert_ref = true;
        let mut sha1 = SignOpts::new(&p.signer_key, &p.signer);
        sha1.sub_filter = "adbe.pkcs7.sha1";
        let sel = |n: u8, v: Vec<u8>| [vec![n], v].concat();
        vec![
            sel(0, signed_data(&rsa, data_oid, Some(digest.clone()), None)),
            sel(1, signed_data(&pss, data_oid, Some(digest.clone()), None)),
            sel(0, signed_data(&ec, data_oid, Some(digest.clone()), None)),
            sel(1, signed_data(&ec384, data_oid, Some(digest.clone()), None)),
            sel(0, signed_data(&ts, data_oid, Some(digest.clone()), None)),
            sel(0, signed_data(&odd, data_oid, Some(digest.clone()), None)),
            sel(2, signed_data(&sha1, data_oid, None, Some(&digest[..20]))),
            sel(3, timestamp_token(&digest, Hash::Sha256, NOW)),
        ]
    })
}

/// Signed documents in several states.
fn pdf_seeds() -> &'static Vec<Vec<u8>> {
    static S: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    S.get_or_init(|| {
        let p = pki();
        let signed = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
        let ec = signed_doc(&SignOpts::new(&p.ec_key, &p.ec_signer));
        let twice = countersign(signed.clone(), &SignOpts::new(&p.ec_key, &p.ec_signer));
        vec![
            signed.clone(),
            ec,
            twice,
            add_comment(signed.clone()),
            change_content(signed.clone()),
            doc_timestamped(NOW),
            unsigned_doc("adbe.pkcs7.detached", false),
        ]
    })
}

#[test]
fn asn1_reader_mutations() {
    let seeds: Vec<Vec<u8>> = cms_seeds()
        .iter()
        .map(|s| s[1..].to_vec())
        .chain(pki_certs())
        .chain(der_files())
        .collect();
    fuzz(
        "sign_asn1_reader",
        &seeds,
        Flavor::Der,
        budget(),
        target::asn1_reader,
    );
}

/// BER shapes generated from scratch: indefinite lengths nested deep,
/// lengths beyond the data, long-form lengths of every width.
#[test]
fn asn1_generated_shapes() {
    let seeds = vec![vec![0x30, 0x00]];
    fuzz_with(
        "sign_asn1_generated",
        &seeds,
        Flavor::Der,
        Budget {
            iterations: 400,
            ..budget()
        },
        target::asn1_reader,
        |rng| {
            let depth = *rng.pick(&[1usize, 30, 64, 65, 200, 10_000]);
            let mut v = Vec::new();
            for _ in 0..depth {
                match rng.below(3) {
                    0 => v.extend_from_slice(&[0x30, 0x80]),
                    1 => v.extend_from_slice(&[0xa0, 0x80]),
                    _ => v.extend_from_slice(&[0x31, 0x84, 0x7f, 0xff, 0xff, 0xff]),
                }
            }
            if rng.chance(1, 2) {
                for _ in 0..depth {
                    v.extend_from_slice(&[0, 0]);
                }
            }
            Some(v)
        },
    );
}

#[test]
fn cms_x509_mutations() {
    let seeds: Vec<Vec<u8>> = cms_seeds()
        .iter()
        .cloned()
        .chain(der_files().filter(|d| d.first() == Some(&0x30)))
        .collect();
    fuzz(
        "sign_cms_in_pdf",
        &seeds,
        Flavor::Der,
        budget(),
        target::cms_in_pdf,
    );
}

#[test]
fn signed_document_mutations() {
    fuzz(
        "sign_check_pdf",
        pdf_seeds(),
        Flavor::Pdf,
        Budget {
            iterations: 600,
            ..budget()
        },
        target::check_pdf,
    );
}

/// Random incremental updates appended to signed documents: the classifier
/// must tell every kind of change without panicking.
#[test]
fn incremental_update_classifier() {
    let bodies: &[(u32, &str)] = &[
        (1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> /OpenAction 3 0 R >>"),
        (1, "<< /Type /Catalog /Pages 2 0 R >>"),
        (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Annots [5 0 R 10 0 R] >>"),
        (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1 1] >>"),
        (4, "<< /Length 2 >>\nstream\nq Q\nendstream"),
        (5, "<< /FT /Sig /T (Signature1) /V 10 0 R >>"),
        (7, "<< /Type /Sig /Contents <00> /ByteRange [0 1 2 3] >>"),
        (7, "null"),
        (10, "<< /Type /Annot /Subtype /Text /Rect [0 0 1 1] /P 3 0 R >>"),
        (10, "<< /Type /Annot /Subtype /Widget /FT /Tx /T (x) /V (y) /Parent 5 0 R >>"),
        (2, "<< /Type /Pages /Kids [3 0 R 3 0 R] /Count 2 >>"),
        (11, "<< /Type /Metadata /Length 0 >>\nstream\n\nendstream"),
    ];
    fuzz_with(
        "sign_incremental_updates",
        pdf_seeds(),
        Flavor::Pdf,
        Budget {
            iterations: 300,
            ..budget()
        },
        target::check_pdf,
        |rng| {
            let mut doc = rng.pick(pdf_seeds()).clone();
            for _ in 0..1 + rng.below(3) {
                let k = 1 + rng.below(3);
                let objs: Vec<(u32, &str)> = (0..k).map(|_| *rng.pick(bodies)).collect();
                doc = seeds::append_update(&doc, &objs, "/Root 1 0 R");
            }
            if rng.chance(1, 3) {
                mutate::mutate(rng, &mut doc, &[], Flavor::Pdf, 2, 256 << 10);
            }
            Some(doc)
        },
    );
}

#[test]
fn pdf_dates() {
    let seeds = vec![
        b"D:20261121120000+01'00'".to_vec(),
        b"D:2026".to_vec(),
        b"20261121120000Z".to_vec(),
        b"D:99991231235959-23'59'".to_vec(),
    ];
    fuzz(
        "sign_pdf_date",
        &seeds,
        Flavor::Text,
        Budget {
            iterations: 2000,
            ..budget()
        },
        target::pdf_date,
    );
}

/// The DER writer's output is read back by the reader (structure
/// preserved), for random trees.
#[test]
fn der_writer_reader_round_trip() {
    use pdfrust_sign::asn1;
    property("sign_der_round_trip", 3000, |rng| {
        let leaf = |rng: &mut mutate::Rng| -> Vec<u8> {
            match rng.below(5) {
                0 => asn1::small(rng.next_u64() >> rng.below(64)),
                1 => asn1::octets(&vec![rng.byte(); rng.below(300)]),
                2 => asn1::oid(&format!("1.2.{}.{}", rng.below(1000), rng.next_u64() >> 40)),
                3 => asn1::utf8("\u{17d}ivot"),
                _ => asn1::null(),
            }
        };
        let kids: Vec<Vec<u8>> = (0..rng.below(6)).map(|_| leaf(rng)).collect();
        let refs: Vec<&[u8]> = kids.iter().map(|k| &k[..]).collect();
        let s = asn1::seq(&refs);
        let t = asn1::first(&s).expect("a SEQUENCE written by seq reads back");
        assert_eq!(t.raw, &s[..]);
        let mut r = t.reader();
        for k in &kids {
            let e = r.next().expect("element");
            assert_eq!(e.raw, &k[..]);
        }
        assert!(r.is_empty());
    });
}

#[test]
fn sign_regressions() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/regressions/pdfrust-sign");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("fixed-") && name.ends_with(".bin") {
            regression(&name, &std::fs::read(e.path()).unwrap(), target::check_pdf);
        }
    }
}

fn pki_certs() -> Vec<Vec<u8>> {
    let p = pki();
    vec![
        p.root.clone(),
        p.inter.clone(),
        p.signer.clone(),
        p.ec_signer.clone(),
        p.tsa.clone(),
        p.expired.clone(),
    ]
}

/// `fuzz/seeds/der/*.der`: certificates and CMS blobs made by openssl.
fn der_files() -> impl Iterator<Item = Vec<u8>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/der");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    files.sort();
    files.into_iter().filter_map(|p| std::fs::read(p).ok())
}
