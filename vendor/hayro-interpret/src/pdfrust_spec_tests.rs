//! pdfrust: tests of the spec-coverage additions (transparency group
//! attributes, soft mask fallbacks, ExtGState parameters, default colour
//! spaces, output intent CMYK, transfer functions, annotations, font
//! warnings), on small generated PDFs.

use crate::color::{Color, ColorSpace, ColorSpaceInfo};
use crate::font::GlyphRun;
use crate::{
    AnnotationInfo, BlendMode, CacheKey, ClipPath, Context, Device, DrawMode, DrawProps,
    GroupAttributes, Image, ImageDrawProps, InterpreterCache, InterpreterSettings,
    InterpreterWarning, MaskType, MissingFontKind, Paint, PaintParams, RenderTarget,
    RenderingIntent, SoftMask, interpret_page,
};
use hayro_syntax::Pdf;
use kurbo::{Affine, BezPath, Point, Rect};
use std::sync::{Arc, Mutex};

/// What a page drew.
#[derive(Default)]
struct Rec {
    /// Solid colours of fills and strokes, in order.
    colors: Vec<Color>,
    params: Vec<PaintParams>,
    blend_modes: Vec<BlendMode>,
    transforms: Vec<Affine>,
    /// Mask type and background (RGBA8) of each fill's soft mask.
    masks: Vec<Option<(MaskType, [u8; 4])>>,
    groups: Vec<GroupAttributes>,
    annotations: Vec<AnnotationInfo>,
    /// Paint operations between `begin_annotation` and `end_annotation`.
    annotation_draws: usize,
    in_annotation: bool,
    image_keys: Vec<Option<u128>>,
}

impl Rec {
    fn paint(&mut self, props: &DrawProps<'_>) {
        if let Paint::Color(c) = &props.paint {
            self.colors.push(c.clone());
        }
        self.params.push(props.params);
        self.blend_modes.push(props.blend_mode);
        self.transforms.push(props.transform);
        self.masks.push(
            props
                .soft_mask
                .as_ref()
                .map(|m| (m.mask_type(), m.background_color().to_rgba().to_rgba8())),
        );
        if self.in_annotation {
            self.annotation_draws += 1;
        }
    }
}

impl<'a> Device<'a> for Rec {
    fn draw_path(&mut self, _: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
        self.paint(&props);
    }
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn push_transparency_group_with(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        group: &GroupAttributes,
    ) {
        self.groups.push(group.clone());
    }
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        self.paint(&props);
    }
    fn draw_image(&mut self, image: Image<'a, '_>, _: ImageDrawProps<'a>) {
        if let Image::Raster(r) = &image {
            self.image_keys.push(r.decode_key());
        }
    }
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
    fn begin_annotation(&mut self, info: &AnnotationInfo) {
        self.annotations.push(info.clone());
        self.in_annotation = true;
    }
    fn end_annotation(&mut self) {
        self.in_annotation = false;
    }
}

/// A stream object body.
fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    s.extend_from_slice(data);
    s.extend_from_slice(b"\nendstream");
    s
}

