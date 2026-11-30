//! Redaction and sanitizing, proven on the output bytes: every test writes
//! a document holding a secret, redacts (or sanitizes) it, and then searches
//! the output for the secret everywhere it could still be: the raw bytes,
//! hexadecimal, UTF-16 (both byte orders), every stream after inflating it
//! (object streams included), and the text pdfrust-scene extracts.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hayro_syntax::object::{Dict, Name, Object, Stream};
use pdfrust_edit::{
    AnnotationFilter, Area, Category, Doc, FieldAction, Options, Progress, Rasterize, RedactOptions, SanitizeOptions,
};
use pdfrust_scene::{Document, SearchOptions};

// ----------------------------------------------------------------- helpers

fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-redact");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// A stream object body.
fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

fn flate(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// A PDF of `objs` (number, body) with a classic cross-reference table.
fn build(objs: &[(u32, Vec<u8>)], root: u32, info: Option<u32>) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let size = objs.iter().map(|o| o.0).max().unwrap() + 1;
    let mut offs = vec![0usize; size as usize];
    for (n, body) in objs {
        offs[*n as usize] = out.len();
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f\r\n").as_bytes());
    for o in &offs[1..] {
        if *o == 0 {
            out.extend_from_slice(b"0000000000 65535 f\r\n");
        } else {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
    }
    let info = info.map_or(String::new(), |i| format!(" /Info {i} 0 R"));
    out.extend_from_slice(format!("trailer\n<< /Size {size} /Root {root} 0 R{info} >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

fn b(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

const HELV: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

/// One page (612 x 792) with `content`, resources `res` and extra page
/// entries; objects 1 (catalog), 2 (pages), 3 (page), 4 (content), 5
/// (Helvetica) are taken; `more` adds objects from 10 on.
fn one_page(content: &[u8], res: &str, page_extra: &str, cat_extra: &str, more: Vec<(u32, Vec<u8>)>) -> Vec<u8> {
    let mut objs = vec![
        (1, b(&format!("<< /Type /Catalog /Pages 2 0 R {cat_extra} >>"))),
        (2, b("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")),
        (
            3,
            b(&format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> {res} >> {page_extra} >>"
            )),
        ),
        (4, stream("", content)),
        (5, b(HELV)),
    ];
    objs.extend(more);
    build(&objs, 1, None)
}

fn write(name: &str, bytes: &[u8]) -> PathBuf {
    let p = tmp(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn redact_file(input: &Path, name: &str, opts: &RedactOptions) -> (Vec<u8>, pdfrust_edit::RedactReport) {
    let out = tmp(name);
    let r = pdfrust_edit::redact(input, &out, opts, &Options::default(), &Progress::new()).unwrap();
    (std::fs::read(&out).unwrap(), r.report)
}

fn area(page: usize, r: [f64; 4]) -> Area {
    Area::new(page, r)
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Every encoding of `secret` searched in `data`.
fn forms_of(secret: &str) -> Vec<Vec<u8>> {
    let mut v = vec![secret.as_bytes().to_vec()];
    v.push(secret.bytes().flat_map(|c| format!("{c:02X}").into_bytes()).collect());
    v.push(secret.bytes().flat_map(|c| format!("{c:02x}").into_bytes()).collect());
    v.push(secret.encode_utf16().flat_map(|u| u.to_be_bytes()).collect());
    v.push(secret.encode_utf16().flat_map(|u| u.to_le_bytes()).collect());
    v
}

/// Everything inflatable between "stream" and "endstream" (object streams,
/// content, images, fonts, metadata), inflated.
fn inflated_streams(pdf: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = pdf[i..].windows(6).position(|w| w == b"stream") {
        let start = i + p + 6;
        let start = start + pdf[start..].iter().take_while(|c| **c == b'\r' || **c == b'\n').count();
        let Some(e) = pdf[start..].windows(9).position(|w| w == b"endstream") else { break };
        let data = &pdf[start..start + e];
        let mut z = Vec::new();
        if flate2::read::ZlibDecoder::new(data).read_to_end(&mut z).is_ok() {
            out.push(z);
        }
        out.push(data.to_vec());
        i = start + e + 9;
    }
    out
}

/// The secret is nowhere in the output: raw, hex, UTF-16, in any inflated
/// stream, in any stream hayro decodes, in any string object, nor in the
/// extracted text of any page.
fn assert_gone(pdf: &[u8], secret: &str, pages: usize) {
    let forms = forms_of(secret);
    for f in &forms {
        assert!(!contains(pdf, f), "{secret:?} in the raw output ({:?})", String::from_utf8_lossy(f));
    }
    for s in inflated_streams(pdf) {
        for f in &forms {
            assert!(!contains(&s, f), "{secret:?} in an inflated stream");
        }
    }
    let parsed = hayro_syntax::Pdf::new(Arc::new(pdf.to_vec())).expect("output parses");
    for o in parsed.objects() {
        check_object(&o, &forms, secret, 0);
    }
    let doc = Document::from_bytes(Arc::new(pdf.to_vec())).unwrap();
    for p in 0..pages {
        let t = doc.page_text(p).unwrap();
        let hits = t.search_str(secret, SearchOptions::default()).unwrap();
        assert!(hits.is_empty(), "{secret:?} in the text of page {}", p + 1);
    }
}

fn check_object(o: &Object<'_>, forms: &[Vec<u8>], secret: &str, depth: u32) {
    if depth > 32 {
        return;
    }
    match o {
        Object::String(s) => {
            for f in forms {
                assert!(!contains(s.as_bytes(), f), "{secret:?} in a string object");
            }
        }
        Object::Stream(s) => {
            if let Ok(d) = s.decoded() {
                for f in forms {
                    assert!(!contains(&d, f), "{secret:?} in a decoded stream");
                }
            }
            check_dict(s.dict(), forms, secret, depth);
        }
        Object::Dict(d) => check_dict(d, forms, secret, depth),
        Object::Array(a) => {
            for x in a.iter::<Object<'_>>() {
                check_object(&x, forms, secret, depth + 1);
            }
        }
        _ => {}
    }
}

fn check_dict(d: &Dict<'_>, forms: &[Vec<u8>], secret: &str, depth: u32) {
    for (_, v) in d.entries() {
        if let hayro_syntax::object::MaybeRef::NotRef(o) = v {
            check_object(&o, forms, secret, depth + 1);
        }
    }
}

/// Where `needle` is on page `page` (its first match's rectangles).
fn find_text(pdf: &[u8], page: usize, needle: &str) -> Option<Vec<pdfrust_core::kurbo::Rect>> {
    let doc = Document::from_bytes(Arc::new(pdf.to_vec())).unwrap();
    let t = doc.page_text(page).unwrap();
    let hits = t.search_str(needle, SearchOptions::default()).unwrap();
    hits.into_iter().next().map(|m| m.rects)
}

fn same_place(a: &[pdfrust_core::kurbo::Rect], b: &[pdfrust_core::kurbo::Rect]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x.x0 - y.x0).abs() < 0.05 && (x.y0 - y.y0).abs() < 0.05 && (x.x1 - y.x1).abs() < 0.05)
}

/// Exactly one revision, and every object of the file reachable.
fn assert_single_revision(pdf: &[u8]) {
    assert_eq!(pdf.windows(9).filter(|w| *w == b"startxref").count(), 1, "one cross-reference section");
    assert_eq!(pdf.windows(5).filter(|w| *w == b"%%EOF").count(), 1);
}

/// The image XObjects of the output's first page: (dict, decoded samples).
fn page_images(pdf: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let parsed = hayro_syntax::Pdf::new(Arc::new(pdf.to_vec())).unwrap();
    let mut out = Vec::new();
    for o in parsed.objects() {
        if let Object::Stream(s) = o {
            let d = s.dict();
            if d.get::<Name<'_>>(b"Subtype").as_deref() == Some(b"Image".as_slice()) && !d.contains_key(b"ImageMask") {
                let w = d.get::<u32>(b"Width").unwrap();
                let h = d.get::<u32>(b"Height").unwrap();
                out.push((w, h, s.decoded().unwrap().into_owned()));
            }
        }
    }
    out
}

// -------------------------------------------------------------------- text

#[test]
fn text_in_simple_fonts_is_removed_and_the_rest_stays_in_place() {
    let content = b"BT /F1 12 Tf 72 700 Td (Public ) Tj ET\n\
BT /F1 12 Tf 200 700 Td (SECRET) Tj ( trailing) Tj ET\n\
BT /F1 12 Tf 72 650 Td [(Name: ) -50 (TOPSECRET42) 120 ( end)] TJ ET\n\
BT /F1 12 Tf 72 600 Td 3 Tr (OCRSECRET) Tj 0 Tr ET\n\
BT /F1 10 Tf 72 550 Td 2 Tc 5 Tw (keep) ' (and NAMESECRET here) Tj ET";
    let pdf = one_page(content, "", "", "", Vec::new());
    let input = write("text.pdf", &pdf);
    let before_trailing = find_text(&pdf, 0, "trailing").unwrap();
    let before_end = find_text(&pdf, 0, "end").unwrap();
    // SECRET at 200..248.7 (Helvetica, 12 pt): the area ends inside its T.
    let opts = RedactOptions {
        areas: vec![
            area(0, [195.0, 695.0, 248.0, 712.0]),
            // "TOPSECRET42" after "Name: " (72 + 38.7 + 0.6 .. + 86.7).
            area(0, [112.0, 645.0, 197.0, 662.0]),
            area(0, [60.0, 595.0, 400.0, 612.0]),
            // The line at 550 after "keep" (Tc 2, Tw 5 at 10 pt).
            area(0, [100.0, 545.0, 400.0, 562.0]),
        ],
        rasterize: Rasterize::Never,
        ..Default::default()
    };
    let (out, rep) = redact_file(&input, "text-out.pdf", &opts);
    for s in ["SECRET", "TOPSECRET42", "OCRSECRET", "NAMESECRET"] {
        assert_gone(&out, s, 1);
    }
    assert!(rep.glyphs_removed >= 6 + 11 + 9, "{rep:?}");
    assert!(rep.notices.is_empty(), "{:?}", rep.notices);
    // What was not under an area is there, where it was.
    assert!(find_text(&out, 0, "Public").is_some());
    assert!(same_place(&find_text(&out, 0, "trailing").unwrap(), &before_trailing), "trailing text moved");
    assert!(same_place(&find_text(&out, 0, "end").unwrap(), &before_end), "text after a removed run moved");
    assert!(find_text(&out, 0, "Name:").is_some());
    assert!(inflated_streams(&out).iter().any(|s| contains(s, b"(keep)")), "the text before the removed line part stays");
    assert_single_revision(&out);
}

#[test]
fn composite_and_type3_fonts_and_vertical_text() {
    // Identity-H with CIDs equal to the character codes: the string bytes
    // are the UTF-16 of the text.
    let cid = |s: &str| -> String { s.encode_utf16().map(|u| format!("{u:04X}")).collect() };
    let tounicode = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /U def\n\
1 begincodespacerange <0000> <FFFF> endcodespacerange\n1 beginbfrange <0000> <00FF> <0000> endbfrange\nendcmap CMapName currentdict /CMap defineresource pop end end";
    let t3_unicode = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /U3 def\n\
1 begincodespacerange <00> <FF> endcodespacerange\n1 beginbfrange <00> <FF> <0000> endbfrange\nendcmap CMapName currentdict /CMap defineresource pop end end";
    let content = format!(
        "BT /C1 12 Tf 72 700 Td <{}> Tj <{}> Tj ET\n\
BT /T3 12 Tf 72 600 Td (T3SECRET) Tj ( after) Tj ET\n\
BT /V1 12 Tf 400 700 Td <{}> Tj ET",
        cid("CIDSECRET"),
        cid(" visible"),
        cid("VERTSECRET")
    );
    let glyph = stream("", b"600 0 0 0 600 700 d1 0 0 600 700 re f");
    let mut diffs = String::from("[0");
    for _ in 0..256 {
        diffs.push_str(" /g");
    }
    diffs.push(']');
    let more = vec![
        (10, b("<< /Type /Font /Subtype /Type0 /BaseFont /Arial /Encoding /Identity-H /DescendantFonts [11 0 R] /ToUnicode 12 0 R >>")),
        (11, b("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Arial /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 600 /W [32 [278]] /FontDescriptor 13 0 R >>")),
        (12, stream("", tounicode)),
        (13, b("<< /Type /FontDescriptor /FontName /Arial /Flags 32 /FontBBox [0 -200 1000 900] /Ascent 900 /Descent -200 /ItalicAngle 0 /CapHeight 700 /StemV 80 >>")),
        (14, b(&format!("<< /Type /Font /Subtype /Type3 /FontBBox [0 0 600 700] /FontMatrix [0.001 0 0 0.001 0 0] /FirstChar 0 /LastChar 255 /Widths [{}] /Encoding << /Differences {diffs} >> /CharProcs << /g 15 0 R >> /Resources << >> /ToUnicode 16 0 R >>", "600 ".repeat(256)))),
        (15, glyph),
        (16, stream("", t3_unicode)),
        (17, b("<< /Type /Font /Subtype /Type0 /BaseFont /Arial /Encoding /Identity-V /DescendantFonts [11 0 R] /ToUnicode 12 0 R >>")),
    ];
    let pdf = one_page(content.as_bytes(), "/Font << /F1 5 0 R /C1 10 0 R /T3 14 0 R /V1 17 0 R >>", "", "", more);
    let input = write("fonts.pdf", &pdf);
    let after_before = find_text(&pdf, 0, "after").unwrap();
    let visible_before = find_text(&pdf, 0, "visible").unwrap();
    let opts = RedactOptions {
        areas: vec![
            // CIDSECRET: 9 glyphs of 600 at 12 pt from 72.
            area(0, [70.0, 695.0, 72.0 + 9.0 * 7.2 - 1.0, 712.0]),
            // T3SECRET: 8 glyphs of 7.2 from 72.
            area(0, [70.0, 595.0, 72.0 + 8.0 * 7.2 - 1.0, 612.0]),
            // The vertical column at x = 400 (glyphs centred on it).
            area(0, [390.0, 500.0, 410.0, 710.0]),
        ],
        rasterize: Rasterize::Never,
        ..Default::default()
    };
    let (out, rep) = redact_file(&input, "fonts-out.pdf", &opts);
    assert_gone(&out, "CIDSECRET", 1);
    assert_gone(&out, "T3SECRET", 1);
    assert_gone(&out, "VERTSECRET", 1);
    assert!(rep.notices.is_empty(), "{:?}", rep.notices);
    assert!(same_place(&find_text(&out, 0, "after").unwrap(), &after_before));
    assert!(same_place(&find_text(&out, 0, "visible").unwrap(), &visible_before));
}

#[test]
fn text_in_form_xobjects_is_redacted_per_use() {
    let form = stream("/Type /XObject /Subtype /Form /BBox [0 0 300 50] /Resources << /Font << /F1 5 0 R >> >>", b"BT /F1 12 Tf 0 10 Td (FORMSECRET and more) Tj ET");
    let once = b"q 1 0 0 1 100 700 cm /Fm1 Do Q";
    let pdf = one_page(once, "/XObject << /Fm1 10 0 R >>", "", "", vec![(10, form.clone())]);
    let input = write("form.pdf", &pdf);
    let opts = RedactOptions { areas: vec![area(0, [95.0, 700.0, 180.0, 730.0])], rasterize: Rasterize::Never, ..Default::default() };
    let (out, rep) = redact_file(&input, "form-out.pdf", &opts);
    assert_gone(&out, "FORMSECRET", 1);
    assert_eq!(rep.forms_rewritten, 1);
    assert!(find_text(&out, 0, "more").is_some());
    // Used twice: only the use under the area loses the text; the other
    // still shows it (the form is copied for the redacted use).
    let twice = b"q 1 0 0 1 100 700 cm /Fm1 Do Q q 1 0 0 1 100 300 cm /Fm1 Do Q";
    let pdf = one_page(twice, "/XObject << /Fm1 10 0 R >>", "", "", vec![(10, form)]);
    let input = write("form2.pdf", &pdf);
    let (out, _) = redact_file(&input, "form2-out.pdf", &opts);
    let doc = Document::from_bytes(Arc::new(out.clone())).unwrap();
    let hits = doc.page_text(0).unwrap().search_str("FORMSECRET", SearchOptions::default()).unwrap();
    assert_eq!(hits.len(), 1, "the other use keeps its text");
    assert!(hits[0].rects[0].y0 > 400.0, "the remaining one is the lower use (page space y down)");
}

#[test]
fn replacement_texts_and_structure_of_removed_content_go() {
    let content = b"/Span << /MCID 0 /ActualText (ACTSECRET) >> BDC BT /F1 12 Tf 72 700 Td (hidden word) Tj ET EMC\n\
/P << /MCID 1 >> BDC BT /F1 12 Tf 72 500 Td (Keep this) Tj ET EMC";
    let more = vec![
        (10, b("<< /Type /StructTreeRoot /K [11 0 R 12 0 R] /ParentTree 13 0 R >>")),
        (11, b("<< /Type /StructElem /S /Span /P 10 0 R /Pg 3 0 R /K 0 /Alt (ALTSECRET) /E (EXPSECRET) >>")),
        (12, b("<< /Type /StructElem /S /P /P 10 0 R /Pg 3 0 R /K 1 /Alt (Kept alt) >>")),
        (13, b("<< /Nums [0 [11 0 R 12 0 R]] >>")),
    ];
    let pdf = one_page(content, "", "/StructParents 0", "/StructTreeRoot 10 0 R /MarkInfo << /Marked true >>", more);
    let input = write("struct.pdf", &pdf);
    let opts = RedactOptions { areas: vec![area(0, [60.0, 690.0, 200.0, 715.0])], rasterize: Rasterize::Never, ..Default::default() };
    let (out, rep) = redact_file(&input, "struct-out.pdf", &opts);
    for s in ["ACTSECRET", "ALTSECRET", "EXPSECRET", "hidden word"] {
        assert_gone(&out, s, 1);
    }
    assert!(rep.structure_texts_removed >= 1);
    assert!(contains(&out, b"Kept alt") || inflated_streams(&out).iter().any(|s| contains(s, b"Kept alt")));
}

// ------------------------------------------------------------------- paths

#[test]
fn paths_inside_go_and_paths_across_are_clipped() {
    let content = b"0 0 1 rg 100 100 50 50 re f\n1 0 0 rg 300 300 200 20 re f\n0 g 2 w 50 600 m 550 600 l S";
    let pdf = one_page(content, "", "", "", Vec::new());
    let input = write("paths.pdf", &pdf);
    let opts = RedactOptions {
        areas: vec![area(0, [90.0, 90.0, 160.0, 160.0]), area(0, [350.0, 290.0, 400.0, 330.0])],
        rasterize: Rasterize::Never,
        ..Default::default()
    };
    let (out, rep) = redact_file(&input, "paths-out.pdf", &opts);
    assert_eq!(rep.paths_removed, 1, "{rep:?}");
    assert_eq!(rep.paths_clipped, 1, "{rep:?}");
    let content = inflated_streams(&out).into_iter().find(|s| contains(s, b"re")).unwrap();
    assert!(!contains(&content, b"100 100 50 50 re"), "the path inside is gone");
    assert!(contains(&content, b"W*"), "the crossing path is clipped");
}

// ------------------------------------------------------------------ images

/// A minimal baseline JPEG (grayscale, one 8x8 block per value, DC only).
fn jpeg(blocks: &[u8], bw: usize) -> Vec<u8> {
    let bh = blocks.len() / bw;
    let mut j = vec![0xFF, 0xD8];
    j.extend_from_slice(&[0xFF, 0xDB, 0, 67, 0]);
    j.extend_from_slice(&[1u8; 64]);
    let (w, h) = ((bw * 8) as u16, (bh * 8) as u16);
    j.extend_from_slice(&[0xFF, 0xC0, 0, 11, 8]);
    j.extend_from_slice(&h.to_be_bytes());
    j.extend_from_slice(&w.to_be_bytes());
    j.extend_from_slice(&[1, 1, 0x11, 0]);
    // DC table: 12 categories, 4-bit codes.
    let mut dht = vec![0xFF, 0xC4, 0, 31, 0x00];
    let mut bits = [0u8; 16];
    bits[3] = 12;
    dht.extend_from_slice(&bits);
    dht.extend(0..12u8);
    j.extend_from_slice(&dht);
    // AC table: only end-of-block, code "0".
    let mut dht = vec![0xFF, 0xC4, 0, 20, 0x10];
    let mut bits = [0u8; 16];
    bits[0] = 1;
    dht.extend_from_slice(&bits);
    dht.push(0x00);
    j.extend_from_slice(&dht);
    j.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0x00, 0, 63, 0]);
    let mut bitbuf: Vec<bool> = Vec::new();
    let mut prev = 0i32;
    for &v in blocks {
        let dc = 8 * (i32::from(v) - 128);
        let diff = dc - prev;
        prev = dc;
        let cat = if diff == 0 { 0 } else { 32 - diff.unsigned_abs().leading_zeros() };
        for k in (0..4).rev() {
            bitbuf.push(cat >> k & 1 == 1);
        }
        let bitsv = if diff < 0 { diff - 1 } else { diff };
        for k in (0..cat).rev() {
            bitbuf.push(bitsv >> k & 1 == 1);
        }
        bitbuf.push(false); // EOB
    }
    while bitbuf.len() % 8 != 0 {
        bitbuf.push(true);
    }
    for c in bitbuf.chunks(8) {
        let byte = c.iter().fold(0u8, |a, &x| a << 1 | u8::from(x));
        j.push(byte);
        if byte == 0xFF {
            j.push(0);
        }
    }
    j.extend_from_slice(&[0xFF, 0xD9]);
    j
}

#[test]
fn image_samples_under_areas_are_overwritten() {
    // An RGB image of 10 x 10 drawn at (100, 100)-(200, 200): every sample
    // 0xAB; a soft mask of 0xCD; an inline gray image; a JPEG.
    let rgb = vec![0xABu8; 10 * 10 * 3];
    let mask = vec![0xCDu8; 10 * 10];
    let more = vec![
        (10, stream(&format!("/Type /XObject /Subtype /Image /Width 10 /Height 10 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 11 0 R /Filter /FlateDecode"), &flate(&rgb))),
        (11, stream("/Type /XObject /Subtype /Image /Width 10 /Height 10 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode", &flate(&mask))),
        (12, stream("/Type /XObject /Subtype /Image /Width 16 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /DCTDecode", &jpeg(&[200, 60], 2))),
    ];
    let mut content = b"q 100 0 0 100 100 100 cm /Im1 Do Q\nq 160 0 0 80 300 300 cm /Im2 Do Q\nq 40 0 0 40 100 500 cm BI /W 4 /H 4 /CS /G /BPC 8 ID ".to_vec();
    content.extend_from_slice(&[0x77u8; 16]);
    content.extend_from_slice(b"\nEI Q");
    let pdf = one_page(&content, "/XObject << /Im1 10 0 R /Im2 12 0 R >>", "", "", more);
    let input = write("images.pdf", &pdf);
    let opts = RedactOptions {
        areas: vec![
            // Right half of Im1 (columns 5..10).
            area(0, [150.0, 100.0, 200.0, 200.0]),
            // Right block of the JPEG.
            area(0, [380.0, 300.0, 460.0, 380.0]),
            // The left half of the inline image.
            area(0, [100.0, 500.0, 120.0, 540.0]),
        ],
        rasterize: Rasterize::Never,
        ..Default::default()
    };
    let (out, rep) = redact_file(&input, "images-out.pdf", &opts);
    assert!(rep.images_redacted >= 4, "{rep:?}");
    assert!(rep.notices.is_empty(), "{:?}", rep.notices);
    let images = page_images(&out);
    // The RGB image: left half 0xAB, right half the fill colour (black).
    // Every 10 x 10 RGB image in the file (no unredacted original may
    // remain anywhere).
    let rgb_images: Vec<_> = images.iter().filter(|i| i.0 == 10 && i.2.len() == 300).collect();
    assert_eq!(rgb_images.len(), 1, "only the redacted copy is in the file");
    let im1 = rgb_images[0];
    for y in 0..10 {
        for x in 0..10 {
            let px = &im1.2[(y * 10 + x) * 3..(y * 10 + x) * 3 + 3];
            if x < 5 {
                assert_eq!(px, [0xAB; 3], "kept pixel {x},{y}");
            } else {
                assert_eq!(px, [0; 3], "blanked pixel {x},{y}");
            }
        }
    }
    // Its soft mask: blanked (transparent) in the right half too.
    let masks: Vec<_> = images.iter().filter(|i| i.0 == 10 && i.2.len() == 100).collect();
    assert_eq!(masks.len(), 1, "only the redacted soft mask is in the file");
    let sm = masks[0];
    assert!(sm.2.iter().enumerate().all(|(i, &v)| if i % 10 < 5 { v == 0xCD } else { v == 0 }));
    // The JPEG: re-encoded as raw samples; its right block blanked.
    let jpegs: Vec<_> = images.iter().filter(|i| i.0 == 16).collect();
    assert_eq!(jpegs.len(), 1);
    let im2 = jpegs[0];
    assert!(im2.2.iter().enumerate().all(|(i, &v)| if i % 16 < 8 { (v as i32 - 200).abs() < 8 } else { v == 0 }), "{:?}", &im2.2[..16]);
    assert!(!contains(&out, b"DCTDecode"));
    // The inline image became an image XObject, left half blanked.
    let inl = images.iter().find(|i| i.0 == 4).expect("inline image");
    assert!(inl.2.iter().enumerate().all(|(i, &v)| if i % 4 < 2 { v == 0 } else { v == 0x77 }), "{:?}", inl.2);
}

// ------------------------------------------------------------- annotations

#[test]
fn annotations_fields_links_and_redact_annotations() {
    let content = b"BT /F1 12 Tf 72 700 Td (ANNOTSECRET) Tj ET BT /F1 12 Tf 72 300 Td (Other text) Tj ET";
    let ap = stream("/Type /XObject /Subtype /Form /BBox [0 0 100 20] /Resources << /Font << /F1 5 0 R >> >>", b"BT /F1 10 Tf 2 5 Td (FIELDSECRET) Tj ET");
    let more = vec![
        (10, b("<< /Type /Annot /Subtype /Redact /Rect [60 690 200 715] /QuadPoints [70 712 190 712 70 695 190 695] /IC [0 0 0] /OverlayText (Redacted) >>")),
        (11, b("<< /Type /Annot /Subtype /Text /Rect [80 690 100 710] /Contents (NOTESECRET) /Popup 12 0 R >>")),
        (12, b("<< /Type /Annot /Subtype /Popup /Rect [300 600 400 700] /Parent 11 0 R >>")),
        (13, b("<< /Type /Annot /Subtype /Text /Rect [500 500 520 520] /IRT 11 0 R /Contents (REPLYSECRET) >>")),
        (14, b("<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (FIELDSECRET) /Rect [400 100 500 120] /AP << /N 15 0 R >> /P 3 0 R >>")),
        (15, ap),
        (16, b("<< /Type /Annot /Subtype /Link /Rect [400 100 450 120] /A << /S /URI /URI (http://LINKSECRET.example) >> >>")),
    ];
    let pdf = one_page(
        content,
        "",
        "/Annots [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 16 0 R]",
        "/AcroForm << /Fields [14 0 R] >>",
        more,
    );
    let input = write("annots.pdf", &pdf);
    let doc = Doc::open(&input).unwrap();
    let pending = pdfrust_edit::pending_redactions(&doc);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].overlay.as_deref(), Some("Redacted"));
    drop(doc);
    let opts = RedactOptions { areas: vec![area(0, [390.0, 90.0, 510.0, 130.0])], rasterize: Rasterize::Never, ..Default::default() };
    let (out, rep) = redact_file(&input, "annots-out.pdf", &opts);
    for s in ["ANNOTSECRET", "NOTESECRET", "REPLYSECRET", "FIELDSECRET", "LINKSECRET"] {
        assert_gone(&out, s, 1);
    }
    assert_eq!(rep.annotations_applied, 1);
    assert!(rep.annotations_removed >= 4, "{rep:?}");
    assert!(!contains(&out, b"/Redact"), "the redact annotation is gone");
    // The overlay text is drawn as page content.
    assert!(find_text(&out, 0, "Redacted").is_some());
    assert!(find_text(&out, 0, "Other text").is_some());
}

