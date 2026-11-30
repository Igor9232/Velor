//! Tests with the real Windows OCR engine. Each one is skipped (with a note
//! on stderr) when the engine or an OCR language is not available, or the
//! font the test pages are drawn with (Arial) is not installed.

use std::sync::Arc;

use pdfrust_ocr::testdoc;
use pdfrust_ocr::{
    analyze_page, ocr_document, ocr_page, searchable_pdf, CancelToken, Engine, GrayImage, Heuristic, LanguageChoice,
    LayerOptions, OcrError, OcrPage, PageOptions, PageOutcome,
};
use pdfrust_scene::Document;

/// The engine and its languages, or `None` (skip).
fn engine() -> Option<(Engine, Vec<String>)> {
    let e = match Engine::new() {
        Ok(e) => e,
        Err(err) => {
            eprintln!("skipped: no OCR engine ({err})");
            return None;
        }
    };
    let langs: Vec<String> = e.languages().ok()?.into_iter().map(|l| l.tag).collect();
    if langs.is_empty() {
        eprintln!("skipped: no OCR language installed");
        return None;
    }
    eprintln!("OCR languages: {langs:?}, max image dimension {}", e.max_image_dimension());
    Some((e, langs))
}

fn has(langs: &[String], primary: &str) -> bool {
    langs.iter().any(|t| t.split('-').next() == Some(primary))
}

fn font() -> Option<Vec<u8>> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let f = std::fs::read(format!("{windir}\\Fonts\\arial.ttf")).ok();
    if f.is_none() {
        eprintln!("skipped: arial.ttf not found");
    }
    f
}

/// Writes outlines as PDF path operators: (out, x, y, scale, current point).
struct Pen<'a>(&'a mut String, f32, f32, f32, (f32, f32));

impl ttf_parser::OutlineBuilder for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (px, py) = (self.1 + x * self.3, self.2 + y * self.3);
        self.4 = (px, py);
        self.0.push_str(&format!("{px:.2} {py:.2} m "));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (px, py) = (self.1 + x * self.3, self.2 + y * self.3);
        self.4 = (px, py);
        self.0.push_str(&format!("{px:.2} {py:.2} l "));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        // The quadratic as the cubic it equals.
        let (cx, cy) = (self.1 + x1 * self.3, self.2 + y1 * self.3);
        let (px, py) = (self.1 + x * self.3, self.2 + y * self.3);
        let (sx, sy) = self.4;
        let a = (sx + 2.0 / 3.0 * (cx - sx), sy + 2.0 / 3.0 * (cy - sy));
        let b = (px + 2.0 / 3.0 * (cx - px), py + 2.0 / 3.0 * (cy - py));
        self.4 = (px, py);
        self.0.push_str(&format!("{:.2} {:.2} {:.2} {:.2} {px:.2} {py:.2} c ", a.0, a.1, b.0, b.1));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let m = |x: f32, y: f32| (self.1 + x * self.3, self.2 + y * self.3);
        let (a, b, c) = (m(x1, y1), m(x2, y2), m(x, y));
        self.4 = c;
        self.0.push_str(&format!("{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c ", a.0, a.1, b.0, b.1, c.0, c.1));
    }
    fn close(&mut self) {
        self.0.push_str("h ");
    }
}

/// Content drawing `lines` (text, x, baseline y, size in points) as glyph
/// outlines of `font`: text that can be seen but not extracted.
fn outlines(font: &[u8], lines: &[(&str, f32, f32, f32)]) -> String {
    let face = ttf_parser::Face::parse(font, 0).unwrap();
    let upem = face.units_per_em() as f32;
    let mut s = String::from("0 g\n");
    for &(text, x0, y, size) in lines {
        let k = size / upem;
        let mut x = x0;
        for c in text.chars() {
            let Some(g) = face.glyph_index(c) else { continue };
            face.outline_glyph(g, &mut Pen(&mut s, x, y, k, (x, y)));
            s.push_str("f\n");
            x += face.glyph_hor_advance(g).unwrap_or(0) as f32 * k;
        }
    }
    s
}

fn render(doc: &Document, dpi: f32) -> GrayImage {
    pdfrust_ocr::render_page(doc, 0, dpi, 64 << 20).unwrap().image
}

fn words(p: &OcrPage) -> Vec<String> {
    p.lines.iter().flat_map(|l| l.words.iter().map(|w| w.text.clone())).collect()
}

