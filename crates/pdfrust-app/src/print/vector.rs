//! Vector output ("Output: Automatic"): a placed page as GDI drawing
//! commands where they reproduce the raster exactly (up to anti-aliasing),
//! images where they cannot. Planned here (device independent, tested
//! without GDI), drawn by `gdi.rs`.
//!
//! What GDI reproduces exactly, and how it is used:
//!
//! * Opaque solid fills, non-zero and even-odd (`SetPolyFillMode`
//!   `WINDING`/`ALTERNATE`), as paths (`BeginPath`, `PolylineTo`,
//!   `PolyBezierTo`, `FillPath`). Curves stay Bézier curves (quadratics
//!   raised to cubics, exact), flattened by the driver at its resolution.
//! * Strokes: not with GDI pens. `ExtCreatePen` takes dash lengths as
//!   integers with no dash phase, has its own miter-limit and hairline
//!   rules, and drivers widen geometric pens differently; instead the
//!   stroke outline is computed as Vello's own CPU stroking path computes
//!   it (`kurbo::stroke`, after the renderer's hairline widening, see
//!   `pdfrust_scene::vector_walk`) and filled. Caps, joins, miter limits and
//!   dashes are then the renderer's by construction.
//! * Clips: `SelectClipPath(RGN_AND)` inside `SaveDC`/`RestoreDC`.
//! * Opaque images sampled at the nearest pixel (`/Interpolate false`,
//!   the PDF default): the pixels the renderer would sample (same mip
//!   level and crop), `StretchDIBits` under a world transform
//!   (`COLORONCOLOR`), rotation included.
//! * Stencil masks with 0/255 coverage: traced into rectangles of their
//!   pixels and filled in their colour (exactly the nearest-pixel sampling).
//! * Text: glyph outlines as fills (exact shapes, small). The display list
//!   holds outlines only, so real GDI text from embedded fonts is not
//!   possible without re-recording; see the text layer below.
//!
//! What it cannot reproduce: any compositing (group opacity, translucent
//! colours, blend modes, soft masks, images with partial alpha), gradients
//! and shadings, tiling patterns, smoothly interpolated images. Those
//! items are reported by the walk as raster regions.
//!
//! Unit of fallback: regions, drawn last. Every item that needs a raster
//! marks its device bounding box (conservative, cut to its clips). The
//! page is drawn as vector commands without those items, then each region
//! is rasterized from the WHOLE page (every item, as the raster path draws
//! it) and blitted opaquely over its rectangle, last. Inside a region the
//! result is the raster path's own pixels; outside every region it is the
//! vector drawing, which differs from the raster only by anti-aliasing,
//! because the items left out draw nothing outside their boxes. Z-order is
//! right by construction (the region holds everything above and below in
//! raster form), with no need to prove that later vector objects do not
//! overlap. Too many regions, or regions covering more than half the page,
//! print the whole page as an image (the raster path, unchanged).
//!
//! Precision: GDI takes integer logical coordinates; the world transform
//! (`GM_ADVANCED`) is a scale of 1/16, so coordinates are 1/16 device pixel,
//! the precision of the driver interface itself (FIX 28.4 points). Device
//! coordinates beyond [`MAX_COORD`] pixels (4M; 64M logical units, inside
//! GDI's 27-bit range) are not sent: such fills and images become raster
//! regions; such clips (huge rectangles around the page) are cut to a
//! rectangle that still contains the whole page.
//!
//! Text layer: before anything else on the sheet, the page's text
//! (`Document::page_text`) is drawn as real Unicode text (`ExtTextOutW`,
//! Arial, positioned per character from the extracted boxes) in white, and
//! a white rectangle is filled over each cell: on paper and in a PDF it
//! cannot be seen (even by a driver that prints all text black), but
//! "Microsoft Print to PDF" keeps it as text, so the output is searchable
//! and selectable (measured, `gdi.rs`).

use pdfrust_core::kurbo::{Affine, BezPath, PathEl, Rect};
use pdfrust_scene::vector_walk::{self, Alpha, Command, FillKind, FillRule, RasterReason, WalkOptions, WalkStats};
use pdfrust_scene::{PageList, PageText};

