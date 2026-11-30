//! Signatures made by `pdfrust_sign::signer`, checked with the crate's own
//! verifier: integrity, coverage, ESSCertIDv2, algorithms, incremental
//! updates on top of earlier signatures, appearance, time-stamps (canned
//! TSA answers, no network), certification and locks, /DSS, and the
//! Windows CNG key path with ephemeral (never persisted) keys.

mod common;

use common::*;
use hayro_syntax::Pdf;
use pdfrust_sign::asn1::{self, explicit, generalized_time, oid, seq, small, tlv};
use pdfrust_sign::cades::{KeyType, SignScheme};
use pdfrust_sign::policy::{Fetch, FetchRequest, PadesLevel};
use pdfrust_sign::sigfield::appearance::{Labels, Layout, VisibleSignature};
use pdfrust_sign::sigfield::{FieldLock, ValidationData};
use pdfrust_sign::signer::{self, Identity, MdpPermission, SignError, SignOptions, SubFilter};
use pdfrust_sign::tsa::TsaConfig;
use pdfrust_sign::{check_at, Change, Coverage, DigestAlg, Integrity, Kind, Report, Scheme, Signature, Status, Trust, TrustStore};
use rsa::{Pkcs1v15Sign, Pss};
use sha2::{Digest, Sha256, Sha384, Sha512};

// ------------------------------------------------------------ helpers

/// Salt for RSASSA-PSS (any bytes do).
struct Salt(u64);

impl rsa::rand_core::RngCore for Salt {
    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        for b in dest {
            *b = self.next_u64() as u8;
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rsa::rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl rsa::rand_core::CryptoRng for Salt {}

/// A software identity over the test keys.
struct SoftId<'a> {
    key: &'a Key,
    cert: Vec<u8>,
    chain: Vec<Vec<u8>>,
}

impl Identity for SoftId<'_> {
    fn certificate(&self) -> &[u8] {
        &self.cert
    }
    fn chain(&self) -> Vec<Vec<u8>> {
        self.chain.clone()
    }
    fn sign_hash(&self, digest: DigestAlg, hash: &[u8], scheme: SignScheme) -> Result<Vec<u8>, SignError> {
        Ok(match (self.key, scheme) {
            (Key::Rsa(k), SignScheme::RsaPkcs1) => {
                let s = match digest {
                    DigestAlg::Sha384 => Pkcs1v15Sign::new::<Sha384>(),
                    DigestAlg::Sha512 => Pkcs1v15Sign::new::<Sha512>(),
                    _ => Pkcs1v15Sign::new::<Sha256>(),
                };
                k.sign(s, hash).unwrap()
            }
            (Key::Rsa(k), SignScheme::RsaPss) => {
                let s = match digest {
                    DigestAlg::Sha384 => Pss::new_with_salt::<Sha384>(48),
                    DigestAlg::Sha512 => Pss::new_with_salt::<Sha512>(64),
                    _ => Pss::new_with_salt::<Sha256>(32),
                };
                k.sign_with_rng(&mut Salt(3), s, hash).unwrap()
            }
            (Key::P256(k), SignScheme::Ecdsa) => {
                use p256::ecdsa::signature::hazmat::PrehashSigner;
                let s: p256::ecdsa::Signature = k.sign_prehash(hash).unwrap();
                s.to_der().as_bytes().to_vec()
            }
            (Key::P384(k), SignScheme::Ecdsa) => {
                use p384::ecdsa::signature::hazmat::PrehashSigner;
                let s: p384::ecdsa::Signature = k.sign_prehash(hash).unwrap();
                s.to_der().as_bytes().to_vec()
            }
            _ => return Err(SignError::Key("scheme".into())),
        })
    }
}

fn ivana() -> SoftId<'static> {
    let p = pki();
    SoftId { key: &p.signer_key, cert: p.signer.clone(), chain: vec![p.inter.clone(), p.root.clone()] }
}

fn opts() -> SignOptions {
    SignOptions { signing_time: Some(NOW), reason: Some("Odobravam".into()), location: Some("Zagreb".into()), ..Default::default() }
}

fn roots() -> TrustStore {
    TrustStore::Roots(vec![pki().root.clone()])
}

fn report(pdf: &[u8]) -> Report {
    let doc = Pdf::new(pdf.to_vec()).expect("the signed document parses");
    check_at(&doc, &roots(), NOW).expect("signature fields")
}

const PAGE: &str = "BT /F1 24 Tf 72 720 Td (Ugovor br. 2026-118) Tj ET";

