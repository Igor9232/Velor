//! Encryption written by this crate, read back with hayro-syntax (which
//! decrypts it): every revision, user and owner passwords, passwords that
//! are not ASCII, permissions, unencrypted metadata, keeping the encryption
//! of an input through the page tools, removing and changing it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hayro_syntax::Pdf;
use pdfrust_core::PageSource;
use hayro_syntax::object::{Dict, Stream};
use pdfrust_edit::*;

/// A scratch path. Tests run in parallel and several of them write a file of
/// the same name (`sample.pdf`), which fails on Windows while another test has
/// that file open, so each test gets a folder of its own, named after the
/// test's thread.
fn tmp(name: &str) -> PathBuf {
    let test = std::thread::current().name().unwrap_or("main").replace("::", "-");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-edit-security").join(test);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

/// A PDF of objects (number, body, stream data); classic table; catalog 1,
/// info 9.
pub fn build(objs: &[(u32, String, Option<Vec<u8>>)]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let size = objs.iter().map(|o| o.0).max().unwrap() + 1;
    let mut offsets = vec![0usize; size as usize];
    for (n, body, data) in objs {
        offsets[*n as usize] = out.len();
        match data {
            Some(d) => {
                let dict = body.trim_end().strip_suffix(">>").unwrap().to_owned();
                out.extend_from_slice(format!("{n} 0 obj\n{dict} /Length {} >>\nstream\n", d.len()).as_bytes());
                out.extend_from_slice(d);
                out.extend_from_slice(b"\nendstream\nendobj\n");
            }
            None => out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes()),
        }
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f\r\n").as_bytes());
    for o in &offsets[1..] {
        if *o == 0 {
            out.extend_from_slice(b"0000000000 65535 f\r\n");
        } else {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
    }
    out.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R /Info 9 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

const XMP: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Secret plans</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>";

/// Two pages with text, a note with a comment, XMP metadata and a title.
fn sample() -> PathBuf {
    let path = tmp("sample.pdf");
    let objs = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R /Metadata 8 0 R >>".to_owned(), None),
        (2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] >>".to_owned(), None),
        (3, "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 7 0 R >> >> /Annots [10 0 R] >>".to_owned(), None),
        (4, "<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Resources << /Font << /F1 7 0 R >> >> >>".to_owned(), None),
        (5, "<< >>".to_owned(), Some(b"BT /F1 12 Tf 20 100 Td (Page one, secret) Tj ET".to_vec())),
        (6, "<< >>".to_owned(), Some(b"BT /F1 12 Tf 20 100 Td (Page two) Tj ET".to_vec())),
        (7, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(), None),
        (8, "<< /Type /Metadata /Subtype /XML >>".to_owned(), Some(XMP.as_bytes().to_vec())),
        (9, "<< /Title <FEFF010C0061006B006F007600650063> /Author (Ana \\(A.\\)) >>".to_owned(), None),
        (10, "<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /Contents (A note in the margin) >>".to_owned(), None),
    ];
    std::fs::write(&path, build(&objs)).unwrap();
    path
}

fn load(path: &Path, password: &str) -> Option<Pdf> {
    let data = Arc::new(std::fs::read(path).unwrap());
    Pdf::new_with_password(data, password).ok()
}

/// What is read from the sample: page contents, title, author, the note,
/// the metadata.
fn contents(pdf: &Pdf) -> (Vec<Vec<u8>>, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let pages: Vec<Vec<u8>> = pdf.pages().iter().map(|p| p.page_stream().unwrap().to_vec()).collect();
    let m = pdf.metadata();
    let note = pdf.pages()[0]
        .raw()
        .get::<hayro_syntax::object::Array<'_>>(b"Annots")
        .and_then(|a| a.iter::<Dict<'_>>().next())
        .and_then(|d| d.get::<hayro_syntax::object::String<'_>>(b"Contents").map(|s| s.as_bytes().to_vec()))
        .unwrap_or_default();
    let xref = pdf.xref();
    let cat = xref.get::<Dict<'_>>(xref.root_id()).unwrap();
    let xmp = cat.get::<Stream<'_>>(b"Metadata").map(|s| s.decoded().unwrap().into_owned()).unwrap_or_default();
    (pages, m.title.clone().unwrap_or_default().to_vec(), m.author.clone().unwrap_or_default().to_vec(), note, xmp)
}

fn protect_to(src: &Path, out: &Path, e: &Encryption, password: Option<&str>) -> Result<Outcome, ProcessError> {
    let opts = Options { password: password.map(str::to_owned), ..Options::default() };
    let doc = Doc::open_with(src, opts.password.as_deref()).map_err(ProcessError::Edit)?;
    protect(doc, out, e, &opts, &Progress::new())
}

#[test]
fn every_revision_round_trips_with_both_passwords() {
    let src = sample();
    let want = contents(&load(&src, "").unwrap());
    assert_eq!(want.3, b"A note in the margin");
    for alg in [Algorithm::Aes256, Algorithm::Aes128, Algorithm::Rc4_128] {
        for metadata in [true, false] {
            if alg == Algorithm::Rc4_128 && !metadata {
                continue;
            }
            let mut e = Encryption::new(alg, "user", "owner");
            e.permissions = Permissions { modify: false, copy: false, ..Permissions::ALL };
            e.encrypt_metadata = metadata;
            let out = tmp(&format!("enc-{alg:?}-{metadata}.pdf"));
            let o = protect_to(&src, &out, &e, None).unwrap();
            assert!(!o.decrypted);
            let bytes = std::fs::read(&out).unwrap();
            // Nothing readable is left in the file.
            for secret in [&b"Page one, secret"[..], b"A note in the margin", b"Ana"] {
                assert!(!bytes.windows(secret.len()).any(|w| w == secret), "{alg:?}: {}", String::from_utf8_lossy(secret));
            }
            // The metadata is readable exactly when it is not encrypted.
            assert_eq!(bytes.windows(12).any(|w| w == b"Secret plans"), !metadata, "{alg:?} metadata");

            assert!(load(&out, "").is_none(), "{alg:?} opens without a password");
            assert!(load(&out, "wrong").is_none());
            for pw in ["user", "owner"] {
                let pdf = load(&out, pw).unwrap_or_else(|| panic!("{alg:?} does not open with {pw}"));
                assert_eq!(contents(&pdf), want, "{alg:?} {pw}");
            }
            // This crate's own reader: permissions apply to the user only.
            let user = Doc::open_with(&out, Some("user")).unwrap();
            assert!(user.is_encrypted());
            let info = security_info(&user).unwrap();
            assert_eq!(info.revision, i64::from(alg.revision()));
            assert_eq!(info.permissions, e.permissions);
            assert_eq!(info.encrypt_metadata, metadata);
            assert!(info.can_keep);
            assert!(!user.is_restricted(), "assembly is still allowed");
        }
    }
}

#[test]
fn passwords_that_are_not_ascii() {
    let src = sample();
    let want = contents(&load(&src, "").unwrap());
    // AES-256: SASLprep'd UTF-8; NFC input is what readers pass on.
    let e = Encryption::new(Algorithm::Aes256, "Čakovec-ključ", "vlasnik žžž");
    let out = tmp("enc-utf8-aes256.pdf");
    protect_to(&src, &out, &e, None).unwrap();
    assert_eq!(contents(&load(&out, "Čakovec-ključ").unwrap()), want);
    assert_eq!(contents(&load(&out, "vlasnik žžž").unwrap()), want);
    assert!(load(&out, "Cakovec-kljuc").is_none());
    // A decomposed form of the same password is normalized first.
    let decomposed = "C\u{30C}akovec-kljuc\u{30C}";
    assert_eq!(prepare_password(decomposed).unwrap(), "Čakovec-ključ".as_bytes());

    // Older revisions refuse it unless an encoding is chosen.
    let mut legacy = Encryption::new(Algorithm::Aes128, "Šuma", "owner");
    assert_eq!(legacy.check(), Err(EncryptError::LegacyNonAscii));
    legacy.legacy_encoding = Some(LegacyPasswordEncoding::Utf8);
    let out = tmp("enc-utf8-aes128.pdf");
    protect_to(&src, &out, &legacy, None).unwrap();
    assert_eq!(contents(&load(&out, "Šuma").unwrap()), want);
    // PDFDocEncoding (Acrobat's): hayro-syntax passes UTF-8, so it cannot
    // open it with "Šuma"; this crate's handler tries both encodings.
    legacy.legacy_encoding = Some(LegacyPasswordEncoding::PdfDoc);
    legacy.algorithm = Algorithm::Rc4_128;
    let out = tmp("enc-pdfdoc-rc4.pdf");
    protect_to(&src, &out, &legacy, None).unwrap();
    assert!(load(&out, "Šuma").is_none());
    assert_eq!(contents(&load(&out, "owner").unwrap()), want);
    let doc = Doc::open_with(&out, Some("owner")).unwrap();
    let opts = Options { password: Some("Šuma".into()), ..Options::default() };
    // Removing the security with the PDFDocEncoded user password works
    // (every permission is granted).
    let plain = tmp("enc-pdfdoc-removed.pdf");
    unprotect(doc, &plain, &opts, &Progress::new()).unwrap();
    assert_eq!(contents(&load(&plain, "").unwrap()), want);
}

#[test]
fn removing_and_changing_security_needs_authority() {
    let src = sample();
    let want = contents(&load(&src, "").unwrap());
    let mut e = Encryption::new(Algorithm::Aes256, "user", "owner");
    e.permissions.modify = false;
    let locked = tmp("locked.pdf");
    protect_to(&src, &locked, &e, None).unwrap();

    let with = |pw: &str| Options { password: Some(pw.into()), ..Options::default() };
    // The user password of a file that does not allow changes: refused.
    let doc = Doc::open_with(&locked, Some("user")).unwrap();
    let r = unprotect(doc, &tmp("never.pdf"), &with("user"), &Progress::new());
    assert!(matches!(r, Err(ProcessError::Encryption(EncryptError::NotOwner))), "{r:?}");
    let doc = Doc::open_with(&locked, Some("user")).unwrap();
    let r = protect(doc, &tmp("never.pdf"), &Encryption::new(Algorithm::Aes256, "", ""), &with("user"), &Progress::new());
    assert!(matches!(r, Err(ProcessError::Encryption(EncryptError::NotOwner))), "{r:?}");

    // The owner password removes it ...
    let plain = tmp("unlocked.pdf");
    let doc = Doc::open_with(&locked, Some("owner")).unwrap();
    let o = unprotect(doc, &plain, &with("owner"), &Progress::new()).unwrap();
    assert!(o.decrypted);
    assert!(!Doc::open(&plain).unwrap().is_encrypted());
    assert_eq!(contents(&load(&plain, "").unwrap()), want);
    // ... and changes it.
    let changed = tmp("changed.pdf");
    let doc = Doc::open_with(&locked, Some("owner")).unwrap();
    let new = Encryption::new(Algorithm::Aes128, "new-user", "new-owner");
    protect(doc, &changed, &new, &with("owner"), &Progress::new()).unwrap();
    assert!(load(&changed, "user").is_none());
    assert_eq!(contents(&load(&changed, "new-user").unwrap()), want);
    assert_eq!(security_info(&Doc::open_with(&changed, Some("new-owner")).unwrap()).unwrap().revision, 4);

    // Settings that would not protect anything are refused.
    let mut bad = Encryption::new(Algorithm::Aes256, "u", "");
    bad.permissions.print = false;
    assert!(matches!(protect_to(&src, &tmp("never.pdf"), &bad, None), Err(ProcessError::Encryption(EncryptError::OwnerPasswordNeeded))));
}

#[test]
fn page_tools_keep_the_encryption_when_asked() {
    let src = sample();
    for alg in [Algorithm::Aes256, Algorithm::Aes128, Algorithm::Rc4_128] {
        let mut e = Encryption::new(alg, "user", "owner");
        e.permissions.copy = false;
        let locked = tmp(&format!("keep-src-{alg:?}.pdf"));
        protect_to(&src, &locked, &e, None).unwrap();
        let before = security_info(&Doc::open_with(&locked, Some("user")).unwrap()).unwrap();

        let opts = Options { password: Some("user".into()), ..Options::default() };
        let keep = Output { security: OutputSecurity::Keep, ..Output::default() };
        assert_eq!(inspect_security(&[locked.clone()], &opts, &keep.security).unwrap(), SecurityOutcome::Kept(before.clone()));
        assert_eq!(inspect_security(&[locked.clone()], &opts, &OutputSecurity::Decrypt).unwrap(), SecurityOutcome::Decrypted);

        let out = tmp(&format!("keep-rotated-{alg:?}.pdf"));
        let doc = Doc::open_with(&locked, Some("user")).unwrap();
        let o = rotate_doc_out(doc, &[1], 90, &out, &opts, &keep, &Progress::new()).unwrap();
        assert!(!o.decrypted);
        assert!(load(&out, "").is_none());
        let pdf = load(&out, "user").unwrap();
        assert_eq!(pdf.pages().len(), 2);
        assert!(matches!(pdf.pages()[1].rotation(), hayro_syntax::page::Rotation::Horizontal));
        assert!(load(&out, "owner").is_some());
        assert_eq!(security_info(&Doc::open_with(&out, Some("user")).unwrap()).unwrap(), before);

        // Extract, through the classic layout too.
        for classic in [false, true] {
            let out = tmp(&format!("keep-extract-{alg:?}-{classic}.pdf"));
            let opts = Options { password: Some("owner".into()), classic, ..Options::default() };
            let doc = Doc::open_with(&locked, Some("owner")).unwrap();
            extract_doc_out(doc, &[1], &out, &opts, &keep, &Progress::new()).unwrap();
            let pdf = load(&out, "user").unwrap();
            assert_eq!(pdf.pages()[0].page_stream().unwrap(), b"BT /F1 12 Tf 20 100 Td (Page two) Tj ET");
            assert!(!std::fs::read(&out).unwrap().windows(8).any(|w| w == b"Page two"));
        }
    }
    // An unencrypted input stays unencrypted with Keep.
    let out = tmp("keep-plain.pdf");
    let keep = Output { security: OutputSecurity::Keep, ..Output::default() };
    let o = extract_doc_out(Doc::open(&src).unwrap(), &[0], &out, &Options::default(), &keep, &Progress::new()).unwrap();
    assert!(!o.decrypted);
    assert!(!Doc::open(&out).unwrap().is_encrypted());
}

#[test]
fn a_real_document_encrypts_and_renders_the_same() {
    let src = testdata("text.pdf");
    let out = tmp("text-aes256.pdf");
    let e = Encryption::new(Algorithm::Aes256, "", "owner");
    protect_to(&src, &out, &e, None).unwrap();
    let a = load(&src, "").unwrap();
    // The user password is empty: anyone opens it.
    let b = load(&out, "").unwrap();
    assert_eq!(a.pages().len(), b.pages().len());
    for (p, q) in a.pages().iter().zip(b.pages().iter()) {
        assert_eq!(p.page_stream(), q.page_stream());
    }
    let src_doc = pdfrust_scene::Document::open(&src).unwrap();
    let out_doc = pdfrust_scene::Document::open(&out).unwrap();
    assert_eq!(src_doc.page_count(), out_doc.page_count());
}
