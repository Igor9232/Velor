//! Every tool on real and generated documents: the output is reopened with
//! pdfrust-scene and each output page must give exactly the scene (the
//! fingerprint `pdfrust-cli fingerprint` prints) of its input page, at the
//! same size and rotation.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hayro_syntax::object::{Array, Dict, MaybeRef, Object};
use pdfrust_core::PageSource;
use pdfrust_core::kurbo::{Affine, Rect};
use pdfrust_core::vello::Scene;
use pdfrust_edit::{Doc, Options, Progress, Split};
use pdfrust_scene::Document;

fn testdata(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-edit");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// The fingerprint of `pdfrust-cli fingerprint` (whole page): everything in
/// the scene encoding that determines what is drawn.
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
    for s in &e.styles {
        eat(&s.flags_and_miter_limit.to_le_bytes());
        eat(&s.line_width.to_bits().to_le_bytes());
    }
    eat(format!("{:?}", e.resources.color_stops).as_bytes());
    for p in &e.resources.patches {
        match p {
            Patch::Image { draw_data_offset, image } => {
                eat(&draw_data_offset.to_le_bytes());
                eat(&image.width.to_le_bytes());
                eat(&image.height.to_le_bytes());
                eat(image.data.data());
            }
            Patch::Ramp { draw_data_offset, stops, .. } => {
                eat(&draw_data_offset.to_le_bytes());
                eat(&stops.start.to_le_bytes());
                eat(&stops.end.to_le_bytes());
            }
            Patch::GlyphRun { index } => eat(&index.to_le_bytes()),
        }
    }
    eat(&e.n_paths.to_le_bytes());
    eat(&e.n_path_segments.to_le_bytes());
    eat(&e.n_clips.to_le_bytes());
    h
}

/// Fingerprint, item count and size of a page at scale 1.
fn page_print(doc: &Document, page: usize) -> (u64, usize, (f64, f64)) {
    let list = doc.load_page_list(page).unwrap();
    let size = doc.page_size(page);
    let mut scene = Scene::new();
    let st = list.encode_region_stats(&mut scene, Rect::new(0.0, 0.0, size.width, size.height), Affine::IDENTITY);
    (scene_hash(&scene), st.items, (size.width, size.height))
}

/// Output page `i` must be input page `pages[i]` of `src`.
fn assert_same_pages(src: &Document, pages: &[usize], out: &Path) {
    let out = Document::open(out).unwrap();
    assert_eq!(out.page_count(), pages.len(), "page count");
    for (i, &p) in pages.iter().enumerate() {
        let a = page_print(src, p);
        let b = page_print(&out, i);
        assert_eq!(a, b, "output page {} differs from input page {}", i + 1, p + 1);
    }
}

#[test]
fn extracted_pages_render_like_the_originals() {
    let src = testdata("text.pdf");
    let doc = Document::open(&src).unwrap();
    let out = tmp("text-extract.pdf");
    let pages = [1, 0];
    let o = pdfrust_edit::extract(&src, &pages, &out, &Progress::new()).unwrap();
    assert_eq!((o.pages, o.files.len(), o.decrypted), (2, 1, false));
    assert_same_pages(&doc, &pages, &out);

    // Every kind of test page.
    for name in ["images.pdf", "transparency.pdf", "patterns.pdf", "rotated.pdf", "clipped.pdf", "vectors.pdf", "poster.pdf"] {
        let src = testdata(name);
        let doc = Document::open(&src).unwrap();
        let all: Vec<usize> = (0..doc.page_count()).rev().collect();
        let out = tmp(&format!("all-{name}"));
        pdfrust_edit::extract(&src, &all, &out, &Progress::new()).unwrap();
        assert_same_pages(&doc, &all, &out);
        let edit = Doc::open(&out).unwrap();
        for (i, &p) in all.iter().enumerate() {
            assert_eq!(edit.page_rotation(i), Doc::open(&src).unwrap().page_rotation(p), "{name} rotation");
        }
    }
}

#[test]
fn a_long_document_splits_and_merges_back() {
    let src = testdata("long.pdf");
    let doc = Document::open(&src).unwrap();
    let n = doc.page_count();
    assert_eq!(n, 2000);
    let dir = tmp("long-split");
    let _ = std::fs::remove_dir_all(&dir);
    let p = Progress::new();
    let o = pdfrust_edit::split(&src, &Split::Every(500), &dir, &p).unwrap();
    assert_eq!(o.files.len(), 4);
    assert_eq!(p.pages(), (2000, 2000));
    assert_eq!(o.files[1].file_name().unwrap(), "long (pages 501-1000).pdf");
    for (k, f) in o.files.iter().enumerate() {
        let pages: Vec<usize> = (k * 500..(k + 1) * 500).collect();
        assert_same_pages(&doc, &pages, f);
    }
    // At chosen pages.
    let o = pdfrust_edit::split(&src, &Split::Before(vec![9, 1999]), &dir, &Progress::new()).unwrap();
    let counts: Vec<usize> = o.files.iter().map(|f| Doc::open(f).unwrap().page_count()).collect();
    assert_eq!(counts, vec![9, 1990, 1]);

    // Parts that exist already are not replaced unless asked.
    match pdfrust_edit::split(&src, &Split::Every(500), &dir, &Progress::new()) {
        Err(pdfrust_edit::EditError::Exists(files)) => assert_eq!(files.len(), 4),
        other => panic!("{other:?}"),
    }
    let replace = Options { replace: true, ..Options::default() };
    // The parts merged again are the document.
    let parts: Vec<PathBuf> = pdfrust_edit::split_with(&src, &Split::Every(500), &dir, &replace, &Progress::new()).unwrap().files;
    let merged = tmp("long-merged.pdf");
    pdfrust_edit::merge(&parts, &merged, &Progress::new()).unwrap();
    assert_same_pages(&doc, &(0..n).collect::<Vec<_>>(), &merged);
}

#[test]
fn merging_a_document_with_itself_shares_its_objects() {
    let src = testdata("text.pdf");
    let doc = Document::open(&src).unwrap();
    let n = doc.page_count();
    let once = tmp("text-once.pdf");
    let twice = tmp("text-twice.pdf");
    let a = pdfrust_edit::extract(&src, &(0..n).collect::<Vec<_>>(), &once, &Progress::new()).unwrap();
    let b = pdfrust_edit::merge(&[src.clone(), src.clone()], &twice, &Progress::new()).unwrap();
    assert_eq!(b.pages, 2 * n);
    let pages: Vec<usize> = (0..n).chain(0..n).collect();
    assert_same_pages(&doc, &pages, &twice);
    // The second copy adds page dictionaries only: contents and fonts are
    // written once.
    let extra = b.bytes - a.bytes;
    assert!(extra < 200 * n as u64 + 200, "merging with itself added {extra} bytes for {n} pages");
    // The same holds for a 2000-page document.
    let long = testdata("long.pdf");
    let one = std::fs::metadata(&long).unwrap().len();
    let o = pdfrust_edit::merge(&[long.clone(), long.clone()], &tmp("long-twice.pdf"), &Progress::new()).unwrap();
    assert!(o.bytes < one * 13 / 10, "{} bytes from a {one} byte file", o.bytes);
}

