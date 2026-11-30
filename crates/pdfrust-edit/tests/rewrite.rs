//! Whole-document rewrites: optimizing (with its space audit), linearizing
//! (checked byte by byte by the crate's validator), PDF/A and PDF/X checks
//! and the PDF/A conversion. Outputs are reopened with hayro-syntax, and
//! with pdfrust-scene where what is drawn must not change.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hayro_syntax::Pdf;
use hayro_syntax::object::{Dict, Name, Object, Stream};
use pdfrust_core::PageSource;
use pdfrust_core::kurbo::{Affine, Rect};
use pdfrust_core::vello::Scene;
use pdfrust_edit::*;

/// A scratch path in a folder of the calling test's own (named after its
/// thread), so tests running in parallel never write the same file.
fn tmp(name: &str) -> PathBuf {
    let test = std::thread::current().name().unwrap_or("main").replace("::", "-");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-edit-rewrite").join(test);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

type Objs = Vec<(u32, String, Option<Vec<u8>>)>;

fn build(objs: &Objs, info: bool) -> Vec<u8> {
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
    let info = if info { " /Info 9 0 R" } else { "" };
    out.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R{info} >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

fn o(n: u32, s: &str) -> (u32, String, Option<Vec<u8>>) {
    (n, s.to_owned(), None)
}

fn st(n: u32, s: &str, data: Vec<u8>) -> (u32, String, Option<Vec<u8>>) {
    (n, s.to_owned(), Some(data))
}

/// A 400 x 400 RGB image (uncompressed), placed 100 pt wide on page 1
/// (288 ppi); two identical small images, one per page; a font page 2's
/// resources name but never use; thumbnails, PieceInfo, a script, a named
/// destination nothing leads to; long uncompressed content.
fn heavy() -> PathBuf {
    let big: Vec<u8> = (0..400 * 400).flat_map(|i: u32| {
        let (x, y) = (i % 400, i / 400);
        [(x * 255 / 399) as u8, (y * 255 / 399) as u8, 128]
    }).collect();
    let small: Vec<u8> = (0..64u32).flat_map(|i| [(i * 4) as u8, 0, 255 - (i * 4) as u8]).collect();
    let mut content1 = b"q 100 0 0 100 50 50 cm /Big Do Q q 20 0 0 20 200 200 cm /S1 Do Q BT /F1 12 Tf 10 10 Td (Hello) Tj ET\n".to_vec();
    for i in 0..200 {
        content1.extend_from_slice(format!("{} {} m {} {} l S\n", i, i, i + 10, i + 20).as_bytes());
    }
    let content2 = b"q 20 0 0 20 100 100 cm /S2 Do Q".to_vec();
    let objs: Objs = vec![
        o(1, "<< /Type /Catalog /Pages 2 0 R /Names << /Dests 30 0 R /JavaScript 31 0 R >> /PieceInfo << /X << /LastModified (D:2020) >> >> >>"),
        o(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 300] >>"),
        o(3, "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Thumb 13 0 R /Resources << /Font << /F1 7 0 R >> /XObject << /Big 10 0 R /S1 11 0 R >> >> >>"),
        o(4, "<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Resources << /Font << /F1 7 0 R /Unused 8 0 R >> /XObject << /S2 12 0 R >> /ExtGState << /G0 << /CA 0.5 >> >> >> >>"),
        st(5, "<< >>", content1),
        st(6, "<< >>", content2),
        o(7, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        o(8, "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>"),
        o(9, "<< /Title (Heavy) /Producer (test) >>"),
        st(10, "<< /Type /XObject /Subtype /Image /Width 400 /Height 400 /ColorSpace /DeviceRGB /BitsPerComponent 8 >>", big),
        st(11, "<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8 >>", small.clone()),
        st(12, "<< /Type /XObject /Subtype /Image /BitsPerComponent 8 /ColorSpace /DeviceRGB /Height 8 /Width 8 >>", small),
        st(13, "<< /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 >>", vec![0, 255, 255, 0]),
        o(30, "<< /Names [(nowhere) [3 0 R /Fit]] >>"),
        o(31, "<< /Names [(init) << /S /JavaScript /JS (app.alert\\(1\\)) >>] >>"),
    ];
    let path = tmp("heavy.pdf");
    std::fs::write(&path, build(&objs, true)).unwrap();
    path
}

fn load(path: &Path, pw: &str) -> Pdf {
    Pdf::new_with_password(Arc::new(std::fs::read(path).unwrap()), pw).unwrap()
}

fn page_resources(pdf: &Pdf, page: usize, cat: &[u8]) -> Vec<String> {
    let r = pdf.pages()[page].raw().get::<Dict<'_>>(b"Resources").unwrap();
    r.get::<Dict<'_>>(cat).map(|d| d.keys().map(|k| String::from_utf8_lossy(&k).into_owned()).collect()).unwrap_or_default()
}

fn image_of(pdf: &Pdf, page: usize, name: &[u8]) -> Stream<'static> {
    let r = pdf.pages()[page].raw().get::<Dict<'_>>(b"Resources").unwrap();
    let s = r.get::<Dict<'_>>(b"XObject").unwrap().get::<Stream<'_>>(name).unwrap();
    // The test keeps the document alive for the whole run.
    unsafe { std::mem::transmute::<Stream<'_>, Stream<'static>>(s) }
}

#[test]
fn optimizing_drops_what_is_unused_and_downsamples() {
    let src = heavy();
    let before_len = std::fs::read(&src).unwrap().len() as u64;
    let doc = Doc::open(&src).unwrap();
    let audit_before = audit(&doc);
    assert_eq!(audit_before.file_bytes, before_len);
    assert!(audit_before.bytes(SpaceCategory::Images) > 480_000, "{audit_before:?}");
    assert!(audit_before.fonts.iter().any(|f| f.name == "Helvetica" && !f.embedded && !f.subset));
    let total: u64 = audit_before.rows.iter().map(|r| r.bytes).sum();
    assert_eq!(total, before_len, "the categories add up to the file");

    let mut settings = OptimizeOptions::screen();
    settings.remove_javascript = true;
    settings.remove_unused_destinations = true;
    let out = tmp("heavy-optimized.pdf");
    let (outcome, report) = optimize(doc, &out, &Options::default(), &settings, &Output::default(), &Progress::new()).unwrap();
    assert_eq!(outcome.pages, 2);
    assert_eq!(report.images_downsampled, 1, "{report:?}");
    assert!(report.duplicates_merged >= 1, "{report:?}");
    assert!(report.resources_removed >= 1, "{report:?}");
    assert_eq!(report.destinations_removed, 1);
    assert!(report.removed.iter().any(|r| r.contains("thumbnails")), "{:?}", report.removed);
    assert!(report.removed.iter().any(|r| r.contains("PieceInfo")));
    assert!(report.removed.iter().any(|r| r.contains("scripts")));
    let after_len = std::fs::read(&out).unwrap().len() as u64;
    assert_eq!(report.after.file_bytes, after_len);
    assert!(after_len * 4 < before_len, "{before_len} -> {after_len}");
    assert!(report.after.bytes(SpaceCategory::Images) < report.before.bytes(SpaceCategory::Images));

    let pdf = load(&out, "");
    assert_eq!(page_resources(&pdf, 0, b"Font"), vec!["F1".to_owned()], "the font page 1 uses stays");
    assert!(page_resources(&pdf, 1, b"Font").is_empty(), "page 2 shows no text: its fonts go");
    assert!(page_resources(&pdf, 1, b"ExtGState").is_empty(), "the unused graphics state goes");
    let big = image_of(&pdf, 0, b"Big");
    let w = big.dict().get::<Object<'_>>(b"Width").and_then(|o| o.into_number()).unwrap().as_i64();
    assert_eq!(w, 208, "288 ppi down to 150");
    let decoded = big.decoded().unwrap();
    assert_eq!(decoded.len(), 208 * 208 * 3);
    // The gradient survives: left edge dark red, right edge red.
    assert!(decoded[0] < 10 && decoded[(207) * 3] > 245);
    // The two small images are one object now.
    let a = image_of(&pdf, 0, b"S1").obj_id();
    let b = image_of(&pdf, 1, b"S2").obj_id();
    assert_eq!(a, b);
    assert!(pdf.pages()[0].raw().get::<Object<'_>>(b"Thumb").is_none());
    let xref = pdf.xref();
    let cat = xref.get::<Dict<'_>>(xref.root_id()).unwrap();
    assert!(!cat.contains_key(b"PieceInfo"));
    assert!(!cat.get::<Dict<'_>>(b"Names").unwrap().contains_key(b"JavaScript"));
    assert_eq!(pdf.pages()[0].page_stream(), load(&src, "").pages()[0].page_stream(), "content is unchanged");
    // pdfrust-scene draws it.
    let d = pdfrust_scene::Document::open(&out).unwrap();
    assert_eq!(d.page_count(), 2);
    d.load_page_list(0).unwrap();
}

/// The fingerprint `pdfrust-cli fingerprint` prints (as in tools.rs).
fn scene_hash(scene: &Scene) -> u64 {
    use pdfrust_core::vello::low_level::vello_encoding::Patch;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let e = scene.encoding();
    let words = |v: &[u32]| v.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    eat(&e.path_tags.iter().map(|t| t.0).collect::<Vec<u8>>());
    eat(&words(&e.path_data));
    eat(&words(&e.draw_tags.iter().map(|t| t.0).collect::<Vec<u32>>()));
    eat(&words(&e.draw_data));
    for t in &e.transforms {
        for v in t.matrix.iter().chain(&t.translation) {
            eat(&v.to_bits().to_le_bytes());
        }
    }
    for p in &e.resources.patches {
        if let Patch::Image { image, .. } = p {
            eat(&image.width.to_le_bytes());
            eat(&image.height.to_le_bytes());
            eat(image.data.data());
        }
    }
    h
}

fn page_print(doc: &pdfrust_scene::Document, page: usize) -> u64 {
    let list = doc.load_page_list(page).unwrap();
    let size = doc.page_size(page);
    let mut scene = Scene::new();
    list.encode_region_stats(&mut scene, Rect::new(0.0, 0.0, size.width, size.height), Affine::IDENTITY);
    scene_hash(&scene)
}

fn assert_same_rendering(a: &Path, b: &Path, password: &str) {
    let x = pdfrust_scene::Document::open(a).unwrap();
    let y = if password.is_empty() { pdfrust_scene::Document::open(b) } else { pdfrust_scene::Document::open_with_password(b, password) }.unwrap();
    assert_eq!(x.page_count(), y.page_count());
    for p in 0..x.page_count().min(6) {
        assert_eq!(page_print(&x, p), page_print(&y, p), "page {} of {}", p + 1, b.display());
    }
}

#[test]
fn lossless_optimizing_draws_the_same() {
    for name in ["text.pdf", "vectors.pdf", "patterns.pdf", "transparency.pdf"] {
        let src = testdata(name);
        let out = tmp(&format!("lossless-{name}"));
        let (_, report) =
            optimize(Doc::open(&src).unwrap(), &out, &Options::default(), &OptimizeOptions::lossless(), &Output::default(), &Progress::new()).unwrap();
        assert!(report.after.file_bytes <= report.before.file_bytes + 1024, "{name}: {} -> {}", report.before.file_bytes, report.after.file_bytes);
        assert_same_rendering(&src, &out, "");
    }
}

#[test]
fn linearized_files_check_out() {
    for (src, pw) in [(heavy(), ""), (testdata("text.pdf"), ""), (testdata("long.pdf"), "")] {
        let name = src.file_name().unwrap().to_string_lossy().into_owned();
        let out = tmp(&format!("lin-{name}"));
        let o = linearize(Doc::open(&src).unwrap(), &out, &Options::default(), &Output::default(), &Progress::new()).unwrap();
        let data = std::fs::read(&out).unwrap();
        let info = check_linearization(&data, pw).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(info.pages, o.pages);
        assert_eq!(info.file_length, data.len() as u64);
        let pdf = load(&out, pw);
        assert_eq!(pdf.pages()[0].raw().obj_id().unwrap().obj_number, info.first_page_object);
        let orig = load(&src, "");
        for (a, b) in orig.pages().iter().zip(pdf.pages().iter()).take(5) {
            assert_eq!(a.page_stream(), b.page_stream(), "{name}");
        }
        if name != "heavy.pdf" {
            assert_same_rendering(&src, &out, pw);
        }
        // An unlinearized file does not pass.
        assert!(check_linearization(&std::fs::read(&src).unwrap(), "").is_err());
    }
    // Shared objects: the font both pages of heavy.pdf use.
    let data = std::fs::read(tmp("lin-heavy.pdf")).unwrap();
    let info = check_linearization(&data, "").unwrap();
    assert_eq!(info.first_page_end < info.file_length, true);

    // Encrypted and linearized, optimized too.
    let out = tmp("lin-enc.pdf");
    let output = Output {
        security: OutputSecurity::Encrypt(Encryption::new(Algorithm::Aes256, "u", "o")),
        optimize: Some(OptimizeOptions::lossless()),
        linearize: true,
    };
    rewrite(&testdata("text.pdf"), &out, &output);
    let data = std::fs::read(&out).unwrap();
    check_linearization(&data, "u").unwrap();
    assert_same_rendering(&testdata("text.pdf"), &out, "u");

    // Damage: /E off by one is found.
    let mut bad = data.clone();
    let at = bad.windows(4).position(|w| w == b" /E ").unwrap() + 4;
    let digit = bad[at];
    bad[at] = if digit == b'9' { b'8' } else { digit + 1 };
    assert!(check_linearization(&bad, "u").is_err());
}

fn rewrite(src: &Path, out: &Path, output: &Output) -> Outcome {
    let doc = Doc::open(src).unwrap();
    let pages: Vec<usize> = (0..doc.page_count()).collect();
    rotate_doc_out(doc, &pages[..1], 0, out, &Options::default(), output, &Progress::new()).unwrap()
}

#[test]
fn page_tools_can_write_optimized_and_linearized() {
    let out = tmp("extract-lin.pdf");
    let output = Output { linearize: true, optimize: Some(OptimizeOptions::lossless()), ..Output::default() };
    let o = extract_doc_out(Doc::open(testdata("long.pdf")).unwrap(), &[3, 1, 2], &out, &Options::default(), &output, &Progress::new()).unwrap();
    assert_eq!(o.pages, 3);
    check_linearization(&std::fs::read(&out).unwrap(), "").unwrap();
}

// -------------------------------------------------------------- standards

/// A fake ICC profile header: enough for the checks (components from the
/// colour space signature); not a usable profile.
fn icc(space: &[u8; 4]) -> Vec<u8> {
    let mut p = vec![0u8; 132];
    p[16..20].copy_from_slice(space);
    p[36..40].copy_from_slice(b"acsp");
    p
}

/// Vector graphics only (no fonts), an annotation with an appearance but no
/// print flag, a script action, an attached file.
fn plain(attach: bool) -> PathBuf {
    let names = if attach { " /Names << /EmbeddedFiles << /Names [(a.txt) 12 0 R] >> /JavaScript << /Names [(x) 14 0 R] >> >>" } else { " /Names << /JavaScript << /Names [(x) 14 0 R] >> >>" };
    let mut objs: Objs = vec![
        o(1, &format!("<< /Type /Catalog /Pages 2 0 R /OpenAction 14 0 R{names} >>")),
        o(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        o(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 5 0 R /Annots [10 0 R] /Resources << >> >>"),
        st(5, "<< >>", b"1 0 0 rg 10 10 100 100 re f".to_vec()),
        o(9, "<< /Title (Plain \\(test\\)) /Author (Ana) /CreationDate (D:20240101120000+01'00') >>"),
        o(10, "<< /Type /Annot /Subtype /Square /Rect [10 10 50 50] /AP << /N 11 0 R >> /A 14 0 R >>"),
        st(11, "<< /Type /XObject /Subtype /Form /BBox [0 0 40 40] >>", b"0 0 1 RG 1 1 38 38 re S".to_vec()),
        o(14, "<< /S /JavaScript /JS (app.alert\\(1\\)) >>"),
    ];
    if attach {
        objs.push(o(12, "<< /Type /Filespec /F (a.txt) /UF (a.txt) /EF << /F 13 0 R >> >>"));
        objs.push(st(13, "<< /Type /EmbeddedFile >>", b"hello".to_vec()));
    }
    let path = tmp(&format!("plain-{attach}.pdf"));
    std::fs::write(&path, build(&objs, true)).unwrap();
    path
}

#[test]
fn standards_are_checked() {
    let doc = Doc::open(heavy()).unwrap();
    let c = check_standard(&doc, Standard::PdfA2b);
    assert!(!c.passes);
    let rules: Vec<&str> = c.issues.iter().map(|i| i.rule).collect();
    for r in ["fonts-embedded", "output-intent", "xmp", "javascript"] {
        assert!(rules.contains(&r), "{r} missing from {:?}", c.issues);
    }
    let a1 = check_standard(&doc, Standard::PdfA1b);
    assert!(a1.issues.iter().any(|i| i.rule == "transparency"), "{:?}", a1.issues);
    let x = check_standard(&doc, Standard::PdfX1a);
    let rules: Vec<&str> = x.issues.iter().map(|i| i.rule).collect();
    for r in ["trapped", "page-boxes", "device-colour", "identification", "transparency"] {
        assert!(rules.contains(&r), "{r} missing from {:?}", x.issues);
    }
    assert_eq!(detect_standards(&doc), Claims::default());
}

#[test]
fn conversion_to_pdfa_identifies_only_conformant_files() {
    // Fonts are not embedded: fixed what can be, but no claim.
    let out = tmp("heavy-pdfa.pdf");
    let opts = PdfaOptions { standard: Standard::PdfA2b, icc_profile: Some(icc(b"RGB ")), output_condition: "sRGB IEC61966-2.1".into() };
    let r = convert_to_pdfa(Doc::open(heavy()).unwrap(), &out, &Options::default(), &opts, &Progress::new()).unwrap();
    assert!(!r.identified && !r.result.passes);
    assert!(r.result.issues.iter().all(|i| i.rule == "fonts-embedded"), "{:?}", r.result.issues);
    let out_doc = Doc::open(&out).unwrap();
    assert_eq!(detect_standards(&out_doc).pdfa, None, "no claim for a file that fails");

    // Vector graphics only: everything is fixable.
    let out = tmp("plain-pdfa2.pdf");
    let r = convert_to_pdfa(Doc::open(plain(false)).unwrap(), &out, &Options::default(), &opts, &Progress::new()).unwrap();
    assert!(r.identified, "{:?} {:?}", r.result.issues, r.fixes);
    assert!(r.result.passes);
    let d = Doc::open(&out).unwrap();
    assert_eq!(detect_standards(&d).pdfa, Some((2, "B".to_owned())));
    assert!(check_standard(&d, Standard::PdfA2b).passes, "{:?}", check_standard(&d, Standard::PdfA2b).issues);
    let pdf = load(&out, "");
    let annot = pdf.pages()[0].raw().get::<hayro_syntax::object::Array<'_>>(b"Annots").unwrap().iter::<Dict<'_>>().next().unwrap();
    assert_eq!(annot.get::<Object<'_>>(b"F").and_then(|o| o.into_number()).unwrap().as_i64() & 4, 4);
    assert!(!annot.contains_key(b"A"), "the script action is gone");
    let xref = pdf.xref();
    let cat = xref.get::<Dict<'_>>(xref.root_id()).unwrap();
    assert!(!cat.contains_key(b"OpenAction"));
    let xmp = String::from_utf8(cat.get::<Stream<'_>>(b"Metadata").unwrap().decoded().unwrap().into_owned()).unwrap();
    assert!(xmp.contains("Plain (test)") && xmp.contains("2024-01-01T12:00:00+01:00"), "{xmp}");
    assert_eq!(
        cat.get::<hayro_syntax::object::Array<'_>>(b"OutputIntents").unwrap().iter::<Dict<'_>>().next().unwrap().get::<Name<'_>>(b"S").as_deref(),
        Some(b"GTS_PDFA1".as_slice())
    );
    // Not PDF/X: no claim of that.
    assert!(!check_standard(&d, Standard::PdfX4).passes);

    // Attached files: PDF/A-2 cannot verify them, PDF/A-3 takes them with
    // a relationship.
    let r2 = convert_to_pdfa(Doc::open(plain(true)).unwrap(), &tmp("attach-a2.pdf"), &Options::default(), &opts, &Progress::new()).unwrap();
    assert!(!r2.identified);
    assert!(r2.result.issues.iter().any(|i| i.rule == "embedded-files"));
    let a3 = PdfaOptions { standard: Standard::PdfA3b, ..opts.clone() };
    let out = tmp("attach-a3.pdf");
    let r3 = convert_to_pdfa(Doc::open(plain(true)).unwrap(), &out, &Options::default(), &a3, &Progress::new()).unwrap();
    assert!(r3.identified, "{:?}", r3.result.issues);
    assert_eq!(detect_standards(&Doc::open(&out).unwrap()).pdfa, Some((3, "B".to_owned())));

    // A CMYK profile does not cover the RGB colour used.
    let cmyk = PdfaOptions { icc_profile: Some(icc(b"CMYK")), ..opts.clone() };
    let r = convert_to_pdfa(Doc::open(plain(false)).unwrap(), &tmp("plain-cmyk.pdf"), &Options::default(), &cmyk, &Progress::new()).unwrap();
    assert!(!r.identified);
    assert!(r.result.issues.iter().any(|i| i.rule == "device-colour"), "{:?}", r.result.issues);
}
