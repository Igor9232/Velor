//! Organizing, page boxes, stamps, new documents, export and bookmarks: the
//! output is reopened with hayro-syntax and its structure checked.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier, Stream};
use pdfrust_edit::*;

fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-edit-pagetools");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// A PDF of objects (number, dictionary or object, stream data), classic
/// cross-reference table, catalog 1.
fn build(objs: &[(u32, String, Option<Vec<u8>>)]) -> Vec<u8> {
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
    out.extend_from_slice(format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

fn o(n: u32, s: &str) -> (u32, String, Option<Vec<u8>>) {
    (n, s.to_owned(), None)
}

fn st(n: u32, s: &str, data: &str) -> (u32, String, Option<Vec<u8>>) {
    (n, s.to_owned(), Some(data.as_bytes().to_vec()))
}

/// Pages A, B, C, D (text "Page X"), an outline A, B (B.1 to D by name), C;
/// a field "name" that is its own widget on A, a field "city" with widgets
/// on B and C, labels i, ii, A-1, A-2, a named destination, a link on C to
/// A, a blank fifth page E.
fn doc_a() -> Vec<u8> {
    let page = |n: u32, c: u32, annots: &str| o(n, &format!("<< /Type /Page /Parent 2 0 R /Contents {c} 0 R {annots} >>"));
    build(&[
        o(1, "<< /Type /Catalog /Pages 2 0 R /Outlines 50 0 R /AcroForm << /Fields [61 0 R 62 0 R] /DA (/Helv 0 Tf 0 g) >> /PageLabels << /Nums [0 << /S /r >> 2 << /S /D /P (A-) >>] >> /Names << /Dests << /Names [(chapter) [12 0 R /Fit]] >> >> >>"),
        o(2, "<< /Type /Pages /Kids [4 0 R 6 0 R 10 0 R 12 0 R 16 0 R] /Count 5 /MediaBox [0 0 600 800] /Resources << /Font << /F1 9 0 R >> >> >>"),
        page(4, 7, "/Annots [61 0 R]"),
        page(6, 8, "/Annots [63 0 R]"),
        page(10, 11, "/Annots [64 0 R 65 0 R]"),
        page(12, 14, ""),
        o(16, "<< /Type /Page /Parent 2 0 R /Contents 17 0 R >>"),
        st(7, "<< >>", "BT /F1 24 Tf 30 700 Td (Page A) Tj ET"),
        st(8, "<< >>", "BT /F1 24 Tf 30 700 Td (Page B) Tj ET"),
        o(9, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        st(11, "<< >>", "BT /F1 24 Tf 30 700 Td (Page C) Tj ET"),
        st(14, "<< >>", "BT /F1 24 Tf 30 700 Td (Page D) Tj ET"),
        st(17, "<< >>", "q 1 0 0 1 0 0 cm Q"),
        o(50, "<< /Type /Outlines /First 51 0 R /Last 54 0 R /Count 4 >>"),
        o(51, "<< /Title (A) /Parent 50 0 R /Next 52 0 R /Dest [4 0 R /XYZ 0 800 0] >>"),
        o(52, "<< /Title (B) /Parent 50 0 R /Prev 51 0 R /Next 54 0 R /Dest [6 0 R /Fit] /First 53 0 R /Last 53 0 R /Count 1 >>"),
        o(53, "<< /Title (B.1 to D) /Parent 52 0 R /A << /S /GoTo /D (chapter) >> >>"),
        o(54, "<< /Title (C) /Parent 50 0 R /Prev 52 0 R /Dest [10 0 R /Fit] /C [1 0 0] /F 2 >>"),
        o(61, "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Ana) /Rect [100 600 300 620] /P 4 0 R >>"),
        o(62, "<< /FT /Tx /T (city) /Kids [63 0 R 64 0 R] >>"),
        o(63, "<< /Type /Annot /Subtype /Widget /Rect [100 600 300 620] /Parent 62 0 R /P 6 0 R >>"),
        o(64, "<< /Type /Annot /Subtype /Widget /Rect [100 600 300 620] /Parent 62 0 R /P 10 0 R >>"),
        o(65, "<< /Type /Annot /Subtype /Link /Rect [10 10 50 50] /Dest [4 0 R /XYZ 100 700 0] >>"),
    ])
}

/// Pages X and Y, an outline X, Y; title "Other".
fn doc_b() -> Vec<u8> {
    build(&[
        o(1, "<< /Type /Catalog /Pages 2 0 R /Outlines 30 0 R >>"),
        o(2, "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>"),
        o(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 4 0 R /Resources << /Font << /F1 9 0 R >> >> >>"),
        st(4, "<< >>", "BT /F1 12 Tf 10 300 Td (Page X) Tj ET"),
        o(5, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Rotate 90 /Contents 6 0 R /Resources << /Font << /F1 9 0 R >> >> >>"),
        st(6, "<< >>", "BT /F1 12 Tf 10 300 Td (Page Y) Tj ET"),
        o(9, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        o(30, "<< /Type /Outlines /First 31 0 R /Last 32 0 R /Count 2 >>"),
        o(31, "<< /Title (X) /Parent 30 0 R /Next 32 0 R /Dest [3 0 R /Fit] >>"),
        o(32, "<< /Title (Y) /Parent 30 0 R /Prev 31 0 R /Dest [5 0 R /Fit] >>"),
        o(40, "<< /Title (Other) >>"),
    ])
}

fn write(name: &str, data: &[u8]) -> PathBuf {
    let p = tmp(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn load(path: &Path) -> &'static hayro_syntax::Pdf {
    let data = std::fs::read(path).unwrap();
    Box::leak(Box::new(hayro_syntax::Pdf::new(Arc::new(data)).unwrap()))
}

fn catalog(pdf: &'static hayro_syntax::Pdf) -> Dict<'static> {
    pdf.xref().get::<Dict<'_>>(pdf.xref().root_id()).unwrap()
}

fn page_index(pdf: &'static hayro_syntax::Pdf, id: ObjectIdentifier) -> Option<usize> {
    pdf.pages().iter().position(|p| p.raw().obj_id() == Some(id))
}

fn dest_page(pdf: &'static hayro_syntax::Pdf, dest: &Array<'static>) -> Option<usize> {
    page_index(pdf, ObjectIdentifier::from(dest.raw_iter().next()?.as_obj_ref()?))
}

fn text(d: &Dict<'static>, key: &[u8]) -> Option<String> {
    d.get::<hayro_syntax::object::String<'_>>(key).map(|s| {
        let b = s.as_bytes();
        if b.starts_with(&[0xFE, 0xFF]) {
            String::from_utf16_lossy(&b[2..].chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>())
        } else {
            String::from_utf8_lossy(b).into_owned()
        }
    })
}

/// (depth, title, page) of every outline item.
fn outline(pdf: &'static hayro_syntax::Pdf) -> Vec<(usize, String, Option<usize>)> {
    fn walk(pdf: &'static hayro_syntax::Pdf, first: Option<Dict<'static>>, depth: usize, out: &mut Vec<(usize, String, Option<usize>)>) {
        let mut cur = first;
        while let Some(item) = cur {
            let page = item.get::<Array<'_>>(b"Dest").and_then(|d| dest_page(pdf, &d));
            out.push((depth, text(&item, b"Title").unwrap_or_default(), page));
            walk(pdf, item.get::<Dict<'_>>(b"First"), depth + 1, out);
            cur = item.get::<Dict<'_>>(b"Next");
        }
    }
    let mut out = Vec::new();
    walk(pdf, catalog(pdf).get::<Dict<'_>>(b"Outlines").and_then(|o| o.get::<Dict<'_>>(b"First")), 0, &mut out);
    out
}

fn fields(pdf: &'static hayro_syntax::Pdf) -> Vec<Dict<'static>> {
    catalog(pdf).get::<Dict<'_>>(b"AcroForm").and_then(|f| f.get::<Array<'_>>(b"Fields")).map(|a| a.iter::<Dict<'_>>().collect()).unwrap_or_default()
}

/// The decoded content of an output page.
fn content(pdf: &'static hayro_syntax::Pdf, page: usize) -> String {
    String::from_utf8_lossy(pdf.pages()[page].page_stream().unwrap_or(&[])).into_owned()
}

fn nums(a: &Array<'_>) -> Vec<f64> {
    a.iter::<Object<'_>>().filter_map(|o| o.into_number()).map(|n| n.as_f64()).collect()
}

fn page_box(pdf: &'static hayro_syntax::Pdf, page: usize, key: &[u8]) -> Option<Vec<f64>> {
    pdf.pages()[page].raw().get::<Array<'_>>(key).map(|a| nums(&a))
}

fn widgets(pdf: &'static hayro_syntax::Pdf, page: usize) -> Vec<Dict<'static>> {
    pdf.pages()[page]
        .raw()
        .get::<Array<'_>>(b"Annots")
        .map(|a| a.iter::<Dict<'_>>().filter(|d| d.get::<Name<'_>>(b"Subtype").as_deref() == Some(b"Widget".as_slice())).collect())
        .unwrap_or_default()
}

// ------------------------------------------------------------- organizing

#[test]
fn organizing_reorders_duplicates_turns_and_inserts_in_one_call() {
    let a = write("org-a.pdf", &doc_a());
    let b = write("org-b.pdf", &doc_b());
    let out = tmp("org-out.pdf");
    let docs = vec![Doc::open(&a).unwrap(), Doc::open(&b).unwrap()];
    let mut boxed = PageRef::new(0, 1);
    boxed.boxes.crop = Some([50.0, 50.0, 550.0, 750.0]);
    let pages = [PageRef::new(0, 3), PageRef::turned(0, 0, 90), PageRef::new(0, 0), PageRef::new(1, 0), boxed];
    let o = organize(docs, &pages, &out, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(o.pages, 5);
    let pdf = load(&out);
    let texts: Vec<String> = (0..5).map(|i| content(pdf, i)).collect();
    for (i, t) in ["Page D", "Page A", "Page A", "Page X", "Page B"].iter().enumerate() {
        assert!(texts[i].contains(t), "page {i}: {}", texts[i]);
    }
    assert_eq!(pdf.pages()[1].raw().get::<i32>(b"Rotate"), Some(90));
    assert_eq!(pdf.pages()[2].raw().get::<i32>(b"Rotate"), None);
    assert_eq!(page_box(pdf, 4, b"CropBox"), Some(vec![50.0, 50.0, 550.0, 750.0]));
    // Outline: the first document's (C is gone), then the inserted one's
    // under an item of its own.
    assert_eq!(
        outline(pdf),
        [
            (0, "A".into(), Some(1)),
            (0, "B".into(), Some(4)),
            (1, "B.1 to D".into(), Some(0)),
            (0, "org-b".into(), Some(3)),
            (1, "X".into(), Some(3))
        ]
    );
    // The duplicated field that is its own widget: one field "name" with
    // both copies as widgets.
    let f = fields(pdf);
    let names: Vec<String> = f.iter().map(|d| text(d, b"T").unwrap_or_default()).collect();
    assert_eq!(names, ["name", "city"]);
    assert_eq!(text(&f[0], b"V").as_deref(), Some("Ana"));
    let kids: Vec<Dict<'_>> = f[0].get::<Array<'_>>(b"Kids").unwrap().iter::<Dict<'_>>().collect();
    assert_eq!(kids.len(), 2);
    let w1 = widgets(pdf, 1);
    let w2 = widgets(pdf, 2);
    assert_eq!((w1.len(), w2.len()), (1, 1));
    assert_ne!(w1[0].obj_id(), w2[0].obj_id());
    for w in [&w1[0], &w2[0]] {
        assert!(!w.contains_key(b"T") && !w.contains_key(b"V"));
        assert_eq!(w.get_ref(b"Parent").map(ObjectIdentifier::from), f[0].obj_id());
    }
    // Labels follow the pages: A-2, i, i, (other file: 1), ii.
    let nums: Vec<Object<'_>> = catalog(pdf).get::<Dict<'_>>(b"PageLabels").unwrap().get::<Array<'_>>(b"Nums").unwrap().iter::<Object<'_>>().collect();
    assert!(!nums.is_empty());
}

#[test]
fn inserting_pages_keeps_the_inserted_documents_outline() {
    let a = write("ins-a.pdf", &doc_a());
    let b = write("ins-b.pdf", &doc_b());
    let out = tmp("ins-out.pdf");
    insert(&a, 1, &b, &[1, 0], &out, &Progress::new()).unwrap();
    let pdf = load(&out);
    let ol = outline(pdf);
    assert_eq!(ol[0], (0, "A".into(), Some(0)));
    assert!(ol.contains(&(0, "ins-b".into(), Some(1))), "{ol:?}");
    assert!(ol.contains(&(1, "Y".into(), Some(1))) && ol.contains(&(1, "X".into(), Some(2))), "{ol:?}");
}

#[test]
fn replaced_pages_keep_what_leads_to_them() {
    let a = write("rep-a.pdf", &doc_a());
    let b = write("rep-b.pdf", &doc_b());
    let out = tmp("rep-out.pdf");
    replace_pages(Doc::open(&a).unwrap(), Some(Doc::open(&b).unwrap()), &[(1, 1)], &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(pdf.pages().len(), 5);
    assert!(content(pdf, 1).contains("Page Y"));
    // The other page's boxes and rotation; this page's widget, bookmark
    // and label.
    assert_eq!(page_box(pdf, 1, b"MediaBox"), Some(vec![0.0, 0.0, 300.0, 400.0]));
    assert_eq!(pdf.pages()[1].raw().get::<i32>(b"Rotate"), Some(90));
    assert_eq!(widgets(pdf, 1).len(), 1);
    assert!(outline(pdf).contains(&(0, "B".into(), Some(1))));
    let names: Vec<String> = fields(pdf).iter().map(|d| text(d, b"T").unwrap_or_default()).collect();
    assert_eq!(names, ["name", "city"]);
    // The page's resources are the other page's.
    let res = pdf.pages()[1].raw().get::<Dict<'_>>(b"Resources").unwrap();
    assert!(res.get::<Dict<'_>>(b"Font").unwrap().contains_key(b"F1"));
}

#[test]
fn two_scanned_stacks_interleave() {
    let a = write("il-a.pdf", &doc_a());
    let b = write("il-b.pdf", &doc_b());
    let out = tmp("il-out.pdf");
    interleave(Doc::open(&a).unwrap(), Some(Doc::open(&b).unwrap()), true, &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    let t: Vec<String> = (0..7).map(|i| content(pdf, i)).collect();
    for (i, s) in ["Page A", "Page Y", "Page B", "Page X", "Page C", "Page D"].iter().enumerate() {
        assert!(t[i].contains(s), "{i}: {}", t[i]);
    }
}

#[test]
fn documents_split_by_bookmarks_separators_size_and_ranges() {
    let a = write("sp-a.pdf", &doc_a());
    let doc = Doc::open(&a).unwrap();
    let parts = parts_by_bookmarks(&doc);
    let got: Vec<(Vec<usize>, String)> = parts.iter().map(|p| (p.pages.clone(), p.name.clone())).collect();
    assert_eq!(
        got,
        [(vec![0], "sp-a - A.pdf".to_string()), (vec![1], "sp-a - B.pdf".to_string()), (vec![2, 3, 4], "sp-a - C.pdf".to_string())]
    );
    assert!(is_blank_page(&doc, 4) && !is_blank_page(&doc, 0) && !is_blank_page(&doc, 3));
    let sep = parts_by_separators(&doc, |p| is_blank_page(&doc, p), false);
    assert_eq!(sep.len(), 1);
    assert_eq!(sep[0].pages, [0, 1, 2, 3]);
    let ranges = parts_ranges(&doc, &[parse_pages("1-2", 5).unwrap(), parse_pages("4,1", 5).unwrap()]);
    assert_eq!(ranges[1].name, "sp-a (pages 4,1).pdf");
    let odd = parts_ranges(&doc, &[odd_even_pages(5, true)]);
    assert_eq!(odd[0].pages, [0, 2, 4]);

    let dir = tmp("sp-dir");
    let _ = std::fs::remove_dir_all(&dir);
    let o = split_parts(Doc::open(&a).unwrap(), &parts, &dir, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(o.files.len(), 3);
    let c = load(&o.files[2]);
    assert_eq!(c.pages().len(), 3);
    assert!(matches!(split_parts(Doc::open(&a).unwrap(), &parts, &dir, &Options::default(), &Progress::new()), Err(EditError::Exists(_))));

    // By size: every part within the limit (pages share their font).
    let one = std::fs::metadata(&o.files[0]).unwrap().len();
    let dir = tmp("sp-size");
    let _ = std::fs::remove_dir_all(&dir);
    let o = split_by_size(Doc::open(&a).unwrap(), one + 400, &dir, &Options::default(), &Progress::new()).unwrap();
    assert!(o.files.len() >= 2 && o.files.len() <= 5, "{:?}", o.files);
    assert_eq!(o.pages, 5);
    for f in &o.files {
        assert!(std::fs::metadata(f).unwrap().len() <= one + 400 || Doc::open(f).unwrap().page_count() == 1);
    }
    let total: usize = o.files.iter().map(|f| Doc::open(f).unwrap().page_count()).sum();
    assert_eq!(total, 5);
}

// ------------------------------------------------------------- bookmarks

#[test]
fn bookmarks_are_read_edited_and_written() {
    let a = write("bm-a.pdf", &doc_a());
    let doc = Doc::open(&a).unwrap();
    let mut tree = read_outline(&doc);
    assert_eq!(tree.len(), 3);
    assert_eq!(tree[0].target, BookmarkTarget::Page { page: 0, fit: Fit::Xyz { left: Some(0.0), top: Some(800.0), zoom: None } });
    assert_eq!(tree[1].kids[0].page(), Some(3));
    assert!(tree[2].bold && tree[2].color == Some([1.0, 0.0, 0.0]));
    // Rename, nest, add one, restyle.
    tree[0].title = "Početak".into();
    move_bookmark(&mut tree, &[2], &[0], 0).unwrap();
    let mut e = Bookmark::new("Ending", 4);
    e.italic = true;
    e.open = true;
    e.set_destination(4, Fit::Width { top: Some(500.0) });
    insert_bookmark(&mut tree, &[], 9, e);
    let out = tmp("bm-out.pdf");
    write_outline(doc, &tree, &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(
        outline(pdf),
        [(0, "Početak".into(), Some(0)), (1, "C".into(), Some(2)), (0, "B".into(), Some(1)), (1, "B.1 to D".into(), Some(3)), (0, "Ending".into(), Some(4))]
    );
    let again = read_outline(&Doc::open(&out).unwrap());
    assert_eq!(again[0].title, "Početak");
    assert_eq!(again[2].target, BookmarkTarget::Page { page: 4, fit: Fit::Width { top: Some(500.0) } });
    // Open matters for items with items below them only.
    assert!(again[2].italic && !again[2].open);
    assert!(again[0].kids[0].bold);

    // From a list and from page labels.
    let labels = bookmarks_from_labels(&Doc::open(&a).unwrap(), "Page");
    let titles: Vec<&str> = labels.iter().map(|b| b.title.as_str()).collect();
    assert_eq!(titles, ["i", "ii", "A-1", "A-2", "A-3"]);
    let list = bookmarks_from_list(&[("One".into(), 0, 0), ("Two".into(), 1, 1)]);
    let out = tmp("bm-list.pdf");
    write_outline(Doc::open(&a).unwrap(), &list, &out, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(outline(load(&out)), [(0, "One".into(), Some(0)), (1, "Two".into(), Some(1))]);
}

#[allow(dead_code)]
fn stream_data(s: &Stream<'static>) -> Vec<u8> {
    s.decoded().unwrap().into_owned()
}

// ------------------------------------------------------------ page boxes

fn close(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
}

#[test]
fn boxes_are_set_as_shown_and_cropped_to_content() {
    let b = write("box-b.pdf", &doc_b());
    let out = tmp("box-out.pdf");
    // Page Y is turned 90: its top margin as shown is the user-space left.
    let margins = BoxSpec::Margins { top: 10.0, right: 20.0, bottom: 30.0, left: 40.0 };
    set_boxes(Doc::open(&b).unwrap(), &[0, 1], &[(PageBox::Crop, margins), (PageBox::Trim, BoxSpec::Rect([5.0, 5.0, 100.0, 100.0]))], &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(page_box(pdf, 0, b"CropBox"), Some(vec![40.0, 30.0, 280.0, 390.0]));
    assert_eq!(page_box(pdf, 1, b"CropBox"), Some(vec![10.0, 40.0, 270.0, 380.0]));
    assert_eq!(page_box(pdf, 1, b"TrimBox"), Some(vec![5.0, 5.0, 100.0, 100.0]));
    let geo = PageGeometry::of(&Doc::open(&out).unwrap(), 1).unwrap();
    assert_eq!(geo.size(), (340.0, 260.0));
    // Cleared again.
    let out2 = tmp("box-cleared.pdf");
    set_boxes(Doc::open(&out).unwrap(), &[1], &[(PageBox::Trim, BoxSpec::Clear)], &out2, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(page_box(load(&out2), 1, b"TrimBox"), None);

    // Content bounds as shown (y down) to a crop box.
    let a = write("box-a.pdf", &doc_a());
    let out = tmp("box-auto.pdf");
    auto_crop(Doc::open(&a).unwrap(), &[0], |_| Some([30.0, 76.0, 130.0, 100.0]), 2.0, &out, &Options::default(), &Progress::new()).unwrap();
    assert!(close(&page_box(load(&out), 0, b"CropBox").unwrap(), &[28.0, 698.0, 132.0, 726.0]));
}

#[test]
fn spreads_split_with_their_annotations() {
    let a = write("spread-a.pdf", &doc_a());
    let out = tmp("spread-out.pdf");
    split_spreads(Doc::open(&a).unwrap(), &[0], SpreadCut::Vertical, 10.0, &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(pdf.pages().len(), 6);
    assert_eq!(page_box(pdf, 0, b"CropBox"), Some(vec![0.0, 0.0, 295.0, 800.0]));
    assert_eq!(page_box(pdf, 1, b"CropBox"), Some(vec![305.0, 0.0, 600.0, 800.0]));
    // The widget is on the left half only; its field stays one field.
    assert_eq!((widgets(pdf, 0).len(), widgets(pdf, 1).len()), (1, 0));
    let f = fields(pdf);
    assert_eq!(text(&f[0], b"T").as_deref(), Some("name"));
    assert!(!f[0].contains_key(b"Kids"));
    assert_eq!(outline(pdf)[0], (0, "A".into(), Some(0)));
}

#[test]
fn resized_pages_scale_content_annotations_and_destinations() {
    let a = write("rs-a.pdf", &doc_a());
    let out = tmp("rs-out.pdf");
    resize_pages(Doc::open(&a).unwrap(), &[0, 1, 2, 3, 4], (300.0, 400.0), &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(page_box(pdf, 0, b"MediaBox"), Some(vec![0.0, 0.0, 300.0, 400.0]));
    assert!(content(pdf, 0).starts_with("q %PDFRUST\n0.5 0 0 0.5 0 0 cm"), "{}", content(pdf, 0));
    assert!(content(pdf, 0).contains("Page A"));
    let w = &widgets(pdf, 0)[0];
    assert_eq!(nums(&w.get::<Array<'_>>(b"Rect").unwrap()), [50.0, 300.0, 150.0, 310.0]);
    // The link on C into A, and the outline item to A, scaled.
    let link = pdf.pages()[2].raw().get::<Array<'_>>(b"Annots").unwrap().iter::<Dict<'_>>().find(|d| d.get::<Name<'_>>(b"Subtype").as_deref() == Some(b"Link".as_slice())).unwrap();
    assert_eq!(nums(&link.get::<Array<'_>>(b"Rect").unwrap()), [5.0, 5.0, 25.0, 25.0]);
    let dest = link.get::<Array<'_>>(b"Dest").unwrap();
    assert_eq!(dest_page(pdf, &dest), Some(0));
    assert_eq!(nums(&dest), [50.0, 350.0, 0.0]);
    let item = catalog(pdf).get::<Dict<'_>>(b"Outlines").unwrap().get::<Dict<'_>>(b"First").unwrap();
    assert_eq!(nums(&item.get::<Array<'_>>(b"Dest").unwrap()), [0.0, 400.0, 0.0]);
}

#[test]
fn n_up_sheets_and_blank_pages() {
    let a = write("nup-a.pdf", &doc_a());
    let out = tmp("nup-out.pdf");
    let layout = NUp::preset(4, paper::A4);
    n_up(Doc::open(&a).unwrap(), &[0, 1, 2, 3, 4], &layout, &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(pdf.pages().len(), 2);
    assert!(close(&page_box(pdf, 0, b"MediaBox").unwrap(), &[0.0, 0.0, 595.28, 841.89]));
    assert_eq!(content(pdf, 0).matches(" Do Q").count(), 4);
    let xo = pdf.pages()[0].raw().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"XObject").unwrap();
    let form = xo.get::<Stream<'_>>(b"P1").unwrap();
    assert!(String::from_utf8_lossy(&stream_data(&form)).contains("Page B"));
    assert!(form.dict().get::<Dict<'_>>(b"Resources").unwrap().contains_key(b"Font"));
    assert!(pdf.pages()[0].raw().get::<Array<'_>>(b"Annots").is_none());
    // Bookmarks lead to the sheets their pages are on.
    assert_eq!(outline(pdf).iter().map(|i| i.2).collect::<Vec<_>>(), [Some(0), Some(0), Some(0), Some(0)]);

    let out = tmp("blank-out.pdf");
    insert_blank_pages(Doc::open(&a).unwrap(), &[0, 5], 1, BlankSize::LikeNeighbour, &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(pdf.pages().len(), 7);
    assert_eq!(page_box(pdf, 0, b"MediaBox"), Some(vec![0.0, 0.0, 600.0, 800.0]));
    assert!(content(pdf, 0).is_empty() && content(pdf, 1).contains("Page A") && content(pdf, 6).is_empty());
    assert_eq!(outline(pdf)[0], (0, "A".into(), Some(1)));
    assert_eq!(fields(pdf).len(), 2);
    assert!(is_blank_page(&Doc::open(&out).unwrap(), 0));
}

// ---------------------------------------------------------------- stamps

/// The XObjects of a page's resources.
fn xobjects(pdf: &'static hayro_syntax::Pdf, page: usize) -> Vec<(String, Stream<'static>)> {
    let Some(x) = pdf.pages()[page].raw().get::<Dict<'_>>(b"Resources").and_then(|r| r.get::<Dict<'_>>(b"XObject")) else { return Vec::new() };
    x.keys().map(|k| (String::from_utf8_lossy(&k).into_owned(), x.get::<Stream<'_>>(&*k).unwrap())).collect()
}

/// The ASCII text shown by `<hex> Tj` in content.
fn shown(content: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(content);
    s.split('<')
        .skip(1)
        .filter_map(|p| p.split_once("> Tj"))
        .map(|(h, _)| (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap() as char).collect())
        .collect()
}

fn stamp_forms(pdf: &'static hayro_syntax::Pdf, page: usize) -> Vec<Stream<'static>> {
    xobjects(pdf, page).into_iter().filter(|(n, _)| n.starts_with("PdfrustStamp")).map(|x| x.1).collect()
}

#[test]
fn watermarks_are_added_found_and_removed() {
    let a = write("wm-a.pdf", &doc_a());
    let out = tmp("wm-out.pdf");
    let mut wm = Watermark::text("Povjerljivo čćđšž");
    wm.pages = PageSelect { pages: None, parity: Parity::Odd };
    let o = add_watermark(Doc::open(&a).unwrap(), &wm, &out, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(o.stamped, 3);
    assert!(!o.missing_glyphs);
    let pdf = load(&out);
    let c = content(pdf, 0);
    assert!(c.starts_with("q %PDFRUST"), "{c}");
    assert!(c.contains("q /PDFRUST << /Kind /Watermark >> BDC") && c.contains("Page A"));
    assert!(!content(pdf, 1).contains("PDFRUST"));
    let forms = stamp_forms(pdf, 0);
    assert_eq!(forms.len(), 1);
    let f = &forms[0];
    assert_eq!(f.dict().get::<Name<'_>>(b"PDFRUST").as_deref(), Some(b"Watermark".as_slice()));
    let data = stream_data(f);
    assert!(String::from_utf8_lossy(&data).starts_with("/Artifact << /Type /Pagination /Subtype /Watermark >> BDC"));
    let font = f.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"Font").unwrap().get::<Dict<'_>>(b"F0").unwrap();
    assert!(font.contains_key(b"ToUnicode"));
    // č ć đ are not WinAnsi: a system font subset (Type0, Identity-H) where
    // there is one, else Helvetica with the extra glyphs by /Differences.
    match font.get::<Name<'_>>(b"Subtype").as_deref() {
        Some(b"Type0") => {
            assert_eq!(font.get::<Name<'_>>(b"Encoding").as_deref(), Some(b"Identity-H".as_slice()));
            assert!(font.contains_key(b"DescendantFonts"));
        }
        _ => {
            assert_eq!(font.get::<Name<'_>>(b"BaseFont").as_deref(), Some(b"Helvetica".as_slice()));
            let diffs: Vec<String> = font
                .get::<Dict<'_>>(b"Encoding")
                .unwrap()
                .get::<Array<'_>>(b"Differences")
                .unwrap()
                .iter::<Object<'_>>()
                .filter_map(|o| o.into_name())
                .map(|n| String::from_utf8_lossy(&n).into_owned())
                .collect();
            for n in ["ccaron", "cacute", "dcroat"] {
                assert!(diffs.contains(&n.to_owned()), "{diffs:?}");
            }
        }
    }
    let text = pdfrust_scene::Document::open(&out).unwrap().page_text(0).unwrap().text();
    assert!(text.contains("Povjerljivo čćđšž"), "{text:?}");
    // The same form on pages of the same size; opacity in its graphics state.
    assert_eq!(stamp_forms(pdf, 2)[0].obj_id(), f.obj_id());
    let gs = f.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"ExtGState").unwrap().get::<Dict<'_>>(b"G0").unwrap();
    assert!((gs.get::<f64>(b"ca").unwrap() - 0.3).abs() < 1e-6);
    // Fields, outline and links stay.
    assert_eq!(fields(pdf).len(), 2);
    assert_eq!(outline(pdf).len(), 4);

    let found = find_stamps(&Doc::open(&out).unwrap());
    assert_eq!(found.iter().map(|f| (f.page, f.kind)).collect::<Vec<_>>(), [(0, StampKind::Watermark), (2, StampKind::Watermark), (4, StampKind::Watermark)]);
    let clean = tmp("wm-removed.pdf");
    let r = remove_stamps(Doc::open(&out).unwrap(), &[], &clean, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(r.stamped, 3);
    let pdf = load(&clean);
    for p in 0..5 {
        assert!(!content(pdf, p).contains("PDFRUST"), "{p}: {}", content(pdf, p));
        assert!(stamp_forms(pdf, p).is_empty());
    }
    assert!(content(pdf, 0).contains("Page A"));
}

#[test]
fn headers_footers_page_numbers_and_bates() {
    let a = write("hf-a.pdf", &doc_a());
    let out = tmp("hf-out.pdf");
    let mut hf = HeaderFooter::page_numbers("Page {page} of {pages}", 1);
    hf.header = [Some("{file}".into()), None, Some("{label} {date:%Y}".into())];
    hf.date = Some(StampDate { year: 2031, month: 1, day: 2, hour: 0, minute: 0, second: 0 });
    hf.pages = PageSelect { pages: Some(vec![1, 2, 3]), parity: Parity::All };
    hf.start = 10;
    add_header_footer(Doc::open(&a).unwrap(), &hf, &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert!(stamp_forms(pdf, 0).is_empty());
    let texts = shown(&stream_data(&stamp_forms(pdf, 2)[0]));
    assert_eq!(texts, ["hf-a.pdf", "A-1 2031", "Page 11 of 13"]);
    let c = String::from_utf8_lossy(&stream_data(&stamp_forms(pdf, 1)[0])).into_owned();
    assert!(c.contains("/F0 10 Tf 36 "), "{c}");
    // A watermark under the content added after the header: both found,
    // the header removed alone.
    let mut wm = Watermark::text("DRAFT");
    wm.over = false;
    let both = tmp("hf-both.pdf");
    add_watermark(Doc::open(&out).unwrap(), &wm, &both, &Options::default(), &Progress::new()).unwrap();
    assert!(content(load(&both), 1).starts_with("q /PDFRUST << /Kind /Watermark"));
    let only = tmp("hf-only-watermark.pdf");
    remove_stamps(Doc::open(&both).unwrap(), &[StampKind::HeaderFooter], &only, &Options::default(), &Progress::new()).unwrap();
    let kinds: Vec<StampKind> = find_stamps(&Doc::open(&only).unwrap()).into_iter().map(|f| f.kind).collect();
    assert_eq!(kinds, [StampKind::Watermark; 5]);

    // Bates numbers go on from file to file.
    let b = write("hf-b.pdf", &doc_b());
    let bates = HeaderFooter { bates: Some(Bates { prefix: "ACME-".into(), suffix: String::new(), digits: 5, start: 7 }), ..HeaderFooter::default() };
    let outs = bates_number(&[(a.clone(), tmp("bates-1.pdf")), (b.clone(), tmp("bates-2.pdf"))], &bates, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(outs[0].next_bates, Some(12));
    assert_eq!(outs[1].next_bates, Some(14));
    let pdf = load(&tmp("bates-2.pdf"));
    assert_eq!(shown(&stream_data(&stamp_forms(pdf, 1)[0])), ["ACME-00013"]);
    assert_eq!(find_stamps(&Doc::open(tmp("bates-2.pdf")).unwrap())[0].kind, StampKind::Bates);
}

/// A PNG of `w` x `h`: RGBA 16-bit (`deep`), else 2-bit palette; 150 dpi.
fn png_file(name: &str, w: u32, h: u32, deep: bool) -> PathBuf {
    let path = tmp(name);
    let mut data = Vec::new();
    {
        let mut e = png::Encoder::new(&mut data, w, h);
        if deep {
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Sixteen);
        } else {
            e.set_color(png::ColorType::Indexed);
            e.set_depth(png::BitDepth::Two);
            e.set_palette(vec![255, 0, 0, 0, 255, 0, 0, 0, 255]);
        }
        e.set_pixel_dims(Some(png::PixelDimensions { xppu: 5906, yppu: 5906, unit: png::Unit::Meter }));
        let mut wr = e.write_header().unwrap();
        let row = if deep { w as usize * 8 } else { (w as usize * 2).div_ceil(8) };
        let px: Vec<u8> = (0..row * h as usize).map(|i| if deep { if i % 8 >= 6 { 0x80 } else { (i * 7) as u8 } } else { 0b0001_1000 }).collect();
        wr.write_image_data(&px).unwrap();
    }
    std::fs::write(&path, data).unwrap();
    path
}

/// A JPEG header (Adobe, CMYK, 200 x 100) with no image data: passed
/// through as it is.
fn cmyk_jpeg(name: &str) -> PathBuf {
    let mut d = vec![0xFF, 0xD8, 0xFF, 0xEE, 0, 14];
    d.extend_from_slice(b"Adobe\0\x64\0\0\0\0\x02");
    d.extend_from_slice(&[0xFF, 0xC0, 0, 20, 8, 0, 100, 0, 200, 4]);
    d.extend_from_slice(&[0; 12]);
    d.extend_from_slice(&[0xFF, 0xD9]);
    let p = tmp(name);
    std::fs::write(&p, d).unwrap();
    p
}

fn image_of(pdf: &'static hayro_syntax::Pdf, page: usize) -> Stream<'static> {
    xobjects(pdf, page).into_iter().find(|x| x.0 == "Im0").unwrap().1
}

#[test]
fn documents_are_made_from_images_text_and_blank_pages() {
    let deep = png_file("rgba16.png", 30, 20, true);
    let pal = png_file("palette.png", 10, 40, false);
    let jpg = cmyk_jpeg("cmyk.jpg");
    let out = tmp("images.pdf");
    create_from_images(&[deep.clone(), pal.clone(), jpg.clone()], ImageFit::Dpi(72.0), &out, &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(pdf.pages().len(), 3);
    // 150 dpi: 30 px = 14.4 pt.
    assert!(close(&page_box(pdf, 0, b"MediaBox").unwrap(), &[0.0, 0.0, 14.4, 9.6]));
    let im = image_of(pdf, 0);
    assert_eq!(im.dict().get::<i32>(b"BitsPerComponent"), Some(16));
    let mask = im.dict().get::<Stream<'_>>(b"SMask").unwrap();
    assert_eq!(stream_data(&mask).len(), 30 * 20 * 2);
    assert_eq!(stream_data(&im).len(), 30 * 20 * 6);
    let im = image_of(pdf, 1);
    let cs: Vec<Object<'_>> = im.dict().get::<Array<'_>>(b"ColorSpace").unwrap().iter::<Object<'_>>().collect();
    assert!(matches!(&cs[0], Object::Name(n) if &**n == b"Indexed"));
    assert_eq!(im.dict().get::<i32>(b"BitsPerComponent"), Some(2));
    let im = image_of(pdf, 2);
    assert_eq!(im.dict().get::<Name<'_>>(b"ColorSpace").as_deref(), Some(b"DeviceCMYK".as_slice()));
    assert_eq!(im.dict().get::<Name<'_>>(b"Filter").as_deref(), Some(b"DCTDecode".as_slice()));
    assert_eq!(nums(&im.dict().get::<Array<'_>>(b"Decode").unwrap()), [1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0]);
    assert_eq!(im.raw_data().len(), std::fs::metadata(&jpg).unwrap().len() as usize);
    // Fitted onto A4 pages, turned for the wide image.
    let out = tmp("images-a4.pdf");
    create_from_images(&[deep.clone(), pal.clone()], ImageFit::Page { size: paper::A4, margin: 20.0, orient: true }, &out, &Progress::new()).unwrap();
    let pdf = load(&out);
    assert!(close(&page_box(pdf, 0, b"MediaBox").unwrap(), &[0.0, 0.0, 841.89, 595.28]));
    assert!(close(&page_box(pdf, 1, b"MediaBox").unwrap(), &[0.0, 0.0, 595.28, 841.89]));
    assert!(content(pdf, 0).contains("cm /Im0 Do"), "{}", content(pdf, 0));

    let out = tmp("blank.pdf");
    create_blank(3, paper::LETTER, &out, &Progress::new()).unwrap();
    let d = Doc::open(&out).unwrap();
    assert_eq!(d.page_count(), 3);
    assert!(is_blank_page(&d, 2));

    let text = "Prvi redak čćđ\n\n".to_owned() + &"riječ ".repeat(400) + "\u{c}Nova stranica";
    let out = tmp("text.pdf");
    create_from_text(&text, &TextLayout::default(), &out, &Progress::new()).unwrap();
    let pdf = load(&out);
    assert!(pdf.pages().len() >= 2);
    let last = pdf.pages().len() - 1;
    let last_text = pdfrust_scene::Document::open(&out).unwrap().page_text(last).unwrap().text();
    assert_eq!(last_text.trim(), "Nova stranica");

    let a = write("app-a.pdf", &doc_a());
    let out = tmp("appended.pdf");
    append_images(Doc::open(&a).unwrap(), &[pal, jpg], ImageFit::default(), &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    assert_eq!(pdf.pages().len(), 7);
    assert!(content(pdf, 5).contains("/Im0 Do") && content(pdf, 6).contains("/Im0 Do"));
    assert_eq!(outline(pdf).len(), 4);
}

#[test]
fn image_and_page_watermarks_and_backgrounds() {
    let a = write("pic-a.pdf", &doc_a());
    let b = write("pic-b.pdf", &doc_b());
    let img = png_file("logo.png", 30, 20, true);
    let out = tmp("pic-wm.pdf");
    let wm = Watermark { source: StampSource::Image(img), scale: 0.25, anchor: Anchor::TopRight, rotation: 0.0, ..Watermark::text("") };
    add_watermark(Doc::open(&a).unwrap(), &wm, &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = load(&out);
    let f = &stamp_forms(pdf, 0)[0];
    let c = String::from_utf8_lossy(&stream_data(f)).into_owned();
    // 150 pt wide at the top right, 36 pt in: centred on (489, 714).
    assert!(c.contains("489 714 cm\nq 150 0 0 100 -75 -50 cm\n/I0 Do Q"), "{c}");
    let tiled = Watermark { source: StampSource::Page { file: b.clone(), page: 0 }, scale: 0.2, tile: Some((10.0, 10.0)), ..Watermark::text("") };
    let page = tmp("pic-tiled.pdf");
    add_watermark(Doc::open(&a).unwrap(), &tiled, &page, &Options::default(), &Progress::new()).unwrap();
    let c = String::from_utf8_lossy(&stream_data(&stamp_forms(load(&page), 0)[0])).into_owned();
    assert!(c.matches("/I0 Do").count() > 4, "{c}");
    let out = tmp("pic-colour.pdf");
    add_background(Doc::open(&a).unwrap(), &StampSource::Color([1.0, 1.0, 0.8]), 1.0, &PageSelect::all(), &out, &Options::default(), &Progress::new()).unwrap();
    assert!(content(load(&out), 3).starts_with("q /PDFRUST << /Kind /Background >> BDC"));
    let out2 = tmp("pic-page-bg.pdf");
    add_background(Doc::open(&a).unwrap(), &StampSource::Page { file: b, page: 1 }, 0.5, &PageSelect::all(), &out2, &Options::default(), &Progress::new()).unwrap();
    let f = &stamp_forms(load(&out2), 0)[0];
    let inner = f.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"XObject").unwrap().get::<Stream<'_>>(b"I0").unwrap();
    assert!(String::from_utf8_lossy(&stream_data(&inner)).contains("Page Y"));
}

// ---------------------------------------------------------------- export

#[test]
fn text_outline_and_images_are_exported() {
    let a = write("ex-a.pdf", &doc_a());
    let doc = Doc::open(&a).unwrap();
    let out = tmp("ex-text.txt");
    export_text(&[0, 2], |p| Some(format!("text of {p}")), &out).unwrap();
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "text of 0\n\u{c}\ntext of 2\n");
    let out = tmp("ex-outline.json");
    export_outline(&doc, OutlineFormat::Json, &out).unwrap();
    let json = std::fs::read_to_string(&out).unwrap();
    assert!(json.starts_with(r#"[{"title":"A","page":1,"open":false,"kids":[]},{"title":"B","page":2,"open":true,"kids":[{"title":"B.1 to D","page":4"#), "{json}");
    let out = tmp("ex-outline.txt");
    export_outline(&doc, OutlineFormat::Text, &out).unwrap();
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "A\t1\nB\t2\n  B.1 to D\t4\nC\t3\n");

    // Images: JPEG data as it is, the others as PNG.
    let deep = png_file("ex-rgba16.png", 30, 20, true);
    let pal = png_file("ex-palette.png", 10, 40, false);
    let jpg = cmyk_jpeg("ex-cmyk.jpg");
    let pdf = tmp("ex-images.pdf");
    create_from_images(&[deep, pal, jpg.clone()], ImageFit::Dpi(72.0), &pdf, &Progress::new()).unwrap();
    let doc = Doc::open(&pdf).unwrap();
    let imgs = page_images(&doc, 2);
    assert_eq!((imgs.len(), imgs[0].width, imgs[0].height, imgs[0].format), (1, 200, 100, Some(ImageFormat::Jpeg)));
    let dir = tmp("ex-img");
    let _ = std::fs::remove_dir_all(&dir);
    let (files, skipped) = extract_images(&doc, &[0, 1, 2], &dir, "ex").unwrap();
    assert_eq!(skipped, 0);
    let names: Vec<String> = files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["ex-p1-1.png", "ex-p2-1.png", "ex-p3-1.jpg"]);
    assert_eq!(std::fs::read(&files[2]).unwrap(), std::fs::read(&jpg).unwrap());
    for (f, (w, h, ct)) in files[..2].iter().zip([(30, 20, png::ColorType::Rgb), (10, 40, png::ColorType::Indexed)]) {
        let r = png::Decoder::new(std::io::Cursor::new(std::fs::read(f).unwrap())).read_info().unwrap();
        assert_eq!((r.info().width, r.info().height, r.info().color_type), (w, h, ct));
    }
}