#[test]
fn pages_are_deleted_inserted_and_turned() {
    let text = testdata("text.pdf");
    let long = testdata("long.pdf");
    let tdoc = Document::open(&text).unwrap();
    let ldoc = Document::open(&long).unwrap();
    let n = tdoc.page_count();
    assert!(n >= 3);

    let out = tmp("text-deleted.pdf");
    pdfrust_edit::delete(&text, &[0, 2], &out, &Progress::new()).unwrap();
    let kept: Vec<usize> = (0..n).filter(|p| *p != 0 && *p != 2).collect();
    assert_same_pages(&tdoc, &kept, &out);
    assert!(matches!(
        pdfrust_edit::delete(&text, &(0..n).collect::<Vec<_>>(), &tmp("none.pdf"), &Progress::new()),
        Err(pdfrust_edit::EditError::AllPagesDeleted)
    ));

    // Pages 2000 and 1 of long.pdf after the first page of text.pdf.
    let out = tmp("text-inserted.pdf");
    pdfrust_edit::insert(&text, 1, &long, &[1999, 0], &out, &Progress::new()).unwrap();
    let out_doc = Document::open(&out).unwrap();
    assert_eq!(out_doc.page_count(), n + 2);
    assert_eq!(page_print(&tdoc, 0), page_print(&out_doc, 0));
    assert_eq!(page_print(&ldoc, 1999), page_print(&out_doc, 1));
    assert_eq!(page_print(&ldoc, 0), page_print(&out_doc, 2));
    for p in 1..n {
        assert_eq!(page_print(&tdoc, p), page_print(&out_doc, p + 2));
    }
    // Inserting from the document itself (one input).
    let out = tmp("text-self-inserted.pdf");
    pdfrust_edit::insert(&text, n, &text, &[0], &out, &Progress::new()).unwrap();
    assert_same_pages(&tdoc, &(0..n).chain([0]).collect::<Vec<_>>(), &out);

    // Turning: sizes swap, /Rotate adds up, and turning back gives the
    // original pages exactly.
    let rotated = testdata("rotated.pdf");
    let rdoc = Document::open(&rotated).unwrap();
    let before = Doc::open(&rotated).unwrap();
    let m = before.page_count();
    let turned = tmp("rotated-turned.pdf");
    pdfrust_edit::rotate(&rotated, &(0..m).collect::<Vec<_>>(), 90, &turned, &Progress::new()).unwrap();
    let after = Doc::open(&turned).unwrap();
    for p in 0..m {
        let (w, h) = before.page_size(p).unwrap();
        assert_eq!(after.page_size(p).unwrap(), (h, w), "page {} size", p + 1);
        assert_eq!(after.page_rotation(p).unwrap(), (before.page_rotation(p).unwrap() + 90) % 360);
    }
    let back = tmp("rotated-back.pdf");
    pdfrust_edit::rotate(&turned, &(0..m).collect::<Vec<_>>(), 270, &back, &Progress::new()).unwrap();
    assert_same_pages(&rdoc, &(0..m).collect::<Vec<_>>(), &back);
    // Only the chosen pages turn.
    let one = tmp("text-one-turned.pdf");
    pdfrust_edit::rotate(&text, &[1], 180, &one, &Progress::new()).unwrap();
    let d = Doc::open(&one).unwrap();
    assert_eq!((d.page_rotation(0), d.page_rotation(1)), (Some(0), Some(180)));
    let one_doc = Document::open(&one).unwrap();
    assert_eq!(page_print(&tdoc, 0), page_print(&one_doc, 0));
    assert_ne!(page_print(&tdoc, 1).0, page_print(&one_doc, 1).0);
}

/// Files in `dir` whose name contains `part`.
fn leftovers(dir: &Path, part: &str) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.contains(part) && n.ends_with(".pdfrust-part"))
        .collect()
}

#[test]
fn the_output_can_replace_an_input() {
    let src = tmp("victim.pdf");
    std::fs::copy(testdata("text.pdf"), &src).unwrap();
    let n = Doc::open(&src).unwrap().page_count();
    // In place: written next to it, then put in its place.
    let o = pdfrust_edit::delete(&src, &[0], &src, &Progress::new()).unwrap();
    assert_eq!(o.files, vec![src.clone()]);
    assert_eq!(Doc::open(&src).unwrap().page_count(), n - 1);
    let merged = pdfrust_edit::merge(&[src.clone(), testdata("text.pdf")], &src, &Progress::new()).unwrap();
    assert_eq!(merged.pages, 2 * n - 1);
    assert_eq!(Doc::open(&src).unwrap().page_count(), 2 * n - 1);
    assert!(leftovers(src.parent().unwrap(), "victim.pdf").is_empty());
    // `write` is given the open documents: it cannot replace them.
    let doc = Doc::open(&src).unwrap();
    let r = pdfrust_edit::write(&[&doc], &[pdfrust_edit::OutPage { doc: 0, page: 0, rotate: None }], pdfrust_edit::CatalogFrom::Minimal, &src, &Progress::new());
    assert!(matches!(r, Err(pdfrust_edit::EditError::SameAsInput(_))), "{r:?}");
    drop(doc);
    // A file another program holds open without letting it be replaced
    // (no FILE_SHARE_DELETE): a clear error, and the file is as it was.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let before = std::fs::read(&src).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(1 /* FILE_SHARE_READ */).open(&src).unwrap();
        let r = pdfrust_edit::extract(&testdata("text.pdf"), &[0], &src, &Progress::new());
        assert!(matches!(&r, Err(pdfrust_edit::EditError::InUse(p)) if p == &src), "{r:?}");
        drop(held);
        assert_eq!(std::fs::read(&src).unwrap(), before);
        assert!(leftovers(src.parent().unwrap(), "victim.pdf").is_empty());
    }

    // A cancelled tool leaves nothing behind.
    let out = tmp("cancelled.pdf");
    let _ = std::fs::remove_file(&out);
    let p = Progress::new();
    p.cancel();
    let r = pdfrust_edit::extract(&testdata("long.pdf"), &[0, 1, 2], &out, &p);
    assert!(matches!(r, Err(pdfrust_edit::EditError::Cancelled)));
    assert!(!out.exists());
    assert!(leftovers(out.parent().unwrap(), "cancelled.pdf").is_empty());
}

// ------------------------------------------------------ generated documents