use super::color::ColorFix;
use super::layout::{scale_round, IRect, Placement};

/// Path elements of one page at most (a page beyond prints as an image).
pub const MAX_ELEMENTS: usize = 8_000_000;
/// Raster regions of one page at most (after merging).
const MAX_OVERLAYS: usize = 64;
/// Share of the page area raster regions may cover.
const MAX_OVERLAY_SHARE: f64 = 0.5;
/// Raster regions looked at before merging at most.
const MAX_RAW_OVERLAYS: usize = 4096;
/// Rectangles a traced stencil mask may have.
const MAX_STENCIL_RECTS: usize = 200_000;
/// Largest device coordinate (pixels) sent to GDI.
pub const MAX_COORD: f64 = 4_000_000.0;
/// Fills narrower than this (device pixels) are also outlined with a
/// one-pixel pen, so that GDI's pixel-centre rule cannot drop them.
const THIN: f64 = 1.0;
/// Text whose tallest glyph is drawn smaller than this (device pixels;
/// 1.7 mm at 300 dpi, 0.85 mm at 600 dpi: about 5 and 2.5 pt type) has
/// stems under about two pixels: printed from the raster. Measured: at
/// 200 dpi 5-pixel text loses and merges stems as aliased fills, 10-pixel
/// text differs by ~80 blurred levels; at 400 dpi 15-pixel text (stems of
/// 1.3 pixels) still by ~60 over 1 % of the page.
const MIN_TEXT_PX: f64 = 20.0;
/// Shapes smaller than this both ways (device pixels) are printed from
/// the raster (measured on `vectors.pdf` at 200 dpi: a field of sub-pixel
/// shapes drawn aliased differs in average colour, not only at edges).
const TINY: f64 = 2.0;
/// Raster pixels added around each region (anti-aliasing reaches past
/// the boxes by less).
const REGION_MARGIN: i32 = 2;

/// Why (part of) a page is printed as an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reason {
    Transparency,
    BlendMode,
    SoftMask,
    Gradient,
    Pattern,
    ImageAlpha,
    ImageSmoothing,
    /// Text too small for the device resolution.
    SmallText,
    Complex,
    Unsupported,
}

impl From<RasterReason> for Reason {
    fn from(r: RasterReason) -> Self {
        match r {
            RasterReason::Transparency => Reason::Transparency,
            RasterReason::BlendMode => Reason::BlendMode,
            RasterReason::SoftMask => Reason::SoftMask,
            RasterReason::Gradient => Reason::Gradient,
            RasterReason::Pattern => Reason::Pattern,
            RasterReason::ImageAlpha => Reason::ImageAlpha,
            RasterReason::ImageSmoothing => Reason::ImageSmoothing,
            RasterReason::Unsupported => Reason::Unsupported,
        }
    }
}

impl Reason {
    /// "Page 3 uses transparency and was printed as an image." (`page`
    /// 0-based).
    pub fn whole_page_note(self, page: usize) -> String {
        use super::text::T;
        let t = match self {
            Reason::Transparency => T::FallbackTransparency,
            Reason::BlendMode => T::FallbackBlend,
            Reason::SoftMask => T::FallbackMask,
            Reason::Gradient => T::FallbackGradient,
            Reason::Pattern => T::FallbackPattern,
            Reason::ImageAlpha | Reason::ImageSmoothing => T::FallbackImages,
            Reason::SmallText => T::FallbackSmallText,
            Reason::Complex | Reason::Unsupported => T::FallbackComplex,
        };
        crate::l10n::Text::fill(t, &[&(page + 1)])
    }

    /// "Parts of page 3 … were printed as images."
    pub fn parts_note(page: usize) -> String {
        crate::l10n::Text::fill(super::text::T::FallbackParts, &[&(page + 1)])
    }
}

/// One drawing command, device pixels (printable-area origin).
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Fill { path: BezPath, rule: FillRule, rgb: [u8; 3], thin: bool },
    /// `None`: a clip that clips nothing on this page (its state is still
    /// saved, so that the matching `PopClip` restores it).
    PushClip { path: Option<BezPath>, rule: FillRule },
    PopClip,
    /// A bottom-up 24-bit BGR DIB (rows padded to 4 bytes), colour-fixed.
    Image { width: u32, height: u32, dib: Vec<u8>, to_device: Affine },
}

