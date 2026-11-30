//! Editing encrypted documents end to end: documents encrypted here (RC4,
//! AES-128, AES-256), opened by hayro with the empty user password,
//! changed, saved and read back by hayro (which decrypts what was
//! written).

use std::sync::Arc;

use hayro_syntax::object::{Dict as HDict, ObjectIdentifier, Stream};
use pdfrust_core::kurbo::Point;
use pdfrust_scene::Document;

use crate::crypto::testing::{standard_v2_v4, standard_v5};
use crate::crypto::Security;
use crate::obj::{decode_text, write_indirect, write_obj, Dict, Obj};
use crate::EditSession;

const ID0: &[u8] = b"pdfrust-test-id0";

/// A one-page document with a text field (value "Šibenik") and a page
/// text, its strings and streams encrypted with `sec`.
fn encrypted_doc(encrypt: &Dict, sec: &Security) -> Vec<u8> {
    let content = b"BT /F1 12 Tf 72 720 Td (Encrypted page) Tj ET".to_vec();
    let objs: Vec<(u32, Obj)> = vec![
        (1, Obj::Dict(Dict::new().with("Type", Obj::name("Catalog")).with("Pages", Obj::Ref(2, 0)).with("AcroForm", Obj::Ref(4, 0)))),
        (2, Obj::Dict(Dict::new().with("Type", Obj::name("Pages")).with("Kids", Obj::Array(vec![Obj::Ref(3, 0)])).with("Count", Obj::Int(1)))),
        (
            3,
            Obj::Dict(
                Dict::new()
                    .with("Type", Obj::name("Page"))
                    .with("Parent", Obj::Ref(2, 0))
                    .with("MediaBox", Obj::nums(&[0.0, 0.0, 612.0, 792.0]))
                    .with("Contents", Obj::Ref(6, 0))
                    .with("Resources", Obj::Dict(Dict::new().with("Font", Obj::Dict(Dict::new().with("F1", Obj::Ref(5, 0))))))
                    .with("Annots", Obj::Array(vec![Obj::Ref(10, 0)])),
            ),
        ),
        (
            4,
            Obj::Dict(
                Dict::new()
                    .with("Fields", Obj::Array(vec![Obj::Ref(10, 0)]))
                    .with("DR", Obj::Dict(Dict::new().with("Font", Obj::Dict(Dict::new().with("Helv", Obj::Ref(5, 0))))))
                    .with("DA", Obj::Str(b"/Helv 0 Tf 0 g".to_vec())),
            ),
        ),
        (5, Obj::Dict(Dict::new().with("Type", Obj::name("Font")).with("Subtype", Obj::name("Type1")).with("BaseFont", Obj::name("Helvetica")))),
        (6, Obj::Stream(Dict::new(), content)),
        (
            10,
            Obj::Dict(
                Dict::new()
                    .with("Type", Obj::name("Annot"))
                    .with("Subtype", Obj::name("Widget"))
                    .with("FT", Obj::name("Tx"))
                    .with("T", Obj::text("grad"))
                    .with("V", Obj::text("Šibenik"))
                    .with("DA", Obj::Str(b"/Helv 11 Tf 0 g".to_vec()))
                    .with("Rect", Obj::nums(&[100.0, 600.0, 300.0, 624.0]))
                    .with("P", Obj::Ref(3, 0)),
            ),
        ),
        (11, Obj::Dict(encrypt.clone())),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = vec![0usize; 12];
    for (n, o) in &objs {
        offs[*n as usize] = out.len();
        // The encryption dictionary itself is never encrypted.
        let o = if *n == 11 { o.clone() } else { sec.encrypt_obj((*n, 0), o) };
        write_indirect(&mut out, (*n, 0), &o);
    }
    let x = out.len();
    out.extend_from_slice(b"xref\n0 12\n");
    for (i, &o) in offs.iter().enumerate() {
        if o == 0 {
            out.extend_from_slice(format!("0000000000 {:05} f\r\n", if i == 0 { 65535 } else { 0 }).as_bytes());
        } else {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
    }
    out.extend_from_slice(b"trailer\n");
    let trailer = Dict::new()
        .with("Size", Obj::Int(12))
        .with("Root", Obj::Ref(1, 0))
        .with("Encrypt", Obj::Ref(11, 0))
        .with("ID", Obj::Array(vec![Obj::Str(ID0.to_vec()), Obj::Str(ID0.to_vec())]));
    write_obj(&mut out, &Obj::Dict(trailer));
    out.extend_from_slice(format!("\nstartxref\n{x}\n%%EOF\n").as_bytes());
    out
}

fn open(bytes: Vec<u8>) -> Arc<Document> {
    Document::from_bytes(Arc::new(bytes)).expect("hayro opens it with the empty password")
}

fn text(pdf: &hayro_syntax::Pdf, n: u32, key: &[u8]) -> String {
    let d = pdf.xref().get::<HDict<'_>>(ObjectIdentifier::new(n, 0)).unwrap();
    d.get::<hayro_syntax::object::String<'_>>(key).map_or_else(String::new, |s| decode_text(s.as_bytes()))
}

fn edit_and_check(encrypt: Dict, sec: Security) {
    let original = encrypted_doc(&encrypt, &sec);
    let doc = open(original.clone());
    assert!(doc.pdf().xref().is_encrypted());
    assert_eq!(text(doc.pdf(), 10, b"V"), "Šibenik", "the test file decrypts");
    let mut s = EditSession::new(doc.clone()).unwrap_or_else(|e| panic!("{e}"));
    let p = s.permissions();
    assert!(p.encrypted && !p.owner && p.annotate && p.fill_forms);
    let f = s.forms().fields.iter().position(|f| f.name == "grad").unwrap();
    s.set_field_value(f, "Čakovec đ").unwrap();
    let note = s.add_note(0, Point::new(400.0, 100.0), "Bilješka: ž", [1.0, 0.8, 0.2]).unwrap();
    // What is shown before saving decrypts right too.
    let edited = s.apply().unwrap();
    assert_eq!(text(edited.source.edited().pdf(), 10, b"V"), "Čakovec đ");
    assert!(edited.source.edited().load_page_list(0).is_ok());

    let mut saved = original.clone();
    let update = s.update_bytes();
    let tail = String::from_utf8_lossy(&update);
    assert!(tail.contains("/Encrypt 11 0 R"), "every trailer names the encryption");
    assert!(!tail.contains("Bilje"), "the new strings are encrypted");
    saved.extend_from_slice(&update);
    let reopened = open(saved);
    let pdf = reopened.pdf();
    assert_eq!(text(pdf, 10, b"V"), "Čakovec đ");
    assert_eq!(text(pdf, note.0, b"Contents"), "Bilješka: ž");
    let ap = pdf.xref().get::<HDict<'_>>(ObjectIdentifier::new(10, 0)).unwrap().get::<HDict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    let content = String::from_utf8_lossy(&ap.decoded().unwrap()).into_owned();
    assert!(content.contains("/Helv 11 Tf") && content.contains("Tj"), "the appearance stream decrypts: {content}");
    assert!(reopened.load_page_list(0).is_ok());
    // A second session on the saved file.
    let mut s2 = EditSession::new(reopened.clone()).unwrap();
    assert_eq!(s2.forms().fields[f].value, "Čakovec đ");
}

#[test]
fn rc4_documents_are_edited_and_saved() {
    let (d, sec) = standard_v2_v4(b"vlasnik", -3900 | 32, ID0, false);
    edit_and_check(d, sec);
}

#[test]
fn aes128_documents_are_edited_and_saved() {
    let (d, sec) = standard_v2_v4(b"vlasnik", -3900 | 32, ID0, true);
    edit_and_check(d, sec);
}

#[test]
fn aes256_documents_are_edited_and_saved() {
    let (d, sec) = standard_v5(b"vlasnik", -3900 | 32);
    edit_and_check(d, sec);
}

#[test]
fn permissions_are_honoured() {
    // Only filling in forms (bit 9), no comments.
    let (d, sec) = standard_v2_v4(b"vlasnik", -3900 | 256, ID0, true);
    let doc = open(encrypted_doc(&d, &sec));
    let mut s = EditSession::new(doc.clone()).unwrap();
    let p = s.permissions();
    assert!(p.fill_forms && !p.annotate);
    let f = s.forms().fields.iter().position(|f| f.name == "grad").unwrap();
    s.set_field_value(f, "Zadar").unwrap();
    let err = s.add_note(0, Point::new(10.0, 10.0), "x", [1.0; 3]).unwrap_err();
    assert!(err.contains("permissions"), "{err}");
    // With the owner password: everything.
    let mut s = EditSession::new_with_password(doc.clone(), b"vlasnik").unwrap();
    assert!(s.permissions().owner && s.permissions().annotate);
    s.add_note(0, Point::new(10.0, 10.0), "x", [1.0; 3]).unwrap();
    // Neither comments nor forms: refused, saying why.
    let (d, sec) = standard_v2_v4(b"vlasnik", -3900, ID0, false);
    let doc = open(encrypted_doc(&d, &sec));
    let err = EditSession::new(doc.clone()).err().unwrap();
    assert!(err.contains("permissions") && err.contains("owner password"), "{err}");
    assert!(EditSession::new_with_password(doc, b"vlasnik").is_ok());
}
