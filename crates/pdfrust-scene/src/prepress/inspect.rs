//! Object inspector: what is painted at a point of a page.
//!
//! A page is interpreted once with a recording device that keeps, for
//! every painting operation, its geometry in page space (fill paths,
//! stroke paths with their width, glyph boxes, image quadrilaterals), the
//! clip in effect and a description (kind, colours with their colour
//! spaces, overprint, blend mode and opacity, soft masks, font, image
//! details, optional-content layers, transparency groups, annotation).
//! [`PageObjects::hit`] then answers "what is under this point" without
//! interpreting again; [`InspectCache`] keeps a few pages.
//!
//! Limits: at most [`MAX_OBJECTS`] operations are recorded per page (the
//! rest is counted in `PageObjects::truncated`); paths with more than
//! [`MAX_PATH_ELEMENTS`] elements are hit-tested by their bounding box.
//! Fonts are identified by the PostScript name of embedded TrueType/CFF
//! programs, else by elimination among the page's fonts (`FontDesc::exact`
//! says which). Tiling pattern cells are not looked into (the filled area
//! is one object of kind `Pattern`). Form XObjects are reported when they
//! are transparency groups (kind `Form`, with the group's attributes);
//! optional content from `BDC /OC` marked content (not a form's own
//! `/OC`). Hidden optional content and annotations are not drawn, so they
//! are not found.

use std::collections::HashMap;
use std::sync::Arc;

use hayro_interpret::color::{Color, ColorSpace, ColorSpaceInfo};
use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Object};
use hayro_interpret::pattern::Pattern;
use hayro_interpret::{
    AnnotationInfo, BlendMode, ClipPath, Device, DrawMode, DrawProps, FillRule, GroupAttributes, Image, ImageDrawProps, Paint,
    SoftMask, interpret_page,
};
use pdfrust_core::kurbo::{self, Affine, BezPath, PathEl, Point, Rect, Shape};
use pdfrust_core::SourceError;

use super::info::{self, color_space_name, FontInfo};
use crate::Document;

/// Painting operations recorded per page, at most.
pub const MAX_OBJECTS: usize = 100_000;
/// Paths with more elements are hit-tested by their bounding box.
pub const MAX_PATH_ELEMENTS: usize = 50_000;
/// Pages an [`InspectCache`] keeps.
const CACHED_PAGES: usize = 4;

/// What an object is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectKind {
    Text,
    /// A filled path in a colour.
    Fill,
    /// A stroked path (text strokes are `Text`).
    Stroke,
    Image,
    /// A stencil mask image painted with the fill colour.
    ImageMask,
    /// A shading (`sh`, or a path filled with a shading pattern).
    Shading,
    /// A path (or text) filled or stroked with a tiling pattern.
    Pattern,
    /// A form XObject that is a transparency group (it contains the
    /// objects drawn in it).
    Form,
    /// An annotation's appearance (it contains the objects drawn in it).
    Annotation,
}

/// A colour and its colour space.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorDesc {
    /// `DeviceCMYK`, `ICCBased RGB`, `Separation`, `DeviceN`, `Indexed ...`.
    pub space: String,
    /// The components as the file gives them (tints for Separation and
    /// DeviceN, the index for Indexed).
    pub components: Vec<f32>,
    /// The colorant names of a Separation or DeviceN space.
    pub colorants: Vec<String>,
    /// The alternate (or base) space of Separation, DeviceN and Indexed.
    pub alternate: Option<String>,
    /// The ICC profile's description for ICC-based spaces (when the page's
    /// resources make it unambiguous).
    pub icc_description: Option<String>,
    /// How the viewer shows it (sRGB).
    pub rgb: [u8; 3],
}

/// The paint of a fill or stroke.
#[derive(Debug, Clone, PartialEq)]
pub enum PaintDesc {
    Color(ColorDesc),
    Shading { space: String, colorants: Vec<String> },
    Tiling,
}

/// Overprint of a fill or stroke.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverprintDesc {
    /// `/OP` (strokes) or `/op` (fills).
    pub on: bool,
    /// `/OPM 1`.
    pub mode1: bool,
    /// Overprint changes what prints here: a Separation/DeviceN or gray
    /// colour, or CMYK with `/OPM 1` and a zero component, overprinting
    /// (RGB and Lab colours are converted to all process inks, so it has no
    /// effect on them).
    pub effective: bool,
}

/// The font of a text object.
#[derive(Debug, Clone, PartialEq)]
pub struct FontDesc {
    /// `/BaseFont` without a subset prefix.
    pub name: Option<String>,
    /// Type1, TrueType, Type0, Type3...
    pub subtype: Option<String>,
    pub embedded: Option<bool>,
    pub subset: Option<bool>,
    /// The em size on the page, points (text matrix and CTM applied).
    pub size: f64,
    /// The font was identified for certain (else by elimination or not
    /// at all).
    pub exact: bool,
}