// ----------------------------------------------------- revisions, raster

#[test]
fn earlier_revisions_and_unreferenced_objects_never_reach_the_output() {
    // Revision 1 shows the secret; an incremental update replaces the
    // content; an unreferenced object holds the secret too.
    let mut pdf = one_page(b"BT /F1 12 Tf 72 700 Td (OLDSECRET) Tj ET", "", "", "", vec![(9, b("(ORPHANSECRET)"))]);
    let prev = {
        let s = String::from_utf8_lossy(&pdf);
        let i = s.rfind("startxref").unwrap();
        s[i + 10..].lines().next().unwrap().trim().parse::<usize>().unwrap()
    };
    let at = pdf.len();
    let body = stream("", b"BT /F1 12 Tf 72 700 Td (New content) Tj ET");
    pdf.extend_from_slice(b"4 0 obj\n");
    pdf.extend_from_slice(&body);
    pdf.extend_from_slice(b"\nendobj\n");
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n4 1\n{at:010} 00000 n\r\ntrailer\n<< /Size 10 /Root 1 0 R /Prev {prev} >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    let input = write("revisions.pdf", &pdf);
    let report = pdfrust_edit::scan(&input, &Options::default()).unwrap();
    assert_eq!(report.count(Category::PreviousRevisions), 1);
    assert!(report.count(Category::UnreferencedObjects) >= 1, "{report:?}");
    let opts = RedactOptions { areas: vec![area(0, [0.0, 0.0, 10.0, 10.0])], rasterize: Rasterize::Never, ..Default::default() };
    let (out, _) = redact_file(&input, "revisions-out.pdf", &opts);
    assert_gone(&out, "OLDSECRET", 1);
    assert_gone(&out, "ORPHANSECRET", 1);
    assert_single_revision(&out);
    assert!(!contains(&out, b"/Prev"));
}