const EN: &str = "HELLO WORLD from pdfrust";
const HR: &str = "Čađa šuma žeđ Đurđevac";

/// A page with known text drawn as outlines, then that page "scanned": a
/// page holding only its image.
fn scanned(font: &[u8], lines: &[(&str, f32, f32, f32)], w: f64, h: f64, rotate: i32) -> Arc<Document> {
    let vector = testdoc::document(&[testdoc::Page { width: w, height: h, content: Some(outlines(font, lines)), ..Default::default() }]);
    let img = render(&vector, 200.0);
    testdoc::document(&[testdoc::Page { width: w, height: h, rotate, image: Some((img, [0.0, 0.0, w, h])), ..Default::default() }])
}

#[test]
fn languages_are_listed() {
    let Some((e, langs)) = engine() else { return };
    assert!(e.max_image_dimension() >= 1000);
    let resolved = e.resolve(&LanguageChoice::UserProfile).unwrap();
    assert_eq!(resolved.len(), 1);
    assert!(langs.contains(&resolved[0]));
    assert!(matches!(e.resolve(&LanguageChoice::Tag("xx-YY".into())), Err(OcrError::LanguageNotInstalled { .. })));
}

#[test]
fn recognizes_a_scanned_page_and_makes_it_searchable() {
    let Some((e, langs)) = engine() else { return };
    let Some(font) = font() else { return };
    let croatian = has(&langs, "hr");
    let doc = scanned(&font, &[(EN, 60.0, 700.0, 30.0), (HR, 60.0, 600.0, 30.0)], 595.0, 842.0, 0);
    let h = Heuristic::default();
    let a = analyze_page(&doc, 0, &h).unwrap();
    assert!(a.needs_ocr(&h), "{a:?}");
    let opts = PageOptions {
        language: if croatian { LanguageChoice::Tag("hr".into()) } else { LanguageChoice::UserProfile },
        ..Default::default()
    };
    let mut seen = Vec::new();
    let p = ocr_page(&e, &doc, 0, &opts, &CancelToken::new(), &mut |f| seen.push(f)).unwrap();
    eprintln!("recognized ({}): {:?}", p.language, p.text());
    assert!(seen.last() == Some(&1.0) && seen.windows(2).all(|w| w[0] <= w[1]));
    let ws = words(&p);
    for w in ["HELLO", "WORLD", "pdfrust"] {
        assert!(ws.iter().any(|x| x == w), "{w} not in {ws:?}");
    }
    if croatian {
        // The engine reads a small lower-case "đ" of Arial as "d" at
        // times ("Čada", "žed"); č, š, ž, Đ and "đ" in "Đurđevac" it gets.
        for w in ["šuma", "Đurđevac"] {
            assert!(ws.iter().any(|x| x == w), "{w} not in {ws:?}");
        }
        assert!(ws.iter().any(|x| x.starts_with("Čad")), "{ws:?}");
        assert!(ws.iter().any(|x| x.starts_with("že")), "{ws:?}");
    }
    // Page space: "HELLO" starts at x = 60 pt, its baseline at 842 - 700.
    let hello = p.lines.iter().flat_map(|l| &l.words).find(|w| w.text == "HELLO").unwrap().bbox();
    assert!((hello[0] - 60.0).abs() < 4.0, "{hello:?}");
    assert!(hello[1] < 142.0 && hello[3] > 135.0 && hello[3] < 150.0, "{hello:?}");

    let (bytes, report) = searchable_pdf(&doc, &[p], &LayerOptions::default()).unwrap();
    assert_eq!(report.written, vec![0]);
    let out = Document::from_bytes(Arc::new(bytes)).unwrap();
    let text = out.page_text(0).unwrap();
    let m = text.search_str("world", Default::default()).unwrap();
    assert_eq!(m.len(), 1, "{:?}", text.text());
    if croatian {
        assert_eq!(text.search_str("Đurđevac", Default::default()).unwrap().len(), 1, "{:?}", text.text());
    }
    assert!(!analyze_page(&out, 0, &h).unwrap().needs_ocr(&h));
}