/// An image placement.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageDesc {
    pub pixels: (u32, u32),
    /// Effective resolution across its width and height at this placement.
    pub ppi: (f64, f64),
    pub bits: Option<u8>,
    pub color_space: String,
    /// `/Filter` names (`DCTDecode`, `FlateDecode`, `JPXDecode`, ...).
    pub filters: Vec<String>,
    pub interpolate: bool,
    /// `/SMask` (or `/SMaskInData`).
    pub soft_mask: bool,
    /// `/Mask` (a stencil mask image or a colour key mask).
    pub mask: bool,
    /// The image is a stencil mask (`/ImageMask true`).
    pub stencil: bool,
}

/// A transparency group an object is drawn in.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupDesc {
    pub isolated: bool,
    pub knockout: bool,
    /// The blending colour space (`/CS`).
    pub color_space: Option<String>,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub soft_mask: bool,
}

/// One object under the point.
#[derive(Debug, Clone, PartialEq)]
pub struct HitObject {
    /// Painting order on the page (higher is painted later, on top).
    pub order: usize,
    pub kind: ObjectKind,
    /// Bounding box, page space.
    pub bbox: Rect,
    pub fill: Option<PaintDesc>,
    pub stroke: Option<PaintDesc>,
    /// Stroke width in page space (points).
    pub line_width: Option<f64>,
    pub overprint: OverprintDesc,
    pub blend_mode: BlendMode,
    /// Constant alpha (`/ca` or `/CA`), times that of a group made for the
    /// object.
    pub opacity: f32,
    /// A soft mask applies to the object (its own or a group's).
    pub soft_mask: bool,
    pub font: Option<FontDesc>,
    /// The text of a text object.
    pub text: Option<String>,
    pub image: Option<ImageDesc>,
    /// Optional content groups (layer names) it belongs to, outermost
    /// first.
    pub layers: Vec<String>,
    /// Transparency groups it is drawn in, outermost first.
    pub groups: Vec<GroupDesc>,
    /// The annotation subtype when drawn as part of an annotation.
    pub annotation: Option<String>,
    /// Hit-tested by its bounding box (the geometry was too large).
    pub approximate: bool,
}

/// Page-space geometry of a recorded operation.
#[derive(Debug, Clone)]
pub(crate) enum Geom {
    Fill(BezPath, FillRule),
    /// Path and half the stroke width.
    Stroke(BezPath, f64),
    /// Glyph or image quadrilaterals.
    Quads(Vec<[Point; 4]>),
    Area(Rect),
}

#[derive(Debug)]
struct ClipNode {
    path: BezPath,
    rule: FillRule,
    parent: Option<Arc<ClipNode>>,
}

fn clip_contains(mut c: Option<&Arc<ClipNode>>, p: Point) -> bool {
    while let Some(n) = c {
        if !inside(&n.path, n.rule, p) {
            return false;
        }
        c = n.parent.as_ref();
    }
    true
}

fn inside(path: &BezPath, rule: FillRule, p: Point) -> bool {
    let w = path.winding(p);
    match rule {
        FillRule::NonZero => w != 0,
        FillRule::EvenOdd => w % 2 != 0,
    }
}

fn quad_contains(q: &[Point; 4], p: Point) -> bool {
    let mut sign = 0.0f64;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let c = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        if c.abs() < 1e-12 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    true
}

/// The distance from `p` to the segments of `path` (flattened).
pub(crate) fn distance_to_path(path: &BezPath, p: Point) -> f64 {
    let mut best = f64::INFINITY;
    let mut last = Point::ZERO;
    let mut start = Point::ZERO;
    kurbo::flatten(path.iter(), 0.05, |el| match el {
        PathEl::MoveTo(q) => {
            last = q;
            start = q;
        }
        PathEl::LineTo(q) => {
            best = best.min(seg_distance(last, q, p));
            last = q;
        }
        PathEl::ClosePath => {
            best = best.min(seg_distance(last, start, p));
            last = start;
        }
        _ => {}
    });
    best
}

pub(crate) fn seg_distance(a: Point, b: Point, p: Point) -> f64 {
    let d = b - a;
    let len2 = d.hypot2();
    if len2 <= 0.0 {
        return (p - a).hypot();
    }
    let t = ((p - a).dot(d) / len2).clamp(0.0, 1.0);
    (p - (a + d * t)).hypot()
}

pub(crate) struct Recorded {
    pub info: HitObject,
    pub geom: Geom,
    clip: Option<Arc<ClipNode>>,
}

impl Recorded {
    fn contains(&self, p: Point, tol: f64) -> bool {
        if !self.info.bbox.inflate(tol, tol).contains(p) {
            return false;
        }
        let hit = match &self.geom {
            Geom::Fill(path, rule) => inside(path, *rule, p) || (tol > 0.0 && distance_to_path(path, p) <= tol),
            Geom::Stroke(path, half) => distance_to_path(path, p) <= half + tol,
            Geom::Quads(qs) => qs.iter().any(|q| quad_contains(q, p)),
            Geom::Area(r) => r.inflate(tol, tol).contains(p),
        };
        hit && clip_contains(self.clip.as_ref(), p)
    }
}

