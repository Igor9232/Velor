use crate::FillRule;
use crate::color::{ColorSpace, DeviceDefaults};
use crate::AnnotationInfo;
use crate::context::Context;
use crate::convert::{convert_line_cap, convert_line_join};
use crate::device::Device;
use crate::interpret::path::{
    close_path, end_path, fill_path, fill_path_impl, fill_stroke_path, stroke_path,
};
use crate::interpret::state::{TextStateFont, handle_gs};
use crate::interpret::text::TextRenderingMode;
use crate::pattern::{Pattern, ShadingPattern};
use crate::shading::Shading;
use crate::util::RectExt;
use crate::x_object::{FormXObject, ImageXObject, XObject};
use bitflags::bitflags;
use hayro_syntax::content::{ParallelLexer, TypedIter};
use hayro_syntax::content::ops::TypedInstruction;
use hayro_syntax::object::dict::keys::{ANNOTS, AP, AS, F, N, OC, RECT, SUBTYPE};
use hayro_syntax::object::{Array, Dict, Name, Object, Rect, Stream, dict_or_stream};
use hayro_syntax::page::{Page, Resources};
use kurbo::{Affine, Point, Shape};
use rustc_hash::FxHashMap;
use smallvec::smallvec;
use std::sync::Arc;

pub(crate) mod path;
pub(crate) mod stack;
pub(crate) mod state;
pub(crate) mod text;
mod annotation;


pub use state::ActiveTransferFunction;

pub use hayro_font::{CMapResolverFn, FontResolverFn};
/// A callback function for resolving warnings during interpretation.
pub type WarningSinkFn = Arc<dyn Fn(InterpreterWarning) + Send + Sync>;

#[derive(Clone)]
/// Settings that should be applied during the interpretation process.
pub struct InterpreterSettings {
    /// Nearly every PDF contains text. In most cases, PDF files embed the fonts they use, and
    /// hayro can therefore read the font files and do all the processing needed. However, there
    /// are two problems:
    /// - Fonts don't _have_ to be embedded, it's possible that the PDF file only defines the basic
    ///   metadata of the font, like its name, but relies on the PDF processor to find that font
    ///   in its environment.
    /// - The PDF specification requires a list of 14 fonts that should always be available to a
    ///   PDF processor. These include:
    ///   - Times New Roman (Normal, Bold, Italic, `BoldItalic`)
    ///   - Courier (Normal, Bold, Italic, `BoldItalic`)
    ///   - Helvetica (Normal, Bold, Italic, `BoldItalic`)
    ///   - `ZapfDingBats`
    ///   - Symbol
    ///
    /// Because of this, if any of the above situations occurs, this callback will be called, which
    /// expects the data of an appropriate font to be returned, if available. If no such font is
    /// provided, the text will most likely fail to render.
    ///
    /// For the font data, there are two different formats that are accepted:
    /// - Any valid TTF/OTF font.
    /// - A valid CFF font program.
    ///
    /// The following recommendations are given for the implementation of this callback function.
    ///
    /// For the standard fonts, in case the original fonts are available on the system, you should
    /// just return those. Otherwise, for Helvetica, Courier and Times New Roman, the best alternative
    /// are the corresponding fonts of the [Liberation font family](https://github.com/liberationfonts/liberation-fonts).
    /// If you prefer smaller fonts, you can use the [Foxit CFF fonts](https://github.com/LaurenzV/hayro/tree/master/assets/standard_fonts),
    /// which are much smaller but are missing glyphs for certain scripts.
    ///
    /// For the `Symbol` and `ZapfDingBats` fonts, you should also prefer the system fonts, and if
    /// not available to you, you can, similarly to above, use the corresponding fonts from Foxit.
    ///
    /// If you don't want having to deal with this, you can just enable the `embed-fonts` feature
    /// and use the default implementation of the callback.
    pub font_resolver: FontResolverFn,
    /// A callback for resolving cmaps that aren't embedded.
    ///
    /// When the PDF requires using a cmap that is not directly embedded in the PDF,
    /// this callback will be called to attempt fetching the data of the file.
    ///
    /// When the `embed-cmaps` feature is enabled, this uses `load_embedded`
    /// method from `hayro-cmap` by default, which embeds the cmap files for
    /// all 61 predefined cmaps
    /// that the PDF specification requires to be readily available on a system.
    /// Otherwise, you can implement your custom logic for lazily fetching the
    /// data. If you are fine not supporting such PDFs, you can simply pass a closure
    /// that always returns `None`.
    pub cmap_resolver: CMapResolverFn,
    /// In certain cases, `hayro` will emit a warning in case an issue was encountered while interpreting
    /// the PDF file. Providing a callback allows you to catch those warnings and handle them, if desired.
    pub warning_sink: WarningSinkFn,
    /// Which parts of a page should be rendered.
    pub render_content: RenderContent,
    /// pdfrust: whether the page is rendered for the screen or for print.
    /// It decides which annotations are drawn (`NoView`, `Print` flags).
    /// Default: [`RenderTarget::View`].
    pub render_target: RenderTarget,
    /// pdfrust: how much the initial transform magnifies beyond 100 %
    /// (1.0 = one unit of default user space is shown at its nominal size).
    /// Annotations with the `NoZoom` flag are scaled by `1 / zoom` about the
    /// upper-left corner of their rectangle, so they keep their size. A
    /// device that records once and renders at many zoom levels leaves this
    /// at 1.0 and uses [`crate::Device::begin_annotation`] instead.
    /// Default: 1.0.
    pub zoom: f64,
    /// pdfrust: the space `DeviceCMYK` is rendered through when the content
    /// has no `/DefaultCMYK`: normally the document's output intent
    /// (`/OutputIntents` `/DestOutputProfile`), made with
    /// [`ColorSpace::device_cmyk_with_profile`]. `None` (the default): the
    /// built-in profile. Colours keep reporting `DeviceCMYK`
    /// ([`ColorSpace::info`]).
    pub cmyk_profile: Option<ColorSpace>,
    /// pdfrust: decides whether optional content is visible: called with
    /// the optional content dictionary (an OCG or an OCMD) of every marked
    /// content sequence `BDC /OC`, XObject `/OC` and annotation `/OC`, and
    /// its object identifier when it is an indirect object. `None` (the
    /// default): the catalog's default configuration (`/OCProperties /D`
    /// `/BaseState`, `/ON`, `/OFF`; OCMD `/P` policies) decides.
    pub optional_content: Option<OptionalContentFn>,
    /// pdfrust: which annotations are drawn at all (before the `Hidden`,
    /// `NoView` / `Print` flags and optional content decide), for the print
    /// modes "document" ([`AnnotationFilter::None`]), "document and
    /// markups" ([`AnnotationFilter::All`] or [`AnnotationFilter::Markup`])
    /// and "form fields only" ([`AnnotationFilter::Widgets`]).
    /// Default: [`AnnotationFilter::All`].
    pub annotation_filter: AnnotationFilter,
}

