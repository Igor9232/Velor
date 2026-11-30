//! Page tools as the renderer sees them (pdfrust-scene): stamped text is
//! extracted with its letters, crops and stamps land where the page shows
//! them, also on turned pages.

use std::path::{Path, PathBuf};

use pdfrust_edit::*;
use pdfrust_core::PageSource;
use pdfrust_scene::Document;

fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrust-edit-render");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// One page of `w` x `h` turned by `rotate`, a filled square at (100..150,
/// 200..260) in user space.
fn square_doc(name: &str, rotate: i32) -> PathBuf {
    let content = "0 0 1 rg 100 200 50 60 re f";
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Rotate {rotate} /Contents 4 0 R /Resources << >> >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    let p = tmp(name);
    std::fs::write(&p, out).unwrap();
    p
}

fn bounds(path: &Path) -> [f64; 4] {
    let d = Document::open(path).unwrap();
    let b = d.load_page_list(0).unwrap().content_bounds();
    [b.x0, b.y0, b.x1, b.y1]
}

fn size(path: &Path) -> (f64, f64) {
    let s = Document::open(path).unwrap().page_size(0);
    (s.width, s.height)
}

fn near(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
}

#[test]
fn cropping_to_content_matches_the_renderer_on_turned_pages() {
    for rotate in [0, 90, 180, 270] {
        let src = square_doc(&format!("sq-{rotate}.pdf"), rotate);
        let b = bounds(&src);
        let out = tmp(&format!("sq-{rotate}-cropped.pdf"));
        auto_crop(Doc::open(&src).unwrap(), &[0], |_| Some(b), 5.0, &out, &Options::default(), &Progress::new()).unwrap();
        let (w, h) = size(&out);
        assert!((w - (b[2] - b[0] + 10.0)).abs() < 0.5 && (h - (b[3] - b[1] + 10.0)).abs() < 0.5, "{rotate}: {w}x{h} for {b:?}");
        assert!(near(bounds(&out), [5.0, 5.0, w - 5.0, h - 5.0], 0.5), "{rotate}: {:?}", bounds(&out));
        // The geometry says the same as the renderer.
        let g = PageGeometry::of(&Doc::open(&src).unwrap(), 0).unwrap();
        assert!(near(g.user_to_shown([100.0, 200.0, 150.0, 260.0]), b, 0.5), "{rotate}");
    }
}

#[test]
fn stamps_render_where_the_page_shows_them_and_their_text_reads() {
    for rotate in [0, 90] {
        let src = square_doc(&format!("st-{rotate}.pdf"), rotate);
        let out = tmp(&format!("st-{rotate}-stamped.pdf"));
        let mut hf = HeaderFooter::default();
        hf.header[0] = Some("Povjerljivo čćđšž {page}/{pages}".into());
        hf.margins = (20.0, 20.0, 20.0, 20.0);
        let o = add_header_footer(Doc::open(&src).unwrap(), &hf, &out, &Options::default(), &Progress::new()).unwrap();
        assert!(!o.missing_glyphs);
        let d = Document::open(&out).unwrap();
        let text = d.page_text(0).unwrap().text();
        assert!(text.contains("Povjerljivo čćđšž 1/1"), "{rotate}: {text:?}");
        // The header is at the top left of the page as shown.
        let b = bounds(&out);
        assert!(b[0] < 21.0 && b[1] < 21.0 && b[1] > 15.0, "{rotate}: {b:?}");
        // Removing it gives the page back as it was drawn.
        let clean = tmp(&format!("st-{rotate}-clean.pdf"));
        remove_stamps(Doc::open(&out).unwrap(), &[], &clean, &Options::default(), &Progress::new()).unwrap();
        assert!(near(bounds(&clean), bounds(&src), 0.01));
    }
}