/// The recorded objects of one page.
pub struct PageObjects {
    pub page: usize,
    pub(crate) objects: Vec<Recorded>,
    /// Operations beyond [`MAX_OBJECTS`] that were not recorded.
    pub truncated: usize,
}

impl PageObjects {
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Every recorded object, in painting order.
    pub fn all(&self) -> impl Iterator<Item = &HitObject> {
        self.objects.iter().map(|r| &r.info)
    }

    /// The objects at page point `p` (within `tolerance` page units of
    /// strokes and path edges), topmost first.
    pub fn hit(&self, p: Point, tolerance: f64) -> Vec<HitObject> {
        let tol = if tolerance.is_finite() { tolerance.max(0.0) } else { 0.0 };
        let mut out: Vec<HitObject> = self.objects.iter().filter(|r| r.contains(p, tol)).map(|r| r.info.clone()).collect();
        out.sort_by(|a, b| b.order.cmp(&a.order));
        out
    }
}

/// Recorded pages of one document.
#[derive(Default)]
pub struct InspectCache {
    pages: Vec<Arc<PageObjects>>,
    /// Snap indices built from the pages (`measure.rs`).
    pub(crate) snaps: Vec<Arc<super::measure::SnapIndex>>,
}

impl InspectCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.pages.clear();
        self.snaps.clear();
    }
}

impl Document {
    /// The recorded objects of page `index` (interprets the page once; then
    /// from `cache`). For a background thread.
    pub fn page_objects(&self, index: usize, cache: &mut InspectCache) -> Result<Arc<PageObjects>, SourceError> {
        if let Some(i) = cache.pages.iter().position(|p| p.page == index) {
            let p = cache.pages.remove(i);
            cache.pages.push(p.clone());
            return Ok(p);
        }
        let objects = Arc::new(self.record_objects(index)?);
        if cache.pages.len() >= CACHED_PAGES {
            cache.pages.remove(0);
        }
        cache.pages.push(objects.clone());
        Ok(objects)
    }

    /// The objects under page point `p` of page `index`, topmost first
    /// (see [`PageObjects::hit`]).
    pub fn objects_at(&self, index: usize, p: Point, tolerance: f64, cache: &mut InspectCache) -> Result<Vec<HitObject>, SourceError> {
        Ok(self.page_objects(index, cache)?.hit(p, tolerance))
    }

    pub(crate) fn record_objects(&self, index: usize) -> Result<PageObjects, SourceError> {
        self.with_page(index, |page, ctx| {
            let mut icc = Vec::new();
            let r = page.resources();
            info::icc_profiles(&r.color_spaces, &mut icc);
            let mut dev = Recorder {
                page_transform: crate::page_transform(page),
                fonts: info::page_fonts(page, index),
                icc,
                out: Vec::new(),
                truncated: 0,
                order: 0,
                clips: Vec::new(),
                groups: Vec::new(),
                marked: Vec::new(),
                annotation: None,
                labs: HashMap::new(),
            };
            interpret_page(page, ctx, &mut dev);
            PageObjects { page: index, objects: dev.out, truncated: dev.truncated }
        })
    }
}

/// A group on the device's group stack.
struct Frame {
    desc: Option<GroupDesc>,
    /// A group made for one object (an image's alpha, mask, blend mode).
    direct: Option<(f32, bool, BlendMode)>,
    order: usize,
    /// The first clip inside the group (a form's `/BBox`).
    bbox: Option<Rect>,
    /// Union of what was drawn inside.
    drawn: Option<Rect>,
}

struct AnnotFrame {
    subtype: String,
    rect: Rect,
    order: usize,
}

struct Recorder {
    page_transform: Affine,
    fonts: Vec<FontInfo>,
    icc: Vec<(u8, bool, String)>,
    out: Vec<Recorded>,
    truncated: usize,
    order: usize,
    clips: Vec<Option<Arc<ClipNode>>>,
    groups: Vec<Frame>,
    marked: Vec<Vec<String>>,
    annotation: Option<AnnotFrame>,
    labs: info::LabProfiles,
}

/// Names of the optional content groups of a `/OC` property list (an
/// OCG or an OCMD).
fn oc_names(d: &Dict<'_>) -> Vec<String> {
    let name = |g: &Dict<'_>| match g.get::<Object<'_>>(b"Name") {
        Some(Object::String(s)) => Some(info::text(s.as_bytes())),
        Some(Object::Name(n)) => Some(n.as_str().to_owned()),
        _ => None,
    };
    match d.get::<Name<'_>>(b"Type").map(|n| n.as_str().to_owned()).as_deref() {
        Some("OCMD") => {
            if let Some(a) = d.get::<Array<'_>>(b"OCGs") {
                a.iter::<Dict<'_>>().filter_map(|g| name(&g)).collect()
            } else {
                d.get::<Dict<'_>>(b"OCGs").and_then(|g| name(&g)).into_iter().collect()
            }
        }
        _ => name(d).into_iter().collect(),
    }
}

