//! The tools that write through the editing writer (organize, replace
//! pages, page boxes, stamps, bookmarks, appended images) keep the input's
//! encryption with `OutputSecurity::Keep`, and can be linearized; the page
//! box accessor and the resize without scaling.

use std::path::{Path, PathBuf};

use pdfrust_edit::*;

fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-edit-keep-output");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// Two pages of 200 x 300 points (the second with a trim box), classic
/// table.
fn sample() -> PathBuf {
    let objs: [(u32, &str, Option<&[u8]>); 7] = [
        (1, "<< /Type /Catalog /Pages 2 0 R >>", None),
        (2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>", None),
        (3, "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 7 0 R >> >> >>", None),
        (4, "<< /Type /Page /Parent 2 0 R /Contents 6 0 R /TrimBox [10 10 190 290] /Resources << /Font << /F1 7 0 R >> >> >>", None),
        (5, "<< >>", Some(b"BT /F1 12 Tf 20 100 Td (Page one) Tj ET")),
        (6, "<< >>", Some(b"BT /F1 12 Tf 20 100 Td (Page two) Tj ET")),
        (7, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>", None),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = vec![0usize; 8];
    for (n, body, data) in objs {
        offsets[n as usize] = out.len();
        match data {
            Some(d) => {
                let dict = body.trim_end().strip_suffix(">>").unwrap();
                out.extend_from_slice(format!("{n} 0 obj\n{dict} /Length {} >>\nstream\n", d.len()).as_bytes());
                out.extend_from_slice(d);
                out.extend_from_slice(b"\nendstream\nendobj\n");
            }
            None => out.extend_from_slice(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes()),
        }
    }
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 8\n0000000000 65535 f\r\n");
    for o in &offsets[1..] {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    // A file of its own per call: tests run in parallel and hold their
    // inputs open (memory-mapped).
    let path = tmp(&format!("plain-{}.pdf", unique()));
    std::fs::write(&path, out).unwrap();
    path
}

fn unique() -> usize {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The sample encrypted with AES-256, user password "user", owner "owner",
/// copying not allowed.
fn encrypted() -> PathBuf {
    let src = sample();
    let out = tmp(&format!("encrypted-{}.pdf", unique()));
    let mut e = Encryption::new(Algorithm::Aes256, "user", "owner");
    e.permissions.copy = false;
    protect(Doc::open(&src).unwrap(), &out, &e, &Options::default(), &Progress::new()).unwrap();
    out
}

fn opts() -> Options {
    Options { password: Some("user".into()), ..Options::default() }
}

fn keep() -> Output {
    Output { security: OutputSecurity::Keep, ..Output::default() }
}

/// The file at `p` is encrypted as the sample: it needs the user password,
/// which opens it, and copying is still not allowed.
fn still_protected(p: &Path) -> Doc {
    assert!(matches!(Doc::open(p), Err(EditError::Password(_))), "{} opens without a password", p.display());
    let d = Doc::open_with(p, Some("user")).unwrap();
    let info = security_info(&d).expect("encrypted");
    assert_eq!(info.cipher, "AES-256");
    assert!(!info.permissions.copy && info.permissions.print);
    d
}

#[test]
fn organize_and_replace_keep_the_encryption() {
    let src = encrypted();
    let out = tmp("organized.pdf");
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    let o = organize_out(vec![doc], &[PageRef::new(0, 1), PageRef::new(0, 0)], &out, &opts(), &keep(), &Progress::new()).unwrap();
    assert!(!o.decrypted);
    let d = still_protected(&out);
    assert_eq!(d.page_count(), 2);
    assert_eq!(page_boxes(&d, 0).unwrap().trim, Some([10.0, 10.0, 190.0, 290.0]), "page two first");
    // The default still decrypts.
    let plain = tmp("organized-plain.pdf");
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    assert!(organize(vec![doc], &[PageRef::new(0, 0)], &plain, &opts(), &Progress::new()).unwrap().decrypted);
    assert!(!Doc::open(&plain).unwrap().is_encrypted());

    let out = tmp("replaced.pdf");
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    replace_pages_out(doc, None, &[(0, 1)], &out, &opts(), &keep(), &Progress::new()).unwrap();
    assert_eq!(still_protected(&out).page_count(), 2);
}

#[test]
fn stamps_and_bookmarks_keep_the_encryption() {
    let src = encrypted();
    let out = tmp("stamped.pdf");
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    let o = add_watermark_out(doc, &Watermark::text("DRAFT"), &out, &opts(), &keep(), &Progress::new()).unwrap();
    assert_eq!(o.stamped, 2);
    // The stamp's own streams are encrypted too: read back, they are found.
    let d = still_protected(&out);
    assert_eq!(find_stamps(&d).len(), 2);

    let out = tmp("outline.pdf");
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    write_outline_out(doc, &[Bookmark::new("Začetak", 0), Bookmark::new("Two", 1)], &out, &opts(), &keep(), &Progress::new()).unwrap();
    let d = still_protected(&out);
    let tree = read_outline(&d);
    assert_eq!(tree.iter().map(|b| b.title.as_str()).collect::<Vec<_>>(), ["Začetak", "Two"]);
}

#[test]
fn boxes_keep_the_encryption_and_linearize() {
    let src = encrypted();
    let out = tmp("boxes.pdf");
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    let output = Output { linearize: true, ..keep() };
    set_boxes_out(doc, &[0], &[(PageBox::Crop, BoxSpec::Rect([0.0, 0.0, 100.0, 100.0]))], &out, &opts(), &output, &Progress::new()).unwrap();
    let d = still_protected(&out);
    assert_eq!(page_boxes(&d, 0).unwrap().crop, Some([0.0, 0.0, 100.0, 100.0]));
    drop(d);
    let data = std::fs::read(&out).unwrap();
    check_linearization(&data, "user").unwrap_or_else(|e| panic!("not linearized: {e:?}"));

    let out = tmp("nup.pdf");
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    n_up_out(doc, &[0, 1], &NUp::preset(2, paper::A4), &out, &opts(), &keep(), &Progress::new()).unwrap();
    assert_eq!(still_protected(&out).page_count(), 1);
}

#[test]
fn page_boxes_and_resizing_without_scaling() {
    let src = sample();
    let d = Doc::open(&src).unwrap();
    let b = page_boxes(&d, 0).unwrap();
    assert_eq!(b.media, [0.0, 0.0, 200.0, 300.0]);
    assert_eq!((b.crop, b.trim, b.bleed, b.art), (None, None, None, None));
    assert_eq!(b.effective(PageBox::Bleed), b.media);
    let b = page_boxes(&d, 1).unwrap();
    assert_eq!(b.trim, Some([10.0, 10.0, 190.0, 290.0]));
    assert_eq!(b.effective(PageBox::Trim), [10.0, 10.0, 190.0, 290.0]);
    assert!(page_boxes(&d, 2).is_none());

    let out = tmp("resized.pdf");
    resize_pages_out(d, &[0], (400.0, 400.0), ResizeFit::Centre, &out, &Options::default(), &Output::default(), &Progress::new()).unwrap();
    let r = Doc::open(&out).unwrap();
    assert_eq!(r.page_size(0), Some((400.0, 400.0)));
    assert_eq!(r.page_size(1), Some((200.0, 300.0)));
}

#[test]
fn organized_pages_can_take_the_content_of_others() {
    let src = sample();
    let marked = tmp("marked.pdf");
    write_outline(Doc::open(&src).unwrap(), &[Bookmark::new("One", 0), Bookmark::new("Two", 1)], &marked, &Options::default(), &Progress::new())
        .unwrap();
    let out = tmp("content-from.pdf");
    let first = PageRef { content_from: Some((0, 1)), ..PageRef::new(0, 0) };
    organize(vec![Doc::open(&marked).unwrap()], &[first, PageRef::new(0, 1)], &out, &Options::default(), &Progress::new()).unwrap();
    let d = Doc::open(&out).unwrap();
    // Page 1 shows page 2 (its trim box) and keeps its bookmark.
    assert_eq!(page_boxes(&d, 0).unwrap().trim, Some([10.0, 10.0, 190.0, 290.0]));
    let tree = read_outline(&d);
    assert_eq!(tree.iter().map(|b| (b.title.as_str(), b.page())).collect::<Vec<_>>(), [("One", Some(0)), ("Two", Some(1))]);
    let bad = PageRef { content_from: Some((0, 9)), ..PageRef::new(0, 0) };
    assert!(organize(vec![Doc::open(&marked).unwrap()], &[bad], &out, &Options::default(), &Progress::new()).is_err());
}

#[test]
fn split_parts_keep_the_encryption() {
    let src = encrypted();
    let dir = tmp("parts");
    let _ = std::fs::remove_dir_all(&dir);
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    let parts = parts_every(&doc, 1);
    let o = split_parts_out(doc, &parts, &dir, &opts(), &keep(), &Progress::new()).unwrap();
    assert_eq!(o.files.len(), 2);
    assert!(!o.decrypted);
    for f in &o.files {
        assert_eq!(still_protected(f).page_count(), 1);
    }
}

#[test]
fn split_by_size_keeps_the_encryption() {
    let src = encrypted();
    let dir = tmp("by-size");
    let _ = std::fs::remove_dir_all(&dir);
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    // Tiny parts: one page each.
    let o = split_by_size_out(doc, 1, &dir, &opts(), &keep(), &Progress::new()).unwrap();
    assert_eq!(o.files.len(), 2);
    assert!(!o.decrypted);
    for f in &o.files {
        assert_eq!(still_protected(f).page_count(), 1);
    }
    // The default still decrypts.
    let dir = tmp("by-size-plain");
    let _ = std::fs::remove_dir_all(&dir);
    let o = split_by_size(Doc::open_with(&src, Some("user")).unwrap(), 1, &dir, &opts(), &Progress::new()).unwrap();
    assert!(o.decrypted);
    assert!(!Doc::open(&o.files[0]).unwrap().is_encrypted());
}

/// An RGB PNG of `w` x `h`, all red.
fn red_png(name: &str, w: u32, h: u32) -> PathBuf {
    let path = tmp(name);
    let mut data = Vec::new();
    {
        let mut e = png::Encoder::new(&mut data, w, h);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().unwrap();
        let px: Vec<u8> = (0..w * h).flat_map(|_| [255u8, 0, 0]).collect();
        wr.write_image_data(&px).unwrap();
    }
    std::fs::write(&path, data).unwrap();
    path
}

/// Blank and image pages straight from the page list (no one-page
/// documents), turned, in an encrypted document that stays encrypted.
#[test]
fn organize_makes_blank_and_image_pages() {
    let src = encrypted();
    let img = red_png("red.png", 40, 20);
    let out = tmp("organized-new-pages.pdf");
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    let list = [
        PageRef::new(0, 0),
        PageRef::blank(0, (300.0, 400.0)),
        PageRef::image(0, &img, ImageFit::Page { size: (500.0, 250.0), margin: 10.0, orient: false }),
        PageRef { rotate: 90, ..PageRef::blank(0, (100.0, 50.0)) },
        PageRef::new(0, 1),
    ];
    organize_out(vec![doc], &list, &out, &opts(), &keep(), &Progress::new()).unwrap();
    let d = still_protected(&out);
    assert_eq!(d.page_count(), 5);
    assert_eq!(d.page_size(1), Some((300.0, 400.0)));
    assert_eq!(d.page_size(2), Some((500.0, 250.0)));
    assert_eq!(d.page_rotation(3), Some(90));
    assert!(is_blank_page(&d, 1));
    assert!(!is_blank_page(&d, 2), "the image is drawn");
    assert_eq!(page_boxes(&d, 4).unwrap().trim, Some([10.0, 10.0, 190.0, 290.0]), "the document's pages around them");
    let images = page_images(&d, 2);
    assert_eq!(images.len(), 1);
    // A missing image file is an error, not a blank page.
    let bad = [PageRef::image(0, tmp("missing.png"), ImageFit::default())];
    assert!(organize(vec![Doc::open(sample()).unwrap()], &bad, &tmp("bad.pdf"), &Options::default(), &Progress::new()).is_err());
}

/// `{pages}` given for a preview; a watermark and a header in layers of
/// their own (optional content the viewer can hide), encrypted too.
#[test]
fn stamp_total_pages_and_layers() {
    let src = sample();
    let out = tmp("hf-total.pdf");
    let hf = HeaderFooter::page_numbers("{page} / {pages}", 1);
    let more = StampOptions { total_pages: Some(42), ..StampOptions::default() };
    add_header_footer_ex(Doc::open(&src).unwrap(), &hf, &more, &out, &Options::default(), &Output::default(), &Progress::new()).unwrap();
    let text = pdfrust_scene::Document::open(&out).unwrap().page_text(1).unwrap().text();
    assert!(text.contains("2 / 42"), "{text:?}");

    let src = encrypted();
    let out = tmp("wm-layer.pdf");
    let more = StampOptions { layer: Some("Vodeni žig".into()), ..StampOptions::default() };
    let doc = Doc::open_with(&src, Some("user")).unwrap();
    add_watermark_ex(doc, &Watermark::text("NACRT"), &more, &out, &opts(), &keep(), &Progress::new()).unwrap();
    let d = still_protected(&out);
    assert_eq!(find_stamps(&d).len(), 2, "still found as stamps");
    drop(d);
    let bytes = std::fs::read(&out).unwrap();
    let pdf = hayro_syntax::Pdf::new_with_password(bytes, "user").unwrap();
    let xref = pdf.xref();
    let cat = xref.get::<hayro_syntax::object::Dict<'_>>(xref.root_id()).unwrap();
    let ocp = cat.get::<hayro_syntax::object::Dict<'_>>(b"OCProperties").expect("layers");
    let ocgs = ocp.get::<hayro_syntax::object::Array<'_>>(b"OCGs").unwrap();
    let ocg: Vec<hayro_syntax::object::Dict<'_>> = ocgs.iter::<hayro_syntax::object::Dict<'_>>().collect();
    assert_eq!(ocg.len(), 1);
    let name = ocg[0].get::<hayro_syntax::object::String<'_>>(b"Name").unwrap();
    let units: Vec<u16> = name.chunks(2).skip(1).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    assert_eq!(String::from_utf16(&units).unwrap(), "Vodeni žig", "decrypted, UTF-16");
    let d = ocp.get::<hayro_syntax::object::Dict<'_>>(b"D").unwrap();
    assert_eq!(d.get::<hayro_syntax::object::Array<'_>>(b"Order").unwrap().iter::<hayro_syntax::object::Dict<'_>>().count(), 1);
    assert_eq!(d.get::<hayro_syntax::object::Array<'_>>(b"OFF").map_or(0, |a| a.raw_iter().count()), 0, "on by default");
    // The watermark's form is in that layer.
    let page = &pdf.pages()[0];
    let res = page.raw().get::<hayro_syntax::object::Dict<'_>>(b"Resources").unwrap();
    let xo = res.get::<hayro_syntax::object::Dict<'_>>(b"XObject").unwrap();
    let form = xo.keys().find_map(|k| xo.get::<hayro_syntax::object::Stream<'_>>(k.as_ref())).unwrap();
    assert!(form.dict().get::<hayro_syntax::object::Dict<'_>>(b"OC").is_some_and(|oc| oc.get::<hayro_syntax::object::Name<'_>>(b"Type").as_deref() == Some(b"OCG".as_slice())));
    // Without a layer nothing of the kind is written.
    let out = tmp("wm-plain.pdf");
    add_watermark(Doc::open(sample()).unwrap(), &Watermark::text("NACRT"), &out, &Options::default(), &Progress::new()).unwrap();
    let pdf = hayro_syntax::Pdf::new(std::fs::read(&out).unwrap()).unwrap();
    let cat = pdf.xref().get::<hayro_syntax::object::Dict<'_>>(pdf.xref().root_id()).unwrap();
    assert!(cat.get::<hayro_syntax::object::Dict<'_>>(b"OCProperties").is_none());
}

#[test]
fn progress_can_be_set_by_the_caller() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let woken = Arc::new(AtomicUsize::new(0));
    let w = woken.clone();
    let p = Progress::with_wake(move || {
        w.fetch_add(1, Ordering::Relaxed);
    });
    p.set(3, 10);
    assert_eq!(p.pages(), (3, 10));
    assert_eq!(woken.load(Ordering::Relaxed), 1);
}