#[test]
fn rotated_page_maps_to_page_space() {
    let Some((e, _)) = engine() else { return };
    let Some(font) = font() else { return };
    // A scan stored turned 90° counterclockwise in user space; /Rotate 90
    // shows it upright (500 x 400 as shown). OCR sees the page as shown.
    let vector = testdoc::document(&[testdoc::Page { width: 500.0, height: 400.0, content: Some(outlines(&font, &[(EN, 40.0, 300.0, 28.0)])), ..Default::default() }]);
    let upright = render(&vector, 200.0);
    let (stored, _) = upright.rotated(-90.0);
    let doc = testdoc::document(&[testdoc::Page {
        width: 400.0,
        height: 500.0,
        rotate: 90,
        image: Some((stored, [0.0, 0.0, 400.0, 500.0])),
        ..Default::default()
    }]);
    let p = ocr_page(&e, &doc, 0, &PageOptions::default(), &CancelToken::new(), &mut |_| {}).unwrap();
    assert_eq!(p.size, [500.0, 400.0]);
    let world = p.lines.iter().flat_map(|l| &l.words).find(|w| w.text == "WORLD").unwrap_or_else(|| panic!("{:?}", p.text()));
    // Baseline at y = 400 - 300 as shown.
    let b = world.bbox();
    assert!(b[3] > 95.0 && b[3] < 110.0 && b[0] > 100.0 && b[2] < 300.0, "{b:?}");
    let (bytes, _) = searchable_pdf(&doc, &[p], &LayerOptions::default()).unwrap();
    let out = Document::from_bytes(Arc::new(bytes)).unwrap();
    let m = out.page_text(0).unwrap().search_str("WORLD", Default::default()).unwrap();
    assert_eq!(m.len(), 1);
    let r = m[0].rects[0];
    assert!((r.x0 - b[0] as f64).abs() < 2.0 && (r.y1 - b[3] as f64).abs() < 2.0, "{r:?} vs {b:?}");
}

#[test]
fn deskews_a_tilted_scan() {
    let Some((e, _)) = engine() else { return };
    let Some(font) = font() else { return };
    let vector = testdoc::document(&[testdoc::Page {
        width: 595.0,
        height: 400.0,
        content: Some(outlines(&font, &[(EN, 60.0, 300.0, 26.0), ("second line of text", 60.0, 240.0, 26.0), ("and a third one", 60.0, 180.0, 26.0)])),
        ..Default::default()
    }]);
    let img = render(&vector, 200.0);
    let (tilted, _) = img.rotated(4.0);
    let r = e.recognize(&tilted, &LanguageChoice::UserProfile, &CancelToken::new(), &mut |_| {}).unwrap();
    let angle = r.text_angle.expect("an angle");
    eprintln!("engine text angle of a 4° clockwise tilt: {angle:.2}");
    assert!((angle.abs() - 4.0).abs() < 1.5, "{angle}");
    // Through the pipeline: the deskewed words map back onto the tilted page.
    let w = tilted.width as f64 * 72.0 / 200.0;
    let h = tilted.height as f64 * 72.0 / 200.0;
    let doc = testdoc::document(&[testdoc::Page { width: w, height: h, image: Some((tilted, [0.0, 0.0, w, h])), ..Default::default() }]);
    // With and without the second, deskewed pass: the words come back as
    // quads turned like the text, over the place they have on the page.
    let mut found = Vec::new();
    for deskew in [false, true] {
        let mut opts = PageOptions::default();
        opts.preprocess.deskew = deskew;
        let p = ocr_page(&e, &doc, 0, &opts, &CancelToken::new(), &mut |_| {}).unwrap();
        eprintln!("deskew {deskew}: {:?}", p.text());
        assert!(p.text().contains("second line of text"), "{:?}", p.text());
        let word = p.lines.iter().flat_map(|l| &l.words).find(|w| w.text == "second").unwrap().clone();
        let dy = word.quad[2][1] - word.quad[3][1];
        let dx = word.quad[2][0] - word.quad[3][0];
        let a = (dy / dx).atan().to_degrees();
        assert!((a - 4.0).abs() < 1.5, "{a} {:?}", word.quad);
        found.push(word.center());
    }
    assert!((found[0][0] - found[1][0]).abs() < 3.0 && (found[0][1] - found[1][1]).abs() < 3.0, "{found:?}");
    // Where the text was drawn: "second" starts at x = 60 pt, baseline 240
    // pt from the bottom of the 400 pt page, turned 4° about the centre.
    let turn = |x: f64, y: f64| {
        let (cx, cy) = (595.0 / 2.0, 200.0);
        let (s, c) = 4f64.to_radians().sin_cos();
        let (ox, oy) = ((x - cx) * c - (y - cy) * s + w / 2.0, (x - cx) * s + (y - cy) * c + h / 2.0);
        (ox, oy)
    };
    let (ex, ey) = turn(60.0 + 40.0, 400.0 - 240.0 - 9.0);
    assert!((found[0][0] as f64 - ex).abs() < 15.0 && (found[0][1] as f64 - ey).abs() < 8.0, "{found:?} vs ({ex}, {ey})");
}

