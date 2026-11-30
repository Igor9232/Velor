//! A read-only walk over a page's display list for vector output (printing
//! through GDI, vector export): the drawing commands in drawing order, in
//! device space (the caller's page-to-device transform applied), with
//! strokes expanded to their outlines, clips as paths, opaque images as
//! their pixels, and everything that cannot be reproduced exactly without
//! compositing reported as a region that needs a raster (with the reason).
//!
//! What the walk reproduces is what `encode.rs` draws, item for item:
//!
//! * Fills with an opaque solid colour: the shape, its fill rule.
//! * Strokes with an opaque solid colour: the outline `kurbo::stroke` makes
//!   of the stroke (Vello's own CPU stroking path, `vello::Scene::stroke`
//!   with `GPU_STROKES` off), after the same hairline widening
//!   (`encode::adjust_stroke`: at least `min_width` device pixels). Filled
//!   with the non-zero rule.
//! * Glyphs with an opaque solid colour: one fill per glyph outline. The
//!   recording keeps outlines only (no font references, no Unicode); a
//!   caller that wants text takes it from [`crate::Document::page_text`].
//! * Clips (`PushClip`): the clip path and rule; `PopClip` closes it.
//! * Images: the pixels Vello would be handed ([`crate::image`]'s
//!   `prepare`: mip level, crop), the transform from those pixels to the
//!   device, whether Vello samples them smoothly (`/Interpolate`), whether
//!   they are a stencil mask, and their alpha (opaque, 0/255 only, or
//!   partial).
//! * Groups with opacity 1, normal blending and no soft mask: transparent
//!   (an isolated group of normally blended content at full opacity
//!   composites exactly as its content drawn directly).
//! * `NoZoom` annotation brackets: their content scaled as `encode.rs`
//!   scales it (not at all when the page is encoded with `nozoom_scale:
//!   None`, as printing does).
//!
//! Everything else is a [`Command::Raster`]: its device bounding box (the
//! entry's conservative box, cut to the clips around it) and why: a group
//! with opacity, a blend mode or a soft mask; a fill, stroke or glyph run
//! with a translucent colour, a gradient, a shading or a tiling pattern;
//! a draft's deferred image (a complete page's deferred images are drawn
//! as the images in their slots, like `encode.rs` draws them). A page
//! encoded with screen level of detail or a reading-mode recolouring is
//! one raster region (the walk does not reproduce those substitutions).

use std::borrow::Cow;

use hayro_interpret::BlendMode as PdfBlend;
use pdfrust_core::kurbo::{self, Affine, BezPath, PathEl, Rect, Stroke, StrokeOpts};
use pdfrust_core::peniko::{Fill, ImageQuality};

use crate::list::{intersect, is_empty, overlaps, resolve, Brush, DisplayList, Entry, Item, Resolved, Shape, Slots};
use crate::PageList;

/// The fill rule of a fill or clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

impl From<Fill> for FillRule {
    fn from(f: Fill) -> Self {
        match f {
            Fill::NonZero => FillRule::NonZero,
            Fill::EvenOdd => FillRule::EvenOdd,
        }
    }
}

/// Why a region needs a raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RasterReason {
    /// A group or a colour with an opacity below 1.
    Transparency,
    /// A blend mode other than Normal.
    BlendMode,
    /// A soft mask.
    SoftMask,
    /// A gradient or a shading.
    Gradient,
    /// A tiling pattern.
    Pattern,
    /// An image with partial transparency.
    ImageAlpha,
    /// An image sampled smoothly (`/Interpolate true`).
    ImageSmoothing,
    /// Anything else (draft placeholders, level of detail, recolouring).
    Unsupported,
}

/// What a fill comes from (the caller may treat them differently, e.g.
/// keep hairlines visible).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillKind {
    Shape,
    Stroke,
    Glyph,
}

/// The alpha of an image's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alpha {
    /// Every pixel opaque.
    Opaque,
    /// Every pixel fully opaque or fully transparent.
    Binary,
    /// Some pixels partly transparent.
    Partial,
}

/// An image as Vello would sample it.
pub struct ImagePixels<'a> {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8, `width * height` pixels, rows top to bottom.
    pub rgba: &'a [u8],
    /// Pixel space (`0..width`, `0..height`, y down) to device space.
    pub to_device: Affine,
    /// Sampled smoothly (bilinear); else nearest pixel.
    pub smooth: bool,
    /// A stencil mask painted in this colour (its coverage is the alpha).
    pub stencil: Option<[u8; 3]>,
    pub alpha: Alpha,
}