fn colorants(cs: &ColorSpace) -> (Vec<String>, Option<String>) {
    match cs.info() {
        ColorSpaceInfo::Separation { name, alternate } => (vec![name.to_string()], Some(color_space_name(&alternate))),
        ColorSpaceInfo::DeviceN { names, alternate } => (names.iter().map(|n| n.to_string()).collect(), Some(color_space_name(&alternate))),
        ColorSpaceInfo::Indexed { base, .. } => {
            let (c, _) = colorants(&base);
            (c, Some(color_space_name(&base)))
        }
        ColorSpaceInfo::Pattern { underlying } => colorants(&underlying),
        _ => (Vec::new(), None),
    }
}

fn rgb8(c: [f32; 3]) -> [u8; 3] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
}

/// Whether overprinting colour `c` changes what prints.
pub(crate) fn overprint_effective(c: &Color) -> bool {
    let op = c.overprint();
    if !op.on {
        return false;
    }
    match c.color_space().info() {
        ColorSpaceInfo::Separation { .. } | ColorSpaceInfo::DeviceN { .. } => true,
        ColorSpaceInfo::DeviceGray | ColorSpaceInfo::CalGray | ColorSpaceInfo::IccBased { components: 1, .. } => true,
        ColorSpaceInfo::DeviceCmyk | ColorSpaceInfo::IccBased { components: 4, .. } => {
            op.nonzero_mode && c.components().iter().take(4).any(|v| *v == 0.0)
        }
        ColorSpaceInfo::Indexed { base, .. } => matches!(base.info(), ColorSpaceInfo::Separation { .. } | ColorSpaceInfo::DeviceN { .. }),
        _ => false,
    }
}

impl Recorder {
    fn color_desc(&self, c: &Color) -> ColorDesc {
        let cs = c.color_space();
        let (colorants, alternate) = colorants(cs);
        let icc_description = match cs.info() {
            ColorSpaceInfo::IccBased { components, lab } => {
                let m: Vec<&(u8, bool, String)> = self.icc.iter().filter(|e| e.0 == components && e.1 == lab).collect();
                (m.len() == 1).then(|| m[0].2.clone())
            }
            _ => None,
        };
        ColorDesc {
            space: color_space_name(cs),
            components: c.components().to_vec(),
            colorants,
            alternate,
            icc_description,
            rgb: rgb8(cs.to_rgb(c.components())),
        }
    }

    fn paint_desc(&self, p: &Paint<'_>) -> (PaintDesc, f32, OverprintDesc) {
        match p {
            Paint::Color(c) => {
                let op = c.overprint();
                (PaintDesc::Color(self.color_desc(c)), c.opacity(), OverprintDesc { on: op.on, mode1: op.nonzero_mode, effective: overprint_effective(c) })
            }
            Paint::Pattern(pat) => match &**pat {
                Pattern::Shading(s) => {
                    let (colorants, _) = colorants(&s.shading.color_space);
                    (PaintDesc::Shading { space: color_space_name(&s.shading.color_space), colorants }, s.opacity, OverprintDesc::default())
                }
                Pattern::Tiling(t) => (PaintDesc::Tiling, t.opacity, OverprintDesc::default()),
            },
        }
    }

    fn context(&self) -> (Vec<String>, Vec<GroupDesc>, Option<String>, f32, bool, Option<BlendMode>) {
        let layers = self.marked.iter().flatten().cloned().collect();
        let groups = self.groups.iter().filter_map(|g| g.desc.clone()).collect();
        let mut opacity = 1.0;
        let mut mask = false;
        let mut blend = None;
        for g in &self.groups {
            if let Some((o, m, b)) = g.direct {
                opacity *= o;
                mask |= m;
                if b != BlendMode::Normal {
                    blend = Some(b);
                }
            }
        }
        (layers, groups, self.annotation.as_ref().map(|a| a.subtype.clone()), opacity, mask, blend)
    }

    fn base(&mut self, kind: ObjectKind, bbox: Rect, blend: BlendMode, soft_mask: bool) -> HitObject {
        let (layers, groups, annotation, op, mask, gblend) = self.context();
        let order = self.order;
        self.order += 1;
        HitObject {
            order,
            kind,
            bbox,
            fill: None,
            stroke: None,
            line_width: None,
            overprint: OverprintDesc::default(),
            blend_mode: if blend != BlendMode::Normal { blend } else { gblend.unwrap_or(blend) },
            opacity: op,
            soft_mask: soft_mask || mask,
            font: None,
            text: None,
            image: None,
            layers,
            groups,
            annotation,
            approximate: false,
        }
    }

    fn push(&mut self, info: HitObject, geom: Geom) {
        if self.out.len() >= MAX_OBJECTS {
            self.truncated += 1;
            return;
        }
        if !info.bbox.is_finite() {
            return;
        }
        for g in &mut self.groups {
            g.drawn = Some(g.drawn.map_or(info.bbox, |d| d.union(info.bbox)));
        }
        let clip = self.clips.last().cloned().flatten();
        self.out.push(Recorded { info, geom, clip });
    }