/// How the generated document is stored.
#[derive(Clone, Copy, PartialEq)]
enum Store {
    Plain,
    /// Dictionaries in an (unfiltered) object stream, a cross-reference stream.
    ObjectStream,
    /// RC4 40-bit, empty user password.
    Encrypted,
    /// RC4 40-bit with this user password (owner password "owner") and
    /// these permissions.
    Protected { user: &'static str, p: i32 },
}

/// A document with an inherited page tree (resources, media box, crop box,
/// rotation), a shared font and image, layers with one hidden by default,
/// links (explicit, named through the name tree, to each other page) and
/// an annotation with an appearance stream. Strings are written as `{{s:…}}`
/// so that they can be encrypted.
fn generated(store: Store) -> Vec<u8> {
    build(&generated_objects(), store)
}

fn generated_objects() -> Vec<(u32, &'static str, Option<Vec<u8>>)> {
    let content = |s: &str| s.as_bytes().to_vec();
    vec![
        (1, "<< /Type /Catalog /Pages 2 0 R /Names << /Dests 20 0 R >> /OCProperties << /OCGs [30 0 R 31 0 R] /D << /OFF [31 0 R] /Order [30 0 R 31 0 R] >> >> >>", None),
        (2, "<< /Type /Pages /Kids [3 0 R 10 0 R 12 0 R] /Count 4 /MediaBox [0 0 300 400] /Resources 5 0 R >>", None),
        (3, "<< /Type /Pages /Parent 2 0 R /Kids [4 0 R 6 0 R] /Count 2 /Rotate 90 /CropBox [10 10 290 390] >>", None),
        (4, "<< /Type /Page /Parent 3 0 R /Contents 7 0 R /Annots [40 0 R 41 0 R 42 0 R 43 0 R] >>", None),
        (5, "<< /Font << /F1 9 0 R >> /XObject << /Im1 13 0 R >> /Properties << /L1 30 0 R /L2 31 0 R >> >>", None),
        (6, "<< /Type /Page /Parent 3 0 R /Contents 8 0 R /MediaBox [0 0 200 250] /Resources << /Font << /F1 9 0 R >> /Properties << /L1 30 0 R /L2 31 0 R >> >> >>", None),
        (7, "<< >>", Some(content("q 1 0 0 rg 20 20 100 100 re f Q q 50 0 0 50 150 250 cm /Im1 Do Q BT /F1 24 Tf 30 200 Td (Page A) Tj ET"))),
        (8, "<< >>", Some(content("/OC /L1 BDC 0 0 1 rg 10 10 80 80 re f EMC /OC /L2 BDC 0 1 0 rg 100 100 80 80 re f EMC BT /F1 12 Tf 10 150 Td (B) Tj ET"))),
        (9, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", None),
        (10, "<< /Type /Page /Parent 2 0 R /Contents 11 0 R >>", None),
        (11, "<< >>", Some(content("0.5 g 30 30 240 340 re f q 100 0 0 100 100 100 cm /Im1 Do Q /OC /L2 BDC 1 0 0 rg 0 0 50 50 re f EMC"))),
        (12, "<< /Type /Page /Parent 2 0 R /Contents 14 0 R /Rotate 270 >>", None),
        (13, "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 >>", Some(vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0])),
        (14, "<< >>", Some(content("0 0 1 RG 4 w 20 20 m 280 380 l S BT /F1 18 Tf 40 300 Td (Page D) Tj ET"))),
        (20, "<< /Names [{{s:chapter}} 21 0 R] >>", None),
        (21, "[12 0 R /Fit]", None),
        (30, "<< /Type /OCG /Name {{s:Shown}} >>", None),
        (31, "<< /Type /OCG /Name {{s:Hidden}} >>", None),
        (40, "<< /Type /Annot /Subtype /Link /Rect [10 10 60 60] /Border [0 0 0] /Dest [10 0 R /XYZ 0 400 0] >>", None),
        (41, "<< /Type /Annot /Subtype /Link /Rect [70 10 120 60] /Border [0 0 0] /A << /S /GoTo /D {{s:chapter}} >> >>", None),
        (42, "<< /Type /Annot /Subtype /Link /Rect [130 10 180 60] /Border [0 0 0] /Dest [6 0 R /Fit] >>", None),
        (43, "<< /Type /Annot /Subtype /Square /Rect [200 300 260 360] /Contents {{s:A note}} /AP << /N 44 0 R >> >>", None),
        (44, "<< /Type /XObject /Subtype /Form /BBox [0 0 60 60] >>", Some(content("0 0 1 RG 3 w 5 5 50 50 re S"))),
    ]
}

const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6, 0xD0,
    0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];
const FILE_ID: [u8; 16] = *b"pdfrust-edit-id!";

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// The body with `{{s:…}}` replaced by strings (encrypted with `key`).
fn strings(body: &str, key: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find("{{s:") {
        out.extend_from_slice(rest[..i].as_bytes());
        let end = rest[i..].find("}}").unwrap() + i;
        let text = &rest[i + 4..end];
        match key {
            Some(k) => out.extend_from_slice(format!("<{}>", hex(&rc4(k, text.as_bytes()))).as_bytes()),
            None => out.extend_from_slice(format!("({text})").as_bytes()),
        }
        rest = &rest[end + 2..];
    }
    out.extend_from_slice(rest.as_bytes());
    out
}

fn build(objs: &[(u32, &str, Option<Vec<u8>>)], store: Store) -> Vec<u8> {
    build_with(objs, store, None)
}

fn pad(pw: &str) -> Vec<u8> {
    let mut p = pw.as_bytes().to_vec();
    p.truncate(32);
    let n = p.len();
    p.extend_from_slice(&PAD[..32 - n]);
    p
}

/// `info`: object number of the information dictionary.
fn build_with(objs: &[(u32, &str, Option<Vec<u8>>)], store: Store, info: Option<u32>) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let max = objs.iter().map(|o| o.0).max().unwrap();
    let mut offsets = vec![0usize; max as usize + 3];
    let (user, p) = match store {
        Store::Protected { user, p } => (user, p),
        _ => ("", -4),
    };
    // RC4 40-bit (V 1, R 2), owner password "owner".
    let (o_value, file_key) = {
        let ok = md5(&pad("owner"));
        let o = rc4(&ok[..5], &pad(user));
        let mut m = pad(user);
        m.extend_from_slice(&o);
        m.extend_from_slice(&p.to_le_bytes());
        m.extend_from_slice(&FILE_ID);
        (o, md5(&m)[..5].to_vec())
    };
    let object_key = |num: u32| -> Vec<u8> {
        let mut k = file_key.clone();
        k.extend_from_slice(&num.to_le_bytes()[..3]);
        k.extend_from_slice(&[0, 0]);
        md5(&k)[..10].to_vec()
    };
    let enc = matches!(store, Store::Encrypted | Store::Protected { .. });
    let mut packed: Vec<(u32, Vec<u8>)> = Vec::new();
    for (num, body, data) in objs {
        let key = enc.then(|| object_key(*num));
        let body = strings(body, key.as_deref());
        match data {
            None if store == Store::ObjectStream => packed.push((*num, body)),
            None => {
                offsets[*num as usize] = out.len();
                out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
                out.extend_from_slice(&body);
                out.extend_from_slice(b"\nendobj\n");
            }
            Some(d) => {
                let d = match &key {
                    Some(k) => rc4(k, d),
                    None => d.clone(),
                };
                offsets[*num as usize] = out.len();
                out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
                // "<< ... >>" plus /Length.
                out.extend_from_slice(&body[..body.len() - 2]);
                out.extend_from_slice(format!(" /Length {} >>\nstream\n", d.len()).as_bytes());
                out.extend_from_slice(&d);
                out.extend_from_slice(b"\nendstream\nendobj\n");
            }
        }
    }
    let encrypt = max + 1;
    if enc {
        offsets[encrypt as usize] = out.len();
        let u = rc4(&file_key, &PAD);
        out.extend_from_slice(
            format!("{encrypt} 0 obj\n<< /Filter /Standard /V 1 /R 2 /O <{}> /U <{}> /P {p} >>\nendobj\n", hex(&o_value), hex(&u))
                .as_bytes(),
        );
    }
    if store == Store::ObjectStream {
        let stm = max + 1;
        let xref = max + 2;
        let mut head = String::new();
        let mut data = Vec::new();
        for (num, body) in &packed {
            head.push_str(&format!("{num} {} ", data.len()));
            data.extend_from_slice(body);
            data.push(b'\n');
        }
        offsets[stm as usize] = out.len();
        out.extend_from_slice(
            format!("{stm} 0 obj\n<< /Type /ObjStm /N {} /First {} /Length {} >>\nstream\n", packed.len(), head.len(), head.len() + data.len())
                .as_bytes(),
        );
        out.extend_from_slice(head.as_bytes());
        out.extend_from_slice(&data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        // Cross-reference stream: type 1 byte, offset or stream 4, index 2.
        let mut rows = Vec::new();
        for n in 0..=xref {
            let packed_at = packed.iter().position(|p| p.0 == n);
            if n == xref {
                rows.push(1u8);
                rows.extend_from_slice(&(out.len() as u32).to_be_bytes());
                rows.extend_from_slice(&[0, 0]);
            } else if let Some(i) = packed_at {
                rows.push(2);
                rows.extend_from_slice(&stm.to_be_bytes());
                rows.extend_from_slice(&(i as u16).to_be_bytes());
            } else if offsets.get(n as usize).is_some_and(|&o| o > 0) {
                rows.push(1);
                rows.extend_from_slice(&(offsets[n as usize] as u32).to_be_bytes());
                rows.extend_from_slice(&[0, 0]);
            } else {
                rows.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]);
            }
        }
        let at = out.len();
        out.extend_from_slice(
            format!("{xref} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n", xref + 1, rows.len()).as_bytes(),
        );
        out.extend_from_slice(&rows);
        out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{at}\n%%EOF\n").as_bytes());
        return out;
    }
    let size = if enc { encrypt + 1 } else { max + 1 };
    let at = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f\r\n").as_bytes());
    for n in 1..size {
        let o = offsets[n as usize];
        if o == 0 {
            out.extend_from_slice(b"0000000000 65535 f\r\n");
        } else {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
    }
    let mut extra = if enc { format!(" /Encrypt {encrypt} 0 R /ID [<{}> <{}>]", hex(&FILE_ID), hex(&FILE_ID)) } else { String::new() };
    if let Some(i) = info {
        extra.push_str(&format!(" /Info {i} 0 R"));
    }
    out.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R{extra} >>\nstartxref\n{at}\n%%EOF\n").as_bytes());
    out
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: Vec<u8> = (0..=255).collect();
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|&b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect()
}

fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16,
        23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((input.len() as u64) * 8).to_le_bytes());
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk.chunks(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, v) in [a0, b0, c0, d0].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

#[test]
fn md5_and_rc4_of_the_test_helper_are_right() {
    assert_eq!(hex(&md5(b"")), "D41D8CD98F00B204E9800998ECF8427E");
    assert_eq!(hex(&md5(b"The quick brown fox jumps over the lazy dog")), "9E107D9D372BB6826BD81D3542A419D6");
    assert_eq!(hex(&rc4(b"Key", b"Plaintext")), "BBF316E8D940AF0AD3");
}

fn write_generated(name: &str, store: Store) -> PathBuf {
    let p = tmp(name);
    std::fs::write(&p, generated(store)).unwrap();
    p
}

/// The /Annots of output page `page`, resolved.
fn annots(path: &Path, page: usize) -> Vec<(Vec<u8>, Option<Object<'static>>)> {
    let data = std::fs::read(path).unwrap();
    let pdf = Box::leak(Box::new(hayro_syntax::Pdf::new(Arc::new(data)).unwrap()));
    let pages = pdf.pages();
    let Some(arr) = pages[page].raw().get::<Array<'_>>(b"Annots") else { return Vec::new() };
    arr.iter::<Dict<'_>>()
        .map(|d| {
            let sub = d.get::<hayro_syntax::object::Name<'_>>(b"Subtype").map(|n| n.to_vec()).unwrap_or_default();
            (sub, d.get::<Object<'_>>(b"Dest"))
        })
        .collect()
}

#[test]
fn generated_documents_keep_inherited_attributes_layers_and_links() {
    let plain = write_generated("gen-plain.pdf", Store::Plain);
    let doc = Document::open(&plain).unwrap();
    assert_eq!(doc.page_count(), 4);
    let all: Vec<usize> = (0..4).collect();
    let src = Doc::open(&plain).unwrap();
    assert!(!src.is_encrypted());
    // Inherited rotation, crop box and media box.
    assert_eq!(src.page_rotation(0), Some(90));
    assert_eq!(src.page_rotation(3), Some(270));
    // The pages draw what they should (inherited resources found): page A
    // a rectangle, the image and text; page B one of its two layers.
    assert!(page_print(&doc, 0).1 >= 3, "{:?}", page_print(&doc, 0));
    assert!(page_print(&doc, 1).1 >= 1);

    // Each page alone: same picture, size and rotation.
    for p in 0..4 {
        let out = tmp(&format!("gen-page-{p}.pdf"));
        pdfrust_edit::extract(&plain, &[p], &out, &Progress::new()).unwrap();
        assert_same_pages(&doc, &[p], &out);
        let d = Doc::open(&out).unwrap();
        assert_eq!(d.page_rotation(0), src.page_rotation(p));
        assert_eq!(d.page_size(0), src.page_size(p));
    }
    // Page A alone: its links all lead to pages that are gone, the square
    // (with its appearance) stays.
    let a_alone = tmp("gen-page-0.pdf");
    let kinds: Vec<Vec<u8>> = annots(&a_alone, 0).into_iter().map(|a| a.0).collect();
    assert_eq!(kinds, vec![b"Square".to_vec()]);

    // Pages A and D: the named link to D stays, written out as an explicit
    // destination to the new page D.
    let ad = tmp("gen-a-d.pdf");
    pdfrust_edit::extract(&plain, &[0, 3], &ad, &Progress::new()).unwrap();
    assert_same_pages(&doc, &[0, 3], &ad);
    let a = annots(&ad, 0);
    assert_eq!(a.len(), 2);
    let data = std::fs::read(&ad).unwrap();
    let pdf = hayro_syntax::Pdf::new(Arc::new(data)).unwrap();
    let page_d = pdf.pages()[1].raw().obj_id().unwrap();
    match &a[0].1 {
        Some(Object::Array(arr)) => match arr.raw_iter().next() {
            Some(MaybeRef::Ref(r)) => assert_eq!(hayro_syntax::object::ObjectIdentifier::from(r), page_d),
            other => panic!("destination starts with {other:?}"),
        },
        other => panic!("link destination {other:?}"),
    }

    // Everything, deleted, turned, merged with another document: the
    // hidden layer stays hidden (the pictures are the same).
    let out = tmp("gen-all.pdf");
    pdfrust_edit::extract(&plain, &all, &out, &Progress::new()).unwrap();
    assert_same_pages(&doc, &all, &out);
    assert_eq!(annots(&out, 0).len(), 4, "all links lead to kept pages");
    let out = tmp("gen-deleted.pdf");
    pdfrust_edit::delete(&plain, &[2], &out, &Progress::new()).unwrap();
    assert_same_pages(&doc, &[0, 1, 3], &out);
    let out = tmp("gen-merged.pdf");
    pdfrust_edit::merge(&[testdata("text.pdf"), plain.clone()], &out, &Progress::new()).unwrap();
    let t = Document::open(testdata("text.pdf")).unwrap();
    let m = Document::open(&out).unwrap();
    let tn = t.page_count();
    for p in 0..4 {
        assert_eq!(page_print(&doc, p), page_print(&m, tn + p), "merged page {}", tn + p + 1);
    }
    let out = tmp("gen-turned.pdf");
    pdfrust_edit::rotate(&plain, &all, 0, &out, &Progress::new()).unwrap();
    assert_same_pages(&doc, &all, &out);
}

#[test]
fn object_streams_and_encrypted_documents_are_copied() {
    let plain = write_generated("gen-plain-2.pdf", Store::Plain);
    let doc = Document::open(&plain).unwrap();
    let all: Vec<usize> = (0..4).collect();
    for (name, store) in [("gen-objstm.pdf", Store::ObjectStream), ("gen-encrypted.pdf", Store::Encrypted)] {
        let src = write_generated(name, store);
        let input = Document::open(&src).unwrap();
        // The generated input itself renders as the plain one.
        for p in 0..4 {
            assert_eq!(page_print(&doc, p), page_print(&input, p), "{name} page {}", p + 1);
        }
        assert_eq!(Doc::open(&src).unwrap().is_encrypted(), store == Store::Encrypted);
        let out = tmp(&format!("out-{name}"));
        let o = pdfrust_edit::extract(&src, &all, &out, &Progress::new()).unwrap();
        assert_eq!(o.decrypted, store == Store::Encrypted);
        assert!(!Doc::open(&out).unwrap().is_encrypted());
        assert_same_pages(&doc, &all, &out);
        assert_eq!(annots(&out, 0).len(), 4);
        // Strings are written decrypted (in the classic layout, as they are).
        let classic = Options { classic: true, ..Options::default() };
        let out = tmp(&format!("out-classic-{name}"));
        pdfrust_edit::extract_with(&src, &all, &out, &classic, &Progress::new()).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes.windows(8).any(|w| w == b"(A note)"), "{name}: annotation text");
        assert_same_pages(&doc, &all, &out);
    }
    // Two documents with layers in one: each keeps its hidden layer hidden.
    let other = tmp("gen-objstm.pdf");
    let out = tmp("gen-two-layered.pdf");
    pdfrust_edit::merge(&[plain.clone(), other.clone()], &out, &Progress::new()).unwrap();
    assert_same_pages(&doc, &[0, 1, 2, 3, 0, 1, 2, 3], &out);
    let out = tmp("gen-inserted-layered.pdf");
    pdfrust_edit::insert(&plain, 2, &other, &[1], &out, &Progress::new()).unwrap();
    assert_same_pages(&doc, &[0, 1, 1, 2, 3], &out);
}