/// A one-page PDF: the page dictionary gets `page` (resources, annotations,
/// ...), its content is object 4, `extra` are objects 5, 6, ...
fn pdf(page: &str, content: &[u8], extra: &[Vec<u8>]) -> Vec<u8> {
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

fn run_with(data: Vec<u8>, mut settings: InterpreterSettings) -> (Rec, Vec<InterpreterWarning>) {
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let sink = warnings.clone();
    settings.warning_sink = Arc::new(move |w| sink.lock().unwrap().push(w));
    let pdf = Pdf::new(Arc::new(data)).unwrap();
    let page = &pdf.pages()[0];
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(
        Affine::IDENTITY,
        Rect::new(0.0, 0.0, 200.0, 200.0),
        &cache,
        page.xref(),
        settings,
    );
    let mut rec = Rec::default();
    interpret_page(page, &mut ctx, &mut rec);
    drop(ctx);
    let w = warnings.lock().unwrap().clone();
    (rec, w)
}

fn run(data: Vec<u8>) -> Rec {
    run_with(data, InterpreterSettings::default()).0
}

#[test]
fn transparency_group_attributes_reach_the_device() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency /I true /K true /CS /DeviceCMYK >>",
        b"0 0 5 5 re f",
    );
    let plain = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency >>",
        b"0 0 5 5 re f",
    );
    let rec = run(pdf(
        "/Resources << /XObject << /X1 5 0 R /X2 6 0 R >> >>",
        b"/X1 Do /X2 Do",
        &[form, plain],
    ));
    assert_eq!(rec.groups.len(), 2);
    let g = &rec.groups[0];
    assert!(g.isolated && g.knockout);
    assert!(matches!(g.color_space.as_ref().map(|c| c.info()), Some(ColorSpaceInfo::DeviceCmyk)));
    let g = &rec.groups[1];
    assert!(!g.isolated && !g.knockout && g.color_space.is_none());
}

#[test]
fn luminosity_mask_without_group_color_space_is_kept() {
    let with_group = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency >>",
        b"1 g 0 0 10 10 re f",
    );
    let without_group = stream("/Type /XObject /Subtype /Form /BBox [0 0 10 10]", b"1 g 0 0 10 10 re f");
    let rec = run(pdf(
        "/Resources << /ExtGState << /M1 << /SMask << /S /Luminosity /G 5 0 R /BC [0.5] >> >> /M2 << /SMask << /S /Luminosity /G 6 0 R >> >> >> >>",
        b"q /M1 gs 0 0 10 10 re f Q q /M2 gs 0 0 10 10 re f Q",
        &[with_group, without_group],
    ));
    // The masks' own contents are not interpreted here (the device does
    // that), so the page draws exactly the two masked rectangles.
    assert_eq!(rec.masks.len(), 2);
    // `/BC [0.5]`: one component, so DeviceGray.
    assert_eq!(rec.masks[0], Some((MaskType::Luminosity, [128, 128, 128, 255])));
    // No `/Group` at all, no `/BC`: still a mask (black background).
    assert_eq!(rec.masks[1], Some((MaskType::Luminosity, [0, 0, 0, 255])));
}

#[test]
fn soft_mask_transfer_function_is_exposed() {
    let group = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Group << /S /Transparency /CS /DeviceGray >>",
        b"1 g 0 0 10 10 re f",
    );
    let data = pdf(
        "/Resources << /ExtGState << /M1 << /SMask << /S /Alpha /G 5 0 R /TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >> >> >> >> >>",
        b"/M1 gs 0 0 10 10 re f",
        &[group],
    );
    struct Lut(Option<[u8; 256]>, Option<GroupAttributes>);
    impl<'a> Device<'a> for Lut {
        fn draw_path(&mut self, _: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
            if let Some(m) = &props.soft_mask {
                self.0 = m.transfer_lut();
                self.1 = Some(m.group_attributes());
            }
        }
        fn push_clip_path(&mut self, _: &ClipPath) {}
        fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
        fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
        fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
    }
    let pdf = Pdf::new(Arc::new(data)).unwrap();
    let page = &pdf.pages()[0];
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(
        Affine::IDENTITY,
        Rect::new(0.0, 0.0, 200.0, 200.0),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut dev = Lut(None, None);
    interpret_page(page, &mut ctx, &mut dev);
    let lut = dev.0.expect("transfer function");
    assert_eq!((lut[0], lut[255]), (255, 0));
    let attrs = dev.1.unwrap();
    assert!(matches!(attrs.color_space.map(|c| c.info()), Some(ColorSpaceInfo::DeviceGray)));
}

