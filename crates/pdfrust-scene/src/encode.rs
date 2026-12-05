//! Display list → `vello::Scene`, culled to a region.

use std::borrow::Cow;

use hayro_interpret::BlendMode as PdfBlend;
use hayro_interpret::shading::ShadingType;
use pdfrust_core::kurbo::{Affine, BezPath, Point, Rect, Stroke};
use pdfrust_core::peniko::color::{DynamicColor, Srgb};
use pdfrust_core::peniko::{
    Blob, BlendMode, Brush as PBrush, Color, Compose, Extend, Fill, Gradient, ImageAlphaType, ImageBrush,
    ImageData, ImageFormat, ImageQuality, ImageSampler, Mix,
};
use pdfrust_core::vello::Scene;

use crate::image;
use crate::index::Plan;
use crate::lod;
use crate::path::PathView;
use crate::image::ImageRes;
use crate::list::{
    Brush, DisplayList, EncodeStats, Entry, GlyphInstance, Item, Mask, MaskKind, Resolved, Shape, Slots, TilingCell, bbox_of,
    intersect, is_empty, overlaps, resolve,
};
use crate::record::warn_once;

/// How a page is encoded ([`crate::PageList::encode_region_with`]; a
/// document view encodes its pages with [`crate::Document::encode_options`]).
/// Changing them needs no page interpretation, only encoding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EncodeOptions {
    /// Screen level of detail (`lod.rs`): glyphs and shapes smaller than a
    /// pixel drawn as coverage boxes. Off for print. Default: on (unless
    /// `PDFRUST_NO_LOD=1`).
    pub lod: bool,
    /// Annotations with the `NoZoom` flag keep their size on screen: they
    /// are shown at their nominal size at this many device pixels per point
    /// (the 100 % zoom; scaled by `1 / zoom` about the upper-left corner of
    /// their rectangle at other zoom levels, at most 16x). `None`: drawn
    /// with the page at every zoom (print). Default: `Some(96 / 72)`.
    pub nozoom_scale: Option<f64>,
    /// Night, sepia or custom paper and ink colours. Default: none.
    pub recolor: Option<Recolor>,
    /// Draw every stroke at least one device pixel wide (a quarter for text
    /// outlines), as Acrobat's "Enhance thin lines" does: thin lines stay
    /// visible at low zoom, but look heavier than they print. Off (the
    /// default), only a line width of 0 is a device hairline and every other
    /// stroke has its true width, which is what goes on paper.
    pub enhance_thin_lines: bool,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self { lod: true, nozoom_scale: Some(96.0 / 72.0), recolor: None, enhance_thin_lines: false }
    }
}

impl EncodeOptions {
    /// The colour of the paper under the page: white, or what `recolor`
    /// makes of white (the engine should clear pages with it; the encoded
    /// regions of a recoloured page paint it themselves).
    pub fn paper(&self) -> Color {
        self.recolor.map_or(Color::WHITE, |r| r.paper())
    }
}

/// Reading-mode recolouring of a page at encode time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recolor {
    pub mode: RecolorMode,
    /// What happens to raster images (stencil masks, i.e. bitmap text and
    /// shapes in one colour, follow `mode` like vector content).
    pub images: ImageRecolor,
}

/// How colours of vector content and text are mapped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RecolorMode {
    /// Lightness inverted, hue and saturation kept: white paper becomes
    /// black, black text white, a dark red light red.
    Night,
    /// Warm paper ([`Recolor::SEPIA_PAPER`]) and dark brown ink.
    Sepia,
    /// Greys map onto the line from `ink` (black) to `paper` (white) by
    /// their lightness; colours keep their hue and saturation at the
    /// lightness their grey would get.
    Custom { paper: [u8; 3], ink: [u8; 3] },
}

/// What [`Recolor`] does to raster images.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageRecolor {
    /// Drawn as they are (photos stay photos).
    #[default]
    Keep,
    /// Colours inverted (`1 - c`; for scans of text).
    Invert,
}

/// sRGB (0..1) to hue (0..6), saturation, lightness.
fn hsl(c: [f32; 3]) -> (f32, f32, f32) {
    let max = c[0].max(c[1]).max(c[2]);
    let min = c[0].min(c[1]).min(c[2]);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d <= 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6);
    let h = if max == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if max == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    (h, s.min(1.0), l)
}

fn from_hsl(h: f32, s: f32, l: f32) -> [f32; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [(r + m).clamp(0.0, 1.0), (g + m).clamp(0.0, 1.0), (b + m).clamp(0.0, 1.0)]
}

impl Recolor {
    pub const SEPIA_PAPER: [u8; 3] = [0xF4, 0xEC, 0xD8];
    pub const SEPIA_INK: [u8; 3] = [0x5B, 0x46, 0x36];

    pub fn night() -> Self {
        Self { mode: RecolorMode::Night, images: ImageRecolor::Keep }
    }

    pub fn sepia() -> Self {
        Self { mode: RecolorMode::Sepia, images: ImageRecolor::Keep }
    }

    /// The colour white paper gets.
    pub fn paper(&self) -> Color {
        self.map(Color::WHITE)
    }

    /// The colour `c` is drawn in (alpha kept).
    pub fn map(&self, c: Color) -> Color {
        let [r, g, b, a] = c.components;
        let [r, g, b] = self.map_rgb([r, g, b]);
        Color::new([r, g, b, a])
    }

    /// [`Recolor::map`] for straight (not premultiplied) sRGB in 0..1.
    pub fn map_rgb(&self, c: [f32; 3]) -> [f32; 3] {
        let c = c.map(|v| v.clamp(0.0, 1.0));
        let (paper, ink) = match self.mode {
            RecolorMode::Night => {
                let (h, s, l) = hsl(c);
                return from_hsl(h, s, 1.0 - l);
            }
            RecolorMode::Sepia => (Self::SEPIA_PAPER, Self::SEPIA_INK),
            RecolorMode::Custom { paper, ink } => (paper, ink),
        };
        let (h, s, l) = hsl(c);
        let f = |v: u8| v as f32 / 255.0;
        let grey: [f32; 3] = std::array::from_fn(|i| f(ink[i]) + (f(paper[i]) - f(ink[i])) * l);
        if s <= 1e-6 {
            return grey;
        }
        let tinted = from_hsl(h, s, hsl(grey).2);
        std::array::from_fn(|i| grey[i] + (tinted[i] - grey[i]) * s)
    }

    /// Map premultiplied RGBA8 pixels in place.
    pub(crate) fn map_premultiplied(&self, px: &mut [u8]) {
        for p in px.chunks_exact_mut(4) {
            let a = p[3];
            if a == 0 {
                continue;
            }
            let af = a as f32 / 255.0;
            let c = [p[0] as f32 / 255.0 / af, p[1] as f32 / 255.0 / af, p[2] as f32 / 255.0 / af];
            let m = self.map_rgb(c);
            for i in 0..3 {
                p[i] = (m[i] * af * 255.0 + 0.5) as u8;
            }
        }
    }

    fn gradient(&self, g: &Gradient) -> Gradient {
        let mut g = g.clone();
        for stop in g.stops.iter_mut() {
            let c = self.map(stop.color.to_alpha_color::<Srgb>());
            stop.color = DynamicColor::from_alpha_color(c);
        }
        g
    }
}

/// Largest factor a `NoZoom` annotation is scaled up by (zoomed out).
pub(crate) const MAX_NOZOOM_SCALE: f64 = 16.0;

/// Pixels of the raster an overlapping tiling cell is folded from (see
/// `Encoder::folded_period`).
const MAX_FOLD_PIXELS: f64 = 16.0 * 1024.0 * 1024.0;

/// Draw a fully transparent 1x1 image outside the target (see the caller).
pub(crate) fn atlas_keepalive(scene: &mut Scene) {
    use std::sync::OnceLock;
    static IMAGE: OnceLock<ImageData> = OnceLock::new();
    let image = IMAGE.get_or_init(|| ImageData {
        data: Blob::from(vec![0u8; 4]),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::AlphaPremultiplied,
        width: 1,
        height: 1,
    });
    scene.draw_image(image, Affine::translate((-64.0, -64.0)));
}

