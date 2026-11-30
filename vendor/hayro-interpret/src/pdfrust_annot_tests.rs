//! pdfrust: tests of the synthesized annotation appearances (FreeText text
//! in any script, line endings, cloudy and dashed borders, Caret, Stamp,
//! FileAttachment and Text icons, Redact, widgets with `/NeedAppearances`)
//! and of `InterpreterSettings::annotation_filter`.

use crate::font::{FontQuery, Glyph, GlyphRun, StandardFont};
use crate::pdfrust_font_tests::pdf;
use crate::{
    AnnotationFilter, AnnotationInfo, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps,
    Image, ImageDrawProps, InterpreterCache, InterpreterSettings, Paint, SoftMask, interpret_page,
};
use hayro_syntax::Pdf;
use kurbo::{Affine, BezPath, PathEl, Rect, Shape};
use std::sync::Arc;

#[derive(Default)]
struct Rec {
    annotations: Vec<AnnotationInfo>,
    /// Per annotation: paths (outline, stroke dash, RGBA8).
    paths: Vec<Vec<(BezPath, Option<Vec<f32>>, [u8; 4])>>,
    /// Per annotation: glyphs (outline, transform, character, RGBA8).
    glyphs: Vec<Vec<(BezPath, Affine, Option<char>, [u8; 4])>>,
}

fn rgba(props: &DrawProps<'_>) -> [u8; 4] {
    match &props.paint {
        Paint::Color(c) => c.to_rgba().to_rgba8(),
        _ => [0; 4],
    }
}

impl<'a> Device<'a> for Rec {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        let dash = match mode {
            DrawMode::Stroke(s) => Some(s.dash_array.to_vec()),
            _ => None,
        };
        if let Some(p) = self.paths.last_mut() {
            p.push((path.clone(), dash, rgba(&props)));
        }
    }
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        let color = rgba(&props);
        let Some(list) = self.glyphs.last_mut() else { return };
        for g in run.glyphs() {
            if let Glyph::Outline(o) = &**g {
                let c = match o.as_unicode() {
                    Some(hayro_cmap::BfString::Char(c)) => Some(c),
                    _ => None,
                };
                list.push((o.outline(), g.transform(), c, color));
            }
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
    fn begin_annotation(&mut self, info: &AnnotationInfo) {
        self.annotations.push(info.clone());
        self.paths.push(Vec::new());
        self.glyphs.push(Vec::new());
    }
}

/// A PDF whose catalog has `catalog_extra` (e.g. an `/AcroForm`).
fn pdf_with_catalog(page: &str, catalog_extra: &str) -> Vec<u8> {
    let data = pdf(page, b"", &[]);
    let s = String::from_utf8_lossy(&data).into_owned();
    // Same length replacement is not needed: rebuild with the generic
    // writer by patching the catalog object and rewriting offsets.
    let patched = s.replacen(
        "<< /Type /Catalog /Pages 2 0 R >>",
        &format!("<< /Type /Catalog /Pages 2 0 R {catalog_extra} >>"),
        1,
    );
    // Recompute the xref (objects are written in order).
    let mut out = String::new();
    let body_end = patched.find("xref\n").unwrap();
    out.push_str(&patched[..body_end]);
    let mut offsets = Vec::new();
    let mut search = 0;
    while let Some(i) = out[search..].find(" 0 obj\n") {
        let line_start = out[..search + i].rfind('\n').map_or(0, |n| n + 1);
        offsets.push(line_start);
        search += i + 1;
    }
    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1));
    for o in &offsets {
        out.push_str(&format!("{o:010} 00000 n \n"));
    }
    out.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len() + 1));
    out.into_bytes()
}

fn installed_arial() -> Option<Vec<u8>> {
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    std::fs::read(std::path::Path::new(&windir).join("Fonts").join("arial.ttf")).ok()
}

fn run_with(data: Vec<u8>, settings: InterpreterSettings) -> Rec {
    let pdf = Pdf::new(Arc::new(data)).unwrap();
    let page = &pdf.pages()[0];
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(Affine::IDENTITY, Rect::new(0.0, 0.0, 200.0, 200.0), &cache, page.xref(), settings);
    let mut rec = Rec::default();
    interpret_page(page, &mut ctx, &mut rec);
    rec
}

fn run(data: Vec<u8>) -> Rec {
    run_with(data, InterpreterSettings::default())
}

fn curves(p: &BezPath) -> usize {
    p.elements().iter().filter(|e| matches!(e, PathEl::CurveTo(..))).count()
}