/// What a placed page prints as.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub ops: Vec<Op>,
    /// Raster rectangles (pixels of the placement's raster) printed from
    /// the raster path over the vector drawing, last.
    pub overlays: Vec<IRect>,
    /// The whole page prints as an image, for this reason.
    pub whole: Option<Reason>,
    /// Why the overlays are there (the first reason met).
    pub part: Option<Reason>,
    pub stats: WalkStats,
}

/// Megabytes the bands of one page covering the printable area of `paper`
/// take in image output at `quality` (24-bit pixels, as spooled).
pub fn image_spool_mb(paper: &super::layout::Paper, quality: super::layout::Quality) -> f64 {
    let (dpi, max_px) = quality.limits();
    let kx = (dpi / paper.dpi.0.max(1.0)).min(1.0);
    let ky = (dpi / paper.dpi.1.max(1.0)).min(1.0);
    let px = (paper.printable.0.max(0) as f64 * kx * paper.printable.1.max(0) as f64 * ky).min(max_px);
    px * 3.0 / 1e6
}

/// Page space to device pixels (printable-area origin) for a placement.
pub fn page_to_device(p: &Placement) -> Affine {
    Affine::translate((p.dest.x0 as f64, p.dest.y0 as f64))
        * Affine::scale_non_uniform(p.dest.w() as f64 / p.raster.0.max(1) as f64, p.dest.h() as f64 / p.raster.1.max(1) as f64)
        * p.page_to_raster
}

/// Device rectangle covered by raster rectangle `r` of placement `p`
/// (as bands map rows: adjoining rectangles adjoin).
pub fn raster_to_device(p: &Placement, r: &IRect) -> IRect {
    let x = |v: i32| p.dest.x0 + scale_round(v.max(0) as u32, p.dest.w(), p.raster.0.max(1));
    let y = |v: i32| p.dest.y0 + scale_round(v.max(0) as u32, p.dest.h(), p.raster.1.max(1));
    IRect { x0: x(r.x0), y0: y(r.y0), x1: x(r.x1), y1: y(r.y1) }
}

fn in_range(r: &Rect) -> bool {
    r.x0 >= -MAX_COORD && r.y0 >= -MAX_COORD && r.x1 <= MAX_COORD && r.y1 <= MAX_COORD
}

fn has_segment(p: &BezPath) -> bool {
    p.elements().iter().any(|e| matches!(e, PathEl::LineTo(_) | PathEl::QuadTo(..) | PathEl::CurveTo(..)))
}

/// An axis-aligned rectangle path: its box.
fn as_rect(p: &BezPath) -> Option<Rect> {
    let els = p.elements();
    let mut pts = Vec::with_capacity(5);
    for (k, e) in els.iter().enumerate() {
        match e {
            PathEl::MoveTo(a) if k == 0 => pts.push(*a),
            PathEl::LineTo(a) if k > 0 => pts.push(*a),
            PathEl::ClosePath if k == els.len() - 1 => {}
            _ => return None,
        }
    }
    if pts.len() == 5 && pts[4] == pts[0] {
        pts.pop();
    }
    if pts.len() != 4 {
        return None;
    }
    let b = Rect::from_points(pts[0], pts[2]);
    let corner = |q: &pdfrust_core::kurbo::Point| (q.x == b.x0 || q.x == b.x1) && (q.y == b.y0 || q.y == b.y1);
    let axis = (0..4).all(|i| {
        let (a, c) = (pts[i], pts[(i + 1) % 4]);
        a.x == c.x || a.y == c.y
    });
    (axis && pts.iter().all(corner)).then_some(b)
}

fn rect_path(r: Rect) -> BezPath {
    let mut p = BezPath::new();
    p.move_to((r.x0, r.y0));
    p.line_to((r.x1, r.y0));
    p.line_to((r.x1, r.y1));
    p.line_to((r.x0, r.y1));
    p.close_path();
    p
}