/// Append the closed outline of `r` to `p`.
fn rect_path(p: &mut BezPath, r: Rect) {
    p.move_to((r.x0, r.y0));
    p.line_to((r.x1, r.y0));
    p.line_to((r.x1, r.y1));
    p.line_to((r.x0, r.y1));
    p.close_path();
}

/// Upper bound on tiling-pattern cell copies encoded for one painted shape
/// within one region.
pub(crate) const MAX_TILING_COPIES: i64 = 20_000;
/// Cell index range searched for copies at most, per axis (the range comes
/// from floating point; this keeps `i1 - i0` far from overflowing).
const MAX_TILING_INDEX: f64 = 1e12;
/// Cell positions looked at per painted shape and region at most, when the
/// copies are replayed (most of them overlap the region; this bounds the
/// ones that do not, for skewed patterns).
const MAX_TILING_STEPS: u64 = 4 * MAX_TILING_COPIES as u64;
/// Upper bound (per axis) of CPU-sampled shading textures.
const MAX_SHADING_EDGE: f64 = 4096.0;

#[derive(Clone, Copy)]
enum ShapeRef<'l> {
    Rect(Rect),
    Path(PathView<'l>),
    Bez(&'l BezPath),
}

impl<'l> ShapeRef<'l> {
    fn of(s: &'l Shape, list: &'l DisplayList) -> Self {
        match s {
            Shape::Rect(r) => ShapeRef::Rect(*r),
            Shape::Path(p) => ShapeRef::Path(list.paths.get(p)),
        }
    }
}

/// Call `$body` with `$s` bound to a `&impl kurbo::Shape`.
macro_rules! with_shape {
    ($shape:expr, |$s:ident| $body:expr) => {
        match $shape {
            ShapeRef::Rect(r) => {
                let $s = &r;
                $body
            }
            ShapeRef::Path(p) => {
                let $s = &p;
                $body
            }
            ShapeRef::Bez(p) => {
                let $s = p;
                $body
            }
        }
    };
}

enum Layer<'l> {
    /// A clip layer; transform maps the shape to device space.
    Clip { shape: ShapeRef<'l>, rule: Fill, transform: Affine },
    /// An isolated layer (transparency group, mask, opacity). `escaped` clip
    /// layers below it were popped and re-applied (see `push_group`).
    Group { escaped: usize },
}

pub(crate) struct Encoder<'s, 'l> {
    scene: &'s mut Scene,
    stack: Vec<Layer<'l>>,
    stats: &'s mut EncodeStats,
    /// Brackets open in the walk: (entry index, region outside it).
    open: Vec<(usize, Rect)>,
    /// Candidate stack of the indexed sequences being walked.
    cands: Vec<u32>,
    /// Scratch bitset of `LeafRun::candidates` (all zeros between calls).
    bits: Vec<u64>,
    /// Entries looked at (to verify that the index is used).
    pub(crate) visited: u64,
    /// Level of detail is on (`!lod::disabled()`, checked once).
    lod: bool,
    /// `EncodeOptions::enhance_thin_lines`.
    thin_lines: bool,
    /// Consecutive tiny solid fills not drawn yet (see `tiny_fill`).
    tiny: Option<TinyFills>,
    /// The page's deferred images (see `Item::Deferred`).
    slots: &'l Slots,
    /// See [`EncodeOptions`] (off while a soft mask is encoded).
    recolor: Option<Recolor>,
    nozoom: Option<f64>,
}

/// A run of tiny solid fills (sub-pixel boxes, see `lod`) of the same colour
/// and nearly the same opacity, drawn as one path instead of one draw object
/// each.
struct TinyFills {
    color: Color,
    /// Opacity of the first box, and the 8-bit step every box rounds to.
    alpha: f32,
    step: u8,
    t: Affine,
    /// The first box; the path of all of them once there is a second.
    first: Rect,
    path: Option<BezPath>,
}

fn max_factor(t: &Affine) -> f64 {
    let c = t.as_coeffs();
    // `sqrt` rather than `hypot`: no overflow protection needed for page
    // transforms, and several times cheaper (once per stroke).
    (c[0] * c[0] + c[1] * c[1]).sqrt().max((c[2] * c[2] + c[3] * c[3]).sqrt())
}

fn min_factor(t: &Affine) -> f64 {
    let c = t.as_coeffs();
    // Smallest singular value of the linear part.
    let (a, b, cc, d) = (c[0], c[1], c[2], c[3]);
    let s1 = a * a + b * b + cc * cc + d * d;
    let det = (a * d - b * cc).abs();
    let disc = (s1 * s1 - 4.0 * det * det).max(0.0).sqrt();
    ((s1 - disc) / 2.0).max(0.0).sqrt()
}

/// Paths with at least this many elements are culled to the encoded region
/// subpath by subpath (see [`cull_subpaths`]).
pub(crate) const CULL_MIN_ELEMENTS: usize = 64;

/// Whether a path of `len` elements with list-space bounds `bbox`, drawn into
/// `region`, is worth culling: it is long and mostly outside the region.
/// Dense maps and drawings put thousands of subpaths into one path that
/// spans the page; when a page is split into pieces, every piece used to
/// encode all of them.
pub(crate) fn cull_worth(len: usize, bbox: &Rect, region: &Rect) -> bool {
    if len < CULL_MIN_ELEMENTS || contains(region, bbox) {
        return false;
    }
    let inside = intersect(*bbox, *region);
    let (a, b) = (bbox.width() * bbox.height(), inside.width().max(0.0) * inside.height().max(0.0));
    a > 0.0 && b < 0.5 * a
}

/// Share of `bbox` (list space) inside `region`, for cost estimates of culled
/// paths (subpaths assumed spread evenly over the bounds).
pub(crate) fn cull_fraction(bbox: &Rect, region: &Rect) -> f64 {
    let inside = intersect(*bbox, *region);
    let a = bbox.width() * bbox.height();
    if a <= 0.0 {
        return 1.0;
    }
    (inside.width().max(0.0) * inside.height().max(0.0) / a).clamp(0.0, 1.0)
}

/// The subpaths of `p` (local space; `m` maps to list space) whose control
/// point bounds, grown by `pad` (list space), touch `region`. `None` when
/// none is left out (draw `p` itself). Exact: a subpath entirely outside the
/// region adds no coverage inside it, for fills (it cannot enclose a point
/// there) and for strokes (`pad` covers the stroke's reach). Not for dashed
/// strokes, whose dash phase may run across subpaths.
pub(crate) fn cull_subpaths(p: &PathView<'_>, m: &Affine, pad: f64, region: &Rect) -> Option<BezPath> {
    use pdfrust_core::kurbo::PathEl;
    let mut out = BezPath::new();
    let mut cur: Vec<PathEl> = Vec::new();
    let mut bb = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    let mut dropped = false;
    let mut flush = |cur: &mut Vec<PathEl>, bb: &mut (f64, f64, f64, f64), out: &mut BezPath| {
        if cur.is_empty() {
            return;
        }
        let keep = bb.0 <= bb.2 && {
            let r = bbox_of(m, Rect::new(bb.0, bb.1, bb.2, bb.3)).inflate(pad, pad);
            overlaps(&r, region)
        };
        if keep {
            for el in cur.drain(..) {
                out.push(el);
            }
        } else {
            dropped = true;
            cur.clear();
        }
        *bb = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    };
    let grow = |bb: &mut (f64, f64, f64, f64), q: Point| {
        bb.0 = bb.0.min(q.x);
        bb.1 = bb.1.min(q.y);
        bb.2 = bb.2.max(q.x);
        bb.3 = bb.3.max(q.y);
    };
    for el in p.iter() {
        match el {
            PathEl::MoveTo(q) => {
                flush(&mut cur, &mut bb, &mut out);
                grow(&mut bb, q);
            }
            PathEl::LineTo(q) => grow(&mut bb, q),
            PathEl::QuadTo(a, b) => {
                grow(&mut bb, a);
                grow(&mut bb, b);
            }
            PathEl::CurveTo(a, b, c) => {
                grow(&mut bb, a);
                grow(&mut bb, b);
                grow(&mut bb, c);
            }
            PathEl::ClosePath => {}
        }
        cur.push(el);
    }
    flush(&mut cur, &mut bb, &mut out);
    dropped.then_some(out)
}

/// List-space reach of `st` beyond a path drawn with `m`: half the width,
/// times the miter limit for miter joins (or 1.5 for square caps).
fn stroke_pad(st: &Stroke, m: &Affine) -> f64 {
    use pdfrust_core::kurbo::Join;
    let reach = if matches!(st.join, Join::Miter) { st.miter_limit.max(1.5) } else { 1.5 };
    0.5 * st.width.max(0.0) * max_factor(m) * reach + 1e-6
}

/// Whether `outer` contains all of `inner`.
#[inline]
pub(crate) fn contains(outer: &Rect, inner: &Rect) -> bool {
    outer.x0 <= inner.x0 && outer.y0 <= inner.y0 && inner.x1 <= outer.x1 && inner.y1 <= outer.y1
}

fn invertible(t: &Affine) -> bool {
    let d = t.determinant();
    d.is_finite() && d.abs() > 1e-12
}

pub(crate) fn convert_blend(b: PdfBlend) -> BlendMode {
    let mix = match b {
        PdfBlend::Normal => Mix::Normal,
        PdfBlend::Multiply => Mix::Multiply,
        PdfBlend::Screen => Mix::Screen,
        PdfBlend::Overlay => Mix::Overlay,
        PdfBlend::Darken => Mix::Darken,
        PdfBlend::Lighten => Mix::Lighten,
        PdfBlend::ColorDodge => Mix::ColorDodge,
        PdfBlend::ColorBurn => Mix::ColorBurn,
        PdfBlend::HardLight => Mix::HardLight,
        PdfBlend::SoftLight => Mix::SoftLight,
        PdfBlend::Difference => Mix::Difference,
        PdfBlend::Exclusion => Mix::Exclusion,
        PdfBlend::Hue => Mix::Hue,
        PdfBlend::Saturation => Mix::Saturation,
        PdfBlend::Color => Mix::Color,
        PdfBlend::Luminosity => Mix::Luminosity,
    };
    BlendMode::new(mix, Compose::SrcOver)
}

/// The stroke as it is drawn under `t`: a hairline (line width 0, ISO
/// 32000-1 8.4.3.2) is `min_width` device pixels wide; any other width is
/// kept as it is, however thin, so that thin outlines look as heavy as they
/// print (a 0.79 pt outline on a 3 m poster shown at 10 % is a ninth of a
/// pixel, not a pixel). With `enhance` ("Enhance thin lines") every stroke
/// thinner than `min_width` device pixels is widened to it, as Acrobat does
/// by default.
pub(crate) fn adjust_stroke<'a>(stroke: &'a Stroke, t: &Affine, min_width: f32, enhance: bool) -> Cow<'a, Stroke> {
    let factor = max_factor(t);
    if factor.is_nan() || factor <= 0.0 {
        return Cow::Borrowed(stroke);
    }
    let min_width = if enhance || stroke.width == 0.0 { min_width } else { 0.0 };
    let mut w = stroke.width.max(0.01 / factor);
    let tw = w * factor;
    if min_width > 0.0 && tw < min_width as f64 {
        w = w / tw * min_width as f64;
    }
    if w == stroke.width {
        Cow::Borrowed(stroke)
    } else {
        let mut s = stroke.clone();
        s.width = w;
        Cow::Owned(s)
    }
}