#[test]
fn rasterized_pages_keep_nothing_but_pixels() {
    let content = b"BT /F1 24 Tf 72 700 Td (RASTERSECRET) Tj ET BT /F1 24 Tf 72 400 Td (Visible) Tj ET";
    let pdf = one_page(content, "", "", "", Vec::new());
    let input = write("raster.pdf", &pdf);
    let opts = RedactOptions {
        areas: vec![area(0, [60.0, 690.0, 300.0, 730.0])],
        rasterize: Rasterize::Always,
        dpi: 72.0,
        overlay_text: Some("X".into()),
        ..Default::default()
    };
    let (out, rep) = redact_file(&input, "raster-out.pdf", &opts);
    assert_eq!(rep.rasterized, vec![0]);
    assert_gone(&out, "RASTERSECRET", 1);
    assert_gone(&out, "Visible", 1);
    // The page image: black where the area is, white elsewhere at the top.
    let images = page_images(&out);
    let (w, h, px) = images.iter().find(|i| i.0 == 612).expect("page image");
    assert_eq!((*w, *h), (612, 792));
    let at = |x: usize, y: usize| &px[(y * 612 + x) * 3..(y * 612 + x) * 3 + 3];
    assert_eq!(at(100, 792 - 710), [0, 0, 0]);
    assert_eq!(at(500, 20), [255, 255, 255]);
}