/// One page, no form.
fn blank_doc() -> Vec<u8> {
    let mut w = Writer::new();
    w.obj(1, "<< /Type /Catalog /Pages 2 0 R >>")
        .obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>")
        .stream(4, PAGE)
        .obj(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    w.finish(6, None)
}

/// Two empty signature fields A (visible, with a /Lock of B) and B.
fn form_doc() -> Vec<u8> {
    let mut w = Writer::new();
    w.obj(1, "<< /Type /Catalog /Pages 2 0 R /AcroForm 7 0 R >>")
        .obj(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Rotate 90 /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots 8 0 R >>")
        .stream(4, PAGE)
        .obj(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
        .obj(6, "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [300 100 500 160] /F 4 /T (A) /P 3 0 R /Lock << /Type /SigFieldLock /Action /Include /Fields [(B)] >> >>")
        .obj(7, "<< /Fields [6 0 R 9 0 R] /DA (/Helv 0 Tf 0 g) >>")
        .obj(8, "[6 0 R 9 0 R]")
        .obj(9, "<< /FT /Sig /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /T (B) /P 3 0 R >>");
    w.finish(10, None)
}

/// One page whose cross-reference data is a stream.
fn xref_stream_doc() -> Vec<u8> {
    let mut buf = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offs = Vec::new();
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{PAGE}\nendstream", PAGE.len()),
    ];
    for (i, o) in objs.iter().enumerate() {
        offs.push(buf.len());
        buf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref_at = buf.len();
    offs.push(xref_at);
    let mut data = vec![0u8, 0, 0, 0, 0, 0xff, 0xff];
    for o in &offs {
        data.push(1);
        data.extend_from_slice(&(*o as u32).to_be_bytes());
        data.extend_from_slice(&[0, 0]);
    }
    buf.extend_from_slice(format!("5 0 obj\n<< /Type /XRef /Size 6 /W [1 4 2] /Root 1 0 R /ID [<0102> <0304>] /Length {} >>\nstream\n", data.len()).as_bytes());
    buf.extend_from_slice(&data);
    buf.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{xref_at}\n%%EOF\n").as_bytes());
    buf
}

/// The CMS SignedData of a verified signature (its /Contents value).
fn contents(pdf: &[u8], s: &Signature) -> Vec<u8> {
    let (a, b) = (s.byte_range[0].1 as usize, s.byte_range[1].0 as usize);
    let hex = &pdf[a + 1..b - 1];
    hex.chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap()).collect()
}

/// (OID, value element) of the signed attributes of the first signer.
fn signed_attrs(cms: &[u8]) -> Vec<(String, Vec<u8>)> {
    let ci = asn1::first(cms).unwrap();
    let mut r = ci.reader();
    r.next().unwrap();
    let sd = asn1::first(r.next().unwrap().value).unwrap();
    let mut s = sd.reader();
    s.next().unwrap(); // version
    s.next().unwrap(); // digest algorithms
    s.next().unwrap(); // content info
    s.optional(asn1::ctx(0)).unwrap(); // certificates
    let si = s.expect(asn1::SET).unwrap().reader().next().unwrap();
    let mut x = si.reader();
    x.next().unwrap();
    x.next().unwrap();
    x.next().unwrap();
    let attrs = x.expect(asn1::ctx(0)).unwrap();
    let mut out = Vec::new();
    let mut ar = attrs.reader();
    while let Ok(a) = ar.next() {
        let mut ai = a.reader();
        let o = ai.next().unwrap().oid().unwrap();
        let v = ai.next().unwrap().reader().next().unwrap().raw.to_vec();
        out.push((o, v));
    }
    out
}

/// A signature this crate made must be all of this.
fn assert_pades(pdf: &[u8], s: &Signature, cert: &[u8], digest: DigestAlg) {
    assert_eq!(s.integrity, Integrity::Valid, "{s:?}");
    assert_eq!(s.trust, Trust::Trusted);
    assert_eq!(s.kind, Kind::Signature);
    assert_eq!(s.algorithm.as_ref().unwrap().digest, digest);
    let attrs = signed_attrs(&contents(pdf, s));
    let ess = &attrs.iter().find(|(o, _)| o == "1.2.840.113549.1.9.16.2.47").expect("signing-certificate-v2").1;
    let id = asn1::first(ess).unwrap().reader().next().unwrap().reader().next().unwrap();
    let mut ir = id.reader();
    let mut alg = DigestAlg::Sha256;
    if ir.peek_tag() == Some(asn1::SEQUENCE) {
        alg = DigestAlg::from_oid(&ir.next().unwrap().reader().next().unwrap().oid().unwrap()).unwrap();
    }
    assert_eq!(ir.expect(asn1::OCTET_STRING).unwrap().value, alg.digest(&[cert]).as_slice(), "ESSCertIDv2 names the signer");
    ir.expect(asn1::SEQUENCE).expect("issuerSerial");
    if s.sub_filter == "ETSI.CAdES.detached" {
        assert!(!attrs.iter().any(|(o, _)| o == "1.2.840.113549.1.9.5"), "no signing-time attribute in PAdES");
        assert!(s.signing_time.is_none());
    }
    assert_eq!(s.m, Some(NOW));
}

// ------------------------------------------------------------ B-B

#[test]
fn a_new_invisible_signature() {
    let id = ivana();
    let base = blank_doc();
    let pdf = signer::sign(&base, &id, &opts(), None).unwrap();
    assert!(pdf.starts_with(&base), "the original bytes are unchanged");
    let r = report(&pdf);
    assert_eq!(r.signatures.len(), 1);
    let s = &r.signatures[0];
    assert_pades(&pdf, s, &id.cert, DigestAlg::Sha256);
    assert_eq!(s.coverage, Coverage::Whole);
    assert_eq!(s.status(), Status::Valid);
    assert_eq!(s.field, "Signature1");
    assert_eq!(s.sub_filter, "ETSI.CAdES.detached");
    assert_eq!(s.filter, "Adobe.PPKLite");
    assert_eq!(s.reason.as_deref(), Some("Odobravam"));
    assert_eq!(s.location.as_deref(), Some("Zagreb"));
    assert_eq!(s.name.as_deref(), Some("Ivana Horvat"));
    assert_eq!(s.certificates.len(), 3);
    let text = String::from_utf8_lossy(&pdf[base.len()..]);
    assert!(text.contains("/SigFlags 3"), "{text}");
    assert!(text.contains("/ESIC"));
    assert!(text.contains("/Prop_Build"));
}

#[test]
fn algorithms_and_keys() {
    let p = pki();
    let cases: Vec<(SoftId, DigestAlg, bool, Scheme)> = vec![
        (ivana(), DigestAlg::Sha384, false, Scheme::RsaPkcs1),
        (ivana(), DigestAlg::Sha512, true, Scheme::RsaPss),
        (ivana(), DigestAlg::Sha256, true, Scheme::RsaPss),
        (SoftId { key: &p.ec_key, cert: p.ec_signer.clone(), chain: vec![p.inter.clone()] }, DigestAlg::Sha256, false, Scheme::EcdsaP256),
        (SoftId { key: &p.ec384_key, cert: p.ec384_signer.clone(), chain: vec![p.inter.clone()] }, DigestAlg::Sha384, false, Scheme::EcdsaP384),
    ];
    for (id, digest, pss, scheme) in cases {
        let o = SignOptions { digest, rsa_pss: pss, ..opts() };
        let pdf = signer::sign(&blank_doc(), &id, &o, None).unwrap();
        let r = report(&pdf);
        let s = &r.signatures[0];
        assert_pades(&pdf, s, &id.cert, digest);
        assert_eq!(s.algorithm.as_ref().unwrap().scheme, scheme);
    }
    assert!(matches!(signer::sign(&blank_doc(), &ivana(), &SignOptions { digest: DigestAlg::Sha1, ..opts() }, None), Err(SignError::Options(_))));
}

#[test]
fn pkcs7_detached() {
    let id = ivana();
    let pdf = signer::sign(&blank_doc(), &id, &SignOptions { sub_filter: SubFilter::Pkcs7Detached, ..opts() }, None).unwrap();
    let r = report(&pdf);
    let s = &r.signatures[0];
    assert_eq!(s.sub_filter, "adbe.pkcs7.detached");
    assert_pades(&pdf, s, &id.cert, DigestAlg::Sha256);
    assert_eq!(s.signing_time, Some(NOW));
}

#[test]
fn a_file_with_a_cross_reference_stream() {
    let id = ivana();
    let base = xref_stream_doc();
    let pdf = signer::sign(&base, &id, &opts(), None).unwrap();
    let text = String::from_utf8_lossy(&pdf[base.len()..]);
    assert!(text.contains("/Type /XRef") && !text.contains("\nxref\n"), "the update keeps the file's style");
    assert!(text.contains("/ID [<0102> "), "the first /ID is kept");
    let r = report(&pdf);
    assert_pades(&pdf, &r.signatures[0], &id.cert, DigestAlg::Sha256);
    assert_eq!(r.signatures[0].coverage, Coverage::Whole);
}

#[test]
fn signing_again_keeps_earlier_signatures_valid() {
    let p = pki();
    // A document signed by other software.
    let first = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    let id = SoftId { key: &p.ec_key, cert: p.ec_signer.clone(), chain: vec![p.inter.clone(), p.root.clone()] };
    let vis = VisibleSignature { page: 0, rect: [350.0, 60.0, 560.0, 130.0], ..Default::default() };
    let second = signer::sign(&first, &id, &SignOptions { visible: Some(vis), ..opts() }, None).unwrap();
    // And a third, invisible one by this signer.
    let third = signer::sign(&second, &ivana(), &opts(), None).unwrap();
    let r = report(&third);
    assert_eq!(r.signatures.len(), 3);
    for s in &r.signatures {
        assert_eq!(s.integrity, Integrity::Valid);
        assert!(!s.coverage.changed(), "{:?}", s.coverage);
        assert_eq!(s.status(), Status::Valid, "{}", s.field);
    }
    assert!(matches!(r.signatures[0].coverage, Coverage::Appended { change: Change::Signatures, later_signatures: 2, .. }), "{:?}", r.signatures[0].coverage);
    assert_eq!(r.signatures[1].field, "Signature2");
    assert_eq!(r.signatures[2].field, "Signature3");
    assert_pades(&third, &r.signatures[1], &p.ec_signer, DigestAlg::Sha256);
    assert_eq!(r.signatures[2].coverage, Coverage::Whole);
}

#[test]
fn an_existing_empty_field_and_its_lock() {
    let id = ivana();
    let base = form_doc();
    let pre = signer::preflight(&base, Some(&id), &SignOptions { field: Some("A".into()), ..opts() });
    assert!(pre.can_sign, "{:?}", pre.blockers);
    assert_eq!(pre.existing_field.as_deref(), Some("A"));
    assert_eq!(pre.empty_fields.len(), 2);
    let a = pre.empty_fields.iter().find(|f| f.name == "A").unwrap();
    assert_eq!(a.lock, Some(FieldLock::Include(vec!["B".into()])));
    assert_eq!(a.page, Some(0));
    assert_eq!(a.rect, [300.0, 100.0, 500.0, 160.0]);

    let vis = VisibleSignature { labels: Labels { signed_by: "Digitalno potpisao".into(), date: "Datum:".into(), reason: "Razlog:".into(), location: "Mjesto:".into() }, ..Default::default() };
    let o = SignOptions { field: Some("A".into()), visible: Some(vis), reason: Some("Suglasan sa sadržajem, Đakovo-Čakovec".into()), ..opts() };
    let pdf = signer::sign(&base, &id, &o, None).unwrap();
    let text = String::from_utf8_lossy(&pdf[base.len()..]);
    assert!(text.contains("/TransformMethod /FieldMDP") && text.contains("/Action /Include"), "the field's /Lock is honoured");
    // Č and Đ are not WinAnsi: an embedded system font subset, or (without
    // one) Helvetica's extra glyphs by name.
    assert!(text.contains("/Identity-H") || (text.contains("/Ccaron") && text.contains("/Dcroat")), "Croatian letters are encoded");
    assert!(text.contains("/Matrix [0 1 -1 0 0 0]"), "upright on the rotated page");
    assert!(!text.contains("/n0") && !text.contains("/n2"), "no appearance layers");
    let r = report(&pdf);
    assert_eq!(r.signatures.len(), 1);
    assert_eq!(r.signatures[0].field, "A");
    assert_eq!(r.empty_fields, 1);
    assert_pades(&pdf, &r.signatures[0], &id.cert, DigestAlg::Sha256);

    // B is locked now.
    let pre = signer::preflight(&pdf, Some(&id), &SignOptions { field: Some("B".into()), ..opts() });
    assert!(!pre.can_sign);
    assert!(pre.empty_fields.iter().any(|f| f.name == "B" && f.locked));
    assert!(matches!(signer::sign(&pdf, &id, &SignOptions { field: Some("B".into()), ..opts() }, None), Err(SignError::NotPermitted(_))));
    assert!(matches!(signer::sign(&pdf, &id, &SignOptions { field: Some("A".into()), ..opts() }, None), Err(SignError::Options(_))), "already signed");
}

/// The text of page 1 as pdfrust-scene extracts it (annotation
/// appearances included).
fn page_text(pdf: &[u8]) -> String {
    let d = pdfrust_scene::Document::from_bytes(std::sync::Arc::new(pdf.to_vec())).unwrap();
    d.page_text(0).unwrap().text()
}

/// Visible signature text in any script: all ten Croatian letters,
/// Cyrillic and Greek are drawn with an embedded system font (where the
/// system has one) and read back as written; the signature stays valid.
#[test]
fn a_visible_signature_in_any_script() {
    let id = ivana();
    let base = blank_doc();
    let name = "Ivana Čačić-Đurđević";
    let vis = VisibleSignature {
        page: 0,
        rect: [300.0, 60.0, 580.0, 200.0],
        name: Some(name.into()),
        labels: Labels { signed_by: "Подписала / Υπογραφή".into(), date: "Datum:".into(), reason: "Razlog:".into(), location: "Mjesto:".into() },
        ..Default::default()
    };
    let o = SignOptions { visible: Some(vis), reason: Some("ČčĆćĐđŠšŽž".into()), location: Some("Москва".into()), ..opts() };
    let pre = signer::preflight(&base, Some(&id), &o);
    let pdf = signer::sign(&base, &id, &o, None).unwrap();
    let r = report(&pdf);
    assert_eq!(r.signatures.len(), 1);
    assert_eq!(r.signatures[0].status(), Status::Valid);
    let added = String::from_utf8_lossy(&pdf[base.len()..]).into_owned();
    if pre.warnings.iter().any(|w| w.contains("'?'")) {
        eprintln!("skipped: no system font with Cyrillic and Greek");
        return;
    }
    assert!(added.contains("/Type0") && added.contains("/Identity-H") && added.contains("/ToUnicode"), "an embedded font");
    let text = page_text(&pdf);
    for want in [name, "Razlog: ČčĆćĐđŠšŽž", "Mjesto: Москва", "Подписала / Υπογραφή"] {
        assert!(text.contains(want), "{want:?} in {text:?}");
    }

    // WinAnsi text keeps the standard fonts (nothing embedded).
    let vis = VisibleSignature { page: 0, rect: [300.0, 60.0, 580.0, 200.0], name: Some("Šime Žic".into()), ..Default::default() };
    let o = SignOptions { visible: Some(vis), reason: Some("Odobravam".into()), location: Some("Šibenik".into()), ..opts() };
    let pdf = signer::sign(&base, &id, &o, None).unwrap();
    let added = String::from_utf8_lossy(&pdf[base.len()..]).into_owned();
    assert!(!added.contains("/FontFile2") && added.contains("/Helvetica-Bold"), "standard fonts");
    let text = page_text(&pdf);
    assert!(text.contains("Šime Žic") && text.contains("Šibenik"), "{text:?}");
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().unwrap();
        let data: Vec<u8> = (0..w * h).flat_map(|i| [10, 20, 120, if i % 3 == 0 { 0 } else { 255 }]).collect();
        wr.write_image_data(&data).unwrap();
    }
    out
}

#[test]
fn a_visible_signature_with_an_image() {
    let id = ivana();
    let base = blank_doc();
    for layout in [Layout::ImageAndText, Layout::ImageOnly, Layout::TextOnly] {
        let vis = VisibleSignature { page: 0, rect: [350.0, 60.0, 560.0, 130.0], layout, image: Some(png(40, 16)), ..Default::default() };
        let pdf = signer::sign(&base, &id, &SignOptions { visible: Some(vis), ..opts() }, None).unwrap();
        let text = String::from_utf8_lossy(&pdf[base.len()..]);
        assert!(text.contains("/Subtype /Form"));
        assert_eq!(text.contains("/SMask"), layout != Layout::TextOnly, "{layout:?}");
        assert_eq!(text.contains("/Helvetica"), layout != Layout::ImageOnly, "{layout:?}");
        let r = report(&pdf);
        assert_pades(&pdf, &r.signatures[0], &id.cert, DigestAlg::Sha256);
    }
    // Not an image.
    let vis = VisibleSignature { rect: [10.0, 10.0, 100.0, 50.0], layout: Layout::ImageOnly, image: Some(b"GIF89a".to_vec()), ..Default::default() };
    assert!(matches!(signer::sign(&base, &id, &SignOptions { visible: Some(vis), ..opts() }, None), Err(SignError::Options(_))));
}

// ------------------------------------------------------------ certification

#[test]
fn certification() {
    let id = ivana();
    let o = SignOptions { certify: Some(MdpPermission::FormFilling), ..opts() };
    let pdf = signer::sign(&blank_doc(), &id, &o, None).unwrap();
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("/Perms <</DocMDP") && text.contains("/TransformMethod /DocMDP"));
    let r = report(&pdf);
    assert_pades(&pdf, &r.signatures[0], &id.cert, DigestAlg::Sha256);
    let pre = signer::preflight(&pdf, Some(&id), &opts());
    assert_eq!(pre.certification, Some(2));
    assert!(pre.can_sign);
    // Approval signatures may follow; a second certification may not.
    let second = signer::sign(&pdf, &id, &opts(), None).unwrap();
    let r = report(&second);
    assert!(r.signatures.iter().all(|s| s.status() == Status::Valid));
    assert!(matches!(signer::sign(&pdf, &id, &o, None), Err(SignError::NotPermitted(_))));

    let locked = signer::sign(&blank_doc(), &id, &SignOptions { certify: Some(MdpPermission::NoChanges), ..opts() }, None).unwrap();
    let pre = signer::preflight(&locked, Some(&id), &opts());
    assert!(!pre.can_sign && pre.certification == Some(1));
    assert!(matches!(signer::sign(&locked, &id, &opts(), None), Err(SignError::NotPermitted(_))));
}