    fn kind_of(paint: &Paint<'_>, stroke: bool) -> ObjectKind {
        match paint {
            Paint::Pattern(p) => match &**p {
                Pattern::Shading(_) => ObjectKind::Shading,
                Pattern::Tiling(_) => ObjectKind::Pattern,
            },
            Paint::Color(_) => {
                if stroke {
                    ObjectKind::Stroke
                } else {
                    ObjectKind::Fill
                }
            }
        }
    }

    /// The font of a glyph: by the PostScript name of an embedded program,
    /// else the only page font of a fitting type.
    fn font_of(&self, g: &Glyph<'_>, size: f64) -> FontDesc {
        let pick = |f: &FontInfo, exact: bool| FontDesc {
            name: Some(f.name.clone()),
            subtype: Some(f.subtype.clone()),
            embedded: Some(f.embedded),
            subset: Some(f.subset),
            size,
            exact,
        };
        let unknown = FontDesc { name: None, subtype: None, embedded: None, subset: None, size, exact: false };
        match g {
            Glyph::Outline(o) => {
                if let Some(ps) = o.font_data().and_then(|d| d.postscript_name) {
                    let m: Vec<&FontInfo> = self.fonts.iter().filter(|f| f.name == ps).collect();
                    return match m.as_slice() {
                        [f] => pick(f, true),
                        [f, ..] => pick(f, false),
                        [] => FontDesc { name: Some(ps), exact: false, ..unknown },
                    };
                }
                // No program data: Type 1 (embedded or not) or a standard
                // font / substitute.
                let m: Vec<&FontInfo> = self.fonts.iter().filter(|f| f.subtype != "Type3" && (f.subtype.starts_with("Type1") || f.subtype == "MMType1" || !f.embedded)).collect();
                match m.as_slice() {
                    [f] => pick(f, false),
                    _ => unknown,
                }
            }
            Glyph::Type3(_) => {
                let m: Vec<&FontInfo> = self.fonts.iter().filter(|f| f.subtype == "Type3").collect();
                match m.as_slice() {
                    [f] => pick(f, false),
                    _ => FontDesc { subtype: Some("Type3".into()), embedded: Some(true), ..unknown },
                }
            }
        }
    }

    fn image_desc(&mut self, dict: &Dict<'_>, w: u32, h: u32, t: Affine, stencil: bool) -> ImageDesc {
        let c = t.as_coeffs();
        let len_x = c[0].hypot(c[1]) * w as f64;
        let len_y = c[2].hypot(c[3]) * h as f64;
        let ppi = |px: u32, pt: f64| if pt > 0.0 { px as f64 / (pt / 72.0) } else { f64::INFINITY };
        let filters = match dict.get::<Object<'_>>(b"Filter").or_else(|| dict.get::<Object<'_>>(b"F")) {
            Some(Object::Name(n)) => vec![n.as_str().to_owned()],
            Some(Object::Array(a)) => a.iter::<Name<'_>>().map(|n| n.as_str().to_owned()).collect(),
            _ => Vec::new(),
        };
        let color_space = if stencil {
            "Stencil mask".to_owned()
        } else {
            match dict.get::<Object<'_>>(b"ColorSpace").or_else(|| dict.get::<Object<'_>>(b"CS")) {
                Some(o) => info::cs_object_name(&o, &mut self.labs),
                None if filters.iter().any(|f| f == "JPXDecode") => "JPX (embedded)".into(),
                None => "Unknown".into(),
            }
        };
        ImageDesc {
            pixels: (w, h),
            ppi: (ppi(w, len_x), ppi(h, len_y)),
            bits: dict.get::<u8>(b"BitsPerComponent").or_else(|| dict.get::<u8>(b"BPC")),
            color_space,
            filters,
            interpolate: dict.get::<bool>(b"Interpolate").or_else(|| dict.get::<bool>(b"I")).unwrap_or(false),
            soft_mask: dict.contains_key(b"SMask") || dict.get::<i32>(b"SMaskInData").is_some_and(|v| v != 0),
            mask: dict.contains_key(b"Mask"),
            stencil,
        }
    }
}