#[test]
fn ext_g_state_rendering_intent_alpha_is_shape_and_text_knockout() {
    let rec = run(pdf(
        "/Resources << /ExtGState << /P1 << /AIS true /TK false /RI /Perceptual /OP true >> >> >>",
        b"0 0 1 1 re f /P1 gs 0 0 1 1 re f /Saturation ri 0 0 1 1 re S",
        &[],
    ));
    assert_eq!(rec.params[0], PaintParams::default());
    assert!(rec.params[0].text_knockout);
    let p = rec.params[1];
    assert_eq!(p.rendering_intent, RenderingIntent::Perceptual);
    assert!(p.alpha_is_shape && !p.text_knockout && p.overprint.on);
    assert_eq!(rec.params[2].rendering_intent, RenderingIntent::Saturation);
}

/// An explicit `/RelativeColorimetric` (operator or `/RI`) is told from a
/// graphics state that never named an intent; `q`/`Q` restore it.
#[test]
fn explicit_rendering_intent_is_marked() {
    let rec = run(pdf(
        "/Resources << /ExtGState << /G << /RI /RelativeColorimetric >> >> >>",
        b"0 0 1 1 re f q /RelativeColorimetric ri 0 0 1 1 re f Q 0 0 1 1 re f /G gs 0 0 1 1 re f",
        &[],
    ));
    let flags: Vec<(RenderingIntent, bool)> = rec.params.iter().map(|p| (p.rendering_intent, p.rendering_intent_explicit)).collect();
    use RenderingIntent::RelativeColorimetric as R;
    assert_eq!(flags, [(R, false), (R, true), (R, false), (R, true)]);
}

/// A shading pattern converts its colours with the intent set on it
/// (`ShadingPattern::with_rendering_intent`), part of its cache key; with
/// none, as before.
#[test]
fn shading_patterns_take_a_rendering_intent() {
    struct Shadings(Vec<crate::pattern::ShadingPattern>);
    impl<'a> Device<'a> for Shadings {
        fn draw_path(&mut self, _: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
            if let Paint::Pattern(p) = &props.paint
                && let crate::pattern::Pattern::Shading(s) = &**p
            {
                self.0.push(s.clone());
            }
        }
        fn push_clip_path(&mut self, _: &ClipPath) {}
        fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
        fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
        fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
    }
    let shading = "<< /ShadingType 2 /ColorSpace /DeviceCMYK /Coords [0 0 10 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0.2 0.5 0.1 0] /C1 [0 0 1 0] /N 1 >> /Background [0.1 0.2 0.3 0.4] >>";
    let data = pdf(&format!("/Resources << /Shading << /Sh1 {shading} >> >>"), b"/Sh1 sh", &[]);
    let pdf = Pdf::new(Arc::new(data)).unwrap();
    let page = &pdf.pages()[0];
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(Affine::IDENTITY, Rect::new(0.0, 0.0, 200.0, 200.0), &cache, page.xref(), InterpreterSettings::default());
    let mut dev = Shadings(Vec::new());
    interpret_page(page, &mut ctx, &mut dev);
    let s = dev.0.pop().expect("the shading");
    assert_eq!(s.rendering_intent, None);
    let with = s.clone().with_rendering_intent(Some(RenderingIntent::Saturation));
    assert_ne!(with.cache_key(), s.cache_key());
    // The built-in CMYK profile has one table: the same colours, through
    // the intent's transform.
    for x in [0.0, 0.3, 0.9] {
        assert_eq!(with.encode().sample(Point::new(x, 0.0)), s.encode().sample(Point::new(x, 0.0)));
    }
    let v = [0.2, 0.5, 0.1, 0.0];
    let cs = &s.shading.color_space;
    assert_eq!(crate::encode::convert(cs, &v, Some(RenderingIntent::Saturation)).to_rgba8(), cs.to_rgba_with_intent(&v, 1.0, RenderingIntent::Saturation).to_rgba8());
    assert_eq!(crate::encode::convert(cs, &v, None).to_rgba8(), cs.to_rgba(&v, 1.0).to_rgba8());
}

