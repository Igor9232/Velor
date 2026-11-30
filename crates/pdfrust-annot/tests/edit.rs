//! Annotations, form filling and incremental saving, end to end: documents
//! generated with pdf-writer, changed through the API, saved, reopened
//! with hayro and checked object by object, structurally and by rendering.

use std::sync::Arc;

use hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier, Stream};
use pdf_writer::{Content, Finish, Name as WName, Pdf, Rect as WRect, Ref, Str};
use pdfrust_core::kurbo::{Affine, Point, Rect};
use pdfrust_core::vello::Scene;
use pdfrust_core::{PageContent, PageSource};
use pdfrust_annot::{incr, EditSession, FieldKind, Markup, COLORS};
use pdfrust_scene::Document;

const LINE: &str = "The quick brown fox jumps over the lazy dog";

/// A document of `pages` pages with two lines of Helvetica text each, and
/// with `form`, an AcroForm on page 1 (all field types). Page 3 (if there
/// is one) has `/Rotate 90`.
fn make_doc(pages: usize, form: bool) -> Vec<u8> {
    let mut pdf = Pdf::new();
    let catalog = Ref::new(1);
    let tree = Ref::new(2);
    let font = Ref::new(3);
    pdf.type1_font(font).base_font(WName(b"Helvetica"));
    let page_ids: Vec<Ref> = (0..pages).map(|i| Ref::new(10 + 2 * i as i32)).collect();
    for (i, &id) in page_ids.iter().enumerate() {
        let content = Ref::new(11 + 2 * i as i32);
        let mut c = Content::new();
        c.begin_text();
        c.set_font(WName(b"F1"), 14.0);
        c.next_line(72.0, 720.0);
        c.show(Str(format!("Page {}", i + 1).as_bytes()));
        c.next_line(0.0, -30.0);
        c.show(Str(LINE.as_bytes()));
        c.end_text();
        pdf.stream(content, &c.finish().into_vec());
        let mut p = pdf.page(id);
        p.media_box(WRect::new(0.0, 0.0, 612.0, 792.0)).parent(tree).contents(content);
        p.resources().fonts().pair(WName(b"F1"), font);
        if i == 2 {
            p.rotate(90);
        }
        if form && i == 0 {
            p.annotations((50..=58).map(Ref::new));
        }
        p.finish();
    }
    pdf.pages(tree).kids(page_ids.iter().copied()).count(pages as i32);
    if form {
        let p0 = page_ids[0];
        fn widget_of(pdf: &mut Pdf, p0: Ref, id: i32, rect: [f32; 4]) -> pdf_writer::Dict<'_> {
            let mut d = pdf.indirect(Ref::new(id)).dict();
            d.pair(WName(b"Type"), WName(b"Annot"));
            d.pair(WName(b"Subtype"), WName(b"Widget"));
            d.pair(WName(b"Rect"), WRect::new(rect[0], rect[1], rect[2], rect[3]));
            d.pair(WName(b"P"), p0);
            d.pair(WName(b"F"), 4);
            d
        }
        // Check box appearances: a filled square, and nothing.
        let mut on = Content::new();
        on.set_fill_rgb(0.0, 0.0, 0.0);
        on.rect(3.0, 3.0, 10.0, 10.0);
        on.fill_nonzero();
        let on = on.finish().into_vec();
        for (id, data) in [(60, on.as_slice()), (61, &[][..]), (62, on.as_slice()), (63, on.as_slice())] {
            let mut x = pdf.form_xobject(Ref::new(id), data);
            x.bbox(WRect::new(0.0, 0.0, 16.0, 16.0));
            x.finish();
        }
        {
            let mut d = widget_of(&mut pdf, p0, 50, [100.0, 600.0, 300.0, 624.0]);
            d.pair(WName(b"FT"), WName(b"Tx"));
            d.pair(WName(b"T"), Str(b"name"));
            d.pair(WName(b"DA"), Str(b"/Helv 12 Tf 0 0 1 rg"));
            d.insert(WName(b"MK")).dict().insert(WName(b"BC")).array().items([0.0f32, 0.0, 0.0]);
        }
        {
            let mut d = widget_of(&mut pdf, p0, 51, [100.0, 560.0, 116.0, 576.0]);
            d.pair(WName(b"FT"), WName(b"Btn"));
            d.pair(WName(b"T"), Str(b"agree"));
            d.pair(WName(b"V"), WName(b"Off"));
            d.pair(WName(b"AS"), WName(b"Off"));
            let mut ap = d.insert(WName(b"AP")).dict();
            let mut n = ap.insert(WName(b"N")).dict();
            n.pair(WName(b"Yes"), Ref::new(60));
            n.pair(WName(b"Off"), Ref::new(61));
        }
        {
            let mut d = pdf.indirect(Ref::new(52)).dict();
            d.pair(WName(b"FT"), WName(b"Btn"));
            d.pair(WName(b"Ff"), (1 << 15) | (1 << 14));
            d.pair(WName(b"T"), Str(b"color"));
            d.insert(WName(b"Kids")).array().items([Ref::new(53), Ref::new(54)]);
        }
        for (id, x, state, ap) in [(53, 100.0, b"red".as_slice(), 62), (54, 130.0, b"blue".as_slice(), 63)] {
            let mut d = widget_of(&mut pdf, p0, id, [x, 520.0, x + 16.0, 536.0]);
            d.pair(WName(b"Parent"), Ref::new(52));
            d.pair(WName(b"AS"), WName(b"Off"));
            let mut apd = d.insert(WName(b"AP")).dict();
            let mut n = apd.insert(WName(b"N")).dict();
            n.pair(WName(state), Ref::new(ap));
            n.pair(WName(b"Off"), Ref::new(61));
        }
        {
            let mut d = widget_of(&mut pdf, p0, 55, [100.0, 480.0, 250.0, 500.0]);
            d.pair(WName(b"FT"), WName(b"Ch"));
            d.pair(WName(b"Ff"), 1 << 17);
            d.pair(WName(b"T"), Str(b"city"));
            let mut o = d.insert(WName(b"Opt")).array();
            o.item(Str(b"Zagreb"));
            o.item(Str(b"Split"));
            o.push().array().items([Str(b"ri"), Str(b"Rijeka")]);
        }
        {
            let mut d = widget_of(&mut pdf, p0, 56, [100.0, 400.0, 160.0, 460.0]);
            d.pair(WName(b"FT"), WName(b"Ch"));
            d.pair(WName(b"T"), Str(b"size"));
            d.pair(WName(b"DA"), Str(b"/Helv 10 Tf 0 g"));
            d.insert(WName(b"Opt")).array().items([Str(b"S"), Str(b"M"), Str(b"L")]);
        }
        {
            let mut d = widget_of(&mut pdf, p0, 57, [320.0, 600.0, 400.0, 624.0]);
            d.pair(WName(b"FT"), WName(b"Tx"));
            d.pair(WName(b"Ff"), 1);
            d.pair(WName(b"T"), Str(b"id"));
            d.pair(WName(b"V"), Str(b"42"));
        }
        {
            let mut d = widget_of(&mut pdf, p0, 58, [100.0, 300.0, 300.0, 380.0]);
            d.pair(WName(b"FT"), WName(b"Tx"));
            d.pair(WName(b"Ff"), 1 << 12);
            d.pair(WName(b"T"), Str(b"notes"));
            d.pair(WName(b"DA"), Str(b"/Helv 10 Tf 0 g"));
        }
        let mut c = pdf.catalog(catalog);
        c.pages(tree);
        let mut af = c.insert(WName(b"AcroForm")).dict();
        af.insert(WName(b"Fields")).array().items([50, 51, 52, 55, 56, 57, 58].map(Ref::new));
        af.insert(WName(b"DR")).dict().insert(WName(b"Font")).dict().pair(WName(b"Helv"), font);
        af.pair(WName(b"DA"), Str(b"/Helv 0 Tf 0 g"));
        af.finish();
        c.finish();
    } else {
        pdf.catalog(catalog).pages(tree);
    }
    pdf.finish()
}

/// The same kind of document, written by hand with a cross-reference
/// stream (pdf-writer writes tables).
fn make_xref_stream_doc() -> Vec<u8> {
    let content = format!("BT /F1 14 Tf 72 720 Td (Page 1) Tj 0 -30 Td ({LINE}) Tj ET");
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = b"%PDF-1.5\n".to_vec();
    let mut offsets = vec![0usize];
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref_pos = out.len();
    offsets.push(xref_pos);
    let mut data = Vec::new();
    for (i, &o) in offsets.iter().enumerate() {
        data.push(if i == 0 { 0 } else { 1 });
        data.extend_from_slice(&(o as u32).to_be_bytes());
        data.extend_from_slice(&(if i == 0 { 65535u16 } else { 0 }).to_be_bytes());
    }
    out.extend_from_slice(
        format!("6 0 obj\n<< /Type /XRef /Size 7 /W [1 4 2] /Root 1 0 R /ID [<00112233> <44556677>] /Length {} >>\nstream\n", data.len())
            .as_bytes(),
    );
    out.extend_from_slice(&data);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes());
    out
}