#[test]
fn a_new_field_with_a_lock() {
    let id = ivana();
    let o = SignOptions { lock: Some(FieldLock::All), ..opts() };
    let pdf = signer::sign(&blank_doc(), &id, &o, None).unwrap();
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("/Lock <</Action /All/Type /SigFieldLock>>") || text.contains("/Lock <</Action /All"), "{text}");
    assert!(text.contains("/TransformMethod /FieldMDP"));
    assert_pades(&pdf, &report(&pdf).signatures[0], &id.cert, DigestAlg::Sha256);
}

// ------------------------------------------------------------ time-stamps

/// A time-stamping authority answering from the test PKI.
struct Tsa {
    requests: std::sync::Mutex<usize>,
    /// Answer with another nonce.
    wrong_nonce: bool,
}

impl Tsa {
    fn new() -> Self {
        Tsa { requests: std::sync::Mutex::new(0), wrong_nonce: false }
    }
}

impl Fetch for Tsa {
    fn fetch(&self, r: &FetchRequest<'_>) -> Result<Vec<u8>, String> {
        assert_eq!(r.url, "https://korisnik:lozinka%40hr@tsa.example/rfc3161", "credentials as userinfo");
        assert_eq!(r.content_type, Some("application/timestamp-query"));
        let Some(body) = r.body else { return Err("no request".into()) };
        *self.requests.lock().unwrap() += 1;
        let req = asn1::first(body).unwrap();
        let mut x = req.reader();
        x.next().unwrap();
        let imprint = x.next().unwrap().raw.to_vec();
        let mut nonce = x.expect(asn1::INTEGER).unwrap().value.to_vec();
        if self.wrong_nonce {
            nonce[0] ^= 0x40;
        }
        let tst = seq(&[&small(1), &oid("1.2.3.4.1"), &imprint, &small(4242), &generalized_time(NOW + 5), &tlv(asn1::INTEGER, &nonce)]);
        let p = pki();
        let o = SignOpts { chain: vec![&p.inter], signing_time: None, ..SignOpts::new(&p.tsa_key, &p.tsa) };
        let token = signed_data(&o, "1.2.840.113549.1.9.16.1.4", None, Some(&tst));
        Ok(seq(&[&seq(&[&small(0)]), &token]))
    }
}