// ------------------------------------------------ catalog and document data

/// A document with everything a catalog can carry: an outline (to pages A,
/// B with an item below it leading to D by name, C), form fields (one on A,
/// one with widgets on B and C, a signature on D), output intents, XMP
/// metadata, a structure tree, page labels (i, ii, A-1, A-2), named
/// destinations, an attached file (/AF and /EmbeddedFiles), viewer
/// preferences, language, an open action to C, an article thread with a
/// bead on A, /Perms and /DSS, a text annotation with its popup on A, and
/// an information dictionary with keys of its own. Page B has explicit
/// null /Resources and /MediaBox (inherited from the tree).
fn rich() -> Vec<u8> {
    let c = |s: &str| Some(s.as_bytes().to_vec());
    let xmp = "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF><rdf:Description xmp:ModifyDate='2020-01-01T00:00:00Z' pdf:Producer='Word'/></rdf:RDF></x:xmpmeta>";
    let objs: Vec<(u32, &str, Option<Vec<u8>>)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R /Outlines 50 0 R /AcroForm << /Fields [60 0 R 62 0 R 66 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 9 0 R >> >> /SigFlags 3 >> /OutputIntents [70 0 R] /Metadata 71 0 R /StructTreeRoot 80 0 R /MarkInfo << /Marked true >> /PageLabels << /Nums [0 << /S /r >> 2 << /S /D /P (A-) >>] >> /Names << /Dests 20 0 R /EmbeddedFiles << /Names [(invoice.xml) 73 0 R] >> >> /AF [73 0 R] /ViewerPreferences << /DisplayDocTitle true >> /Lang (hr-HR) /OpenAction [10 0 R /Fit] /Threads [90 0 R] /Perms << /DocMDP 65 0 R >> /DSS << /Certs [] >> >>", None),
        (2, "<< /Type /Pages /Kids [4 0 R 6 0 R 10 0 R 12 0 R] /Count 4 /MediaBox [0 0 595.2756 841.8898] /Resources 5 0 R >>", None),
        (4, "<< /Type /Page /Parent 2 0 R /Contents 7 0 R /Annots [61 0 R 45 0 R 46 0 R] /StructParents 0 /B [91 0 R] >>", None),
        (5, "<< /Font << /F1 9 0 R >> >>", None),
        (6, "<< /Type /Page /Parent 2 0 R /Contents 8 0 R /Annots [63 0 R] /Resources null /MediaBox null >>", None),
        (7, "<< >>", c("BT /F1 24 Tf 30 200 Td (Page A) Tj ET")),
        (8, "<< >>", c("BT /F1 24 Tf 30 200 Td (Page B) Tj ET")),
        (9, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", None),
        (10, "<< /Type /Page /Parent 2 0 R /Contents 11 0 R /Annots [64 0 R] >>", None),
        (11, "<< >>", c("BT /F1 24 Tf 30 200 Td (Page C) Tj ET")),
        (12, "<< /Type /Page /Parent 2 0 R /Contents 14 0 R /Annots [66 0 R] >>", None),
        (14, "<< >>", c("BT /F1 24 Tf 30 200 Td (Page D) Tj ET")),
        (20, "<< /Names [(chapter) 21 0 R (gone) 22 0 R] >>", None),
        (21, "[12 0 R /Fit]", None),
        (22, "[6 0 R /Fit]", None),
        (45, "<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /Contents (note) /P 4 0 R /Popup 46 0 R >>", None),
        (46, "<< /Type /Annot /Subtype /Popup /Rect [40 10 140 60] /Parent 45 0 R /P 4 0 R >>", None),
        (50, "<< /Type /Outlines /First 51 0 R /Last 54 0 R /Count 4 >>", None),
        (51, "<< /Title (A) /Parent 50 0 R /Next 52 0 R /Dest [4 0 R /Fit] >>", None),
        (52, "<< /Title (B) /Parent 50 0 R /Prev 51 0 R /Next 54 0 R /Dest [6 0 R /XYZ 0 800 0] /First 53 0 R /Last 53 0 R /Count 1 >>", None),
        (53, "<< /Title (B.1 to D) /Parent 52 0 R /A << /S /GoTo /D (chapter) >> >>", None),
        (54, "<< /Title (C) /Parent 50 0 R /Prev 52 0 R /Dest [10 0 R /Fit] >>", None),
        (60, "<< /FT /Tx /T (name) /V (Ana) /Kids [61 0 R] >>", None),
        (61, "<< /Type /Annot /Subtype /Widget /Rect [100 700 300 720] /Parent 60 0 R /P 4 0 R >>", None),
        (62, "<< /FT /Tx /T (city) /Kids [63 0 R 64 0 R] >>", None),
        (63, "<< /Type /Annot /Subtype /Widget /Rect [100 700 300 720] /Parent 62 0 R /P 6 0 R >>", None),
        (64, "<< /Type /Annot /Subtype /Widget /Rect [100 700 300 720] /Parent 62 0 R /P 10 0 R >>", None),
        (65, "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /Contents <00> /ByteRange [0 0 0 0] >>", None),
        (66, "<< /Type /Annot /Subtype /Widget /FT /Sig /T (sig) /V 65 0 R /Rect [0 0 0 0] /P 12 0 R >>", None),
        (70, "<< /Type /OutputIntent /S /GTS_PDFX /OutputConditionIdentifier (FOGRA39) >>", None),
        (71, "<< /Type /Metadata /Subtype /XML >>", c(xmp)),
        (72, "<< /Type /EmbeddedFile >>", c("<Invoice/>")),
        (73, "<< /Type /Filespec /F (invoice.xml) /UF (invoice.xml) /AFRelationship /Data /EF << /F 72 0 R >> >>", None),
        (80, "<< /Type /StructTreeRoot /K 81 0 R /ParentTree << /Nums [0 [81 0 R]] >> >>", None),
        (81, "<< /Type /StructElem /S /P /P 80 0 R /Pg 4 0 R /K 0 >>", None),
        (90, "<< /Type /Thread /F 91 0 R >>", None),
        (91, "<< /Type /Bead /T 90 0 R /N 91 0 R /V 91 0 R /P 4 0 R /R [0 0 100 100] >>", None),
        (95, "<< /Title (Rich) /Producer (Word) /ModDate (D:20200101000000Z) /Trapped /True /GTS_PDFXVersion (PDF/X-4) /Custom (kept) >>", None),
    ];
    build_with(&objs, Store::Plain, Some(95))
}

/// An output file, parsed (kept for the rest of the test run).
fn load(path: &Path) -> &'static hayro_syntax::Pdf {
    let data = std::fs::read(path).unwrap();
    Box::leak(Box::new(hayro_syntax::Pdf::new(Arc::new(data)).unwrap()))
}