fn open(bytes: Vec<u8>) -> Arc<Document> {
    Document::from_bytes(Arc::new(bytes)).expect("a valid PDF")
}

/// What the renderer would draw for a page: a hash of the scene encoding.
fn page_hash(doc: &Document, page: usize) -> u64 {
    let list = doc.load_page_list(page).unwrap();
    let size = doc.page_size(page);
    let mut scene = Scene::new();
    list.encode_region(&mut scene, Rect::new(0.0, 0.0, size.width, size.height), Affine::scale(1.0));
    let e = scene.encoding();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: &[u8]| {
        for &x in b {
            h = (h ^ x as u64).wrapping_mul(0x0100_0000_01b3);
        }
    };
    eat(&e.path_tags.iter().map(|t| t.0).collect::<Vec<u8>>());
    eat(&e.path_data.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>());
    eat(&e.draw_data.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>());
    eat(&e.draw_tags.iter().flat_map(|t| t.0.to_le_bytes()).collect::<Vec<u8>>());
    h
}

/// The rectangles of characters `range` of a page's text (page space).
fn text_rects(doc: &Document, page: usize, range: std::ops::Range<usize>) -> Vec<Rect> {
    doc.page_text(page).unwrap().range_rects(range)
}

/// Check the structure of an incremental update: the original bytes are an
/// unchanged prefix, the new section's cross-reference entries point at
/// the objects, `/Prev` at the original's last section, `startxref` at the
/// new section. Returns the new section's trailer (or xref stream) dict
/// data and the object numbers it lists.
fn check_update(original: &[u8], saved: &[u8], stream: bool) -> Vec<u32> {
    assert!(saved.len() > original.len());
    assert_eq!(&saved[..original.len()], original, "the original bytes are an unchanged prefix");
    let orig_trailer = incr::read_trailer(original).unwrap();
    let t = incr::read_trailer(saved).unwrap();
    assert!(t.xref_offset > original.len(), "the new section is in the update");
    assert_eq!(t.stream, stream, "the update keeps the file's cross-reference style");
    assert_eq!(t.root, orig_trailer.root);
    assert!(t.size >= orig_trailer.size);
    if let (Some(a), Some(b)) = (&orig_trailer.id, &t.id) {
        assert_eq!(a.0, b.0, "the permanent /ID part is kept");
        assert_ne!(a.1, b.1, "the changing /ID part changes");
    }
    let tail = String::from_utf8_lossy(&saved[original.len()..]).into_owned();
    let prev = format!("/Prev {}", orig_trailer.xref_offset);
    let mut listed = Vec::new();
    if stream {
        // The xref stream is uncompressed: read its entries.
        let pdf = hayro_syntax::Pdf::new(saved.to_vec()).unwrap();
        let mut r = hayro_syntax::reader::Reader::new(saved);
        r.jump(t.xref_offset);
        let id = hayro_syntax::reader::ReaderExt::read_without_context::<ObjectIdentifier>(&mut r).unwrap();
        let xs = pdf.xref().get::<Stream<'_>>(id).expect("the xref stream is an object");
        let d = xs.dict();
        assert_eq!(d.get::<Name<'_>>(b"Type").unwrap().as_ref(), b"XRef");
        assert_eq!(d.get::<i64>(b"Prev"), Some(orig_trailer.xref_offset as i64));
        let w: Vec<i64> = d.get::<Array<'_>>(b"W").unwrap().iter::<i64>().collect();
        let index: Vec<i64> = d.get::<Array<'_>>(b"Index").unwrap().iter::<i64>().collect();
        let data = xs.decoded().unwrap();
        let row = (w[0] + w[1] + w[2]) as usize;
        let mut k = 0;
        for pair in index.chunks(2) {
            for n in pair[0]..pair[0] + pair[1] {
                let e = &data[k * row..(k + 1) * row];
                let off = e[1..1 + w[1] as usize].iter().fold(0usize, |a, &b| a << 8 | b as usize);
                assert!(saved[off..].starts_with(format!("{n} 0 obj").as_bytes()), "entry of object {n}");
                listed.push(n as u32);
                k += 1;
            }
        }
    } else {
        assert!(tail.contains(&prev), "the trailer points back at the original section");
        let x = &tail[tail.rfind("\nxref\n").unwrap() + 6..];
        let mut lines = x.lines();
        loop {
            let head = lines.next().unwrap();
            if head.starts_with("trailer") {
                break;
            }
            let mut it = head.split_whitespace();
            let (s, c): (u32, u32) = (it.next().unwrap().parse().unwrap(), it.next().unwrap().parse().unwrap());
            for n in s..s + c {
                let e = lines.next().unwrap();
                // 20 bytes with the CR LF `lines` takes off.
                assert_eq!(e.len(), 18, "a 20-byte entry: {e:?}");
                let off: usize = e[..10].parse().unwrap();
                if e.ends_with('f') {
                    continue;
                }
                assert!(saved[off..].starts_with(format!("{n} ").as_bytes()), "entry of object {n}");
                listed.push(n);
            }
        }
    }
    assert!(tail.trim_end().ends_with("%%EOF"));
    listed
}

fn page_annots<'a>(pdf: &'a hayro_syntax::Pdf, page: usize) -> Vec<Dict<'a>> {
    pdf.pages()[page].raw().get::<Array<'_>>(b"Annots").map_or_else(Vec::new, |a| a.iter::<Dict<'_>>().collect())
}

fn name_of(d: &Dict<'_>, key: &[u8]) -> Vec<u8> {
    d.get::<Name<'_>>(key).map_or_else(Vec::new, |n| n.as_ref().to_vec())
}

fn text_of(d: &Dict<'_>, key: &[u8]) -> String {
    d.get::<hayro_syntax::object::String<'_>>(key).map_or_else(String::new, |s| pdfrust_annot::obj::decode_text(s.as_bytes()))
}

