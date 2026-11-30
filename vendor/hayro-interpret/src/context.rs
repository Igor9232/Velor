use crate::cache::{Cache, CacheKey};
use crate::color::{Color, ColorSpace};
use crate::convert::convert_transform;
use crate::font::{FontCache, PositionedGlyph, StandardFont};
use hayro_font::FontPrograms;
use crate::interpret::stack::StateStack;
use crate::interpret::state::{
    ClipType, CompositingState, PaintData, PaintState, State, TextState, TextStateFont,
};
use crate::ocg::OcgState;
use crate::util::{BezPathExt, Float64Ext, hash128};
use crate::{
    ClipPath, Device, DrawProps, FillRule, InterpreterSettings, InterpreterWarning, MissingFont,
    MissingFontKind, Paint, StrokeProps,
};
use rustc_hash::FxHashSet;
use std::sync::Arc;
use hayro_syntax::content::ops::Transform;
use hayro_syntax::object::Dict;
use hayro_syntax::object::Name;
use hayro_syntax::page::Resources;
use hayro_syntax::xref::XRef;
use kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use smallvec::smallvec;

/// Maximum nesting depth for interpreting `XObject`'s/patterns/streams.
pub(crate) const MAX_NESTED_INTERPRETATION_DEPTH: u32 = 50;

/// A cache used by the interpreter.
///
/// Ideally, such a cache should be constructed once per PDF and then reused across
/// multiple interpreter invocations on the same document.
// TODO: Cache keys are only unique within a document (streams, for example, are keyed by
// their object identifier), so a cache shared across documents can mix up their objects.
#[derive(Clone)]
pub struct InterpreterCache<'a> {
    pub(crate) font_cache: FontCache<'a>,
    pub(crate) object_cache: Cache,
}

impl<'a> Default for InterpreterCache<'a> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> InterpreterCache<'a> {
    /// Create a new interpreter cache.
    pub fn new() -> Self {
        Self {
            font_cache: FontCache::new(),
            object_cache: Cache::new(),
        }
    }

    /// pdfrust: create an interpreter cache that shares `shared`'s object
    /// cache (colour spaces, ICC profiles) and parsed font programs with
    /// every other interpreter cache made from it, on any thread. The fonts
    /// themselves (encodings, widths, cmaps: hayro-font's `Font`, which is
    /// `!Send`) are still cached per interpreter cache, but built from the
    /// shared programs. `shared` must only be used for one document and one
    /// [`InterpreterSettings::font_resolver`].
    pub fn with_shared_objects(shared: &SharedObjectCache) -> Self {
        Self {
            font_cache: FontCache::with_programs(&shared.programs),
            object_cache: shared.objects.clone(),
        }
    }
}

/// pdfrust: the thread-safe part of an [`InterpreterCache`], as a
/// `Clone + Send + Sync + 'static` handle, so that one document can keep a
/// single cache for all its pages and threads
/// ([`InterpreterCache::with_shared_objects`]).
///
/// It holds
/// * the colour spaces named in resource dictionaries, keyed by the
///   resolved colour space object: a name by its bytes, an array or
///   dictionary by its raw bytes in the file, a stream by its object number;
/// * ICC profiles, keyed by the object number of the ICC stream;
/// * parsed font programs: embedded ones keyed by the object number of the
///   font file stream, the ones the font resolver supplies by their query.
///
/// Within one document these keys always denote the same object, whichever
/// page or thread looks them up (the cross-reference table is fixed once
/// the document is open), and the cached values are immutable (their lazily
/// built lookup tables are thread-safe), so sharing cannot return a stale or
/// wrong object. Keys are not unique across documents: never share one cache
/// between documents.
#[derive(Clone, Default)]
pub struct SharedObjectCache {
    objects: Cache,
    programs: FontPrograms,
}

impl SharedObjectCache {
    /// Create a new, empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of cached colour spaces and ICC profiles (including
    /// failed lookups).
    pub fn object_count(&self) -> usize {
        self.objects.len()
    }