fn tsa_cfg() -> TsaConfig {
    TsaConfig { basic_auth: Some(("korisnik".into(), "lozinka@hr".into())), ..TsaConfig::new("https://tsa.example/rfc3161") }
}

#[test]
fn a_signature_time_stamp() {
    let id = ivana();
    let tsa = Tsa::new();
    let pdf = signer::sign(&blank_doc(), &id, &SignOptions { timestamp: Some(tsa_cfg()), ..opts() }, Some(&tsa)).unwrap();
    assert_eq!(*tsa.requests.lock().unwrap(), 1);
    let r = report(&pdf);
    let s = &r.signatures[0];
    assert_pades(&pdf, s, &id.cert, DigestAlg::Sha256);
    let t = s.timestamp.as_ref().expect("time-stamp");
    assert_eq!(t.integrity, Integrity::Valid);
    assert_eq!(t.trust, Trust::Trusted);
    assert_eq!(t.time, Some(NOW + 5));
    assert_eq!(s.checked_at.map(|c| c.0), Some(NOW + 5));
    // Without a fetcher, or with a bad answer.
    assert!(matches!(signer::sign(&blank_doc(), &id, &SignOptions { timestamp: Some(tsa_cfg()), ..opts() }, None), Err(SignError::Options(_))));
    let bad = Tsa { wrong_nonce: true, ..Tsa::new() };
    assert!(matches!(signer::sign(&blank_doc(), &id, &SignOptions { timestamp: Some(tsa_cfg()), ..opts() }, Some(&bad)), Err(SignError::Timestamp(_))));
}

/// A transport that sends credentials itself: `fetch` (credentials in the
/// URL) is never used for the authority.
struct AuthTsa {
    inner: Tsa,
    seen: std::sync::Mutex<Vec<(String, String, String)>>,
}

impl Fetch for AuthTsa {
    fn fetch(&self, r: &FetchRequest<'_>) -> Result<Vec<u8>, String> {
        panic!("credentials would go in the URL: {}", r.url);
    }