/// `/Subtype` of the font of the first stamp on page 1.
fn stamp_font_subtype(path: &Path) -> Vec<u8> {
    use hayro_syntax::object::{Dict, Name, Stream};
    let pdf = hayro_syntax::Pdf::new(std::sync::Arc::new(std::fs::read(path).unwrap())).unwrap();
    let pages = pdf.pages();
    let res = pages[0].raw().get::<Dict<'_>>(b"Resources").unwrap();
    let xo = res.get::<Dict<'_>>(b"XObject").unwrap();
    let form = xo.get::<Stream<'_>>(b"PdfrustStamp0").unwrap();
    let fonts = form.dict().get::<Dict<'_>>(b"Resources").unwrap().get::<Dict<'_>>(b"Font").unwrap();
    let f = fonts.get::<Dict<'_>>(b"F0").unwrap();
    f.get::<Name<'_>>(b"Subtype").unwrap().to_vec()
}

/// Text outside WinAnsi (all ten Croatian letters with Cyrillic and Greek)
/// in watermarks and headers: an embedded system font subset, so it is
/// drawn, extracted and found by search as written; WinAnsi text keeps the
/// standard font.
#[test]
fn stamps_in_any_script_render_and_read() {
    let src = square_doc("uni.pdf", 0);
    let text = "ČčĆćĐđŠšŽž Москва Αθήνα";
    let mut wm = Watermark::text(text);
    wm.rotation = 0.0;
    wm.scale = 0.3;
    let out = tmp("uni-wm.pdf");
    let o = add_watermark(Doc::open(&src).unwrap(), &wm, &out, &Options::default(), &Progress::new()).unwrap();
    if o.missing_glyphs {
        // No system TrueType font with these scripts on this machine.
        eprintln!("skipped: no system font with Cyrillic and Greek");
        return;
    }
    assert_eq!(stamp_font_subtype(&out), b"Type0");
    let d = Document::open(&out).unwrap();
    let t = d.page_text(0).unwrap();
    assert!(t.text().contains(text), "{:?}", t.text());
    assert!(!t.search_str("Москва", pdfrust_scene::SearchOptions::default()).unwrap().is_empty());
    // Drawn: the content bounds grew from the square to the text.
    assert!(bounds(&out) != bounds(&src));

    // Headers: the same, and a WinAnsi-only header has no font program.
    let mut hf = HeaderFooter::default();
    hf.footer[1] = Some("Стр. {page} — Đurđevac".into());
    let out = tmp("uni-hf.pdf");
    let o = add_header_footer(Doc::open(&src).unwrap(), &hf, &out, &Options::default(), &Progress::new()).unwrap();
    assert!(!o.missing_glyphs);
    let t = Document::open(&out).unwrap().page_text(0).unwrap().text();
    assert!(t.contains("Стр. 1 — Đurđevac"), "{t:?}");
    let mut hf = HeaderFooter::default();
    hf.footer[1] = Some("Šibenik {page}".into());
    let out = tmp("ansi-hf.pdf");
    add_header_footer(Doc::open(&src).unwrap(), &hf, &out, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(stamp_font_subtype(&out), b"Type1", "WinAnsi text: the standard font");
    assert!(Document::open(&out).unwrap().page_text(0).unwrap().text().contains("Šibenik 1"));
}

#[test]
fn resized_and_imposed_pages_render_scaled() {
    let src = square_doc("rs.pdf", 90);
    let out = tmp("rs-out.pdf");
    // Shown 500 x 400: to 250 x 200, half the size.
    resize_pages(Doc::open(&src).unwrap(), &[0], (250.0, 200.0), &out, &Options::default(), &Progress::new()).unwrap();
    assert_eq!(size(&out), (250.0, 200.0));
    let b = bounds(&src);
    assert!(near(bounds(&out), b.map(|v| v / 2.0), 0.5), "{:?} vs {b:?}", bounds(&out));
    let out = tmp("rs-nup.pdf");
    let layout = NUp { cols: 2, rows: 1, sheet: (1000.0, 400.0), margin: 0.0, gutter: 0.0, order: NUpOrder::Across, frame: false };
    n_up(Doc::open(&src).unwrap(), &[0, 0], &layout, &out, &Options::default(), &Progress::new()).unwrap();
    // Each cell is 500 x 400, the page as shown exactly.
    assert!(near(bounds(&out), [b[0], b[1], 500.0 + b[2], b[3]], 0.5), "{:?}", bounds(&out));
}