    /// The number of cached font programs (including failed loads).
    pub fn font_program_count(&self) -> usize {
        self.programs.len()
    }

    /// Empty the cache, for example to bound its memory. Interpreter caches
    /// made from it keep working (they look up and fill the emptied cache);
    /// objects they already took from it stay valid.
    pub fn clear(&self) {
        self.objects.clear();
        self.programs.clear();
    }
}

#[allow(dead_code)]
fn _assert_shared_object_cache_is_thread_safe() {
    fn send_sync_static<T: Clone + Send + Sync + 'static>() {}
    send_sync_static::<SharedObjectCache>();
}

/// A per-page interpretation context that borrows shared data from an [`InterpreterCache`].
pub struct Context<'a> {
    stack: StateStack<'a>,
    path: BezPath,
    sub_path_start: Point,
    last_point: Point,
    clip: Option<FillRule>,
    root_transforms: Vec<Affine>,
    bbox: Vec<Rect>,
    pub(crate) settings: InterpreterSettings,
    pub(crate) interpreter_cache: InterpreterCache<'a>,
    pub(crate) xref: &'a XRef,
    pub(crate) ocg_state: OcgState,
    nesting_depth: u32,
    pub(crate) glyph_scratch: Vec<PositionedGlyph<'a>>,
    /// pdfrust: fonts a `MissingFont` warning was given for.
    warned_fonts: FxHashSet<u128>,
}

impl<'a> Context<'a> {
    /// Create a new context.
    pub fn new(
        initial_transform: Affine,
        bbox: Rect,
        cache: &InterpreterCache<'a>,
        xref: &'a XRef,
        settings: InterpreterSettings,
    ) -> Self {
        let state = State::new(initial_transform);

        Self::new_with(initial_transform, bbox, cache, xref, settings, state, 0)
    }

    pub(crate) fn new_with(
        initial_transform: Affine,
        bbox: Rect,
        cache: &InterpreterCache<'a>,
        xref: &'a XRef,
        settings: InterpreterSettings,
        state: State<'a>,
        nesting_depth: u32,
    ) -> Self {
        let ocg_state = if let Some(hook) = &settings.optional_content {
            // pdfrust: the caller decides (`InterpreterSettings::optional_content`).
            OcgState::with_hook(hook.clone())
        } else {
            let root_ref = xref.root_id();
            xref.get::<Dict<'_>>(root_ref)
                .map(|catalog| OcgState::from_catalog(&catalog))
                .unwrap_or_default()
        };

        Self {
            stack: StateStack::new(state),
            settings,
            xref,
            root_transforms: vec![initial_transform],
            last_point: Point::default(),
            sub_path_start: Point::default(),
            clip: None,
            bbox: vec![bbox],
            path: BezPath::new(),
            interpreter_cache: cache.clone(),
            ocg_state,
            nesting_depth,
            glyph_scratch: Vec::new(),
            warned_fonts: FxHashSet::default(),
        }
    }

    pub(crate) fn save_state(&mut self) {
        self.stack.save();
    }

    pub(crate) fn bbox(&self) -> Rect {
        self.bbox
            .last()
            .copied()
            .unwrap_or_else(|| Rect::new(0.0, 0.0, 1.0, 1.0))
    }

    fn push_bbox(&mut self, bbox: Rect) {
        let new = self.bbox().intersect(bbox);
        self.bbox.push(new);
    }