    fn fetch_authenticated(&self, r: &FetchRequest<'_>, c: &pdfrust_sign::policy::Credentials) -> Result<Vec<u8>, String> {
        assert!(!r.url.contains('@'), "no userinfo: {}", r.url);
        self.seen.lock().unwrap().push((r.url.to_owned(), c.user().to_owned(), c.password().to_owned()));
        // The canned authority checks the userinfo form.
        let url = pdfrust_sign::tsa::url_with_credentials_secret(r.url, c);
        self.inner.fetch(&FetchRequest { url: &url, ..r.clone() })
    }
}

/// TSA credentials: passed to the transport beside the request (the URL
/// stays without them) from `credentials` or the older `basic_auth`; the
/// default transport method still puts them in the URL for transports that
/// only know `fetch`; `Debug` never prints the password; `sign_with_report`
/// names the field it signed.
#[test]
fn tsa_credentials_and_sign_report() {
    use pdfrust_sign::policy::{wipe_string, Credentials};
    let id = ivana();
    let auth = AuthTsa { inner: Tsa::new(), seen: std::sync::Mutex::new(Vec::new()) };
    for cfg in [tsa_cfg(), TsaConfig { credentials: Some(Credentials::new("korisnik", "lozinka@hr")), ..TsaConfig::new("https://tsa.example/rfc3161") }] {
        let r = signer::sign_with_report(&blank_doc(), &id, &SignOptions { timestamp: Some(cfg.clone()), ..opts() }, Some(&auth)).unwrap();
        assert_eq!(r.field, "Signature1");
        assert!(report(&r.signed).signatures[0].timestamp.is_some());
        let debug = format!("{cfg:?} {:?}", SignOptions { timestamp: Some(cfg.clone()), ..opts() });
        assert!(!debug.contains("lozinka"), "{debug}");
    }
    let seen = auth.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|(u, n, p)| u == "https://tsa.example/rfc3161" && n == "korisnik" && p == "lozinka@hr"));
    // `credentials` wins over `basic_auth`.
    let both = TsaConfig { credentials: Some(Credentials::new("drugi", "x")), ..tsa_cfg() };
    assert_eq!(both.effective_credentials().unwrap().user(), "drugi");
    let mut wiped = tsa_cfg();
    wiped.wipe_credentials();
    assert!(wiped.basic_auth.is_none() && wiped.effective_credentials().is_none());
    let mut s = String::from("tajna");
    wipe_string(&mut s);
    assert!(s.is_empty());
    // The URL form is unchanged for transports that only know `fetch`.
    assert_eq!(
        pdfrust_sign::tsa::url_with_credentials("https://tsa.example/rfc3161", Some(&("korisnik".into(), "lozinka@hr".into()))),
        "https://korisnik:lozinka%40hr@tsa.example/rfc3161"
    );
    // A second signature gets a field of its own, and that one is named.
    let first = signer::sign_with_report(&blank_doc(), &id, &opts(), None).unwrap();
    let second = signer::sign_with_report(&first.signed, &id, &opts(), None).unwrap();
    assert_ne!(second.field, first.field);
    assert!(report(&second.signed).signatures.iter().any(|s| s.field == second.field));
}

#[test]
fn a_document_time_stamp_and_validation_data() {
    let p = pki();
    let id = ivana();
    let signed = signer::sign(&blank_doc(), &id, &opts(), None).unwrap();
    // B-LT: validation data with a VRI entry for the signature.
    let per = ValidationData { certs: vec![p.inter.clone(), p.root.clone()], ocsps: vec![b"\x30\x03\x0a\x01\x00".to_vec()], crls: vec![] };
    let lt = signer::add_validation_data(&signed, &ValidationData::default(), &[("Signature1".into(), per)]).unwrap();
    let r = report(&lt);
    let s = &r.signatures[0];
    let key: String = sha1::Sha1::digest(contents(&lt, s)).iter().map(|b| format!("{b:02X}")).collect();
    let text = String::from_utf8_lossy(&lt[signed.len()..]);
    assert!(text.contains("/DSS") && text.contains(&format!("/{key} ")), "VRI keyed by the SHA-1 of /Contents: {text}");
    assert!(matches!(s.coverage, Coverage::Appended { change: Change::Signatures, .. }), "{:?}", s.coverage);
    assert_eq!(s.status(), Status::Valid);
    // B-LTA: a document time-stamp.
    let tsa = Tsa::new();
    let lta = signer::timestamp_document(&lt, &tsa_cfg(), &tsa, None).unwrap();
    let r = report(&lta);
    assert_eq!(r.signatures.len(), 2);
    let ts = &r.signatures[1];
    assert_eq!(ts.kind, Kind::DocTimeStamp);
    assert_eq!(ts.sub_filter, "ETSI.RFC3161");
    assert_eq!(ts.integrity, Integrity::Valid);
    assert_eq!(ts.coverage, Coverage::Whole);
    assert!(!r.signatures[0].coverage.changed());
    // Adding to an existing /DSS keeps what is there.
    let more = signer::add_validation_data(&lta, &ValidationData { crls: vec![b"\x30\x00".to_vec()], ..Default::default() }, &[]).unwrap();
    let text = String::from_utf8_lossy(&more[lta.len()..]);
    assert!(text.contains(&format!("/{key} ")) && text.contains("/CRLs"));
    assert!(report(&more).signatures.iter().all(|s| s.integrity.is_valid() && !s.coverage.changed()));
}

#[test]
fn validation_data_needs_revocation_sources() {
    let p = pki();
    // The test certificates name no OCSP responder or CRL.
    let none = Tsa::new();
    let e = signer::collect_validation_data(&p.signer, &[p.inter.clone(), p.root.clone()], &none).unwrap_err();
    assert!(matches!(e, SignError::Network(_)), "{e}");
}

// ------------------------------------------------------------ preflight

#[test]
fn preflight() {
    let id = ivana();
    let pre = signer::preflight(&blank_doc(), Some(&id), &opts());
    assert!(pre.can_sign, "{:?}", pre.blockers);
    assert_eq!((pre.signatures, pre.certification, pre.encrypted), (0, None, false));
    assert!(pre.placeholder > id.cert.len() + 256);
    let with_ts = signer::preflight(&blank_doc(), Some(&id), &SignOptions { timestamp: Some(tsa_cfg()), ..opts() });
    assert!(with_ts.placeholder > pre.placeholder + 5000);
    let p = pki();
    let signed = signed_doc(&SignOpts::new(&p.signer_key, &p.signer));
    let pre = signer::preflight(&signed, None, &opts());
    assert_eq!(pre.signatures, 1);
    assert!(pre.can_sign && !pre.warnings.is_empty());
    // An expired certificate.
    let old = SoftId { key: &p.signer_key, cert: p.expired.clone(), chain: vec![] };
    assert!(!signer::preflight(&blank_doc(), Some(&old), &opts()).can_sign);
    let pre = signer::preflight(&blank_doc(), None, &SignOptions { field: Some("x.y".into()), ..opts() });
    assert!(!pre.can_sign);
    let pre = signer::preflight(b"not a pdf", None, &opts());
    assert!(!pre.can_sign);
}