/// A bottom-up 24-bit BGR DIB of premultiplied opaque RGBA pixels, fixed.
fn dib_of(rgba: &[u8], w: u32, h: u32, fix: &ColorFix) -> Vec<u8> {
    let stride = super::raster::dib_stride(w);
    let mut dib = vec![0u8; stride * h as usize];
    super::raster::rgba_into_dib(rgba, w as usize * 4, w as usize, h as usize, &mut dib, w, h as usize, (0, 0));
    fix.dib(&mut dib, w, stride);
    dib
}

/// The covered pixels (alpha 255) of a 0/255 mask as rectangles (rows of
/// runs, merged with the identical runs of the rows below), in pixel
/// space. `None` beyond `max` rectangles.
pub fn trace_mask(rgba: &[u8], w: u32, h: u32, max: usize) -> Option<Vec<Rect>> {
    let (w, h) = (w as usize, h as usize);
    let mut done: Vec<Rect> = Vec::new();
    // Open rectangles: (x0, x1, y0).
    let mut open: Vec<(usize, usize, usize)> = Vec::new();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for y in 0..=h {
        runs.clear();
        if y < h {
            let row = &rgba[y * w * 4..(y + 1) * w * 4];
            let mut x = 0;
            while x < w {
                if row[x * 4 + 3] == 255 {
                    let s = x;
                    while x < w && row[x * 4 + 3] == 255 {
                        x += 1;
                    }
                    runs.push((s, x));
                } else {
                    x += 1;
                }
            }
        }
        let mut next = Vec::with_capacity(runs.len());
        for &(x0, x1) in &runs {
            match open.iter().position(|o| o.0 == x0 && o.1 == x1) {
                Some(k) => next.push(open.swap_remove(k)),
                None => next.push((x0, x1, y)),
            }
        }
        for (x0, x1, y0) in open.drain(..) {
            done.push(Rect::new(x0 as f64, y0 as f64, x1 as f64, y as f64));
            if done.len() > max {
                return None;
            }
        }
        open = next;
    }
    Some(done)
}