fn utf16(s: &str) -> String {
    let mut hex = String::from("<FEFF");
    for u in s.encode_utf16() {
        hex.push_str(&format!("{u:04X}"));
    }
    hex.push('>');
    hex
}

/// FreeText: `/Contents` in UTF-16 with Croatian letters is decoded and
/// drawn character by character, in the `/DS` size and colour, wrapped to
/// the rectangle; with an installed font (here Arial handed out by the
/// resolver for the per-glyph fallback, and for Helvetica) every letter
/// has an outline.
#[test]
fn free_text_draws_any_unicode_text() {
    let text = "Zdravo čćšžđ ČĆŠŽĐ svijete";
    let page = format!(
        "/Annots [<< /Subtype /FreeText /Rect [10 10 110 110] /DA (/Helv 10 Tf 0 0 1 rg) /DS (font-size:14pt; color:#FF0000) /Q 1 /Contents {} >>]",
        utf16(text)
    );
    let rec = run(pdf(&page, b"", &[]));
    let glyphs = &rec.glyphs[0];
    let chars: String = glyphs.iter().filter_map(|g| g.2).filter(|c| *c != ' ').collect();
    assert_eq!(chars, text.replace(' ', ""), "every character is a glyph, in order");
    for g in glyphs {
        assert_eq!(g.3, [255, 0, 0, 255], "/DS colour");
        assert!((g.1.as_coeffs()[0] - 0.014).abs() < 1e-9, "/DS size: {:?}", g.1);
    }
    // Wrapped: more than one baseline.
    let mut ys: Vec<i64> = glyphs.iter().map(|g| g.1.translation().y.round() as i64).collect();
    ys.dedup();
    assert!(ys.len() >= 2, "{ys:?}");

    let Some(arial) = installed_arial() else { return };
    let arial: crate::font::FontData = Arc::new(arial);
    let resolver: crate::FontResolverFn = Arc::new(move |q: &FontQuery| match q {
        FontQuery::Standard(StandardFont::Helvetica) => Some((arial.clone(), 0)),
        FontQuery::Standard(s) => Some(s.get_font_data()),
        FontQuery::Fallback(f) if f.fallback_script.is_some() => Some((arial.clone(), 0)),
        FontQuery::Fallback(_) => None,
    });
    let settings = InterpreterSettings { font_resolver: resolver, ..Default::default() };
    let rec = run_with(pdf(&page, b"", &[]), settings);
    for g in rec.glyphs[0].iter().filter(|g| g.2 != Some(' ')) {
        assert!(g.0.segments().next().is_some(), "{:?} has an outline", g.2);
    }
}