impl<'a> Device<'a> for Recorder {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        let p = props.transform * path.clone();
        let bbox = p.bounding_box();
        let big = path.elements().len() > MAX_PATH_ELEMENTS;
        match draw_mode {
            DrawMode::Fill(rule) => {
                let kind = Self::kind_of(&props.paint, false);
                let mut info = self.base(kind, bbox, props.blend_mode, props.soft_mask.is_some());
                let (paint, opacity, mut op) = self.paint_desc(&props.paint);
                if !matches!(props.paint, Paint::Color(_)) {
                    op = OverprintDesc { on: props.params.overprint.on, mode1: props.params.overprint.nonzero_mode, effective: false };
                }
                info.fill = Some(paint);
                info.opacity *= opacity;
                info.overprint = op;
                info.approximate = big;
                let geom = if big { Geom::Area(bbox) } else { Geom::Fill(p, *rule) };
                self.push(info, geom);
            }
            DrawMode::Stroke(sp) | DrawMode::FillAndStroke(_, sp) => {
                if let DrawMode::FillAndStroke(rule, _) = draw_mode {
                    self.draw_path(path, props.clone(), &DrawMode::Fill(*rule));
                }
                let c = props.transform.as_coeffs();
                let scale = (c[0] * c[3] - c[1] * c[2]).abs().sqrt();
                let width = sp.line_width as f64 * scale;
                let half = (width / 2.0).max(0.0);
                let kind = Self::kind_of(&props.paint, true);
                let mut info = self.base(kind, bbox.inflate(half, half), props.blend_mode, props.soft_mask.is_some());
                let (paint, opacity, op) = self.paint_desc(&props.paint);
                info.stroke = Some(paint);
                info.line_width = Some(width);
                info.opacity *= opacity;
                info.overprint = op;
                info.approximate = big;
                let geom = if big { Geom::Area(bbox.inflate(half, half)) } else { Geom::Stroke(p, half) };
                self.push(info, geom);
            }
            DrawMode::Invisible => {}
        }
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        let parent = self.clips.last().cloned().flatten();
        let bbox = clip_path.path.bounding_box();
        if let Some(g) = self.groups.last_mut() {
            if g.bbox.is_none() && g.desc.is_some() {
                g.bbox = Some(bbox);
            }
        }
        let node = if clip_path.path.elements().len() > MAX_PATH_ELEMENTS {
            ClipNode { path: bbox.to_path(0.1), rule: FillRule::NonZero, parent }
        } else {
            ClipNode { path: clip_path.path.clone(), rule: clip_path.fill, parent }
        };
        self.clips.push(Some(Arc::new(node)));
    }

    fn push_transparency_group(&mut self, opacity: f32, mask: Option<SoftMask<'a>>, blend_mode: BlendMode) {
        let order = self.order;
        self.groups.push(Frame { desc: None, direct: Some((opacity, mask.is_some(), blend_mode)), order, bbox: None, drawn: None });
    }

    fn push_transparency_group_with(&mut self, opacity: f32, mask: Option<SoftMask<'a>>, blend_mode: BlendMode, group: &GroupAttributes) {
        let desc = GroupDesc {
            isolated: group.isolated,
            knockout: group.knockout,
            color_space: group.color_space.as_ref().map(color_space_name),
            opacity,
            blend_mode,
            soft_mask: mask.is_some(),
        };
        let order = self.order;
        self.order += 1;
        self.groups.push(Frame { desc: Some(desc), direct: None, order, bbox: None, drawn: None });
    }

    fn draw_glyph_run(&mut self, glyph_run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if matches!(draw_mode, DrawMode::Invisible) {
            return;
        }
        let mut quads = Vec::new();
        let mut text = String::new();
        let mut bbox: Option<Rect> = None;
        let mut font = None;
        for g in glyph_run.glyphs() {
            let t = props.transform * g.transform();
            let r = match &**g {
                Glyph::Outline(o) => {
                    let b = o.outline().bounding_box();
                    if b.width() > 0.0 && b.height() > 0.0 { b } else { Rect::new(0.0, -200.0, 500.0, 800.0) }
                }
                Glyph::Type3(_) => Rect::new(0.0, 0.0, 1000.0, 1000.0),
            };
            let q = [t * Point::new(r.x0, r.y0), t * Point::new(r.x1, r.y0), t * Point::new(r.x1, r.y1), t * Point::new(r.x0, r.y1)];
            let qb = Rect::from_points(q[0], q[2]).union(Rect::from_points(q[1], q[3]));
            bbox = Some(bbox.map_or(qb, |b| b.union(qb)));
            quads.push(q);
            match g.as_unicode() {
                Some(BfString::Char(c)) => text.push(c),
                Some(BfString::String(s)) => text.push_str(&s),
                None => {}
            }
            if font.is_none() {
                let size = ((t * Point::new(0.0, 1000.0)) - (t * Point::ZERO)).hypot();
                font = Some(self.font_of(g, size));
            }
        }
        let Some(bbox) = bbox else { return };
        let mut info = self.base(ObjectKind::Text, bbox, props.blend_mode, props.soft_mask.is_some());
        let (paint, opacity, op) = self.paint_desc(&props.paint);
        match draw_mode {
            DrawMode::Fill(_) => info.fill = Some(paint),
            DrawMode::Stroke(sp) => {
                info.stroke = Some(paint);
                let c = props.transform.as_coeffs();
                info.line_width = Some(sp.line_width as f64 * (c[0] * c[3] - c[1] * c[2]).abs().sqrt());
            }
            DrawMode::FillAndStroke(_, sp) => {
                info.fill = Some(paint.clone());
                info.stroke = Some(paint);
                let c = props.transform.as_coeffs();
                info.line_width = Some(sp.line_width as f64 * (c[0] * c[3] - c[1] * c[2]).abs().sqrt());
            }
            DrawMode::Invisible => {}
        }
        info.opacity *= opacity;
        info.overprint = op;
        info.font = font;
        info.text = Some(text);
        self.push(info, Geom::Quads(quads));
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let (w, h) = (image.width(), image.height());
        let t = props.transform;
        let q = [t * Point::new(0.0, 0.0), t * Point::new(w as f64, 0.0), t * Point::new(w as f64, h as f64), t * Point::new(0.0, h as f64)];
        let bbox = Rect::from_points(q[0], q[2]).union(Rect::from_points(q[1], q[3]));
        let (kind, dict, stencil, paint) = match &image {
            Image::Raster(r) => (ObjectKind::Image, r.stream().dict().clone(), false, None),
            Image::Stencil(s) => (ObjectKind::ImageMask, s.stream().dict().clone(), true, Some(s.paint().clone())),
        };
        let mut info = self.base(kind, bbox, props.blend_mode, props.soft_mask.is_some());
        info.image = Some(self.image_desc(&dict, w, h, t, stencil));
        if let Some(p) = paint {
            let (pd, opacity, op) = self.paint_desc(&p);
            info.fill = Some(pd);
            info.opacity *= opacity;
            info.overprint = op;
        } else {
            info.overprint = OverprintDesc { on: props.overprint.on, mode1: props.overprint.nonzero_mode, effective: props.overprint.on };
        }
        self.push(info, Geom::Quads(vec![q]));
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn pop_transparency_group(&mut self) {
        let Some(f) = self.groups.pop() else { return };
        if let (Some(desc), Some(drawn)) = (f.desc, f.drawn) {
            // The form itself, below what it contains.
            let bbox = f.bbox.map_or(drawn, |b| b.intersect(drawn));
            let (layers, groups, annotation, ..) = self.context();
            let info = HitObject {
                order: f.order,
                kind: ObjectKind::Form,
                bbox,
                fill: None,
                stroke: None,
                line_width: None,
                overprint: OverprintDesc::default(),
                blend_mode: desc.blend_mode,
                opacity: desc.opacity,
                soft_mask: desc.soft_mask,
                font: None,
                text: None,
                image: None,
                layers,
                groups: groups.into_iter().chain(std::iter::once(desc)).collect(),
                annotation,
                approximate: true,
            };
            self.push(info, Geom::Area(bbox));
        }
    }

    fn begin_marked_content(&mut self, tag: &[u8], properties: Option<&Dict<'_>>) {
        let names = match properties {
            Some(d) if tag == b"OC" => oc_names(d),
            _ => Vec::new(),
        };
        self.marked.push(names);
    }

    fn end_marked_content(&mut self) {
        self.marked.pop();
    }

    fn begin_annotation(&mut self, info: &AnnotationInfo) {
        let rect = self.page_transform.transform_rect_bbox(info.rect);
        self.annotation = Some(AnnotFrame { subtype: info.subtype.clone(), rect, order: self.order });
        self.order += 1;
    }

    fn end_annotation(&mut self) {
        let Some(a) = self.annotation.take() else { return };
        let (layers, groups, ..) = self.context();
        let info = HitObject {
            order: a.order,
            kind: ObjectKind::Annotation,
            bbox: a.rect,
            fill: None,
            stroke: None,
            line_width: None,
            overprint: OverprintDesc::default(),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
            soft_mask: false,
            font: None,
            text: None,
            image: None,
            layers,
            groups,
            annotation: Some(a.subtype),
            approximate: false,
        };
        // Annotations are not clipped by the page content's clips.
        if self.out.len() < MAX_OBJECTS {
            self.out.push(Recorded { info, geom: Geom::Area(a.rect), clip: None });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepress::tests::{page_pdf, stream};

    fn at(d: &Document, x: f64, y: f64) -> Vec<HitObject> {
        let mut cache = InspectCache::new();
        d.objects_at(0, Point::new(x, 100.0 - y), 0.5, &mut cache).unwrap()
    }

    #[test]
    fn stack_topmost_first_with_colours_and_overprint() {
        let tint = "<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [0 1 0 0] /N 1 >>";
        let d = page_pdf(
            &format!("/ColorSpace << /S [/Separation /Spot1 /DeviceCMYK {tint}] >> /ExtGState << /OP << /OP true /op true /OPM 1 >> /T << /ca 0.5 /BM /Multiply >> >>"),
            "0.1 0.2 0.3 0.4 k 0 0 100 100 re f q /OP gs /S cs 0.6 scn 10 10 50 50 re f Q q /T gs 1 0 0 rg 20 20 10 10 re f Q 2 w 0 0 1 RG 0 80 m 100 80 l S",
            &[],
        );
        let hits = at(&d, 25.0, 25.0);
        let kinds: Vec<ObjectKind> = hits.iter().map(|h| h.kind).collect();
        assert_eq!(kinds, [ObjectKind::Fill, ObjectKind::Fill, ObjectKind::Fill], "{hits:#?}");
        // Topmost: the RGB square at 50 % multiply.
        let top = &hits[0];
        assert!(top.order > hits[1].order && hits[1].order > hits[2].order);
        assert_eq!(top.blend_mode, BlendMode::Multiply);
        assert!((top.opacity - 0.5).abs() < 1e-6);
        let Some(PaintDesc::Color(c)) = &top.fill else { panic!() };
        assert_eq!(c.space, "DeviceRGB");
        assert_eq!(c.rgb, [255, 0, 0]);
        // The spot, overprinting effectively.
        let Some(PaintDesc::Color(s)) = &hits[1].fill else { panic!() };
        assert_eq!(s.space, "Separation");
        assert_eq!(s.colorants, ["Spot1"]);
        assert_eq!(s.alternate.as_deref(), Some("DeviceCMYK"));
        assert!((s.components[0] - 0.6).abs() < 1e-6);
        assert!(hits[1].overprint.on && hits[1].overprint.mode1 && hits[1].overprint.effective);
        // The background: CMYK, no overprint.
        let Some(PaintDesc::Color(b)) = &hits[2].fill else { panic!() };
        assert_eq!(b.components, [0.1, 0.2, 0.3, 0.4]);
        assert!(!hits[2].overprint.on);
        // The stroke, hit within its width, 2 pt wide.
        let s = at(&d, 50.0, 80.6);
        assert_eq!(s[0].kind, ObjectKind::Stroke);
        assert!((s[0].line_width.unwrap() - 2.0).abs() < 1e-6);
        assert!(at(&d, 50.0, 84.0).iter().all(|h| h.kind != ObjectKind::Stroke));
        // Outside the spot square: only the background (and nothing clipped
        // away is reported).
        assert_eq!(at(&d, 80.0, 30.0).len(), 1);
    }

    #[test]
    fn images_text_layers_groups_and_clips() {
        let image = stream(
            "/Type /XObject /Subtype /Image /Width 4 /Height 2 /BitsPerComponent 8 /ColorSpace /DeviceGray /Filter /ASCIIHexDecode /Interpolate true",
            b"0011223344556677>",
        );
        let form = stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /I true /K true /CS /DeviceCMYK >>",
            b"0 0 0 1 k 60 60 20 20 re f",
        );
        let d = page_pdf(
            "/XObject << /Im 5 0 R /Fm 6 0 R >> /Font << /F 7 0 R >> /Properties << /L1 8 0 R >>",
            "/OC /L1 BDC q 40 0 0 20 0 0 cm /Im Do Q EMC BT /F 12 Tf 10 50 Td (Hi) Tj ET /Fm Do q 0 0 5 5 re W n 0 g 0 0 100 100 re f Q",
            &[image, form, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(), b"<< /Type /OCG /Name (Artwork) >>".to_vec()],
        );
        // The image: 4 px over 40 pt = 7.2 ppi across, 2 px over 20 pt.
        let hits = at(&d, 20.0, 10.0);
        let im = hits.iter().find(|h| h.kind == ObjectKind::Image).expect("image");
        let i = im.image.as_ref().unwrap();
        assert_eq!(i.pixels, (4, 2));
        assert!((i.ppi.0 - 7.2).abs() < 1e-6 && (i.ppi.1 - 7.2).abs() < 1e-6, "{:?}", i.ppi);
        assert_eq!(i.color_space, "DeviceGray");
        assert_eq!(i.filters, ["ASCIIHexDecode"]);
        assert!(i.interpolate && !i.soft_mask && !i.stencil);
        assert_eq!(im.layers, ["Artwork"]);
        // Text with its font.
        let t = at(&d, 13.0, 53.0);
        let tx = t.iter().find(|h| h.kind == ObjectKind::Text).expect("text");
        assert_eq!(tx.text.as_deref(), Some("Hi"));
        let f = tx.font.as_ref().unwrap();
        assert_eq!(f.name.as_deref(), Some("Helvetica"));
        assert_eq!(f.embedded, Some(false));
        assert!((f.size - 12.0).abs() < 1e-6, "{f:?}");
        assert!(tx.layers.is_empty());
        // The knockout group's content and the form itself.
        let g = at(&d, 70.0, 70.0);
        assert_eq!(g[0].kind, ObjectKind::Fill);
        assert_eq!(g[0].groups.len(), 1);
        assert!(g[0].groups[0].knockout && g[0].groups[0].isolated);
        assert_eq!(g[0].groups[0].color_space.as_deref(), Some("DeviceCMYK"));
        assert_eq!(g[1].kind, ObjectKind::Form);
        // The black fill is clipped to the corner square.
        assert!(at(&d, 2.0, 2.0).iter().any(|h| h.kind == ObjectKind::Fill));
        assert!(!at(&d, 50.0, 30.0).iter().any(|h| h.kind == ObjectKind::Fill));
    }

    #[test]
    fn cache_keeps_pages() {
        let d = page_pdf("", "0 g 0 0 10 10 re f", &[]);
        let mut cache = InspectCache::new();
        let a = d.page_objects(0, &mut cache).unwrap();
        let b = d.page_objects(0, &mut cache).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.len(), 1);
        assert!(a.all().all(|o| o.kind == ObjectKind::Fill));
    }
}