/// Plan the vector drawing of `list` placed as `p`, colours fixed by `fix`.
pub fn plan_page(list: &PageList, p: &Placement, fix: &ColorFix) -> Plan {
    let t = page_to_device(p);
    let dest = Rect::new(p.dest.x0 as f64, p.dest.y0 as f64, p.dest.x1 as f64, p.dest.y1 as f64);
    let region = t.inverse().transform_rect_bbox(dest);
    let mut plan = Plan::default();
    let mut regions: Vec<(Rect, Reason)> = Vec::new();
    // Device boxes of the open clips (to cut image regions to them).
    let mut clips: Vec<Rect> = vec![dest];
    let mut too_many = false;
    let mut elements = 0usize;
    let opts = WalkOptions::default();
    let add_region = |regions: &mut Vec<(Rect, Reason)>, clip: Rect, b: Rect, r: Reason| {
        let b = b.intersect(clip);
        if b.width() > 0.0 && b.height() > 0.0 {
            regions.push((b, r));
        }
    };
    plan.stats = vector_walk::walk(list, region, t, &opts, &mut |c: Command<'_>| {
        if too_many {
            return;
        }
        let clip = *clips.last().unwrap();
        match c {
            Command::Fill { path, rule, rgb, kind, run_height } => {
                let b = path.control_box();
                if !has_segment(path) || !overlaps(&b, &clip) {
                    return;
                }
                if kind == FillKind::Glyph && run_height < MIN_TEXT_PX {
                    // Stems thinner than a pixel: GDI's aliased fill drops
                    // or doubles them where the renderer greys them.
                    add_region(&mut regions, clip, b, Reason::SmallText);
                    return;
                }
                if kind != FillKind::Glyph && b.width().max(b.height()) < TINY {
                    // A speck: aliased, it is all or nothing where the
                    // renderer gives its area (fields of them change colour).
                    add_region(&mut regions, clip, b, Reason::Complex);
                    return;
                }
                if !in_range(&b) {
                    add_region(&mut regions, clip, b, Reason::Unsupported);
                    return;
                }
                elements += path.elements().len();
                let thin = b.width().min(b.height()) < THIN;
                plan.ops.push(Op::Fill { path: path.clone(), rule, rgb: fix.pixel(rgb), thin });
            }
            Command::PushClip { path, rule } => {
                let b = path.control_box();
                clips.push(clip.intersect(b));
                elements += path.elements().len();
                let op = if in_range(&b) {
                    Op::PushClip { path: Some(path.clone()), rule }
                } else if let Some(r) = as_rect(path) {
                    // A huge rectangle: the same clip on this page as its
                    // part around the page.
                    let cut = r.intersect(dest.inflate(16.0, 16.0));
                    if cut.width() <= 0.0 || cut.height() <= 0.0 {
                        Op::PushClip { path: Some(rect_path(Rect::new(dest.x0, dest.y0, dest.x0, dest.y0))), rule }
                    } else if cut.contains(dest.origin()) && cut.x1 >= dest.x1 && cut.y1 >= dest.y1 {
                        Op::PushClip { path: None, rule }
                    } else {
                        Op::PushClip { path: Some(rect_path(cut)), rule }
                    }
                } else {
                    // Out of GDI's range and not a rectangle: the page.
                    too_many = true;
                    plan.whole = Some(Reason::Unsupported);
                    return;
                };
                plan.ops.push(op);
            }
            Command::PopClip => {
                if clips.len() > 1 {
                    clips.pop();
                }
                plan.ops.push(Op::PopClip);
            }
            Command::Image(img) => {
                let full = Rect::new(0.0, 0.0, img.width as f64, img.height as f64);
                let b = img.to_device.transform_rect_bbox(full);
                if !overlaps(&b, &clip) {
                    return;
                }
                let det = img.to_device.determinant();
                if !(det.is_finite() && det.abs() > 1e-12) || !in_range(&b) {
                    add_region(&mut regions, clip, b, Reason::Unsupported);
                    return;
                }
                if img.smooth {
                    add_region(&mut regions, clip, b, Reason::ImageSmoothing);
                    return;
                }
                match (img.stencil, img.alpha) {
                    (Some(rgb), Alpha::Opaque | Alpha::Binary) => match trace_mask(img.rgba, img.width, img.height, MAX_STENCIL_RECTS) {
                        Some(rects) => {
                            if rects.is_empty() {
                                return;
                            }
                            let mut path = BezPath::new();
                            for r in rects {
                                path.extend(rect_path(r));
                            }
                            path.apply_affine(img.to_device);
                            elements += path.elements().len();
                            plan.ops.push(Op::Fill { path, rule: FillRule::NonZero, rgb: fix.pixel(rgb), thin: false });
                        }
                        None => add_region(&mut regions, clip, b, Reason::Complex),
                    },
                    (None, Alpha::Opaque) => {
                        elements += 4;
                        plan.ops.push(Op::Image { width: img.width, height: img.height, dib: dib_of(img.rgba, img.width, img.height, fix), to_device: img.to_device });
                    }
                    _ => add_region(&mut regions, clip, b, Reason::ImageAlpha),
                }
            }
            Command::Raster { bbox, reason } => add_region(&mut regions, clip, bbox, reason.into()),
        }
        if elements > MAX_ELEMENTS || regions.len() > MAX_RAW_OVERLAYS {
            too_many = true;
        }
    });
    if plan.whole.is_some() {
        plan.ops.clear();
        return plan;
    }
    if too_many {
        plan.ops.clear();
        plan.whole = Some(regions.first().map_or(Reason::Complex, |r| r.1));
        return plan;
    }
    plan.part = regions.iter().map(|r| r.1).next();
    // Regions in raster pixels, with a margin, merged.
    let (rw, rh) = (p.raster.0 as f64 / p.dest.w().max(1) as f64, p.raster.1 as f64 / p.dest.h().max(1) as f64);
    let mut rects: Vec<IRect> = regions
        .iter()
        .map(|(b, _)| IRect {
            x0: (((b.x0 - dest.x0) * rw).floor() as i32 - REGION_MARGIN).max(0),
            y0: (((b.y0 - dest.y0) * rh).floor() as i32 - REGION_MARGIN).max(0),
            x1: (((b.x1 - dest.x0) * rw).ceil() as i32 + REGION_MARGIN).min(p.raster.0 as i32),
            y1: (((b.y1 - dest.y0) * rh).ceil() as i32 + REGION_MARGIN).min(p.raster.1 as i32),
        })
        .filter(|r| r.w() > 0 && r.h() > 0)
        .collect();
    merge(&mut rects);
    let area: f64 = rects.iter().map(|r| r.w() as f64 * r.h() as f64).sum();
    let page = p.raster.0 as f64 * p.raster.1 as f64;
    if rects.len() > MAX_OVERLAYS || area > page * MAX_OVERLAY_SHARE {
        plan.ops.clear();
        plan.whole = plan.part.or(Some(Reason::Complex));
        plan.part = None;
        return plan;
    }
    plan.overlays = rects;
    plan
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x0 <= b.x1 && b.x0 <= a.x1 && a.y0 <= b.y1 && b.y0 <= a.y1
}