/// FreeText without `/Contents`: the text of `/RC`, its style attributes.
#[test]
fn free_text_rich_text() {
    let page = "/Annots [<< /Subtype /FreeText /Rect [10 10 190 60] /DA (/Helv 10 Tf 0 g)
        /RC (<body><p style=\"font-size:20pt;color:#00ff00\">Hi &amp; bye</p></body>) >>]";
    let rec = run(pdf(page, b"", &[]));
    let chars: String = rec.glyphs[0].iter().filter_map(|g| g.2).filter(|c| *c != ' ').collect();
    assert_eq!(chars, "Hi&bye");
    assert_eq!(rec.glyphs[0][0].3, [0, 255, 0, 255]);
    assert!((rec.glyphs[0][0].1.as_coeffs()[0] - 0.02).abs() < 1e-9);
}

/// `/LE`: each of the nine styles adds a shape at the line's ends.
#[test]
fn line_endings() {
    let styles = ["Square", "Circle", "Diamond", "OpenArrow", "ClosedArrow", "Butt", "ROpenArrow", "RClosedArrow", "Slash"];
    let annots: String = styles
        .iter()
        .map(|s| format!("<< /Subtype /Line /Rect [0 0 100 100] /L [10 10 90 90] /LE [/{s} /None] >>"))
        .collect();
    let rec = run(pdf(&format!("/Annots [{annots} << /Subtype /Line /Rect [0 0 100 100] /L [10 10 90 90] >>]"), b"", &[]));
    assert_eq!(rec.annotations.len(), 10);
    let plain = &rec.paths[9];
    assert_eq!(plain.len(), 1);
    for (i, s) in styles.iter().enumerate() {
        assert_eq!(rec.paths[i].len(), 2, "{s}: line and ending");
        let ending = rec.paths[i][1].0.bounding_box();
        assert!(ending.center().distance(kurbo::Point::new(10.0, 10.0)) < 12.0, "{s} at the start: {ending:?}");
    }
    // Closed endings with /IC: filled and stroked.
    let rec = run(pdf(
        "/Annots [<< /Subtype /PolyLine /Rect [0 0 100 100] /Vertices [10 10 50 80 90 10] /LE [/ClosedArrow /Circle] /IC [1 0 0] /C [0 0 1] >>]",
        b"",
        &[],
    ));
    let colors: Vec<[u8; 4]> = rec.paths[0].iter().map(|p| p.2).collect();
    assert!(colors.contains(&[255, 0, 0, 255]) && colors.contains(&[0, 0, 255, 255]), "{colors:?}");
    assert_eq!(rec.paths[0].len(), 5, "line, two fills, two strokes");
}

/// Cloudy borders (`/BE /S /C`) and dashed ones (`/BS /S /D`).
#[test]
fn cloudy_and_dashed_borders() {
    let rec = run(pdf(
        "/Annots [
            << /Subtype /Square /Rect [10 10 110 80] /BE << /S /C /I 1 >> /IC [0.9 0.9 1] >>
            << /Subtype /Circle /Rect [10 10 110 80] /BE << /S /C /I 2 >> >>
            << /Subtype /Polygon /Rect [0 0 100 100] /Vertices [10 10 90 10 50 90] /BE << /S /C >> >>
            << /Subtype /Square /Rect [10 10 110 80] /BS << /W 2 /S /D /D [4 2] >> >>
            << /Subtype /Square /Rect [10 10 110 80] >>
        ]",
        b"",
        &[],
    ));
    for i in 0..3 {
        let stroke = rec.paths[i].iter().find(|p| p.1.is_some()).unwrap();
        assert!(curves(&stroke.0) >= 12, "annotation {i}: bumps");
        // The bumps stay inside the rectangle.
        let bb = stroke.0.bounding_box();
        assert!(bb.x0 >= -1.0 && bb.x1 <= 111.0 && bb.y1 <= 101.0, "{bb:?}");
    }
    assert_eq!(rec.paths[0].len(), 2, "filled and stroked");
    assert_eq!(rec.paths[3][0].1.as_deref(), Some(&[4.0, 2.0][..]));
    assert_eq!(curves(&rec.paths[4][0].0), 0);
}

/// Caret, Stamp, FileAttachment and Text icons, Redact.
#[test]
fn icons_stamps_carets_and_redactions() {
    let names = ["Comment", "Key", "Note", "Help", "NewParagraph", "Paragraph", "Insert"];
    let notes: String = names.iter().map(|n| format!("<< /Subtype /Text /Rect [0 180 20 200] /Name /{n} >>")).collect();
    let files: String = ["Graph", "PushPin", "Paperclip", "Tag"]
        .iter()
        .map(|n| format!("<< /Subtype /FileAttachment /Rect [0 180 20 200] /Name /{n} >>"))
        .collect();
    let page = format!(
        "/Annots [{notes}{files}
        << /Subtype /Caret /Rect [50 50 60 62] /C [0 0 1] >>
        << /Subtype /Stamp /Rect [20 20 180 70] /Name /NotApproved >>
        << /Subtype /Redact /Rect [10 10 60 30] /IC [0 0 0] /OverlayText (REDACTED) /DA (/Helv 0 Tf 1 g) >>
        << /Subtype /Redact /Rect [10 10 60 30] >>
        ]"
    );
    let rec = run(pdf(&page, b"", &[]));
    let subtypes: Vec<&str> = rec.annotations.iter().map(|a| a.subtype.as_str()).collect();
    assert_eq!(subtypes.len(), 15, "{subtypes:?}");
    assert!(rec.annotations.iter().all(|a| a.synthesized));
    // Every icon variant looks different (geometry or glyphs).
    let sig = |i: usize| {
        let mut s = format!("{:?}", rec.paths[i].iter().map(|p| p.0.clone()).collect::<Vec<_>>());
        s.push_str(&format!("{:?}", rec.glyphs[i].iter().map(|g| g.2).collect::<Vec<_>>()));
        s
    };
    for a in 0..11 {
        assert!(!rec.paths[a].is_empty());
        for b in 0..a {
            assert_ne!(sig(a), sig(b), "icons {a} and {b}");
        }
    }
    let chars = |i: usize| rec.glyphs[i].iter().filter_map(|g| g.2).filter(|c| *c != ' ').collect::<String>();
    assert_eq!(chars(3), "?");
    assert_eq!(chars(5), "\u{B6}");
    // Caret: filled blue curve shape.
    assert_eq!(rec.paths[11][0].2, [0, 0, 255, 255]);
    assert!(curves(&rec.paths[11][0].0) >= 2);
    // Stamp: rounded frame and its label, red by default.
    assert_eq!(chars(12), "NOTAPPROVED");
    assert!(curves(&rec.paths[12][0].0) >= 4);
    assert_eq!(rec.glyphs[12][0].3[0], 191);
    // Redact: black fill + red outline, white overlay text fitted.
    let colors: Vec<[u8; 4]> = rec.paths[13].iter().map(|p| p.2).collect();
    assert_eq!(colors, [[0, 0, 0, 255], [255, 0, 0, 255]]);
    assert_eq!(chars(13), "REDACTED");
    assert_eq!(rec.glyphs[13][0].3, [255, 255, 255, 255]);
    assert_eq!(rec.paths[14].len(), 1, "outline only");
}