fn catalog(pdf: &'static hayro_syntax::Pdf) -> Dict<'static> {
    pdf.xref().get::<Dict<'_>>(pdf.xref().root_id()).unwrap()
}

/// Output page index of the page a destination array leads to.
fn dest_page(pdf: &'static hayro_syntax::Pdf, dest: &Array<'static>) -> Option<usize> {
    let id = hayro_syntax::object::ObjectIdentifier::from(dest.raw_iter().next()?.as_obj_ref()?);
    pdf.pages().iter().position(|p| p.raw().obj_id() == Some(id))
}

/// The outline: (depth, title, page) of every item.
fn outline(pdf: &'static hayro_syntax::Pdf) -> Vec<(usize, String, Option<usize>)> {
    fn walk(pdf: &'static hayro_syntax::Pdf, first: Option<Dict<'static>>, depth: usize, out: &mut Vec<(usize, String, Option<usize>)>) {
        let mut cur = first;
        while let Some(item) = cur {
            let title = item.get::<hayro_syntax::object::String<'_>>(b"Title").map(|s| String::from_utf8_lossy(s.as_bytes()).into_owned()).unwrap_or_default();
            let page = item.get::<Array<'_>>(b"Dest").and_then(|d| dest_page(pdf, &d));
            out.push((depth, title, page));
            walk(pdf, item.get::<Dict<'_>>(b"First"), depth + 1, out);
            cur = item.get::<Dict<'_>>(b"Next");
        }
    }
    let mut out = Vec::new();
    let first = catalog(pdf).get::<Dict<'_>>(b"Outlines").and_then(|o| o.get::<Dict<'_>>(b"First"));
    walk(pdf, first, 0, &mut out);
    out
}

fn field_names(pdf: &'static hayro_syntax::Pdf) -> Vec<String> {
    catalog(pdf)
        .get::<Dict<'_>>(b"AcroForm")
        .and_then(|f| f.get::<Array<'_>>(b"Fields"))
        .map(|a| {
            a.iter::<Dict<'_>>()
                .map(|d| d.get::<hayro_syntax::object::String<'_>>(b"T").map(|s| String::from_utf8_lossy(s.as_bytes()).into_owned()).unwrap_or_default())
                .collect()
        })
        .unwrap_or_default()
}

/// The /PageLabels /Nums of the output, as (index, style, prefix, start).
fn labels(pdf: &'static hayro_syntax::Pdf) -> Vec<(i64, String, String, i64)> {
    let Some(nums) = catalog(pdf).get::<Dict<'_>>(b"PageLabels").and_then(|l| l.get::<Array<'_>>(b"Nums")) else { return Vec::new() };
    let items: Vec<Object<'_>> = nums.iter::<Object<'_>>().collect();
    items
        .chunks(2)
        .map(|c| {
            let Object::Number(i) = &c[0] else { panic!() };
            let Object::Dict(d) = &c[1] else { panic!() };
            let s = d.get::<hayro_syntax::object::Name<'_>>(b"S").map(|n| String::from_utf8_lossy(&n).into_owned()).unwrap_or_default();
            let p = d.get::<hayro_syntax::object::String<'_>>(b"P").map(|n| String::from_utf8_lossy(n.as_bytes()).into_owned()).unwrap_or_default();
            let st = d.get::<Object<'_>>(b"St").and_then(|o| o.into_number()).map_or(1, |n| n.as_i64());
            (i.as_i64(), s, p, st)
        })
        .collect()
}

fn info(pdf: &'static hayro_syntax::Pdf) -> Dict<'static> {
    pdf.xref().get::<Dict<'_>>(pdf.xref().info_id().unwrap()).unwrap()
}

fn text(d: &Dict<'static>, key: &[u8]) -> Option<String> {
    d.get::<hayro_syntax::object::String<'_>>(key).map(|s| String::from_utf8_lossy(s.as_bytes()).into_owned())
}

#[test]
fn turning_pages_keeps_everything_but_the_signatures() {
    let src = tmp("rich.pdf");
    std::fs::write(&src, rich()).unwrap();
    let d = Doc::open(&src).unwrap();
    assert!(d.is_signed() && !d.is_restricted());
    assert_eq!(pdfrust_edit::inspect(&[src.clone()], &Options::default()).unwrap(), pdfrust_edit::Notices { encrypted: false, signed: true, restricted: false });
    drop(d);
    let out = tmp("rich-turned.pdf");
    let o = pdfrust_edit::rotate(&src, &[1], 90, &out, &Progress::new()).unwrap();
    assert!(o.signatures_removed);
    let pdf = load(&out);
    let cat = catalog(pdf);
    for key in [&b"OutputIntents"[..], b"Metadata", b"StructTreeRoot", b"MarkInfo", b"PageLabels", b"Names", b"AF", b"ViewerPreferences", b"Lang", b"OpenAction", b"Threads", b"Outlines", b"AcroForm"] {
        assert!(cat.contains_key(key), "{}", String::from_utf8_lossy(key));
    }
    // A signature does not survive the rewrite: nothing claims one.
    assert!(!cat.contains_key(b"Perms") && !cat.contains_key(b"DSS"));
    let form = cat.get::<Dict<'_>>(b"AcroForm").unwrap();
    assert!(!form.contains_key(b"SigFlags"));
    let sig = form.get::<Array<'_>>(b"Fields").unwrap().iter::<Dict<'_>>().find(|f| text(f, b"T").as_deref() == Some("sig")).unwrap();
    assert!(!sig.contains_key(b"V"));
    assert_eq!(field_names(pdf), ["name", "city", "sig"]);
    // Beads stay on their page; the structure on its pages.
    assert!(pdf.pages()[0].raw().contains_key(b"B"));
    assert!(pdf.pages()[0].raw().contains_key(b"StructParents"));
    // Every key of the information dictionary; producer and date as in the
    // XMP metadata.
    let i = info(pdf);
    assert_eq!(text(&i, b"GTS_PDFXVersion").as_deref(), Some("PDF/X-4"));
    assert_eq!(text(&i, b"Custom").as_deref(), Some("kept"));
    assert_eq!(text(&i, b"Title").as_deref(), Some("Rich"));
    assert_eq!(i.get::<hayro_syntax::object::Name<'_>>(b"Trapped").as_deref(), Some(b"True".as_slice()));
    assert_eq!(text(&i, b"Producer").as_deref(), Some("Velor"));
    let mod_date = text(&i, b"ModDate").unwrap();
    let xmp = cat.get::<hayro_syntax::object::Stream<'_>>(b"Metadata").unwrap().decoded().unwrap().into_owned();
    let xmp = String::from_utf8(xmp).unwrap();
    assert!(xmp.contains("pdf:Producer='Velor'"), "{xmp}");
    let iso = format!("{}-{}-{}T{}:{}:{}Z", &mod_date[2..6], &mod_date[6..8], &mod_date[8..10], &mod_date[10..12], &mod_date[12..14], &mod_date[14..16]);
    assert!(xmp.contains(&format!("xmp:ModifyDate='{iso}'")), "{xmp} / {mod_date}");
    // The page with null attributes got the inherited ones, numbers as
    // they were written.
    let b = pdf.pages()[1].raw();
    assert!(b.get::<Dict<'_>>(b"Resources").unwrap().contains_key(b"Font"));
    let mb: Vec<String> = b.get::<Array<'_>>(b"MediaBox").unwrap().iter::<Object<'_>>().map(|o| o.to_string()).collect();
    assert_eq!(mb, ["0", "0", "595.2756", "841.8898"]);
    // Labels and outline as they were.
    assert_eq!(labels(pdf), [(0, "r".into(), "".into(), 1), (2, "D".into(), "A-".into(), 1)]);
    assert_eq!(
        outline(pdf),
        [(0, "A".into(), Some(0)), (0, "B".into(), Some(1)), (1, "B.1 to D".into(), Some(3)), (0, "C".into(), Some(2))]
    );
}

#[test]
fn removing_pages_prunes_what_led_to_them() {
    let src = tmp("rich-2.pdf");
    std::fs::write(&src, rich()).unwrap();
    // Without page B (index 1).
    let out = tmp("rich-deleted.pdf");
    pdfrust_edit::delete(&src, &[1], &out, &Progress::new()).unwrap();
    let pdf = load(&out);
    let cat = catalog(pdf);
    // B's item stays (an item below it still leads somewhere), without a
    // destination.
    assert_eq!(
        outline(pdf),
        [(0, "A".into(), Some(0)), (0, "B".into(), None), (1, "B.1 to D".into(), Some(2)), (0, "C".into(), Some(1))]
    );
    // Labels renumbered: i, A-1, A-2.
    assert_eq!(labels(pdf), [(0, "r".into(), "".into(), 1), (1, "D".into(), "A-".into(), 1)]);
    // The city field keeps its widget on C only.
    assert_eq!(field_names(pdf), ["name", "city", "sig"]);
    let city = cat.get::<Dict<'_>>(b"AcroForm").unwrap().get::<Array<'_>>(b"Fields").unwrap().iter::<Dict<'_>>().nth(1).unwrap();
    assert_eq!(city.get::<Array<'_>>(b"Kids").unwrap().iter::<Dict<'_>>().count(), 1);
    let form = cat.get::<Dict<'_>>(b"AcroForm").unwrap();
    assert!(form.contains_key(b"DA") && form.get::<Dict<'_>>(b"DR").is_some());
    // Structure of other pages: gone, with the pages' keys into it.
    assert!(!cat.contains_key(b"StructTreeRoot") && !cat.contains_key(b"MarkInfo"));
    assert!(pdf.pages().iter().all(|p| !p.raw().contains_key(b"StructParents")));
    // Threads no longer hold.
    assert!(!cat.contains_key(b"Threads") && pdf.pages().iter().all(|p| !p.raw().contains_key(b"B")));
    // What still holds stays.
    for key in [&b"OutputIntents"[..], b"Metadata", b"AF", b"ViewerPreferences", b"Lang", b"OpenAction"] {
        assert!(cat.contains_key(key), "{}", String::from_utf8_lossy(key));
    }
    let names = cat.get::<Dict<'_>>(b"Names").unwrap();
    assert!(names.contains_key(b"EmbeddedFiles"));
    // Only the destination of a kept page.
    let dests: Vec<String> = names.get::<Dict<'_>>(b"Dests").unwrap().get::<Array<'_>>(b"Names").unwrap().iter::<Object<'_>>().filter_map(|o| o.into_string()).map(|s| String::from_utf8_lossy(s.as_bytes()).into_owned()).collect();
    assert_eq!(dests, ["chapter"]);
    let oa = cat.get::<Array<'_>>(b"OpenAction").unwrap();
    assert_eq!(dest_page(pdf, &oa), Some(1));
    assert_eq!(text(&info(pdf), b"Custom").as_deref(), Some("kept"));

    // Page A alone: no form field, outline item or open action of the
    // others; its page label.
    let out = tmp("rich-a.pdf");
    pdfrust_edit::extract(&src, &[0], &out, &Progress::new()).unwrap();
    let pdf = load(&out);
    let cat = catalog(pdf);
    assert_eq!(outline(pdf), [(0, "A".into(), Some(0))]);
    assert_eq!(field_names(pdf), ["name"]);
    assert!(!cat.contains_key(b"OpenAction"));
    assert_eq!(labels(pdf), [(0, "r".into(), "".into(), 1)]);
    assert!(cat.contains_key(b"OutputIntents") && cat.contains_key(b"AF"));
    // D then A: A-2, then i.
    let out = tmp("rich-d-a.pdf");
    pdfrust_edit::extract(&src, &[3, 0], &out, &Progress::new()).unwrap();
    assert_eq!(labels(load(&out)), [(0, "D".into(), "A-".into(), 2), (1, "r".into(), "".into(), 1)]);
}

#[test]
fn merged_files_keep_their_outlines_fields_and_names() {
    let a = tmp("rich-merge-a.pdf");
    let b = tmp("rich-merge-b.pdf");
    std::fs::write(&a, rich()).unwrap();
    std::fs::write(&b, rich()).unwrap();
    let out = tmp("rich-merged.pdf");
    let o = pdfrust_edit::merge(&[a.clone(), b.clone()], &out, &Progress::new()).unwrap();
    assert!(o.signatures_removed);
    let pdf = load(&out);
    let cat = catalog(pdf);
    // One item per file, over its own outline (leading into its own pages).
    let ol = outline(pdf);
    assert_eq!(ol.iter().filter(|i| i.0 == 0).map(|i| (i.1.clone(), i.2)).collect::<Vec<_>>(), [("Rich".to_string(), Some(0)), ("Rich".to_string(), Some(4))]);
    assert!(ol.contains(&(2, "B.1 to D".into(), Some(7))), "{ol:?}");
    assert_eq!(ol.len(), 2 + 2 * 4);
    // Fields of both, the second file's renamed.
    assert_eq!(field_names(pdf), ["name", "city", "sig", "name (2)", "city (2)", "sig (2)"]);
    // Attached files of both, names made unique.
    let ef: Vec<String> = cat.get::<Dict<'_>>(b"Names").unwrap().get::<Dict<'_>>(b"EmbeddedFiles").unwrap().get::<Array<'_>>(b"Names").unwrap().iter::<Object<'_>>().filter_map(|o| o.into_string()).map(|s| String::from_utf8_lossy(s.as_bytes()).into_owned()).collect();
    assert_eq!(ef, ["invoice.xml", "invoice.xml (2)"]);
    // Labels: each file's own.
    assert_eq!(labels(pdf), [(0, "r".into(), "".into(), 1), (2, "D".into(), "A-".into(), 1), (4, "r".into(), "".into(), 1), (6, "D".into(), "A-".into(), 1)]);
    // The first file's catalog-level items; no structure of two files.
    assert!(cat.contains_key(b"OutputIntents") && cat.contains_key(b"Metadata") && cat.contains_key(b"Lang"));
    assert!(!cat.contains_key(b"StructTreeRoot"));
    // The same font and content of both files is written once.
    let font = |p: usize| pdf.pages()[p].raw().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"Font").unwrap().get_ref(b"F1").unwrap();
    assert_eq!(font(0), font(4));
    let one = pdfrust_edit::extract(&a, &[0, 1, 2, 3], &tmp("rich-once.pdf"), &Progress::new()).unwrap();
    assert!(o.bytes < one.bytes * 2, "{} bytes merged, {} once", o.bytes, one.bytes);
}

#[test]
fn copies_of_a_page_have_annotations_of_their_own() {
    let src = tmp("rich-3.pdf");
    std::fs::write(&src, rich()).unwrap();
    let out = tmp("rich-twice.pdf");
    pdfrust_edit::extract(&src, &[0, 0], &out, &Progress::new()).unwrap();
    let pdf = load(&out);
    let pages = pdf.pages();
    let ids: Vec<_> = (0..2).map(|i| pages[i].raw().obj_id().unwrap()).collect();
    let annots = |i: usize| -> Vec<Dict<'static>> { pages[i].raw().get::<Array<'_>>(b"Annots").unwrap().iter::<Dict<'_>>().collect() };
    for i in 0..2 {
        let a = annots(i);
        assert_eq!(a.len(), 3);
        // The note and its popup belong to this copy.
        let note = a.iter().find(|d| d.get::<hayro_syntax::object::Name<'_>>(b"Subtype").as_deref() == Some(b"Text".as_slice())).unwrap();
        assert_eq!(hayro_syntax::object::ObjectIdentifier::from(note.get_ref(b"P").unwrap()), ids[i], "copy {i}");
        let popup = note.get_ref(b"Popup").unwrap();
        let own: Vec<_> = pages[i].raw().get::<Array<'_>>(b"Annots").unwrap().raw_iter().filter_map(|r| r.as_obj_ref()).collect();
        assert!(own.contains(&popup), "copy {i}: popup on its page");
    }
    assert_ne!(annots(0)[0].obj_id(), annots(1)[0].obj_id());
    // Both widgets of the copied field belong to it.
    let name = catalog(pdf).get::<Dict<'_>>(b"AcroForm").unwrap().get::<Array<'_>>(b"Fields").unwrap().iter::<Dict<'_>>().next().unwrap();
    assert_eq!(name.get::<Array<'_>>(b"Kids").unwrap().iter::<Dict<'_>>().count(), 2);
}

#[test]
fn layers_of_merged_files_keep_their_groups_and_states() {
    let objs: Vec<(u32, &str, Option<Vec<u8>>)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [30 0 R 31 0 R] /D << /Name (Default) /OFF [31 0 R] /Order [30 0 R 31 0 R] /RBGroups [[30 0 R 31 0 R]] /Locked [30 0 R] /AS [<< /Event /View /Category [/View] /OCGs [30 0 R] >>] >> /Configs [<< /Name (Other) /OFF [30 0 R] >>] >> >>", None),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] >>", None),
        (3, "<< /Type /Page /Parent 2 0 R /Resources << /Properties << /L1 30 0 R >> >> /Contents 4 0 R >>", None),
        (4, "<< >>", Some(b"/OC /L1 BDC 0 0 1 rg 10 10 80 80 re f EMC".to_vec())),
        (30, "<< /Type /OCG /Name (One) >>", None),
        (31, "<< /Type /OCG /Name (Two) >>", None),
    ];
    let src = tmp("layers.pdf");
    std::fs::write(&src, build(&objs, Store::Plain)).unwrap();
    let out = tmp("layers-merged.pdf");
    pdfrust_edit::merge(&[src.clone(), testdata("text.pdf")], &out, &Progress::new()).unwrap();
    let oc = catalog(load(&out)).get::<Dict<'_>>(b"OCProperties").unwrap();
    let d = oc.get::<Dict<'_>>(b"D").unwrap();
    for key in [&b"RBGroups"[..], b"Locked", b"AS", b"Order", b"OFF"] {
        assert!(d.get::<Array<'_>>(key).is_some_and(|a| a.iter::<Object<'_>>().count() > 0), "{}", String::from_utf8_lossy(key));
    }
    assert_eq!(text(&d, b"Name").as_deref(), Some("Default"));
    assert_eq!(oc.get::<Array<'_>>(b"Configs").unwrap().iter::<Dict<'_>>().count(), 1);
}

#[test]
fn passwords_and_permissions() {
    let all: Vec<usize> = (0..4).collect();
    // A user password: refused without it, written (unencrypted) with it or
    // with the owner password.
    let locked = tmp("gen-user-password.pdf");
    std::fs::write(&locked, build(&generated_objects(), Store::Protected { user: "user", p: -4 })).unwrap();
    assert!(matches!(Doc::open(&locked), Err(pdfrust_edit::EditError::Password(_))));
    assert!(matches!(Doc::open_with(&locked, Some("wrong")), Err(pdfrust_edit::EditError::Password(_))));
    let plain = write_generated("gen-plain-3.pdf", Store::Plain);
    let doc = Document::open(&plain).unwrap();
    for pw in ["user", "owner"] {
        let opts = Options { password: Some(pw.into()), ..Options::default() };
        let out = tmp(&format!("gen-unlocked-{pw}.pdf"));
        let o = pdfrust_edit::extract_with(&locked, &all, &out, &opts, &Progress::new()).unwrap();
        assert!(o.decrypted);
        assert_same_pages(&doc, &all, &out);
        assert!(!Doc::open(&out).unwrap().is_encrypted());
    }
    // Permissions without modify / assemble: refused unless the owner
    // password is given (with an empty user password and with another).
    let no_assembly = -4 & !(1 << 3);
    for (name, user) in [("gen-restricted.pdf", ""), ("gen-restricted-user.pdf", "user")] {
        let src = tmp(name);
        std::fs::write(&src, build(&generated_objects(), Store::Protected { user, p: no_assembly })).unwrap();
        let user_opts = Options { password: (!user.is_empty()).then(|| user.to_string()), ..Options::default() };
        let n = pdfrust_edit::inspect(&[src.clone()], &user_opts).unwrap();
        assert!(n.restricted && n.encrypted && n.any(), "{name}");
        let out = tmp(&format!("out-{name}"));
        let r = pdfrust_edit::extract_with(&src, &[0], &out, &user_opts, &Progress::new());
        assert!(matches!(r, Err(pdfrust_edit::EditError::Restricted(_))), "{name}: {r:?}");
        let r = pdfrust_edit::merge_with(&[plain.clone(), src.clone()], &out, &user_opts, &Progress::new());
        assert!(matches!(r, Err(pdfrust_edit::EditError::Restricted(_))), "{name}: {r:?}");
        let owner = Options { password: Some("owner".into()), ..Options::default() };
        assert!(!pdfrust_edit::inspect(&[src.clone()], &owner).unwrap().restricted, "{name}");
        pdfrust_edit::extract_with(&src, &all, &out, &owner, &Progress::new()).unwrap();
        assert_same_pages(&doc, &all, &out);
    }
}

#[test]
fn deeply_nested_objects_do_not_overflow_the_stack() {
    let deep = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Deep {}1{} >>", "[".repeat(500), "]".repeat(500));
    let deep_dict = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Deep {}1{} >>", "<< /A ".repeat(500), " >>".repeat(500));
    let objs: Vec<(u32, &str, Option<Vec<u8>>)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>", None),
        (2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>", None),
        (3, &deep, None),
        (4, &deep_dict, None),
    ];
    let src = tmp("deep.pdf");
    std::fs::write(&src, build(&objs, Store::Plain)).unwrap();
    let out = tmp("deep-out.pdf");
    // On a small stack, where unbounded recursion would abort the process.
    let (s, o) = (src.clone(), out.clone());
    let r = std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(move || pdfrust_edit::extract(&s, &[0, 1], &o, &Progress::new()).map(|o| o.pages))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(r.unwrap(), 2);
    assert_eq!(Doc::open(&out).unwrap().page_count(), 2);
}

#[test]
fn the_output_is_compact_unless_asked_for_the_classic_layout() {
    let src = testdata("text.pdf");
    let doc = Document::open(&src).unwrap();
    let all: Vec<usize> = (0..doc.page_count()).collect();
    let packed = tmp("text-packed.pdf");
    let classic = tmp("text-classic.pdf");
    let a = pdfrust_edit::extract(&src, &all, &packed, &Progress::new()).unwrap();
    let b = pdfrust_edit::extract_with(&src, &all, &classic, &Options { classic: true, ..Options::default() }, &Progress::new()).unwrap();
    let has = |p: &Path, s: &[u8]| std::fs::read(p).unwrap().windows(s.len()).any(|w| w == s);
    assert!(has(&packed, b"/Type /ObjStm") && has(&packed, b"/Type /XRef"));
    assert!(!has(&classic, b"/ObjStm") && has(&classic, b"\nxref\n0 "));
    assert!(a.bytes < b.bytes, "{} packed, {} classic", a.bytes, b.bytes);
    assert_same_pages(&doc, &all, &packed);
    assert_same_pages(&doc, &all, &classic);
}

#[test]
fn documents_can_move_to_other_threads() {
    fn send<T: Send>() {}
    send::<Doc>();
}