/// What is being painted with a brush.
#[derive(Clone, Copy)]
enum Paint<'a> {
    Fill(Fill),
    Stroke(&'a Stroke),
}

impl<'s, 'l> Encoder<'s, 'l> {
    pub(crate) fn new(scene: &'s mut Scene, stats: &'s mut EncodeStats) -> Self {
        Self {
            scene,
            stack: Vec::new(),
            stats,
            open: Vec::new(),
            cands: Vec::new(),
            bits: Vec::new(),
            visited: 0,
            lod: !lod::disabled(),
            thin_lines: false,
            tiny: None,
            slots: &[],
            recolor: None,
            nozoom: EncodeOptions::default().nozoom_scale,
        }
    }

    /// Draw the page's `Item::Deferred` entries with `slots`.
    pub(crate) fn with_slots(mut self, slots: &'l Slots) -> Self {
        self.slots = slots;
        self
    }

    /// Encode as `o` says.
    pub(crate) fn with_options(mut self, o: &EncodeOptions) -> Self {
        self.lod = o.lod && !lod::disabled();
        self.thin_lines = o.enhance_thin_lines;
        self.recolor = o.recolor;
        self.nozoom = o.nozoom_scale.filter(|s| s.is_finite() && *s > 0.0);
        self
    }

    /// The colour `c` is drawn in.
    #[inline]
    fn col(&self, c: Color) -> Color {
        match &self.recolor {
            Some(r) => r.map(c),
            None => c,
        }
    }