#[test]
fn tiles_large_bitmaps() {
    let Some((e, _)) = engine() else { return };
    let Some(font) = font() else { return };
    let max = e.max_image_dimension();
    // Wider than the engine takes: text at both ends and across the seam.
    let w_pt = (max as f64 * 1.3) * 72.0 / 150.0;
    let vector = testdoc::document(&[testdoc::Page {
        width: w_pt,
        height: 200.0,
        content: Some(outlines(
            &font,
            &[("LEFT side words", 40.0, 120.0, 30.0), ("MIDDLE seam text", (w_pt / 2.0 - 120.0) as f32, 120.0, 30.0), ("RIGHT end", (w_pt - 220.0) as f32, 120.0, 30.0)],
        )),
        ..Default::default()
    }]);
    let img = render(&vector, 150.0);
    assert!(img.width > max);
    let r = e.recognize(&img, &LanguageChoice::UserProfile, &CancelToken::new(), &mut |_| {}).unwrap();
    let all: Vec<String> = r.lines.iter().flat_map(|l| l.words.iter().map(|w| w.text.clone())).collect();
    eprintln!("tiled: {all:?}");
    // One line again across the seams, at one height (the strip was read
    // as turned by the engine: its boxes are mapped back).
    assert_eq!(r.lines.len(), 3, "{:?}", r.lines.iter().map(|l| l.text()).collect::<Vec<_>>());
    for w in r.lines.iter().flat_map(|l| &l.words) {
        let b = w.bbox();
        assert!(b[1] > 90.0 && b[3] < 190.0, "{} {b:?}", w.text);
    }
    for w in ["LEFT", "MIDDLE", "seam", "RIGHT", "end"] {
        assert_eq!(all.iter().filter(|x| *x == w).count(), 1, "{w} in {all:?}");
    }
}

#[test]
fn auto_language_and_document_run() {
    let Some((e, langs)) = engine() else { return };
    let Some(font) = font() else { return };
    let doc = scanned(&font, &[(HR, 60.0, 300.0, 30.0)], 595.0, 400.0, 0);
    let opts = PageOptions { language: LanguageChoice::Auto, ..Default::default() };
    let mut progress = Vec::new();
    let out = ocr_document(&e, &doc, &[0], &opts, &CancelToken::new(), &mut |p| progress.push(p.fraction)).unwrap();
    let PageOutcome::Recognized(p) = &out[0].1 else { panic!("not recognized: {:?}", out[0].1) };
    eprintln!("auto chose {} for {:?}", p.language, p.text());
    if has(&langs, "hr") {
        assert!(p.language.starts_with("hr"), "{}", p.language);
        assert!(p.text().contains("Đurđevac"), "{:?}", p.text());
    }
    assert_eq!(progress.last(), Some(&1.0));
}

#[test]
fn cancellation() {
    let Some((e, _)) = engine() else { return };
    let c = CancelToken::new();
    c.cancel();
    let img = GrayImage::new(1000, 1000, 255);
    assert!(matches!(e.recognize(&img, &LanguageChoice::UserProfile, &c, &mut |_| {}), Err(OcrError::Cancelled)));
    // Cancelled while running: a thread sets the flag right away.
    let c = CancelToken::new();
    let c2 = c.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5));
        c2.cancel();
    });
    let big = GrayImage::new(4000, 4000, 200);
    let r = e.recognize(&big, &LanguageChoice::UserProfile, &c, &mut |_| {});
    t.join().unwrap();
    // Either it finished before the flag was seen, or it was cancelled.
    assert!(r.is_ok() || matches!(r, Err(OcrError::Cancelled)), "{:?}", r.err());
    // The engine still works afterwards.
    assert!(e.recognize(&GrayImage::new(200, 100, 255), &LanguageChoice::UserProfile, &CancelToken::new(), &mut |_| {}).is_ok());
}