// ------------------------------------------------------------ Windows keys

/// A certificate for `spki` issued by the test intermediate.
#[cfg(windows)]
fn issue(spki: &[u8], cn: &str, serial: u64) -> Vec<u8> {
    let p = pki();
    let inter = asn1::first(&p.inter).unwrap();
    let tbs = inter.reader().next().unwrap();
    let mut r = tbs.reader();
    for _ in 0..5 {
        r.next().unwrap();
    }
    let issuer = r.next().unwrap().raw.to_vec();
    let alg = p.inter_key.alg_id(Hash::Sha256, false);
    let exts = seq(&[&ext("2.5.29.15", true, &tlv(asn1::BIT_STRING, &[0x06, 0xc0]))]);
    let tbs = seq(&[
        &explicit(0, &small(2)),
        &small(serial),
        &alg,
        &issuer,
        &seq(&[&asn1::utc_time(NOW - YEAR), &asn1::utc_time(NOW + YEAR)]),
        &name(cn, Some("Primjer d.o.o.")),
        spki,
        &explicit(3, &exts),
    ]);
    let sig = p.inter_key.sign(Hash::Sha256, &tbs, false);
    seq(&[&tbs, &alg, &asn1::bit_string(&sig)])
}

#[cfg(windows)]
#[test]
fn ephemeral_cng_keys() {
    use pdfrust_sign::cng::EphemeralKey;
    let p = pki();
    for (kind, pss, digest) in [(KeyType::Rsa { bits: 2048 }, false, DigestAlg::Sha256), (KeyType::Rsa { bits: 2048 }, true, DigestAlg::Sha384), (KeyType::EcP256, false, DigestAlg::Sha256), (KeyType::EcP384, false, DigestAlg::Sha512)] {
        let key = EphemeralKey::generate(kind, false).unwrap();
        let cert = issue(&key.spki().unwrap(), "Petra Novak", 300);
        assert_eq!(KeyType::of_cert(&cert).unwrap(), kind);
        let id = key.identity(cert.clone(), vec![p.inter.clone(), p.root.clone()]);
        let pdf = signer::sign(&blank_doc(), &id, &SignOptions { rsa_pss: pss, digest, ..opts() }, None).unwrap();
        let r = report(&pdf);
        assert_pades(&pdf, &r.signatures[0], &cert, digest);
    }
}

#[cfg(windows)]
#[test]
fn pkcs12_round_trip() {
    use pdfrust_sign::cng::EphemeralKey;
    use pdfrust_sign::pkcs12;
    let p = pki();
    let key = EphemeralKey::generate(KeyType::Rsa { bits: 2048 }, true).unwrap();
    let cert = issue(&key.spki().unwrap(), "Luka Marić", 301);
    let pfx = pkcs12::export(&cert, &key, &[p.inter.clone(), p.root.clone()], "Tajna-2026").unwrap();
    let bag = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x0c, 0x0a, 0x01, 0x02];
    assert!(pfx.windows(11).any(|w| w == bag), "the private key is in the file");
    drop(key);
    let mut wrong = String::from("kriva");
    assert!(matches!(pkcs12::open(&pfx, &mut wrong), Err(SignError::WrongPassword)));
    assert!(wrong.is_empty(), "the password is wiped");
    let mut pw = String::from("Tajna-2026");
    let id = pkcs12::open(&pfx, &mut pw).unwrap();
    assert!(pw.is_empty());
    assert_eq!(id.certificate(), cert.as_slice());
    assert!(id.chain().contains(&p.inter), "the file's certificates make the chain");
    let pdf = signer::sign(&blank_doc(), &id, &opts(), None).unwrap();
    let r = report(&pdf);
    assert_pades(&pdf, &r.signatures[0], &cert, DigestAlg::Sha256);
    assert!(matches!(pkcs12::open(b"no", &mut String::from("x")), Err(SignError::Options(_))));
}

// ------------------------------------------------------------ PAdES levels (the verifier's view)

/// The subject of a certificate (whole Name element).
fn subject_of(cert: &[u8]) -> Vec<u8> {
    let c = asn1::first(cert).unwrap();
    let tbs = c.reader().next().unwrap();
    let mut r = tbs.reader();
    for _ in 0..5 {
        r.next().unwrap();
    }
    r.next().unwrap().raw.to_vec()
}

/// An empty CRL by `issuer` (nothing revoked), valid for a week from NOW.
fn crl(issuer: &[u8], key: &Key) -> Vec<u8> {
    let alg = key.alg_id(key.hash(), false);
    let tbs = seq(&[&small(1), &alg, &subject_of(issuer), &asn1::utc_time(NOW), &asn1::utc_time(NOW + 7 * 86_400)]);
    let sig = key.sign(key.hash(), &tbs, false);
    seq(&[&tbs, &alg, &asn1::bit_string(&sig)])
}

fn levels(pdf: &[u8]) -> Vec<(Option<PadesLevel>, bool)> {
    let doc = Pdf::new(pdf.to_vec()).unwrap();
    let policy = pdfrust_sign::Policy { validation_time: Some(NOW + 60), ..pdfrust_sign::Policy::new(roots()) };
    let v = pdfrust_sign::validate(&doc, &policy).unwrap();
    v.signatures.iter().map(|s| (s.level, s.ltv)).collect()
}

#[test]
fn pades_levels() {
    let p = pki();
    let id = ivana();
    let bb = signer::sign(&blank_doc(), &id, &opts(), None).unwrap();
    assert_eq!(levels(&bb)[0].0, Some(PadesLevel::BB));
    let tsa = Tsa::new();
    let bt = signer::sign(&blank_doc(), &id, &SignOptions { timestamp: Some(tsa_cfg()), ..opts() }, Some(&tsa)).unwrap();
    assert_eq!(levels(&bt)[0].0, Some(PadesLevel::BT));
    let data = ValidationData {
        certs: vec![p.signer.clone(), p.inter.clone(), p.root.clone(), p.tsa.clone()],
        ocsps: vec![],
        crls: vec![crl(&p.inter, &p.inter_key), crl(&p.root, &p.root_key)],
    };
    let lt = signer::add_validation_data(&bt, &ValidationData::default(), &[("Signature1".into(), data)]).unwrap();
    let l = levels(&lt);
    assert_eq!(l[0], (Some(PadesLevel::BLT), true), "B-LT with LTV");
    let lta = signer::timestamp_document(&lt, &tsa_cfg(), &tsa, None).unwrap();
    let l = levels(&lta);
    assert_eq!(l[0].0, Some(PadesLevel::BLTA));
}