#[test]
fn default_color_spaces_replace_device_spaces() {
    let resources = "/Resources << /ColorSpace << /DefaultRGB [/CalRGB << /WhitePoint [0.9505 1 1.089] /Gamma [1.8 1.8 1.8] >>] >> >>";
    let content = b"0.2 0.4 0.6 rg 0 0 5 5 re f /DeviceRGB cs 0.2 0.4 0.6 sc 0 0 5 5 re f 0.5 g 0 0 1 1 re f BI /W 1 /H 1 /CS /RGB /BPC 8 ID abc EI";
    let rec = run(pdf(resources, content, &[]));
    for c in &rec.colors[..2] {
        assert!(matches!(c.color_space().info(), ColorSpaceInfo::DeviceRgb));
        assert!(c.color_space().substitute_space().is_some());
        assert_eq!(c.components(), &[0.2, 0.4, 0.6]);
    }
    assert!(rec.colors[2].color_space().substitute_space().is_none());
    // The inline image's colour depends on the page now.
    assert_eq!(rec.image_keys, vec![None]);

    // The same content without `/DefaultRGB`.
    let plain = run(pdf("", content, &[]));
    assert!(plain.colors[0].color_space().substitute_space().is_none());
    assert!(plain.image_keys[0].is_some());
    // CalRGB with gamma 1.8 shows 0.2 0.4 0.6 differently from DeviceRGB.
    assert_ne!(rec.colors[0].to_rgba().to_rgba8(), plain.colors[0].to_rgba().to_rgba8());
}

#[test]
fn output_intent_profile_renders_device_cmyk() {
    let icc = include_bytes!("../assets/CGATS001Compat-v2-micro.icc");
    let profile = ColorSpace::device_cmyk_with_profile(icc).expect("CMYK profile");
    assert!(ColorSpace::device_cmyk_with_profile(b"not a profile").is_none());
    let settings = InterpreterSettings { cmyk_profile: Some(profile), ..Default::default() };
    let (rec, _) = run_with(pdf("", b"0.1 0.2 0.3 0.4 k 0 0 5 5 re f", &[]), settings);
    let c = &rec.colors[0];
    assert!(matches!(c.color_space().info(), ColorSpaceInfo::DeviceCmyk));
    assert!(matches!(
        c.color_space().substitute_space().map(|s| s.info()),
        Some(ColorSpaceInfo::IccBased { components: 4, .. })
    ));
    // The same profile as the built-in one, so the same RGB.
    let plain = run(pdf("", b"0.1 0.2 0.3 0.4 k 0 0 5 5 re f", &[]));
    assert_eq!(c.to_rgba().to_rgba8(), plain.colors[0].to_rgba().to_rgba8());
}

#[test]
fn transfer_function_keeps_the_native_color() {
    let rec = run(pdf(
        "/Resources << /ExtGState << /T1 << /TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >> /op true /OPM 1 >> >> >>",
        b"/T1 gs 0 0 0 0 k 0 0 5 5 re f",
        &[],
    ));
    let c = &rec.colors[0];
    assert!(matches!(c.color_space().info(), ColorSpaceInfo::DeviceCmyk));
    assert_eq!(c.components(), &[0.0, 0.0, 0.0, 0.0]);
    assert!(c.transfer_function().is_some());
    assert!(c.overprint().on && c.overprint().nonzero_mode);
    // White paper through an inverting transfer function: black.
    let rgba = c.to_rgba().to_rgba8();
    assert!(rgba[0] < 5 && rgba[1] < 5 && rgba[2] < 5, "{rgba:?}");
    let plain = c.color_space().without_transfer_function();
    assert!(plain.transfer_function().is_none());
    assert!(plain.to_rgba(c.components(), 1.0).to_rgba8()[0] > 250);
}