    #[inline]
    fn grad<'g>(&self, g: &'g Gradient) -> Cow<'g, Gradient> {
        match &self.recolor {
            Some(r) => Cow::Owned(r.gradient(g)),
            None => Cow::Borrowed(g),
        }
    }

    /// Paint the paper colour of the recolouring over `rect` (list space).
    pub(crate) fn paper(&mut self, rect: Rect, t: Affine) {
        if let Some(r) = &self.recolor {
            self.scene.fill(Fill::NonZero, t, r.paper(), None, &rect);
        }
    }

    /// The scale (about its anchor) of a `NoZoom` annotation drawn with
    /// `t`: `1 / zoom`, at most [`MAX_NOZOOM_SCALE`].
    fn nozoom_factor(&self, t: &Affine) -> f64 {
        let Some(reference) = self.nozoom else { return 1.0 };
        let s = t.determinant().abs().sqrt();
        if !(s.is_finite() && s > 0.0) {
            return 1.0;
        }
        (reference / s).min(MAX_NOZOOM_SCALE)
    }

    pub(crate) fn push_root_clip(&mut self, rect: Rect, transform: Affine) {
        self.push_clip(ShapeRef::Rect(rect), Fill::NonZero, transform);
    }

    pub(crate) fn pop_root_clip(&mut self) {
        self.pop_clip();
    }

    fn push_clip(&mut self, shape: ShapeRef<'l>, rule: Fill, transform: Affine) {
        with_shape!(shape, |s| self.scene.push_clip_layer(rule, transform, s));
        self.stack.push(Layer::Clip { shape, rule, transform });
    }

    fn pop_clip(&mut self) {
        self.scene.pop_layer();
        self.stack.pop();
    }

    /// Clip layers directly above the innermost isolated layer.
    fn open_clips(&self) -> usize {
        self.stack.iter().rev().take_while(|l| matches!(l, Layer::Clip { .. })).count()
    }

    fn repush_clips(&mut self, from: usize) {
        for l in &self.stack[from..] {
            if let Layer::Clip { shape, rule, transform } = l {
                with_shape!(*shape, |s| self.scene.push_clip_layer(*rule, *transform, s));
            }
        }
    }

    /// Push an isolated layer. Vello clip layers are themselves isolated, so a
    /// non-normal blend inside them would blend against transparency instead
    /// of the backdrop (vello#1198). In that case the open clip layers are
    /// popped, the blend layer is pushed clipped by the outermost of them, and
    /// the rest are re-pushed inside it; they are restored after the group.
    fn push_group(&mut self, blend: BlendMode, alpha: f32, transform: Affine, bbox: Rect) {
        let k = if blend.mix == Mix::Normal && blend.compose == Compose::SrcOver { 0 } else { self.open_clips() };
        if k == 0 {
            self.scene.push_layer(Fill::NonZero, blend, alpha, transform, &bbox);
        } else {
            for _ in 0..k {
                self.scene.pop_layer();
            }
            let first = self.stack.len() - k;
            if let Layer::Clip { shape, rule, transform } = &self.stack[first] {
                with_shape!(*shape, |s| self.scene.push_layer(*rule, blend, alpha, *transform, s));
            }
            self.repush_clips(first + 1);
        }
        self.stack.push(Layer::Group { escaped: k });
    }

    fn pop_group(&mut self) {
        let Some(Layer::Group { escaped }) = self.stack.pop() else {
            debug_assert!(false, "unbalanced group");
            return;
        };
        if escaped == 0 {
            self.scene.pop_layer();
        } else {
            for _ in 0..escaped {
                self.scene.pop_layer();
            }
            let from = self.stack.len() - escaped;
            self.repush_clips(from);
        }
    }

    /// Encode `list` (whose items live in "local" space) for the local-space
    /// `region`, with `t` mapping local space to device pixels.
    pub(crate) fn encode_list(&mut self, list: &'l DisplayList, region: Rect, t: Affine) {
        if !overlaps(&list.bbox, &region) {
            return;
        }
        // Culling margin: a couple of device pixels (hairlines, antialiasing).
        let mf = min_factor(&t);
        let margin = if mf > 0.0 { 2.0 / mf } else { 0.0 };
        let region = region.inflate(margin, margin);
        self.encode_range(list, 0, list.entries.len(), 0, region, margin, t);
        self.flush_tiny();
    }

    /// Draw a tiny solid fill: its box `bbox` (list space) in `color` at
    /// `alpha`, batched with the tiny fills right before it when they have
    /// the same colour and their opacity rounds to the same 8-bit step.
    /// One box alone is drawn exactly as it would be unbatched; a batch is
    /// one path at the shared step (where boxes of a batch overlap, their
    /// union is covered once instead of compositing the boxes).
    fn tiny_fill(&mut self, color: Color, alpha: f32, bbox: Rect, t: Affine) {
        let step = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        if let Some(b) = &mut self.tiny {
            if b.color == color && b.step == step && b.t == t {
                let first = b.first;
                let p = b.path.get_or_insert_with(|| {
                    let mut p = BezPath::new();
                    rect_path(&mut p, first);
                    p
                });
                rect_path(p, bbox);
                return;
            }
        }
        self.flush_tiny();
        self.tiny = Some(TinyFills { color, alpha, step, t, first: bbox, path: None });
    }

    /// Draw the pending tiny fills (before anything else is drawn).
    #[inline]
    fn flush_tiny(&mut self) {
        let Some(b) = self.tiny.take() else { return };
        match &b.path {
            None => self.scene.fill(Fill::NonZero, b.t, b.color.multiply_alpha(b.alpha), None, &b.first),
            Some(p) => self.scene.fill(Fill::NonZero, b.t, b.color.multiply_alpha(b.step as f32 / 255.0), None, p),
        }
    }

    /// Encode entries `lo..hi` of `list` (a balanced range) for `region`
    /// (already inflated by `margin`). Brackets are descended into in place;
    /// an indexed sequence of sibling nodes is visited through its index,
    /// in drawing order, recursing into the subtrees it returns. Only runs
    /// starting at `first_run` or later are used.
    #[allow(clippy::too_many_arguments)]
    fn encode_range(
        &mut self,
        list: &'l DisplayList,
        lo: usize,
        hi: usize,
        first_run: usize,
        region: Rect,
        margin: f64,
        t: Affine,
    ) {
        let entries = &list.entries;
        // Open brackets of this range (entry, region outside it), on a stack
        // shared with nested ranges.
        let base_open = self.open.len();
        let mut cur = region;
        let mut runs = crate::index::RunCursor::at(&list.runs, first_run);
        let mut i = lo;
        while i < hi {
            // A long sequence of siblings: visit only the ones near the region.
            if let Some(run) = runs.take(i) {
                match run.plan(&cur) {
                    Plan::Skip => {}
                    Plan::All => {
                        for j in run.nodes(entries) {
                            self.node(list, j, cur, margin, t);
                        }
                    }
                    Plan::Index => {
                        // Candidates go on a stack shared with nested sequences.
                        let base = self.cands.len();
                        run.candidates(entries, &cur, &mut self.bits, &mut self.cands);
                        let top = self.cands.len();
                        for k in base..top {
                            let j = self.cands[k] as usize;
                            self.node(list, j, cur, margin, t);
                        }
                        self.cands.truncate(base);
                    }
                }
                i = run.end as usize;
                continue;
            }
            self.visited += 1;
            let e = &entries[i];
            match &e.item {
                Item::PushClip { shape, rule, end } => {
                    if !overlaps(&e.bbox, &cur) {
                        i = *end + 1;
                        continue;
                    }
                    self.flush_tiny();
                    // A `NoZoom` annotation (the bracket clips nothing):
                    // its content scaled about the anchor, no layer.
                    if let Some(anchor) = list.nozoom_anchor(i) {
                        let k = self.nozoom_factor(&t);
                        let a = Affine::scale_about(k, anchor);
                        let inner = a.inverse().transform_rect_bbox(cur);
                        self.encode_range(list, i + 1, *end, i + 1, inner, margin / k, t * a);
                        self.flush_tiny();
                        i = *end + 1;
                        continue;
                    }
                    // A rectangle clip around everything still visible clips
                    // nothing, but it is kept: Vello stores the backdrop of a
                    // clip layer as 8-bit RGBA, so leaving the layer out
                    // changes the rounding of pixels under semi-transparent
                    // or antialiased content (measured: up to 2 levels on
                    // 0.007 % of `clipped.pdf` at 100 %), and the results must
                    // stay pixel-identical.
                    self.push_clip(ShapeRef::of(shape, list), *rule, t);
                    self.open.push((i, cur));
                    cur = intersect(cur, e.bbox.inflate(margin, margin));
                }
                Item::PushGroup { opacity, blend, end, .. } => {
                    if !overlaps(&e.bbox, &cur) || *opacity <= 0.0 {
                        i = *end + 1;
                        continue;
                    }
                    self.stats.items += 1;
                    self.flush_tiny();
                    let bbox = e.bbox.inflate(margin, margin);
                    self.push_group(convert_blend(*blend), *opacity, t, bbox);
                    self.open.push((i, cur));
                    cur = intersect(cur, bbox);
                }
                Item::Pop => {
                    if self.open.len() <= base_open {
                        i += 1;
                        continue;
                    }
                    let (start, outer) = self.open.pop().unwrap();
                    self.flush_tiny();
                    let se = &entries[start];
                    match &se.item {
                        Item::PushClip { .. } => self.pop_clip(),
                        Item::PushGroup { mask, .. } => match mask {
                            Some(m) => self.pop_masked_group(m, se.bbox.inflate(margin, margin), cur, t),
                            None => self.pop_group(),
                        },
                        _ => {}
                    }
                    cur = outer;
                }
                _ => {
                    if overlaps(&e.bbox, &cur) {
                        self.stats.items += 1;
                        self.leaf(list, e, cur, t);
                    }
                }
            }
            i += 1;
        }
        // Close anything left open (only possible for malformed lists).
        if self.open.len() > base_open {
            self.flush_tiny();
        }
        while self.open.len() > base_open {
            let (start, _) = self.open.pop().unwrap();
            match &entries[start].item {
                Item::PushClip { .. } => self.pop_clip(),
                _ => self.pop_group(),
            }
        }
    }

    /// One node of an indexed sequence: a leaf, or a whole subtree.
    #[inline]
    fn node(&mut self, list: &'l DisplayList, j: usize, cur: Rect, margin: f64, t: Affine) {
        self.visited += 1;
        let e = &list.entries[j];
        if !overlaps(&e.bbox, &cur) {
            return;
        }
        if crate::index::is_bracket(e) {
            // The run starting at `j` is the one being walked: look for
            // nested runs after it.
            self.encode_range(list, j, crate::index::node_end(&list.entries, j), j + 1, cur, margin, t);
        } else {
            self.stats.items += 1;
            self.leaf(list, e, cur, t);
        }
    }

    /// Apply the soft mask `m` to the innermost group and close it. When
    /// clip layers were escaped for the group (see `push_group`), the ones
    /// re-pushed inside it are closed first, so that the mask applies to the
    /// group layer itself rather than to the innermost re-pushed clip layer.
    fn pop_masked_group(&mut self, m: &'l Mask, bbox: Rect, region: Rect, t: Affine) {
        let escaped = match self.stack.last() {
            Some(Layer::Group { escaped }) => *escaped,
            _ => {
                debug_assert!(false, "unbalanced group");
                return;
            }
        };
        if escaped <= 1 {
            self.encode_mask(m, bbox, region, t);
            self.pop_group();
            return;
        }
        for _ in 0..escaped - 1 {
            self.scene.pop_layer();
        }
        self.encode_mask(m, bbox, region, t);
        // The group layer.
        self.scene.pop_layer();
        self.stack.pop();
        let from = self.stack.len() - escaped;
        self.repush_clips(from);
    }

    fn encode_mask(&mut self, m: &'l Mask, bbox: Rect, region: Rect, t: Affine) {
        // A mask's colours are its values, not content to recolour.
        let recolor = self.recolor.take();
        self.encode_mask_inner(m, bbox, region, t);
        self.recolor = recolor;
    }

    fn encode_mask_inner(&mut self, m: &'l Mask, bbox: Rect, region: Rect, t: Affine) {
        match m.kind {
            MaskKind::Luminosity => self.scene.push_luminance_mask_layer(Fill::NonZero, 1.0, t, &bbox),
            MaskKind::Alpha => self.scene.push_layer(
                Fill::NonZero,
                BlendMode::new(Mix::Normal, Compose::DestIn),
                1.0,
                t,
                &bbox,
            ),
        }
        self.stack.push(Layer::Group { escaped: 0 });
        if m.invert {
            // 1 - luminosity: the group over its (opaque) backdrop, as the
            // difference from white (luminosity is linear in the colour).
            self.scene.fill(Fill::NonZero, t, Color::WHITE, None, &bbox);
            self.scene.push_layer(Fill::NonZero, BlendMode::new(Mix::Difference, Compose::SrcOver), 1.0, t, &bbox);
            self.stack.push(Layer::Group { escaped: 0 });
            self.scene.fill(Fill::NonZero, t, m.background.unwrap_or(Color::BLACK), None, &bbox);
            self.encode_list(&m.list, region, t);
            self.stack.pop();
            self.scene.pop_layer();
        } else {
            if let Some(bg) = m.background {
                self.scene.fill(Fill::NonZero, t, bg, None, &bbox);
            }
            self.encode_list(&m.list, region, t);
        }
        self.stack.pop();
        self.scene.pop_layer();
    }

    fn leaf(&mut self, list: &'l DisplayList, e: &'l Entry, region: Rect, t: Affine) {
        match &e.item {
            Item::Fill { shape, transform, rule, brush } => {
                // Smaller than a pixel: its box, with the same ink (see `lod`).
                if let (Brush::Solid(c), Shape::Path(p)) = (brush, shape) {
                    if self.lod && p.len() >= lod::MIN_FILL_ELEMENTS && lod::extent(&t, &e.bbox) < lod::SHAPE_PX {
                        let area = p.enclosed_area() * transform.determinant().abs();
                        if let Some(a) = lod::fill_alpha(e.bbox, area, &t) {
                            self.tiny_fill(self.col(*c), a, e.bbox, t);
                        }
                        return;
                    }
                }
                self.flush_tiny();
                if let (Brush::Solid(c), Shape::Path(p)) = (brush, shape) {
                    let pv = list.paths.get(p);
                    if cull_worth(p.len(), &e.bbox, &region) {
                        if let Some(culled) = cull_subpaths(&pv, transform, 0.0, &region) {
                            self.stats.culled_subpath_paths += 1;
                            let c = self.col(*c);
                            if culled.elements().is_empty() {
                                return;
                            }
                            self.scene.fill(*rule, t * *transform, c, None, &culled);
                            return;
                        }
                    }
                }
                self.paint(Paint::Fill(*rule), ShapeRef::of(shape, list), *transform, brush, e.bbox, region, t);
            }
            Item::Stroke { shape, transform, style, brush, min_width } => {
                self.flush_tiny();
                let st = adjust_stroke(&list.strokes[*style as usize], &(t * *transform), *min_width, self.thin_lines);
                if let (Brush::Solid(c), Shape::Path(p)) = (brush, shape) {
                    let pv = list.paths.get(p);
                    if st.dash_pattern.is_empty() && cull_worth(p.len(), &e.bbox, &region) {
                        if let Some(culled) = cull_subpaths(&pv, transform, stroke_pad(&st, transform), &region) {
                            self.stats.culled_subpath_paths += 1;
                            let c = self.col(*c);
                            if culled.elements().is_empty() {
                                return;
                            }
                            self.scene.stroke(&st, t * *transform, c, None, &culled);
                            return;
                        }
                    }
                }
                self.paint(Paint::Stroke(&st), ShapeRef::of(shape, list), *transform, brush, e.bbox, region, t);
            }
            Item::Glyphs { glyphs, brush } => {
                self.flush_tiny();
                self.glyphs(glyphs, brush, e.bbox, region, t)
            }
            Item::Image { image, transform } => self.image(image, *transform, region, t),
            Item::Deferred { slot, transform, placeholder } => match resolve(self.slots, *slot, transform, placeholder) {
                Resolved::Image(image, transform) => self.image(image, transform, region, t),
                Resolved::Placeholder(p) => self.leaf(list, p, region, t),
            },
            Item::PushClip { .. } | Item::PushGroup { .. } | Item::Pop => {}
        }
    }

    fn image(&mut self, image: &ImageRes, transform: Affine, region: Rect, t: Affine) {
        self.flush_tiny();
        let device_region = t.transform_rect_bbox(region);
        if let Some(p) = image.prepare(t * transform, device_region) {
            let px = p.image.width as u64 * p.image.height as u64;
            self.stats.image_pixels += px;
            self.stats.max_image_pixels = self.stats.max_image_pixels.max(px);
            // Recoloured: a stencil mask in its mapped colour, other images
            // inverted (difference with white, inside the image's alpha) or
            // as they are.
            let recolor = self.recolor.and_then(|r| match image.stencil_rgb {
                Some(rgb) => {
                    let [r8, g8, b8] = rgb;
                    let c = r.map(Color::from_rgba8(r8, g8, b8, 255));
                    Some((Compose::SrcIn, Mix::Normal, c))
                }
                None if r.images == ImageRecolor::Invert => Some((Compose::SrcAtop, Mix::Difference, Color::WHITE)),
                None => None,
            });
            let Some((compose, mix, color)) = recolor else {
                self.scene.draw_image(&image::brush(&p), p.transform);
                return;
            };
            let area = p
                .transform
                .transform_rect_bbox(Rect::new(0.0, 0.0, p.image.width as f64, p.image.height as f64));
            let area = intersect(area, device_region);
            if is_empty(&area) {
                return;
            }
            self.scene.push_layer(Fill::NonZero, BlendMode::default(), 1.0, Affine::IDENTITY, &area);
            self.scene.draw_image(&image::brush(&p), p.transform);
            self.scene.push_layer(Fill::NonZero, BlendMode::new(mix, compose), 1.0, Affine::IDENTITY, &area);
            self.scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &area);
            self.scene.pop_layer();
            self.scene.pop_layer();
        }
    }

    fn glyphs(&mut self, glyphs: &'l [GlyphInstance], brush: &'l Brush, bbox: Rect, region: Rect, t: Affine) {
        let all_inside = region.contains(Point::new(bbox.x0, bbox.y0)) && region.contains(Point::new(bbox.x1, bbox.y1));
        match brush {
            Brush::Solid(c) => {
                let c = &self.col(*c);
                // Glyphs smaller than a pixel or so are collected into one
                // path of their boxes, as transparent as the boxes are empty
                // (see `lod`).
                let mut tiny: Option<BezPath> = None;
                let (mut ink, mut boxes) = (0.0, 0.0);
                for g in glyphs {
                    if all_inside || overlaps(&g.bbox, &region) {
                        if self.lod && lod::extent(&t, &g.bbox) < lod::GLYPH_PX {
                            let r = g.bbox;
                            let box_area = r.width() * r.height();
                            if !(box_area > 0.0) {
                                continue;
                            }
                            let area = g.outline.area;
                            ink += (area * g.transform.determinant().abs()).min(box_area);
                            boxes += box_area;
                            let p = tiny.get_or_insert_with(BezPath::new);
                            p.move_to((r.x0, r.y0));
                            p.line_to((r.x1, r.y0));
                            p.line_to((r.x1, r.y1));
                            p.line_to((r.x0, r.y1));
                            p.close_path();
                        } else {
                            self.scene.fill(Fill::NonZero, t * g.transform, *c, None, &g.outline.path);
                        }
                    }
                }
                if let Some(p) = tiny {
                    if ink > 0.0 {
                        self.scene.fill(Fill::NonZero, t, c.multiply_alpha((ink / boxes) as f32), None, &p);
                    }
                }
            }
            Brush::Gradient(gb) => {
                let gradient = self.grad(&gb.gradient);
                self.with_brush_clip(gb.clip.as_deref(), t, |enc| {
                    for g in glyphs {
                        if (all_inside || overlaps(&g.bbox, &region)) && invertible(&g.transform) {
                            let bt = g.transform.inverse() * gb.transform;
                            enc.scene.fill(Fill::NonZero, t * g.transform, &*gradient, Some(bt), &g.outline.path);
                        }
                    }
                });
            }
            Brush::Shading { .. } | Brush::Tiling(_) => {
                // Combine the visible outlines into one list-space path.
                let mut path = BezPath::new();
                for g in glyphs {
                    if overlaps(&g.bbox, &region) {
                        path.extend(g.outline.path.elements().iter().map(|el| g.transform * *el));
                    }
                }
                if path.elements().is_empty() {
                    return;
                }
                // The path is owned here; encode through a temporary entry-less call.
                self.paint_owned(Fill::NonZero, path, brush, bbox, region, t);
            }
        }
    }

    fn paint_owned(&mut self, rule: Fill, path: BezPath, brush: &'l Brush, bbox: Rect, region: Rect, t: Affine) {
        // `paint` keeps shape references in the layer stack only while a clip
        // is open inside it, so a local path is fine as long as it outlives the
        // call; we use a leaked-free scoped approach by encoding inline.
        match brush {
            Brush::Shading { .. } => {
                let shape = ShapeRef::Bez(&path);
                // SAFETY of lifetimes: `paint_shading` does not store `shape`.
                self.paint_shading(Paint::Fill(rule), shape, Affine::IDENTITY, brush, bbox, region, t);
            }
            Brush::Tiling(cell) => {
                with_shape!(ShapeRef::Bez(&path), |s| self.scene.push_clip_layer(rule, t, s));
                self.stack.push(Layer::Group { escaped: 0 });
                self.tiling_copies(cell, bbox, region, t);
                self.stack.pop();
                self.scene.pop_layer();
            }
            _ => {}
        }
    }

    fn with_brush_clip(&mut self, clip: Option<&'l BezPath>, t: Affine, f: impl FnOnce(&mut Self)) {
        if let Some(c) = clip {
            self.push_clip(ShapeRef::Bez(c), Fill::NonZero, t);
            f(self);
            self.pop_clip();
        } else {
            f(self);
        }
    }

    /// Paint `shape` (local coordinates `m`, list space → device `t`) with `brush`.
    #[allow(clippy::too_many_arguments)]
    fn paint(
        &mut self,
        what: Paint<'_>,
        shape: ShapeRef<'l>,
        m: Affine,
        brush: &'l Brush,
        bbox: Rect,
        region: Rect,
        t: Affine,
    ) {
        let tm = t * m;
        match brush {
            Brush::Solid(c) => {
                let c = self.col(*c);
                match what {
                    Paint::Fill(rule) => with_shape!(shape, |s| self.scene.fill(rule, tm, c, None, s)),
                    Paint::Stroke(st) => with_shape!(shape, |s| self.scene.stroke(st, tm, c, None, s)),
                }
            }
            Brush::Gradient(gb) => {
                if !invertible(&m) {
                    return;
                }
                let bt = m.inverse() * gb.transform;
                let gradient = self.grad(&gb.gradient);
                self.with_brush_clip(gb.clip.as_deref(), t, |enc| match what {
                    Paint::Fill(rule) => with_shape!(shape, |s| enc.scene.fill(rule, tm, &*gradient, Some(bt), s)),
                    Paint::Stroke(st) => {
                        with_shape!(shape, |s| enc.scene.stroke(st, tm, &*gradient, Some(bt), s))
                    }
                    });
            }
            Brush::Shading { .. } => self.paint_shading(what, shape, m, brush, bbox, region, t),
            Brush::Tiling(cell) => {
                match what {
                    Paint::Fill(rule) => with_shape!(shape, |s| self.scene.push_clip_layer(rule, tm, s)),
                    Paint::Stroke(st) => with_shape!(shape, |s| self.scene.push_clip_layer(st, tm, s)),
                }
                // Treated as isolated: a stroke-style clip cannot be re-pushed as a fill.
                self.stack.push(Layer::Group { escaped: 0 });
                self.tiling_copies(cell, bbox, region, t);
                self.stack.pop();
                self.scene.pop_layer();
            }
        }
    }

    /// CPU fallback for shadings without a native Vello equivalent: sample the
    /// shading at device resolution over the visible part of the shape
    /// (cf. `hayro/src/paint.rs`, `sample_texture`).
    #[allow(clippy::too_many_arguments)]
    fn paint_shading(
        &mut self,
        what: Paint<'_>,
        shape: ShapeRef<'_>,
        m: Affine,
        brush: &'l Brush,
        bbox: Rect,
        region: Rect,
        t: Affine,
    ) {
        let Brush::Shading { pattern, clip } = brush else { return };
        let mut area = intersect(bbox, region);
        if let Some(c) = clip {
            area = intersect(area, crate::list::path_bounds(c));
        }
        if is_empty(&area) {
            return;
        }
        let dev = t.transform_rect_bbox(area);
        let dev = Rect::new(dev.x0.floor(), dev.y0.floor(), dev.x1.ceil(), dev.y1.ceil());
        if dev.width() <= 0.0 || dev.height() <= 0.0 {
            return;
        }
        let tm = t * m;
        if !invertible(&tm) {
            return;
        }
        // Mesh shadings are sampled at the integer positions of the sample
        // grid (hayro rasterizes the mesh only at the positions sampled, as
        // 16-bit coordinates), so their grid is moved to the origin: the
        // visible part is sampled at device resolution at any zoom (it used
        // to be sampled over the whole mesh, at a resolution bounded by its
        // full device area, which blurred meshes when zoomed in).
        let is_mesh = matches!(
            &*pattern.shading.shading_type,
            ShadingType::TriangleMesh { .. }
                | ShadingType::CoonsPatchMesh { .. }
                | ShadingType::TensorProductPatchMesh { .. }
        );
        let (pre, dev) = if is_mesh {
            (Affine::translate((-dev.x0, -dev.y0)), Rect::new(0.0, 0.0, dev.width(), dev.height()))
        } else {
            (Affine::IDENTITY, dev)
        };
        // Keep the texture bounded; sample coarser if the area is huge.
        let scale = (MAX_SHADING_EDGE / dev.width().max(dev.height())).min(1.0) as f32;
        let mut p = (**pattern).clone();
        p.matrix = pre * t * p.matrix;
        let encoded = p.encode();
        let (w, h) = hayro_interpret::encode::texture_dimensions(dev, scale);
        let mut data = Vec::with_capacity(w as usize * h as usize * 4);
        let recolor = self.recolor;
        let (w, h, grid) = encoded.sample_texture(dev, scale, |c| {
            let a = c[3].clamp(0.0, 1.0);
            let c = match &recolor {
                Some(r) => {
                    let [r, g, b] = r.map_rgb([c[0], c[1], c[2]]);
                    [r, g, b, a]
                }
                None => c,
            };
            data.extend_from_slice(&[
                (c[0].clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8,
                (c[1].clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8,
                (c[2].clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8,
                (a * 255.0 + 0.5) as u8,
            ]);
        });
        self.stats.cpu_shading_pixels += w as u64 * h as u64;
        let image = ImageData {
            data: Blob::from(data),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::AlphaPremultiplied,
            width: w,
            height: h,
        };
        let ib = ImageBrush {
            image,
            sampler: ImageSampler {
                x_extend: Extend::Pad,
                y_extend: Extend::Pad,
                quality: ImageQuality::Medium,
                alpha: 1.0,
            },
        };
        let b = PBrush::Image(ib);
        let bt = tm.inverse() * pre.inverse() * grid;
        let clip_t = t;
        let draw = |scene: &mut Scene| match what {
            Paint::Fill(rule) => with_shape!(shape, |s| scene.fill(rule, tm, &b, Some(bt), s)),
            Paint::Stroke(st) => with_shape!(shape, |s| scene.stroke(st, tm, &b, Some(bt), s)),
        };
        if let Some(c) = clip {
            self.scene.push_clip_layer(Fill::NonZero, clip_t, &**c);
            draw(self.scene);
            self.scene.pop_layer();
        } else {
            draw(self.scene);
        }
    }

    /// CPU fallback for tiling patterns with too many visible copies: render one
    /// pattern period (at device resolution, up to `cpu::MAX_PERIOD_EDGE`
    /// per axis) and paint it as a repeating image. False only for patterns
    /// whose period cannot be rasterized (see `cpu::period_layout`).
    fn tiling_raster(&mut self, cell: &'l TilingCell, area: Rect, t: Affine) -> bool {
        let m = t * cell.matrix;
        let layout = match crate::cpu::period_layout(cell, m) {
            Some(p) => Some((p.w, p.h, p.s, Some(p.copies))),
            // More cell copies overlap a period than are drawn into it: the
            // cell is rasterized once and folded into the period instead.
            None => fold_layout(cell, m).map(|f| (f.w, f.h, f.s, None)),
        };
        let Some((w, h, s, copies)) = layout else { return false };
        // The period depends only on the cell and its pixel size, not on the
        // region: rasterize it once per size, not once per tile.
        let cached = cell.cached_raster(w, h);
        let image = match cached {
            Some(image) => image,
            None => {
                let data = match &copies {
                    Some(copies) => crate::cpu::rasterize(&cell.list, w as u16, h as u16, copies),
                    None => match fold_layout(cell, m).and_then(|f| f.rasterize(cell)) {
                        Some(data) => data,
                        None => return false,
                    },
                };
                self.stats.cpu_shading_pixels += w as u64 * h as u64;
                let image = ImageData {
                    data: Blob::from(data),
                    format: ImageFormat::Rgba8,
                    alpha_type: ImageAlphaType::AlphaPremultiplied,
                    width: w,
                    height: h,
                };
                cell.cache_raster(image.clone());
                image
            }
        };
        // Recoloured from the cached raster (the cache holds the content).
        let image = match &self.recolor {
            Some(r) => {
                let mut px = image.data.data().to_vec();
                r.map_premultiplied(&mut px);
                ImageData { data: Blob::from(px), ..image }
            }
            None => image,
        };
        let ib = ImageBrush {
            image,
            sampler: ImageSampler {
                x_extend: Extend::Repeat,
                y_extend: Extend::Repeat,
                quality: ImageQuality::Medium,
                alpha: 1.0,
            },
        };
        let dev = t.transform_rect_bbox(area);
        self.scene.fill(Fill::NonZero, Affine::IDENTITY, &ib, Some(m * s.inverse()), &dev);
        true
    }

    /// Replay the cell of a tiling pattern for every copy that can be visible
    /// within `bbox ∩ region` (cf. `hayro/src/tiling.rs`).
    fn tiling_copies(&mut self, cell: &'l TilingCell, bbox: Rect, region: Rect, t: Affine) {
        let area = intersect(bbox, region);
        if is_empty(&area) || !invertible(&cell.matrix) {
            return;
        }
        let xs = cell.x_step.abs();
        let ys = cell.y_step.abs();
        if !(xs > 0.0 && ys > 0.0) {
            return;
        }
        let pa = cell.matrix.inverse().transform_rect_bbox(area);
        let cb = intersect(cell.list.bbox, cell.bbox);
        if is_empty(&cb) {
            return;
        }
        // In floating point, clamped: a tiny step gives indices far beyond
        // the range of i64 (whose subtraction would overflow).
        let index = |v: f64| v.clamp(-MAX_TILING_INDEX, MAX_TILING_INDEX);
        let (fi0, fi1) = (index(((pa.x0 - cb.x1) / xs).floor()), index(((pa.x1 - cb.x0) / xs).ceil()));
        let (fj0, fj1) = (index(((pa.y0 - cb.y1) / ys).floor()), index(((pa.y1 - cb.y0) / ys).ceil()));
        if !(fi0 <= fi1 && fj0 <= fj1) {
            return;
        }
        let (i0, i1, j0, j1) = (fi0 as i64, fi1 as i64, fj0 as i64, fj1 as i64);
        let fcount = (fi1 - fi0 + 1.0) * (fj1 - fj0 + 1.0);
        let count = if fcount >= i64::MAX as f64 { i64::MAX } else { fcount as i64 };
        let alpha = cell.opacity;
        if alpha < 1.0 {
            self.scene.push_layer(Fill::NonZero, BlendMode::default(), alpha, t, &area);
            self.stack.push(Layer::Group { escaped: 0 });
        }
        let rastered = count > MAX_TILING_COPIES && self.tiling_raster(cell, area, t);
        if count > MAX_TILING_COPIES && !rastered {
            warn_once!(
                "tiling pattern needs {count} cell copies in one region (limit {MAX_TILING_COPIES}); drawing a subset"
            );
        }
        // Rastered: no copies (the outer range is empty).
        let (j0, j1) = if rastered { (1, 0) } else { (j0, j1) };
        let (mut n, mut steps) = (0i64, 0u64);
        'outer: for j in j0..=j1 {
            for i in i0..=i1 {
                steps += 1;
                if n >= MAX_TILING_COPIES || steps > MAX_TILING_STEPS {
                    break 'outer;
                }
                let off = Affine::translate((i as f64 * xs, j as f64 * ys));
                let cm = cell.matrix * off;
                let local = cm.inverse().transform_rect_bbox(area);
                if !overlaps(&local, &cb) {
                    continue;
                }
                n += 1;
                self.encode_list(&cell.list, local, t * cm);
            }
        }
        if alpha < 1.0 {
            self.stack.pop();
            self.scene.pop_layer();
        }
    }
}

/// A tiling period made by folding one raster of the whole cell into it:
/// for cells that overlap a period with more copies than
/// `cpu::period_layout` draws (a cell many steps large). The raster
/// covers whole periods, `nx x ny` of them, from `origin` (pattern space);
/// its sum over every period is the period as all copies paint it.
struct Fold {
    w: u32,
    h: u32,
    /// Pattern space → period pixels.
    s: Affine,
    nx: u32,
    ny: u32,
    origin: (f64, f64),
}

fn fold_layout(cell: &TilingCell, m: Affine) -> Option<Fold> {
    let c = m.as_coeffs();
    let ax = (c[0] * c[0] + c[1] * c[1]).sqrt();
    let ay = (c[2] * c[2] + c[3] * c[3]).sqrt();
    let (xs, ys) = (cell.x_step.abs(), cell.y_step.abs());
    if !(xs > 0.0 && ys > 0.0 && xs.is_finite() && ys.is_finite()) || !invertible(&m) {
        return None;
    }
    let cb = intersect(cell.list.bbox, cell.bbox);
    if is_empty(&cb) || !(cb.x0.is_finite() && cb.y0.is_finite() && cb.x1.is_finite() && cb.y1.is_finite()) {
        return None;
    }
    let (kx0, kx1) = ((cb.x0 / xs).floor(), (cb.x1 / xs).ceil());
    let (ky0, ky1) = ((cb.y0 / ys).floor(), (cb.y1 / ys).ceil());
    let (nx, ny) = ((kx1 - kx0).max(1.0), (ky1 - ky0).max(1.0));
    if !(nx * ny).is_finite() || nx * ny > MAX_FOLD_PIXELS {
        return None;
    }
    let edge = crate::cpu::MAX_PERIOD_EDGE;
    let mut w = (xs * ax).round().clamp(1.0, edge);
    let mut h = (ys * ay).round().clamp(1.0, edge);
    // The whole raster is bounded (coarser periods for huge cells) ...
    let total = nx * ny * w * h;
    if total > MAX_FOLD_PIXELS {
        let f = (MAX_FOLD_PIXELS / total).sqrt();
        w = (w * f).floor().max(1.0);
        h = (h * f).floor().max(1.0);
    }
    // ... and its edges fit the CPU rasterizer.
    let max = u16::MAX as f64;
    w = w.min((max / nx).floor());
    h = h.min((max / ny).floor());
    if w < 1.0 || h < 1.0 || nx * ny * w * h > MAX_FOLD_PIXELS * 1.01 {
        return None;
    }
    Some(Fold {
        w: w as u32,
        h: h as u32,
        s: Affine::scale_non_uniform(w / xs, h / ys),
        nx: nx as u32,
        ny: ny as u32,
        origin: (kx0 * xs, ky0 * ys),
    })
}

impl Fold {
    /// The period, premultiplied RGBA8: the copies composited in the order
    /// they are painted (rows of copies bottom to top in pattern space,
    /// each left to right; later ones on top).
    fn rasterize(&self, cell: &TilingCell) -> Option<Vec<u8>> {
        let (w, h) = (self.w as usize, self.h as usize);
        let (big_w, big_h) = (self.nx as usize * w, self.ny as usize * h);
        let copy = self.s * Affine::translate((-self.origin.0, -self.origin.1));
        let big = crate::cpu::rasterize(&cell.list, u16::try_from(big_w).ok()?, u16::try_from(big_h).ok()?, &[copy]);
        let mut out = vec![0u8; w * h * 4];
        // Copy `i` (left to right) of a row lands its raster column block
        // `a = -(i + origin)`: later copies come from blocks further left.
        for b in (0..self.ny as usize).rev() {
            for a in (0..self.nx as usize).rev() {
                for y in 0..h {
                    let src_row = ((b * h + y) * big_w + a * w) * 4;
                    let dst_row = y * w * 4;
                    let src = &big[src_row..src_row + w * 4];
                    let dst = &mut out[dst_row..dst_row + w * 4];
                    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                        let sa = s[3] as u32;
                        if sa == 0 {
                            continue;
                        }
                        let inv = 255 - sa;
                        for k in 0..4 {
                            d[k] = (s[k] as u32 + (d[k] as u32 * inv + 127) / 255).min(255) as u8;
                        }
                    }
                }
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    /// A long path spanning the page keeps only the subpaths near the
    /// region; strokes keep what their width reaches; nothing dropped: None.
    #[test]
    fn long_paths_are_culled_to_the_region() {
        use pdfrust_core::kurbo::{BezPath, Rect};
        let mut bez = BezPath::new();
        // 100 short segments on a row, 10 units apart.
        for i in 0..100 {
            let x = i as f64 * 10.0;
            bez.move_to((x, 5.0));
            bez.line_to((x + 4.0, 5.0));
        }
        let mut arena = crate::path::PathArena::default();
        let cp = arena.push_bez(&bez);
        let pv = arena.get(&cp);
        let m = Affine::IDENTITY;
        let region = Rect::new(200.0, 0.0, 230.0, 10.0);
        assert!(super::cull_worth(cp.len(), &Rect::new(0.0, 5.0, 994.0, 5.0).inflate(0.0, 1.0), &region));
        let kept = super::cull_subpaths(&pv, &m, 0.0, &region).expect("subpaths far away are dropped");
        // Subpaths starting at 200, 210, 220 and 230 touch the region, and
        // the one at 190 ends at 194 (outside).
        assert_eq!(kept.elements().len(), 8, "{kept:?}");
        // A wide stroke reaches the region from the neighbour on the left.
        let wide = super::cull_subpaths(&pv, &m, 7.0, &region).unwrap();
        assert_eq!(wide.elements().len(), 10);
        // A region covering everything drops nothing.
        assert!(super::cull_subpaths(&pv, &m, 0.0, &Rect::new(-10.0, -10.0, 2000.0, 20.0)).is_none());
        // Short paths and paths mostly inside are never culled.
        assert!(!super::cull_worth(10, &Rect::new(0.0, 0.0, 1000.0, 10.0), &region));
        assert!(!super::cull_worth(200, &Rect::new(200.0, 0.0, 225.0, 10.0), &region));
    }

    /// Only a zero line width is a device hairline; other widths are drawn
    /// as thin as they are unless "Enhance thin lines" is on.
    #[test]
    fn thin_strokes_keep_their_width_unless_enhanced() {
        // A 3 m poster at 10 %: 0.1383 device pixels per point.
        let t = Affine::scale(0.1383);
        let px = |s: &Stroke| s.width * 0.1383;
        let hairline = Stroke::new(0.0);
        assert!((px(&super::adjust_stroke(&hairline, &t, 1.0, false)) - 1.0).abs() < 1e-9, "0 w is one pixel");
        let outline = Stroke::new(0.79);
        let kept = super::adjust_stroke(&outline, &t, 1.0, false);
        assert_eq!(kept.width, 0.79, "a 0.79 pt outline stays a ninth of a pixel");
        let enhanced = super::adjust_stroke(&outline, &t, 1.0, true);
        assert!((px(&enhanced) - 1.0).abs() < 1e-9, "Enhance thin lines: one pixel");
        // Pattern cells and Type 3 glyphs (minimum 0) are never widened.
        assert_eq!(super::adjust_stroke(&outline, &t, 0.0, true).width, 0.79);
        // A stroke already wider than the minimum is left alone either way.
        let wide = Stroke::new(20.0);
        assert_eq!(super::adjust_stroke(&wide, &t, 1.0, true).width, 20.0);
    }

    use super::*;
    use std::sync::Arc;

    /// The folded period equals the period drawn copy by copy, where both
    /// can be made.
    #[test]
    fn folding_matches_drawing_copies() {
        let pattern = "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 3 3] /XStep 1 /YStep 1 /Resources << >> /Length 44 >>\nstream\n0 0 1 rg 0 0 3 1 re f 1 0 0 rg 0 1 1.5 2 re f\nendstream";
        let content = "/Pattern cs /P0 scn 0 0 100 100 re f";
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Pattern << /P0 5 0 R >> >> /Contents 4 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        objs.push(pattern.to_string());
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        let doc = crate::Document::from_bytes(Arc::new(out)).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let cell = page
            .display_list()
            .entries
            .iter()
            .find_map(|e| match &e.item {
                crate::list::Item::Fill { brush: Brush::Tiling(c), .. } => Some(c.clone()),
                _ => None,
            })
            .expect("a tiling fill");
        let m = Affine::scale(8.0) * cell.matrix;
        let period = crate::cpu::period_layout(&cell, m).expect("few copies");
        let direct = crate::cpu::rasterize(&cell.list, period.w as u16, period.h as u16, &period.copies);
        let fold = fold_layout(&cell, m).expect("foldable");
        assert_eq!((fold.w, fold.h), (period.w, period.h));
        let folded = fold.rasterize(&cell).unwrap();
        let worst = direct.iter().zip(&folded).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 3, "differs by {worst}");
    }
}
