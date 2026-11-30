//! pdfrust-sign: the lenient DER/BER reader (`asn1`), CMS and X.509 parsing
//! (reached through `check` with the bytes as a signature's `/Contents`;
//! those modules are private), and the full `check` of PDF bytes including
//! the incremental-update classifier. No trust store: nothing reaches the
//! operating system's certificate APIs.

#![allow(dead_code)]

use hayro_syntax::Pdf;
use pdfrust_sign::asn1::{self, Reader, Tlv};
use pdfrust_sign::{check_at, has_signature_fields, TrustStore};

/// "Now" for every check (2026-11-21, the test PKI's time), so results do
/// not depend on the clock.
pub const NOW: i64 = 1_795_255_200;

fn poke(t: &Tlv<'_>) {
    let _ = t.constructed();
    let _ = t.octets();
    let _ = t.oid();
    let _ = t.small_uint();
    let _ = t.bits();
    let _ = asn1::time(t);
    let _ = asn1::text(t);
    let _ = asn1::oid_string(t.value);
}

fn walk(data: &[u8], depth: u32, budget: &mut usize) {
    let mut r = Reader::new(data);
    while !r.is_empty() && *budget > 0 {
        *budget -= 1;
        let _ = r.peek_tag();
        let Ok(t) = r.next() else { break };
        poke(&t);
        if t.constructed() && depth < 64 {
            walk(t.value, depth + 1, budget);
        }
    }
}

/// Every element of `data`, recursively (the reader, then `read_tlv` with
/// its own depth argument), and every accessor on each.
pub fn asn1_reader(data: &[u8]) {
    let mut budget = 100_000;
    walk(data, 0, &mut budget);
    let mut rest = data;
    for depth in [0u32, 1, 31, 63, 64, 1000] {
        if let Ok((t, r)) = asn1::read_tlv(rest, depth) {
            poke(&t);
            rest = r;
        }
    }
    if let Ok(t) = asn1::first(data) {
        poke(&t);
    }
}

const SUB_FILTERS: [&str; 4] = [
    "adbe.pkcs7.detached",
    "ETSI.CAdES.detached",
    "adbe.pkcs7.sha1",
    "ETSI.RFC3161",
];

/// A one-page document whose only signature has `cms` as `/Contents` and a
/// `/ByteRange` that covers the rest of the file exactly.
pub fn wrap_signature(cms: &[u8], sub_filter: &str) -> Vec<u8> {
    let mut hex = String::with_capacity(cms.len() * 2);
    for b in cms {
        hex.push_str(&format!("{b:02X}"));
    }
    let typ = if sub_filter == "ETSI.RFC3161" {
        "/DocTimeStamp"
    } else {
        "/Sig"
    };
    let mut out = Vec::new();
    let mut offs = Vec::new();
    out.extend_from_slice(b"%PDF-1.7\n");
    let objs: [String; 4] = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /SigFlags 3 >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /Rect [0 0 0 0] /F 132 /P 3 0 R /V 5 0 R >>".into(),
    ];
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    offs.push(out.len());
    out.extend_from_slice(
        format!("5 0 obj\n<< /Type {typ} /Filter /Adobe.PPKLite /SubFilter /{sub_filter} /M (D:20261121120000Z) /ByteRange [0 ").as_bytes(),
    );
    let br_at = out.len();
    out.extend_from_slice(b"0000000000 0000000000 0000000000] /Contents <");
    let contents_start = out.len() - 1;
    out.extend_from_slice(hex.as_bytes());
    out.extend_from_slice(b">");
    let contents_end = out.len();
    out.extend_from_slice(b" >>\nendobj\n");
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for o in &offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    let rest = out.len() - contents_end;
    let br = format!("{contents_start:010} {contents_end:010} {rest:010}");
    out[br_at..br_at + br.len()].copy_from_slice(br.as_bytes());
    out
}

/// A blob that starts with a SEQUENCE tag is the CMS itself (detached
/// PKCS #7); otherwise `data[0]` picks the sub-filter and the rest is the
/// CMS (so plain `.der` files work as seeds).
pub fn cms_in_pdf(data: &[u8]) {
    let Some((&sel, rest)) = data.split_first() else {
        return;
    };
    let (cms, sub_filter) = if sel == 0x30 {
        (data, SUB_FILTERS[0])
    } else {
        (rest, SUB_FILTERS[sel as usize % 4])
    };
    let pdf = wrap_signature(cms, sub_filter);
    check_pdf(&pdf);
}

/// Full check of arbitrary PDF bytes.
pub fn check_pdf(data: &[u8]) {
    let Ok(pdf) = Pdf::new(data.to_vec()) else {
        return;
    };
    let has = has_signature_fields(&pdf);
    if let Some(report) = check_at(&pdf, &TrustStore::None, NOW) {
        let _ = report.status();
        for s in &report.signatures {
            let _ = s.status();
            let _ = s.coverage.changed();
            let _ = s.signer_name();
            if let Some(c) = &s.signer {
                let _ = c.subject.display();
            }
        }
        let _ = report.signers().count();
        let _ = has;
    }
}

/// Dates as they appear in `/M` and in PDF strings.
pub fn pdf_date(data: &[u8]) {
    if let Some(t) = pdfrust_sign::time::parse_pdf_date(data) {
        let _ = pdfrust_sign::time::to_civil(t);
        let _ = pdfrust_sign::time::format_with_offset(t, 3600);
    }
}