/// pdfrust: see [`InterpreterSettings::annotation_filter`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnnotationFilter {
    /// Every annotation (subject to its flags).
    #[default]
    All,
    /// No annotation (the page content only).
    None,
    /// Markup and other non-form annotations: everything except `Widget`
    /// and `Link`.
    Markup,
    /// Form fields only (`Widget`).
    Widgets,
}

impl AnnotationFilter {
    /// Whether an annotation of this `/Subtype` is drawn.
    pub fn allows(self, subtype: &str) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Markup => !matches!(subtype, "Widget" | "Link"),
            Self::Widgets => subtype == "Widget",
        }
    }
}

/// pdfrust: see [`InterpreterSettings::optional_content`]; returns whether
/// the content is visible (nesting is handled by the interpreter).
pub type OptionalContentFn = Arc<
    dyn Fn(&Dict<'_>, Option<hayro_syntax::object::ObjectIdentifier>) -> bool + Send + Sync,
>;

/// pdfrust: what a page is rendered for ([`InterpreterSettings::render_target`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderTarget {
    /// On screen: annotations with `Hidden` or `NoView` are skipped.
    #[default]
    View,
    /// For printing: only annotations with the `Print` flag (and without
    /// `Hidden`) are drawn.
    Print,
}

impl Default for InterpreterSettings {
    fn default() -> Self {
        Self {
            #[cfg(not(feature = "embed-fonts"))]
            font_resolver: Arc::new(|_| None),
            #[cfg(feature = "embed-fonts")]
            // pdfrust: simple-font and per-glyph fallback queries get
            // nothing (the interpreter then uses the standard substitutes
            // exactly as upstream did).
            font_resolver: Arc::new(|query| match query {
                crate::font::FontQuery::Standard(s) => Some(s.get_font_data()),
                crate::font::FontQuery::Fallback(f) if f.simple || f.fallback_script.is_some() => None,
                crate::font::FontQuery::Fallback(f) => Some(f.pick_standard_font().get_font_data()),
            }),
            #[cfg(feature = "embed-cmaps")]
            cmap_resolver: Arc::new(hayro_cmap::load_embedded),
            #[cfg(not(feature = "embed-cmaps"))]
            cmap_resolver: Arc::new(|_| None),
            warning_sink: Arc::new(|_| {}),
            render_content: RenderContent::all(),
            render_target: RenderTarget::View,
            zoom: 1.0,
            cmyk_profile: None,
            optional_content: None,
            annotation_filter: AnnotationFilter::All,
        }
    }
}

bitflags! {
    /// The parts of a page that should be rendered.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RenderContent: u8 {
        /// The content stream of the page.
        const PAGE = 1 << 0;
        /// The annotations of the page.
        const ANNOTATIONS = 1 << 1;
    }
}

#[derive(Clone, Debug)]
/// Warnings that can occur while interpreting a PDF file.
///
/// pdfrust: no longer `Copy` (a [`MissingFont`] carries the font's name).
#[non_exhaustive]
pub enum InterpreterWarning {
    /// A font could not be loaded.
    ///
    /// pdfrust: emitted as before, right after the [`MissingFont`] warning
    /// of the same font (kind [`MissingFontKind::LoadFailed`]).
    UnsupportedFont,
    /// An image failed to decode.
    ImageDecodeFailure,
    /// An annotation has an `AP` dictionary, but its normal appearance could not
    /// be selected or loaded, so the annotation was not drawn.
    UnresolvedAnnotationAppearance,
    /// pdfrust: text is drawn with a font that is not the one the document
    /// embeds: its program is not embedded (the font resolver was asked for
    /// a standard or fallback font), it failed to load, or no font was
    /// selected. Emitted once per font and page (per [`crate::Context`]).
    MissingFont(MissingFont),
}

/// pdfrust: a font the document does not supply, see
/// [`InterpreterWarning::MissingFont`].
#[derive(Clone, Debug)]
pub struct MissingFont {
    /// `/BaseFont` of the font (of its descendant for `Type0`), as written
    /// (a subset prefix like `ABCDEF+` included); for
    /// [`MissingFontKind::NotInResources`] the resource name given to `Tf`;
    /// empty if there is none.
    pub name: Arc<str>,
    /// `/Subtype` of the font dictionary (`Type1`, `TrueType`, `Type0`, ...),
    /// empty if unknown.
    pub subtype: Arc<str>,
    /// What happened.
    pub kind: MissingFontKind,
    /// The name is one of the standard 14 fonts (or one of their usual
    /// aliases such as `Arial`), which the font resolver is asked for as
    /// [`crate::font::FontQuery::Standard`].
    pub standard: bool,
}