const ANNOTS: &str = "/Annots [
    << /Type /Annot /Subtype /Highlight /Rect [10 10 50 30] /QuadPoints [10 30 50 30 10 10 50 10] /C [1 1 0] /CA 0.5 >>
    << /Type /Annot /Subtype /Square /F 2 /Rect [60 60 80 80] /C [1 0 0] >>
    << /Type /Annot /Subtype /Square /F 36 /Rect [60 60 80 80] /C [1 0 0] /IC [0 0 1] >>
    << /Type /Annot /Subtype /Circle /Rect [90 90 110 110] /C [0 1 0] >>
    << /Type /Annot /Subtype /Popup /Rect [0 0 10 10] >>
    << /Type /Annot /Subtype /Link /Rect [0 0 10 10] >>
]";

#[test]
fn annotation_flags_and_render_target() {
    let view = run(pdf(ANNOTS, b"", &[]));
    let subtypes: Vec<&str> = view.annotations.iter().map(|a| a.subtype.as_str()).collect();
    assert_eq!(subtypes, ["Highlight", "Circle"]);
    assert!(view.annotations.iter().all(|a| a.synthesized));
    // The highlight multiplies, at `/CA`.
    assert_eq!(view.blend_modes[0], BlendMode::Multiply);
    assert_eq!(view.colors[0].opacity(), 0.5);
    assert_eq!(view.annotation_draws, 2);

    let settings = InterpreterSettings { render_target: RenderTarget::Print, ..Default::default() };
    let (print, _) = run_with(pdf(ANNOTS, b"", &[]), settings);
    let subtypes: Vec<&str> = print.annotations.iter().map(|a| a.subtype.as_str()).collect();
    assert_eq!(subtypes, ["Square"]);
    // Filled (`/IC`) and stroked (`/C`): a fill and a stroke.
    assert_eq!(print.annotation_draws, 2);
}

#[test]
fn synthesized_appearances_for_markup_types() {
    let annots = "/Annots [
        << /Subtype /Underline /Rect [0 0 50 20] /QuadPoints [0 20 50 20 0 0 50 0] >>
        << /Subtype /StrikeOut /Rect [0 0 50 20] /QuadPoints [0 20 50 20 0 0 50 0] /C [1 0 0] >>
        << /Subtype /Squiggly /Rect [0 0 50 20] /QuadPoints [0 20 50 20 0 0 50 0] >>
        << /Subtype /Line /Rect [0 0 50 50] /L [0 0 50 50] /BS << /W 2 /S /D >> >>
        << /Subtype /Ink /Rect [0 0 50 50] /InkList [[0 0 10 10 20 0] [30 30]] /C [0 0 1] >>
        << /Subtype /Polygon /Rect [0 0 50 50] /Vertices [0 0 50 0 25 50] /IC [0.5] >>
        << /Subtype /PolyLine /Rect [0 0 50 50] /Vertices [0 0 50 0 25 50] >>
        << /Subtype /Text /Rect [100 100 120 120] >>
        << /Subtype /Link /Rect [0 0 10 10] /Border [0 0 1] /C [0 0 1] >>
        << /Subtype /Link /Rect [0 0 10 10] /Border [0 0 0] >>
        << /Subtype /FreeText /Rect [0 100 100 150] /DA (/Helv 10 Tf 1 0 0 rg) /Contents (Hello world, this wraps) /C [1 1 1] >>
        << /Subtype /Square /Rect [0 0 10 10] /C [] >>
    ]";
    let rec = run(pdf(annots, b"", &[]));
    let subtypes: Vec<&str> = rec.annotations.iter().map(|a| a.subtype.as_str()).collect();
    assert_eq!(
        subtypes,
        ["Underline", "StrikeOut", "Squiggly", "Line", "Ink", "Polygon", "PolyLine", "Text", "Link", "FreeText"]
    );
    // FreeText: background and at least one glyph run in the /DA colour.
    let red = rec.colors.iter().any(|c| c.to_rgba().to_rgba8() == [255, 0, 0, 255]);
    assert!(red);
}