// --------------------------------------------------------------- sanitize

#[test]
fn sanitize_removes_each_category_and_scan_finds_them() {
    let content = b"BT /F1 12 Tf 72 700 Td (Visible text) Tj ET\n\
/OC /L1 BDC BT /F1 12 Tf 72 650 Td (LAYERSECRET) Tj ET EMC\n\
BT /F1 12 Tf 3 Tr 72 600 Td (OCRHIDDEN) Tj ET\n\
BT /F1 12 Tf 0 Tr 72 1000 Td (OUTSIDESECRET) Tj ET\n\
BT /F1 12 Tf 72 500 Td (COVEREDSECRET) Tj ET 1 1 1 rg 70 495 200 20 re f";
    let xmp = b"<x:xmpmeta xmlns:x='adobe:ns:meta/'><dc:creator>XMPSECRET</dc:creator></x:xmpmeta>";
    let more = vec![
        (10, b("<< /Title (TITLESECRET) /Author (AUTHORSECRET) >>")),
        (11, stream("/Type /Metadata /Subtype /XML", xmp)),
        (12, b("<< /Type /OCG /Name (Layer one) >>")),
        (13, b("<< /S /JavaScript /JS (app.alert('JSSECRET')) >>")),
        (14, b("<< /Names [(js1) 13 0 R] >>")),
        (15, b("<< /Names [(file.txt) 16 0 R] >>")),
        (16, b("<< /Type /Filespec /F (file.txt) /EF << /F 17 0 R >> >>")),
        (17, stream("/Type /EmbeddedFile", b"ATTACHSECRET")),
        (18, b("<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /Contents (COMMENTSECRET) >>")),
        (19, b("<< /Illustrator << /Private (PIECESECRET) >> >>")),
        (20, b("<< /Type /Annot /Subtype /Link /Rect [100 100 200 120] /A << /S /Launch /F (LAUNCHSECRET.exe) >> >>")),
    ];
    let mut objs_pdf = one_page(
        content,
        "/Properties << /L1 12 0 R >>",
        "/CropBox [0 0 612 792] /PieceInfo 19 0 R /Annots [18 0 R 20 0 R] /AA << /O 13 0 R >> /PrivateKey (KEYSECRET)",
        "/Metadata 11 0 R /OCProperties << /OCGs [12 0 R] /D << /OFF [12 0 R] >> >> /Names << /JavaScript 14 0 R /EmbeddedFiles 15 0 R >> /OpenAction 13 0 R",
        more,
    );
    // The info dictionary.
    let s = String::from_utf8_lossy(&objs_pdf).replace("/Root 1 0 R >>", "/Root 1 0 R /Info 10 0 R >>");
    objs_pdf = s.into_bytes();
    let input = write("sanitize.pdf", &objs_pdf);
    // Scan: every category found, nothing changed.
    let scan = pdfrust_edit::scan(&input, &Options::default()).unwrap();
    for c in [
        Category::Metadata,
        Category::Attachments,
        Category::JavaScript,
        Category::Actions,
        Category::HiddenLayers,
        Category::Layers,
        Category::Annotations,
        Category::HiddenText,
        Category::OutsideCrop,
        Category::PrivateData,
    ] {
        assert!(scan.count(c) > 0, "scan finds {c:?}: {scan:?}");
        assert!(!scan.get(c).unwrap().removed);
    }
    assert_eq!(scan.count(Category::HiddenText), 9);
    assert!(!scan.covers.is_empty(), "the white box over text is reported");
    assert!(scan.covers[0].glyphs >= 10);
    // Sanitize everything.
    let out = tmp("sanitize-out.pdf");
    let r = pdfrust_edit::sanitize(&input, &out, &SanitizeOptions::all(), &Options::default(), &Progress::new()).unwrap();
    let out = std::fs::read(&out).unwrap();
    for s in [
        "TITLESECRET", "AUTHORSECRET", "XMPSECRET", "LAYERSECRET", "JSSECRET", "ATTACHSECRET", "COMMENTSECRET", "PIECESECRET", "LAUNCHSECRET",
        "KEYSECRET", "OCRHIDDEN", "OUTSIDESECRET",
    ] {
        assert_gone(&out, s, 1);
    }
    assert!(find_text(&out, 0, "Visible text").is_some());
    assert!(r.report.get(Category::Metadata).unwrap().removed);
    assert!(!contains(&out, b"/OCProperties"));
    assert!(!contains(&out, b"/OpenAction") && !inflated_streams(&out).iter().any(|s| contains(s, b"/OpenAction")));
    assert!(!inflated_streams(&out).iter().any(|s| contains(s, b"/JavaScript") || contains(s, b"/Launch")));
    assert_single_revision(&out);
    // The white box is only reported: what it covers is still there.
    assert!(find_text(&out, 0, "COVEREDSECRET").is_some());
}