/// pdfrust: why a font is missing ([`MissingFont::kind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingFontKind {
    /// The font dictionary has no embedded font program; the glyphs come
    /// from what the font resolver returned for it (if it returned
    /// nothing, the text is not drawn).
    NotEmbedded,
    /// The font could not be loaded at all (broken program, unsupported
    /// type, or the resolver returned nothing for a non-embedded font);
    /// Helvetica from the font resolver is used instead.
    LoadFailed,
    /// `Tf` names a font that is not in the resources; Helvetica from the
    /// font resolver is used.
    NotInResources,
    /// Text is shown without any `Tf`; Helvetica from the font resolver is
    /// used.
    NoFontSelected,
}

/// interpret the contents of the page and render them into the device.
///
/// pdfrust: a thin generic shim over `interpret_page_dyn`, so the
/// interpreter is compiled once instead of once per device type (see
/// README.pdfrust.md, "Binary size").
#[inline]
pub fn interpret_page<'a>(
    page: &Page<'a>,
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
) {
    interpret_page_dyn(page, context, device);
}

/// pdfrust: the body of [`interpret_page`], on a `dyn Device`.
fn interpret_page_dyn<'a>(page: &Page<'a>, context: &mut Context<'a>, device: &mut dyn Device<'a>) {
    let resources = page.resources();
    let render_content = context.settings.render_content;

    if render_content.contains(RenderContent::PAGE) {
        // pdfrust: a large content stream is lexed on other threads while it
        // is interpreted here (same instructions, see hayro-syntax's
        // `content::parallel`).
        match page.page_stream() {
            Some(data) if ParallelLexer::worthwhile(data) && parallel_lex_workers() > 0 => {
                let workers = parallel_lex_workers();
                let lexer = ParallelLexer::new(data, workers);
                std::thread::scope(|s| {
                    struct CancelOnDrop<'l>(&'l ParallelLexer);
                    impl Drop for CancelOnDrop<'_> {
                        fn drop(&mut self) {
                            self.0.cancel();
                        }
                    }
                    let lexer = &lexer;
                    let _cancel = CancelOnDrop(lexer);
                    for _ in 0..workers {
                        // Without a worker the iterator lexes the chunks itself.
                        let _ = std::thread::Builder::new()
                            .name("hayro-lex".into())
                            .spawn_scoped(s, move || lexer.work(data));
                    }
                    interpret_dyn(TypedIter::parallel(data, lexer), resources, context, device);
                });
            }
            _ => interpret_dyn(page.typed_operations(), resources, context, device),
        }
    }

    if render_content.contains(RenderContent::ANNOTATIONS)
        && let Some(annot_arr) = page.raw().get::<Array<'_>>(ANNOTS)
    {
        let page_rotation = match page.rotation() {
            hayro_syntax::page::Rotation::None => 0,
            hayro_syntax::page::Rotation::Horizontal => 90,
            hayro_syntax::page::Rotation::Flipped => 180,
            hayro_syntax::page::Rotation::FlippedHorizontal => 270,
        };
        for annot in annot_arr.iter::<Dict<'_>>() {
            interpret_annotation(&annot, page_rotation, resources, context, device);
        }
    }
}

/// pdfrust: threads that lex a large page content stream ahead of the
/// interpreter (0: lex on the interpreting thread only, also with
/// `PDFRUST_SERIAL_LEX=1`). Two keep ahead of the interpreter and a
/// recording device; one or three measured slower on testdata/poster,
/// vectors and clipped.pdf.
fn parallel_lex_workers() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        if std::env::var_os("PDFRUST_SERIAL_LEX").is_some() {
            return 0;
        }
        std::thread::available_parallelism().map_or(1, |n| n.get()).saturating_sub(1).min(2)
    })
}

/// pdfrust: the spaces that stand in for the device colour spaces in a
/// content stream with these resources (`/DefaultGray`, `/DefaultRGB`,
/// `/DefaultCMYK`; for CMYK otherwise `InterpreterSettings::cmyk_profile`).
/// Cheap when the resources name no colour spaces.
fn device_defaults<'a>(resources: &Resources<'a>, context: &mut Context<'a>) -> DeviceDefaults {
    let mut defaults = DeviceDefaults::default();
    if let Some(profile) = &context.settings.cmyk_profile {
        defaults.cmyk = DeviceDefaults::output_intent(profile);
    }
    if resources.color_spaces.is_empty() {
        return defaults;
    }
    let mut lookup = |key: &'static [u8]| {
        if !resources.color_spaces.contains_key(key) {
            return None;
        }
        context.get_color_space(resources, &Name::new_unescaped(key))
    };
    if let Some(cs) = lookup(b"DefaultGray").and_then(ColorSpace::substitute_gray) {
        defaults.gray = Some(cs);
    }
    if let Some(cs) = lookup(b"DefaultRGB").and_then(ColorSpace::substitute_rgb) {
        defaults.rgb = Some(cs);
    }
    if let Some(cs) = lookup(b"DefaultCMYK").and_then(ColorSpace::substitute_cmyk) {
        defaults.cmyk = Some(cs);
    }
    defaults
}

/// pdfrust: a shading pattern whose shading uses a device space, through
/// the content stream's `/Default*` substitute.
fn with_shading_defaults<'a>(pattern: Pattern<'a>, defaults: &DeviceDefaults) -> Pattern<'a> {
    match pattern {
        Pattern::Shading(mut sp) => {
            if let Some(cs) = defaults.apply_nested(&sp.shading.color_space) {
                let mut shading = (*sp.shading).clone();
                shading.color_space = cs;
                sp.shading = Arc::new(shading);
            }
            Pattern::Shading(sp)
        }
        other => other,
    }
}