/// PAdES B-LT and B-LTA on encrypted documents: the `/DSS` update and the
/// document time-stamp are encrypted with the document's key (no
/// certificate, CRL or reason in plain text), the token is not; validated
/// with the password, every level is reached and every signature stays
/// valid.
#[test]
fn encrypted_documents_reach_lt_and_lta() {
    use pdfrust_edit::{Algorithm, Permissions};
    let p = pki();
    let id = ivana();
    let tsa = Tsa::new();
    for alg in [Algorithm::Rc4_128, Algorithm::Aes128, Algorithm::Aes256] {
        let base = encrypted(alg, "korisnik", Permissions::ALL);
        let pw = Some("korisnik");
        let o = SignOptions { password: pw.map(Into::into), timestamp: Some(tsa_cfg()), ..opts() };
        let bt = signer::sign(&base, &id, &o, Some(&tsa)).unwrap();
        // Without the password: refused, as for signing.
        assert!(signer::timestamp_document(&bt, &tsa_cfg(), &tsa, None).is_err(), "{alg:?}");
        assert!(signer::add_validation_data(&bt, &ValidationData::default(), &[]).is_err(), "{alg:?}");
        let data = ValidationData {
            certs: vec![p.signer.clone(), p.inter.clone(), p.root.clone(), p.tsa.clone()],
            ocsps: vec![],
            crls: vec![crl(&p.inter, &p.inter_key), crl(&p.root, &p.root_key)],
        };
        let lt = signer::add_validation_data_with_password(&bt, &ValidationData::default(), &[("Signature1".into(), data)], pw).unwrap();
        assert_eq!(&lt[..bt.len()], &bt[..]);
        let added = &lt[bt.len()..];
        assert!(!added.windows(p.inter.len().min(64)).any(|w| w == &p.inter[..p.inter.len().min(64)]), "{alg:?}: certificates are encrypted");
        assert!(String::from_utf8_lossy(added).contains("/Encrypt"), "{alg:?}");
        let level = |pdf: &[u8]| {
            let doc = Pdf::new_with_password(pdf.to_vec(), "korisnik").unwrap();
            let policy = pdfrust_sign::Policy { validation_time: Some(NOW + 60), ..pdfrust_sign::Policy::new(roots()) };
            let v = pdfrust_sign::validate(&doc, &policy).unwrap();
            for s in &v.report.signatures {
                assert_eq!(s.status(), Status::Valid, "{alg:?}: {:?}", s.coverage);
            }
            v.signatures.iter().map(|s| (s.level, s.ltv)).collect::<Vec<_>>()
        };
        assert_eq!(level(&lt)[0], (Some(PadesLevel::BLT), true), "{alg:?}: B-LT with LTV");
        let lta = signer::timestamp_document_with_password(&lt, &tsa_cfg(), &tsa, None, pw).unwrap();
        // The token is a plain hex string; the new field's name is encrypted.
        let added = String::from_utf8_lossy(&lta[lt.len()..]).into_owned();
        assert!(added.contains("/Contents <"), "{alg:?}");
        assert!(added.contains("/Encrypt"), "{alg:?}");
        let l = level(&lta);
        assert_eq!(l.len(), 2, "{alg:?}");
        assert_eq!(l[0].0, Some(PadesLevel::BLTA), "{alg:?}");
        // The updates after the signature are classified (DSS, time-stamp).
        let r = check_at(&Pdf::new_with_password(lta.clone(), "korisnik").unwrap(), &roots(), NOW).unwrap();
        assert!(matches!(r.signatures[0].coverage, Coverage::Appended { change: Change::Signatures, .. }), "{alg:?}: {:?}", r.signatures[0].coverage);
        assert_eq!(r.signatures[1].coverage, Coverage::Whole);
    }
}

/// `blank_doc` encrypted by pdfrust-edit with `alg`, user password
/// `user`, owner password "vlasnik".
fn encrypted(alg: pdfrust_edit::Algorithm, user: &str, permissions: pdfrust_edit::Permissions) -> Vec<u8> {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-sign-encrypted");
    std::fs::create_dir_all(&dir).unwrap();
    // Files of their own per call: the tests run in parallel and the
    // documents are memory-mapped while open.
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let k = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let src = dir.join(format!("plain-{alg:?}-{user}-{k}.pdf"));
    std::fs::write(&src, blank_doc()).unwrap();
    let out = dir.join(format!("enc-{alg:?}-{user}-{}-{k}.pdf", permissions.fill_forms));
    let enc = pdfrust_edit::Encryption { permissions, ..pdfrust_edit::Encryption::new(alg, user, "vlasnik") };
    pdfrust_edit::protect(pdfrust_edit::Doc::open(&src).unwrap(), &out, &enc, &pdfrust_edit::Options::default(), &pdfrust_edit::Progress::new()).unwrap();
    std::fs::read(&out).unwrap()
}