const FIELDS: &str = "/Annots [
    << /Subtype /Widget /FT /Tx /T (name) /Rect [10 150 190 170] /V (Ivana Horvat) /DA (/Helv 0 Tf 0 0 1 rg) /MK << /BG [0.9] /BC [0] >> >>
    << /Subtype /Widget /FT /Btn /T (ok) /Rect [10 120 24 134] /AS /Yes /MK << /BC [0] >> >>
    << /Subtype /Widget /FT /Btn /T (no) /Rect [30 120 44 134] /AS /Off >>
    << /Subtype /Widget /FT /Tx /T (pin) /Ff 16777216 /MaxLen 4 /Rect [10 90 90 110] /V (1234) >>
    << /Subtype /Link /Rect [0 0 10 10] /Border [0 0 1] >>
    << /Subtype /Square /Rect [0 0 10 10] >>
]";

/// Widgets without appearances are drawn only with `/NeedAppearances
/// true`: the value of a text field in the `/DA` font and colour, the mark
/// of a check box that is on.
#[test]
fn widgets_with_need_appearances() {
    let form = "/AcroForm << /Fields [] /NeedAppearances true /DA (/Helv 12 Tf 0 g) >>";
    let rec = run(pdf_with_catalog(FIELDS, form));
    let subtypes: Vec<&str> = rec.annotations.iter().map(|a| a.subtype.as_str()).collect();
    // The check box that is off draws nothing.
    assert_eq!(subtypes, ["Widget", "Widget", "Widget", "Link", "Square"]);
    let chars: String = rec.glyphs[0].iter().filter_map(|g| g.2).filter(|c| *c != ' ').collect();
    assert_eq!(chars, "IvanaHorvat");
    assert_eq!(rec.glyphs[0][0].3, [0, 0, 255, 255]);
    // Auto size: fits the 20 pt high field.
    let size = rec.glyphs[0][0].1.as_coeffs()[0] * 1000.0;
    assert!(size > 8.0 && size < 20.0, "{size}");
    // Check box: border and the check mark.
    assert_eq!(rec.paths[1].len(), 2);
    // Comb field: four cells, characters centred in them.
    let xs: Vec<f64> = rec.glyphs[2].iter().map(|g| g.1.translation().x).collect();
    assert_eq!(xs.len(), 4);
    let step = xs[1] - xs[0];
    assert!((xs[2] - xs[1] - step).abs() < 2.0 && step > 15.0, "{xs:?}");

    let without = run(pdf_with_catalog(FIELDS, "/AcroForm << /Fields [] >>"));
    assert!(without.annotations.iter().all(|a| a.subtype != "Widget"));
}

/// `annotation_filter` for the print modes.
#[test]
fn annotation_filter_modes() {
    let form = "/AcroForm << /Fields [] /NeedAppearances true >>";
    let subtypes = |filter| {
        let settings = InterpreterSettings { annotation_filter: filter, ..Default::default() };
        run_with(pdf_with_catalog(FIELDS, form), settings)
            .annotations
            .iter()
            .map(|a| a.subtype.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(subtypes(AnnotationFilter::All).len(), 5);
    assert!(subtypes(AnnotationFilter::None).is_empty());
    assert_eq!(subtypes(AnnotationFilter::Markup), ["Square"]);
    assert_eq!(subtypes(AnnotationFilter::Widgets), ["Widget", "Widget", "Widget"]);
}