/// One drawing command, device space.
pub enum Command<'a> {
    /// Fill `path` with an opaque colour. `run_height`: for glyphs, the
    /// height of the tallest glyph box of their run in device pixels,
    /// measured along the glyphs' shortest device axis (how large the text
    /// is drawn, whatever its rotation; 0 for other fills).
    Fill { path: &'a BezPath, rule: FillRule, rgb: [u8; 3], kind: FillKind, run_height: f64 },
    /// Intersect the clip with `path` until the matching [`Command::PopClip`].
    PushClip { path: &'a BezPath, rule: FillRule },
    PopClip,
    Image(ImagePixels<'a>),
    /// Something the commands cannot reproduce is drawn inside `bbox`
    /// (device space, conservative, already cut to the clips around it).
    Raster { bbox: Rect, reason: RasterReason },
}

/// Receives the commands of a walk.
pub trait Visitor {
    fn command(&mut self, c: Command<'_>);
}

impl<F: FnMut(Command<'_>)> Visitor for F {
    fn command(&mut self, c: Command<'_>) {
        self(c)
    }
}

/// How the walk works.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WalkOptions {
    /// Largest deviation (device pixels) of expanded stroke outlines from
    /// the exact ones.
    pub tolerance: f64,
    /// Large images are handed over in horizontal strips of at most this
    /// many device rows (each inside a clip to its strip), as the print
    /// raster renders them, so that no strip needs more than Vello's crop
    /// limit.
    pub image_strip_rows: f64,
}

impl Default for WalkOptions {
    fn default() -> Self {
        WalkOptions { tolerance: 0.05, image_strip_rows: 1024.0 }
    }
}

/// Counters of one walk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WalkStats {
    pub fills: usize,
    pub glyphs: usize,
    pub clips: usize,
    pub images: usize,
    pub rasters: usize,
    /// Path elements emitted (fills and clips).
    pub elements: usize,
}

/// Walk `page` for the page-space `region` (what is outside it may be left
/// out), `t` mapping page space to device space.
pub fn walk(page: &PageList, region: Rect, t: Affine, opts: &WalkOptions, v: &mut dyn Visitor) -> WalkStats {
    let list = page.display_list();
    let eo = page.encode_options();
    let mut w = Walker { v, slots: page.final_slots(), opts: *opts, nozoom: eo.nozoom_scale.filter(|s| s.is_finite() && *s > 0.0), stats: WalkStats::default(), clip: Rect::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY) };
    if is_empty(&region) || !overlaps(&list.bbox, &region) {
        return w.stats;
    }
    if (eo.lod && !crate::lod::disabled()) || eo.recolor.is_some() {
        w.raster(&t, intersect(list.bbox, region), RasterReason::Unsupported);
        return w.stats;
    }
    let mf = min_factor(&t);
    let margin = if mf > 0.0 { 2.0 / mf } else { 0.0 };
    w.range(list, 0, list.entries.len(), region.inflate(margin, margin), margin, t);
    w.stats
}

/// What a bracket opened.
enum Open {
    /// A clip: the device clip box outside it, the cull region outside it.
    Clip(Rect, Rect),
    /// A pass-through group: the cull region outside it.
    Group(Rect),
}

struct Walker<'v> {
    v: &'v mut dyn Visitor,
    /// The images of the page's deferred entries (none for a draft).
    slots: &'v Slots,
    opts: WalkOptions,
    nozoom: Option<f64>,
    stats: WalkStats,
    /// Device bounding box of the open clips.
    clip: Rect,
}

fn max_factor(t: &Affine) -> f64 {
    let c = t.as_coeffs();
    (c[0] * c[0] + c[1] * c[1]).sqrt().max((c[2] * c[2] + c[3] * c[3]).sqrt())
}

fn min_factor(t: &Affine) -> f64 {
    let c = t.as_coeffs();
    let (a, b, cc, d) = (c[0], c[1], c[2], c[3]);
    let s1 = a * a + b * b + cc * cc + d * d;
    let det = (a * d - b * cc).abs();
    let disc = (s1 * s1 - 4.0 * det * det).max(0.0).sqrt();
    ((s1 - disc) / 2.0).max(0.0).sqrt()
}