    pub(crate) fn push_clip_path(
        &mut self,
        clip_path: BezPath,
        fill: FillRule,
        device: &mut dyn Device<'a>,
    ) {
        if let Some(clip_rect) = path_as_rect(&clip_path) {
            let cur_bbox = self.bbox();

            // If the clip path is a rect and completely covers the current bbox, don't emit it.
            if cur_bbox
                .min_x()
                .is_nearly_greater_or_equal(clip_rect.min_x())
                && cur_bbox
                    .min_y()
                    .is_nearly_greater_or_equal(clip_rect.min_y())
                && cur_bbox.max_x().is_nearly_less_or_equal(clip_rect.max_x())
                && cur_bbox.max_y().is_nearly_less_or_equal(clip_rect.max_y())
            {
                self.stack.push_clip(ClipType::Dummy);
                return;
            }

            device.push_clip_rect(&clip_rect);
            self.push_bbox(clip_rect);
            self.stack.push_clip(ClipType::Real);
            return;
        }

        let bbox = clip_path.bounding_box();
        device.push_clip_path(&ClipPath {
            path: clip_path,
            fill,
        });
        self.push_bbox(bbox);
        self.stack.push_clip(ClipType::Real);
    }

    pub(crate) fn pop_clip(&mut self, device: &mut dyn Device<'a>) {
        if let Some(ClipType::Real) = self.stack.pop_clip() {
            device.pop_clip();
            self.pop_bbox();
        }
    }

    fn pop_bbox(&mut self) {
        self.bbox.pop();
    }

    pub(crate) fn push_root_transform(&mut self) {
        self.root_transforms.push(self.ctm());
    }

    pub(crate) fn pop_root_transform(&mut self) {
        self.root_transforms.pop();
    }

    pub(crate) fn root_transform(&self) -> Affine {
        self.root_transforms
            .last()
            .copied()
            .unwrap_or(Affine::IDENTITY)
    }

    pub(crate) fn restore_state(&mut self, device: &mut dyn Device<'a>) {
        let Some(target_clips) = self.stack.restore_target_clips() else {
            return;
        };

        while self.stack.num_clips() > target_clips {
            self.pop_clip(device);
        }

        self.stack.restore();
    }

