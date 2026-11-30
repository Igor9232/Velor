//! pdfrust: tests of the font resolution for unembedded simple fonts and of
//! the per-glyph fallback, on small generated PDFs, with resolvers that hand
//! out hayro's embedded fonts in place of installed ones (so the tests run
//! on any machine; pdfrust-scene tests the installed-font resolver).

use crate::font::{FallbackScript, FontData, FontQuery, Glyph, GlyphRun, StandardFont};
use crate::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro_syntax::Pdf;
use kurbo::{Affine, BezPath, Rect};
use std::sync::{Arc, Mutex};

/// The glyphs a page drew: outline and transform.
#[derive(Default)]
struct Glyphs(Vec<(BezPath, Affine, Option<char>)>);

impl<'a> Device<'a> for Glyphs {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {
        for g in run.glyphs() {
            if let Glyph::Outline(o) = &**g {
                let c = match o.as_unicode() {
                    Some(hayro_cmap::BfString::Char(c)) => Some(c),
                    _ => None,
                };
                self.0.push((o.outline(), g.transform(), c));
            }
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    s.extend_from_slice(data);
    s.extend_from_slice(b"\nendstream");
    s
}

/// A one-page PDF (see `pdfrust_spec_tests::pdf`).
pub(crate) fn pdf(page: &str, content: &[u8], extra: &[Vec<u8>]) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] {page} /Contents 4 0 R >>")
            .into_bytes(),
        stream("", content),
    ];
    objects.extend(extra.iter().cloned());
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1)
            .as_bytes(),
    );
    out
}

type Queries = Arc<Mutex<Vec<FontQuery>>>;

/// A resolver that records its queries and answers simple-font queries with
/// `simple`, per-glyph fallback queries with `fallback`, and everything else
/// as the default resolver does.
fn resolver(
    simple: Option<StandardFont>,
    fallback: Option<StandardFont>,
) -> (crate::FontResolverFn, Queries) {
    let queries: Queries = Arc::default();
    let log = queries.clone();
    let f: crate::FontResolverFn = Arc::new(move |q: &FontQuery| {
        log.lock().unwrap().push(match q {
            FontQuery::Standard(s) => FontQuery::Standard(*s),
            FontQuery::Fallback(f) => FontQuery::Fallback(f.clone()),
        });
        match q {
            FontQuery::Standard(s) => Some(s.get_font_data()),
            FontQuery::Fallback(f) if f.fallback_script.is_some() => fallback.map(|s| s.get_font_data()),
            FontQuery::Fallback(f) if f.simple => simple.map(|s| s.get_font_data()),
            FontQuery::Fallback(f) => Some(f.pick_standard_font().get_font_data()),
        }
    });
    (f, queries)
}

fn run(data: Vec<u8>, font_resolver: crate::FontResolverFn) -> Glyphs {
    let pdf = Pdf::new(Arc::new(data)).unwrap();
    let page = &pdf.pages()[0];
    let cache = InterpreterCache::new();
    let settings = InterpreterSettings { font_resolver, ..Default::default() };
    let mut ctx = Context::new(Affine::IDENTITY, Rect::new(0.0, 0.0, 200.0, 200.0), &cache, page.xref(), settings);
    let mut dev = Glyphs::default();
    interpret_page(page, &mut ctx, &mut dev);
    dev
}

/// The outline of glyph `name` of a standard font (through its program).
fn outline_of(font: StandardFont, code: u8) -> BezPath {
    let (r, _) = resolver(None, None);
    let cache = hayro_font::FontCache::new();
    let f = cache.standard_font(font, &r).unwrap();
    let g = f.map_code(code as u32);
    match f.glyph(g, code as u32) {
        hayro_font::FontGlyph::Outline(o) => o.outline(),
        _ => unreachable!(),
    }
}

fn simple_queries(q: &Queries) -> Vec<crate::font::FallbackFontQuery> {
    q.lock()
        .unwrap()
        .iter()
        .filter_map(|q| match q {
            FontQuery::Fallback(f) if f.simple => Some(f.clone()),
            _ => None,
        })
        .collect()
}

fn script_queries(q: &Queries) -> Vec<crate::font::FallbackFontQuery> {
    q.lock()
        .unwrap()
        .iter()
        .filter_map(|q| match q {
            FontQuery::Fallback(f) if f.fallback_script.is_some() => Some(f.clone()),
            _ => None,
        })
        .collect()
}

const CALIBRI: &str = "/Resources << /Font << /F1 << /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Calibri,Bold
    /FirstChar 65 /LastChar 67 /Widths [600 700 800]
    /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [66 /ccaron] >>
    /FontDescriptor << /Type /FontDescriptor /FontName /ABCDEF+Calibri,Bold /FontFamily (Calibri)
        /Flags 34 /FontWeight 700 /ItalicAngle -11 /FontStretch /Condensed /MissingWidth 250 >> >> >> >>";