fn interpret_annotation<'a>(
    annot: &Dict<'a>,
    page_rotation: u32,
    resources: &Resources<'a>,
    context: &mut Context<'a>,
    device: &mut dyn Device<'a>,
) {
    use crate::types::annotation_flags::*;

    let flags = annot.get::<u32>(F).unwrap_or(0);

    // pdfrust: `Hidden` always; `NoView` on screen; without `Print` when
    // printing (12.5.3).
    if flags & HIDDEN != 0 {
        return;
    }
    match context.settings.render_target {
        RenderTarget::View if flags & NO_VIEW != 0 => return,
        RenderTarget::Print if flags & PRINT == 0 => return,
        _ => {}
    }

    // pdfrust: an annotation in hidden optional content (`/OC`, 12.5.2).
    if let Some(oc) = annot.get::<Dict<'_>>(OC)
        && !context
            .ocg_state
            .evaluate(&oc, annot.get_ref(OC).map(Into::into))
    {
        return;
    }

    let subtype = annot
        .get::<Name<'_>>(SUBTYPE)
        .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned())
        .unwrap_or_default();
    if flags & INVISIBLE != 0 && !annotation::is_standard_subtype(&subtype) {
        return;
    }
    // pdfrust: `InterpreterSettings::annotation_filter` (print modes).
    if !context.settings.annotation_filter.allows(&subtype) {
        return;
    }

    let appearance = appearance_stream(annot).and_then(|o| FormXObject::new(&o));
    let synthesized = if appearance.is_none() {
        if annot.get::<Dict<'_>>(AP).is_some() {
            (context.settings.warning_sink)(InterpreterWarning::UnresolvedAnnotationAppearance);
            return;
        }
        match annotation::synthesize(annot, &subtype, context.xref) {
            Some(s) => Some(s),
            None => return,
        }
    } else {
        None
    };

    let Some(rect) = annot.get::<Rect>(RECT) else {
        return;
    };
    let annot_rect = rect.to_kurbo().abs();
    let anchor = Point::new(annot_rect.x0, annot_rect.y1);

    // pdfrust: `NoRotate`: turn the appearance about the upper-left corner
    // of the rectangle by the page's rotation, so that it stays upright on
    // the rotated page; `NoZoom`: keep its nominal size at
    // `InterpreterSettings::zoom` (12.5.3, Figures 78 and 79).
    let mut fixed = Affine::IDENTITY;
    if flags & NO_ROTATE != 0 && page_rotation % 360 != 0 {
        fixed = Affine::rotate_about((page_rotation as f64).to_radians(), anchor);
    }
    let zoom = context.settings.zoom;
    if flags & NO_ZOOM != 0 && zoom.is_finite() && zoom > 0.0 && zoom != 1.0 {
        fixed = fixed * Affine::scale_about(1.0 / zoom, anchor);
    }

    let info = AnnotationInfo {
        subtype,
        flags,
        rect: annot_rect,
        anchor,
        synthesized: synthesized.is_some(),
    };
    device.begin_annotation(&info);

    if let Some(apx) = appearance {
        // 12.5.5. Appearance streams
        // "The algorithm outlined in this subclause shall be used
        // to map from the coordinate system of the appearance XObject."

        // 1) The appearance’s bounding box (specified by its BBox entry)
        // shall be transformed, using Matrix, to produce a
        // quadrilateral with arbitrary orientation. The transformed
        // appearance box is the smallest upright rectangle that
        // encompasses this quadrilateral.
        let transformed_rect = (apx.matrix
            * kurbo::Rect::new(
                apx.bbox[0] as f64,
                apx.bbox[1] as f64,
                apx.bbox[2] as f64,
                apx.bbox[3] as f64,
            )
            .to_path(0.1))
        .bounding_box();

        // 2) A matrix A shall be computed that scales and translates
        // the transformed appearance box to align with the edges
        // of the annotation’s rectangle (specified by the Rect entry).
        // A maps the lower-left corner (the corner with the smallest
        // x and y coordinates) and the upper-right corner (the
        // corner with the greatest x and y coordinates) of the
        // transformed appearance box to the corresponding corners
        // of the annotation’s rectangle.
        // pdfrust: the rectangle as given (upstream did not normalize it
        // either, and a flipped /Rect then flips the appearance).
        let annot_rect = rect.to_kurbo();
        let sx = annot_rect.width() / transformed_rect.width();
        let sy = annot_rect.height() / transformed_rect.height();
        let affine = Affine::new([
            sx,
            0.0,
            0.0,
            sy,
            annot_rect.x0 - sx * transformed_rect.x0,
            annot_rect.y0 - sy * transformed_rect.y0,
        ]);

        // 3) Matrix shall be concatenated with A to form a matrix
        // AA that maps from the appearance’s coordinate system to
        // the annotation’s rectangle in default user space.
        context.save_state();
        context.pre_concat_affine(fixed * affine);
        context.push_root_transform();

        apx.draw(resources, context, device);
        context.pop_root_transform();
        context.restore_state(device);
    } else if let Some(synth) = synthesized {
        annotation::draw_synthesized(&synth, fixed, context, device);
    }

    device.end_annotation();
}
fn appearance_stream<'a>(annot: &Dict<'a>) -> Option<Stream<'a>> {
    match annot.get::<Dict<'_>>(AP)?.get::<Object<'_>>(N)? {
        Object::Stream(stream) => Some(stream),
        Object::Dict(states) => annot
            .get::<Name<'_>>(AS)
            .and_then(|state| states.get::<Stream<'_>>(state))
            .or_else(|| states.get::<Stream<'_>>(b"Off")),
        _ => None,
    }
}

/// Interpret the instructions from `ops` and render them into the device.
///
/// pdfrust: a thin generic shim over `interpret_dyn`, so the operator loop
/// and everything it calls are compiled once instead of once per device type
/// (see README.pdfrust.md, "Binary size").
#[inline]
pub fn interpret<'a>(
    ops: TypedIter<'_>,
    resources: &Resources<'a>,
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
) {
    interpret_dyn(ops, resources, context, device);
}