#[test]
fn no_rotate_and_no_zoom_keep_the_anchor() {
    let annots = "/Rotate 90 /Annots [
        << /Subtype /Text /F 16 /Rect [100 100 120 120] >>
        << /Subtype /Text /F 8 /Rect [100 100 120 120] >>
    ]";
    let settings = InterpreterSettings { zoom: 2.0, ..Default::default() };
    let (rec, _) = run_with(pdf(annots, b"", &[]), settings);
    assert_eq!(rec.annotations.len(), 2);
    let anchor = Point::new(100.0, 120.0);
    assert_eq!(rec.annotations[0].anchor, anchor);
    let rotated = rec.transforms[0];
    let expected = Affine::rotate_about(std::f64::consts::FRAC_PI_2, anchor);
    for (a, b) in rotated.as_coeffs().iter().zip(expected.as_coeffs()) {
        assert!((a - b).abs() < 1e-9, "{rotated:?}");
    }
    let zoomed = rec.transforms.last().unwrap();
    assert_eq!(*zoomed, Affine::scale_about(0.5, anchor));
}

#[test]
fn missing_fonts_are_reported_with_their_names() {
    let resources = "/Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";
    let content = b"BT (c) Tj ET BT /F1 12 Tf (a) Tj ET BT /F1 12 Tf (a) Tj /F9 10 Tf (b) Tj /F9 10 Tf (b) Tj ET";
    let (_, warnings) = run_with(pdf(resources, content, &[]), InterpreterSettings::default());
    let missing: Vec<_> = warnings
        .iter()
        .filter_map(|w| match w {
            InterpreterWarning::MissingFont(m) => Some((m.kind, m.name.to_string(), m.standard)),
            _ => None,
        })
        .collect();
    assert_eq!(
        missing,
        [
            (MissingFontKind::NoFontSelected, String::new(), false),
            (MissingFontKind::NotEmbedded, "Helvetica".into(), true),
            (MissingFontKind::NotInResources, "F9".into(), false),
        ]
    );
}

#[test]
fn standard_font_names() {
    use crate::context::is_standard_font_name as std_name;
    assert!(std_name("Helvetica-Bold") && std_name("ABCDEF+Times-Roman"));
    assert!(std_name("Arial") && std_name("Arial,Bold") && std_name("ArialMT") && std_name("TimesNewRomanPS-BoldMT"));
    assert!(!std_name("Calibri") && !std_name("ArialNarrow") && !std_name("abcdef+Helvetica"));
}

#[test]
fn color_keeps_its_size() {
    assert_eq!(std::mem::size_of::<Color>(), 48);
    // `CacheKey` of a transferred colour paint is that of its RGB.
    let _ = Paint::Color(Color::from_rgba(crate::color::AlphaColor::BLACK)).cache_key();
}

const CAL_RGB: &str = "/DefaultRGB [/CalRGB << /WhitePoint [0.9505 1 1.089] /Gamma [1.8 1.8 1.8] >>]";
const CAL_GRAY: &str = "/DefaultGray [/CalGray << /WhitePoint [0.9505 1 1.089] /Gamma 2.2 >>]";

/// `/Default*` also replaces device spaces nested in Indexed bases and
/// Separation / DeviceN alternates.
#[test]
fn default_color_spaces_reach_nested_spaces() {
    let spaces = "/I1 [/Indexed /DeviceRGB 1 <336699 FFFFFF>]
        /S1 [/Separation /Spot /DeviceGray << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0.3] /N 1 >>]
        /N1 [/DeviceN [/A] /DeviceGray << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0.3] /N 1 >>]";
    let content = b"/I1 cs 0 sc 0 0 5 5 re f /S1 cs 1 sc 0 0 5 5 re f /N1 cs 1 sc 0 0 5 5 re f";
    let with = run(pdf(&format!("/Resources << /ColorSpace << {spaces} {CAL_RGB} {CAL_GRAY} >> >>"), content, &[]));
    let plain = run(pdf(&format!("/Resources << /ColorSpace << {spaces} >> >>"), content, &[]));
    for i in 0..3 {
        assert!(with.colors[i].color_space().has_substitute(), "{i}");
        assert!(!plain.colors[i].color_space().has_substitute(), "{i}");
        assert_ne!(with.colors[i].to_rgba().to_rgba8(), plain.colors[i].to_rgba().to_rgba8(), "{i}");
    }
    // `info()` still describes the space as written.
    assert!(matches!(with.colors[0].color_space().info(), ColorSpaceInfo::Indexed { .. }));
}