/// An unembedded TrueType font that is not a standard 14 name: the resolver
/// gets its real name, descriptor style and the characters its encoding
/// needs; the glyphs come from the font it returns, positioned by `/Widths`
/// and not stretched.
#[test]
fn unembedded_simple_font_uses_the_resolved_font() {
    // "Installed fonts": the resolver answers simple queries with Times.
    let (r, queries) = resolver(Some(StandardFont::TimesRoman), None);
    let rec = run(pdf(CALIBRI, b"BT /F1 10 Tf (ABC) Tj ET", &[]), r);

    let q = simple_queries(&queries);
    assert_eq!(q.len(), 1, "one simple query per font");
    let q = &q[0];
    assert_eq!(q.post_script_name.as_deref(), Some("Calibri,Bold"));
    assert_eq!(q.font_name.as_deref(), Some("Calibri,Bold"));
    assert_eq!(q.font_family.as_deref(), Some("Calibri"));
    assert_eq!(q.font_weight, 700);
    assert!(q.is_bold && q.is_italic && q.is_serif && !q.is_symbolic && !q.is_fixed_pitch);
    assert_eq!(q.italic_angle, -11.0);
    assert_eq!(q.font_stretch, crate::font::FontStretch::Condensed);
    assert!(q.needed_chars.contains(&'A') && q.needed_chars.contains(&'\u{10D}'), "{:?}", q.needed_chars);
    assert!(q.needed_chars.contains(&'\u{20AC}'), "WinAnsi 0x80 is the euro sign");
    assert!(!q.needed_chars.contains(&'B'), "code 66 is replaced by /Differences");

    // The glyph for `A` is the resolved font's (Times), not Helvetica.
    assert_eq!(rec.0.len(), 3);
    assert_eq!(rec.0[0].0, outline_of(StandardFont::TimesRoman, b'A'));
    assert_ne!(rec.0[0].0, outline_of(StandardFont::Helvetica, b'A'));
    // `/Widths` position the glyphs; no horizontal stretch.
    let x: Vec<f64> = rec.0.iter().map(|g| g.1.translation().x).collect();
    assert!((x[1] - x[0] - 6.0).abs() < 1e-9 && (x[2] - x[1] - 7.0).abs() < 1e-9, "{x:?}");
    for g in &rec.0 {
        assert!((g.1.as_coeffs()[0] - 0.01).abs() < 1e-12, "not stretched: {:?}", g.1);
    }
    // Unicode for text extraction goes through the encoding.
    assert_eq!(rec.0[1].2, Some('\u{10D}'));
}

/// The default resolver (and any resolver returning `None` for a simple
/// query) keeps upstream's standard-font substitute, stretched to
/// `/Widths`.
#[test]
fn unresolved_simple_font_keeps_the_standard_substitute() {
    let (r, queries) = resolver(None, None);
    let rec = run(pdf(CALIBRI, b"BT /F1 10 Tf (A) Tj ET", &[]), r);
    assert_eq!(simple_queries(&queries).len(), 1);
    // Serif flag, bold, italic: Times Bold Italic, stretched to 600.
    assert_eq!(rec.0[0].0, outline_of(StandardFont::TimesBoldItalic, b'A'));
    assert!((rec.0[0].1.as_coeffs()[0] - 0.01).abs() > 1e-6);

    let rec = run(pdf(CALIBRI, b"BT /F1 10 Tf (A) Tj ET", &[]), InterpreterSettings::default().font_resolver);
    assert_eq!(rec.0[0].0, outline_of(StandardFont::TimesBoldItalic, b'A'));
}

/// A standard 14 name is still a standard query (the resolver may hand out
/// a metric-compatible installed font), never a simple one.
#[test]
fn standard_14_names_stay_standard_queries() {
    let res = "/Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >> /F2 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Narrow >> >> >>";
    let (r, queries) = resolver(Some(StandardFont::TimesRoman), None);
    run(pdf(res, b"BT /F1 10 Tf (A) Tj /F2 10 Tf (A) Tj ET", &[]), r);
    let q = queries.lock().unwrap();
    assert!(q.iter().any(|q| matches!(q, FontQuery::Standard(StandardFont::HelveticaBold))));
    let simple: Vec<_> = q
        .iter()
        .filter_map(|q| match q {
            FontQuery::Fallback(f) if f.simple => f.post_script_name.clone(),
            _ => None,
        })
        .collect();
    // Helvetica-Narrow merely looks like a standard font: its real name is
    // asked for.
    assert_eq!(simple, ["Helvetica-Narrow"]);
}