/// The classifier of an encrypted document opens the signed revision with
/// the final document's key only when that revision has the same file
/// identifier and encryption dictionary: an update that replaces the
/// encryption dictionary (here with one that differs only by an explicit
/// default `/EncryptMetadata true`, so the final document still opens) makes
/// the earlier revision unreadable with the key, and the signature reports
/// `Change::Unknown`, never Valid.
#[test]
fn encrypted_classifier_refuses_another_encryption_dictionary() {
    use pdfrust_edit::{Algorithm, Permissions};
    let id = ivana();
    let base = encrypted(Algorithm::Aes128, "korisnik", Permissions::ALL);
    let pdf = signer::sign(&base, &id, &SignOptions { password: Some("korisnik".into()), ..opts() }, None).unwrap();
    let find = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).rposition(|w| w == needle);
    // An ASCII view (offsets kept): the structure searched is ASCII.
    let text: String = pdf.iter().map(|&b| if b.is_ascii() { b as char } else { '?' }).collect();
    // The encryption dictionary (an indirect object of the base file).
    let start = find(&pdf, b"<< /Filter /Standard").unwrap();
    let end = start + pdf[start..].windows(9).position(|w| w == b">>\nendobj").unwrap();
    let dict = format!("{} /EncryptMetadata true >>", &text[start..end]);
    let root = {
        let i = text.rfind("/Root ").unwrap() + 6;
        text[i..].split(" R").next().unwrap().to_owned()
    };
    let ids = {
        let i = text.rfind("/ID [").unwrap();
        let j = i + text[i..].find(']').unwrap() + 1;
        text[i..j].to_owned()
    };
    let prev: usize = text[text.rfind("startxref").unwrap() + 9..].split_whitespace().next().unwrap().parse().unwrap();
    let mut out = pdf.clone();
    out.extend_from_slice(b"\n");
    let off = out.len();
    out.extend_from_slice(format!("900 0 obj\n{dict}\nendobj\n").as_bytes());
    let xref = out.len();
    out.extend_from_slice(
        format!(
            "xref\n0 1\n0000000000 65535 f \n900 1\n{off:010} 00000 n \ntrailer\n<< /Size 901 /Root {root} R /Prev {prev} /Encrypt 900 0 R {ids} >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    let doc = Pdf::new_with_password(out, "korisnik").expect("the same key: the final document opens");
    assert!(doc.reopen_prefix(pdf.len()).is_err(), "another encryption dictionary: the key is not reused");
    let r = check_at(&doc, &roots(), NOW).unwrap();
    assert_eq!(r.signatures[0].integrity, Integrity::Valid);
    assert!(matches!(r.signatures[0].coverage, Coverage::Appended { change: Change::Unknown, .. }), "{:?}", r.signatures[0].coverage);
    assert_ne!(r.signatures[0].status(), Status::Valid);
    // Untouched, the signed revision opens with the key.
    let signed = Pdf::new_with_password(pdf.clone(), "korisnik").unwrap();
    assert!(signed.reopen_prefix(base.len()).unwrap().xref().is_encrypted());
}

/// Signing documents encrypted with the standard security handler (RC4,
/// AES-128, AES-256): the update's strings and streams are encrypted with
/// the document's key, `/Contents` is not, the byte range covers all but
/// it; the result opens with the password and the signature is valid.
#[test]
fn encrypted_documents_are_signed() {
    use pdfrust_edit::{Algorithm, Permissions};
    let id = ivana();
    for alg in [Algorithm::Rc4_128, Algorithm::Aes128, Algorithm::Aes256] {
        let base = encrypted(alg, "korisnik", Permissions::ALL);
        // Without the password it does not even open.
        let pre = signer::preflight(&base, Some(&id), &opts());
        assert!(pre.encrypted && !pre.can_sign, "{alg:?}: {:?}", pre.blockers);
        assert!(matches!(signer::sign(&base, &id, &opts(), None), Err(SignError::Document(_))), "{alg:?}");
        for pw in ["korisnik", "vlasnik"] {
            let vis = VisibleSignature { page: 0, rect: [350.0, 60.0, 560.0, 130.0], name: Some("Ivana Đurić".into()), ..Default::default() };
            let o = SignOptions { password: Some(pw.into()), visible: Some(vis), reason: Some("Odobravam ugovor".into()), ..opts() };
            let pre = signer::preflight(&base, Some(&id), &o);
            assert!(pre.can_sign && pre.encrypted, "{alg:?} {pw}: {:?}", pre.blockers);
            let pdf = signer::sign(&base, &id, &o, None).unwrap();
            assert_eq!(&pdf[..base.len()], &base[..], "an incremental update");
            let added = &pdf[base.len()..];
            let text = String::from_utf8_lossy(added);
            assert!(!text.contains("Odobravam"), "{alg:?}: the reason is encrypted");
            assert!(text.contains("/Encrypt"), "{alg:?}: the trailer keeps /Encrypt");
            // The signature value: a plain hex string, the byte range's gap.
            let lt = base.len() + added.windows(11).position(|w| w == b"/Contents <").unwrap() + 10;
            let gt = lt + pdf[lt..].iter().position(|&b| b == b'>').unwrap() + 1;
            assert!(pdf[lt + 1..gt - 1].iter().all(u8::is_ascii_hexdigit));
            assert!(text.contains(&format!("/ByteRange [0 {lt} {gt} {} ", pdf.len() - gt)), "{alg:?}: {text}");

            let doc = Pdf::new_with_password(pdf.clone(), "korisnik").expect("opens with the user password");
            let r = check_at(&doc, &roots(), NOW).expect("signature fields");
            assert_eq!(r.signatures.len(), 1);
            let s = &r.signatures[0];
            assert_eq!(s.integrity, Integrity::Valid, "{alg:?} {pw}");
            assert_eq!(s.status(), Status::Valid, "{alg:?} {pw}");
            assert_eq!(s.coverage, Coverage::Whole, "{alg:?} {pw}");
            assert_eq!(s.reason.as_deref(), Some("Odobravam ugovor"), "decrypted by the reader");
            let policy = pdfrust_sign::policy::Policy { validation_time: Some(NOW), ..pdfrust_sign::policy::Policy::new(roots()) };
            let v = pdfrust_sign::validate(&doc, &policy).expect("signature fields");
            assert_eq!(v.report.signatures[0].integrity, Integrity::Valid);
            assert_eq!(v.report.signatures[0].status(), Status::Valid);
            // The appearance reads back through the decryption.
            let scene = pdfrust_scene::Document::from_bytes_with_password(std::sync::Arc::new(pdf.clone()), "korisnik").unwrap();
            let page = scene.page_text(0).unwrap().text();
            assert!(page.contains("Ivana Đurić") && page.contains("Ugovor br. 2026-118"), "{alg:?}: {page:?}");
            // Signing again (on top of the encrypted update): both values
            // verify and both signatures are valid: the verifier opens the
            // signed revision with the document's key, so the second update
            // is classified (it only adds a signature).
            let again = signer::sign(&pdf, &id, &SignOptions { password: Some(pw.into()), ..opts() }, None).unwrap();
            let doc2 = Pdf::new_with_password(again.clone(), "korisnik").unwrap();
            let r = check_at(&doc2, &roots(), NOW).unwrap();
            assert_eq!(r.signatures.len(), 2);
            assert!(r.signatures.iter().all(|s| s.integrity == Integrity::Valid), "{alg:?}");
            assert!(
                matches!(r.signatures[0].coverage, Coverage::Appended { later_signatures: 1, change: Change::Signatures | Change::Nothing, .. }),
                "{alg:?} {pw}: {:?}",
                r.signatures[0].coverage
            );
            assert_eq!(r.signatures[0].status(), Status::Valid, "{alg:?} {pw}");
            assert_eq!(r.signatures[1].coverage, Coverage::Whole, "{alg:?}");
            assert_eq!(r.signatures[1].status(), Status::Valid, "{alg:?}");
            // Opened with the owner password the key is the same: same result.
            let r = check_at(&Pdf::new_with_password(again.clone(), "vlasnik").unwrap(), &roots(), NOW).unwrap();
            assert_eq!(r.signatures[0].status(), Status::Valid, "{alg:?} owner");
            let reopened = doc2.reopen_prefix(pdf.len()).expect("the earlier revision opens with the key");
            assert!(reopened.xref().is_encrypted());
            assert_eq!(reopened.pages().len(), 1);
        }
        // A wrong password.
        assert!(signer::sign(&base, &id, &SignOptions { password: Some("kriva".into()), ..opts() }, None).is_err());
    }
    // An owner password only (anyone opens it): signed without a password.
    let base = encrypted(Algorithm::Aes256, "", Permissions::ALL);
    let pdf = signer::sign(&base, &id, &opts(), None).unwrap();
    let r = report(&pdf);
    assert_eq!(r.signatures[0].status(), Status::Valid);
    // Permissions that do not allow filling in forms: only the owner signs.
    let no_forms = Permissions { fill_forms: false, annotate: false, ..Permissions::ALL };
    let base = encrypted(Algorithm::Aes128, "", no_forms);
    assert!(matches!(signer::sign(&base, &id, &opts(), None), Err(SignError::NotPermitted(_))));
    let pdf = signer::sign(&base, &id, &SignOptions { password: Some("vlasnik".into()), ..opts() }, None).unwrap();
    assert_eq!(report(&pdf).signatures[0].status(), Status::Valid);
}