/// `sh` and shading patterns with a device space use `/Default*`.
#[test]
fn default_color_spaces_reach_shadings() {
    struct Shadings(Vec<bool>);
    impl<'a> Device<'a> for Shadings {
        fn draw_path(&mut self, _: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
            if let Paint::Pattern(p) = &props.paint
                && let crate::pattern::Pattern::Shading(s) = &**p
            {
                self.0.push(s.shading.color_space.has_substitute());
            }
        }
        fn push_clip_path(&mut self, _: &ClipPath) {}
        fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
        fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
        fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
    }
    let shading = "<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 10 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >>";
    let draw = |cs: &str| {
        let data = pdf(
            &format!("/Resources << /ColorSpace << {cs} >> /Shading << /Sh1 {shading} >> /Pattern << /P1 << /PatternType 2 /Shading {shading} >> >> >>"),
            b"/Sh1 sh /Pattern cs /P1 scn 0 0 5 5 re f",
            &[],
        );
        let pdf = Pdf::new(Arc::new(data)).unwrap();
        let page = &pdf.pages()[0];
        let cache = InterpreterCache::new();
        let mut ctx = Context::new(Affine::IDENTITY, Rect::new(0.0, 0.0, 200.0, 200.0), &cache, page.xref(), InterpreterSettings::default());
        let mut dev = Shadings(Vec::new());
        interpret_page(page, &mut ctx, &mut dev);
        dev.0
    };
    assert_eq!(draw(CAL_RGB), [true, true]);
    assert_eq!(draw(""), [false, false]);
}

/// A JPEG image without `/ColorSpace`: its component count (3) selects
/// DeviceRGB, so `/DefaultRGB` applies (the decoded pixels then depend on
/// the page: no `decode_key`).
#[test]
fn default_color_spaces_reach_images_without_color_space() {
    // SOI, SOF0 (8 bit, 1x1, 3 components), EOI: enough for the header.
    let jpeg = [0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x01, 0x00, 0x01, 0x03, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 0xFF, 0xD9];
    let image = stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /BitsPerComponent 8 /Filter /DCTDecode", &jpeg);
    let with = run(pdf(&format!("/Resources << /ColorSpace << {CAL_RGB} >> /XObject << /Im1 5 0 R >> >>"), b"/Im1 Do", &[image.clone()]));
    let plain = run(pdf("/Resources << /XObject << /Im1 5 0 R >> >>", b"/Im1 Do", &[image]));
    assert_eq!(with.image_keys, vec![None]);
    assert!(plain.image_keys[0].is_some());
}

/// Rendering intents in ICC conversions (`to_rgba_with_intent`): the
/// perceptual intent is what `to_rgba` gives; spaces without a profile are
/// unaffected (table selection: `color::icc::pdfrust_tests`).
#[test]
fn rendering_intent_is_applied_in_icc_conversions() {
    use crate::RenderingIntent::*;
    let rec = run(pdf("", b"0 0 0 0 k 0 0 5 5 re f 0.2 0.5 0.1 0 k 0 0 5 5 re f 0.5 g 0 0 5 5 re f", &[]));
    let paper = &rec.colors[0];
    assert_eq!(paper.to_rgba_with_intent(Perceptual).to_rgba8(), paper.to_rgba().to_rgba8());
    for intent in [Perceptual, RelativeColorimetric, Saturation, AbsoluteColorimetric] {
        let c = rec.colors[1].to_rgba_with_intent(intent).to_rgba8();
        assert_eq!(c[3], 255);
        // Device gray has no profile: unaffected.
        assert_eq!(rec.colors[2].to_rgba_with_intent(intent).to_rgba8(), rec.colors[2].to_rgba().to_rgba8());
    }
}