/// Merge rectangles that overlap or touch until none do.
fn merge(rects: &mut Vec<IRect>) {
    loop {
        let mut changed = false;
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            while j < rects.len() {
                let (a, b) = (rects[i], rects[j]);
                if a.x0 <= b.x1 && b.x0 <= a.x1 && a.y0 <= b.y1 && b.y0 <= a.y1 {
                    rects[i] = IRect { x0: a.x0.min(b.x0), y0: a.y0.min(b.y0), x1: a.x1.max(b.x1), y1: a.y1.max(b.y1) };
                    rects.swap_remove(j);
                    changed = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
        if !changed {
            return;
        }
    }
}

/// A line of the text layer: UTF-16 text and, per UTF-16 unit, the
/// distance to the next one (page space; the second unit of a surrogate
/// pair gets 0), from `(x, top)`, `height` high.
#[derive(Debug, Clone, PartialEq)]
pub struct TextRun {
    pub text: Vec<u16>,
    pub dx: Vec<f64>,
    pub x: f64,
    pub top: f64,
    pub height: f64,
}

/// The text of a page as runs of characters on one line, left to right
/// (vertical text and characters out of order start new runs or are
/// left out). Spaces the extraction added between words are kept.
pub fn text_runs(t: &PageText) -> Vec<TextRun> {
    struct Ch {
        c: char,
        x0: f64,
        x1: f64,
    }
    let mut out = Vec::new();
    let mut line: Vec<Ch> = Vec::new();
    let (mut top, mut bottom) = (0.0f64, 0.0f64);
    let mut pending_space = false;
    let flush = |line: &mut Vec<Ch>, top: f64, bottom: f64, out: &mut Vec<TextRun>| {
        if line.is_empty() {
            return;
        }
        let mut text = Vec::new();
        let mut dx = Vec::new();
        for (k, ch) in line.iter().enumerate() {
            let next = line.get(k + 1).map_or(ch.x1, |n| n.x0);
            let mut buf = [0u16; 2];
            let units = ch.c.encode_utf16(&mut buf);
            for (u, &unit) in units.iter().enumerate() {
                text.push(unit);
                dx.push(if u == 0 { (next - ch.x0).max(0.0) } else { 0.0 });
            }
        }
        out.push(TextRun { text, dx, x: line[0].x0, top, height: (bottom - top).max(0.1) });
        line.clear();
    };
    let chars = t.chars();
    for i in 0..chars.len() {
        let c = chars[i];
        let b = t.char_box(i);
        let empty = !(b.width() > 0.0 && b.height() > 0.0);
        if c == '\n' || c == '\r' || t.is_vertical(i) {
            flush(&mut line, top, bottom, &mut out);
            pending_space = false;
            continue;
        }
        if empty {
            if c.is_whitespace() && !line.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if c.is_control() {
            continue;
        }
        if let Some(last) = line.last() {
            let h = bottom - top;
            let same_line = (b.y1 - bottom).abs() <= 0.35 * h && ((b.y1 - b.y0) - h).abs() <= 0.5 * h && b.x0 >= last.x0;
            if !same_line {
                flush(&mut line, top, bottom, &mut out);
                pending_space = false;
            }
        }
        if line.is_empty() {
            top = b.y0;
            bottom = b.y1;
        } else if pending_space {
            let x = line.last().unwrap().x1;
            line.push(Ch { c: ' ', x0: x, x1: b.x0.max(x) });
        }
        pending_space = false;
        line.push(Ch { c, x0: b.x0, x1: b.x1 });
    }
    flush(&mut line, top, bottom, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pdfrust_core::PageSource;

    use super::*;
    use crate::print::layout::{place, Options, Paper};

    fn doc(content: &str, w: u32, h: u32) -> Arc<pdfrust_scene::Document> {
        let pdf = crate::print::raster::one_page_pdf_with(content, w, h, "");
        crate::print::job::print_document(&pdfrust_scene::Document::from_bytes(Arc::new(pdf)).unwrap(), Default::default())
    }

    fn planned(content: &str) -> (Plan, Placement) {
        let d = doc(content, 200, 200);
        let paper = Paper::simulated(80.0, 80.0, 300.0, 2.0);
        let p = place(d.page_size(0), &paper, &Options { auto_rotate: false, ..Default::default() }).unwrap();
        let list = d.load_page_list(0).unwrap();
        (plan_page(&list, &p, &ColorFix::none()), p)
    }

    #[test]
    fn opaque_pages_are_all_vector() {
        let (plan, _) = planned("1 0 0 rg 10 10 50 50 re f 0 0 1 RG 3 w 0 0 m 200 200 l S");
        assert!(plan.whole.is_none() && plan.overlays.is_empty(), "{:?} {:?}", plan.whole, plan.overlays);
        assert_eq!(plan.ops.iter().filter(|o| matches!(o, Op::Fill { .. })).count(), 2);
    }

    #[test]
    fn transparency_is_a_region_of_raster_pixels() {
        let (_, p) = planned("");
        // A translucent fill (ExtGState /ca) next to an opaque one.
        let bytes = crate::print::raster::one_page_pdf_with(
            "/G0 gs 1 0 0 rg 10 10 20 20 re f /G1 gs 0 g 100 100 50 50 re f",
            200,
            200,
            "/Resources << /ExtGState << /G0 << /ca 0.5 >> /G1 << /ca 1 >> >> >>",
        );
        let d = crate::print::job::print_document(&pdfrust_scene::Document::from_bytes(Arc::new(bytes)).unwrap(), Default::default());
        let list = d.load_page_list(0).unwrap();
        let plan = plan_page(&list, &p, &ColorFix::none());
        assert!(plan.whole.is_none());
        assert_eq!(plan.part, Some(Reason::Transparency));
        assert_eq!(plan.overlays.len(), 1);
        // The square (PDF 10..30, i.e. page y 170..190) in raster pixels,
        // with the margin.
        let k = p.raster.0 as f64 / 200.0;
        let o = plan.overlays[0];
        assert!((o.x0 as f64 - 10.0 * k).abs() <= 3.5 && (o.x1 as f64 - 30.0 * k).abs() <= 3.5, "{o:?}");
        assert!((o.y0 as f64 - 170.0 * k).abs() <= 3.5 && (o.y1 as f64 - 190.0 * k).abs() <= 3.5, "{o:?}");
        // The black square is still vector.
        assert!(plan.ops.iter().any(|op| matches!(op, Op::Fill { rgb: [0, 0, 0], .. })));
    }

    #[test]
    fn mostly_transparent_pages_print_as_images() {
        let bytes = crate::print::raster::one_page_pdf_with("/G0 gs 1 0 0 rg 0 0 200 200 re f", 200, 200, "/Resources << /ExtGState << /G0 << /ca 0.5 >> >> >>");
        let d = crate::print::job::print_document(&pdfrust_scene::Document::from_bytes(Arc::new(bytes)).unwrap(), Default::default());
        let paper = Paper::simulated(80.0, 80.0, 300.0, 2.0);
        let p = place(d.page_size(0), &paper, &Options { auto_rotate: false, ..Default::default() }).unwrap();
        let plan = plan_page(&d.load_page_list(0).unwrap(), &p, &ColorFix::none());
        assert_eq!(plan.whole, Some(Reason::Transparency));
        assert!(plan.ops.is_empty() && plan.overlays.is_empty());
    }

    #[test]
    fn colours_go_through_the_print_colour_fix() {
        let (_, p) = planned("");
        let d = doc("0 0 0 1 k 10 10 50 50 re f 1 0 0 rg 100 100 20 20 re f", 200, 200);
        let list = d.load_page_list(0).unwrap();
        let plain = plan_page(&list, &p, &ColorFix::none());
        let k = match &plain.ops[0] {
            Op::Fill { rgb, .. } => *rgb,
            _ => unreachable!(),
        };
        let fixed = plan_page(&list, &p, &ColorFix { black: Some(k), grayscale: false });
        assert!(matches!(&fixed.ops[0], Op::Fill { rgb: [0, 0, 0], .. }));
        assert!(matches!(&fixed.ops[1], Op::Fill { rgb: [255, 0, 0], .. }));
        let grey = plan_page(&list, &p, &ColorFix { black: None, grayscale: true });
        match &grey.ops[1] {
            Op::Fill { rgb, .. } => assert!(rgb[0] == rgb[1] && rgb[1] == rgb[2]),
            _ => unreachable!(),
        }
    }

    #[test]
    fn regions_merge() {
        let mut r = vec![
            IRect { x0: 0, y0: 0, x1: 10, y1: 10 },
            IRect { x0: 50, y0: 50, x1: 60, y1: 60 },
            IRect { x0: 9, y0: 9, x1: 20, y1: 20 },
            IRect { x0: 19, y0: 0, x1: 30, y1: 5 },
        ];
        merge(&mut r);
        r.sort_by_key(|r| r.x0);
        assert_eq!(r, vec![IRect { x0: 0, y0: 0, x1: 30, y1: 20 }, IRect { x0: 50, y0: 50, x1: 60, y1: 60 }]);
    }

    #[test]
    fn masks_trace_into_rectangles() {
        // 3 x 3: an L shape.
        let a = |v: u8| [0, 0, 0, v];
        let px: Vec<u8> = [a(255), a(0), a(0), a(255), a(0), a(0), a(255), a(255), a(255)].concat();
        let rects = trace_mask(&px, 3, 3, 100).unwrap();
        let area: f64 = rects.iter().map(|r| r.area()).sum();
        assert_eq!(area, 5.0);
        assert!(rects.contains(&Rect::new(0.0, 0.0, 1.0, 2.0)), "{rects:?}");
        assert!(rects.contains(&Rect::new(0.0, 2.0, 3.0, 3.0)), "{rects:?}");
        assert!(trace_mask(&px, 3, 3, 1).is_none());
    }

    #[test]
    fn rectangles_are_recognised() {
        assert_eq!(as_rect(&rect_path(Rect::new(1.0, 2.0, 3.0, 4.0))), Some(Rect::new(1.0, 2.0, 3.0, 4.0)));
        let mut tri = BezPath::new();
        tri.move_to((0.0, 0.0));
        tri.line_to((1.0, 0.0));
        tri.line_to((0.0, 1.0));
        tri.close_path();
        assert_eq!(as_rect(&tri), None);
    }

    #[test]
    fn text_runs_follow_lines_and_keep_word_spaces() {
        let chars: Vec<char> = "ab cd\nef".chars().collect();
        let b = |x: f32, y: f32| [x, y, x + 5.0, y + 10.0];
        let boxes = vec![b(0.0, 0.0), b(5.0, 0.0), [0.0; 4], b(20.0, 0.0), b(25.0, 0.0), [0.0; 4], b(0.0, 20.0), b(5.0, 20.0)];
        let t = PageText::from_parts(chars, boxes);
        let runs = text_runs(&t);
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert_eq!(String::from_utf16_lossy(&runs[0].text), "ab cd");
        assert_eq!(runs[0].dx, vec![5.0, 5.0, 10.0, 5.0, 5.0]);
        assert_eq!((runs[0].x, runs[0].top, runs[0].height), (0.0, 0.0, 10.0));
        assert_eq!(String::from_utf16_lossy(&runs[1].text), "ef");
        assert_eq!(runs[1].top, 20.0);
    }
}