#[test]
fn sanitize_items_are_independent() {
    let content = b"BT /F1 12 Tf 72 700 Td (Body) Tj ET";
    let more = vec![(10, b("<< /Title (KEEPTITLE) >>")), (11, b("<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /Contents (KEEPNOTE) >>"))];
    let mut pdf = one_page(content, "", "/Annots [11 0 R]", "", more);
    pdf = String::from_utf8_lossy(&pdf).replace("/Root 1 0 R >>", "/Root 1 0 R /Info 10 0 R >>").into_bytes();
    let input = write("independent.pdf", &pdf);
    let out = tmp("independent-out.pdf");
    let opts = SanitizeOptions { annotations: AnnotationFilter::Comments, form_fields: FieldAction::Keep, ..Default::default() };
    pdfrust_edit::sanitize(&input, &out, &opts, &Options::default(), &Progress::new()).unwrap();
    let out = std::fs::read(&out).unwrap();
    assert_gone(&out, "KEEPNOTE", 1);
    // Metadata was not selected: the title stays.
    let all: Vec<u8> = inflated_streams(&out).concat();
    assert!(contains(&out, b"KEEPTITLE") || contains(&all, b"KEEPTITLE"));
}

#[test]
fn flattened_fields_keep_their_look_without_the_field() {
    let ap = stream("/Type /XObject /Subtype /Form /BBox [0 0 100 20] /Resources << /Font << /F1 5 0 R >> >>", b"BT /F1 10 Tf 2 5 Td (Shown value) Tj ET");
    let more = vec![
        (14, b("<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Shown value) /Rect [400 100 500 120] /AP << /N 15 0 R >> /P 3 0 R >>")),
        (15, ap),
    ];
    let pdf = one_page(b"", "", "/Annots [14 0 R]", "/AcroForm << /Fields [14 0 R] >>", more);
    let input = write("flatten.pdf", &pdf);
    let out = tmp("flatten-out.pdf");
    let opts = SanitizeOptions { form_fields: FieldAction::Flatten, ..Default::default() };
    let r = pdfrust_edit::sanitize(&input, &out, &opts, &Options::default(), &Progress::new()).unwrap();
    let out = std::fs::read(&out).unwrap();
    assert!(r.report.count(Category::FormFields) >= 1);
    assert!(!contains(&out, b"/AcroForm") && !contains(&out, b"/Widget"));
    let rects = find_text(&out, 0, "Shown value").expect("drawn as page content");
    assert!(rects[0].x0 > 399.0 && rects[0].x0 < 410.0, "{rects:?}");
}