    pub(crate) fn draw_props(&self, is_stroke: bool) -> DrawProps<'a> {
        DrawProps {
            transform: self.ctm(),
            paint: self.get_paint(is_stroke),
            soft_mask: self.compositing().soft_mask.clone(),
            blend_mode: self.compositing().blend_mode,
            params: self.compositing().params(is_stroke),
        }
    }

    pub(crate) fn get_paint(&self, is_stroke: bool) -> Paint<'a> {
        let paint = if is_stroke {
            self.stroke_paint()
        } else {
            self.fill_paint()
        };
        let data = PaintData {
            alpha: paint.alpha,
            color: paint.color.clone(),
            color_space: paint.color_space.clone(),
            pattern: paint.pattern.clone(),
            transfer_function: self.compositing().transfer_function.clone(),
        };

        if data.color_space.is_pattern() || data.pattern.is_some() {
            if let Some(mut pattern) = data.pattern {
                pattern.set_opacity(data.alpha);

                if let Some(tf) = &data.transfer_function {
                    pattern.set_transfer_function(tf.clone());
                }

                pattern.pre_concat_transform(self.root_transform());

                Paint::Pattern(Box::new(pattern))
            } else {
                // Pattern was likely invalid, use transparent paint.
                Paint::Color(Color::new(ColorSpace::device_gray(), smallvec![0.0], 0.0))
            }
        } else {
            let c = self.compositing();
            let color = Color::new(data.color_space, data.color, data.alpha).with_overprint(
                crate::color::Overprint {
                    on: if is_stroke { c.overprint_stroke } else { c.overprint_fill },
                    nonzero_mode: c.overprint_mode,
                },
            );

            if let Some(tf) = &data.transfer_function {
                // pdfrust: the colour keeps its own space, components and
                // overprint; only its RGB goes through the transfer function
                // (`ColorSpace::transfer_function`). Upstream replaced it by
                // a `DeviceRGB` colour, which lost CMYK and spot colours and
                // the overprint for separation consumers.
                Paint::Color(color.with_transfer_function(tf.clone()))
            } else {
                Paint::Color(color)
            }
        }
    }

    pub(crate) fn path(&self) -> &BezPath {
        &self.path
    }

    pub(crate) fn path_mut(&mut self) -> &mut BezPath {
        &mut self.path
    }

    pub(crate) fn sub_path_start(&self) -> &Point {
        &self.sub_path_start
    }

    pub(crate) fn sub_path_start_mut(&mut self) -> &mut Point {
        &mut self.sub_path_start
    }

    pub(crate) fn last_point(&self) -> &Point {
        &self.last_point
    }

    pub(crate) fn last_point_mut(&mut self) -> &mut Point {
        &mut self.last_point
    }

    pub(crate) fn clip_mut(&mut self) -> &mut Option<FillRule> {
        &mut self.clip
    }

    pub(crate) fn ctm(&self) -> Affine {
        *self.stack.ctm()
    }

    pub(crate) fn ctm_mut(&mut self) -> &mut Affine {
        self.stack.ctm_mut()
    }

    pub(crate) fn stroke_paint(&self) -> &PaintState<'a> {
        self.stack.stroke()
    }

    pub(crate) fn stroke_paint_mut(&mut self) -> &mut PaintState<'a> {
        self.stack.stroke_mut()
    }

    pub(crate) fn fill_paint(&self) -> &PaintState<'a> {
        self.stack.fill()
    }

    pub(crate) fn fill_paint_mut(&mut self) -> &mut PaintState<'a> {
        self.stack.fill_mut()
    }

    pub(crate) fn stroke_props(&self) -> &StrokeProps {
        self.stack.stroke_props()
    }

    pub(crate) fn stroke_props_mut(&mut self) -> &mut StrokeProps {
        self.stack.stroke_props_mut()
    }

    pub(crate) fn text_state(&self) -> &TextState<'a> {
        self.stack.text()
    }

    pub(crate) fn text_state_mut(&mut self) -> &mut TextState<'a> {
        self.stack.text_mut()
    }

    pub(crate) fn compositing(&self) -> &CompositingState<'a> {
        self.stack.compositing()
    }

    pub(crate) fn compositing_mut(&mut self) -> &mut CompositingState<'a> {
        self.stack.compositing_mut()
    }

    /// A copy of the current graphics state.
    pub(crate) fn snapshot(&self) -> State<'a> {
        self.stack.snapshot()
    }

    pub(crate) fn pre_concat_transform(&mut self, transform: Transform) {
        self.pre_concat_affine(convert_transform(transform));
    }

    pub(crate) fn pre_concat_affine(&mut self, transform: Affine) {
        *self.ctm_mut() *= transform;
    }

    pub(crate) fn get_color_space(
        &mut self,
        resources: &Resources<'_>,
        name: &Name<'_>,
    ) -> Option<ColorSpace> {
        let cs_object = resources.get_color_space(name)?;
        // pdfrust: namespaced, so that a colour space given directly as a
        // stream object can never share a key (an object number) with the
        // ICC profile of that stream, which is cached as another type; with a
        // cache shared across pages such a clash would make one page's lookup
        // fail depending on what another page did first.
        let key = hash128(&("color space resource", cs_object.cache_key()));
        self.interpreter_cache
            .object_cache
            .get_or_insert_with(key, || {
                ColorSpace::new(cs_object.clone(), &self.interpreter_cache.object_cache)
            })
    }

    pub(crate) fn num_states(&self) -> usize {
        self.stack.len()
    }

    pub(crate) fn nesting_depth(&self) -> u32 {
        self.nesting_depth
    }

    pub(crate) fn begin_nested_interpretation(&mut self) -> bool {
        if self.nesting_depth >= MAX_NESTED_INTERPRETATION_DEPTH {
            return false;
        }

        self.nesting_depth += 1;

        true
    }

    pub(crate) fn end_nested_interpretation(&mut self) {
        self.nesting_depth = self.nesting_depth.saturating_sub(1);
    }

    pub(crate) fn fallback_font(&self) -> Option<TextStateFont<'a>> {
        self.interpreter_cache
            .font_cache
            .standard_font(StandardFont::Helvetica, &self.settings.font_resolver)
            .map(TextStateFont::Fallback)
    }

    /// pdfrust: the Helvetica fallback for `Tf` with a name that is not in
    /// the resources (`name: Some`) or for text without any `Tf`, with a
    /// [`MissingFont`] warning (once per page).
    pub(crate) fn fallback_font_for(&mut self, name: Option<&[u8]>) -> Option<TextStateFont<'a>> {
        let (key, kind) = match name {
            Some(n) => (hash128(&("font not in resources", n)), MissingFontKind::NotInResources),
            None => (hash128(&"no font selected"), MissingFontKind::NoFontSelected),
        };
        if self.warned_fonts.insert(key) {
            let name = name.map(String::from_utf8_lossy).unwrap_or_default();
            (self.settings.warning_sink)(InterpreterWarning::MissingFont(MissingFont {
                standard: false,
                name: name.as_ref().into(),
                subtype: "".into(),
                kind,
            }));
        }
        self.fallback_font()
    }

    pub(crate) fn resolve_font(&mut self, font_dict: &Dict<'a>) -> Option<TextStateFont<'a>> {
        let resolved = self.interpreter_cache.font_cache.font(
            font_dict,
            &self.settings.font_resolver,
            &self.settings.cmap_resolver,
        );

        if let Some(resolved) = resolved {
            // pdfrust: a font whose program is not embedded is drawn with
            // whatever the font resolver supplied: say so, with its name.
            if font_program_embedded(font_dict) == Some(false) {
                self.warn_missing_font(font_dict, MissingFontKind::NotEmbedded);
            }
            Some(TextStateFont::Font(resolved))
        } else {
            self.warn_missing_font(font_dict, MissingFontKind::LoadFailed);
            (self.settings.warning_sink)(InterpreterWarning::UnsupportedFont);

            self.fallback_font()
        }
    }

    /// pdfrust: a [`MissingFont`] warning for `font_dict`, once per page.
    fn warn_missing_font(&mut self, font_dict: &Dict<'a>, kind: MissingFontKind) {
        let key = hash128(&(font_dict.cache_key(), kind as u8));
        if !self.warned_fonts.insert(key) {
            return;
        }
        let subtype = font_dict.get::<Name<'_>>(b"Subtype".as_slice());
        let descendant = (subtype.as_deref() == Some(b"Type0".as_slice()))
            .then(|| {
                font_dict
                    .get::<hayro_syntax::object::Array<'_>>(b"DescendantFonts".as_slice())?
                    .iter::<Dict<'_>>()
                    .next()
            })
            .flatten();
        let base_font = font_dict
            .get::<Name<'_>>(b"BaseFont".as_slice())
            .or_else(|| descendant.as_ref()?.get::<Name<'_>>(b"BaseFont".as_slice()));
        let name: Arc<str> = base_font
            .as_ref()
            .map(|n| String::from_utf8_lossy(n).as_ref().into())
            .unwrap_or_else(|| "".into());
        let subtype: Arc<str> = subtype
            .as_ref()
            .map(|n| String::from_utf8_lossy(n).as_ref().into())
            .unwrap_or_else(|| "".into());
        (self.settings.warning_sink)(InterpreterWarning::MissingFont(MissingFont {
            standard: is_standard_font_name(&name),
            name,
            subtype,
            kind,
        }));
    }
}

/// pdfrust: whether the font dictionary embeds its font program (`Some`),
/// or `None` for fonts that have none by design (`Type3`) or that are not
/// font dictionaries.
pub(crate) fn font_program_embedded(font_dict: &Dict<'_>) -> Option<bool> {
    let subtype = font_dict.get::<Name<'_>>(b"Subtype".as_slice())?;
    let dict = match subtype.as_ref() {
        b"Type3" => return None,
        b"Type0" => font_dict
            .get::<hayro_syntax::object::Array<'_>>(b"DescendantFonts".as_slice())?
            .iter::<Dict<'_>>()
            .next()?,
        _ => font_dict.clone(),
    };
    let embedded = dict
        .get::<Dict<'_>>(b"FontDescriptor".as_slice())
        .is_some_and(|d| {
            d.contains_key(b"FontFile".as_slice())
                || d.contains_key(b"FontFile2".as_slice())
                || d.contains_key(b"FontFile3".as_slice())
        });
    Some(embedded)
}

/// pdfrust: one of the standard 14 font names (subset prefix ignored), or
/// one of the usual Windows aliases (`Arial`, `TimesNewRoman`,
/// `CourierNew` and their style variants).
pub(crate) fn is_standard_font_name(name: &str) -> bool {
    let name = match name.split_once('+') {
        Some((prefix, rest)) if prefix.len() == 6 && prefix.bytes().all(|b| b.is_ascii_uppercase()) => {
            rest
        }
        _ => name,
    };
    matches!(
        name,
        "Helvetica"
            | "Helvetica-Bold"
            | "Helvetica-Oblique"
            | "Helvetica-BoldOblique"
            | "Courier"
            | "Courier-Bold"
            | "Courier-Oblique"
            | "Courier-BoldOblique"
            | "Times-Roman"
            | "Times-Bold"
            | "Times-Italic"
            | "Times-BoldItalic"
            | "Symbol"
            | "ZapfDingbats"
    ) || ["Arial", "TimesNewRoman", "CourierNew"].iter().any(|alias| {
        name.strip_prefix(alias)
            .is_some_and(|rest| {
                rest.is_empty()
                    || rest.starts_with([',', '-'])
                    || rest.starts_with("MT")
                    || rest.starts_with("PS")
            })
    })
}

pub(crate) fn path_as_rect(path: &BezPath) -> Option<Rect> {
    let points = match path.elements() {
        [
            PathEl::MoveTo(first),
            PathEl::LineTo(second),
            PathEl::LineTo(third),
            PathEl::LineTo(fourth),
            PathEl::ClosePath,
        ] => [*first, *second, *third, *fourth, *first],
        [
            PathEl::MoveTo(first),
            PathEl::LineTo(second),
            PathEl::LineTo(third),
            PathEl::LineTo(fourth),
            PathEl::LineTo(last),
        ] if first.x.is_nearly_equal(last.x) && first.y.is_nearly_equal(last.y) => {
            [*first, *second, *third, *fourth, *last]
        }
        _ => return None,
    };

    let mut previous_axis = None;
    for edge in points.windows(2) {
        let same_x = edge[0].x.is_nearly_equal(edge[1].x);
        let same_y = edge[0].y.is_nearly_equal(edge[1].y);
        if same_x == same_y || previous_axis == Some(same_x) {
            return None;
        }
        previous_axis = Some(same_x);
    }

    Some(path.fast_bounding_box())
}

#[cfg(test)]
mod pdfrust_tests {
    use super::*;
    use crate::font::{Glyph, GlyphRun};
    use crate::{BlendMode, DrawMode, Image, ImageDrawProps, SoftMask, interpret_page};
    use hayro_syntax::Pdf;
    use std::fmt::Write;

    /// Records what is drawn, as text.
    #[derive(Default)]
    struct Trace(String);

    impl Trace {
        fn props(&mut self, what: &str, props: &DrawProps<'_>) {
            let paint = match &props.paint {
                Paint::Color(c) => format!("{:?}", c.to_rgba().to_rgba8()),
                Paint::Pattern(_) => "pattern".into(),
            };
            let _ = writeln!(self.0, "{what} {:?} {paint}", props.transform);
        }
    }

    impl<'a> Device<'a> for Trace {
        fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
            self.props(&path.to_svg(), &props);
        }
        fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, _: &DrawMode) {
            self.props(&format!("{rect:?}"), &props);
        }
        fn push_clip_path(&mut self, _: &ClipPath) {}
        fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
        fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
            for g in run.glyphs() {
                if let Glyph::Outline(o) = &**g {
                    let _ = write!(self.0, "{} {:?}; ", o.outline().to_svg(), g.transform());
                }
            }
            self.props("glyphs", &props);
        }
        fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
    }

    /// Two pages that use the same ICC colour space (CMYK, the CGATS profile
    /// hayro ships), an indexed colour space over it, a direct `/DeviceRGB`
    /// resource and the same standard font.
    fn document() -> Vec<u8> {
        let icc = include_bytes!("../assets/CGATS001Compat-v2-micro.icc");
        let mut objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
        ];
        let resources = "/Resources << /ColorSpace << /CS0 7 0 R /CS1 [/Indexed 7 0 R 1 <00000000FF00FF00>] /CS2 /DeviceRGB >> /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] {resources} /Contents 5 0 R >>").into_bytes());
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] {resources} /Contents 6 0 R >>").into_bytes());
        let contents = [
            "/CS0 cs 0.1 0.5 0.2 0 sc 10 10 50 50 re f /CS1 cs 1 sc 70 10 20 20 re f BT /F1 24 Tf 10 100 Td (Shared) Tj ET",
            "/CS2 cs 0.3 0.2 0.1 sc 5 5 5 5 re f /CS0 cs 0 0 0 1 sc 10 10 50 50 re f /CS1 cs 0 sc 0 0 9 9 re f BT /F1 12 Tf 30 150 Td (fonts) Tj /F1 9 Tf (!) Tj ET",
        ];
        for c in contents {
            let mut body = format!("<< /Length {} >>\nstream\n", c.len()).into_bytes();
            body.extend_from_slice(c.as_bytes());
            body.extend_from_slice(b"\nendstream");
            objects.push(body);
        }
        let mut icc_stream = format!("<< /N 4 /Length {} >>\nstream\n", icc.len()).into_bytes();
        icc_stream.extend_from_slice(icc);
        icc_stream.extend_from_slice(b"\nendstream");
        objects.push(format!("[/ICCBased 8 0 R]").into_bytes());
        objects.push(icc_stream);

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

    fn trace<'a>(pdf: &'a Pdf, page: usize, cache: &InterpreterCache<'a>) -> String {
        fn run<'a>(page: &hayro_syntax::page::Page<'a>, cache: &InterpreterCache<'a>) -> String {
            let mut ctx = Context::new(
                Affine::IDENTITY,
                Rect::new(0.0, 0.0, 200.0, 200.0),
                cache,
                page.xref(),
                InterpreterSettings::default(),
            );
            let mut t = Trace::default();
            interpret_page(page, &mut ctx, &mut t);
            t.0
        }
        run(&pdf.pages()[page], cache)
    }

    /// Pages interpreted on several threads with one shared cache draw
    /// exactly what they draw with a cache of their own, and the shared
    /// cache is filled once.
    #[test]
    fn shared_cache_matches_fresh_caches() {
        let pdf = Pdf::new(std::sync::Arc::new(document())).unwrap();
        let expected: Vec<String> = (0..2).map(|p| trace(&pdf, p, &InterpreterCache::new())).collect();
        assert!(expected.iter().all(|t| t.contains("glyphs")));

        let shared = SharedObjectCache::new();
        let got: Vec<Vec<String>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    let (pdf, shared) = (&pdf, shared.clone());
                    s.spawn(move || {
                        // Different orders, so that either page may fill the cache.
                        let order = if i % 2 == 0 { [0, 1] } else { [1, 0] };
                        let mut traces = vec![String::new(); 2];
                        for p in order {
                            let cache = InterpreterCache::with_shared_objects(&shared);
                            traces[p] = trace(pdf, p, &cache);
                        }
                        traces
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for traces in got {
            assert!(traces == expected);
        }
        // `/CS0` (the ICC array), `/CS1` (indexed), `/CS2` and the ICC profile;
        // the standard font program.
        assert_eq!(shared.object_count(), 4);
        assert_eq!(shared.font_program_count(), 1);
    }
}