#[test]
fn annotations_are_saved_as_an_incremental_update() {
    std::env::set_var("PDFRUST_AUTHOR", "Tester");
    let original = make_doc(3, false);
    let doc = open(original.clone());
    let before: Vec<u64> = (0..3).map(|p| page_hash(&doc, p)).collect();
    let mut s = EditSession::new(doc.clone()).unwrap();
    assert!(!s.is_dirty());

    // "quick" on page 2, highlighted; "lazy dog" underlined; "Page" struck out.
    let quick = LINE.find("quick").unwrap() + 7; // after "Page 2\n"
    let rects = text_rects(&doc, 1, quick..quick + 5);
    assert_eq!(rects.len(), 1);
    s.add_markup(1, Markup::Highlight, &rects, COLORS[0]).unwrap();
    let lazy = LINE.find("lazy").unwrap() + 7;
    s.add_markup(1, Markup::Underline, &text_rects(&doc, 1, lazy..lazy + 8), COLORS[4]).unwrap();
    s.add_markup(1, Markup::StrikeOut, &text_rects(&doc, 1, 0..4), COLORS[2]).unwrap();
    let note = s.add_note(0, Point::new(500.0, 100.0), "Check this", COLORS[0]).unwrap();
    let stroke: Vec<Point> = (0..20).map(|i| Point::new(100.0 + i as f64 * 5.0, 300.0 + (i as f64 * 0.7).sin() * 20.0)).collect();
    s.add_ink(0, &[stroke], COLORS[2], 2.0).unwrap();
    assert!(s.is_dirty());

    // The edited document, without saving: page 2 and page 1 look different,
    // page 3 does not; nothing is re-read from disk.
    let applied = s.apply().unwrap();
    assert_eq!(applied.pages, vec![0, 1]);
    let edited = applied.source.edited().clone();
    let shown: Vec<u64> = (0..3).map(|p| page_hash(&edited, p)).collect();
    assert_ne!(shown[0], before[0]);
    assert_ne!(shown[1], before[1]);
    assert_eq!(shown[2], before[2]);
    assert!(applied.source.is_changed(1) && !applied.source.is_changed(2));
    // The source the engine gets draws the same.
    let via_source = applied.source.load_page(1).unwrap();
    assert!(via_source.item_count() > 0);

    // Listing, hit testing, editing the note, deleting.
    let on_page = s.annotations(1);
    assert_eq!(on_page.iter().map(|a| a.subtype.as_str()).collect::<Vec<_>>(), ["Highlight", "Underline", "StrikeOut"]);
    let hl = &on_page[0];
    assert!((hl.quads[0][0].x - rects[0].x0).abs() < 0.01 && (hl.quads[0][3].y - rects[0].y1).abs() < 0.01, "{:?}", hl.quads);
    assert_eq!(hl.author, "Tester");
    assert_eq!(s.annotation_at(1, rects[0].center()).unwrap().subtype, "Highlight");
    assert!(s.annotation_at(1, Point::new(5.0, 5.0)).is_none());
    assert!(s.set_annotation_text(note, "Check this again"));
    let notes = s.annotations(0);
    assert_eq!(notes[0].contents, "Check this again");
    assert!(notes[0].is_note());
    let strike = on_page[2].id.unwrap();
    assert!(s.delete_annotation(1, strike));
    assert_eq!(s.annotations(1).len(), 2);
    let applied = s.apply().unwrap();
    assert_eq!(applied.pages, vec![1]);

    // Save and read back.
    let mut saved = original.clone();
    saved.extend_from_slice(&s.update_bytes());
    let listed = check_update(&original, &saved, false);
    let reopened = open(saved.clone());
    let pdf = reopened.pdf();
    for n in &listed {
        assert!(pdf.xref().get::<Object<'_>>(ObjectIdentifier::new(*n, 0)).is_some(), "object {n} resolves");
    }
    let a1 = page_annots(pdf, 1);
    assert_eq!(a1.len(), 2);
    let h = &a1[0];
    assert_eq!(name_of(h, b"Subtype"), b"Highlight");
    assert_eq!(h.get::<Array<'_>>(b"QuadPoints").unwrap().iter::<f64>().count(), 8);
    assert_eq!(text_of(h, b"T"), "Tester");
    assert!(text_of(h, b"M").starts_with("D:20") && text_of(h, b"CreationDate").starts_with("D:20"));
    assert_eq!(h.get::<Array<'_>>(b"C").unwrap().iter::<f32>().collect::<Vec<_>>(), vec![1.0, 0.86, 0.2]);
    let ap = h.get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").expect("an appearance stream");
    assert!(ap.decoded().unwrap().windows(1).len() > 10);
    assert_eq!(name_of(&ap.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"ExtGState").unwrap().get::<Dict<'_>>(b"GS0").unwrap(), b"BM"), b"Multiply");
    let a0 = page_annots(pdf, 0);
    // The note, its popup, the ink.
    assert_eq!(a0.iter().map(|d| name_of(d, b"Subtype")).collect::<Vec<_>>(), [b"Text".to_vec(), b"Popup".to_vec(), b"Ink".to_vec()]);
    assert!(a0[0].get::<Dict<'_>>(b"Popup").is_some(), "the note has its popup");
    assert_eq!(a0[0].get::<i64>(b"F"), Some(4 | 8 | 16), "printed, NoZoom, NoRotate");
    assert_eq!(a0[2].get::<i64>(b"F"), Some(4), "printed");
    assert!(!text_of(&a0[2], b"NM").is_empty() && text_of(&a0[2], b"M").starts_with("D:"));
    assert_eq!(text_of(&a0[0], b"Contents"), "Check this again");
    assert!(page_annots(pdf, 2).is_empty());

    // The saved file draws exactly what the edited document showed, and the
    // untouched page as before.
    let edited = s.edited_document().unwrap();
    for p in 0..3 {
        assert_eq!(page_hash(&reopened, p), page_hash(&edited, p), "page {p}");
    }
    assert_eq!(page_hash(&reopened, 2), before[2]);
    assert_ne!(page_hash(&reopened, 1), before[1]);

    // A second session on the saved file, saved again: a chain of updates.
    let mut s2 = EditSession::new(reopened.clone()).unwrap();
    assert_eq!(s2.annotations(1).len(), 2);
    s2.add_markup(2, Markup::Highlight, &text_rects(&reopened, 2, 0..4), COLORS[1]).unwrap();
    let mut saved2 = saved.clone();
    saved2.extend_from_slice(&s2.update_bytes());
    check_update(&saved, &saved2, false);
    let third = open(saved2);
    assert_eq!(page_annots(third.pdf(), 2).len(), 1);
    assert_eq!(page_annots(third.pdf(), 1).len(), 2);
    assert_ne!(page_hash(&third, 2), before[2]);
}

#[test]
fn markup_on_a_rotated_page_follows_the_text() {
    let doc = open(make_doc(3, false));
    let mut s = EditSession::new(doc.clone()).unwrap();
    // Page 3 has /Rotate 90: its own space is turned, the quads must come
    // back as the rectangles that were selected.
    let rects = text_rects(&doc, 2, 0..6);
    s.add_markup(2, Markup::Highlight, &rects, COLORS[0]).unwrap();
    let a = &s.annotations(2)[0];
    for (q, r) in a.quads.iter().zip(&rects) {
        assert!((q[0] - Point::new(r.x0, r.y0)).hypot() < 0.01, "upper left {q:?} {r:?}");
        assert!((q[3] - Point::new(r.x1, r.y1)).hypot() < 0.01, "lower right");
    }
    assert!(a.rect.contains(rects[0].center()));
    let edited = s.edited_document().unwrap();
    assert_ne!(page_hash(&edited, 2), page_hash(&doc, 2));
    assert_eq!(page_hash(&edited, 1), page_hash(&doc, 1));
}

#[test]
fn forms_are_filled_and_saved() {
    let original = make_doc(2, true);
    let doc = open(original.clone());
    let before = [page_hash(&doc, 0), page_hash(&doc, 1)];
    let mut s = EditSession::new(doc.clone()).unwrap();
    assert!(s.has_form());
    let names: Vec<(String, FieldKind)> = s.forms().fields.iter().map(|f| (f.name.clone(), f.kind)).collect();
    assert_eq!(
        names,
        [
            ("name".to_string(), FieldKind::Text),
            ("agree".into(), FieldKind::CheckBox),
            ("color".into(), FieldKind::Radio),
            ("city".into(), FieldKind::Combo),
            ("size".into(), FieldKind::List),
            ("id".into(), FieldKind::Text),
            ("notes".into(), FieldKind::Text),
        ]
    );
    let idx = |s: &mut EditSession, n: &str| s.forms().fields.iter().position(|f| f.name == n).unwrap();
    let (name, agree, color, city, size, id, notes) =
        (idx(&mut s, "name"), idx(&mut s, "agree"), idx(&mut s, "color"), idx(&mut s, "city"), idx(&mut s, "size"), idx(&mut s, "id"), idx(&mut s, "notes"));
    assert!(s.forms().fields[id].read_only());
    assert_eq!(s.forms().fields[id].value, "42");
    assert_eq!(s.forms().fields[city].options[2], ("ri".to_string(), "Rijeka".to_string()));
    assert_eq!(s.forms().fields[color].widgets.len(), 2);
    assert_eq!(s.forms().by_page[0].len(), 8);

    // Hit testing and tab order (page order, then as /Annots lists them; not
    // the read-only field).
    let (page, r) = s.widget_rect(name, 0).unwrap();
    assert_eq!(page, 0);
    assert_eq!(s.widget_at(0, r.center()), Some((name, 0)));
    let (_, rid) = s.widget_rect(id, 0).unwrap();
    assert_eq!(s.widget_at(0, rid.center()), None, "read-only");
    let order = s.tab_order();
    assert_eq!(order.first(), Some(&(name, 0)));
    assert!(!order.iter().any(|&(f, _)| f == id));
    assert_eq!(order.len(), 7);

    assert!(s.set_field_value(id, "43").is_err(), "read-only");
    s.set_field_value(name, "Čakovec (Hrvatska) \\ đ").unwrap();
    s.set_field_checked(agree, 0, true).unwrap();
    s.set_field_checked(color, 1, true).unwrap();
    s.set_field_value(city, "ri").unwrap();
    s.set_field_value(size, "M").unwrap();
    s.set_field_value(notes, "A long note that has to wrap onto several lines inside the box.\nAnd a second paragraph.").unwrap();
    assert!(s.forms().fields[agree].is_on(0));
    assert!(s.forms().fields[color].is_on(1) && !s.forms().fields[color].is_on(0));
    // A radio button with NoToggleToOff stays on.
    s.set_field_checked(color, 1, false).unwrap();
    assert!(s.forms().fields[color].is_on(1));

    let applied = s.apply().unwrap();
    assert_eq!(applied.pages, vec![0]);
    let edited = applied.source.edited().clone();
    assert_ne!(page_hash(&edited, 0), before[0]);
    assert_eq!(page_hash(&edited, 1), before[1]);

    let mut saved = original.clone();
    saved.extend_from_slice(&s.update_bytes());
    check_update(&original, &saved, false);
    let reopened = open(saved);
    assert_eq!(page_hash(&reopened, 0), page_hash(&edited, 0));
    let pdf = reopened.pdf();
    let get = |n: u32| pdf.xref().get::<Dict<'_>>(ObjectIdentifier::new(n, 0)).unwrap();
    assert_eq!(text_of(&get(50), b"V"), "Čakovec (Hrvatska) \\ đ");
    let ap = get(50).get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    let content = String::from_utf8_lossy(&ap.decoded().unwrap()).into_owned();
    assert!(content.contains("/Helv 12 Tf 0 0 1 rg"), "{content}");
    assert!(content.contains("/Tx BMC") && content.contains("Tj"), "{content}");
    let font = ap.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"Font").unwrap().get::<Dict<'_>>(b"Helv").unwrap();
    check_croatian_font(&font, &ap.decoded().unwrap(), "Čakovec (Hrvatska) \\ đ");
    assert_eq!(name_of(&get(51), b"V"), b"Yes");
    assert_eq!(name_of(&get(51), b"AS"), b"Yes");
    assert_eq!(name_of(&get(52), b"V"), b"blue");
    assert_eq!(name_of(&get(53), b"AS"), b"Off");
    assert_eq!(name_of(&get(54), b"AS"), b"blue");
    assert_eq!(text_of(&get(55), b"V"), "ri");
    let combo = get(55).get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    assert!(String::from_utf8_lossy(&combo.decoded().unwrap()).contains("(Rijeka) Tj"), "the combo shows the display text");
    assert_eq!(text_of(&get(56), b"V"), "M");
    assert_eq!(get(56).get::<Array<'_>>(b"I").unwrap().iter::<i64>().collect::<Vec<_>>(), vec![1]);
    assert_eq!(text_of(&get(57), b"V"), "42", "read-only field untouched");
    let notes_ap = get(58).get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    let lines = String::from_utf8_lossy(&notes_ap.decoded().unwrap()).matches(" Tj").count();
    assert!(lines >= 3, "multiline text wraps ({lines} lines)");

    // Read back by a new session: the values are what was set.
    let mut s2 = EditSession::new(reopened).unwrap();
    let f = &s2.forms().fields;
    assert_eq!(f[name].value, "Čakovec (Hrvatska) \\ đ");
    assert_eq!(f[agree].value, "Yes");
    assert_eq!(f[color].value, "blue");
    assert_eq!(f[city].value, "ri");
}

#[test]
fn xref_stream_files_get_an_xref_stream_update() {
    let original = make_xref_stream_doc();
    let doc = open(original.clone());
    let mut s = EditSession::new(doc.clone()).unwrap();
    assert!(!s.has_form());
    assert!(s.forms().is_empty());
    s.add_markup(0, Markup::Highlight, &text_rects(&doc, 0, 0..4), COLORS[0]).unwrap();
    let mut saved = original.clone();
    saved.extend_from_slice(&s.update_bytes());
    let listed = check_update(&original, &saved, true);
    assert!(listed.len() >= 3, "page, annotation, appearance (+ the xref stream): {listed:?}");
    let reopened = open(saved);
    assert_eq!(page_annots(reopened.pdf(), 0).len(), 1);
    assert_ne!(page_hash(&reopened, 0), page_hash(&doc, 0));
}

#[test]
fn saving_replaces_a_mapped_file_safely() {
    let dir = std::env::temp_dir().join(format!("pdfrust-annot-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("doc.pdf");
    let original = make_doc(1, false);
    std::fs::write(&path, &original).unwrap();
    let doc = Document::open(&path).unwrap();
    let mut s = EditSession::new(doc.clone()).unwrap();
    s.add_note(0, Point::new(100.0, 100.0), "x", COLORS[3]).unwrap();
    let tmp = s.write_temp(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original, "the original is not touched by writing");
    let before = page_hash(&doc, 0);
    // While the file is mapped: with POSIX rename semantics (NTFS, Windows
    // 10 and later) the rename goes through and the open document keeps
    // reading the old file, which is unlinked; elsewhere it fails and the
    // original stays as it was until the document lets go of it.
    let changes;
    match incr::replace(&tmp, &path, std::time::Duration::ZERO) {
        Ok(()) => {
            assert_eq!(page_hash(&doc, 0), before, "the open document still reads the old bytes");
            changes = s.into_changes();
            drop(doc);
        }
        Err(_) => {
            assert_eq!(std::fs::read(&path).unwrap(), original);
            changes = s.into_changes();
            drop(doc);
            incr::replace(&tmp, &path, std::time::Duration::from_secs(5)).unwrap();
        }
    }
    assert!(!tmp.exists());
    let saved = std::fs::read(&path).unwrap();
    check_update(&original, &saved, false);
    let reopened = Document::open(&path).unwrap();
    assert_eq!(page_annots(reopened.pdf(), 0).len(), 2, "the note and its popup");
    // The detached changes go onto the reopened (original) file again.
    drop(reopened);
    std::fs::write(&path, &original).unwrap();
    let again = Document::open(&path).unwrap();
    let mut s = EditSession::rebase(again, changes).unwrap();
    assert!(s.is_dirty());
    assert_eq!(s.annotations(0).len(), 1);
    assert_eq!(s.apply().unwrap().pages, vec![0]);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn encrypted_or_damaged_files_are_refused() {
    let mut bytes = make_doc(1, false);
    // No startxref at all: hayro repairs it for reading, but an update
    // cannot be chained to it.
    let p = bytes.windows(9).rposition(|w| w == b"startxref").unwrap();
    bytes.truncate(p);
    let doc = open(bytes);
    assert!(EditSession::new(doc).is_err());
}

// ----------------------------------------------------------------- helpers

/// The font of an appearance showing Croatian letters outside WinAnsi:
/// an embedded system font (Type0, Identity-H, ToUnicode), or without one
/// the standard font with real glyph names and a ToUnicode; never the old
/// overstruck accents.
fn check_croatian_font(font: &Dict<'_>, content: &[u8], text: &str) {
    let content = String::from_utf8_lossy(content);
    assert!(!content.contains(" Ts ") && !content.contains("TJ"), "no accents drawn over letters: {content}");
    let tu = font.get::<Stream<'_>>(b"ToUnicode").expect("a ToUnicode map, for copying the text");
    let tu = String::from_utf8_lossy(&tu.decoded().unwrap()).into_owned();
    for c in text.chars().filter(|c| !c.is_ascii()) {
        let hex: String = c.encode_utf16(&mut [0; 2]).iter().map(|u| format!("{u:04X}")).collect();
        assert!(tu.contains(&format!("<{hex}>")), "{c} in the ToUnicode map: {tu}");
    }
    match name_of(font, b"Subtype").as_slice() {
        b"Type0" => {
            assert_eq!(name_of(font, b"Encoding"), b"Identity-H");
            let cid = font.get::<Array<'_>>(b"DescendantFonts").unwrap().iter::<Dict<'_>>().next().unwrap();
            assert_eq!(name_of(&cid, b"Subtype"), b"CIDFontType2");
            assert!(cid.get::<Array<'_>>(b"W").is_some());
            let fd = cid.get::<Dict<'_>>(b"FontDescriptor").unwrap();
            let program = fd.get::<Stream<'_>>(b"FontFile2").expect("the subset is embedded").decoded().unwrap();
            assert_eq!(&program[..4], &[0, 1, 0, 0], "a TrueType font program");
            assert!(String::from_utf8_lossy(&name_of(font, b"BaseFont")).contains('+'), "a subset tag");
        }
        b"Type1" => {
            let enc = font.get::<Dict<'_>>(b"Encoding").expect("/Differences for the extra letters");
            let names: Vec<Vec<u8>> = enc.get::<Array<'_>>(b"Differences").unwrap().iter::<Name<'_>>().map(|n| n.as_ref().to_vec()).collect();
            assert!(!names.iter().any(|n| n == b"Eth"), "Đ is not the Icelandic Eth");
        }
        other => panic!("unexpected font {:?}", String::from_utf8_lossy(other)),
    }
}

/// A PDF of `objs` (number, body) with a cross-reference table; `trailer`
/// goes into the trailer dictionary.
fn raw_pdf(objs: &[(u32, String)], trailer: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let max = objs.iter().map(|o| o.0).max().unwrap();
    let mut offs = vec![None; max as usize + 1];
    for (n, body) in objs {
        offs[*n as usize] = Some(out.len());
        out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", max + 1).as_bytes());
    for (i, o) in offs.iter().enumerate() {
        let e = match o {
            Some(o) => format!("{o:010} 00000 n\r\n"),
            None => format!("0000000000 {:05} f\r\n", if i == 0 { 65535 } else { 0 }),
        };
        out.extend_from_slice(e.as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R {trailer} >>\nstartxref\n{x}\n%%EOF\n", max + 1).as_bytes());
    out
}

/// A one-page form: `fields` are the field tree's roots, `annots` the
/// page's widgets (and other annotations), `objs` the objects of both;
/// `form` and `catalog` go into the AcroForm and catalog dictionaries.
fn form_doc(fields: &[u32], annots: &[u32], objs: &[(u32, &str)], form: &str, catalog: &str) -> Vec<u8> {
    form_doc_with_fonts(fields, annots, objs, form, catalog, "")
}

/// [`form_doc`] with more fonts in the form's `/DR` (`fonts`: entries).
fn form_doc_with_fonts(fields: &[u32], annots: &[u32], objs: &[(u32, &str)], form: &str, catalog: &str, fonts: &str) -> Vec<u8> {
    let refs = |v: &[u32]| v.iter().map(|n| format!("{n} 0 R")).collect::<Vec<_>>().join(" ");
    let content = "BT /F1 12 Tf 72 740 Td (Form) Tj ET";
    let mut all: Vec<(u32, String)> = vec![
        (1, format!("<< /Type /Catalog /Pages 2 0 R /AcroForm 4 0 R {catalog} >>")),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        (
            3,
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [{}] >>", refs(annots)),
        ),
        (4, format!("<< /Fields [{}] /DR << /Font << /Helv 5 0 R {fonts} >> >> /DA (/Helv 0 Tf 0 g) {form} >>", refs(fields))),
        (5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()),
        (6, format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len())),
    ];
    all.extend(objs.iter().map(|(n, b)| (*n, b.to_string())));
    raw_pdf(&all, "")
}

fn field_index(s: &mut EditSession, name: &str) -> usize {
    s.forms().fields.iter().position(|f| f.name == name).unwrap_or_else(|| panic!("field {name}"))
}

fn saved_with(original: &[u8], s: &EditSession) -> Arc<Document> {
    let mut saved = original.to_vec();
    saved.extend_from_slice(&s.update_bytes());
    open(saved)
}

fn get_dict<'a>(pdf: &'a hayro_syntax::Pdf, n: u32) -> Dict<'a> {
    pdf.xref().get::<Dict<'_>>(ObjectIdentifier::new(n, 0)).unwrap_or_else(|| panic!("object {n}"))
}

fn normal_appearance(pdf: &hayro_syntax::Pdf, widget: u32) -> String {
    let ap = get_dict(pdf, widget).get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    String::from_utf8_lossy(&ap.decoded().unwrap()).into_owned()
}

const EMPTY_FORM_XOBJECT: &str = "<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Length 0 >>\nstream\n\nendstream";

// ------------------------------------------------------------------- tests

#[test]
fn indirect_field_entries_are_resolved() {
    let original = form_doc(
        &[10, 11],
        &[10, 11],
        &[
            (10, "<< /FT 20 0 R /Ff 21 0 R /T 22 0 R /DA 23 0 R /Q 24 0 R /MaxLen 25 0 R /Type /Annot /Subtype /Widget /Rect [100 700 300 720] /F 26 0 R /P 3 0 R >>"),
            (11, "<< /FT /Btn /T (cb) /Type /Annot /Subtype /Widget /Rect [100 650 112 662] /AS 27 0 R /AP 28 0 R /P 3 0 R >>"),
            (20, "/Tx"),
            (21, "0"),
            (22, "(ime)"),
            (23, "(0 g/Helv 11 Tf)"),
            (24, "2"),
            (25, "5"),
            (26, "4"),
            (27, "/Off"),
            (28, "<< /N << /Ja 29 0 R /Off 29 0 R >> >>"),
            (29, EMPTY_FORM_XOBJECT),
        ],
        "",
        "",
    );
    let doc = open(original.clone());
    let mut s = EditSession::new(doc).unwrap();
    let f = field_index(&mut s, "ime");
    let field = s.forms().fields[f].clone();
    assert_eq!(field.kind, FieldKind::Text);
    assert_eq!((field.quadding, field.max_len), (2, Some(5)));
    assert_eq!(pdfrust_annot::parse_da(field.da.as_deref().unwrap()).size, 11.0);
    assert!(!field.widgets[0].hidden);
    let cb = field_index(&mut s, "cb");
    let w = &s.forms().fields[cb].widgets[0];
    assert_eq!((w.on_state.as_deref(), w.state.as_deref()), (Some(&b"Ja"[..]), Some(&b"Off"[..])));
    s.set_field_value(f, "abcdefg").unwrap();
    assert_eq!(s.forms().fields[f].value, "abcde", "MaxLen");
    s.set_field_checked(cb, 0, true).unwrap();
    let reopened = saved_with(&original, &s);
    let pdf = reopened.pdf();
    let content = normal_appearance(pdf, 10);
    assert!(content.contains("/Helv 11 Tf"), "{content}");
    assert_eq!(name_of(&get_dict(pdf, 11), b"AS"), b"Ja");
}

#[test]
fn need_appearances_forms_get_appearances_and_the_flag_is_cleared() {
    let objs = [
        (10, "<< /FT /Tx /T (grad) /V (\\227ibenik) /Type /Annot /Subtype /Widget /Rect [100 700 300 720] /P 3 0 R >>"),
        (11, "<< /FT /Tx /T (drugo) /V (staro) /Type /Annot /Subtype /Widget /Rect [100 650 300 670] /P 3 0 R /AP << /N 29 0 R /R 30 0 R /D 31 0 R >> >>"),
        (29, EMPTY_FORM_XOBJECT),
        (30, EMPTY_FORM_XOBJECT),
        (31, EMPTY_FORM_XOBJECT),
    ];
    let original = form_doc(&[10, 11], &[10, 11], &objs, "/NeedAppearances true", "");
    // Only one field changed: the other still has no appearance, the flag stays.
    let doc = open(original.clone());
    let mut s = EditSession::new(doc.clone()).unwrap();
    assert!(s.needs_appearances());
    let drugo = field_index(&mut s, "drugo");
    let grad = field_index(&mut s, "grad");
    assert_eq!(s.forms().fields[grad].value, "Šibenik", "PDFDocEncoding read right");
    s.set_field_value(drugo, "novo").unwrap();
    let reopened = saved_with(&original, &s);
    assert_eq!(get_dict(reopened.pdf(), 4).get::<bool>(b"NeedAppearances"), Some(true));

    // Appearances made on open: not a change of the user's; saved with the
    // next change, and then the flag goes.
    let mut s = EditSession::new(doc.clone()).unwrap();
    assert_eq!(s.generate_appearances(), 2);
    assert!(!s.is_dirty(), "making appearances is not an edit");
    let applied = s.apply().unwrap();
    assert_eq!(applied.pages, vec![0]);
    assert_ne!(page_hash(applied.source.edited(), 0), page_hash(&doc, 0), "the field values are shown");
    let drugo = field_index(&mut s, "drugo");
    s.set_field_value(drugo, "novo").unwrap();
    assert!(s.is_dirty());
    let reopened = saved_with(&original, &s);
    let pdf = reopened.pdf();
    assert_eq!(get_dict(pdf, 4).get::<bool>(b"NeedAppearances"), None, "cleared once every widget has an appearance");
    assert!(normal_appearance(pdf, 10).contains("Tj"));
    let ap = get_dict(pdf, 11).get::<Dict<'_>>(b"AP").unwrap();
    assert!(ap.get::<Stream<'_>>(b"R").is_some() && ap.get::<Stream<'_>>(b"D").is_some(), "/R and /D are kept");
    assert_eq!(ap.get_ref(b"R").unwrap().obj_number, 30);
}

#[test]
fn stale_rich_text_is_removed() {
    let objs = [
        (10, "<< /FT /Tx /T (t) /V (old) /RV (<body><p>old</p></body>) /Type /Annot /Subtype /Widget /Rect [100 700 300 720] /P 3 0 R >>"),
        (12, "<< /Type /Annot /Subtype /Text /Rect [400 700 420 720] /Contents (old) /RC (<body><p>old</p></body>) /P 3 0 R >>"),
    ];
    let original = form_doc(&[10], &[10, 12], &objs, "", "");
    let mut s = EditSession::new(open(original.clone())).unwrap();
    let t = field_index(&mut s, "t");
    s.set_field_value(t, "new").unwrap();
    assert!(s.set_annotation_text((12, 0), "nova bilješka"));
    let reopened = saved_with(&original, &s);
    let pdf = reopened.pdf();
    assert!(!get_dict(pdf, 10).contains_key(b"RV"), "Acrobat would show /RV instead of /V");
    assert_eq!(text_of(&get_dict(pdf, 10), b"V"), "new");
    assert!(!get_dict(pdf, 12).contains_key(b"RC"));
    assert_eq!(text_of(&get_dict(pdf, 12), b"Contents"), "nova bilješka");
}

fn radio_doc(unison: bool) -> Vec<u8> {
    let ff = (1 << 15) | if unison { 1 << 25 } else { 0 };
    let parent = format!("<< /FT /Btn /Ff {ff} /T (r) /V /Off /Kids [14 0 R 15 0 R 16 0 R] >>");
    let w = |x: u32, st: &str| {
        format!("<< /Type /Annot /Subtype /Widget /Parent 13 0 R /Rect [{x} 600 {} 612] /AS /Off /AP << /N << /{st} 29 0 R /Off 29 0 R >> >> /P 3 0 R >>", x + 12)
    };
    let (a, b, c) = (w(100, "a"), w(130, "b"), w(160, "a"));
    form_doc(&[13], &[14, 15, 16], &[(13, &parent), (14, &a), (15, &b), (16, &c), (29, EMPTY_FORM_XOBJECT)], "", "")
}

#[test]
fn radio_buttons_toggle_off_and_honour_radios_in_unison() {
    let mut s = EditSession::new(open(radio_doc(false))).unwrap();
    let r = field_index(&mut s, "r");
    s.toggle_field(r, 0).unwrap();
    let f = s.forms().fields[r].clone();
    assert!(f.is_on(0) && !f.is_on(1));
    assert!(!f.is_on(2), "without RadiosInUnison only the chosen button is on");
    assert_eq!(f.value, "a");
    // NoToggleToOff is clear: a click on the button that is on turns it off.
    s.toggle_field(r, 0).unwrap();
    let f = s.forms().fields[r].clone();
    assert!(!f.is_on(0) && !f.is_on(2));
    assert_eq!(f.value, "Off");

    let mut s = EditSession::new(open(radio_doc(true))).unwrap();
    let r = field_index(&mut s, "r");
    s.toggle_field(r, 2).unwrap();
    let f = s.forms().fields[r].clone();
    assert!(f.is_on(0) && f.is_on(2) && !f.is_on(1), "RadiosInUnison: the same state turns on together");
}

#[test]
fn choice_fields_multi_select_top_index_and_combos() {
    let objs = [
        (17, "<< /FT /Ch /Ff 2097152 /T (l) /Opt [(a) (b) (c) (d)] /TI 1 /DA (/Helv 10 Tf 0 g) /Type /Annot /Subtype /Widget /Rect [100 500 200 560] /P 3 0 R >>"),
        (18, "<< /FT /Ch /Ff 131072 /T (k) /Opt [[(x1) (Prvi)] [(x2) (Drugi)]] /Type /Annot /Subtype /Widget /Rect [100 450 200 470] /P 3 0 R >>"),
        (19, "<< /FT /Ch /Ff 393216 /T (e) /Opt [(Zagreb) (Split)] /Type /Annot /Subtype /Widget /Rect [100 420 200 440] /P 3 0 R >>"),
    ];
    let original = form_doc(&[17, 18, 19], &[17, 18, 19], &objs, "", "");
    let mut s = EditSession::new(open(original.clone())).unwrap();
    let (l, k, e) = (field_index(&mut s, "l"), field_index(&mut s, "k"), field_index(&mut s, "e"));
    assert!(s.forms().fields[l].multi_select());
    assert_eq!(s.forms().fields[l].top_index, 1);
    s.set_field_values(l, &["c", "a"]).unwrap();
    assert_eq!(s.forms().fields[l].values, vec!["c", "a"]);
    assert!(s.set_field_value(k, "nope").is_err(), "a combo that is not editable takes its options only");
    s.set_field_value(k, "Drugi").unwrap();
    assert_eq!(s.forms().fields[k].value, "x2", "the displayed text chooses its export value");
    assert!(s.forms().fields[e].editable_combo());
    s.set_field_value(e, "Čakovec").unwrap();
    let reopened = saved_with(&original, &s);
    let pdf = reopened.pdf();
    let list = get_dict(pdf, 17);
    let v: Vec<String> = list.get::<Array<'_>>(b"V").unwrap().iter::<hayro_syntax::object::String<'_>>().map(|s| pdfrust_annot::obj::decode_text(s.as_bytes())).collect();
    assert_eq!(v, vec!["c", "a"]);
    assert_eq!(list.get::<Array<'_>>(b"I").unwrap().iter::<i64>().collect::<Vec<_>>(), vec![0, 2]);
    let content = normal_appearance(pdf, 17);
    assert!(content.contains("(b) Tj") && !content.contains("(a) Tj"), "drawn from the top index: {content}");
    assert_eq!(content.matches("re f").count(), 1, "the selected options shown (c; a is above the top): {content}");
    assert_eq!(text_of(&get_dict(pdf, 18), b"V"), "x2");
    assert_eq!(text_of(&get_dict(pdf, 19), b"V"), "Čakovec");
    let mut s2 = EditSession::new(reopened.clone()).unwrap();
    assert_eq!(s2.forms().fields[l].values, vec!["c", "a"]);
}

#[test]
fn comb_fields_use_cells_and_alignment() {
    let objs = [(30, "<< /FT /Tx /Ff 16777216 /MaxLen 6 /Q 2 /T (oib) /DA (/Helv 10 Tf 0 g) /Type /Annot /Subtype /Widget /Rect [100 400 220 420] /P 3 0 R >>")];
    let original = form_doc(&[30], &[30], &objs, "", "");
    let mut s = EditSession::new(open(original.clone())).unwrap();
    let f = field_index(&mut s, "oib");
    assert!(s.forms().fields[f].comb());
    s.set_field_value(f, "123").unwrap();
    let reopened = saved_with(&original, &s);
    let content = normal_appearance(reopened.pdf(), 30);
    let first_td = content.lines().find(|l| l.ends_with(" Td")).unwrap();
    let x: f64 = first_td.split_whitespace().next().unwrap().parse().unwrap();
    // 6 cells of 20: right-aligned, "1" is in the fourth cell.
    assert!((60.0..80.0).contains(&x), "{content}");
    assert_eq!(content.matches(" Tj").count(), 3, "one string per cell");
}

#[test]
fn notes_on_turned_pages_are_not_turned_twice() {
    let original = make_doc(3, false);
    let doc = open(original.clone());
    let mut s = EditSession::new(doc).unwrap();
    let at = Point::new(200.0, 150.0);
    let id = s.add_note(2, at, "Bilješka", COLORS[0]).unwrap();
    let a = s.annotations(2).into_iter().find(|a| a.id == Some(id)).unwrap();
    assert!(a.hit(at), "the note is where it was put, upright: {:?}", a.rect);
    assert!((a.rect.width() - 20.0).abs() < 1e-6 && (a.rect.height() - 20.0).abs() < 1e-6);
    let reopened = saved_with(&original, &s);
    let pdf = reopened.pdf();
    let annots = page_annots(pdf, 2);
    let note = &annots[0];
    assert_eq!(note.get::<i64>(b"F").unwrap() & 16, 16, "NoRotate");
    let ap = note.get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    assert!(ap.dict().get::<Array<'_>>(b"Matrix").is_none(), "the appearance is not turned as well");
    let r: Vec<f64> = note.get::<Array<'_>>(b"Rect").unwrap().iter::<f64>().collect();
    assert!((r[2] - r[0] - 20.0).abs() < 1e-6 && (r[3] - r[1] - 20.0).abs() < 1e-6, "{r:?}");
    // Page 3 is turned by 90 degrees: the upper left corner as shown is the
    // upper left corner of /Rect.
    let geo = *s.page(2).unwrap();
    let corner = geo.to_page * Point::new(r[0], r[3]);
    assert!((corner - Point::new(190.0, 140.0)).hypot() < 1e-6, "{corner:?}");
    assert_eq!(text_of(note, b"Contents"), "Bilješka");
    assert_eq!(name_of(&annots[1], b"Subtype"), b"Popup");
}

#[test]
fn deleted_and_replaced_objects_are_not_saved() {
    let original = make_doc(1, false);
    let mut s = EditSession::new(open(original.clone())).unwrap();
    let id = s.add_note(0, Point::new(100.0, 100.0), "x", COLORS[0]).unwrap();
    assert_eq!(s.object_count(), 4, "page, note, appearance, popup");
    assert!(s.delete_annotation(0, id));
    assert_eq!(s.object_count(), 1, "only the page (its /Annots) is left");
    let update = String::from_utf8_lossy(&s.update_bytes()).into_owned();
    assert!(!update.contains("/Popup") && !update.contains("/Text"), "{update}");

    // Typing into a field again and again: the same number of objects.
    let original = make_doc(1, true);
    let mut s = EditSession::new(open(original)).unwrap();
    let name = field_index(&mut s, "name");
    s.set_field_value(name, "Đurđevac č").unwrap();
    let after_one = s.object_count();
    for t in ["Đurđevac ć", "Žminj đ", "Čačak ž"] {
        s.set_field_value(name, t).unwrap();
    }
    assert_eq!(s.object_count(), after_one, "the old appearance's font objects are gone");
}

#[test]
fn field_fonts_keep_their_family_and_style() {
    let objs = [
        (10, "<< /FT /Tx /T (b) /DA (/TiBo 12 Tf 0 g) /Type /Annot /Subtype /Widget /Rect [100 700 300 720] /P 3 0 R >>"),
        (11, "<< /FT /Tx /T (own) /DA (/F9 10 Tf 0 g) /Type /Annot /Subtype /Widget /Rect [100 650 300 670] /P 3 0 R >>"),
        (40, "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Bold >>"),
        (41, &format!("<< /Type /Font /Subtype /TrueType /BaseFont /MojFont /FirstChar 32 /LastChar 126 /Widths [{}] /Encoding /WinAnsiEncoding >>", vec!["500"; 95].join(" "))),
    ];
    let fixed = form_doc_with_fonts(&[10, 11], &[10, 11], &objs, "", "", "/TiBo 40 0 R /F9 41 0 R");
    let mut s = EditSession::new(open(fixed.clone())).unwrap();
    let (b, own) = (field_index(&mut s, "b"), field_index(&mut s, "own"));
    s.set_field_value(b, "Bold text").unwrap();
    s.set_field_value(own, "Hello").unwrap();
    let reopened = saved_with(&fixed, &s);
    let pdf = reopened.pdf();
    let res = |w: u32, name: &[u8]| {
        let ap = get_dict(pdf, w).get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
        let fonts = ap.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"Font").unwrap();
        (fonts.get_ref(name).map(|r| r.obj_number), fonts.get::<Dict<'_>>(name).map(|d| name_of(&d, b"BaseFont")))
    };
    assert_eq!(res(10, b"TiBo").1.as_deref(), Some(&b"Times-Bold"[..]), "bold Times, not Helvetica");
    assert_eq!(res(11, b"F9").0, Some(41), "the form's own font is used as it is");
}

#[test]
fn signed_and_certified_documents_are_reported() {
    let objs = [
        (10, "<< /FT /Sig /T (potpis) /V 50 0 R /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /P 3 0 R >>"),
        (50, "<< /Type /Sig /Filter /Adobe.PPKLite /Reference [<< /Type /SigRef /TransformMethod /DocMDP /TransformParams << /Type /TransformParams /P 1 /V /1.2 >> >>] /Contents <00> /ByteRange [0 0 0 0] >>"),
    ];
    let original = form_doc(&[10], &[10], &objs, "/SigFlags 3", "/Perms << /DocMDP 50 0 R >>");
    let s = EditSession::new(open(original)).unwrap();
    let sig = s.signatures();
    assert!(s.is_signed());
    assert_eq!(sig.count, 1);
    assert!(sig.flagged);
    assert_eq!(s.doc_mdp(), Some(1));
    assert!(!sig.allows_form_filling() && !sig.allows_annotations());
    let plain = EditSession::new(open(make_doc(1, true))).unwrap();
    assert!(!plain.is_signed());
    assert_eq!(plain.doc_mdp(), None);
}

#[test]
fn empty_signature_fields_are_not_signatures() {
    // An empty signature field with SignaturesExist set (as many writers
    // leave it): not signed.
    let objs = [(10, "<< /FT /Sig /T (potpis) /Type /Annot /Subtype /Widget /Rect [100 100 200 150] /P 3 0 R >>")];
    let s = EditSession::new(open(form_doc(&[10], &[10], &objs, "/SigFlags 3", ""))).unwrap();
    let sig = s.signatures();
    assert!(sig.flagged && sig.signatures_exist_flag(), "the raw flag is still reported");
    assert_eq!(sig.count, 0);
    assert!(!s.is_signed(), "an empty signature field is not a signature");
    assert_eq!(s.doc_mdp(), None);

    // A /V that is not a signature dictionary (no /Contents, another /Type).
    let objs = [
        (10, "<< /FT /Sig /T (a) /V 50 0 R /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /P 3 0 R >>"),
        (11, "<< /FT /Sig /T (b) /V 51 0 R /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /P 3 0 R >>"),
        (50, "<< /Type /Sig /Filter /Adobe.PPKLite >>"),
        (51, "<< /Type /Font /Contents <00> >>"),
    ];
    let s = EditSession::new(open(form_doc(&[10, 11], &[10, 11], &objs, "/SigFlags 1", ""))).unwrap();
    assert!(!s.is_signed());

    // A field with a signature value: signed (also without /Type, and a
    // document time stamp).
    for v in ["<< /Type /Sig /Filter /Adobe.PPKLite /Contents <3082> /ByteRange [0 1 2 3] >>", "<< /Filter /Adobe.PPKLite /Contents <30> >>", "<< /Type /DocTimeStamp /Contents <30> >>"] {
        let objs = [(10, "<< /FT /Sig /T (potpis) /V 50 0 R /Type /Annot /Subtype /Widget /Rect [0 0 0 0] /P 3 0 R >>"), (50, v)];
        let s = EditSession::new(open(form_doc(&[10], &[10], &objs, "", ""))).unwrap();
        assert!(s.is_signed(), "{v}");
        assert_eq!(s.signatures().count, 1);
        assert!(!s.signatures().flagged);
        assert_eq!(s.doc_mdp(), None, "signed, not certified");
    }
}

#[test]
fn text_is_normalized_and_croatian_letters_survive() {
    let original = make_doc(1, true);
    let mut s = EditSession::new(open(original.clone())).unwrap();
    let name = field_index(&mut s, "name");
    // Decomposed: C + combining caron, d + combining ... (đ has no
    // decomposition; Ž as Z + caron).
    s.set_field_value(name, "C\u{30c}akovec Z\u{30c}upanja đ Đ ć").unwrap();
    assert_eq!(s.forms().fields[name].value, "Čakovec Županja đ Đ ć");
    let reopened = saved_with(&original, &s);
    let pdf = reopened.pdf();
    assert_eq!(text_of(&get_dict(pdf, 50), b"V"), "Čakovec Županja đ Đ ć");
    let ap = get_dict(pdf, 50).get::<Dict<'_>>(b"AP").unwrap().get::<Stream<'_>>(b"N").unwrap();
    let font = ap.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"Font").unwrap().get::<Dict<'_>>(b"Helv").unwrap();
    check_croatian_font(&font, &ap.decoded().unwrap(), "Čakovec Županja đ Đ ć");
}

/// Writes sample documents (annotated, form filled) to `PDFRUST_EDIT_OUT`
/// for looking at them in other readers.
#[test]
#[ignore]
fn write_samples() {
    let Some(dir) = std::env::var_os("PDFRUST_EDIT_OUT") else { return };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let original = make_doc(3, true);
    std::fs::write(dir.join("form-blank.pdf"), &original).unwrap();
    let doc = open(original.clone());
    let mut s = EditSession::new(doc.clone()).unwrap();
    let idx = |s: &mut EditSession, n: &str| s.forms().fields.iter().position(|f| f.name == n).unwrap();
    let f = idx(&mut s, "name");
    s.set_field_value(f, "Čakovec (Hrvatska) đ").unwrap();
    let f = idx(&mut s, "agree");
    s.set_field_checked(f, 0, true).unwrap();
    let f = idx(&mut s, "color");
    s.set_field_checked(f, 1, true).unwrap();
    let f = idx(&mut s, "city");
    s.set_field_value(f, "ri").unwrap();
    let f = idx(&mut s, "size");
    s.set_field_value(f, "M").unwrap();
    let f = idx(&mut s, "notes");
    s.set_field_value(f, "A long note that has to wrap onto several lines inside the box.\nŠ Ž š ž é Č ć đ Đ ł ő").unwrap();
    let quick = LINE.find("quick").unwrap() + 7;
    s.add_markup(0, Markup::Highlight, &text_rects(&doc, 0, quick..quick + 11), COLORS[0]).unwrap();
    s.add_markup(1, Markup::Underline, &text_rects(&doc, 1, quick..quick + 11), COLORS[4]).unwrap();
    s.add_markup(1, Markup::StrikeOut, &text_rects(&doc, 1, 0..6), COLORS[2]).unwrap();
    s.add_markup(2, Markup::Highlight, &text_rects(&doc, 2, quick..quick + 11), COLORS[1]).unwrap();
    s.add_note(0, Point::new(520.0, 60.0), "A note", COLORS[0]).unwrap();
    s.add_note(2, Point::new(100.0, 100.0), "On a turned page", COLORS[3]).unwrap();
    let stroke: Vec<Point> = (0..40).map(|i| Point::new(100.0 + i as f64 * 6.0, 600.0 + (i as f64 * 0.4).sin() * 25.0)).collect();
    s.add_ink(1, &[stroke], COLORS[2], 2.0).unwrap();
    let mut saved = original;
    saved.extend_from_slice(&s.update_bytes());
    std::fs::write(dir.join("form-filled.pdf"), &saved).unwrap();
}

/// How long the changed page of a print file takes to show again, with the
/// old content kept (its images still decoded) and without.
/// `PDFRUST_COMPARE_PDF=<pdf> cargo test --release -p pdfrust-annot -- --ignored --nocapture reload_cost`
#[test]
#[ignore]
fn reload_cost_of_an_edited_print_page() {
    let Some(path) = std::env::var_os("PDFRUST_COMPARE_PDF").map(std::path::PathBuf::from) else {
        eprintln!("skipped: set PDFRUST_COMPARE_PDF to a print file");
        return;
    };
    let path = path.as_path();
    if !path.exists() {
        eprintln!("skipped: {} missing", path.display());
        return;
    }
    for keep in [true, false] {
        let doc = Document::open(path).unwrap();
        let t = std::time::Instant::now();
        let old = doc.load_page_list(0).unwrap();
        let first = t.elapsed();
        let mut s = EditSession::new(doc.clone()).unwrap();
        s.add_note(0, Point::new(300.0, 300.0), "x", COLORS[0]).unwrap();
        let applied = s.apply().unwrap();
        if keep {
            applied.source.keep_until_loaded(0, old.clone());
        }
        drop(old);
        let t = std::time::Instant::now();
        let page = applied.source.load_page(0).unwrap();
        println!(
            "keep {keep}: first load {:.0} ms, edited page {:.0} ms ({} items), decodes {}",
            first.as_secs_f64() * 1e3,
            t.elapsed().as_secs_f64() * 1e3,
            page.item_count(),
            doc.image_decodes()
        );
        assert_eq!(applied.source.kept(), 0, "the old content is let go once loaded");
    }
}

/// A `/UserUnit 2` page with MediaBox [0 0 100 200]: 200 x 400 pt as shown.
/// What is placed at a page-space point (points, the unit applied) is
/// written at user space = page space / 2 (y up) and found again there;
/// widgets are hit where they are shown.
#[test]
fn user_unit_pages_place_and_hit_annotations_under_the_cursor() {
    let objs: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [10 0 R] /DA (/Helv 0 Tf 0 g) >> >>".into()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into()),
        (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /UserUnit 2 /Contents 4 0 R /Annots [10 0 R] >>".into()),
        (4, "<< /Length 0 >>\nstream\n\nendstream".into()),
        (10, "<< /FT /Tx /T (t) /DA (/Helv 6 Tf 0 g) /Type /Annot /Subtype /Widget /Rect [10 150 60 170] /P 3 0 R >>".into()),
    ];
    let original = raw_pdf(&objs, "");
    let doc = open(original.clone());
    let size = doc.page_size(0);
    assert!((size.width - 200.0).abs() < 1e-6 && (size.height - 400.0).abs() < 1e-6, "{size:?}");
    let mut s = EditSession::new(doc.clone()).unwrap();
    let geo = *s.page(0).unwrap();
    assert_eq!(geo.unit, 2.0);
    assert_eq!(geo.size, (200.0, 400.0), "the session's page space is the document's");
    let near = |a: Point, b: Point| (a - b).hypot() < 1e-6;
    assert!(near(geo.to_user(Point::new(40.0, 80.0)), Point::new(20.0, 160.0)));

    // The widget [10 150 60 170] is shown at x 20..120, y 60..100.
    let (_, wr) = s.widget_rect(0, 0).unwrap();
    assert!((wr.x0 - 20.0).abs() < 1e-6 && (wr.y0 - 60.0).abs() < 1e-6 && (wr.x1 - 120.0).abs() < 1e-6 && (wr.y1 - 100.0).abs() < 1e-6, "{wr:?}");
    assert_eq!(s.widget_at(0, Point::new(110.0, 90.0)), Some((0, 0)));
    assert_eq!(s.widget_at(0, Point::new(55.0, 85.0)), Some((0, 0)), "inside as shown, outside the unscaled /Rect");
    assert_eq!(s.widget_at(0, Point::new(30.0, 70.0)), Some((0, 0)));
    assert_eq!(s.widget_at(0, Point::new(130.0, 90.0)), None);

    // Ink: two points in page space, 2 pt wide as shown.
    let ink = s.add_ink(0, &[vec![Point::new(40.0, 80.0), Point::new(140.0, 300.0)]], COLORS[2], 2.0).unwrap();
    // Note centred at (100, 200), 20 pt as shown.
    let at = Point::new(100.0, 200.0);
    let note = s.add_note(0, at, "x", COLORS[0]).unwrap();
    // Highlight of a page-space rectangle.
    let hl = s.add_markup(0, Markup::Highlight, &[Rect::new(20.0, 340.0, 120.0, 360.0)], COLORS[0]).unwrap();

    let reopened = saved_with(&original, &s);
    let pdf = reopened.pdf();
    let annots = page_annots(pdf, 0);
    let by_subtype = |t: &[u8]| annots.iter().find(|a| name_of(a, b"Subtype") == t).unwrap().clone();
    let nums = |d: &Dict<'_>, k: &[u8]| -> Vec<f64> { d.get::<Array<'_>>(k).unwrap().iter::<f64>().collect() };
    let close = |a: &[f64], b: &[f64]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3);

    let i = by_subtype(b"Ink");
    let list: Vec<f64> = i.get::<Array<'_>>(b"InkList").unwrap().iter::<Array<'_>>().next().unwrap().iter::<f64>().collect();
    assert!(close(&list, &[20.0, 160.0, 70.0, 50.0]), "user space = page space / 2: {list:?}");
    let w = i.get::<Dict<'_>>(b"BS").unwrap().get::<f64>(b"W").unwrap();
    assert!((w - 1.0).abs() < 1e-6, "2 pt as shown is 1 unit: {w}");
    assert!(close(&nums(&i, b"Rect"), &[19.0, 49.0, 71.0, 161.0]), "{:?}", nums(&i, b"Rect"));

    let n = by_subtype(b"Text");
    assert!(close(&nums(&n, b"Rect"), &[45.0, 95.0, 55.0, 105.0]), "{:?}", nums(&n, b"Rect"));

    let h = by_subtype(b"Highlight");
    let q = nums(&h, b"QuadPoints");
    let (xs, ys): (Vec<f64>, Vec<f64>) = (q.iter().step_by(2).copied().collect(), q.iter().skip(1).step_by(2).copied().collect());
    let span = |v: &[f64]| (v.iter().copied().fold(f64::INFINITY, f64::min), v.iter().copied().fold(f64::NEG_INFINITY, f64::max));
    assert_eq!(span(&xs), (10.0, 60.0), "{q:?}");
    assert_eq!(span(&ys), (20.0, 30.0), "{q:?}");

    // Read back: hit-testing at the page-space points where they were put.
    let s2 = EditSession::new(reopened.clone()).unwrap();
    let found = |p: Point| s2.annotation_at(0, p).map(|a| a.subtype);
    assert_eq!(found(at).as_deref(), Some("Text"), "the note is under the cursor");
    let a = s2.annotations(0).into_iter().find(|a| a.subtype == "Text").unwrap();
    assert!((a.rect.width() - 20.0).abs() < 1e-6 && (a.rect.height() - 20.0).abs() < 1e-6, "{:?}", a.rect);
    assert!(near(a.rect.center(), at), "{:?}", a.rect);
    assert_eq!(found(Point::new(70.0, 350.0)).as_deref(), Some("Highlight"));
    let hl_info = s2.annotations(0).into_iter().find(|a| a.subtype == "Highlight").unwrap();
    assert!(hl_info.quads.iter().flatten().all(|p| (p.x - 20.0).abs() < 1e-6 || (p.x - 120.0).abs() < 1e-6), "{:?}", hl_info.quads);
    assert_eq!(found(Point::new(40.0, 80.0)).as_deref(), Some("Ink"));
    let ink_info = s2.annotations(0).into_iter().find(|a| a.subtype == "Ink").unwrap();
    assert!(ink_info.rect.contains(Point::new(140.0, 300.0)) && !ink_info.rect.contains(Point::new(150.0, 310.0)), "{:?}", ink_info.rect);
    let _ = (ink, note, hl);
}