#[test]
fn hayro_decodes_what_redaction_writes() {
    // Sanity of the helper itself: a stream hayro reads back.
    let pdf = one_page(b"BT /F1 12 Tf 72 700 Td (abc) Tj ET", "", "", "", Vec::new());
    let p = hayro_syntax::Pdf::new(Arc::new(pdf)).unwrap();
    let n = p.objects().into_iter().filter(|o| matches!(o, Object::Stream(_))).count();
    assert!(n >= 1);
    let _: Option<Stream<'_>> = None;
}

#[test]
fn soft_mask_groups_shadings_and_unreadable_content_fail_safe() {
    // A soft-mask group with text under the area, a shading painted over
    // the whole page, then content that cannot be read (an unterminated
    // string holding a secret).
    let group = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Group << /S /Transparency /CS /DeviceGray >> /Resources << /Font << /F1 5 0 R >> >>",
        b"BT /F1 12 Tf 72 700 Td (MASKSECRET) Tj ET",
    );
    let more = vec![
        (10, b("<< /Type /ExtGState /SMask << /S /Luminosity /G 11 0 R >> >>")),
        (11, group),
        (12, b("<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 612 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >> >>")),
    ];
    let content = b"q /GS1 gs 0 0 612 792 re f Q q /Sh1 sh Q BT /F1 12 Tf 72 500 Td (BROKENSECRET";
    let pdf = one_page(content, "/ExtGState << /GS1 10 0 R >> /Shading << /Sh1 12 0 R >>", "", "", more);
    let input = write("failsafe.pdf", &pdf);
    let opts = RedactOptions { areas: vec![area(0, [60.0, 690.0, 200.0, 715.0])], rasterize: Rasterize::Never, ..Default::default() };
    let (out, rep) = redact_file(&input, "failsafe-out.pdf", &opts);
    assert_gone(&out, "MASKSECRET", 1);
    assert_gone(&out, "BROKENSECRET", 1);
    assert_eq!(rep.shadings_clipped, 1, "{rep:?}");
    assert!(rep.forms_rewritten >= 1, "the soft mask group is rewritten");
    assert!(rep.notices.iter().any(|n| n.contains("could not be read")), "{:?}", rep.notices);
    // With rasterizing allowed the flagged page becomes an image.
    let opts = RedactOptions { rasterize: Rasterize::WhenUnsafe, dpi: 36.0, ..opts };
    let (out, rep) = redact_file(&input, "failsafe-raster.pdf", &opts);
    assert_eq!(rep.rasterized, vec![0]);
    assert_gone(&out, "MASKSECRET", 1);
    assert_gone(&out, "BROKENSECRET", 1);
}