/// `encode::adjust_stroke` without "Enhance thin lines": a hairline (line
/// width 0) is `min_width` device pixels wide, every other stroke keeps its
/// true width (the same arithmetic).
fn adjust_stroke<'a>(stroke: &'a Stroke, t: &Affine, min_width: f32) -> Cow<'a, Stroke> {
    let factor = max_factor(t);
    if factor.is_nan() || factor <= 0.0 {
        return Cow::Borrowed(stroke);
    }
    let min_width = if stroke.width == 0.0 { min_width } else { 0.0 };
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

/// An opaque colour as RGB8; `Err(true)` when fully transparent (nothing
/// is drawn), `Err(false)` when translucent.
fn opaque(c: &pdfrust_core::peniko::Color) -> Result<[u8; 3], bool> {
    let [r, g, b, a] = c.to_rgba8().to_u8_array();
    match a {
        255 => Ok([r, g, b]),
        0 => Err(true),
        _ => Err(false),
    }
}

fn brush_reason(b: &Brush) -> RasterReason {
    match b {
        Brush::Solid(_) => RasterReason::Transparency,
        Brush::Gradient(_) | Brush::Shading { .. } => RasterReason::Gradient,
        Brush::Tiling(_) => RasterReason::Pattern,
    }
}

fn finite(p: &BezPath) -> bool {
    p.elements().iter().all(|el| match el {
        PathEl::MoveTo(a) | PathEl::LineTo(a) => a.is_finite(),
        PathEl::QuadTo(a, b) => a.is_finite() && b.is_finite(),
        PathEl::CurveTo(a, b, c) => a.is_finite() && b.is_finite() && c.is_finite(),
        PathEl::ClosePath => true,
    })
}

/// The elements of a shape of `list`.
fn shape_path(shape: &Shape, list: &DisplayList, t: Affine) -> BezPath {
    let mut p = BezPath::new();
    match shape {
        Shape::Rect(r) => {
            p.move_to((r.x0, r.y0));
            p.line_to((r.x1, r.y0));
            p.line_to((r.x1, r.y1));
            p.line_to((r.x0, r.y1));
            p.close_path();
        }
        Shape::Path(c) => p.extend(list.paths.get(c).iter()),
    }
    p.apply_affine(t);
    p
}