/// pdfrust: the body of [`interpret`], on a `dyn Device`; every nested
/// content stream (forms, patterns, Type 3 glyphs, soft masks, annotation
/// appearances) comes back here.
pub(crate) fn interpret_dyn<'a>(
    mut ops: TypedIter<'_>,
    resources: &Resources<'a>,
    context: &mut Context<'a>,
    device: &mut dyn Device<'a>,
) {
    let num_states = context.num_states();
    let mut font_dict_cache = FxHashMap::<Name<'a>, Dict<'a>>::default();
    let mut resolved_fonts = FxHashMap::<Name<'a>, TextStateFont<'a>>::default();
    // pdfrust: `/DefaultGray`, `/DefaultRGB`, `/DefaultCMYK` of these
    // resources (and the output intent CMYK profile) stand in for the device
    // spaces selected in this content stream.
    let defaults = device_defaults(resources, context);

    context.save_state();
    // pdfrust: inside `BT` ... `ET` (for `Device::end_text_object` at the
    // end of a stream that leaves the text object open).
    let mut in_text = false;

    while let Some(op) = ops.next() {
        match op {
            TypedInstruction::SaveState(_) => context.save_state(),
            TypedInstruction::StrokeColorDeviceRgb(s) => {
                context.stroke_paint_mut().color_space = defaults.rgb();
                context.stroke_paint_mut().color =
                    smallvec![s.0.as_f32(), s.1.as_f32(), s.2.as_f32()];
                context.stroke_paint_mut().pattern = None;
            }
            TypedInstruction::StrokeColorDeviceGray(s) => {
                context.stroke_paint_mut().color_space = defaults.gray();
                context.stroke_paint_mut().color = smallvec![s.0.as_f32()];
                context.stroke_paint_mut().pattern = None;
            }
            TypedInstruction::StrokeColorCmyk(s) => {
                context.stroke_paint_mut().color_space = defaults.cmyk();
                context.stroke_paint_mut().color =
                    smallvec![s.0.as_f32(), s.1.as_f32(), s.2.as_f32(), s.3.as_f32()];
                context.stroke_paint_mut().pattern = None;
            }
            TypedInstruction::LineWidth(w) => {
                context.stroke_props_mut().line_width = w.0.as_f32();
            }
            TypedInstruction::LineCap(c) => {
                context.stroke_props_mut().line_cap = convert_line_cap(c);
            }
            TypedInstruction::LineJoin(j) => {
                context.stroke_props_mut().line_join = convert_line_join(j);
            }
            TypedInstruction::MiterLimit(l) => {
                context.stroke_props_mut().miter_limit = l.0.as_f32();
            }
            TypedInstruction::Transform(t) => {
                context.pre_concat_transform(t);
            }
            TypedInstruction::RectPath(r) => {
                let rect = kurbo::Rect::new(
                    r.0.as_f64(),
                    r.1.as_f64(),
                    r.0.as_f64() + r.2.as_f64(),
                    r.1.as_f64() + r.3.as_f64(),
                );
                context.path_mut().extend(rect.path_elements(0.1));

                let p = Point::new(r.0.as_f64(), r.1.as_f64());
                *(context.last_point_mut()) = p;
                *(context.sub_path_start_mut()) = p;
            }
            TypedInstruction::MoveTo(m) => {
                let p = Point::new(m.0.as_f64(), m.1.as_f64());
                *(context.last_point_mut()) = p;
                *(context.sub_path_start_mut()) = p;
                context.path_mut().move_to(p);
            }
            TypedInstruction::FillPathEvenOdd(_) => {
                fill_path(context, device, FillRule::EvenOdd);
            }
            TypedInstruction::FillPathNonZero(_) => {
                fill_path(context, device, FillRule::NonZero);
            }
            TypedInstruction::FillPathNonZeroCompatibility(_) => {
                fill_path(context, device, FillRule::NonZero);
            }
            TypedInstruction::FillAndStrokeEvenOdd(_) => {
                fill_stroke_path(context, device, FillRule::EvenOdd);
            }
            TypedInstruction::FillAndStrokeNonZero(_) => {
                fill_stroke_path(context, device, FillRule::NonZero);
            }
            TypedInstruction::CloseAndStrokePath(_) => {
                close_path(context);
                stroke_path(context, device);
            }
            TypedInstruction::CloseFillAndStrokeEvenOdd(_) => {
                close_path(context);
                fill_stroke_path(context, device, FillRule::EvenOdd);
            }
            TypedInstruction::CloseFillAndStrokeNonZero(_) => {
                close_path(context);
                fill_stroke_path(context, device, FillRule::NonZero);
            }
            TypedInstruction::NonStrokeColorDeviceGray(s) => {
                context.fill_paint_mut().color_space = defaults.gray();
                context.fill_paint_mut().color = smallvec![s.0.as_f32()];
                context.fill_paint_mut().pattern = None;
            }
            TypedInstruction::NonStrokeColorDeviceRgb(s) => {
                context.fill_paint_mut().color_space = defaults.rgb();
                context.fill_paint_mut().color =
                    smallvec![s.0.as_f32(), s.1.as_f32(), s.2.as_f32()];
                context.fill_paint_mut().pattern = None;
            }
            TypedInstruction::NonStrokeColorCmyk(s) => {
                context.fill_paint_mut().color_space = defaults.cmyk();
                context.fill_paint_mut().color =
                    smallvec![s.0.as_f32(), s.1.as_f32(), s.2.as_f32(), s.3.as_f32()];
                context.fill_paint_mut().pattern = None;
            }
            TypedInstruction::LineTo(m) => {
                if !context.path().elements().is_empty() {
                    let last_point = *context.last_point();
                    let mut p = Point::new(m.0.as_f64(), m.1.as_f64());
                    *(context.last_point_mut()) = p;
                    if last_point == p {
                        // Add a small delta so that zero width lines can still have a round stroke.
                        p.x += 0.0001;
                    }

                    context.path_mut().line_to(p);
                }
            }
            TypedInstruction::CubicTo(c) => {
                if !context.path().elements().is_empty() {
                    let p1 = Point::new(c.0.as_f64(), c.1.as_f64());
                    let p2 = Point::new(c.2.as_f64(), c.3.as_f64());
                    let p3 = Point::new(c.4.as_f64(), c.5.as_f64());

                    *(context.last_point_mut()) = p3;

                    context.path_mut().curve_to(p1, p2, p3);
                }
            }
            TypedInstruction::CubicStartTo(c) => {
                if !context.path().elements().is_empty() {
                    let p1 = *context.last_point();
                    let p2 = Point::new(c.0.as_f64(), c.1.as_f64());
                    let p3 = Point::new(c.2.as_f64(), c.3.as_f64());

                    *(context.last_point_mut()) = p3;

                    context.path_mut().curve_to(p1, p2, p3);
                }
            }
            TypedInstruction::CubicEndTo(c) => {
                if !context.path().elements().is_empty() {
                    let p2 = Point::new(c.0.as_f64(), c.1.as_f64());
                    let p3 = Point::new(c.2.as_f64(), c.3.as_f64());

                    *(context.last_point_mut()) = p3;

                    context.path_mut().curve_to(p2, p3, p3);
                }
            }
            TypedInstruction::ClosePath(_) => {
                close_path(context);
            }
            TypedInstruction::SetGraphicsState(gs) => {
                if let Some(gs) = resources.get_ext_g_state(gs.0) {
                    handle_gs(&gs, context, resources);
                }
            }
            TypedInstruction::StrokePath(_) => {
                stroke_path(context, device);
            }
            TypedInstruction::EndPath(_) => end_path(context, device),
            TypedInstruction::NonStrokeColor(c) => {
                let paint = context.fill_paint_mut();
                paint.color = c.0.into_iter().map(|n| n.as_f32()).collect();
                paint.pattern = None;
            }
            TypedInstruction::StrokeColor(c) => {
                let paint = context.stroke_paint_mut();
                paint.color = c.0.into_iter().map(|n| n.as_f32()).collect();
                paint.pattern = None;
            }
            TypedInstruction::ClipNonZero(_) => {
                *(context.clip_mut()) = Some(FillRule::NonZero);
            }
            TypedInstruction::ClipEvenOdd(_) => {
                *(context.clip_mut()) = Some(FillRule::EvenOdd);
            }
            TypedInstruction::RestoreState(_) => context.restore_state(device),
            TypedInstruction::FlatnessTolerance(_) => {
                // Ignore for now.
            }
            TypedInstruction::ColorSpaceStroke(c) => {
                let cs = if let Some(named) = ColorSpace::new_from_name(c.0) {
                    defaults.apply(named)
                } else {
                    // pdfrust: nested device spaces get their `/Default*`
                    // substitutes too (Indexed bases, alternates).
                    let cs = context
                        .get_color_space(resources, c.0)
                        .unwrap_or(ColorSpace::device_gray());
                    defaults.apply_nested(&cs).unwrap_or(cs)
                };

                if !cs.is_pattern() {
                    context.stroke_paint_mut().pattern = None;
                }
                context.stroke_paint_mut().color = cs.initial_color();
                context.stroke_paint_mut().color_space = cs;
            }
            TypedInstruction::ColorSpaceNonStroke(c) => {
                let cs = if let Some(named) = ColorSpace::new_from_name(c.0) {
                    defaults.apply(named)
                } else {
                    // pdfrust: nested device spaces get their `/Default*`
                    // substitutes too (Indexed bases, alternates).
                    let cs = context
                        .get_color_space(resources, c.0)
                        .unwrap_or(ColorSpace::device_gray());
                    defaults.apply_nested(&cs).unwrap_or(cs)
                };

                if !cs.is_pattern() {
                    context.fill_paint_mut().pattern = None;
                }
                context.fill_paint_mut().color = cs.initial_color();
                context.fill_paint_mut().color_space = cs;
            }
            TypedInstruction::DashPattern(p) => {
                context.stroke_props_mut().dash_offset = p.1.as_f32();
                // kurbo apparently cannot properly deal with offsets that are exactly 0.
                context.stroke_props_mut().dash_array =
                    p.0.iter::<f32>()
                        .map(|n| if n == 0.0 { 0.01 } else { n })
                        .collect();
            }
            TypedInstruction::RenderingIntent(ri) => {
                // pdfrust: kept in the graphics state, handed to devices.
                context.compositing_mut().rendering_intent =
                    crate::RenderingIntent::from_name(ri.0.as_ref());
                context.compositing_mut().rendering_intent_explicit = true;
            }
            TypedInstruction::NonStrokeColorNamed(n) => {
                context.fill_paint_mut().color = n.0.into_iter().map(|n| n.as_f32()).collect();
                context.fill_paint_mut().pattern = n.1.and_then(|name| {
                    resources
                        .get_pattern(name)
                        .and_then(|d| Pattern::new(d, context))
                        .map(|p| with_shading_defaults(p, &defaults))
                });
            }
            TypedInstruction::StrokeColorNamed(n) => {
                context.stroke_paint_mut().color = n.0.into_iter().map(|n| n.as_f32()).collect();
                context.stroke_paint_mut().pattern = n.1.and_then(|name| {
                    resources
                        .get_pattern(name)
                        .and_then(|d| Pattern::new(d, context))
                        .map(|p| with_shading_defaults(p, &defaults))
                });
            }
            TypedInstruction::BeginMarkedContentWithProperties(bdc) => {
                // Properties can be either:
                // 1. A Name that references an entry in the Resources/Properties dictionary
                // 2. An inline property-list dictionary

                let properties = bdc
                    .1
                    .clone()
                    .into_name()
                    .and_then(|name| resources.properties.get::<Dict<'_>>(name))
                    .or_else(|| dict_or_stream(bdc.1).map(|(props, _)| props.clone()));

                let oc = bdc
                    .1
                    .clone()
                    .into_name()
                    .and_then(|name| {
                        let r = resources.properties.get_ref(name.as_ref())?;
                        let d = resources
                            .properties
                            .get::<Dict<'_>>(name)
                            .unwrap_or_default();
                        Some((d, r))
                    })
                    .or_else(|| {
                        let (props, _) = dict_or_stream(bdc.1)?;
                        let r = props.get_ref(OC)?;
                        let d = props.get::<Dict<'_>>(OC).unwrap_or_default();
                        Some((d, r))
                    });

                if let Some((dict, oc_ref)) = oc {
                    context.ocg_state.begin_ocg(&dict, oc_ref.into());
                } else {
                    context.ocg_state.begin_marked_content();
                }

                device.begin_marked_content(bdc.0, properties.as_ref());
            }
            TypedInstruction::MarkedContentPointWithProperties(_) => {}
            TypedInstruction::EndMarkedContent(_) => {
                context.ocg_state.end_marked_content();
                device.end_marked_content();
            }
            TypedInstruction::MarkedContentPoint(_) => {}
            TypedInstruction::BeginMarkedContent(bmc) => {
                context.ocg_state.begin_marked_content();
                device.begin_marked_content(bmc.0, None);
            }
            TypedInstruction::BeginText(_) => {
                if in_text {
                    device.end_text_object();
                }
                in_text = true;
                device.begin_text_object();
                context.text_state_mut().text_matrix = Affine::IDENTITY;
                context.text_state_mut().text_line_matrix = Affine::IDENTITY;
            }
            TypedInstruction::SetTextMatrix(m) => {
                let m = Affine::new([
                    m.0.as_f64(),
                    m.1.as_f64(),
                    m.2.as_f64(),
                    m.3.as_f64(),
                    m.4.as_f64(),
                    m.5.as_f64(),
                ]);
                context.text_state_mut().text_line_matrix = m;
                context.text_state_mut().text_matrix = m;
            }
            TypedInstruction::EndText(_) => {
                if in_text {
                    device.end_text_object();
                    in_text = false;
                }
                let has_outline = context.text_state().clip_paths.segments().next().is_some();

                if has_outline {
                    let clip_path = context.ctm() * context.text_state().clip_paths.clone();

                    context.push_clip_path(clip_path, FillRule::NonZero, device);
                }

                context.text_state_mut().clip_paths.truncate(0);
            }
            TypedInstruction::TextFont(t) => {
                let name = t.0;

                // In case we are unable to resolve the font, two scenarios:
                // 1) If the font doesn't exist in the first place in the resource dictionary,
                // assume Helvetica (this seems to be what other PDF viewers do).
                // 2) In case it's `None` because we were unable to resolve the font
                // (for whatever reason), leave it as `None`. Better showing no
                // text at all than garbage text.
                // pdfrust: a font that resolved is remembered per name, so a
                // repeated `Tf` neither clones nor hashes its dictionary again
                // (the font cache would return the same font). Fonts that
                // failed are resolved again, as before, which repeats the
                // warning and picks the fallback.
                let font = if let Some(font) = resolved_fonts.get(name) {
                    Some(font.clone())
                } else if let Some(font_dict) = font_dict_cache.get(name).cloned() {
                    context.resolve_font(&font_dict)
                } else if let Some(font_dict) = resources.get_font(name) {
                    font_dict_cache.insert(name.clone(), font_dict.clone());
                    let font = context.resolve_font(&font_dict);
                    if let Some(TextStateFont::Font(f)) = &font {
                        resolved_fonts.insert(name.clone(), TextStateFont::Font(f.clone()));
                    }
                    font
                } else {
                    context.fallback_font_for(Some(name.as_ref()))
                };

                context.text_state_mut().font_size = t.1.as_f32();
                context.text_state_mut().font = font;
            }
            TypedInstruction::ShowText(s) => {
                if context.text_state().font.is_none() {
                    // Even if no explicit font was set, we try to assume Helvetica. Acrobat
                    // seems to do the same.
                    context.text_state_mut().font = context.fallback_font_for(None);
                }

                text::show_text_string(context, device, resources, s.0);
            }
            TypedInstruction::ShowTexts(s) => {
                if context.text_state().font.is_none() {
                    // Even if no explicit font was set, we try to assume Helvetica. Acrobat
                    // seems to do the same.
                    context.text_state_mut().font = context.fallback_font_for(None);
                }

                text::begin_glyph_run(context);
                for obj in s.0.iter::<Object<'_>>() {
                    match obj {
                        Object::Number(num) => {
                            text::apply_glyph_run_adjustment(context, num.as_f32());
                        }
                        Object::String(text) => {
                            text::append_text_string(context, resources, &text);
                        }
                        _ => {}
                    }
                }
                text::show_glyph_run(context, device);
            }
            TypedInstruction::HorizontalScaling(h) => {
                context.text_state_mut().horizontal_scaling = h.0.as_f32();
            }
            TypedInstruction::TextLeading(tl) => {
                context.text_state_mut().leading = tl.0.as_f32();
            }
            TypedInstruction::CharacterSpacing(c) => {
                context.text_state_mut().char_space = c.0.as_f32();
            }
            TypedInstruction::WordSpacing(w) => {
                context.text_state_mut().word_space = w.0.as_f32();
            }
            TypedInstruction::NextLine(n) => {
                let (tx, ty) = (n.0.as_f64(), n.1.as_f64());
                text::next_line(context, tx, ty);
            }
            TypedInstruction::NextLineUsingLeading(_) => {
                text::next_line(context, 0.0, -context.text_state().leading as f64);
            }
            TypedInstruction::NextLineAndShowText(n) => {
                text::next_line(context, 0.0, -context.text_state().leading as f64);
                text::show_text_string(context, device, resources, n.0);
            }
            TypedInstruction::TextRenderingMode(r) => {
                let mode = match r.0.as_i64() {
                    0 => TextRenderingMode::Fill,
                    1 => TextRenderingMode::Stroke,
                    2 => TextRenderingMode::FillStroke,
                    3 => TextRenderingMode::Invisible,
                    4 => TextRenderingMode::FillAndClip,
                    5 => TextRenderingMode::StrokeAndClip,
                    6 => TextRenderingMode::FillAndStrokeAndClip,
                    7 => TextRenderingMode::Clip,
                    _ => TextRenderingMode::Fill,
                };

                context.text_state_mut().render_mode = mode;
            }
            TypedInstruction::NextLineAndSetLeading(n) => {
                let (tx, ty) = (n.0.as_f64(), n.1.as_f64());
                context.text_state_mut().leading = -ty as f32;
                text::next_line(context, tx, ty);
            }
            TypedInstruction::ShapeGlyph(_) => {}
            TypedInstruction::XObject(x) => {
                let cache = context.interpreter_cache.object_cache.clone();
                let warning_sink = context.settings.warning_sink.clone();
                let transfer_function = context.compositing().transfer_function.clone();
                if let Some(mut x_object) = resources.get_x_object(x.0).and_then(|s| {
                    XObject::new(
                        &s,
                        |name| context.get_color_space(resources, name),
                        &warning_sink,
                        &cache,
                        transfer_function.clone(),
                    )
                }) {
                    if let XObject::ImageXObject(image) = &mut x_object {
                        image.apply_device_defaults(&defaults);
                    }
                    x_object.draw(resources, context, device);
                }
            }
            TypedInstruction::InlineImage(i) => {
                let warning_sink = context.settings.warning_sink.clone();
                let transfer_function = context.compositing().transfer_function.clone();
                let cache = context.interpreter_cache.object_cache.clone();
                if let Some(mut x_object) = ImageXObject::new(
                    i.0,
                    |name| context.get_color_space(resources, name),
                    &warning_sink,
                    &cache,
                    transfer_function,
                ) {
                    x_object.apply_device_defaults(&defaults);
                    x_object.draw(context, device);
                }
            }
            TypedInstruction::TextRise(t) => {
                context.text_state_mut().rise = t.0.as_f32();
            }
            TypedInstruction::Shading(s) => {
                if !context.ocg_state.is_visible() {
                    continue;
                }

                let transfer_function = context.compositing().transfer_function.clone();

                if let Some(mut shading) = resources.get_shading(s.0).and_then(|o| {
                    let (dict, stream) = dict_or_stream(&o)?;
                    Shading::new(dict, stream, &context.interpreter_cache.object_cache)
                }) {
                    // The background only applies to shading patterns, not to `sh`.
                    shading.background = None;
                    // pdfrust: `/Default*` for the shading's colour space.
                    if let Some(cs) = defaults.apply_nested(&shading.color_space) {
                        shading.color_space = cs;
                    }

                    let mut bbox = context.bbox();
                    if let Some(bounds) = shading.mesh_bounds {
                        // Snapped outwards to whole pixels, so that the sampled texture stays
                        // aligned with the device pixels.
                        let bounds = context.ctm().transform_rect_bbox(bounds);
                        bbox = bbox.intersect(bounds.expand().inflate(1.0, 1.0));
                    }

                    context.save_state();
                    context.push_root_transform();
                    let paint = context.fill_paint_mut();
                    paint.pattern = Some(Pattern::Shading(ShadingPattern {
                        shading: Arc::new(shading),
                        matrix: Affine::IDENTITY,
                        opacity: 1.0,
                        transfer_function: transfer_function.clone(),
                        rendering_intent: None,
                    }));
                    paint.color_space = ColorSpace::pattern();

                    let bbox = bbox.to_path(0.1);
                    let inverted_bbox = context.ctm().inverse() * bbox;
                    fill_path_impl(context, device, FillRule::NonZero, Some(&inverted_bbox));

                    context.pop_root_transform();
                    context.restore_state(device);
                }
            }
            TypedInstruction::BeginCompatibility(_) => {}
            TypedInstruction::EndCompatibility(_) => {}
            TypedInstruction::ColorGlyph(_) => {}
            TypedInstruction::ShowTextWithParameters(t) => {
                context.text_state_mut().word_space = t.0.as_f32();
                context.text_state_mut().char_space = t.1.as_f32();
                text::next_line(context, 0.0, -context.text_state().leading as f64);
                text::show_text_string(context, device, resources, t.2);
            }
            _ => {}
        }
    }

    if in_text {
        device.end_text_object();
    }

    // A path object, including a pending `W` or `W*`, can't continue beyond the content
    // stream it starts in.
    context.path_mut().truncate(0);
    *(context.clip_mut()) = None;

    while context.num_states() > num_states {
        context.restore_state(device);
    }
}