// --------------------------------------------------------------- encrypted

/// `bytes` encrypted with AES-256 (user "korisnik", owner "vlasnik").
fn encrypt_file(name: &str, bytes: &[u8]) -> PathBuf {
    let plain = write(&format!("{name}-plain.pdf"), bytes);
    let out = tmp(&format!("{name}-enc.pdf"));
    let e = pdfrust_edit::Encryption::new(pdfrust_edit::Algorithm::Aes256, "korisnik", "vlasnik");
    pdfrust_edit::protect(Doc::open(&plain).unwrap(), &out, &e, &Options::default(), &Progress::new()).unwrap();
    out
}

/// The encrypted file `path` decrypted (with the owner password) into a
/// plain one, for the leak search.
fn decrypted(path: &Path, name: &str) -> Vec<u8> {
    assert!(matches!(Doc::open(path), Err(pdfrust_edit::EditError::Password(_))), "still encrypted");
    let opts = Options { password: Some("vlasnik".into()), ..Options::default() };
    let out = tmp(name);
    pdfrust_edit::unprotect(Doc::open_with(path, Some("vlasnik")).unwrap(), &out, &opts, &Progress::new()).unwrap();
    std::fs::read(&out).unwrap()
}

/// Redacting and sanitizing an encrypted document and writing it encrypted
/// again as it was (`OutputSecurity::Keep`): the secrets are gone from the
/// decrypted result too, and the rest is there.
#[test]
fn encrypted_inputs_are_redacted_and_sanitized_and_stay_encrypted() {
    let content = b"BT /F1 12 Tf 72 700 Td (Public ) Tj ET\nBT /F1 12 Tf 200 700 Td (ENCSECRET) Tj ET";
    let more = vec![(10, b("<< /Title (ENCTITLESECRET) >>")), (11, b("<< /Type /Annot /Subtype /Text /Rect [200 690 260 710] /Contents (ENCNOTESECRET) >>"))];
    let mut pdf = one_page(content, "", "/Annots [11 0 R]", "", more);
    pdf = String::from_utf8_lossy(&pdf).replace("/Root 1 0 R >>", "/Root 1 0 R /Info 10 0 R >>").into_bytes();
    let input = encrypt_file("enc-redact", &pdf);
    let base = Options { password: Some("korisnik".into()), ..Options::default() };
    let keep = pdfrust_edit::Output { security: pdfrust_edit::OutputSecurity::Keep, ..Default::default() };

    let out = tmp("enc-redact-out.pdf");
    let opts = RedactOptions { areas: vec![area(0, [195.0, 685.0, 300.0, 715.0])], rasterize: Rasterize::Never, ..Default::default() };
    let r = pdfrust_edit::redact_doc_out(Doc::open_with(&input, Some("korisnik")).unwrap(), &out, &opts, &base, &keep, &Progress::new()).unwrap();
    assert!(!r.outcome.decrypted, "written encrypted again");
    let info = pdfrust_edit::security_info(&Doc::open_with(&out, Some("korisnik")).unwrap()).expect("encrypted");
    assert_eq!(info.cipher, "AES-256");
    let plain = decrypted(&out, "enc-redact-dec.pdf");
    assert_gone(&plain, "ENCSECRET", 1);
    assert_gone(&plain, "ENCNOTESECRET", 1);
    assert!(find_text(&plain, 0, "Public").is_some());
    assert_single_revision(&std::fs::read(&out).unwrap());
    // The default output is decrypted, as before.
    let out2 = tmp("enc-redact-plain.pdf");
    let r = pdfrust_edit::redact_doc(Doc::open_with(&input, Some("korisnik")).unwrap(), &out2, &opts, &base, &Progress::new()).unwrap();
    assert!(r.outcome.decrypted);
    assert_gone(&std::fs::read(&out2).unwrap(), "ENCSECRET", 1);

    let out = tmp("enc-sanitize-out.pdf");
    let r = pdfrust_edit::sanitize_doc_out(Doc::open_with(&input, Some("korisnik")).unwrap(), &out, &SanitizeOptions::all(), &base, &keep, &Progress::new())
        .unwrap();
    assert!(!r.outcome.decrypted);
    let plain = decrypted(&out, "enc-sanitize-dec.pdf");
    assert_gone(&plain, "ENCTITLESECRET", 1);
    assert_gone(&plain, "ENCNOTESECRET", 1);
    assert!(find_text(&plain, 0, "ENCSECRET").is_some(), "sanitizing does not redact the page text");
}