impl Walker<'_> {
    fn raster(&mut self, t: &Affine, bbox: Rect, reason: RasterReason) {
        if is_empty(&bbox) {
            return;
        }
        let dev = intersect(t.transform_rect_bbox(bbox), self.clip);
        if is_empty(&dev) || !(dev.x0.is_finite() && dev.y0.is_finite() && dev.x1.is_finite() && dev.y1.is_finite()) {
            // Unbounded (e.g. an infinite box under no clip) stays unbounded:
            // the caller cuts it to its own area.
            if is_empty(&dev) {
                return;
            }
        }
        self.stats.rasters += 1;
        self.v.command(Command::Raster { bbox: dev, reason });
    }

    fn fill(&mut self, path: BezPath, rule: FillRule, rgb: [u8; 3], kind: FillKind, run_height: f64) {
        if path.elements().is_empty() {
            return;
        }
        if !finite(&path) {
            return;
        }
        self.stats.fills += 1;
        self.stats.elements += path.elements().len();
        if kind == FillKind::Glyph {
            self.stats.glyphs += 1;
        }
        self.v.command(Command::Fill { path: &path, rule, rgb, kind, run_height });
    }

    /// `encode::Encoder::nozoom_factor`.
    fn nozoom_factor(&self, t: &Affine) -> f64 {
        let Some(reference) = self.nozoom else { return 1.0 };
        let s = t.determinant().abs().sqrt();
        if !(s.is_finite() && s > 0.0) {
            return 1.0;
        }
        (reference / s).min(crate::encode::MAX_NOZOOM_SCALE)
    }

    fn range(&mut self, list: &DisplayList, lo: usize, hi: usize, region: Rect, margin: f64, t: Affine) {
        let entries = &list.entries;
        let mut open: Vec<Open> = Vec::new();
        let mut cur = region;
        let mut i = lo;
        while i < hi {
            let e = &entries[i];
            match &e.item {
                Item::PushClip { shape, rule, end } => {
                    if !overlaps(&e.bbox, &cur) {
                        i = *end + 1;
                        continue;
                    }
                    if let Some(anchor) = list.nozoom_anchor(i) {
                        let k = self.nozoom_factor(&t);
                        let a = Affine::scale_about(k, anchor);
                        let inner = a.inverse().transform_rect_bbox(cur);
                        self.range(list, i + 1, *end, inner, margin / k, t * a);
                        i = *end + 1;
                        continue;
                    }
                    let path = shape_path(shape, list, t);
                    let outer = self.clip;
                    let bounds = path.control_box();
                    self.clip = intersect(self.clip, bounds);
                    self.stats.clips += 1;
                    self.stats.elements += path.elements().len();
                    self.v.command(Command::PushClip { path: &path, rule: (*rule).into() });
                    open.push(Open::Clip(outer, cur));
                    cur = intersect(cur, e.bbox.inflate(margin, margin));
                }
                Item::PushGroup { opacity, blend, mask, end } => {
                    if !overlaps(&e.bbox, &cur) || *opacity <= 0.0 {
                        i = *end + 1;
                        continue;
                    }
                    let reason = if mask.is_some() {
                        Some(RasterReason::SoftMask)
                    } else if *blend != PdfBlend::Normal {
                        Some(RasterReason::BlendMode)
                    } else if (opacity.clamp(0.0, 1.0) * 255.0).round() < 255.0 {
                        Some(RasterReason::Transparency)
                    } else {
                        None
                    };
                    if let Some(r) = reason {
                        self.raster(&t, intersect(e.bbox, cur), r);
                        i = *end + 1;
                        continue;
                    }
                    open.push(Open::Group(cur));
                    cur = intersect(cur, e.bbox.inflate(margin, margin));
                }
                Item::Pop => match open.pop() {
                    Some(Open::Clip(outer, c)) => {
                        self.clip = outer;
                        cur = c;
                        self.v.command(Command::PopClip);
                    }
                    Some(Open::Group(c)) => cur = c,
                    None => {}
                },
                _ => {
                    if overlaps(&e.bbox, &cur) {
                        self.leaf(list, e, cur, t);
                    }
                }
            }
            i += 1;
        }
        // Malformed lists: close what is left open.
        while let Some(o) = open.pop() {
            if let Open::Clip(outer, _) = o {
                self.clip = outer;
                self.v.command(Command::PopClip);
            }
        }
    }

    fn leaf(&mut self, list: &DisplayList, e: &Entry, region: Rect, t: Affine) {
        match &e.item {
            Item::Fill { shape, transform, rule, brush } => match brush {
                Brush::Solid(c) => match opaque(c) {
                    Ok(rgb) => {
                        let p = shape_path(shape, list, t * *transform);
                        self.fill(p, (*rule).into(), rgb, FillKind::Shape, 0.0);
                    }
                    Err(true) => {}
                    Err(false) => self.raster(&t, intersect(e.bbox, region), RasterReason::Transparency),
                },
                b => self.raster(&t, intersect(e.bbox, region), brush_reason(b)),
            },
            Item::Stroke { shape, transform, style, brush, min_width } => match brush {
                Brush::Solid(c) => match opaque(c) {
                    Ok(rgb) => {
                        let tm = t * *transform;
                        let st = adjust_stroke(&list.strokes[*style as usize], &tm, *min_width);
                        if st.width == 0.0 {
                            return;
                        }
                        let f = max_factor(&tm);
                        if !(f.is_finite() && f > 0.0) {
                            return;
                        }
                        let local = shape_path(shape, list, Affine::IDENTITY);
                        let mut p = kurbo::stroke(local.elements().iter().copied(), &st, &StrokeOpts::default(), self.opts.tolerance / f);
                        p.apply_affine(tm);
                        self.fill(p, FillRule::NonZero, rgb, FillKind::Stroke, 0.0);
                    }
                    Err(true) => {}
                    Err(false) => self.raster(&t, intersect(e.bbox, region), RasterReason::Transparency),
                },
                b => self.raster(&t, intersect(e.bbox, region), brush_reason(b)),
            },
            Item::Glyphs { glyphs, brush } => match brush {
                Brush::Solid(c) => match opaque(c) {
                    Ok(rgb) => {
                        let run_height = glyphs.iter().map(|g| g.outline.bbox.height().abs() * min_factor(&(t * g.transform))).fold(0.0, f64::max);
                        for g in glyphs {
                            if overlaps(&g.bbox, &region) {
                                let mut p = g.outline.path.clone();
                                p.apply_affine(t * g.transform);
                                self.fill(p, FillRule::NonZero, rgb, FillKind::Glyph, run_height);
                            }
                        }
                    }
                    Err(true) => {}
                    Err(false) => self.raster(&t, intersect(e.bbox, region), RasterReason::Transparency),
                },
                b => self.raster(&t, intersect(e.bbox, region), brush_reason(b)),
            },
            Item::Image { image, transform } => self.image(image, *transform, e.bbox, region, t),
            Item::Deferred { slot, transform, placeholder } => match resolve(self.slots, *slot, transform, placeholder) {
                Resolved::Image(image, transform) => self.image(image, transform, e.bbox, region, t),
                // A draft's placeholder (a grey box) is not what the page draws.
                Resolved::Placeholder(_) => self.raster(&t, intersect(e.bbox, region), RasterReason::Unsupported),
            },
            Item::PushClip { .. } | Item::PushGroup { .. } | Item::Pop => {}
        }
    }

    fn image(&mut self, image: &crate::image::ImageRes, transform: Affine, bbox: Rect, region: Rect, t: Affine) {
        let full = t * transform;
        let device_region = t.transform_rect_bbox(region);
        let dev_box = intersect(t.transform_rect_bbox(bbox), device_region);
        if is_empty(&dev_box) {
            return;
        }
        let rows = self.opts.image_strip_rows.max(16.0);
        if image.is_small() || dev_box.height() <= rows {
            self.prepared(image, full, device_region, t, bbox, region);
            return;
        }
        // Strips of whole device rows, each clipped to itself.
        let mut y = dev_box.y0.floor();
        while y < dev_box.y1 {
            let y1 = (y + rows).min(dev_box.y1.ceil());
            let strip = Rect::new(dev_box.x0.floor(), y, dev_box.x1.ceil(), y1);
            let mut clip = BezPath::new();
            clip.move_to((strip.x0, strip.y0));
            clip.line_to((strip.x1, strip.y0));
            clip.line_to((strip.x1, strip.y1));
            clip.line_to((strip.x0, strip.y1));
            clip.close_path();
            let outer = self.clip;
            self.clip = intersect(self.clip, strip);
            self.stats.clips += 1;
            self.v.command(Command::PushClip { path: &clip, rule: FillRule::NonZero });
            self.prepared(image, full, intersect(device_region, strip), t, bbox, region);
            self.v.command(Command::PopClip);
            self.clip = outer;
            y = y1;
        }
    }

    fn prepared(&mut self, image: &crate::image::ImageRes, full: Affine, device_region: Rect, t: Affine, bbox: Rect, region: Rect) {
        let Some(p) = image.prepare(full, device_region) else { return };
        // Fall back to raster smoothing only when the PDF asked for
        // interpolation or GPU bicubic magnification is active; downscaled
        // images are already resampled 1:1 to device pixels by `prepare`.
        let smooth = image.quality != ImageQuality::Low || p.quality == ImageQuality::High;
        let rgba = p.image.data.data();
        let n = p.image.width as usize * p.image.height as usize;
        if rgba.len() < n * 4 {
            self.raster(&t, intersect(bbox, region), RasterReason::Unsupported);
            return;
        }
        let (mut all_opaque, mut binary) = (true, true);
        for px in rgba[..n * 4].chunks_exact(4) {
            let a = px[3];
            if a != 255 {
                all_opaque = false;
                if a != 0 {
                    binary = false;
                    break;
                }
            }
        }
        let alpha = if all_opaque {
            Alpha::Opaque
        } else if binary {
            Alpha::Binary
        } else {
            Alpha::Partial
        };
        self.stats.images += 1;
        self.v.command(Command::Image(ImagePixels {
            width: p.image.width,
            height: p.image.height,
            rgba: &rgba[..n * 4],
            to_device: p.transform,
            smooth,
            stencil: image.stencil_rgb,
            alpha,
        }));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn one_page(content: &str, resources: &str, objects: &[String]) -> Vec<u8> {
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << {resources} >> /Contents 4 0 R >>"),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        objs.extend(objects.iter().cloned());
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
        out
    }

    #[derive(Debug, PartialEq)]
    enum Seen {
        Fill(FillRule, [u8; 3], FillKind, Rect),
        Push(FillRule),
        Pop,
        Image(u32, u32, Alpha, bool),
        Raster(RasterReason, Rect),
    }

    fn walk_pdf(pdf: Vec<u8>, scale: f64) -> (Vec<Seen>, WalkStats) {
        let doc = crate::Document::from_bytes(Arc::new(pdf)).unwrap();
        let doc = doc.for_print_with(&crate::PrintOptions { annotations: crate::AnnotationFilter::All, simplify: false }).unwrap();
        let page = doc.load_page_list(0).unwrap();
        walk_page(&page, scale)
    }

    fn walk_page(page: &PageList, scale: f64) -> (Vec<Seen>, WalkStats) {
        let mut seen = Vec::new();
        let t = Affine::scale(scale);
        let stats = walk(page, Rect::new(0.0, 0.0, 200.0, 200.0), t, &WalkOptions::default(), &mut |c: Command<'_>| {
            seen.push(match c {
                Command::Fill { path, rule, rgb, kind, .. } => Seen::Fill(rule, rgb, kind, path.control_box()),
                Command::PushClip { rule, .. } => Seen::Push(rule),
                Command::PopClip => Seen::Pop,
                Command::Image(i) => Seen::Image(i.width, i.height, i.alpha, i.smooth),
                Command::Raster { bbox, reason } => Seen::Raster(reason, bbox),
            })
        });
        (seen, stats)
    }

    fn near(a: Rect, b: Rect, tol: f64) -> bool {
        (a.x0 - b.x0).abs() <= tol && (a.y0 - b.y0).abs() <= tol && (a.x1 - b.x1).abs() <= tol && (a.y1 - b.y1).abs() <= tol
    }

    /// Opaque fills and strokes come out as device-space fills in drawing
    /// order (page space is y down: PDF y 150..190 is 10..50), with their
    /// rule; a stroke is its outline.
    #[test]
    fn vector_walk_fills_strokes_and_clips() {
        let content = "1 0 0 rg 10 150 40 40 re f* \
            q 0 0 100 100 re W n 0 0 1 RG 4 w 20 20 m 80 20 l S Q \
            0 g 120 120 30 30 re f";
        let (seen, stats) = walk_pdf(one_page(content, "", &[]), 2.0);
        assert_eq!(stats.rasters, 0, "{seen:?}");
        let fills: Vec<&Seen> = seen.iter().filter(|s| matches!(s, Seen::Fill(..))).collect();
        assert_eq!(fills.len(), 3, "{seen:?}");
        match &fills[0] {
            Seen::Fill(rule, rgb, kind, b) => {
                assert_eq!((*rule, *rgb, *kind), (FillRule::EvenOdd, [255, 0, 0], FillKind::Shape));
                assert!(near(*b, Rect::new(20.0, 20.0, 100.0, 100.0), 1e-3), "{b:?}");
            }
            _ => unreachable!(),
        }
        match &fills[1] {
            Seen::Fill(rule, rgb, kind, b) => {
                assert_eq!((*rule, *rgb, *kind), (FillRule::NonZero, [0, 0, 255], FillKind::Stroke));
                // A 4 pt butt-capped line from x 20 to 80 at PDF y 20 (page y 180), scaled by 2.
                assert!(near(*b, Rect::new(40.0, 356.0, 160.0, 364.0), 1e-3), "{b:?}");
            }
            _ => unreachable!(),
        }
        // The stroke is inside its clip.
        let push = seen.iter().position(|s| matches!(s, Seen::Push(_))).unwrap();
        let pop = seen.iter().position(|s| matches!(s, Seen::Pop)).unwrap();
        let stroke = seen.iter().position(|s| matches!(s, Seen::Fill(_, _, FillKind::Stroke, _))).unwrap();
        assert!(push < stroke && stroke < pop);
    }

    /// Transparency, blend modes and gradients are raster regions, cut to
    /// their clip; opaque content around them stays vector.
    #[test]
    fn vector_walk_flags_what_needs_a_raster() {
        let content = "/G0 gs 0 0 1 rg 10 10 50 50 re f \
            /G1 gs 1 0 0 rg 100 100 20 20 re f \
            /G2 gs q 0 0 30 30 re W n /Sh0 sh Q 0 g 150 10 10 10 re f";
        let res = "/ExtGState << /G0 << /ca 0.5 >> /G1 << /ca 1 /BM /Multiply >> /G2 << /BM /Normal /ca 1 >> >> \
            /Shading << /Sh0 << /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 30 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >> >>";
        let (seen, stats) = walk_pdf(one_page(content, res, &[]), 1.0);
        let reasons: Vec<RasterReason> = seen.iter().filter_map(|s| if let Seen::Raster(r, _) = s { Some(*r) } else { None }).collect();
        assert!(reasons.contains(&RasterReason::Transparency), "{seen:?}");
        assert!(reasons.contains(&RasterReason::BlendMode), "{seen:?}");
        assert!(reasons.contains(&RasterReason::Gradient), "{seen:?}");
        assert_eq!(stats.rasters, reasons.len());
        // The shading is cut to its clip (PDF 0..30 → page y 170..200).
        let sh = seen.iter().find_map(|s| if let Seen::Raster(RasterReason::Gradient, b) = s { Some(*b) } else { None }).unwrap();
        assert!(sh.x0 >= -0.01 && sh.x1 <= 30.01 && sh.y0 >= 169.99 && sh.y1 <= 200.01, "{sh:?}");
        // The opaque black square is a fill.
        assert!(seen.iter().any(|s| matches!(s, Seen::Fill(_, [0, 0, 0], FillKind::Shape, _))), "{seen:?}");
    }

    /// Text comes out as one fill per glyph; images with their alpha and
    /// sampling.
    #[test]
    fn vector_walk_glyphs_and_images() {
        let content = "BT /F1 24 Tf 10 100 Td (Hi!) Tj ET q 40 0 0 40 100 20 cm /Im0 Do Q q 40 0 0 40 150 20 cm /Im1 Do Q";
        let res = "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> /XObject << /Im0 5 0 R /Im1 6 0 R >>";
        // Binary image data: the PDF is assembled from bytes.
        let mut raw = Vec::new();
        {
            let mut objs: Vec<Vec<u8>> = vec![
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << {res} >> /Contents 4 0 R >>").into_bytes(),
                format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
            ];
            for interp in ["", "/Interpolate true"] {
                let mut o = format!("<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 {interp} /Length 12 >>\nstream\n").into_bytes();
                o.extend_from_slice(&[0, 255, 0, 255, 0, 0, 0, 0, 255, 255, 255, 255]);
                o.extend_from_slice(b"\nendstream");
                objs.push(o);
            }
            raw.extend_from_slice(b"%PDF-1.7\n");
            let mut offs = Vec::new();
            for (i, o) in objs.iter().enumerate() {
                offs.push(raw.len());
                raw.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
                raw.extend_from_slice(o);
                raw.extend_from_slice(b"\nendobj\n");
            }
            let xref = raw.len();
            raw.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
            for o in offs {
                raw.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
            }
            raw.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        }
        let (seen, stats) = walk_pdf(raw, 1.0);
        assert_eq!(stats.glyphs, 3, "{seen:?}");
        let images: Vec<&Seen> = seen.iter().filter(|s| matches!(s, Seen::Image(..))).collect();
        assert_eq!(images, vec![&Seen::Image(2, 2, Alpha::Opaque, false), &Seen::Image(2, 2, Alpha::Opaque, true)], "{seen:?}");
        assert_eq!(stats.rasters, 0);
    }

    /// A PDF of one page drawing `content` with the image XObject `/Im0`
    /// (binary stream data).
    fn page_with_image(content: &str, image_dict: &str, data: &[u8]) -> Vec<u8> {
        let mut objs: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
            format!("<< /Length {} >>
stream
{content}
endstream", content.len()).into_bytes(),
        ];
        let mut o = format!("<< /Type /XObject /Subtype /Image {image_dict} /Length {} >>
stream
", data.len()).into_bytes();
        o.extend_from_slice(data);
        o.extend_from_slice(b"
endstream");
        objs.push(o);
        let mut raw = b"%PDF-1.7
".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(raw.len());
            raw.extend_from_slice(format!("{} 0 obj
", i + 1).as_bytes());
            raw.extend_from_slice(o);
            raw.extend_from_slice(b"
endobj
");
        }
        let xref = raw.len();
        raw.extend_from_slice(format!("xref
0 {}
0000000000 65535 f 
", objs.len() + 1).as_bytes());
        for o in offs {
            raw.extend_from_slice(format!("{o:010} 00000 n 
").as_bytes());
        }
        raw.extend_from_slice(format!("trailer
<< /Size {} /Root 1 0 R >>
startxref
{xref}
%%EOF
", objs.len() + 1).as_bytes());
        raw
    }

    /// `/RunLengthDecode` data of `n` bytes of `value`.
    fn rle_runs(n: usize, value: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(n / 64 + 4);
        let mut left = n;
        while left > 0 {
            let k = left.min(128);
            out.push((257 - k) as u8);
            out.push(value);
            left -= k;
        }
        out.push(128);
        out
    }

    /// An image too large for a draft lives in a deferred slot: the
    /// complete page (what printing loads) walks it as an image like any
    /// other, a draft (slot unfilled) as a raster region, never as its
    /// grey placeholder.
    #[test]
    fn vector_walk_resolves_deferred_images() {
        // 2600 x 2600 grey pixels: more than a draft decodes inline.
        let (w, h) = (2600usize, 2600usize);
        assert!((w * h) as u64 > crate::record::INLINE_IMAGE_BUDGET);
        let dict = format!("/Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /RunLengthDecode");
        let pdf = page_with_image("1 0 0 rg 0 0 50 50 re f q 100 0 0 100 50 50 cm /Im0 Do Q", &dict, &rle_runs(w * h, 0x80));
        let doc = crate::Document::from_bytes(Arc::new(pdf)).unwrap();
        let doc = doc.for_print_with(&crate::PrintOptions { annotations: crate::AnnotationFilter::All, simplify: false }).unwrap();

        let draft = doc.load_page_draft(0).unwrap();
        assert!(draft.is_draft());
        assert_eq!(draft.stats().deferred_images, 1);
        let (seen, stats) = walk_page(&draft, 2.0);
        assert_eq!(stats.images, 0, "{seen:?}");
        let rasters: Vec<&Seen> = seen.iter().filter(|s| matches!(s, Seen::Raster(..))).collect();
        assert_eq!(rasters.len(), 1, "{seen:?}");
        match rasters[0] {
            // PDF 50..150 → page 50..150 (y down), scaled by 2.
            Seen::Raster(RasterReason::Unsupported, b) => assert!(near(*b, Rect::new(100.0, 100.0, 300.0, 300.0), 0.5), "{b:?}"),
            other => panic!("{other:?}"),
        }
        // The placeholder's grey fill is not drawn; the red square is.
        let fills: Vec<&Seen> = seen.iter().filter(|s| matches!(s, Seen::Fill(..))).collect();
        assert_eq!(fills.len(), 1, "{seen:?}");
        assert!(matches!(fills[0], Seen::Fill(_, [255, 0, 0], FillKind::Shape, _)), "{seen:?}");

        let full = doc.load_page_list(0).unwrap();
        assert!(!full.is_draft());
        let (seen, stats) = walk_page(&full, 2.0);
        assert_eq!(stats.rasters, 0, "{seen:?}");
        assert_eq!(stats.images, 1, "{seen:?}");
        let mut images = Vec::new();
        walk(&full, Rect::new(0.0, 0.0, 200.0, 200.0), Affine::scale(2.0), &WalkOptions::default(), &mut |c: Command<'_>| {
            if let Command::Image(i) = c {
                let b = i.to_device.transform_rect_bbox(Rect::new(0.0, 0.0, i.width as f64, i.height as f64));
                images.push((i.width, i.height, i.alpha, b, i.rgba[0..4].to_vec()));
            }
        });
        let (iw, ih, alpha, b, px) = images.pop().unwrap();
        assert_eq!(alpha, Alpha::Opaque);
        assert!(near(b, Rect::new(100.0, 100.0, 300.0, 300.0), 0.5), "{b:?}");
        // The level picked for 200 device pixels, not the 2600 source ones.
        assert!(iw >= 200 && iw < w as u32 && ih >= 200 && ih < h as u32, "{iw}x{ih}");
        assert!(px[..3].iter().all(|&c| (c as i32 - 0x80).abs() <= 2) && px[3] == 255, "{px:?}");
    }
}