/// A symbolic font without an encoding, resolved to a font with glyph
/// names but no symbol `cmap`: codes are taken as Latin-1 characters.
#[test]
fn symbolic_simple_font_maps_codes() {
    let res = "/Resources << /Font << /F1 << /Type /Font /Subtype /TrueType /BaseFont /SomeSymbols
        /FirstChar 65 /LastChar 65 /Widths [500]
        /FontDescriptor << /Type /FontDescriptor /FontName /SomeSymbols /Flags 4 >> >> >> >>";
    let (r, queries) = resolver(Some(StandardFont::Helvetica), None);
    let rec = run(pdf(res, b"BT /F1 10 Tf (A) Tj ET", &[]), r);
    let q = simple_queries(&queries);
    assert!(q[0].is_symbolic && q[0].needed_chars.is_empty());
    assert_eq!(rec.0[0].0, outline_of(StandardFont::Helvetica, b'A'));
}

const ALPHA: &str = "/Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica
    /Encoding << /Differences [65 /alpha] >> >> >> >>";

/// Helvetica (Foxit Sans) has no `alpha`: the glyph comes from the font the
/// resolver gives for Greek (here Foxit Symbol), keeping Helvetica's width.
#[test]
fn missing_glyph_of_unembedded_font_falls_back_per_script() {
    let (r, queries) = resolver(None, Some(StandardFont::Symbol));
    let rec = run(pdf(ALPHA, b"BT /F1 10 Tf (AB) Tj ET", &[]), r);
    let scripts = script_queries(&queries);
    assert_eq!(scripts.len(), 1, "one query per script and font");
    let q = &scripts[0];
    assert_eq!(q.fallback_script, Some(FallbackScript::Greek));
    assert!(q.post_script_name.is_none() && !q.simple, "style only");
    // Symbol's code 0x61 is alpha.
    let alpha = outline_of(StandardFont::Symbol, b'a');
    assert_eq!(rec.0[0].0, alpha);
    assert_eq!(rec.0[0].2, Some('\u{3B1}'));
    assert_eq!(rec.0[1].0, outline_of(StandardFont::Helvetica, b'B'));
    // Without a fallback font: Helvetica's (hidden) .notdef.
    let (r, _) = resolver(None, None);
    let rec = run(pdf(ALPHA, b"BT /F1 10 Tf (A) Tj ET", &[]), r);
    assert!(rec.0[0].0.segments().next().is_none());
}

/// An embedded font is never given fallback glyphs.
#[test]
fn embedded_fonts_get_no_fallback() {
    let (data, _): (FontData, u32) = StandardFont::Helvetica.get_font_data();
    let file = stream("", (*data).as_ref());
    let res = "/Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /ABCDEF+Foxit
        /Encoding << /Differences [65 /alpha] >> /FirstChar 65 /LastChar 65 /Widths [500]
        /FontDescriptor << /Type /FontDescriptor /FontName /ABCDEF+Foxit /Flags 32 /FontFile 5 0 R >> >> >> >>";
    let (r, queries) = resolver(None, Some(StandardFont::Symbol));
    let rec = run(pdf(res, b"BT /F1 10 Tf (A) Tj ET", &[file]), r);
    assert!(script_queries(&queries).is_empty());
    assert_ne!(rec.0[0].0, outline_of(StandardFont::Symbol, b'a'));
}

/// An unembedded CID font whose resolved font lacks a character the
/// `/ToUnicode` map names: the glyph comes from the per-script fallback
/// instead of a guess by CID.
#[test]
fn unembedded_cid_font_falls_back_per_glyph() {
    let to_unicode = stream(
        "",
        b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /T def 1 begincodespacerange <0000> <FFFF> endcodespacerange 2 beginbfchar <0001> <03B1> <0002> <0041> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end",
    );
    let res = "/Resources << /Font << /F1 << /Type /Font /Subtype /Type0 /BaseFont /SomeFont /Encoding /Identity-H /ToUnicode 5 0 R
        /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 /BaseFont /SomeFont
            /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >>
            /FontDescriptor << /Type /FontDescriptor /FontName /SomeFont /Flags 32 >> /DW 600 >>] >> >> >>";
    let (r, queries) = resolver(None, Some(StandardFont::Symbol));
    let rec = run(pdf(res, b"BT /F1 10 Tf <00010002> Tj ET", &[to_unicode]), r);
    assert_eq!(script_queries(&queries).len(), 1);
    assert_eq!(rec.0[0].0, outline_of(StandardFont::Symbol, b'a'));
    // `A` exists in the resolved font (Helvetica): no fallback.
    assert_eq!(rec.0[1].0, outline_of(StandardFont::Helvetica, b'A'));
}
